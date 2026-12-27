# Specs técnicas — Overview

Esta carpeta contiene las **especificaciones técnicas** del proyecto: cómo implementar cada área. Complementa al [`ROADMAP.md`](https://github.com/fenix-core/exchange-rates-stack/blob/main/.ai/ROADMAP.md) que define qué se construye.

## Índice

| # | Spec | Cubre |
|---|---|---|
| 01 | [framework.md](01-framework.md) | Axum: setup, extractors, tower layers, error handling |
| 02 | [database.md](02-database.md) | PostgreSQL: schema completo, índices, naming, tipos |
| 03 | [orm.md](03-orm.md) | sqlx: consultas, migraciones, transacciones |
| 04 | [rest-api.md](04-rest-api.md) | Diseño REST: rutas, versionado, status codes, paginación |
| 05 | [cache.md](05-cache.md) | Redis: keys, TTL dinámico, locks, invalidación |
| 06 | [providers.md](06-providers.md) | Trait `ExchangeProvider`, registro, errores |
| 07 | [scheduler.md](07-scheduler.md) | `tokio-cron-scheduler`, validity rules, holidays |
| 08 | [importer.md](08-importer.md) | Bulk import CSV/TSV/PSV/TXT, streaming, validación |
| 09 | [auth.md](09-auth.md) | JWT + API keys: generación, hashing, scopes, revocación |
| 10 | [billing.md](10-billing.md) | Planes, suscripciones, quotas, Developer License, plugins |
| 11 | [webhooks.md](11-webhooks.md) | Eventos, firma HMAC, reintentos, dead-letter |
| 12 | [observability.md](12-observability.md) | tracing, OpenTelemetry, métricas, logging |
| 13 | [domain-rules.md](13-domain-rules.md) | Regla VE jueves/viernes, holidays, validity windows |
| 14 (hub) | [infrastructure.md](https://github.com/fenix-core/exchange-rates-stack/blob/main/.ai/specs/14-infrastructure.md) | Docker Compose, Traefik, deploy zero-downtime, Cloudflare DNS |
| 15 | [provider-binance-p2p.md](15-provider-binance-p2p.md) | Binance P2P (USDT/VES, dólar paralelo), `trade_side`, agregador Dólar Promedio |

## Cómo se relacionan

```
┌────────────────────────────────────────────────────────────────────┐
│                     HTTP layer (01-framework)                       │
│            ┌──────────────────────────────────────┐                 │
│            │  REST API design (04-rest-api)       │                 │
│            │  Auth middleware (09-auth)            │                 │
│            │  Quota guard (10-billing)             │                 │
│            │  Observability (12-observability)     │                 │
│            └──────────────────────────────────────┘                 │
│                              │                                       │
│            ┌─────────────────┴────────────────────┐                 │
│            ▼                                       ▼                 │
│   ┌──────────────────┐                   ┌─────────────────┐        │
│   │ Handlers         │                   │ Webhook engine  │        │
│   │ Read-through     │                   │ (11-webhooks)   │        │
│   │ cache → DB → ... │                   └─────────────────┘        │
│   └──────────────────┘                                               │
│            │                                                         │
│            ▼                                                         │
│   ┌──────────────────────────────────────────────────────┐          │
│   │   Domain layer                                        │          │
│   │   - ExchangeProvider trait (06-providers)             │          │
│   │   - Validity rules (13-domain-rules)                  │          │
│   │   - Bulk importer (08-importer)                       │          │
│   └──────────────────────────────────────────────────────┘          │
│            │                                                         │
│            ├──────────────► Cache (05-cache)                         │
│            └──────────────► Repository (03-orm) → DB (02-database)   │
│                                                                      │
│   Background:                                                        │
│   ┌──────────────────────────────────────────────────────┐          │
│   │   Scheduler (07-scheduler)                            │          │
│   │   - Lee providers de DB                               │          │
│   │   - Aplica retry_policy                               │          │
│   │   - Llama provider.fetch()                            │          │
│   │   - Persiste, invalida cache, dispara webhooks        │          │
│   └──────────────────────────────────────────────────────┘          │
└────────────────────────────────────────────────────────────────────┘
```

## Convenciones globales

- **Idioma:** código, comentarios y logs en inglés; docs en español ([ADR 0009](https://github.com/fenix-core/exchange-rates-stack/blob/main/.ai/decisions/0009-code-conventions.md)).
- **Decimal:** `rust_decimal::Decimal`, nunca `f64`. Ver [decisions/0002-decimal-precision.md](../decisions/0002-decimal-precision.md).
- **Errores:** tipos propios con `thiserror`. Conversión a HTTP vía `axum::response::IntoResponse` impl en `AppError` (problem+json).
- **Logging:** `tracing` con spans estructurados. Ver [12-observability.md](12-observability.md).
- **Tests:** `#[sqlx::test]` para integración con DB efímera por test.
- **Naming SQL:** `snake_case`, plurales para tablas (`rates`, `providers`).
- **Naming Rust:** `snake_case` para funciones/módulos, `PascalCase` para tipos.
