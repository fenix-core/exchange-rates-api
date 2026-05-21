# Checklist operacional del roadmap

> **Propósito:** vista táctica del [ROADMAP](ROADMAP.md). Subtareas atómicas, taggeadas con **prioridad + complejidad**, para elegir qué hacer según el tiempo/contexto disponible.
>
> **No reemplaza el ROADMAP** — el roadmap explica el "por qué" y el "cuándo" estratégico; este checklist es el "qué hago hoy".
>
> **Mantener actualizado:** marcar `- [x]` con fecha al completar. Al cierre de cada sesión, actualizar también [`context/current-state.md`](context/current-state.md).

## Cómo leer las etiquetas

Cada subtarea lleva `[P/C]` donde:

### Prioridad (P)

| Tag | Significado | Usar cuando… |
|---|---|---|
| **P0** | Blocker / crítico | El resto de la fase depende de esto |
| **P1** | Alta | Genera revenue, desbloquea múltiples tareas, o resuelve riesgo grande |
| **P2** | Estándar | Trabajo normal del roadmap |
| **P3** | Nice-to-have / wishlist | Mejora pero no urgente |

### Complejidad (C)

| Tag | Esfuerzo aprox. | Ejemplo |
|---|---|---|
| **C1** | < 30 min | Config change, single line edit, agregar dep |
| **C2** | 30 min - 2 h | Un módulo, patrón conocido, sin research |
| **C3** | 2 h - 1 día | Multi-archivo, algo de investigación |
| **C4** | 1-3 días | Cross-cutting, varios subsistemas |
| **C5** | 3+ días | Arquitectural, decisiones/research importante |

### Criterios para elegir tarea

- **Poco tiempo (30min - 2h):** filtrá visualmente por `C1` o `C2`. Hay muchos en cada fase.
- **Cliente quiere feature X:** buscá tareas con `P1`/`P0` en la fase correspondiente.
- **Sesión productiva larga (4+ horas):** atacá `C3`/`C4`. Si vas a hacer `C5`, plan mode obligatorio.
- **Sin prioridad externa:** ir top-down por orden del archivo (sigue secuencia del roadmap).

---

## Resumen ejecutivo

| Fase | Foco | Subtareas | Done | Pending | Estimado |
|---|---|---|---|---|---|
| **1** | API libre funcional | 48 | 25 | 23 | 8-12 semanas |
| **2** | Web frontend + ads | 12 | 0 | 12 | 4-6 semanas |
| **3** | Mobile app + ads | 13 | 0 | 13 | 4-6 semanas |
| **4** | Auth + límites | 17 | 0 | 17 | 4-6 semanas |
| **5** | Plan Pro flat | 11 | 0 | 11 | 2-4 semanas |
| **6** | Descuentos por ciclo | 7 | 0 | 7 | 1-2 semanas |
| **7** | Tarifa Developer | 10 | 0 | 10 | 3-4 semanas |
| **8** | Ad-free + plugins + obs | 16 | 0 | 16 | 6-8 semanas |
| **TOTAL** | | **134** | **25** | **109** | **32-48 semanas** |

> Estimados asumen ~20 hrs/semana de dev. Pueden bajar 30-50% con dedicación full-time, o subir 50-100% con interrupciones frecuentes.

---

## Fase 1 — Free functional API

### Tarea 1.0 — Migración Actix → Axum [DONE ✅ 2026-05-03]

- [x] [P0/C1] Update Cargo.toml deps (axum 0.8, tower, tower-http, tracing, thiserror, anyhow)
- [x] [P0/C2] Create `src/error.rs` with AppError + IntoResponse (RFC 7807)
- [x] [P0/C3] Rewrite `src/main.rs` with tokio::main + Router + tower layers
- [x] [P0/C2] Migrate handlers (root, sources, bcv) to Axum extractors
- [x] [P0/C1] Switch `log` → `tracing` in scraper
- [x] [P0/C1] `cargo build` clean + scraping verified working

### Tarea 1.1 — Persistence + provider abstraction

