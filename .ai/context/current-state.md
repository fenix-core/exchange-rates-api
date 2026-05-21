# current-state.md — Qué existe HOY en el repo

> Snapshot del estado actual del código. Útil para que la IA distinga lo planeado (en `ROADMAP.md`) de lo construido. **Mantener actualizado al final de cada fase.**

Última actualización: **2026-05-02** (al crear la estructura `.ai/`).

## Resumen ejecutivo

Microservicio Rust + Actix-web stateless con **un solo proveedor** (BCV de Venezuela). Todo se scrapea on-demand por request. Sin DB, sin Redis, sin scheduler, sin auth, sin billing. Es un **proof-of-concept** funcional pero lejos del SaaS planeado.

## Stack actual (`Cargo.toml`)

```toml
actix-web = "4.11.0"        # ← se removerá en Fase 1 Tarea 0 (migración a Axum)
actix-cors = "0.7.1"        # ← se removerá en Fase 1 Tarea 0
tokio = "1.4.51"
serde = "1.0.219"
serde_json = "1"
reqwest = { version = "0.12", features = ["rustls-tls"] }
scraper = "0.23"
chrono = "0.4.41"
log = "0.4.27"
env_logger = "0.11.8"
simple_logger = "5.0.0"
dotenv = "0.15.0"
```

**Pendiente decidido pero no aplicado:** migrar `actix-web` → `axum 0.8` + `tower-http`. Ver [ADR 0005](../decisions/0005-framework-axum.md). El binario sigue corriendo en Actix hasta que arranque Fase 1.

**No hay:** axum, tower, tower-http, sqlx, redis, tokio-cron-scheduler, rust_decimal, jsonwebtoken, argon2, csv, utoipa, rsql-rs.

## Estructura de `src/`

```
src/
├── main.rs                       # Bootstrap Actix, CORS, registra rutas (se reescribe a Axum en Fase 1 Tarea 0)
├── models.rs                     # RateResponse, RatesListResponse, SourceInfo, ApiInfoResponse
├── app_state.rs                  # AppState (vacío hoy, sólo placeholder)
├── v1/
│   ├── root.rs                   # GET /v1 — info de la API
│   └── ve/
│       ├── sources.rs            # GET /v1/ve — lista sources de Venezuela
│       └── bcv/
│           └── mod.rs            # GET /v1/ve/bcv, /usd, /eur, /cny, /rub, /try
└── scrapers/
    └── ve/
        ├── mod.rs
        └── bcv_scraper.rs        # Scraper HTML de bcv.org.ve
```

## Endpoints existentes

| Endpoint | Status |
|---|---|
| `GET /` | "Currency Rates API RESTful" |
| `GET /v1` | JSON con info de la API (versión, rutas) |
| `GET /v1/ve` | Lista de sources del país (sólo BCV hoy) |
| `GET /v1/ve/bcv` | Todas las tasas BCV scrapeadas en vivo |
| `GET /v1/ve/bcv/usd` | Tasa USD |
| `GET /v1/ve/bcv/eur` | Tasa EUR |
| `GET /v1/ve/bcv/cny` | Tasa CNY |
| `GET /v1/ve/bcv/rub` | Tasa RUB |
| `GET /v1/ve/bcv/try` | Tasa TRY |

Cada request a `/v1/ve/bcv/...` dispara un fetch HTTP fresco a `bcv.org.ve` y parsea el HTML.

## Modelos (`src/models.rs`)

`RateResponse` ya tiene los campos finales planeados:
- `source`, `currency`, `base_currency`, `timestamp`
- `rate`, `inverted_rate` ← **hoy `f64`, deben ser `Decimal`**
- `previous_rate`, `percent_difference`, `amount_difference` ← **hoy siempre 0** (no hay histórico)
- `status` ← `<` down, `=` same, `>` up, `?` unknown ← **hoy siempre `?`**

Builder pattern implementado.

## Configuración (`.env`)

```
RUST_LOG=info
PORT=8181
EXTERNAL_PORT=8181
ALLOWED_ORIGINS=*
VERSION=1.0.0-dev
TZ=America/Caracas
```

## Docker

`docker/docker-compose.yaml` con perfiles `api` (default), `database`, `cache`. Imagen rest-api: `fenixcoreenterprises/exchange-rates-api:0.0.011-alpine`. Postgres 16 y Redis 7 con healthchecks y volúmenes declarados (arrancan vía perfiles).

Dockerfiles: `docker/debian.Dockerfile`, `docker/alpine.Dockerfile` (build context = repo root).

## Infraestructura en producción (snapshot 2026-05-20)

- **VPS**: Contabo Cloud VPS 20 (Ubuntu, host compartido con otros proyectos del mismo dueño). Coincide con [ADR 0008](../decisions/0008-infrastructure.md).
- **Dominio**: `jeaninformatico.com` registrado en **Cloudflare** (DNS + registrar). Subdominio `rates-api.jeaninformatico.com` apunta al VPS.
- **App en vivo**: https://rates-api.jeaninformatico.com/ — sirve el MVP actual (scrape on-demand de BCV, sin persistencia).
- **Proxy al borde**: nginx-proxy-manager (NPM), no Traefik. Maneja TLS Let's Encrypt + subdominios para todos los proyectos del VPS. Ver [ADR 0010](../decisions/0010-proxy-two-tier.md) que supersede la sección Traefik-at-edge del ADR 0008.
- **Traefik interno**: ❌ aún no instalado dentro del stack `exchange-rates-api` — pendiente para cuando se activen las réplicas + zero-downtime via docker-rollout.
- **Réplicas**: 1 (no hay balanceo todavía).
- **Cloudflare R2**: ❌ no configurado (no urgente — entra cuando haya exports/backups grandes).
- **Backups Postgres**: N/A todavía (Postgres no corre en prod).

## Lo que NO existe (a construir)

- ❌ PostgreSQL (driver, migraciones, repositorios)
- ❌ Redis (cache, locks, quotas)
- ❌ Trait `ExchangeProvider` (todo está acoplado a BCV)
- ❌ Cualquier provider que no sea BCV
- ❌ Scheduler de fondo (`tokio-cron-scheduler`)
- ❌ Retries con backoff
- ❌ Validity windows / regla VE jueves-viernes
- ❌ Bulk importer
- ❌ Endpoint `/history`
- ❌ Auth (JWT, API keys, hash de passwords)
- ❌ Planes / suscripciones / quotas
- ❌ Developer License
- ❌ Plugins (Shopify/PrestaShop)
- ❌ Webhooks
- ❌ Frontend web
- ❌ App móvil
- ❌ Observabilidad (`tracing`, métricas Prometheus)
- ❌ Documentación OpenAPI / Swagger UI (`utoipa`)
- ❌ Filtros complejos vía RSQL en endpoints de listado e historial

## Próximo paso esperado

Iniciar **Fase 1** del [`ROADMAP.md`](../ROADMAP.md):
1. **Tarea 0:** migrar `actix-web` → `axum 0.8` + `tower-http` (semana 1).
2. **Tarea 1+:** cimentar persistencia + abstracción de providers (sqlx, Redis, trait `ExchangeProvider`).
