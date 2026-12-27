# Spec 12 — Observabilidad

> **Stack HTTP:** Axum + tower-http (ver [ADR 0005](../decisions/0005-framework-axum.md)).
>
> **Política ([ADR 0007](https://github.com/fenix-core/exchange-rates-stack/blob/main/.ai/decisions/0007-only-free-tools.md)):** todo el stack de observabilidad es **OSS self-hosted**. Datadog, NewRelic, Sentry SaaS, Logtail y Better Uptime están **excluidos** (trial → paid). Aceptamos el overhead de operación a cambio de cero costo recurrente.

## Stack

- **Logs estructurados:** `tracing` + `tracing-subscriber` (JSON en producción, pretty en dev).
- **Distributed tracing:** OpenTelemetry → Tempo / Jaeger.
- **HTTP tracing:** `tower-http::trace::TraceLayer` (reemplaza `tracing-actix-web`).
- **Métricas:** Prometheus via `axum-prometheus` o `metrics-exporter-prometheus`.
- **Dashboards:** Grafana.
- **Status page público:** Upptime (gratis, GitHub Actions).

## Crates

```toml
tracing = "0.1"
tracing-subscriber = { version = "0.3", features = ["env-filter", "json", "fmt"] }
tower-http = { version = "0.6", features = ["trace", "request-id"] }
opentelemetry = { version = "0.24", features = ["trace"] }
opentelemetry-otlp = { version = "0.17", features = ["grpc-tonic"] }
tracing-opentelemetry = "0.25"
axum-prometheus = "0.7"  # exporta métricas HTTP por defecto
prometheus = "0.13"
```

## Inicialización (`config.rs`)

```rust
pub fn init_observability(cfg: &Config) {
    let tracer = opentelemetry_otlp::new_pipeline()
        .tracing()
        .with_exporter(opentelemetry_otlp::new_exporter().tonic().with_endpoint(&cfg.otlp_endpoint))
        .install_batch(opentelemetry_sdk::runtime::Tokio)
        .expect("otel tracer");

    let telemetry = tracing_opentelemetry::layer().with_tracer(tracer);

    let env_filter = EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| EnvFilter::new("info,exchange_rate_api=debug"));

    let fmt_layer = if cfg.json_logs {
        tracing_subscriber::fmt::layer().json().boxed()
    } else {
        tracing_subscriber::fmt::layer().pretty().boxed()
    };

    tracing_subscriber::registry()
        .with(env_filter)
        .with(fmt_layer)
        .with(telemetry)
        .init();
}
```

## Convenciones de logging

### Span por request

`tower_http::trace::TraceLayer::new_for_http()` agrega un span por request con:

- `http.method`, `http.target`, `http.status_code`
- `latency` automático
- Request ID propagado vía `tower_http::request_id::SetRequestIdLayer`
- `user_id`, `api_key_id` enriquecidos manualmente desde extractors usando `Span::current().record(...)`

```rust
use tower_http::trace::{TraceLayer, DefaultMakeSpan, DefaultOnResponse};
use tracing::Level;

let trace_layer = TraceLayer::new_for_http()
    .make_span_with(DefaultMakeSpan::new().level(Level::INFO))
    .on_response(DefaultOnResponse::new().level(Level::INFO));

app.layer(trace_layer)
```

### Spans por operación

```rust
#[tracing::instrument(skip(state), fields(provider_code = %code))]
async fn fetch_provider(state: &AppState, code: &str) -> Result<()> {
    // ...
}
```

### Niveles

- `error!` — fallos que requieren acción humana (provider failed después de retries, DB conexión perdida).
- `warn!` — anomalías recuperables (rate limited por upstream, schema cambió pero parseamos).
- `info!` — eventos de negocio (nueva suscripción, fetch exitoso, key revocada).
- `debug!` — diagnóstico durante desarrollo.
- `trace!` — verbose, sólo activado puntualmente.

### Estructurado, no string-formateado

```rust
// ✗ MAL
info!("user {} created key {}", user_id, key_id);

// ✓ BIEN
info!(user_id, key_id, "api key created");
```

## Métricas Prometheus

### Endpoint

```rust
use axum_prometheus::PrometheusMetricLayer;

let (prometheus_layer, metric_handle) = PrometheusMetricLayer::pair();

let app = Router::new()
    .merge(api_routes)
    .route("/metrics", get(|| async move { metric_handle.render() }))
    .layer(prometheus_layer);
```

`/metrics` se expone sólo en interfaz interna (no público), o protegido con basic auth vía un router separado bindeado a otro puerto/IP.

### Métricas custom

```rust
lazy_static! {
    static ref RATE_FETCH_DURATION: HistogramVec = HistogramVec::new(
        HistogramOpts::new("rate_fetch_duration_seconds", "Tiempo de fetch por provider"),
        &["provider", "status"]
    ).unwrap();

    static ref CACHE_HITS: IntCounterVec = IntCounterVec::new(
        Opts::new("cache_hits_total", "Cache hits por tipo de key"),
        &["key_pattern"]
    ).unwrap();

    static ref QUOTA_EXCEEDED: IntCounter = IntCounter::new(
        "quota_exceeded_total", "Requests con API key rechazados por cuota"
    ).unwrap();
}
```

### Métricas mínimas a exponer

| Métrica | Tipo | Labels |
|---|---|---|
| `http_requests_total` | counter | method, path, status |
| `http_request_duration_seconds` | histogram | method, path |
| `rate_fetch_duration_seconds` | histogram | provider, status |
| `rate_fetch_attempts_total` | counter | provider, status |
| `cache_hits_total` / `cache_misses_total` | counter | key_pattern |
| `quota_exceeded_total` | counter | quota (`daily`, `monthly`, `key_daily`, `key_monthly`) |
| `webhook_deliveries_total` | counter | status |
| `webhook_delivery_duration_seconds` | histogram | - |
| `db_pool_connections_active` | gauge | - |
| `redis_command_duration_seconds` | histogram | command |
| `subscriptions_active` | gauge | plan |

## Health checks

```
GET /health/live        # liveness — solo "ok" si el proceso responde
GET /health/ready       # readiness — chequea DB + Redis
GET /health/startup     # startup — chequea migraciones aplicadas
```

```rust
async fn ready(State(state): State<AppState>) -> Result<Json<Value>, StatusCode> {
    let db_ok = sqlx::query("SELECT 1").execute(&state.db).await.is_ok();
    let mut redis = state.redis.clone();
    let redis_ok: bool = redis::cmd("PING")
        .query_async::<_, String>(&mut redis).await
        .map(|s| s == "PONG").unwrap_or(false);
    if db_ok && redis_ok {
        Ok(Json(json!({"status":"ok","db":db_ok,"redis":redis_ok})))
    } else {
        Err(StatusCode::SERVICE_UNAVAILABLE)
    }
}
```

## Status page

Upptime (https://upptime.js.org/) — repo separado, GitHub Actions chequea endpoints cada 5 min, genera página estática.

## SLOs sugeridos

- Disponibilidad endpoint cacheado: **99.95%** medido mensualmente.
- p95 latencia endpoint cacheado: **< 50ms**.
- p95 latencia endpoint no cacheado (history): **< 500ms**.
- Disponibilidad scheduler (jobs corren a tiempo): **99.9%**.
- Tasa de fetch exitoso por provider: **> 95%** semanal.

## Alerting (Grafana / Alertmanager)

Alertas críticas:

- `up{job="api"} == 0` por > 2 min → page oncall.
- `rate(http_requests_total{status=~"5.."}[5m]) > 0.05` → warning.
- `rate(rate_fetch_attempts_total{status="failed"}[1h]) by (provider) > 0.5` → warning (provider degradado).
- `pg_pool_connections_active / pg_pool_max > 0.9` → warning.
- `webhook_dead_letters_total - webhook_dead_letters_total offset 1h > 5` → notify ops.

## Configuración por env

```
JSON_LOGS=true                                  # false en dev
OTLP_ENDPOINT=http://tempo:4317
RUST_LOG=info,exchange_rate_api=debug
METRICS_PATH=/metrics
```
