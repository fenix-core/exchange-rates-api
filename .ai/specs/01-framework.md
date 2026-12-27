# Spec 01 — Framework HTTP (Axum)

> **Estado (2026-12-27):** diseño inicial. Las versiones y dependencias reales están en `Cargo.toml`, las rutas en `src/routes.rs` y los errores en `src/error.rs`.

> **Decisión arquitectónica:** Axum 0.8 reemplaza a Actix-web. Ver [ADR 0005](../decisions/0005-framework-axum.md) para razones.

## Versión

```toml
axum = { version = "0.8", features = ["macros", "multipart"] }
tower = { version = "0.5", features = ["util", "limit", "timeout"] }
tower-http = { version = "0.6", features = [
  "trace", "cors", "request-id", "compression-full", "limit", "timeout"
] }
hyper = "1"
tokio = { version = "1", features = ["full"] }
```

## Layout

```
src/
├── main.rs              # Bootstrap: env, logger, AppState, Router, listener
├── app_state.rs         # Estado compartido (PgPool, Redis, ProviderRegistry, Config)
├── config.rs            # Carga de env vars tipada
├── error.rs             # AppError + IntoResponse impl
├── extractors/
│   ├── mod.rs
│   ├── auth_jwt.rs      # extractor + layer
│   ├── auth_api_key.rs  # extractor + layer
│   └── request_id.rs
├── middleware/          # Tower layers custom
│   ├── mod.rs
│   ├── quota.rs
│   └── country_scope.rs
├── v1/
│   ├── mod.rs           # router() que arma el sub-router
│   ├── root.rs
│   ├── countries.rs
│   ├── rates.rs         # GET /v1/{country}/{provider}/{currency}
│   └── history.rs
├── auth/
├── me/
├── admin/
└── docs.rs              # Swagger UI mount
```

## Bootstrap (`main.rs`)

```rust
use axum::{Router, extract::State};
use tower_http::{
    trace::TraceLayer,
    request_id::{MakeRequestUuid, SetRequestIdLayer, PropagateRequestIdLayer},
    cors::CorsLayer,
    timeout::TimeoutLayer,
    compression::CompressionLayer,
};
use sqlx::postgres::PgPoolOptions;
use std::time::Duration;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    dotenvy::dotenv().ok();
    let cfg = Config::from_env()?;
    observability::init(&cfg);

    let db = PgPoolOptions::new()
        .max_connections(cfg.db_max_connections)
        .acquire_timeout(Duration::from_secs(5))
        .connect(&cfg.database_url).await?;

    sqlx::migrate!("./migrations").run(&db).await?;

    let redis = redis::Client::open(cfg.redis_url.clone())?
        .get_connection_manager().await?;

    let providers = ProviderRegistry::bootstrap(&db).await?;

    let state = AppState { db, redis, providers, cfg: cfg.clone() };

    if cfg.scheduler_enabled {
        scheduler::start(state.clone()).await?;
    }

    let app = Router::new()
        .merge(v1::router())
        .merge(auth::router())
        .merge(me::router())
        .merge(admin::router())
        .merge(docs::router())
        .with_state(state)
        .layer(
            tower::ServiceBuilder::new()
                .layer(SetRequestIdLayer::x_request_id(MakeRequestUuid))
                .layer(TraceLayer::new_for_http())
                .layer(PropagateRequestIdLayer::x_request_id())
                .layer(CompressionLayer::new())
                .layer(TimeoutLayer::new(Duration::from_secs(30)))
                .layer(CorsLayer::permissive())  // ajustar a whitelist en prod
        );

    let listener = tokio::net::TcpListener::bind(("0.0.0.0", cfg.port)).await?;
    tracing::info!(port = cfg.port, "server listening");
    axum::serve(listener, app).await?;
    Ok(())
}
```

## AppState

```rust
#[derive(Clone)]
pub struct AppState {
    pub db: sqlx::PgPool,                       // Arc internamente
    pub redis: redis::aio::ConnectionManager,    // clonable barato
    pub providers: Arc<ProviderRegistry>,
    pub cfg: Arc<Config>,
}
```

`Clone` es barato porque todos los campos son Arc o equivalentes. Axum requiere `Clone` para `with_state`.

## Handlers

Pattern básico:

```rust
use axum::{extract::{State, Path, Query}, response::IntoResponse, Json};

pub async fn get_rate(
    State(state): State<AppState>,
    Path((country, provider, currency)): Path<(String, String, String)>,
) -> Result<Json<ApiResponse<RateResponse>>, AppError> {
    let rate = rate_service::get_current(
        &state, &country, &provider, &currency
    ).await?;
    Ok(Json(ApiResponse::ok(rate)))
}
```

Con auth + scope guard:

