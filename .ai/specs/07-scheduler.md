# Spec 07 — Scheduler (`tokio-cron-scheduler`)

> **Estado (2026-12-27):** los ejemplos son del diseño inicial, anterior a Axum (`web::Data`). El código real está en `src/scheduler/`.

## Objetivo

Disparar `provider.fetch()` automáticamente según `providers.schedule_cron`, manejar retries con backoff, registrar resultados en `rate_fetch_attempts`, persistir tasas, invalidar cache, emitir webhooks.

## Dependencias

```toml
tokio-cron-scheduler = "0.10"
chrono-tz = "0.9"  # para resolver timezone de cada provider
rand = "0.8"       # jitter en retry
```

## Bootstrap

```rust
pub async fn start(state: web::Data<AppState>) {
    let scheduler = JobScheduler::new().await.expect("scheduler init");

    // Carga inicial: lee providers activos de DB, registra un job por cada uno
    let providers = providers_repo::list_active(&state.db).await.expect("providers");

    for p in providers {
        let job = build_job_for_provider(&p, state.clone()).await;
        scheduler.add(job).await.expect("add job");
    }

    // Job de mantenimiento: recargar config cada 5 min
    let reload_job = Job::new_async("0 */5 * * * *", move |_, _| {
        let st = state.clone();
        Box::pin(async move { reload_jobs(st).await; })
    }).unwrap();
    scheduler.add(reload_job).await.expect("reload job");

    scheduler.start().await.expect("scheduler start");
}
```

## Job genérico por provider

```rust
async fn build_job_for_provider(p: &ProviderRow, state: web::Data<AppState>) -> Job {
    let cron = p.schedule_cron.clone().unwrap_or_else(|| default_cron_for(p));
    let provider_id = p.id;
    let provider_code = p.code.clone();

    Job::new_async(&cron, move |_uuid, _l| {
        let st = state.clone();
        let code = provider_code.clone();
        Box::pin(async move {
            run_fetch_with_retry(st, provider_id, code).await;
        })
    }).expect("build job")
}
```

## Loop de fetch + retry

```rust
async fn run_fetch_with_retry(state: web::Data<AppState>, provider_id: i64, code: String) {
    let policy = providers_repo::retry_policy(&state.db, provider_id).await.unwrap_or_default();
    let provider = match state.providers.get(&code) {
        Some(p) => p,
        None => { warn!(?code, "provider no registrado en binario"); return; }
    };

    // Lock distribuido en Redis (ver spec 05-cache.md)
    let _lock = match acquire_fetch_lock(&state.redis, provider_id).await {
        Some(g) => g,
        None => { debug!(?code, "fetch ya en curso por otro nodo"); return; }
    };

    for attempt in 1..=policy.max_attempts {
        let attempt_id = attempts_repo::start(&state.db, provider_id, attempt).await.ok();

        let ctx = build_fetch_context(&state.db, provider_id).await;
        let result = provider.fetch(&ctx).await;

        match result {
            Ok(rates) => {
                let inserted = persist_rates(&state.db, provider_id, &rates).await;
                invalidate_cache(&state.redis, &code, &rates).await;
                emit_webhooks(&state, provider_id, &rates).await;
                attempts_repo::complete_success(&state.db, attempt_id, inserted).await.ok();
                return;
            }
            Err(ProviderError::NoChange) => {
                attempts_repo::complete_no_change(&state.db, attempt_id).await.ok();
                if attempt < policy.max_attempts {
                    let delay = policy.delay_for_attempt(attempt);
                    info!(?code, attempt, ?delay, "no change; retry");
                    tokio::time::sleep(delay).await;
                    continue;
                }
                return;
            }
            Err(ProviderError::RateLimited { retry_after_s }) => {
                attempts_repo::complete_failed(&state.db, attempt_id, "rate_limited").await.ok();
                tokio::time::sleep(Duration::from_secs(retry_after_s)).await;
                continue;
            }
            Err(e) => {
                attempts_repo::complete_failed(&state.db, attempt_id, &e.to_string()).await.ok();
                if attempt < policy.max_attempts {
                    let delay = policy.delay_for_attempt(attempt);
                    warn!(?code, attempt, ?e, ?delay, "fetch failed; retry");
                    tokio::time::sleep(delay).await;
                    continue;
                }
                error!(?code, ?e, "fetch failed after max_attempts");
                emit_webhook_provider_failed(&state, provider_id, &e).await;
                return;
            }
        }
    }
}
```