**Specs:** [02-database](specs/02-database.md), [03-orm](specs/03-orm.md), [05-cache](specs/05-cache.md), [06-providers](specs/06-providers.md). Playbooks: [new-migration](playbooks/new-migration.md), [new-provider](playbooks/new-provider.md).

- [x] [P0/C1] Add deps: sqlx, redis, rust_decimal, uuid, chrono-tz (2026-05-12)
- [x] [P0/C2] `docker-compose.yaml`: add postgres:16 + redis:7 services with healthchecks + volumes (2026-05-12, moved to `docker/` with `api`/`database`/`cache` profiles + secrets + env template)
- [x] [P0/C1] Create `migrations/` folder with `sqlx migrate add` initial (2026-05-12, `migrations/20260513024605_initial.sql`)
- [x] [P0/C3] Migration: setup extensions (pgcrypto, citext) + `set_updated_at()` trigger function (2026-05-12, en `migrations/20260513024605_initial.sql`)
- [x] [P0/C3] Migration: countries, currencies, providers (with retry_policy JSONB, validity_rule JSONB) (2026-05-12, en `migrations/20260513025357_catalogs_and_providers.sql`)
- [x] [P0/C3] Migration: rates, rate_fetch_attempts, holidays (2026-05-12, en `migrations/20260513025710_rates_attempts_holidays.sql`)
- [ ] [P0/C2] Seeds: VE country, USD/EUR/CNY/RUB/TRY currencies, BCV provider
- [x] [P0/C2] Create `src/db/mod.rs` with PgPool initialization (2026-05-12, `connect()` + `run_migrations()`, cableado opcional en main.rs)
- [x] [P0/C1] ~~Cache — Add dep: `moka = "0.12"` (feature `future`)~~ — N/A, fui DIY con `tokio::sync::RwLock<HashMap>` + tarea de cleanup (2026-05-12)
- [x] [P0/C3] Cache — Create `src/cache/` module: `mod.rs` (Cache enum + `build_cache()`) + `url.rs` + `memory.rs` + `error.rs` (2026-05-12)
- [~] [P0/C2] Cache — Implement Cache enum methods (get/set/set_ex/del/incr/incr_with_expire/set_nx/expire) dispatched a InMemory + Redis (2026-05-12). **Pendiente:** unit test con `tokio::time::pause()` para expiración.
- [x] [P0/C1] Cache — Wire `mod cache;` + `cache::build_cache()` in `src/main.rs` (log + `_cache` binding) (2026-05-12)
- [x] [P0/C2] Cache — Add `CACHE_*` envs to Dockerfiles + env_template + docker-compose passthrough (2026-05-12)
- [x] [P1/C1] Cache — Document `CACHE_*` in README.md + README.es.md (2026-05-12)
- [x] [P0/C3] Cache — Backend Redis: `src/cache/redis.rs` (RedisCache wrapping `redis::aio::ConnectionManager`) + extend Cache enum with `Redis` variant + dispatch arms (2026-05-12)
- [x] [P0/C1] Cache — Wire `"redis"` branch in `build_cache()` (`resolve_cache_url()` + connect) (2026-05-12)
- [ ] [P1/C2] Cache — Integration test Redis backend (requires running container, set/get/expire roundtrip)
- [ ] [P1/C1] Cache — Document multi-instance warning + backend swap (Valkey/Dragonfly/KeyDB compat) in `.ai/specs/05-cache.md`
- [x] [P0/C5] Create `src/providers/mod.rs` — trait `ExchangeProvider`, registry, errors (2026-05-12, `src/providers/mod.rs` con trait + tipos + ProviderRegistry + ProviderError; `async-trait = "0.1"` agregado a Cargo.toml; registry vacío cableado en `_provider_registry` en main.rs)
- [x] [P0/C4] Create `src/providers/ve/bcv.rs` (refactor from existing scraper, implementing trait) (2026-05-20) — `BcvProvider` con `metadata()`, `supported_currencies()`, `schedule_hint()`, `fetch()` y `parse_bulk()`. Parser usa `rust_decimal::Decimal` ([ADR 0002](decisions/0002-decimal-precision.md)), respeta `ctx.timeout`/`user_agent`, retorna `NoChange` cuando todos los `source_hash` calzan con `previous_hashes`, `RateLimited{retry_after_s}` cuando BCV responde 429. 7 unit tests pasan. Registrado en `ProviderRegistry::from_providers` en `main.rs`. **El scraper legacy `src/scrapers/ve/bcv_scraper.rs` sigue activo** — la migración del handler es la tarea siguiente.
- [x] [P1/C2] Migrate `f64` → `rust_decimal::Decimal` in `src/models.rs` (ADR 0002) (2026-05-20) — campos `rate`/`inverted_rate`/`previous_rate`/`percent_difference`/`amount_difference` ahora son `Option<Decimal>`. Serializa como string vía `#[serde(with = "rust_decimal::serde::str_option")]` para preservar precisión. Scraper actualizado para parsear con `Decimal::from_str` + `checked_div` para inverso. Sin `f64` ya en el código (solo mención en doc comment).
- [ ] [P0/C3] Create `src/repository/rates_repo.rs` (insert, latest, previous, history)
- [ ] [P1/C3] Create `src/services/rate_service.rs` (computes previous_rate, % diff, status)
- [ ] [P0/C3] Refactor BCV handlers to read DB/cache first, scrape only as fallback
- [x] [P2/C1] `RatesListResponse.rates`: `Vec<RateResponse>` → `BTreeMap<String, RateResponse>` (key = quote currency code) para lookup O(log n) y JSON más amigable (2026-05-19, `src/models.rs`, `src/scrapers/ve/bcv_scraper.rs`, `src/v1/ve/bcv/mod.rs`)
- [x] [P0/C1] ~~Create `.env.example` with DATABASE_URL, REDIS_URL, etc.~~ — cubierto por [`docker/env_template.env`](../docker/env_template.env) (2026-05-12). Workflow de env pasa por `generate-env.sh`. `/.env` agregado al `.gitignore` igual.
- [ ] [P1/C3] Integration tests with `#[sqlx::test]` covering scrape → persist → cache → serve
- [ ] [P2/C2] AppState refactor: add PgPool, RedisConn, ProviderRegistry

