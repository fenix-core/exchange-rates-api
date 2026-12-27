# current-state.md — Qué existe HOY en el repo

> Snapshot del estado actual del código. Útil para que la IA distinga lo planeado (en `ROADMAP.md`) de lo construido. **Mantener actualizado al final de cada fase.**

Última actualización: **2026-12-27** (health y métricas #80, apagado ordenado #79, configuración tipada #82, `PROVIDERS_ENABLED` #84, circuit breaker #89, `APP_ROLE` #91, dependencias #94, Rust 1.101 / edición 2024 #95). Anteriores: 2026-12-22, webhooks self-service #76 y stream SSE #77; 2026-10-03, cierre de la Fase 1, PRs #53–#59 + ADR 0013 etapas 1 y 2.

## Resumen ejecutivo

API REST en Rust + **Axum 0.8** con persistencia en **PostgreSQL 19** (sqlx), cache in-memory o Redis-compatible, **scheduler** cron por provider con retries, lock distribuido y auditoría, **importador masivo** (CSV genérico + formatos nativos declarativos de cada banco central) y **6 providers en 4 países**. La Fase 1 (API libre funcional) está al 97 %: quedan 3 tareas (ver al final).

Fase 4 en curso: cuentas de usuario (`/auth/*`, JWT + refresh rotativo), API keys (`/me/keys`) con cuotas por plan/usuario/key sobre `/v1/*` (que sigue abierto sin key), rate limit por IP y `/me/usage`. RBAC normalizado en `/admin/*` (roles de staff con permisos; `ADMIN_API_TOKEN` como break-glass) y `/admin/users`. Faltan los flujos de email (verificación, recuperar contraseña). No hay planes, billing ni OpenAPI; el portal público vive en `exchange-rates-web` y la app de gestión en `exchange-rates-frontend` (el portal, aún sin desplegar); hay webhooks de admin y self-service (`/me/webhooks`) y un stream SSE de eventos (`/v1/events`).

## Stack (`Cargo.toml`)

- **HTTP**: `axum` 0.8 (feature `multipart`) + `tower` / `tower-http` (trace, CORS, request-id, compresión, timeout).
- **Runtime**: `tokio`; `async-trait`.
- **DB**: `sqlx` 0.9 (Postgres, migraciones embebidas, `rust_decimal`, `chrono`, `uuid`, `json`). `build.rs` fuerza recompilar cuando cambia `migrations/`.
- **Cache**: `redis` 1 (`ConnectionManager`) o backend in-memory propio.
- **Scheduler**: `tokio-cron-scheduler` 0.15, `rand` (jitter).
- **Importador**: `csv-async` (streaming), `tokio-stream`, `csv`, `calamine` 0.41 (XLS/XLSX/ODS, MIT).
- **Money**: `rust_decimal` en todo el flujo — nunca `f64` (ADR 0002). Los números JSON de upstream se leen con `serde_json` `raw_value`.
- **HTTP client**: `reqwest` (rustls); `scraper` para el HTML del BCV.
- **Errores / logs**: `thiserror`, `anyhow`, `tracing`.
- **Métricas**: `metrics` + `metrics-exporter-prometheus`.
- **Apagado**: `tokio-util` (`CancellationToken`, `TaskTracker`).

Crate **lib + 2 binarios**: `exchange-rate-api` (`serve` / `migrate`, `default-run`) y `importer` (CLI offline).

## Estructura de `src/`

```
src/
├── lib.rs / main.rs / routes.rs / app_state.rs / error.rs / models.rs
├── health.rs / metrics.rs / shutdown.rs  # probes, Prometheus, apagado ordenado
├── bin/importer.rs              # CLI de importación offline
├── config/                      # Reader tipado + AppConfig validado al arrancar (ADR 0015)
├── admin/                       # /admin/*: RBAC (access.rs) + break-glass ADMIN_API_TOKEN; imports, users, limits
├── auth/                        # Fase 4: password (argon2id), jwt, tokens, api_key, extractors, /auth + /me
├── v1/                          # root, sources (/v1/{country}), rates (genérico), history
├── services/
│   ├── rate_query.rs            # camino de lectura: cache → DB → fetch en vivo, promedios
│   ├── rate_store.rs            # puerto RateStore: PgRateStore / NullRateStore (sin DB)
│   └── rate_service.rs          # cambio vs previo, TTL de cache, persistencia, agregados
├── notifications/               # outbox, despachador, webhooks, SSE, protección SSRF
├── providers/
│   ├── mod.rs                   # ProviderDescriptor + RateFetcher = ExchangeProvider; registry, RawRate, TradeSide
│   ├── catalog.rs               # fábrica por código (PROVIDERS_ENABLED)
│   ├── resilience.rs            # circuit breaker + métricas por llamada
│   ├── http.rs                  # cliente común, mapeo 429/403, Decimal exacto
│   ├── validity.rs              # motor declarativo validity_rule (5 tipos)
│   ├── ve/{bcv, binance_p2p, dolar_promedio}.rs
│   ├── ar/bcra.rs  co/banrep.rs  mx/banxico.rs
├── scheduler/{mod,job}.rs       # jobs cron por provider, reload loop, retries, lock
├── importer/{mod,native_parser}.rs
├── repository/                  # rates, providers, currencies, holidays, attempts, bulk_*
├── cache/  db/
└── test_support.rs              # fixtures de tests (cfg(test))
```

## Providers

| Código | Ruta | Fuente | Monedas | Notas |
|---|---|---|---|---|
| `ve_bcv` | `/v1/ve/bcv` | HTML bcv.org.ve | USD EUR CNY RUB TRY | reporta fecha valor → `published_at` = día hábil anterior 16:00, `valid_from` = fecha valor 08:00 |
| `ve_binance_p2p` | `/v1/ve/binance` | API P2P de Binance | USDT (`buy`/`sell`) | media top-20 + mediana; nunca fetch desde requests |
| `ve_dolar_promedio` | `/v1/ve/promedio` (alias `/average`) | derivado: proveedores de VE con `affects_average` (hoy BCV + Binance compra) | USD | `contributing_sources` auditable; `?promedio=true` lo agrega a cualquier ruta |
| `ar_bcra` | `/v1/ar/bcra` | API BCRA v4, variable 5 (A3500) | USD | ventana de 10 días |
| `co_banrep` | `/v1/co/banrep` | datos.gov.co TRM | USD | `published_at` = `vigenciadesde` |
| `mx_banxico` | `/v1/mx/banxico` | API SIE (FIX SF43718) | USD | solo con `BANXICO_TOKEN`; no verificado en vivo |

## Endpoints

| Endpoint | Notas |
|---|---|
| `GET /`, `GET /v1` | info + catálogo de rutas (derivado del registry) |
| `GET /health/live`, `GET /health/ready` | proceso vivo / DB y cache responden y no está drenando (503 si no); fuera de `/v1`, sin cuota |
| `GET /metrics` | Prometheus, solo en el puerto interno `METRICS_PORT` (apagado por defecto) |
| `GET /v1/{country}` | providers del país |
| `GET /v1/{country}/{provider}[/{currency}]` | tasa **en vigor** (default) o `?next=true` la próxima ya publicada; cache → DB → fetch en vivo (si el provider lo permite); `?trade_side=` en Binance |
| `GET /v1/{country}/holidays` | feriados nacionales del año (`?year=`) |
| `GET /v1/public/widget/{country}/{provider}` | widget: JSON compacto o tarjeta HTML para `<iframe>` (`?format=html`, `?currencies=`, `theme`, `lang`); `max-age=300` + `stale-while-revalidate` |
| `GET /v1/{country}/{provider}/{currency}/history` | `from`/`to`, `granularity` raw/daily/weekly/monthly, `skip`/`limit` + `total` |
| `GET /v1/events` | stream SSE de `rate.published` / `rate.effective` / `provider.fetch_failed`; filtros `provider`, `country`, `currency`, `events`; replay con `Last-Event-ID` |
| `POST /auth/register\|login\|refresh\|logout` | cuentas (requiere `JWT_SECRET` + DB); access token 15 min + refresh rotativo |
| `GET /me`, `GET\|POST /me/keys`, `DELETE /me/keys/{id}` | perfil y API keys `xrk_{env}_{prefix}_{secret}` (la key completa se muestra una vez) |
| `GET /me/usage` | plan, trial, uso hoy/mes vs límites, historial por key |
| `GET\|POST /me/webhooks`, `GET\|DELETE /me/webhooks/{id}`, `GET /me/webhooks/{id}/deliveries`, `POST /me/webhooks/{id}/test` | webhooks propios (uuid, tope por usuario, protección SSRF) |
| `GET /admin/plans`, `PUT /admin/plans/{code}`, `PUT /admin/users/{id}/limits`, `PUT /admin/api-keys/{id}/limits` | límites configurables |
| `GET /admin/me`, `GET /admin/roles`, `GET /admin/users[/{id}]`, `PUT /admin/users/{id}/status\|role`, `GET\|PUT /admin/users/{id}/staff-roles` | administración de cuentas y RBAC |
| `POST /admin/providers/{code}/import` | multipart; CSV/TSV/PSV/TXT o `native` (versionado); 202 + job en background |
| `GET /admin/imports/{id}` | estado del job |

Errores en RFC 7807 problem+json. Valores monetarios como string. Respuestas con `published_at` / `value_date` / `valid_from` (`timestamp` = compatibilidad `/v1`), `ETag` + `Cache-Control` y `304` con `If-None-Match`.

## Base de datos (`migrations/`)

Schema `app`, 4 roles (`_migration`, `_app`, `_readonly`, `_public`). Tablas: `countries`, `currencies` (`code` VARCHAR(10)), `providers`, `provider_currencies`, `rates` (con `trade_side` mid/buy/sell, único por provider+moneda+`published_at`+lado), `rate_fetch_attempts`, `holidays` (con recurrencia anual `yearly_fixed` / `easter_offset`; VE como reglas desde 2025), `bulk_imports`, `bulk_format_versions` (BCV v1 = XLS trimestral, BCRA v1 = `com3500.xls`, Banrep v1 = CSV de la TRM). Seeds: VE, AR, CO, MX con sus providers.

## Scheduler

Un job cron por provider activo con `schedule_cron` (hora local del país) y con implementación en el binario; un reload loop re-sincroniza cada `SCHEDULER_RELOAD_INTERVAL_S`. Cada tick: respeta `calendar_policy` (días hábiles, feriados del país, fechas excluidas — en días no hábiles se salta sin llamar a la fuente), lock `lock:fetch:{providers_id}` (SET NX EX), `previous_hashes` para `NoChange`, reintentos según `retry_policy` (backoff fijo o exponencial, jitter, reintentar o no ante `NoChange`), una fila en `rate_fetch_attempts` por intento, persistencia con ventana de validez y fecha de publicación real, invalidación de cache y recálculo de agregados.

## Notificaciones (ADR 0013)

Outbox `domain_events` (`rate.published`, `rate.effective` diferido a `valid_from`, `provider.fetch_failed`) escrito en la misma transacción que la tasa. Un despachador (cada `NOTIFICATIONS_POLL_INTERVAL_S`, seguro con varias réplicas) aplica la política de canales — global (`notification_settings`) con override por proveedor (`providers.notification_policy`) e intersección con los canales disponibles — y entrega **webhooks** firmados (HMAC spec 11, secreto derivado de `WEBHOOK_SIGNING_KEY`, reintentos hasta `dead_letter`). Administración en `/admin/notification-policy`, `/admin/providers/{code}/notification-policy` y `/admin/webhooks`. Los usuarios gestionan sus propios webhooks en `/me/webhooks` (tope `WEBHOOKS_MAX_PER_USER`; protección SSRF al crear y al entregar, sin redirecciones). Los eventos que la política envía a `sse` quedan `streamable` y cada réplica los reparte en `GET /v1/events` leyendo el outbox cada `SSE_POLL_INTERVAL_S`, sin broker. Push y canales de difusión (Telegram, Discord, Slack, email): etapas siguientes.

## Operación (ADR 0015)

- **Configuración**: `AppConfig` se lee una vez y se valida al arrancar; con valores inválidos el proceso termina con la lista completa. `APP_MODE`: `auto` (default, puede degradar), `persistent` (producción: DB, migraciones y cache externa obligatorias) o `stateless`.
- **Roles**: `APP_ROLE` = `all` (default), `api` (HTTP + SSE, escalable) o `worker` (scheduler + despachador, uno solo; sirve únicamente `/health/*`).
- **Proveedores**: `PROVIDERS_ENABLED` elige cuáles se registran. Cada uno va envuelto en un circuit breaker que se abre tras `PROVIDER_CIRCUIT_THRESHOLD` fallas seguidas o ante un 429.
- **Apagado**: SIGTERM/SIGINT cierra los streams, drena HTTP, espera las tareas de fondo y vuelca el uso de API keys dentro de `SHUTDOWN_GRACE_PERIOD_S`.

## Tests y CI

- `cargo test` → unitarias (sin servicios externos).
- `cargo test -- --ignored` → `#[sqlx::test]` + Redis (≈ 90 tests): repos, servicio, scheduler, importador, endpoints, admin. Requiere un cluster bootstrapeado con `.github/ci/test-db-roles.sql`.
- `LIVE_PROVIDER_TESTS=1` → llamadas reales a BCRA, TRM, Binance (y Banxico con token).
- CI (`.github/workflows/ci.yaml`): job `Build and Test` (build + tests + `clippy --all-targets -D warnings`, bloqueante) + job `Integration Tests` con servicios Postgres 19 y Redis 8 + job `Dependency licenses and advisories` (`cargo deny check licenses advisories` con [`deny.toml`](../../deny.toml); **solo advertencia**, no bloquea). Rust fijado en `rust-toolchain.toml` (lo usan CI, los builders Docker y el rustup local); actions e imágenes con versión exacta, cache `Swatinem/rust-cache`, runs de PR cancelados por un push nuevo. `cargo fmt --check` queda comentado hasta el PR que formatee el código.
- `.github/workflows/docker.yaml`: build sin push de las imágenes alpine y debian cuando cambian `docker/*.Dockerfile`, `Cargo.toml` o `Cargo.lock` (en `main` además calienta la cache que reutiliza el publish).
- `.github/workflows/publish.yaml` (release publicado): reutiliza `ci.yaml` (`workflow_call`) y luego construye y pushea a Docker Hub un job por variante (debian → `vX.Y.Z` + `latest`; alpine → `vX.Y.Z-alpine` + `alpine`), `linux/amd64` (Intel/Ryzen, Linux/Windows, VPS Contabo). GHCR (spec 14) sigue pendiente.

## Configuración nueva (además de `DB_*` / `CACHE_*`)

`APP_MODE`, `APP_ROLE`, `PROVIDERS_ENABLED`, `PROVIDER_CIRCUIT_THRESHOLD`, `PROVIDER_CIRCUIT_COOLDOWN_S`, `METRICS_PORT`, `SHUTDOWN_GRACE_PERIOD_S`, `PROBLEM_TYPE_BASE_URL`, `SSE_*`, `WEBHOOKS_MAX_PER_USER`, `WEBHOOK_ALLOW_PRIVATE_TARGETS`, `SCHEDULER_ENABLED`, `SCHEDULER_RELOAD_INTERVAL_S`, `SCHEDULER_LOCK_TTL_S`, `ADMIN_API_TOKEN`, `IMPORT_SPOOL_DIR`, `BANXICO_TOKEN`, `BINANCE_P2P_TRANS_AMOUNT`, `NOTIFICATIONS_ENABLED`, `NOTIFICATIONS_POLL_INTERVAL_S`, `WEBHOOK_SIGNING_KEY`, `WEBHOOK_TIMEOUT_S`, `WEBHOOK_ALLOW_HTTP`, `JWT_SECRET`, `JWT_ACCESS_TTL_S`, `JWT_REFRESH_TTL_DAYS`, `API_KEY_ENV`, `API_KEYS_MAX_PER_USER`, `RATE_LIMIT_ANON_PER_MIN`, `RATE_LIMIT_AUTH_PER_MIN`, `TRUSTED_PROXY_HOPS`. Documentadas en `README.md`, `docker/env_template.env`, compose y Dockerfiles.

## Infraestructura en producción (docs 2026-10-18; endpoints reverificados 2026-12-27)

Contabo Cloud VPS 20 + Cloudflare; `https://rates-api.jeaninformatico.com/` detrás de nginx-proxy-manager (ADR 0010). Traefik interno, réplicas y `deploy.sh` (docker-rollout) listos en `exchange-rates-stack` (#2, 2026-10-18), pendientes de activar en el VPS: instalar docker-rollout, apuntar NPM a `exchange-rates_traefik:8181|3000` y el target de `backup-stack`. Postgres en producción: pendiente de habilitar con este código.

Últimos releases: API `0.0.025`, web `0.0.006`, app de gestión `0.0.004` (fijados en el stack `0.0.1`). La versión desplegada de la API es anterior: `/v1/ve/bcv/usd/history` responde **502** (sin persistencia) y `/v1/public/widget/ve/bcv` responde **404** (anterior a #67). Ambos bloquean tareas de la Fase 2 (gráfico histórico y snippet del widget).

Imágenes: Docker Hub `fenixcoreenterprises/exchange-rates-api` ([ADR 0014](../decisions/0014-container-registry-docker-hub.md)).

## Frontend web (Fase 2)

Repo separado [`fenix-core/exchange-rates-web`](https://github.com/fenix-core/exchange-rates-web) — Nuxt 4 SSR + SPA (ADR 0001 del repo web). Desde 2026-10-10: dashboard Venezuela (BCV, Binance P2P, Dólar Promedio, brecha), calculadora mixta (`100$ + 1000Bs`), BFF Nitro cacheado, captcha Turnstile/reCAPTCHA y slots AdSense activables por `.env`, imagen publicada a Docker Hub en cada Release. Release `0.0.006`; aún sin desplegar. Detalle en [`../checklists/fase-2-web-frontend-ads.md`](../checklists/fase-2-web-frontend-ads.md).

## App de gestión

Repo separado [`fenix-core/exchange-rates-frontend`](https://github.com/fenix-core/exchange-rates-frontend) — Nuxt 4 (SPA + BFF Nitro). Login, usuarios (suspender, banear, roles, límites), roles (solo lectura), planes, webhooks y política global de notificaciones. Requiere API `0.0.020` o posterior. Release `0.0.004`; servicio opcional `frontend` (perfil `admin`) en `exchange-rates-stack`.

## Pendiente de la Fase 1

1. **Formato nativo MX/Banxico**: los exports oficiales requieren token; usar el importador genérico mientras tanto.
2. **Verificación manual Binance**: contrastar con la app.
3. **Etapa 2b de notificaciones** (Telegram, Discord, Slack, email, RSS): diferida por decisión 2026-10-03.

## Próximo paso esperado

Desplegar la versión actual de la API (desbloquea `/history` y el widget) y la web (imágenes ya publicadas; falta el VPS), luego solicitar AdSense. Ver pendientes en [`../checklists/fase-2-web-frontend-ads.md`](../checklists/fase-2-web-frontend-ads.md).