### Política de reintentos configurable (`providers.retry_policy`) — implementado 2026-10-03

```json
{
  "max_attempts": 7,          // intentos por corrida programada
  "base_delay_s": 600,        // espera entre intentos (exacta con backoff=fixed)
  "max_delay_s": 600,         // tope para backoff exponencial
  "backoff": "fixed",         // "fixed" | "exponential" (default)
  "jitter": false,            // aleatorizar esperas (útil con varias réplicas)
  "retry_on_no_change": true  // seguir reintentando mientras la fuente devuelve lo ya almacenado
}
```

Campos ausentes toman el default (`3`, `60`, `900`, `exponential`, `true`, `true`). BCV usa la de arriba: dispara a las 16:00 y, mientras la página siga mostrando la tasa ya guardada (`NoChange`), reintenta cada 10 min hasta ~17:00. Un `429` respeta `Retry-After` independientemente del backoff. Editable en la fila del provider sin redeploy (el reload loop no hace falta: la política se lee en cada corrida).

### Calendario de publicación (`providers.calendar_policy`) — implementado 2026-10-03 (ADR 0013)

Cada tick programado consulta primero el calendario del provider en su hora local: si el día no es hábil (fuera de `business_days`, feriado con `skip_holidays`, o en `skip_dates`, salvo que esté en `extra_business_dates`) el tick termina como `SkippedNonBusinessDay` sin llamar a la fuente ni crear filas en `rate_fetch_attempts`. Si el calendario no se puede leer, el tick corre igual (fail-open). Seeds: BCV/BCRA/Banrep/Banxico L-V con feriados de su país; Binance y Dólar Promedio los 7 días.

## Reload dinámico

`POST /admin/scheduler/reload` (o el job interno cada 5 min) re-lee `providers` y:

- Agrega jobs para providers nuevos.
- Elimina jobs de providers desactivados.
- Recompila jobs cuyo `schedule_cron` cambió.

```rust
async fn reload_jobs(state: web::Data<AppState>) {
    let active = providers_repo::list_active(&state.db).await.expect("providers");
    let current_jobs = state.scheduler_jobs.lock().await;
    // diff y re-registrar lo que cambió
}
```

## Validity rules y horario por provider

Respetar `providers.validity_rule` (JSONB). El scheduler **dispara** según `schedule_cron`, pero la **vigencia** de la tasa publicada se calcula con `provider.validity_window(published_at)`.

Ejemplo VE BCV:
- `schedule_cron = "0 16 * * THU,FRI"` (timezone America/Caracas).
- Al publicar jueves 16:00 VE → `validity_window` retorna `valid_from=Vie 00:00, valid_until=Lun 07:59`.
- Al publicar viernes 16:00 VE → `validity_window` retorna `valid_from=Lun 08:00, valid_until=null` (hasta próxima publicación).

Detalle del motor declarativo en [13-domain-rules.md](13-domain-rules.md).

## Holidays

Antes de disparar un fetch programado, consultar `holidays` por `country_iso2`. Si la fecha actual es feriado, **saltar el job** (no hay publicación esperada).

```rust
let is_holiday = holidays_repo::is_holiday(&state.db, &p.country_iso2, today_in_tz).await?;
if is_holiday { return; }
```

## Configuración por env

```
SCHEDULER_ENABLED=true     # apagar en dev/CI sin scrappear
SCHEDULER_RELOAD_INTERVAL_S=300
SCHEDULER_LOCK_TTL_S=300
```

## Emisión de webhooks (resumen)

Tras persistir, comparar contra última tasa anterior:
- Si cambió → `rate.updated`.
- Si % cambio cruza umbral configurado por usuario → `rate.threshold_crossed`.
- Si todos los retries fallaron → `provider.fetch_failed`.

Detalle en [11-webhooks.md](11-webhooks.md).

## Tests

- Mock provider que devuelve `NoChange` 3 veces y luego `Ok` → verificar que se reintentó.
- Mock provider que devuelve `Network` error 5 veces con `max_attempts=3` → verificar 3 intentos y emisión de `provider.fetch_failed`.
- Two-node test: dos schedulers compitiendo por el lock → solo uno ejecuta.