### Tarea 1.2 — Scheduler, retries, importer

**Specs:** [07-scheduler](specs/07-scheduler.md), [08-importer](specs/08-importer.md), [13-domain-rules](specs/13-domain-rules.md).

- [ ] [P0/C1] Add deps: tokio-cron-scheduler, csv (or csv-async)
- [ ] [P0/C2] Migration: bulk_imports table
- [ ] [P0/C2] Seeds: holidays VE
- [ ] [P0/C4] Create `src/scheduler/mod.rs` with tokio-cron-scheduler bootstrap
- [ ] [P0/C4] Create `src/scheduler/job.rs` — generic wrapper with retry_policy + rate_fetch_attempts logging
- [ ] [P1/C2] Redis lock SETNX for concurrent fetch prevention
- [ ] [P0/C5] Create `src/providers/validity.rs` — declarative `validity_rule` engine (immediate, next_business_day, publish_for_window, fixed_period)
- [ ] [P1/C3] Test VE thu/fri publishing rule: thu 16:00 → fri 00:00 → mon 07:59 valid_until
- [ ] [P0/C4] Create `src/importer/mod.rs` — streaming parser CSV/TSV/PSV/TXT
- [ ] [P0/C3] Admin endpoint: `POST /admin/providers/{code}/import` (multipart streaming)
- [ ] [P0/C2] Admin endpoint: `GET /admin/imports/{id}` (status polling)
- [ ] [P2/C3] CLI binary `src/bin/importer.rs` for offline bulk imports
- [ ] [P0/C3] Public endpoint: `GET /v1/{country}/{provider}/{currency}/history?from=&to=&granularity=`
- [ ] [P1/C2] Tests for scheduler firing, validity windows, importer happy path + errors

