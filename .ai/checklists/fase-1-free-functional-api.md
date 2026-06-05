# Fase 1 — Free functional API

> Canonical de tareas de esta fase. Convenciones P/C y criterios viven en [`../checklist.md`](../checklist.md).
> Vista por dominio: [`../checklist-vertical.md`](../checklist-vertical.md).

## Tarea 1.0 — Migración Actix → Axum [DONE ✅ 2026-05-03]

- [x] [P0/C1] Update Cargo.toml deps (axum 0.8, tower, tower-http, tracing, thiserror, anyhow)
- [x] [P0/C2] Create `src/error.rs` with AppError + IntoResponse (RFC 7807)
- [x] [P0/C3] Rewrite `src/main.rs` with tokio::main + Router + tower layers
- [x] [P0/C2] Migrate handlers (root, sources, bcv) to Axum extractors
- [x] [P0/C1] Switch `log` → `tracing` in scraper
- [x] [P0/C1] `cargo build` clean + scraping verified working

## Tarea 1.1 — Persistence + provider abstraction

**Specs:** [02-database](../specs/02-database.md), [03-orm](../specs/03-orm.md), [05-cache](../specs/05-cache.md), [06-providers](../specs/06-providers.md). Playbooks: [new-migration](../playbooks/new-migration.md), [new-provider](../playbooks/new-provider.md).

