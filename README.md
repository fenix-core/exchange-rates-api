English | [Español](./README.es.md)

# ExchangeRate API

A high-performance RESTful API for multi-country exchange rate queries (BCV, BCRA, Banrep, etc.) with persistence, caching, scheduling, authentication and subscription plans.

> Project documentation lives in [`.ai/`](.ai/). Start with [`.ai/README.md`](.ai/README.md) for the full picture (specs, ADRs, playbooks).

## Stack

Rust + Axum + PostgreSQL + Redis + Traefik. See [`.ai/context/current-state.md`](.ai/context/current-state.md) for the full stack overview.

## Local clone setup (one-time)

Activate the versioned git hooks (`.githooks/pre-push` blocks direct pushes to `main` per [ADR 0011](https://github.com/fenix-core/exchange-rates-stack/blob/main/.ai/decisions/0011-pr-and-branch-conventions.md) — regla cero):

```bash
git config core.hooksPath .githooks
```

Verify:

```bash
git config --get core.hooksPath   # expected: .githooks
```

Branch Protection on GitHub is paid-only on private repos (incompatible with [ADR 0007](https://github.com/fenix-core/exchange-rates-stack/blob/main/.ai/decisions/0007-only-free-tools.md) — only free tools), so this client-side hook is the free fallback. Details in [`.githooks/README.md`](.githooks/README.md).

## Environment variables

Loaded from `.env` and validated once at startup ([ADR 0015](.ai/decisions/0015-typed-validated-config.md)): unset or empty → the default below; set but invalid (bad number, boolean, enum, origin, too-short secret) → the process exits listing **every** offending variable. Booleans accept `Y/N`, `YES/NO`, `TRUE/FALSE`, `T/F`, `1/0`, `ON/OFF`. Secrets (`DB_URL`, `CACHE_URL`, `*_PASSWORD`, `JWT_SECRET`, `ADMIN_API_TOKEN`, `WEBHOOK_SIGNING_KEY`, `BANXICO_TOKEN`) also accept `*_FILE` (docker secret path), which wins over the plain value. Minimum required to run locally:

| Variable | Default | Description |
|---|---|---|
| `APP_MODE` | `auto` | `auto`: use the database / external cache when configured, keep serving degraded if unreachable. `persistent` (production): the database is required and database, migrations and external cache must be up at startup, or the process exits. `stateless`: ignore any database. |
| `APP_ROLE` | `all` | Workloads of this process. `all`: HTTP API + background jobs. `api`: HTTP API, SSE stream and API key usage flush — no scheduler, no webhook dispatcher (scale it to N replicas). `worker`: scheduled fetches + webhook dispatcher, HTTP serves `/health/*` only (run one; requires a database). |
| `PORT` | `8181` | Listen port |
| `ALLOWED_ORIGINS` | `*` | CORS allowed origins (comma-separated full origins such as `https://example.com`; unset or `*` = allow-all, dev only) |
| `PROBLEM_TYPE_BASE_URL` | `https://api.dolaraldia.com/errors` | Prefix of the RFC 7807 `type` URI in error responses |
| `RUST_LOG` | `info` | tracing log level filter |
| `TZ` | `America/Caracas` | Server timezone |
| `DB_URL` | *(empty)* | Full DSN. Takes priority over the discrete `DB_*` parts. |
| `DB_TYPE` | `postgres` | URL scheme used when composing from parts (`postgres`, `mysql`, `sqlite`, …) |
| `DB_HOST` | `localhost` | DB host |
| `DB_PORT` | `5432` | DB port |
| `DB_NAME` | `postgres` | Database name |
| `DB_USER` | `postgres` | DB user |
| `DB_PASSWORD` | `postgres` | DB password (avoid special chars — if needed, set `DB_URL` directly with a percent-encoded value) |
| `DB_PASSWORD_FILE` | *(empty)* | Path to a file containing the DB password (docker secret pattern). When set + readable, takes priority over `DB_PASSWORD`. Trailing whitespace is trimmed. |
| `DB_MAX_CONNECTIONS` | `10` | Pool size |
| `DB_ACQUIRE_TIMEOUT_SECS` | `5` | Pool acquire timeout |
| `DB_MIGRATE` | `Y` | Apply pending migrations at `serve` startup. Set to `N` to skip and run `exchange-rate-api migrate` on demand. |
| `DB_MIGRATE_URL` | *(empty)* | Full DSN for the privileged migration role (DDL). Takes priority over the `DB_MIGRATE_*` parts. |
| `DB_MIGRATE_USER` | *(empty)* | DDL owner user (typically `exchange_rates_migration`). If empty, the runtime `DB_USER` is reused for migrations (single-role mode, dev/tests only). |
| `DB_MIGRATE_PASSWORD` | *(empty)* | DDL owner password. |
| `DB_MIGRATE_PASSWORD_FILE` | *(empty)* | Path to a file containing the DDL owner password. Same priority semantics as `DB_PASSWORD_FILE`. |
| `CACHE_IS_EXTERNAL` | `N` | When `Y`, connect to an external cache (Redis or any Redis-protocol-compatible server: Valkey, DragonflyDB, KeyDB). When `N` (default), use the in-process `InMemoryCache`. |
| `CACHE_URL` | *(empty)* | Full cache DSN. Takes priority over the discrete `CACHE_*` parts. |
| `CACHE_TYPE` | `redis` | URL scheme used when composing from parts |
| `CACHE_HOST` | *(empty)* | Cache host (required when `CACHE_IS_EXTERNAL=Y` and `CACHE_URL` is empty) |
| `CACHE_PORT` | `6379` | Cache port |
| `CACHE_USER` | *(empty)* | Cache user (often empty for Redis) |
| `CACHE_PASSWORD` | *(empty)* | Cache password — see `DB_PASSWORD` note on percent-encoding |
| `CACHE_PASSWORD_FILE` | *(empty)* | Path to a file containing the cache password. Same priority semantics as `DB_PASSWORD_FILE`. |
| `CACHE_MEMORY_CLEANUP_INTERVAL_SECS` | `60` | In-memory backend: how often the background task evicts expired entries |
| `SCHEDULER_ENABLED` | `Y` | When truthy (`Y`/`YES`/`TRUE`/`T`/`1`), the `tokio-cron-scheduler` executor starts at boot. Set to anything else for dev/CI runs that should not scrape upstream providers. |
| `SCHEDULER_RELOAD_INTERVAL_S` | `300` | How often (seconds) the scheduler re-syncs its jobs with the `providers` table (new / disabled providers, cron changes). Must be a positive integer; non-positive or unparseable values fall back to the default. |
| `SCHEDULER_LOCK_TTL_S` | `300` | TTL (seconds) of the per-provider fetch lock `lock:fetch:{providers_id}` taken on the cache before each scheduled fetch, so only one replica fetches per tick. |
| `ADMIN_API_TOKEN` | *(empty)* | Break-glass bearer token (≥ 32 chars) for `/admin/*` with every permission — used to assign the first staff roles. Staff users authenticate with their own access token (RBAC). Admin routes are mounted when this is set or accounts are enabled. |
| `PROVIDERS_ENABLED` | *(all)* | Comma-separated provider codes to register (`ve_bcv`, `ve_binance_p2p`, `ve_dolar_promedio`, `ar_bcra`, `co_banrep`, `mx_banxico`). Unset, empty or `all` = every provider whose settings exist (Banxico needs `BANXICO_TOKEN`). Unknown codes, or a named provider missing its setting, stop startup. |
| `PROVIDER_CIRCUIT_THRESHOLD` | `5` | Consecutive upstream failures (network, parse, schema change) that open a provider's circuit breaker; a `429` opens it at once. While open, calls fail fast instead of waiting for a timeout. `0` = breaker off. |
| `PROVIDER_CIRCUIT_COOLDOWN_S` | `60` | How long an open circuit rejects calls (or the upstream `Retry-After`, if longer); then one probe call decides whether it closes. |
| `BANXICO_TOKEN` | *(empty)* | Banxico SIE API token ([free registration](https://www.banxico.org.mx/SieAPIRest/service/v1/token)). Empty → the MX/Banxico provider is not registered. |
| `BINANCE_P2P_TRANS_AMOUNT` | `10000` | Reference trade size in VES for the Binance P2P search (ads a regular user can take). Raise it as the bolívar devalues. |
| `NOTIFICATIONS_ENABLED` | `Y` | Runs the notification dispatcher (outbox → channels, ADR 0013). |
| `NOTIFICATIONS_POLL_INTERVAL_S` | `10` | How often the dispatcher looks for due events and deliveries. |
| `WEBHOOK_SIGNING_KEY` | *(empty)* | Master key (≥ 32 chars) from which each webhook subscription's signing secret is derived. Empty → webhook channel disabled. |
| `WEBHOOK_TIMEOUT_S` | `10` | Timeout of each webhook POST. |
| `WEBHOOK_ALLOW_HTTP` | `N` | Accept `http://` webhook URLs (development only). |
| `WEBHOOK_ALLOW_PRIVATE_TARGETS` | `N` | Let `/me/webhooks` target loopback/private addresses — disables the SSRF guard (development only). |
| `WEBHOOKS_MAX_PER_USER` | `5` | Active `/me/webhooks` subscriptions per user. |
| `SSE_ENABLED` | `Y` | Serve `GET /v1/events` and route events to the `sse` channel (needs the database and `NOTIFICATIONS_ENABLED`). |
| `SSE_POLL_INTERVAL_S` | `2` | How often each replica reads new streamable events from the outbox. |
| `SSE_MAX_CONNECTIONS` | `1000` | Open event streams per replica. |
| `SSE_MAX_CONNECTIONS_PER_IP` | `5` | Open event streams per client IP and replica (429 past it). |
| `SSE_REPLAY_HOURS` | `24` | How far back a reconnect with `Last-Event-ID` may resume. |
| `SHUTDOWN_GRACE_PERIOD_S` | `8` | On SIGTERM/SIGINT: stop accepting connections, end open event streams, finish in-flight requests and background ticks, flush API key usage — within this many seconds. Keep it below the orchestrator's stop timeout (Docker default 10 s; the bundled compose sets `stop_grace_period: 15s`). |
| `METRICS_PORT` | *(empty)* | Serve Prometheus `GET /metrics` on this port (e.g. `9464`), separate from `PORT` so the edge proxy never exposes it. Empty → metrics off. Series: `http_requests_total` / `http_request_duration_seconds` (by method, route template, status), `rates_cache_lookups_total`, `provider_fetches_total` / `provider_fetch_duration_seconds` (scheduled runs), `provider_calls_total` / `provider_call_duration_seconds` / `provider_circuit_open` (every upstream call), `quota_exceeded_total` (API-key 429s by quota), `notification_events_dispatched_total`, `webhook_deliveries_total`, `sse_connections`. |
| `JWT_SECRET` | *(empty)* | HS256 secret (≥ 32 bytes) for access tokens. Empty or shorter, or no database → `/auth/*` and `/me/*` are not mounted. |
| `JWT_ACCESS_TTL_S` | `900` | Access token lifetime (seconds). |
| `JWT_REFRESH_TTL_DAYS` | `30` | Refresh token lifetime (days); refresh tokens rotate on every use. |
| `API_KEY_ENV` | `live` | `live` or `test`, embedded in new API keys (`xrk_{env}_{prefix}_{secret}`). |
| `API_KEYS_MAX_PER_USER` | `10` | Active API keys a user may hold. |
| `RATE_LIMIT_ANON_PER_MIN` | `0` | Anonymous `/v1/*` requests per client IP per minute (`0` = off). Requests with `X-Api-Key` use plan quotas instead. |
| `RATE_LIMIT_AUTH_PER_MIN` | `20` | `/auth/register\|login\|refresh\|logout` requests per client IP per minute (`0` = off). |
| `RATE_LIMIT_LOGIN_PER_ACCOUNT` | `20` | Failed `/auth/login` attempts per account every 15 minutes, from any IP (`0` = off). Past it, 429 even with the right password. An IP the account signed in from in the last 30 days has its own counter, so an attack does not lock the owner out. |
| `TRUSTED_PROXY_HOPS` | `0` | Reverse proxies in front of the API; the client IP is read from `X-Forwarded-For` that many hops from the right (NPM = 1, NPM + Traefik = 2). `0` = socket peer. |
| `IMPORT_SPOOL_DIR` | *system temp*`/exchange-rates-imports` | Directory where bulk-import uploads are spooled while the background job runs. |

If `DB_URL` is empty, or the database cannot be reached at startup, the API runs **without persistence**: every provider is fetched live (Binance P2P included) and the result is cached (BCV 15 min, BCRA/TRM 5 min, Binance 30 min — never past the moment a published-ahead rate takes effect), and the Dólar Promedio is computed on the fly from the other VE providers. Rates are placed on their validity timeline, so routes serve the rate **in force** with its previous rate and `valid_from` / `valid_until` / `next_valid_from` — BCV reads its official quarterly workbook besides the homepage, which already shows Monday's rate on Friday — and `?next=true` returns the one published ahead (for the average: each source's next rate, or its current one when it has none; `404` if no source has one). No stored history (`/history`), no scheduler, no notifications. The connection is only attempted at startup — restart once the database is available.

**Two DB roles** (defense-in-depth — see [spec 02-database "Roles y schemas"](.ai/specs/02-database.md)):
- `exchange_rates_app` — runtime CRUD (`DB_URL` / `DB_USER`). No DDL.
- `exchange_rates_migration` — migrations / DDL (`DB_MIGRATE_URL` / `DB_MIGRATE_USER`). Only used at deploy/boot.

**Docker secrets** — when running under docker-compose, the `rest-api` service mounts `postgres_app_password`, `postgres_migration_password`, and `redis_password` at `/run/secrets/*`, and sets the corresponding `*_FILE` env vars to read them. This avoids duplicating passwords in `.env` and `docker/secrets/*.txt`. The `*_PASSWORD` env vars remain as fallback when the file is not present (e.g. running `cargo run` locally).

If `CACHE_IS_EXTERNAL=Y` but no URL can be resolved, the app **falls back to the in-process cache** and logs a warning — it does NOT fail to start. To force-fail, you can wrap startup with an external check.

## Operational modes

The binary supports two subcommands:

```bash
exchange-rate-api              # default: serve HTTP traffic (also explicit: `exchange-rate-api serve`)
exchange-rate-api migrate      # one-shot: apply pending migrations and exit
```

In Docker:

```bash
docker compose run --rm rest-api ./exchange-rate-api migrate
```

Templated `.env` lives at [`docker/env_template.env`](docker/env_template.env). Generate the local `.env` via [`docker/generate-env.sh`](docker/generate-env.sh).

## Run locally

```bash
./start.sh        # same as `cargo run`
./start.sh --db   # plus a dev Postgres 19 in Docker (127.0.0.1:55433): accounts, admin, history
# Server listens on http://0.0.0.0:8181
```

`--db` ignores the database of `.env` and sets dev-only `JWT_SECRET` and `ADMIN_API_TOKEN` unless your shell exports them. First `super_admin`, to sign in to `exchange-rates-frontend`:

```bash
API=http://localhost:8181
curl -s $API/auth/register -H 'Content-Type: application/json' \
  -d '{"email":"admin@example.com","password":"local-admin-password"}'   # → user.id
curl -s -X PUT $API/admin/users/<user.id>/staff-roles -H 'Content-Type: application/json' \
  -H 'Authorization: Bearer local-dev-admin-token-not-for-production' -d '{"roles":["super_admin"]}'
```

The container keeps its data between runs. To start over (or when switching to a branch with other migrations): `docker rm -fv exchange-rates-dev-postgres`.

Terminal output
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

## Run tests

### Unit tests (default)

Self-contained — no external services required:

```bash
cargo test --lib
```

### Integration tests (opt-in)

Tests that require a live Redis (or Redis-protocol-compatible) backend are gated by `#[ignore]` so they do not run by default. Bring the cache stack up first, then opt in:

```bash
cd docker
./generate_secrets.sh                          # one-time: populates docker/secrets/*.txt
./generate-env.sh                              # one-time: writes docker/.env
docker compose --profile cache up -d redis
cd ..
```

Then choose one of these three configurations — they mirror the production cache resolver in [`src/cache/url.rs`](src/cache/url.rs):

| Configuration | Use when | Command |
|---|---|---|
| Full DSN | Password has special chars (`:`, `@`, `/`, `?`, `#`, whitespace) and you handle percent-encoding yourself | `REDIS_TEST_URL='redis://default:redis@localhost:6379' cargo test --lib -- --ignored integration_tests` |
| Docker-secrets file | You already have the bundled secret on disk; mirrors `CACHE_PASSWORD_FILE` in prod | `REDIS_TEST_PASSWORD_FILE=$PWD/docker/secrets/redis_password.txt cargo test --lib -- --ignored integration_tests` |
| Plain env var | Quick path in CI or local dev when you just know the password | `REDIS_TEST_PASSWORD=redis cargo test --lib -- --ignored integration_tests` |

Precedence (highest to lowest):

1. `REDIS_TEST_URL` already contains a `@` (userinfo present) → trusted verbatim.
2. `REDIS_TEST_PASSWORD_FILE` set + readable + non-empty → injected as `default:<password>@`.
3. `REDIS_TEST_PASSWORD` non-empty → injected as `default:<password>@`.
4. Nothing → `redis://localhost:6379` (no auth) — useful for `docker run -p 6379:6379 redis:8-alpine` or any unauthenticated Redis-protocol server (Valkey, DragonflyDB, KeyDB).

The injected user is `default` — the implicit Redis 6+ user that AUTH succeeds against for `requirepass`-only servers. Use the full DSN form for a different user.

#### Postgres integration tests (`#[sqlx::test]`)

The repository, service, scheduler, importer and endpoint suites run against a real Postgres 19: each test gets a throwaway database with every migration (and the seeds) applied. The cluster needs the four project roles and `search_path = app, public` — bootstrap it once with [`.github/ci/test-db-roles.sql`](.github/ci/test-db-roles.sql) (never against a shared cluster):

```bash
docker run -d --name era-test-pg -e POSTGRES_PASSWORD=postgres -p 55432:5432 postgres:19-alpine
psql postgres://postgres:postgres@localhost:55432/postgres -f .github/ci/test-db-roles.sql
DATABASE_URL=postgres://postgres:postgres@localhost:55432/postgres cargo test -- --ignored
```

CI runs the same thing in the `integration` job with Postgres + Redis service containers.

## Bulk import (offline CLI)

Same engine as `POST /admin/providers/{code}/import`, without the 50 MB upload cap:

```bash
cargo run --bin importer -- --provider ve_bcv --file ./history.csv                 # generic date,currency,rate[,inverted_rate]
cargo run --bin importer -- --provider ve_bcv --file ./2_1_2d26_smc.xls --format native   # official BCV workbook
```

Add `--dry-run` to validate only. Native layouts are described in `bulk_format_versions` (spec 08).


With Docker (full stack lives in [`docker/`](docker/) with profiles `api` (default), `database`, `cache`):

```bash
cd docker
./generate_secrets.sh                          # bootstrap secrets/ from secrets_template/
./generate-env.sh                              # build .env from env_template.env (+ overwrite.env if present)
docker compose up -d                           # rest-api only
docker compose --profile database up -d        # rest-api + postgres + pgadmin
docker compose --profile cache up -d           # rest-api + redis + redis-commander
docker compose --profile database --profile cache up -d   # everything
```

## Available endpoints

```
GET /                                  → "Currency Rates API RESTful"
GET /health/live                       → 200 while the process serves HTTP (no dependency checked)
GET /health/ready                      → 200 when database + cache answer and the replica is not draining;
                                         503 otherwise, with per-check status. No API key / rate limit.
GET /v1                                → API metadata + route catalog
GET /v1/{country}                      → Providers available for a country (ve, ar, co, mx)
GET /v1/{country}/{provider}           → All current rates of a provider (/v1/ve/bcv, /v1/ar/bcra, /v1/co/banrep, /v1/mx/banxico)
GET /v1/{country}/{provider}/{currency}→ Single rate (case-insensitive). Default: the rate in force now;
                                         ?next=true → the next rate already published (BCV publishes Friday 16:00
                                         the rate valid from Monday 08:00). Includes valid_from / valid_until /
                                         next_valid_from.
GET /v1/ve/binance/usdt?trade_side=buy|sell
                                       → Binance P2P USDT/VES (mean of top-20 ads + median_rate, sample_size)
GET /v1/ve/promedio/usd                → Dólar Promedio: mean of the VE providers flagged affects_average
                                         (today BCV USD + Binance buy), with contributing_sources.
                                         Alias: /v1/ve/average/usd. Add ?promedio=true (or avg / average) to any
                                         rate route to include the average ({CUR}_AVERAGE rows / `average` field).
GET /v1/{country}/{provider}/{currency}/history?from=&to=&granularity=&skip=&limit=
                                       → Stored history (raw|daily|weekly|monthly)
GET /v1/{country}/holidays?year=YYYY   → National holidays used by the publication calendars
GET /v1/events?provider=&country=&currency=&events=
                                       → Server-Sent Events: rate.published / rate.effective / provider.fetch_failed
                                         (data = the webhook body). Reconnect with Last-Event-ID to replay missed
                                         events. Behind nginx the response sets X-Accel-Buffering: no.

PUT /me/password                       → {current_password, new_password}: new tokens; every other session ends
POST /auth/register | /auth/login     → Account + tokens ({access_token (15 min), refresh_token}; requires JWT_SECRET)
POST /auth/refresh | /auth/logout     → Rotate the refresh token / end the session
GET  /me                              → Profile (Authorization: Bearer <access_token>)
GET|POST /me/keys, DELETE /me/keys/{id} → API keys `xrk_live_…` (POST shows the full key once)
GET|POST /me/webhooks                  → Your webhook subscriptions (POST returns the signing secret once; public targets only)
GET|DELETE /me/webhooks/{id}, GET /me/webhooks/{id}/deliveries, POST /me/webhooks/{id}/test
GET  /me/usage                        → Plan, trial, today/month usage vs limits, per-key history
     Any /v1 route + `X-Api-Key: xrk_…` → counted against the plan quotas (429 + Retry-After past them;
                                         X-RateLimit-Limit/Remaining/Reset headers). Without a key: per-IP limit.

POST /admin/providers/{code}/import    → Bulk import (multipart; requires ADMIN_API_TOKEN)
GET  /admin/imports                    → Latest imports
GET  /admin/imports/{id}               → Import job status, and the rates it changed (or would change, on dry runs)
GET  /admin/import-formats             → Providers with a native file format
GET  /admin/providers/{code}/history-files         → Files published by the source (BCV)
POST /admin/providers/{code}/history-files/import  → Download one of them and import it
GET|PUT /admin/notification-policy     → Global channel policy (channels + events)
GET|PUT|DELETE /admin/providers/{code}/notification-policy → Per-provider override (DELETE = inherit) + effective policy
GET|PUT /admin/providers/{code}/affects-average → Whether the provider counts toward the country average
GET|PUT|DELETE /admin/providers/{code}/tls-exception → Temporarily accept a source's invalid TLS certificate (BCV only; {"hours"}, default 168, max 720)
GET|POST /admin/webhooks               → Webhook subscriptions (POST returns the signing secret once)
GET|DELETE /admin/webhooks/{id}, GET /admin/webhooks/{id}/deliveries, POST /admin/webhooks/{id}/test
GET /admin/plans, PUT /admin/plans/{code} → Plan quotas (null = unlimited) and trial days
PUT /admin/users/{id}/limits           → Per-user quota overrides + trial end
PUT /admin/api-keys/{id}/limits        → Per-key caps
GET /admin/me, GET /admin/roles         → Caller's roles, active role and its permissions; staff roles catalog
                                         (`X-Staff-Role: <code>` acts with another assigned role)
GET /admin/permissions, PUT /admin/roles/{code}/permissions → Permission catalog; what a role grants
                                         (needs `roles:permissions`, and adds only what the caller has; `super_admin` only by itself, and it keeps
                                         `users:read` and `roles:read|assign|permissions`)
POST /admin/roles                      → Create a role ({name, description?, permissions}), only with permissions the caller has
PUT|DELETE /admin/roles/{code}         → Rename ({name, description?}) / delete (409 while an account holds it); not the built-in ones
PUT /admin/me/default-role              → Which of the caller's own roles they start with
GET /admin/users[?status=&email=&role=&skip=&limit=], GET /admin/users/{id}
POST /admin/users                      → Create an account ({email, password, locale?}), without staff roles
PUT /admin/users/{id}/status|role      → Suspend/ban (revokes sessions and keys at once) / business role;
                                         the status of a `super_admin` account, only by `super_admin`
GET|PUT /admin/users/{id}/staff-roles  → Staff roles (RBAC: super_admin, provider_manager, user_manager,
                                         billing_manager, read_only_auditor); PUT needs `roles:assign`
                                         and takes an optional `default_role` (the one used after sign-in);
                                         only `super_admin` gives or takes away `super_admin`, and nobody
                                         else gives a role that grants more than theirs
```

Rate responses carry `published_at` (real publication), `value_date` and `valid_from`, plus `ETag` / `Cache-Control` (send `If-None-Match` to get `304 Not Modified`). `timestamp` is kept for compatibility.

Full OpenAPI / Swagger UI will be served at `/docs` once `utoipa` is wired (Phase 4+).

## Documentation

- [Roadmap (`exchange-rates-stack`)](https://github.com/fenix-core/exchange-rates-stack/blob/main/.ai/ROADMAP.md) — phases, deliverables, timeline.
- [`.ai/specs/`](.ai/specs/) — technical specs by area (framework, DB, ORM, REST, cache, auth, billing, …).
- [`.ai/decisions/`](.ai/decisions/) — frozen architectural decisions (ADRs).
- [`.ai/context/`](.ai/context/) — current state. Glossary, business model and shared ADRs live in the [ecosystem hub](https://github.com/fenix-core/exchange-rates-stack/tree/main/.ai).

## License

[Business Source License 1.1](./LICENSE) (BUSL-1.1) — **source-available, not an OSI-approved open source license.**

- **Non-production use** (development, testing, evaluation, research) is always permitted.
- **Production use** is permitted, except offering the software to third parties on a hosted or embedded basis as a commercial exchange-rate service that competes with the Licensor's offerings. See the *Additional Use Grant* in [`LICENSE`](./LICENSE).
- On the **Change Date (2030-07-20)** this version converts to the **Change License**, [Apache-2.0](./LICENSE-APACHE). Each released version converts on its own date, at most four years after publication.

Rationale in [ADR 0012](https://github.com/fenix-core/exchange-rates-stack/blob/main/.ai/decisions/0012-license-busl.md). Releases published before this change remain under Apache-2.0.
