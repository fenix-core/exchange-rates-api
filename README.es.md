Español | [English](./README.md)

# ExchangeRate API

API RESTful de alto rendimiento para consultas de tasas de cambio multi-país (BCV, BCRA, Banrep, etc.) con persistencia, caché, scheduler, autenticación y planes de suscripción.

> La documentación del proyecto vive en [`.ai/`](.ai/). Empezar por [`.ai/README.md`](.ai/README.md) para el panorama completo (roadmap, specs, ADRs, playbooks).

## Stack

Rust + Axum + PostgreSQL + Redis + Traefik. Ver [`CLAUDE.md`](CLAUDE.md) para el stack completo.

## Variables de entorno

Cargadas desde `.env`. Mínimas para correr local:

| Variable | Default | Descripción |
|---|---|---|
| `PORT` | `8181` | Puerto de escucha |
| `ALLOWED_ORIGINS` | `*` | Orígenes CORS permitidos (separados por coma; `*` = allow-all, solo dev) |
| `RUST_LOG` | `info` | Filtro de log de tracing |
| `TZ` | `America/Caracas` | Timezone del servidor |

Un `.env.example` completo se agregará en Fase 1 con `DATABASE_URL`, `REDIS_URL`, `JWT_SECRET`, etc.

## Correr local

```bash
cargo run
# Servidor escucha en http://0.0.0.0:8181
```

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

## Endpoints disponibles (MVP actual)

```
GET /                                  → "Currency Rates API RESTful"
GET /v1                                → Metadata de la API + catálogo de rutas
GET /v1/ve                             → Fuentes de tasas disponibles para Venezuela
GET /v1/ve/bcv                         → Todas las tasas BCV (USD, EUR, CNY, RUB, TRY)
GET /v1/ve/bcv/{currency}              → Una tasa específica (currency case-insensitive)
```

OpenAPI / Swagger UI completo se servirá en `/docs` cuando se integre `utoipa` (Fase 4+).

## Documentación

- [`.ai/ROADMAP.md`](.ai/ROADMAP.md) — fases, entregables, timeline.
- [`.ai/specs/`](.ai/specs/) — specs técnicas por área (framework, DB, ORM, REST, cache, auth, billing, …).
- [`.ai/decisions/`](.ai/decisions/) — decisiones arquitectónicas congeladas (ADRs).
- [`.ai/context/`](.ai/context/) — glosario del dominio, estado actual, modelo de monetización, proyecciones financieras.

## Licencia

[Apache-2.0](./LICENCE).