```rust
pub async fn get_rate_authed(
    State(state): State<AppState>,
    Path(p): Path<RatePath>,
    AuthApiKey(ctx): AuthApiKey,    // extractor que valida X-Api-Key
) -> Result<Json<ApiResponse<RateResponse>>, AppError> {
    ensure_country_allowed(&ctx, &p.country)?;
    // ...
}
```

Con body JSON:

```rust
pub async fn create_key(
    State(state): State<AppState>,
    UserAuth(user): UserAuth,
    Json(payload): Json<CreateKeyPayload>,
) -> Result<(StatusCode, Json<ApiResponse<CreateKeyResponse>>), AppError> {
    let result = api_key_service::create(&state, user.id, payload).await?;
    Ok((StatusCode::CREATED, Json(ApiResponse::ok(result))))
}
```

## Routers (composición)

Cada módulo expone `router()` que arma su sub-router; `main.rs` los `merge`:

```rust
// src/v1/mod.rs
pub fn router() -> Router<AppState> {
    Router::new()
        .route("/v1", get(root::info))
        .route("/v1/countries", get(countries::list))
        .route("/v1/{country}", get(countries::providers))
        .route("/v1/{country}/{provider}", get(rates::get_all))
        .route("/v1/{country}/{provider}/{currency}", get(rates::get_one))
        .route("/v1/{country}/{provider}/{currency}/history", get(history::get))
        .layer(middleware::from_extractor::<AuthApiKey>())  // aplica a todas las rutas above
        .layer(middleware::from_fn_with_state(state.clone(), quota::guard))
}
```

`Router<AppState>` es genérico sobre el state hasta que se hace `.with_state(...)`.

## Manejo de errores

Tipo único `AppError` con `thiserror`, implementa `IntoResponse` para mapear a HTTP problem+json:

```rust
use axum::{response::{IntoResponse, Response}, http::StatusCode, Json};
use serde_json::json;

#[derive(thiserror::Error, Debug)]
pub enum AppError {
    #[error("not found: {0}")]
    NotFound(String),
    #[error("provider error: {0}")]
    Provider(#[from] ProviderError),
    #[error("db error")]
    Db(#[from] sqlx::Error),
    #[error("cache error")]
    Cache(#[from] redis::RedisError),
    #[error("unauthorized")]
    Unauthorized,
    #[error("forbidden: {0}")]
    Forbidden(String),
    #[error("quota exceeded, retry after {retry_after_s}s")]
    QuotaExceeded { retry_after_s: u64 },
    #[error("validation: {0}")]
    Validation(String),
    #[error("internal")]
    Internal(#[from] anyhow::Error),
}

impl IntoResponse for AppError {
    fn into_response(self) -> Response {
        let (status, type_uri, title, detail, retry_after) = match &self {
            AppError::NotFound(d) => (
                StatusCode::NOT_FOUND, "not-found", "Not Found", d.clone(), None
            ),
            AppError::Unauthorized => (
                StatusCode::UNAUTHORIZED, "unauthorized", "Unauthorized",
                "missing or invalid credentials".into(), None
            ),
            AppError::Forbidden(d) => (
                StatusCode::FORBIDDEN, "forbidden", "Forbidden", d.clone(), None
            ),
            AppError::QuotaExceeded { retry_after_s } => (
                StatusCode::TOO_MANY_REQUESTS, "quota-exceeded", "Quota Exceeded",
                "daily/monthly quota exceeded".into(), Some(*retry_after_s)
            ),
            AppError::Validation(d) => (
                StatusCode::BAD_REQUEST, "validation", "Validation Error", d.clone(), None
            ),
            AppError::Db(_) | AppError::Cache(_) | AppError::Internal(_) => {
                tracing::error!(error = ?self, "internal error");
                (StatusCode::INTERNAL_SERVER_ERROR, "internal", "Internal Server Error",
                 "an internal error occurred".into(), None)
            }
            _ => (StatusCode::BAD_GATEWAY, "upstream", "Bad Gateway",
                  self.to_string(), None),
        };

        let body = Json(json!({
            "type": format!("https://api.dolaraldia.com/errors/{type_uri}"),
            "title": title,
            "status": status.as_u16(),
            "detail": detail,
            "retry_after_s": retry_after,
        }));

        let mut resp = (status, body).into_response();
        if let Some(s) = retry_after {
            resp.headers_mut().insert("Retry-After", s.to_string().parse().unwrap());
        }
        resp.headers_mut().insert("Content-Type", "application/problem+json".parse().unwrap());
        resp
    }
}
```

## Configuración (`config.rs`)

Una sola struct `Config` cargada al inicio. `.env.example`:

