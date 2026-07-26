# Fase 8 — App ad-free + plugins + observability + extras

> Canonical de tareas de esta fase. Convenciones P/C y criterios viven en [`../checklist.md`](../checklist.md).
> Vista por dominio: [`../checklist-vertical.md`](../checklist-vertical.md).

> Mezcla varias features. Priorizar según demanda.

<!-- resumen-totales:start -->
| Tareas | Hechas | Pendientes | % avance | Estado |
|---|---|---|---|---|
| 22 | 0 | 22 | 0% | 🔲 Por iniciar |
<!-- resumen-totales:end -->

## Sub-tarea 8.1 — App ad-free (mobile)

- [ ] [P1/C3] IAP Flutter (one-time $1.99 o $0.99/mo)
- [ ] [P1/C2] Backend: flag `ad_free` en cuenta usuario, sincronizado vía IAP receipt
- [ ] [P1/C2] App: detect flag, hide AdMob calls

## Sub-tarea 8.2 — Plugins (repos separados)

- [ ] [P2/C2] Migration: plugin_keys
- [ ] [P2/C3] Endpoint `POST /plugins/{shopify|prestashop}/activate` valida `purchase_token`
- [ ] [P2/C5] Repo `exchange-rates-prestashop` — módulo PHP (stack desconocido para owner)
- [ ] [P2/C5] Repo `exchange-rates-shopify` — app Node/Remix (stack desconocido para owner)

## Sub-tarea 8.3 — Webhooks (outgoing a clientes)

**Spec:** [11-webhooks](../specs/11-webhooks.md).

- [ ] [P2/C2] Migration: webhooks, webhook_deliveries, alert_rules
- [ ] [P2/C3] Create `src/webhooks/mod.rs` con firma HMAC-SHA256
- [ ] [P2/C3] Worker delivery con backoff exponencial + dead-letter
- [ ] [P2/C2] Endpoints `/me/webhooks` (CRUD) + `/me/webhooks/{id}/test`
- [ ] [P2/C3] Eventos: `rate.updated`, `rate.threshold_crossed`, `provider.fetch_failed`
- [ ] [P2/C3] Alert rules con condiciones JSONB (`abs_change_pct`, `cross_above`, etc.)

## Sub-tarea 8.4 — Observability + hardening

**Spec:** [12-observability](../specs/12-observability.md).

- [ ] [P1/C3] Setup OpenTelemetry + tracing-opentelemetry
- [ ] [P1/C3] Self-hosted Grafana + Prometheus + Loki + Tempo (docker-compose extra)
- [ ] [P1/C3] axum-prometheus métricas HTTP
- [ ] [P1/C3] Métricas custom (rate_fetch_duration, cache_hits, quota_exceeded)
- [ ] [P1/C2] Health endpoints (`/health/live`, `/health/ready`, `/health/startup`)
- [ ] [P2/C2] Upptime status page (repo separado, GitHub Actions)
- [ ] [P2/C3] Swagger UI via utoipa + utoipa-axum (`/docs`, `/openapi.json`)
- [ ] [P3/C4] API `/v2` con breaking changes (rates como decimal string)
- [ ] [P3/C3] k6 load tests (objetivo: p95 < 50ms a 5k rps en endpoint cacheado)
