English | [Español](./README.es.md)

# ExchangeRate API

A high-performance RESTful API for multi-country exchange rate queries (BCV, BCRA, Banrep, etc.) with persistence, caching, scheduling, authentication and subscription plans.

> Project documentation lives in [`.ai/`](.ai/). Start with [`.ai/README.md`](.ai/README.md) for the full picture (roadmap, specs, ADRs, playbooks).

## Stack

Rust + Axum + PostgreSQL + Redis + Traefik. See [`CLAUDE.md`](CLAUDE.md) for the full stack overview.

## Environment variables

Loaded from `.env`. Minimum required to run locally:

| Variable | Default | Description |
|---|---|---|
| `PORT` | `8181` | Listen port |
| `ALLOWED_ORIGINS` | `*` | CORS allowed origins (comma-separated; `*` = allow-all, dev only) |
| `RUST_LOG` | `info` | tracing log level filter |
| `TZ` | `America/Caracas` | Server timezone |

A complete `.env.example` will be added in Phase 1 with `DATABASE_URL`, `REDIS_URL`, `JWT_SECRET`, etc.

## Run locally

```bash
cargo run
# Server listens on http://0.0.0.0:8181
```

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

## Available endpoints (current MVP)

```
GET /                                  → "Currency Rates API RESTful"
GET /v1                                → API metadata + route catalog
GET /v1/ve                             → Available exchange rate sources for Venezuela
GET /v1/ve/bcv                         → All BCV rates (USD, EUR, CNY, RUB, TRY)
GET /v1/ve/bcv/{currency}              → Single rate (currency case-insensitive)
```

Full OpenAPI / Swagger UI will be served at `/docs` once `utoipa` is wired (Phase 4+).

## Documentation

- [`.ai/ROADMAP.md`](.ai/ROADMAP.md) — phases, deliverables, timeline.
- [`.ai/specs/`](.ai/specs/) — technical specs by area (framework, DB, ORM, REST, cache, auth, billing, …).
- [`.ai/decisions/`](.ai/decisions/) — frozen architectural decisions (ADRs).
- [`.ai/context/`](.ai/context/) — domain glossary, current state, monetization model, financial projections.

## License

[Apache-2.0](./LICENCE).