### Tarea 1.3 — Multi-country expansion

- [ ] [P0/C2] Generalize routes: `/v1/{country}/{provider}/{currency}` (parametrize country)
- [ ] [P1/C3] Implement provider AR/BCRA (Argentina) — including currency `ARS`
- [ ] [P2/C3] Implement provider CO/Banrep (Colombia) — currency `COP`
- [ ] [P2/C3] Implement provider MX/Banxico (Mexico) — currency `MXN`
- [ ] [P0/C1] Migration: seed countries (AR, CO, MX) + currencies (ARS, COP, MXN)
- [ ] [P1/C2] Tests for each new provider (mock HTTP response, verify parsing)

---

## Fase 2 — Web frontend + ads (repo separado)

> Stack: Next.js o Leptos. Repo nuevo `exchange-rates-web`. Hosting: Cloudflare Pages (free tier).

- [ ] [P0/C2] Crear repo `exchange-rates-web` + estructura inicial
- [ ] [P0/C3] Decisión Next.js vs Leptos (ADR en el repo nuevo, valida assumption "Rust full-stack")
- [ ] [P0/C3] Landing page con SEO básico (OG tags, sitemap, schema.org)
- [ ] [P0/C3] Dashboard de tasas (consume API pública)
- [ ] [P1/C3] Gráfico histórico (chart.js o plotly) — usa endpoint `/history`
- [ ] [P1/C3] Calculadora de conversión interactiva
- [ ] [P1/C3] Comparativa entre fuentes (BCV vs paralelo, BCV vs USDT)
- [ ] [P1/C2] Integración AdSense (necesita aprobación previa, ~1-2 semanas wait)
- [ ] [P1/C3] Endpoint API: `GET /v1/public/widget/{country}/{provider}` (CDN-friendly, ETag)
- [ ] [P2/C2] Widget embebible `<iframe>` para terceros
- [ ] [P0/C2] Deploy Cloudflare Pages + DNS subdomain
- [ ] [P2/C2] Analytics (Plausible self-hosted o Cloudflare Analytics built-in)

---

## Fase 3 — Mobile app + ads (repo separado)

> Stack: Flutter. Repo nuevo `exchange-rates-mobile`. Paralelizable con final de Fase 2.

- [ ] [P0/C2] Crear repo `exchange-rates-mobile` + Flutter init
- [ ] [P0/C3] Pantalla principal: cotizaciones del día (consume API pública)
- [ ] [P0/C3] Pantalla histórico (últimos 30/90/365 días + gráfico)
- [ ] [P1/C2] Calculadora de conversión
- [ ] [P1/C4] Widget home screen Android (KMM/native channel)
- [ ] [P1/C4] Widget home screen iOS (WidgetKit/native channel)
- [ ] [P0/C3] Integración AdMob (banner + intersticial)
- [ ] [P1/C2] Light/dark mode + persistencia preferencias
- [ ] [P0/C3] Build pipeline: Android APK + AAB + iOS IPA
- [ ] [P0/C2] Publicar Play Store (internal testing track)
- [ ] [P0/C2] Publicar App Store (TestFlight)
- [ ] [P2/C2] Crash reporting (Sentry self-hosted o Firebase Crashlytics — verificar ADR 0007)
- [ ] [P2/C3] AAB/APK directo en sitio web (LATAM sin acceso Play Store)

---

## Fase 4 — Auth + límites + trials

**Specs:** [09-auth](specs/09-auth.md), [04-rest-api](specs/04-rest-api.md). Playbook: [new-endpoint](playbooks/new-endpoint.md).

