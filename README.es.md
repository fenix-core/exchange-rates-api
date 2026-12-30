Español | [English](./README.md)

# ExchangeRate API

API RESTful de alto rendimiento para consultas de tasas de cambio multi-país (BCV, BCRA, Banrep, etc.) con persistencia, caché, scheduler, autenticación y planes de suscripción.

> La documentación del proyecto vive en [`.ai/`](.ai/). Empezar por [`.ai/README.md`](.ai/README.md) para el panorama completo (specs, ADRs, playbooks).

## Stack

Rust + Axum + PostgreSQL + Redis + Traefik. Ver [`.ai/context/current-state.md`](.ai/context/current-state.md) para el stack completo.

## Setup local (una vez por clone)

Activar los git hooks versionados (`.githooks/pre-push` bloquea pushes directos a `main` per [ADR 0011](https://github.com/fenix-core/exchange-rates-stack/blob/main/.ai/decisions/0011-pr-and-branch-conventions.md) — regla cero):

```bash
git config core.hooksPath .githooks
```

Verificar:

```bash
git config --get core.hooksPath   # esperado: .githooks
```

Branch Protection en GitHub es paid-only en repos privados (incompatible con [ADR 0007](https://github.com/fenix-core/exchange-rates-stack/blob/main/.ai/decisions/0007-only-free-tools.md) — solo herramientas free), por eso este hook client-side es el fallback gratis. Detalles en [`.githooks/README.md`](.githooks/README.md).

## Variables de entorno

Cargadas desde `.env` y validadas una vez al arrancar ([ADR 0015](.ai/decisions/0015-typed-validated-config.md)): sin definir o vacía → el default de abajo; definida pero inválida (número, booleano, enum, origen o secreto demasiado corto) → el proceso termina listando **todas** las variables con problemas. Los booleanos aceptan `Y/N`, `YES/NO`, `TRUE/FALSE`, `T/F`, `1/0`, `ON/OFF`. Los secretos (`DB_URL`, `CACHE_URL`, `*_PASSWORD`, `JWT_SECRET`, `ADMIN_API_TOKEN`, `WEBHOOK_SIGNING_KEY`, `BANXICO_TOKEN`) también aceptan `*_FILE` (ruta de docker secret), que tiene prioridad sobre el valor plano. Mínimas para correr local:

| Variable | Default | Descripción |
|---|---|---|
| `APP_MODE` | `auto` | `auto`: usa la base de datos / caché externa si están configuradas y sigue degradado si no responden. `persistent` (producción): la base de datos es obligatoria y base, migraciones y caché externa deben responder al arrancar, o el proceso termina. `stateless`: ignora cualquier base de datos. |
| `APP_ROLE` | `all` | Cargas de este proceso. `all`: API HTTP + tareas de fondo. `api`: API HTTP, stream SSE y guardado del uso de API keys — sin scheduler ni dispatcher de webhooks (escalar a N réplicas). `worker`: fetches programados + dispatcher de webhooks; el HTTP sirve solo `/health/*` (uno solo; requiere base de datos). |
| `PORT` | `8181` | Puerto de escucha |
| `ALLOWED_ORIGINS` | `*` | Orígenes CORS permitidos (orígenes completos separados por coma, p. ej. `https://example.com`; sin definir o `*` = allow-all, solo dev) |
| `PROBLEM_TYPE_BASE_URL` | `https://api.dolaraldia.com/errors` | Prefijo del URI `type` RFC 7807 en las respuestas de error |
| `RUST_LOG` | `info` | Filtro de log de tracing |
| `TZ` | `America/Caracas` | Timezone del servidor |
| `DB_URL` | *(vacío)* | DSN completo. Tiene prioridad sobre las partes discretas `DB_*`. |
| `DB_TYPE` | `postgres` | Scheme usado al armar la URL desde partes (`postgres`, `mysql`, `sqlite`, …) |
| `DB_HOST` | `localhost` | Host de la DB |
| `DB_PORT` | `5432` | Puerto de la DB |
| `DB_NAME` | `postgres` | Nombre de la base |
| `DB_USER` | `postgres` | Usuario de la DB |
| `DB_PASSWORD` | `postgres` | Password (evitar caracteres especiales — si los tiene, setear `DB_URL` directo con percent-encoding) |
| `DB_PASSWORD_FILE` | *(vacío)* | Path a un archivo con el password de DB (patrón docker secrets). Si está seteada y el archivo es leíble, tiene prioridad sobre `DB_PASSWORD`. Se hace trim del whitespace final. |
| `DB_MAX_CONNECTIONS` | `10` | Tamaño del pool |
| `DB_ACQUIRE_TIMEOUT_SECS` | `5` | Timeout de adquisición del pool |
| `DB_MIGRATE` | `Y` | Aplica migraciones pendientes al arrancar `serve`. Setear `N` para saltarlas y correr `exchange-rate-api migrate` bajo demanda. |
| `DB_MIGRATE_URL` | *(vacío)* | DSN completo del rol privilegiado de migraciones (DDL). Tiene prioridad sobre las partes `DB_MIGRATE_*`. |
| `DB_MIGRATE_USER` | *(vacío)* | Usuario DDL (típicamente `exchange_rates_migration`). Si está vacío, se reusa el `DB_USER` runtime para migraciones (modo single-role, solo dev/tests). |
| `DB_MIGRATE_PASSWORD` | *(vacío)* | Password del usuario DDL. |
| `DB_MIGRATE_PASSWORD_FILE` | *(vacío)* | Path al archivo con el password DDL. Misma semántica de prioridad que `DB_PASSWORD_FILE`. |
| `CACHE_IS_EXTERNAL` | `N` | Si `Y`, conecta a un cache externo (Redis o compatible: Valkey, DragonflyDB, KeyDB). Si `N` (default), usa el `InMemoryCache` in-process. |
| `CACHE_URL` | *(vacío)* | DSN completo del cache. Tiene prioridad sobre las partes discretas. |
| `CACHE_TYPE` | `redis` | Scheme usado al armar la URL desde partes |
| `CACHE_HOST` | *(vacío)* | Host del cache (requerido cuando `CACHE_IS_EXTERNAL=Y` y `CACHE_URL` está vacío) |
| `CACHE_PORT` | `6379` | Puerto del cache |
| `CACHE_USER` | *(vacío)* | Usuario del cache (suele estar vacío en Redis) |
| `CACHE_PASSWORD` | *(vacío)* | Password — misma nota de percent-encoding que `DB_PASSWORD` |
| `CACHE_PASSWORD_FILE` | *(vacío)* | Path al archivo con el password del cache. Misma semántica de prioridad que `DB_PASSWORD_FILE`. |
| `CACHE_MEMORY_CLEANUP_INTERVAL_SECS` | `60` | Backend in-memory: cada cuánto la tarea de limpieza barre entradas vencidas |
| `SCHEDULER_ENABLED` | `Y` | Cuando es truthy (`Y`/`YES`/`TRUE`/`T`/`1`), el executor de `tokio-cron-scheduler` arranca al boot. Setear a cualquier otro valor para runs de dev/CI que no deben scrapear providers upstream. |
| `SCHEDULER_RELOAD_INTERVAL_S` | `300` | Cada cuántos segundos el scheduler re-sincroniza sus jobs con la tabla `providers` (providers nuevos / desactivados, cambios de cron). Debe ser entero positivo; valores no positivos o no parseables caen al default. |
| `SCHEDULER_LOCK_TTL_S` | `300` | TTL (segundos) del lock por provider `lock:fetch:{providers_id}` que se toma en el cache antes de cada fetch programado, para que una sola réplica haga el fetch por tick. |
| `ADMIN_API_TOKEN` | *(vacío)* | Bearer token break-glass (≥ 32 caracteres) para `/admin/*` con todos los permisos; se usa para asignar los primeros roles de staff. Los usuarios de staff se autentican con su propio access token (RBAC). Las rutas admin se montan cuando está definido o cuando las cuentas están activas. |
| `PROVIDERS_ENABLED` | *(todos)* | Códigos de proveedor a registrar, separados por coma (`ve_bcv`, `ve_binance_p2p`, `ve_dolar_promedio`, `ar_bcra`, `co_banrep`, `mx_banxico`). Sin definir, vacío o `all` = todos los que tengan su configuración (Banxico necesita `BANXICO_TOKEN`). Un código desconocido, o un proveedor nombrado sin su configuración, frena el arranque. |
| `PROVIDER_CIRCUIT_THRESHOLD` | `5` | Fallas seguidas de una fuente (red, parseo, cambio de esquema) que abren su circuit breaker; un `429` lo abre de inmediato. Abierto, las llamadas fallan al instante en vez de esperar el timeout. `0` = breaker apagado. |
| `PROVIDER_CIRCUIT_COOLDOWN_S` | `60` | Cuánto rechaza llamadas un circuito abierto (o el `Retry-After` de la fuente, si es mayor); después una llamada de prueba decide si se cierra. |
| `BANXICO_TOKEN` | *(vacío)* | Token de la API SIE de Banxico ([registro gratuito](https://www.banxico.org.mx/SieAPIRest/service/v1/token)). Vacío → el provider MX/Banxico no se registra. |
| `BINANCE_P2P_TRANS_AMOUNT` | `10000` | Monto de referencia en VES para la búsqueda de Binance P2P (anuncios que un usuario común puede tomar). Subirlo a medida que se devalúa el bolívar. |
| `NOTIFICATIONS_ENABLED` | `Y` | Ejecuta el despachador de notificaciones (outbox → canales, ADR 0013). |
| `NOTIFICATIONS_POLL_INTERVAL_S` | `10` | Cada cuánto el despachador busca eventos y entregas pendientes. |
| `WEBHOOK_SIGNING_KEY` | *(vacío)* | Clave maestra (≥ 32 caracteres) de la que se deriva el secreto de firma de cada suscripción. Vacía → canal webhook desactivado. |
| `WEBHOOK_TIMEOUT_S` | `10` | Timeout de cada POST de webhook. |
| `WEBHOOK_ALLOW_HTTP` | `N` | Aceptar URLs `http://` (solo desarrollo). |
| `WEBHOOK_ALLOW_PRIVATE_TARGETS` | `N` | Permitir que `/me/webhooks` apunte a direcciones loopback/privadas — desactiva la protección SSRF (solo desarrollo). |
| `WEBHOOKS_MAX_PER_USER` | `5` | Suscripciones `/me/webhooks` activas por usuario. |
| `SSE_ENABLED` | `Y` | Sirve `GET /v1/events` y enruta eventos al canal `sse` (requiere base de datos y `NOTIFICATIONS_ENABLED`). |
| `SSE_POLL_INTERVAL_S` | `2` | Cada cuánto cada réplica lee del outbox los eventos nuevos para el stream. |
| `SSE_MAX_CONNECTIONS` | `1000` | Streams abiertos por réplica. |
| `SSE_MAX_CONNECTIONS_PER_IP` | `5` | Streams abiertos por IP de cliente y réplica (429 al superarlo). |
| `SSE_REPLAY_HOURS` | `24` | Hasta cuándo atrás puede reanudar una reconexión con `Last-Event-ID`. |
| `SHUTDOWN_GRACE_PERIOD_S` | `8` | Ante SIGTERM/SIGINT: deja de aceptar conexiones, cierra los streams de eventos, termina los requests y ticks en curso y vuelca el uso de las API keys, dentro de estos segundos. Mantenerlo por debajo del timeout de parada del orquestador (Docker: 10 s por defecto; el compose incluido usa `stop_grace_period: 15s`). |
| `METRICS_PORT` | *(vacío)* | Sirve `GET /metrics` de Prometheus en este puerto (p. ej. `9464`), separado de `PORT` para que el proxy de borde nunca lo exponga. Vacío → métricas apagadas. Series: `http_requests_total` / `http_request_duration_seconds` (por método, plantilla de ruta y status), `rates_cache_lookups_total`, `provider_fetches_total` / `provider_fetch_duration_seconds` (corridas programadas), `provider_calls_total` / `provider_call_duration_seconds` / `provider_circuit_open` (cada llamada a la fuente), `quota_exceeded_total` (429 de API keys por cuota), `notification_events_dispatched_total`, `webhook_deliveries_total`, `sse_connections`. |
| `JWT_SECRET` | *(vacío)* | Secreto HS256 (≥ 32 bytes) de los access tokens. Vacío o más corto, o sin base de datos → `/auth/*` y `/me/*` no se montan. |
| `JWT_ACCESS_TTL_S` | `900` | Duración del access token (segundos). |
| `JWT_REFRESH_TTL_DAYS` | `30` | Duración del refresh token (días); rota en cada uso. |
| `API_KEY_ENV` | `live` | `live` o `test`, incluido en las API keys nuevas (`xrk_{env}_{prefix}_{secret}`). |
| `API_KEYS_MAX_PER_USER` | `10` | API keys activas que puede tener un usuario. |
| `RATE_LIMIT_ANON_PER_MIN` | `0` | Requests anónimos a `/v1/*` por IP de cliente por minuto (`0` = apagado). Los que llevan `X-Api-Key` usan las cuotas del plan. |
| `RATE_LIMIT_AUTH_PER_MIN` | `20` | Requests a `/auth/register\|login\|refresh\|logout` por IP de cliente por minuto (`0` = apagado). |
| `RATE_LIMIT_LOGIN_PER_ACCOUNT` | `20` | Intentos fallidos de `/auth/login` por cuenta cada 15 minutos, desde cualquier IP (`0` = apagado). Al superarlo, 429 aunque la contraseña sea correcta. Una IP desde la que la cuenta entró en los últimos 30 días lleva su propio contador, para que un ataque no bloquee al dueño. |
| `TRUSTED_PROXY_HOPS` | `0` | Reverse proxies delante de la API; la IP del cliente se lee de `X-Forwarded-For` a esa cantidad de saltos desde la derecha (NPM = 1, NPM + Traefik = 2). `0` = IP del socket. |
| `IMPORT_SPOOL_DIR` | *temp del sistema*`/exchange-rates-imports` | Directorio donde se guardan los uploads de importación mientras corre el job en segundo plano. |

Si `DB_URL` está vacío, o la base de datos no responde al arrancar, la API funciona **sin persistencia**: cada proveedor se consulta en vivo (Binance P2P incluido) y el resultado se cachea (BCV 15 min, BCRA/TRM 5 min, Binance 30 min, y nunca más allá del momento en que entra en vigencia una tasa ya publicada), y el Dólar Promedio se calcula al vuelo con los demás proveedores de VE. Las tasas se ubican en su línea de vigencia, así que las rutas sirven la tasa **vigente** con su tasa previa y `valid_from` / `valid_until` / `next_valid_from` (el BCV lee su libro trimestral oficial además de la portada, que ya muestra el viernes la tasa del lunes), y `?next=true` devuelve la publicada por adelantado (en el promedio: la próxima tasa de cada fuente, o la vigente si no tiene próxima; `404` si ninguna tiene). Sin histórico almacenado (`/history`), sin scheduler ni notificaciones. La conexión solo se intenta al arrancar: reiniciar cuando la base de datos esté disponible.

**Dos roles de DB** (defense-in-depth — ver [spec 02-database "Roles y schemas"](.ai/specs/02-database.md)):
- `exchange_rates_app` — runtime CRUD (`DB_URL` / `DB_USER`). Sin DDL.
- `exchange_rates_migration` — migraciones / DDL (`DB_MIGRATE_URL` / `DB_MIGRATE_USER`). Solo durante deploy/boot.

**Docker secrets** — al correr bajo docker-compose, el servicio `rest-api` monta `postgres_app_password`, `postgres_migration_password` y `redis_password` en `/run/secrets/*`, y setea las variables `*_FILE` para leerlos. Esto evita duplicar los passwords entre `.env` y `docker/secrets/*.txt`. Las variables `*_PASSWORD` quedan como fallback cuando el archivo no existe (ej. corriendo `cargo run` en local).

Si `CACHE_IS_EXTERNAL=Y` pero no se puede resolver una URL, la app **cae al cache in-process** y loguea un warning — no falla en el startup. Para forzar fallo, envolvé el arranque con un health-check externo.

## Modos de operación

El binario soporta dos subcomandos:

```bash
exchange-rate-api              # default: serve HTTP (también explícito: `exchange-rate-api serve`)
exchange-rate-api migrate      # one-shot: aplica migraciones pendientes y sale
```

Con Docker:

```bash
docker compose run --rm rest-api ./exchange-rate-api migrate
```

El template `.env` vive en [`docker/env_template.env`](docker/env_template.env). Generá el `.env` local con [`docker/generate-env.sh`](docker/generate-env.sh).

## Correr local

```bash
./start.sh        # igual que `cargo run`
./start.sh --db   # más un Postgres 19 de desarrollo en Docker (127.0.0.1:55433): cuentas, admin, histórico
# Servidor escucha en http://0.0.0.0:8181
```

`--db` ignora la base de datos de `.env` y define `JWT_SECRET` y `ADMIN_API_TOKEN` solo para desarrollo, salvo que la shell los exporte. Primer `super_admin`, para entrar a `exchange-rates-frontend`:

```bash
API=http://localhost:8181
curl -s $API/auth/register -H 'Content-Type: application/json' \
  -d '{"email":"admin@example.com","password":"local-admin-password"}'   # → user.id
curl -s -X PUT $API/admin/users/<user.id>/staff-roles -H 'Content-Type: application/json' \
  -H 'Authorization: Bearer local-dev-admin-token-not-for-production' -d '{"roles":["super_admin"]}'
```

El contenedor conserva sus datos entre ejecuciones. Para empezar de cero (o al cambiar a una rama con otras migraciones): `docker rm -fv exchange-rates-dev-postgres`.

Salida del terminal
```bash
2026-05-03T07:53:58.476974Z  INFO exchange_rate_api: Axum server listen on http://0.0.0.0:8181
2026-05-03T07:53:58.477041Z  INFO exchange_rate_api: Available paths:
2026-05-03T07:53:58.477046Z  INFO exchange_rate_api:   ├── GET /
2026-05-03T07:53:58.477059Z  INFO exchange_rate_api:   ├── GET /
2026-05-03T07:53:58.477063Z  INFO exchange_rate_api:   ├── GET /v1
2026-05-03T07:53:58.477066Z  INFO exchange_rate_api:   ├── GET /v1/ve
2026-05-03T07:53:58.477070Z  INFO exchange_rate_api:   ├── GET /v1/ve/bcv/usd
2026-05-03T07:53:58.477075Z  INFO exchange_rate_api:   ├── GET /v1/ve/bcv/eur
2026-05-03T07:53:58.477079Z  INFO exchange_rate_api:   ├── GET /v1/ve/bcv/cny
2026-05-03T07:53:58.477083Z  INFO exchange_rate_api:   ├── GET /v1/ve/bcv/rub
2026-05-03T07:53:58.477088Z  INFO exchange_rate_api:   ├── GET /v1/ve/bcv/try
2026-05-03T07:53:58.477117Z  WARN exchange_rate_api: `ALLOWED_ORIGINS` contains '*' — CORS allow-all (wildcard mode).
```

## Correr tests

### Tests unitarios (default)

Auto-contenidos, no requieren servicios externos:

```bash
cargo test --lib
```

### Tests de integración (opt-in)

Los tests que requieren un Redis (o backend Redis-protocol-compatible) están gateados por `#[ignore]` para que no corran por default. Levantá el stack de cache primero y opt-in:

```bash
cd docker
./generate_secrets.sh                          # one-time: pobla docker/secrets/*.txt
./generate-env.sh                              # one-time: escribe docker/.env
docker compose --profile cache up -d redis
cd ..
```

Después elegí una de estas tres configuraciones — mirrorean el resolver de cache en producción ([`src/cache/url.rs`](src/cache/url.rs)):

| Configuración | Usar cuando | Comando |
|---|---|---|
| DSN completo | El password tiene caracteres especiales (`:`, `@`, `/`, `?`, `#`, espacios) y vos manejás el percent-encoding | `REDIS_TEST_URL='redis://default:redis@localhost:6379' cargo test --lib -- --ignored integration_tests` |
| Docker-secrets file | Ya tenés el secret bundled en disco; mirror exacto de `CACHE_PASSWORD_FILE` en prod | `REDIS_TEST_PASSWORD_FILE=$PWD/docker/secrets/redis_password.txt cargo test --lib -- --ignored integration_tests` |
| Env var plana | Camino rápido en CI o dev local cuando ya sabés el password | `REDIS_TEST_PASSWORD=redis cargo test --lib -- --ignored integration_tests` |

Precedencia (de mayor a menor):

1. `REDIS_TEST_URL` ya contiene `@` (userinfo presente) → se confía verbatim.
2. `REDIS_TEST_PASSWORD_FILE` seteada + archivo legible + no vacío → inyectado como `default:<password>@`.
3. `REDIS_TEST_PASSWORD` no vacío → inyectado como `default:<password>@`.
4. Nada → `redis://localhost:6379` (sin auth) — útil para `docker run -p 6379:6379 redis:8-alpine` o cualquier servidor Redis-protocol no autenticado (Valkey, DragonflyDB, KeyDB).

El usuario inyectado es `default` — el usuario implícito de Redis 6+ contra el cual AUTH funciona en servidores `requirepass`-only. Usá el DSN completo si necesitás otro usuario.

#### Tests de integración con Postgres (`#[sqlx::test]`)

Las suites de repositorio, servicio, scheduler, importador y endpoints corren contra un Postgres 19 real: cada test recibe una base efímera con todas las migraciones (y los seeds) aplicadas. El cluster necesita los cuatro roles del proyecto y `search_path = app, public` — prepararlo una vez con [`.github/ci/test-db-roles.sql`](.github/ci/test-db-roles.sql) (nunca contra un cluster compartido):

```bash
docker run -d --name era-test-pg -e POSTGRES_PASSWORD=postgres -p 55432:5432 postgres:19-alpine
psql postgres://postgres:postgres@localhost:55432/postgres -f .github/ci/test-db-roles.sql
DATABASE_URL=postgres://postgres:postgres@localhost:55432/postgres cargo test -- --ignored
```

CI corre lo mismo en el job `integration` con contenedores de servicio Postgres + Redis.

## Importación masiva (CLI offline)

Mismo motor que `POST /admin/providers/{code}/import`, sin el tope de 50 MB del upload:

```bash
cargo run --bin importer -- --provider ve_bcv --file ./historico.csv                 # genérico date,currency,rate[,inverted_rate]
cargo run --bin importer -- --provider ve_bcv --file ./2_1_2d26_smc.xls --format native   # libro oficial del BCV
```

Agregar `--dry-run` para solo validar. Los layouts nativos se describen en `bulk_format_versions` (spec 08).

Con Docker (stack completo en [`docker/`](docker/) con perfiles `api` (default), `database`, `cache`):

```bash
cd docker
./generate_secrets.sh                          # bootstrap secrets/ desde secrets_template/
./generate-env.sh                              # genera .env desde env_template.env (+ overwrite.env si existe)
docker compose up -d                           # solo rest-api
docker compose --profile database up -d        # rest-api + postgres + pgadmin
docker compose --profile cache up -d           # rest-api + redis + redis-commander
docker compose --profile database --profile cache up -d   # todo
```

## Endpoints disponibles

```
GET /                                  → "Currency Rates API RESTful"
GET /health/live                       → 200 mientras el proceso sirve HTTP (no consulta dependencias)
GET /health/ready                      → 200 si base de datos y caché responden y la réplica no se está apagando;
                                         503 si no, con el estado de cada chequeo. Sin API key ni rate limit.
GET /v1                                → Metadata de la API + catálogo de rutas
GET /v1/{country}                      → Providers disponibles del país (ve, ar, co, mx)
GET /v1/{country}/{provider}           → Todas las tasas vigentes del provider (/v1/ve/bcv, /v1/ar/bcra, /v1/co/banrep, /v1/mx/banxico)
GET /v1/{country}/{provider}/{currency}→ Una tasa (case-insensitive). Por defecto la vigente ahora;
                                         ?next=true → la próxima ya publicada (el BCV publica el viernes 16:00
                                         la que rige el lunes 08:00). Incluye valid_from / valid_until /
                                         next_valid_from.
GET /v1/ve/binance/usdt?trade_side=buy|sell
                                       → Binance P2P USDT/VES (media del top-20 + median_rate, sample_size)
GET /v1/ve/promedio/usd                → Dólar Promedio: media de los proveedores de VE marcados affects_average
                                         (hoy BCV USD + Binance compra), con contributing_sources.
                                         Alias: /v1/ve/average/usd. Agregar ?promedio=true (o avg / average) a
                                         cualquier ruta de tasas para incluir el promedio (filas {MONEDA}_AVERAGE /
                                         campo `average`).
GET /v1/{country}/{provider}/{currency}/history?from=&to=&granularity=&skip=&limit=
                                       → Histórico almacenado (raw|daily|weekly|monthly)
GET /v1/{country}/holidays?year=YYYY   → Feriados nacionales que usan los calendarios de publicación
GET /v1/events?provider=&country=&currency=&events=
                                       → Server-Sent Events: rate.published / rate.effective / provider.fetch_failed
                                         (data = el mismo cuerpo del webhook). Reconectar con Last-Event-ID
                                         reenvía lo perdido. Detrás de nginx responde con X-Accel-Buffering: no.

POST /auth/register | /auth/login     → Cuenta + tokens ({access_token (15 min), refresh_token}; requiere JWT_SECRET)
POST /auth/refresh | /auth/logout     → Rotar el refresh token / cerrar la sesión
GET  /me                              → Perfil (Authorization: Bearer <access_token>)
GET|POST /me/keys, DELETE /me/keys/{id} → API keys `xrk_live_…` (POST muestra la clave completa una sola vez)
GET|POST /me/webhooks                  → Suscripciones propias de webhooks (POST devuelve el secreto de firma una sola vez; solo destinos públicos)
GET|DELETE /me/webhooks/{id}, GET /me/webhooks/{id}/deliveries, POST /me/webhooks/{id}/test
GET  /me/usage                        → Plan, prueba, uso de hoy/del mes frente a los límites, historial por clave
     Cualquier ruta /v1 + `X-Api-Key: xrk_…` → cuenta contra las cuotas del plan (429 + Retry-After al superarlas;
                                         headers X-RateLimit-Limit/Remaining/Reset). Sin clave: límite por IP.

POST /admin/providers/{code}/import    → Importación masiva (multipart; requiere ADMIN_API_TOKEN)
GET  /admin/imports                    → Últimas importaciones
GET  /admin/imports/{id}               → Estado del job y tasas que cambió (o cambiaría, si solo valida)
GET  /admin/import-formats             → Proveedores con formato de archivo nativo
GET  /admin/providers/{code}/history-files         → Archivos que publica la fuente (BCV)
POST /admin/providers/{code}/history-files/import  → Descargar uno e importarlo
GET|PUT /admin/notification-policy     → Política global de canales (channels + events)
GET|PUT|DELETE /admin/providers/{code}/notification-policy → Override por proveedor (DELETE = heredar) + política efectiva
GET|PUT /admin/providers/{code}/affects-average → Si el proveedor cuenta para el promedio del país
GET|PUT|DELETE /admin/providers/{code}/tls-exception → Aceptar por un tiempo el certificado TLS no válido de una fuente (solo BCV; {"hours"}, 168 por defecto, máximo 720)
GET|POST /admin/webhooks               → Suscripciones de webhooks (POST devuelve el secreto de firma una sola vez)
GET|DELETE /admin/webhooks/{id}, GET /admin/webhooks/{id}/deliveries, POST /admin/webhooks/{id}/test
GET /admin/plans, PUT /admin/plans/{code} → Cuotas del plan (null = sin límite) y días de prueba
PUT /admin/users/{id}/limits           → Cuotas propias del usuario + fin de la prueba
PUT /admin/api-keys/{id}/limits        → Topes por clave
GET /admin/me, GET /admin/roles         → Roles de quien llama, rol activo y sus permisos; catálogo de roles de staff
                                         (`X-Staff-Role: <code>` actúa con otro rol asignado)
GET /admin/permissions, PUT /admin/roles/{code}/permissions → Catálogo de permisos; qué concede un rol
                                         (necesita `roles:permissions`, y solo añade lo que tiene quien llama; `super_admin` solo por sí mismo, y conserva
                                         `users:read` y `roles:read|assign|permissions`)
POST /admin/roles                      → Crear un rol ({name, description?, permissions}), solo con permisos que tiene quien llama
PUT|DELETE /admin/roles/{code}         → Renombrar ({name, description?}) / eliminar (409 mientras alguna cuenta lo tenga); no los de fábrica
PUT /admin/me/default-role              → Con cuál de sus propios roles empieza quien llama
GET /admin/users[?status=&email=&role=&skip=&limit=], GET /admin/users/{id}
POST /admin/users                      → Crear una cuenta ({email, password, locale?}), sin roles de staff
PUT /admin/users/{id}/status|role      → Suspender/bloquear (revoca sesiones y claves al instante) / rol de negocio;
                                         el estado de una cuenta `super_admin`, solo `super_admin`
GET|PUT /admin/users/{id}/staff-roles  → Roles de staff (RBAC: super_admin, provider_manager, user_manager,
                                         billing_manager, read_only_auditor); PUT necesita `roles:assign`
                                         y acepta un `default_role` opcional (el que se usa al iniciar sesión);
                                         solo `super_admin` da o quita `super_admin`, y nadie más da un rol
                                         que conceda más que el suyo
```

Las respuestas de tasas traen `published_at` (publicación real), `value_date` y `valid_from`, además de `ETag` / `Cache-Control` (enviar `If-None-Match` para recibir `304 Not Modified`). `timestamp` se mantiene por compatibilidad.

OpenAPI / Swagger UI completo se servirá en `/docs` cuando se integre `utoipa` (Fase 4+).

## Documentación

- [Roadmap (`exchange-rates-stack`)](https://github.com/fenix-core/exchange-rates-stack/blob/main/.ai/ROADMAP.md) — fases, entregables, timeline.
- [`.ai/specs/`](.ai/specs/) — specs técnicas por área (framework, DB, ORM, REST, cache, auth, billing, …).
- [`.ai/decisions/`](.ai/decisions/) — decisiones arquitectónicas congeladas (ADRs).
- [`.ai/context/`](.ai/context/) — estado actual. El glosario, el modelo de negocio y los ADR comunes viven en el [hub del ecosistema](https://github.com/fenix-core/exchange-rates-stack/tree/main/.ai).

## Licencia

[Business Source License 1.1](./LICENSE) (BUSL-1.1) — **source-available, no es una licencia open source aprobada por la OSI.**

- El **uso no productivo** (desarrollo, pruebas, evaluación, investigación) siempre está permitido.
- El **uso en producción** está permitido, salvo ofrecer el software a terceros de forma hosteada o embebida como un servicio comercial de tasas de cambio que compita con la oferta del Licensor. Ver el *Additional Use Grant* en [`LICENSE`](./LICENSE).
- En la **Change Date (2030-07-20)** esta versión pasa a la **Change License**, [Apache-2.0](./LICENSE-APACHE). Cada versión publicada convierte en su propia fecha, como máximo cuatro años después de su publicación.

Fundamento en [ADR 0012](https://github.com/fenix-core/exchange-rates-stack/blob/main/.ai/decisions/0012-license-busl.md). Las versiones publicadas antes de este cambio siguen bajo Apache-2.0.