- [x] [P0/C1] Add deps: sqlx, redis, rust_decimal, uuid, chrono-tz (2026-05-12)
- [x] [P0/C2] `docker-compose.yaml`: add postgres:16 + redis:7 services with healthchecks + volumes (2026-05-12, moved to `docker/` with `api`/`database`/`cache` profiles + secrets + env template)
- [x] [P0/C1] Create `migrations/` folder with `sqlx migrate add` initial (2026-05-12, `migrations/20260513024605_initial.sql`)
- [x] [P0/C3] Migration: setup extensions (pgcrypto, citext) + `set_updated_at()` trigger function (2026-05-12, en `migrations/20260513024605_initial.sql`)
- [x] [P0/C3] Migration: countries, currencies, providers (with retry_policy JSONB, validity_rule JSONB) (2026-05-12, en `migrations/20260513025357_catalogs_and_providers.sql`)
- [x] [P0/C3] Migration: rates, rate_fetch_attempts, holidays (2026-05-12, en `migrations/20260513025710_rates_attempts_holidays.sql`)
- [x] [P0/C3] **DB security: split roles** (2026-05-23) — 4 roles DB-scoped con least-privilege: `exchange_rates_migration` (DDL owner) + `exchange_rates_app` (runtime CRUD limited) + `exchange_rates_readonly` (SELECT en todas las tablas — BI / replication / admin) + `exchange_rates_public` (SELECT **solo** en tablas user-facing: `countries`, `currencies`, `providers`, `provider_currencies`, `rates`, `holidays` — `rate_fetch_attempts` y futuras auth/billing quedan invisibles). Cluster admin `postgres` queda neutral (reusable por otros proyectos en el mismo cluster). Init script `docker/postgres/01-create-roles.sh` crea los 4 roles, transfiere DB ownership a `_migration` y setea `search_path = app, public` por rol. Migration 1 hace `CREATE SCHEMA app` + `REVOKE ALL ON SCHEMA app FROM PUBLIC` + `ALTER DEFAULT PRIVILEGES FOR ROLE exchange_rates_migration …` (explícito, no `current_user` implícito — aprendizaje cribbed de optisalud-plus-backend `V3__app_roles.sql`). `_public` requiere GRANT por tabla en su migration (sin DEFAULT PRIVILEGES → nuevas tablas privadas por default). `DB_MIGRATE_USER`/`PASSWORD` env vars + secrets templates `postgres_{migration,app,readonly,public}_password` cableados en compose + Dockerfiles. Sección "Roles y schemas" en [spec 02](../specs/02-database.md) documenta el modelo y trae health-check de 4 pasos. Bloqueante antes del seed.
- [x] [P1/C2] **rest-api: soporte de docker secrets vía `*_FILE` env vars** (2026-05-23) — helper `resolve_secret()` en `src/db/url.rs` + `src/cache/url.rs`: `*_FILE` (path al archivo de secret) tiene prioridad sobre `*_PASSWORD`, fallback al env var si el archivo no es legible. Soportado para `DB_PASSWORD`, `DB_MIGRATE_PASSWORD`, `CACHE_PASSWORD`. Mismo patrón que `POSTGRES_PASSWORD_FILE` de la imagen oficial. `docker-compose.yaml` monta `postgres_app_password` + `postgres_migration_password` + `redis_password` en el servicio `rest-api`, y setea las 3 `*_FILE` apuntando a `/run/secrets/*`. Defaults vacíos agregados en ambos Dockerfiles. Documentado en `README.md` + `README.es.md` + `env_template.env`. Elimina la duplicación entre `docker/secrets/*.txt` y `env_template.env` cuando se corre el stack con compose.
- [x] [P0/C2] Seeds: VE country, USD/EUR/CNY/RUB/TRY currencies, BCV provider (2026-06-05) — nueva migration `migrations/20260605000000_seed_ve_catalog.sql`: VE country (LATAM, dial_code +58, timezone America/Caracas, calendar VE) + 6 currencies (VES base + USD/EUR/CNY/RUB/TRY con ISO 4217 numeric, name, symbol, decimals=2) + BCV provider (`code='ve_bcv'` que matchea `PROVIDER_CODE` en `src/v1/ve/bcv/mod.rs`; `kind='central_bank'`; `base_currencies_id=VES`; `validity_rule` JSONB con 5 ventanas diarias L-V — publicación 16:00 Caracas para el siguiente día hábil 08:00 hasta la próxima publicación, `holiday_behavior='shift_forward'`; `schedule_cron='0 0 16 * * MON-FRI'`) + M:N `provider_currencies` (5 pares). Todos los INSERTs con `ON CONFLICT … DO NOTHING` → migration idempotente, segura para re-correr. Activa el DB-read path del handler refactorizado en PR #39: la primera request scrapea y persiste, las siguientes hit DB/cache. **Spec 13** sincronizada al patrón real (líneas 5-8 introducción + ejemplo de schema declarativo + ejemplo completo BCV reescritos) — el spec viejo documentaba solo Thu/Fri por copia obsoleta.
- [x] [P0/C2] Create `src/db/mod.rs` with PgPool initialization (2026-05-12, `connect()` + `run_migrations()`, cableado opcional en main.rs)
- [x] [P0/C1] ~~Cache — Add dep: `moka = "0.12"` (feature `future`)~~ — N/A, fui DIY con `tokio::sync::RwLock<HashMap>` + tarea de cleanup (2026-05-12)
- [x] [P0/C3] Cache — Create `src/cache/` module: `mod.rs` (Cache enum + `build_cache()`) + `url.rs` + `memory.rs` + `error.rs` (2026-05-12)
- [~] [P0/C2] Cache — Implement Cache enum methods (get/set/set_ex/del/incr/incr_with_expire/set_nx/expire) dispatched a InMemory + Redis (2026-05-12). **Pendiente:** unit test con `tokio::time::pause()` para expiración.
- [x] [P0/C1] Cache — Wire `mod cache;` + `cache::build_cache()` in `src/main.rs` (log + `_cache` binding) (2026-05-12)
- [x] [P0/C2] Cache — Add `CACHE_*` envs to Dockerfiles + env_template + docker-compose passthrough (2026-05-12)
- [x] [P1/C1] Cache — Document `CACHE_*` in README.md + README.es.md (2026-05-12)
- [x] [P0/C3] Cache — Backend Redis: `src/cache/redis.rs` (RedisCache wrapping `redis::aio::ConnectionManager`) + extend Cache enum with `Redis` variant + dispatch arms (2026-05-12)
- [x] [P0/C1] Cache — Wire `"redis"` branch in `build_cache()` (`resolve_cache_url()` + connect) (2026-05-12)
- [x] [P1/C2] Cache — Integration test Redis backend (requires running container, set/get/expire roundtrip) (2026-06-05) — módulo `integration_tests` al final de `src/cache/redis.rs` con 10 tests `#[tokio::test] #[ignore = "requires running Redis"]` cubriendo `connect`, `set`+`get`, `get` missing, `set_ex`+expiry real (TTL 1s + sleep 1.5s → assert None), `del`, `incr` monotónico, `set_nx` first-wins-then-blocks, `expire` extiende TTL en key existente, `expire` retorna false en key missing, `incr_with_expire` counter+TTL. URL configurable vía `REDIS_TEST_URL` env var (default `redis://localhost:6379`). Cada test genera key única vía `uuid::Uuid` para evitar colisiones en runs paralelos contra el mismo Redis. Validado contra el contenedor `redis:7.4.5-alpine3.21` del stack bundled: **10/10 pass en 1.51s**. README.md + README.es.md ganaron sección "Run tests / Correr tests" con el comando exacto.
- [ ] [P1/C1] Cache — Document multi-instance warning + backend swap (Valkey/Dragonfly/KeyDB compat) in `.ai/specs/05-cache.md`
- [x] [P0/C5] Create `src/providers/mod.rs` — trait `ExchangeProvider`, registry, errors (2026-05-12, `src/providers/mod.rs` con trait + tipos + ProviderRegistry + ProviderError; `async-trait = "0.1"` agregado a Cargo.toml; registry vacío cableado en `_provider_registry` en main.rs)
- [x] [P0/C4] Create `src/providers/ve/bcv.rs` (refactor from existing scraper, implementing trait) (2026-05-20) — `BcvProvider` con `metadata()`, `supported_currencies()`, `schedule_hint()`, `fetch()` y `parse_bulk()`. Parser usa `rust_decimal::Decimal` ([ADR 0002](../decisions/0002-decimal-precision.md)), respeta `ctx.timeout`/`user_agent`, retorna `NoChange` cuando todos los `source_hash` calzan con `previous_hashes`, `RateLimited{retry_after_s}` cuando BCV responde 429. 7 unit tests pasan. Registrado en `ProviderRegistry::from_providers` en `main.rs`. **El scraper legacy `src/scrapers/ve/bcv_scraper.rs` sigue activo** — la migración del handler es la tarea siguiente.
- [x] [P1/C2] Migrate `f64` → `rust_decimal::Decimal` in `src/models.rs` (ADR 0002) (2026-05-20) — campos `rate`/`inverted_rate`/`previous_rate`/`percent_difference`/`amount_difference` ahora son `Option<Decimal>`. Serializa como string vía `#[serde(with = "rust_decimal::serde::str_option")]` para preservar precisión. Scraper actualizado para parsear con `Decimal::from_str` + `checked_div` para inverso. Sin `f64` ya en el código (solo mención en doc comment).
- [x] [P0/C3] Create `src/repository/rates_repo.rs` (insert, latest, previous, history) (2026-06-04) — módulo `src/repository/` con `RateRow` (FromRow), `RatesStatus` (sqlx::Type + serde con `rename_all = "snake_case"`), `InsertRate` con builder pattern, y las 4 queries: `insert_rate` (idempotente vía `ON CONFLICT DO NOTHING RETURNING`, devuelve `Option<i64>`), `latest_rate`, `previous_rate` (OFFSET 1 LIMIT 1), `history_range` (bounds opcionales con `$N::TIMESTAMPTZ IS NULL OR …`). Queries no-macro (`sqlx::query_as::<_, RateRow>`) — `cargo build` no requiere DB ni `.sqlx/` cache; migración a macros queda como follow-up cuando se agregue `cargo sqlx prepare` al CI. Reads filtran `is_active AND status = 'active'` por convención spec 03-orm. 3 unit tests sin DB (RatesStatus serialize, InsertRate defaults + builder). Wired en `main.rs` con `#[allow(dead_code)]` hasta que la capa de service/handlers la consuma.
- [ ] [P1/C3] Create `src/services/rate_service.rs` (computes previous_rate, % diff, status)
- [x] [P0/C3] Refactor BCV handlers to read DB/cache first, scrape only as fallback (2026-06-04) — `src/v1/ve/bcv/mod.rs` ahora ejecuta la cadena cache → DB → scrape con writes idempotentes hacia ambos lados después de cada scrape. Cache key única (`rate:ve_bcv:all:current`, TTL default 5 min — TODO: reemplazar por `valid_until - now()` cuando aterrice el `rate_service`); ambos endpoints comparten esa entrada y el handler per-currency filtra. DB path resuelve `ve_bcv` vía nuevo `providers_repo::find_id_by_code`, cada currency vía `currencies_repo::find_id_by_code`, y `rates_repo::latest_rate` por par. Partial coverage (alguna currency faltante) se trata como miss para evitar respuestas incompletas. Persistencia post-scrape es best-effort vía `rates_repo::insert_rate` (idempotente por `ON CONFLICT DO NOTHING`); `raw` snapshotea el `RateResponse` serializado para auditoría. Sin pool/sin seeds → DB step se saltea silenciosamente y cae al scrape. `previous_rate`/`%_difference`/`amount_difference`/`status` quedan en cero hasta el task de `rate_service`. Habilita el **[AppState refactor](#tarea-11--persistence--provider-abstraction)** parcialmente (PgPool + Cache cableados; ProviderRegistry queda para cuando el scheduler/service lo consuma).
- [x] [P2/C1] `RatesListResponse.rates`: `Vec<RateResponse>` → `BTreeMap<String, RateResponse>` (key = quote currency code) para lookup O(log n) y JSON más amigable (2026-05-19, `src/models.rs`, `src/scrapers/ve/bcv_scraper.rs`, `src/v1/ve/bcv/mod.rs`)
- [x] [P0/C1] ~~Create `.env.example` with DATABASE_URL, REDIS_URL, etc.~~ — cubierto por [`../../docker/env_template.env`](../../docker/env_template.env) (2026-05-12). Workflow de env pasa por `generate-env.sh`. `/.env` agregado al `.gitignore` igual.
- [ ] [P1/C3] Integration tests with `#[sqlx::test]` covering scrape → persist → cache → serve
- [~] [P2/C2] AppState refactor: add PgPool, RedisConn, ProviderRegistry — `Option<PgPool>` + `Cache` cableados en 2026-06-04 junto al BCV handler refactor. **Pendiente:** inyectar `ProviderRegistry` (queda en `main.rs` hasta que el scheduler / service layer lo consuma).

## Tarea 1.2 — Scheduler, retries, importer

**Specs:** [07-scheduler](../specs/07-scheduler.md), [08-importer](../specs/08-importer.md), [13-domain-rules](../specs/13-domain-rules.md).

- [x] [P0/C1] Add deps: tokio-cron-scheduler, csv (or csv-async) (2026-06-05) — `tokio-cron-scheduler = "0.10"` (per spec 07) y `csv-async = "1.3"` agregados a `Cargo.toml`. Elegido `csv-async` sobre `csv` síncrono porque el ejemplo de implementación de spec 08 usa `csv_async::AsyncReaderBuilder` (streaming async no-blocking) — la línea de deps "csv = 1.3" en el header de spec 08 quedó inconsistente con su propio código, seguimos la implementación. `cargo build` clean (28s con transitive deps fresh-compiled), `cargo test` → 10 passed / 10 ignored sin regresión. Habilita los siguientes tasks: `src/scheduler/mod.rs` bootstrap + `src/scheduler/job.rs` wrapper + `src/importer/mod.rs` streaming parser.
- [ ] [P0/C2] Migration: bulk_imports table
- [ ] [P0/C2] Seeds: holidays VE
- [ ] [P0/C4] Create `src/scheduler/mod.rs` with tokio-cron-scheduler bootstrap
- [ ] [P0/C4] Create `src/scheduler/job.rs` — generic wrapper with retry_policy + rate_fetch_attempts logging
- [ ] [P1/C2] Redis lock SETNX for concurrent fetch prevention
- [ ] [P0/C5] Create `src/providers/validity.rs` — declarative `validity_rule` engine (immediate, next_business_day, publish_for_window, fixed_period, intraday)
- [ ] [P1/C3] Test VE thu/fri publishing rule: thu 16:00 → fri 00:00 → mon 07:59 valid_until
- [ ] [P0/C4] Create `src/importer/mod.rs` — streaming parser CSV/TSV/PSV/TXT
- [ ] [P0/C3] Admin endpoint: `POST /admin/providers/{code}/import` (multipart streaming)
- [ ] [P0/C2] Admin endpoint: `GET /admin/imports/{id}` (status polling)
- [ ] [P2/C3] CLI binary `src/bin/importer.rs` for offline bulk imports
- [ ] [P0/C3] Public endpoint: `GET /v1/{country}/{provider}/{currency}/history?from=&to=&granularity=`
- [ ] [P1/C2] Tests for scheduler firing, validity windows, importer happy path + errors

## Tarea 1.3 — Multi-country expansion

- [ ] [P0/C2] Generalize routes: `/v1/{country}/{provider}/{currency}` (parametrize country)
- [ ] [P1/C3] Implement provider AR/BCRA (Argentina) — including currency `ARS`
- [ ] [P2/C3] Implement provider CO/Banrep (Colombia) — currency `COP`
- [ ] [P2/C3] Implement provider MX/Banxico (Mexico) — currency `MXN`
- [ ] [P0/C1] Migration: seed countries (AR, CO, MX) + currencies (ARS, COP, MXN)
- [ ] [P1/C2] Tests for each new provider (mock HTTP response, verify parsing)