- [ ] [P0/C1] Add deps: jsonwebtoken, argon2, axum-extra (TypedHeader for Authorization)
- [ ] [P0/C2] Migration: users, plans (con solo Free inicial), api_keys, usage_counters
- [ ] [P0/C3] Create `src/auth/jwt.rs` — issue + verify access tokens (15min)
- [ ] [P0/C2] Create `src/auth/refresh.rs` — refresh tokens (30d) + revocation
- [ ] [P0/C2] Password hashing with argon2id (`src/auth/password.rs`)
- [ ] [P0/C3] Create `src/auth/api_key.rs` — gen `xrk_live_<prefix>_<secret>`, SHA-256 hash
- [ ] [P0/C3] Extractor `UserAuth(user_id, role)` via FromRequestParts
- [ ] [P0/C3] Extractor `AuthApiKey(ApiKeyContext)` with Redis cache lookup
- [ ] [P0/C4] Middleware `quota_guard` — INCR Redis daily/monthly buckets → 429 if exceeded
- [ ] [P0/C2] Pre-auth rate limit with `tower_governor` (IP-based, anti-abuse)
- [ ] [P0/C3] Endpoints: `/auth/register`, `/auth/login`, `/auth/refresh`, `/auth/logout`
- [ ] [P0/C3] Endpoints: `/me`, `/me/keys` (GET/POST/DELETE), `/me/usage`
- [ ] [P1/C3] Trial expiry mechanism: configurable days, after N days falls to Free limit
- [ ] [P1/C2] Configurable limits per user/key/IP (admin endpoints to modify)
- [ ] [P2/C3] Admin endpoints: `/admin/users` (list, ban, change role)
- [ ] [P1/C3] Email verification flow (cuando se decida email provider — ver riesgo abajo)
- [ ] [P1/C2] Forgot password flow

> **Bloqueante a decidir antes:** email provider (Postfix self-hosted vs Mailtrap free vs AWS SES pay-as-you-go). Abrir ADR cuando se llegue a esta fase.

---

## Fase 5 — Plan Pro flat (precio único)

**Specs:** [10-billing](specs/10-billing.md).

- [ ] [P0/C1] Add deps: stripe-rust (oficial o async-stripe), hmac, sha2
- [ ] [P0/C2] Migration: subscriptions table
- [ ] [P0/C2] Seed: plan `pro` (precio único, ej. $5/mo flat fair-use)
- [ ] [P0/C3] Stripe integration `src/billing/stripe.rs` — create checkout session, manage subscriptions
- [ ] [P0/C4] MercadoPago client custom (no hay crate oficial Rust maduro)
- [ ] [P0/C3] Webhook receiver `POST /webhooks/stripe` — verify HMAC signature + idempotency
- [ ] [P0/C3] Webhook receiver `POST /webhooks/mercadopago`
- [ ] [P0/C3] Endpoints: `/me/subscription/checkout`, `/me/subscription/cancel`, `/me/subscription`
- [ ] [P0/C3] Cron job: `subscriptions.status=past_due` → grace 3 days → downgrade to Free
- [ ] [P1/C2] Tests: webhook idempotency, subscription lifecycle transitions
- [ ] [P2/C2] Admin dashboard: list subscriptions, manual override

---

## Fase 6 — Descuentos por ciclo de facturación

**Doc:** [`context/financial-projections.md`](context/financial-projections.md) sección pricing por ciclo.

- [ ] [P0/C1] Migration: add `billing_cycle` ENUM (`monthly`, `quarterly`, `semiannual`, `annual`) to subscriptions
- [ ] [P0/C2] Configurar 4 price IDs en Stripe (uno por ciclo) + en MercadoPago
- [ ] [P0/C2] Lógica de descuento en checkout: mensual 0%, trim 10%, sem 15%, anual 20%
- [ ] [P1/C3] Checkout UI muestra 4 ciclos con savings calculados ("ahorrá $12 con anual")
- [ ] [P1/C2] Default sugerido: semestral (lock-in vs margen, ver financial-projections.md)
- [ ] [P2/C2] Refund policy en cancelación mid-ciclo (decidir: prorrateado vs no-refund)
- [ ] [P1/C2] Tests: checkout trim/sem/anual + Stripe webhook handling

---

## Fase 7 — Tarifa Developer / Distribuidor