```
PORT=8181
DATABASE_URL=postgres://user:pass@localhost:5432/exchange_rates
REDIS_URL=redis://localhost:6379
DB_MAX_CONNECTIONS=10
JWT_SECRET=change-me-32-bytes-min
JWT_ACCESS_TTL_SECONDS=900
JWT_REFRESH_TTL_SECONDS=2592000
SCHEDULER_ENABLED=true
ALLOWED_ORIGINS=*
RUST_LOG=info,exchange_rate_api=debug
TZ=America/Caracas
JSON_LOGS=false
OTLP_ENDPOINT=http://localhost:4317
```

```rust
#[derive(Clone, Debug)]
pub struct Config {
    pub port: u16,
    pub database_url: String,
    pub redis_url: String,
    pub db_max_connections: u32,
    pub jwt_secret: String,
    pub jwt_access_ttl: Duration,
    pub jwt_refresh_ttl: Duration,
    pub scheduler_enabled: bool,
    pub allowed_origins: Vec<String>,
    pub json_logs: bool,
    pub otlp_endpoint: Option<String>,
}

impl Config {
    pub fn from_env() -> anyhow::Result<Self> {
        Ok(Self {
            port: std::env::var("PORT").unwrap_or_else(|_| "8181".into()).parse()?,
            database_url: std::env::var("DATABASE_URL")?,
            // ... etc
        })
    }
}
```

## Versionado API

- Rutas montadas bajo `/v1/...`. Breaking changes → `/v2/...` en paralelo (otro `Router`).
- Header de respuesta `X-Api-Version: 1` agregado vía middleware.

## CORS

`tower_http::cors::CorsLayer` con whitelist desde env `ALLOWED_ORIGINS`:

```rust
let cors = if cfg.allowed_origins.contains(&"*".to_string()) {
    CorsLayer::permissive()
} else {
    CorsLayer::new()
        .allow_origin(cfg.allowed_origins.iter().map(|s| s.parse().unwrap()).collect::<Vec<_>>())
        .allow_methods([Method::GET, Method::POST, Method::PATCH, Method::DELETE])
        .allow_headers([header::AUTHORIZATION, header::CONTENT_TYPE, "x-api-key".parse().unwrap()])
};
```

## Health checks

```rust
async fn live() -> &'static str { "ok" }

async fn ready(State(state): State<AppState>) -> Result<Json<Value>, StatusCode> {
    let db_ok = sqlx::query("SELECT 1").execute(&state.db).await.is_ok();
    let mut redis = state.redis.clone();
    let redis_ok: bool = redis::cmd("PING").query_async::<_, String>(&mut redis).await
        .map(|s| s == "PONG").unwrap_or(false);
    if db_ok && redis_ok {
        Ok(Json(json!({"status":"ok","db":db_ok,"redis":redis_ok})))
    } else {
        Err(StatusCode::SERVICE_UNAVAILABLE)
    }
}

pub fn health_router() -> Router<AppState> {
    Router::new()
        .route("/health/live", get(live))
        .route("/health/ready", get(ready))
}
```

## Diferencias clave con Actix (referencia para migración)

| Concepto | Actix | Axum |
|---|---|---|
| Handler return | `impl Responder` o `HttpResponse` | `impl IntoResponse` o tipos concretos |
| State | `web::Data<T>` | `State(t): State<T>` |
| Path | `web::Path<T>` | `Path(t): Path<T>` |
| Query | `web::Query<T>` | `Query(t): Query<T>` |
| Body JSON | `web::Json<T>` | `Json(t): Json<T>` |
| Error | `actix_web::ResponseError` | `axum::response::IntoResponse` |
| Middleware | `actix_web::middleware` o `wrap_fn` | `tower::Layer` / `axum::middleware::from_fn` |
| Server | `HttpServer::new(...).bind(...).run()` | `axum::serve(listener, app)` |
| Async runtime | `#[actix_web::main]` | `#[tokio::main]` |
| OpenAPI | `utoipa-actix-web` | `utoipa-axum` |

## Lo que NO cambia con Axum

- ORM: sqlx idéntico — ver [`03-orm.md`](03-orm.md).
- Cache: redis-rs idéntico — ver [`05-cache.md`](05-cache.md).
- Schema PG: idéntico — ver [`02-database.md`](02-database.md).
- Trait `ExchangeProvider`: idéntico — ver [`06-providers.md`](06-providers.md).
- Scheduler: idéntico (consume AppState) — ver [`07-scheduler.md`](07-scheduler.md).

## Skills aplicables

- [`axum-web-framework`](../../.agents/skills/axum-web-framework/SKILL.md) — patrones, extractors, layers.
- [`rust-best-practices`](../../.agents/skills/rust-best-practices/SKILL.md) — código idiomático.
- [`rest-api-design`](../../.agents/skills/rest-api-design/SKILL.md) — convenciones de endpoint design.