**Specs:** [10-billing](specs/10-billing.md) sección "Developer License".

- [ ] [P0/C2] Migration: developer_licenses, licensed_keys
- [ ] [P0/C1] Config global `min_licenses_for_developer_tier` (env var o settings table, default 3 o 5)
- [ ] [P0/C3] Lógica de qualification: usuario con >= N licencias activas → unlock Developer pricing
- [ ] [P0/C2] Pricing escalonado opcional: 3-9 = 5% off, 10-49 = 15% off, 50+ = 25% off
- [ ] [P0/C3] Endpoints `/me/license/keys` (CRUD subkeys con scope geográfico)
- [ ] [P0/C3] Endpoint `/me/license/usage` (uso desagregado por subkey)
- [ ] [P1/C3] Endpoint `/me/license/clients` (gestión cliente final del distribuidor)
- [ ] [P1/C3] Billing agregado: dev paga total, subkeys consumen bucket compartido
- [ ] [P2/C2] Admin endpoint: ajustar `min_licenses` sin redeploy
- [ ] [P1/C3] Tests: revocación propaga a Redis < 1s, scope geográfico bloquea correctamente

---

## Fase 8 — App ad-free + plugins + observability + extras

> Mezcla varias features. Priorizar según demanda.

### Sub-tarea 8.1 — App ad-free (mobile)

- [ ] [P1/C3] IAP Flutter (one-time $1.99 o $0.99/mo)
- [ ] [P1/C2] Backend: flag `ad_free` en cuenta usuario, sincronizado vía IAP receipt
- [ ] [P1/C2] App: detect flag, hide AdMob calls

### Sub-tarea 8.2 — Plugins (repos separados)

- [ ] [P2/C2] Migration: plugin_keys
- [ ] [P2/C3] Endpoint `POST /plugins/{shopify|prestashop}/activate` valida `purchase_token`
- [ ] [P2/C5] Repo `exchange-rates-prestashop` — módulo PHP (stack desconocido para owner)
- [ ] [P2/C5] Repo `exchange-rates-shopify` — app Node/Remix (stack desconocido para owner)

### Sub-tarea 8.3 — Webhooks (outgoing a clientes)

**Spec:** [11-webhooks](specs/11-webhooks.md).

- [ ] [P2/C2] Migration: webhooks, webhook_deliveries, alert_rules
- [ ] [P2/C3] Create `src/webhooks/mod.rs` con firma HMAC-SHA256
- [ ] [P2/C3] Worker delivery con backoff exponencial + dead-letter
- [ ] [P2/C2] Endpoints `/me/webhooks` (CRUD) + `/me/webhooks/{id}/test`
- [ ] [P2/C3] Eventos: `rate.updated`, `rate.threshold_crossed`, `provider.fetch_failed`
- [ ] [P2/C3] Alert rules con condiciones JSONB (`abs_change_pct`, `cross_above`, etc.)

### Sub-tarea 8.4 — Observability + hardening

**Spec:** [12-observability](specs/12-observability.md).

- [ ] [P1/C3] Setup OpenTelemetry + tracing-opentelemetry
- [ ] [P1/C3] Self-hosted Grafana + Prometheus + Loki + Tempo (docker-compose extra)
- [ ] [P1/C3] axum-prometheus métricas HTTP
- [ ] [P1/C3] Métricas custom (rate_fetch_duration, cache_hits, quota_exceeded)
- [ ] [P1/C2] Health endpoints (`/health/live`, `/health/ready`, `/health/startup`)
- [ ] [P2/C2] Upptime status page (repo separado, GitHub Actions)
- [ ] [P2/C3] Swagger UI via utoipa + utoipa-axum (`/docs`, `/openapi.json`)
- [ ] [P3/C4] API `/v2` con breaking changes (rates como decimal string)
- [ ] [P3/C3] k6 load tests (objetivo: p95 < 50ms a 5k rps en endpoint cacheado)

---

## Tareas transversales (independientes de fase)

### CI/CD

- [ ] [P1/C2] GitHub Actions: `cargo test`, `cargo clippy`, `cargo fmt --check`
- [ ] [P1/C3] CI workflow `release.yml`: build multi-arch + push GHCR + Docker Hub (ver spec 14)
- [ ] [P1/C2] CI offline builds con `cargo sqlx prepare` + `.sqlx/` commit
- [x] [P0/C1] `publish.yaml`: `docker/metadata-action@v6` con `flavor: latest=false` + `enable=${{ !github.event.release.prerelease }}` para que `:alpine` y `:latest` no se muevan en prereleases (2026-05-20). Tags versionados siempre suben (`vX.Y.Z-alpine`, `vX.Y.Z`). Cache GHA scope separado por flavor (`-alpine` / `-debian`).
- [x] [P0/C1] `migrations/` agregado al `COPY` en `alpine.Dockerfile` y `debian.Dockerfile` — requerido por `sqlx::migrate!()` que embebe los `.sql` en compile-time (2026-05-20).
- [x] [P0/C2] Fix cache de deps en Dockerfiles: dummy build de alpine ahora usa `--target x86_64-unknown-linux-musl` + `RUSTFLAGS="-C target-feature=+crt-static"` (antes compilaba para host → cache inservible); `rm -rf target/.../deps/*` reemplazado por borrado selectivo de solo los artefactos del crate placeholder, preservando deps de terceros (2026-05-20).
- [ ] [P2/C1] `publish.yaml`: separar scope de cache GHA por matrix.platform (`-${{ matrix.platform }}`) para que `linux/amd64` y `linux/amd64/v2` no carreteen por el mismo slot.
- [ ] [P2/C2] Dependabot config (auto-update minor versions)
- [ ] [P2/C3] cargo-audit en CI para CVEs

### Documentation / DX

- [ ] [P2/C2] Doc comments rustdoc en módulos públicos (`///` con ejemplos)
- [ ] [P2/C2] CONTRIBUTING.md (basado en ADR 0009)
- [ ] [P2/C3] Setup script `scripts/dev-setup.sh` (provision local: PG, Redis, seeds)

### Deployment

- [x] [P0/C3] Provisión VPS Contabo Cloud VPS 20 — Ubuntu corriendo, app servida en https://rates-api.jeaninformatico.com/ (2026-05-20). Ver [ADR 0008](decisions/0008-infrastructure.md).
- [x] [P0/C1] Cloudflare DNS + registrar de `jeaninformatico.com` apuntando al VPS (2026-05-20).
- [ ] [P2/C2] Setup Cloudflare R2 (bucket creado + credenciales en CI) — pendiente, no urgente hasta tener exports/backups grandes.
- [x] [P0/C2] TLS automático Let's Encrypt vía **nginx-proxy-manager** al borde (decisión per [ADR 0010](decisions/0010-proxy-two-tier.md), no Traefik). NPM ya manejaba otros subdominios del VPS (2026-05-20).
- [ ] [P0/C3] Setup Traefik **interno** dentro del stack para balanceo de réplicas + service discovery por labels Docker. Red `secure_proxy_network` external compartida con NPM. Ver [ADR 0010](decisions/0010-proxy-two-tier.md).
- [ ] [P1/C2] Actualizar [`specs/14-infrastructure.md`](specs/14-infrastructure.md) reflejando el modelo 2-capas (NPM al borde + Traefik per-stack) per ADR 0010.
- [ ] [P0/C3] Deploy script `deploy/deploy.sh` con docker-rollout (requiere Traefik interno listo).
- [ ] [P0/C2] Backup automatizado: cron + `pg_dump` + retención 30 días (aplica cuando Postgres esté en prod).
- [ ] [P1/C2] Disaster recovery runbook (`playbooks/disaster-recovery.md` — pendiente).
- [ ] [P1/C2] Test de restore mensual programado.

### Compliance / Legal

- [ ] [P1/C2] Revisión TOS scraping BCV y otros bancos centrales (riesgo legal)
- [ ] [P1/C2] Privacy Policy + Terms of Service (web + mobile)
- [ ] [P2/C3] GDPR-ready: data export endpoint para usuarios EU futuros
- [ ] [P2/C3] Cookie consent banner (web)

### Scheduler abstraction (wishlist)

> Pensado para fase post-Fase 8 o cuando la carga de jobs justifique externalizar el cron engine.
> Permitir swappear entre `tokio-cron-scheduler` (in-process, default) y schedulers externos
> (dkron, rundeck, n8n, airflow, otros). El backend concreto se decide al implementar
> con un ADR documentando criterios (carga, observabilidad, ops cost, lenguaje del equipo).

- [ ] [P3/C2] Escribir ADR `0012-scheduler-backend.md` enumerando candidatos (tokio-cron-scheduler, dkron, rundeck, n8n, airflow) y criterios de selección — sin congelar elección.
- [ ] [P3/C4] Diseñar trait `SchedulerBackend` (`schedule_job` / `cancel_job` / `list_jobs` / `name`) en `src/scheduler/mod.rs` para abstraer el motor de cron.
- [ ] [P3/C2] Implementar `TokioCronSchedulerBackend` (default in-process, envuelve el código existente sin cambiar comportamiento).
- [ ] [P3/C2] Selector por env: `SCHEDULER_BACKEND=tokio_cron_scheduler|dkron|rundeck|n8n|airflow` + config opcional (URL, token).
- [ ] [P3/C3] Adaptador `DkronBackend` — distributed cron en Go, REST API.
- [ ] [P3/C3] Adaptador `RundeckBackend` — Java-based job scheduler, REST API.
- [ ] [P3/C3] Adaptador `N8nBackend` — webhook trigger desde n8n hacia API.
- [ ] [P3/C4] Adaptador `AirflowBackend` — DAG trigger via REST API.
- [ ] [P3/C3] Tabla `scheduler_config` en DB (`backend_type` enum, `connection_url`, `auth_token_encrypted`, `is_active`) para configuración persistente — alternativa a env-only, útil para multi-backend o cambios sin redeploy.
- [ ] [P3/C2] Endpoint REST callback `POST /v1/internal/scheduler/trigger/{provider_code}` con auth HMAC para que schedulers externos disparen jobs.
- [ ] [P3/C2] Actualizar [`specs/07-scheduler.md`](specs/07-scheduler.md) documentando los backends + tabla de pros/contras (in-process vs externo).

---

## Notas operativas

### Cómo trabajar este checklist

1. **Antes de cada sesión** decidir criterio: tiempo disponible, prioridad de negocio, fase actual.
2. **Filtrar mentalmente** por tags `[P/C]` según el criterio.
3. **Marcar `- [x]` con fecha** al completar (ej. `- [x] [P0/C1] foo — 2026-05-15`).
4. **Si descubrís subtareas adicionales** mientras trabajás, agregalas aquí en lugar de hacerlo silenciosamente.
5. **No marcar prematuramente** — solo cuando esté tested + committed.

### Mantener sincronizado con realidad

- Si una tarea cambia de scope drásticamente → editar la descripción.
- Si se agrega una fase → agregar sección nueva en este archivo y en el ROADMAP.
- Si se renumeran fases → buscar/reemplazar consistente.
- Si un tag de prioridad/complejidad estaba mal estimado → corregirlo después de hacer la tarea (con la lección aprendida).

### Sugerencia: revisar cada 2 semanas

Cada 2 semanas hacer un sweep: ¿qué se completó? ¿qué se postergó? ¿hay nuevas prioridades del negocio? Actualizar la tabla de resumen al inicio.

## Referencias

- [`ROADMAP.md`](ROADMAP.md) — visión estratégica.
- [`context/current-state.md`](context/current-state.md) — qué existe en código HOY.
- [`context/financial-projections.md`](context/financial-projections.md) — números para decidir prioridad por revenue.
- [`playbooks/`](playbooks/) — checklists por tipo de tarea (new-provider, new-endpoint, new-migration).
