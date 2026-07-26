# Vertical 6 — Webhooks + Alertas

> Vista por dominio. Los checkboxes canónicos viven en los archivos de fase enlazados.
> Índice: [`../checklist-vertical.md`](../checklist-vertical.md).

<!-- resumen-totales:start -->
| Tareas | Hechas | Pendientes | % avance | Estado |
|---|---|---|---|---|
| 0 | 0 | 0 | 0% | 🔲 |
<!-- resumen-totales:end -->

## Alcance

Webhooks **salientes** desde la API hacia clientes (no confundir con webhooks de billing entrantes — esos viven en Vertical 4), suscripciones a eventos del sistema (`rate.updated`, `rate.threshold_crossed`, `provider.fetch_failed`), firma HMAC-SHA256, worker de entrega con backoff exponencial + dead-letter, alert_rules con condiciones JSONB (cross_above, abs_change_pct, etc.).

Permite a clientes Pro reaccionar a movimientos del mercado sin hacer polling — value-add clave para usuarios paid.

## Dependencias

- **Vertical 1 (Persistencia + Providers):** se dispara cuando el scheduler persiste un nuevo rate.
- **Vertical 2 (Cache + Scheduler):** el scheduler decide cuándo emitir eventos (después de fetch exitoso).
- **Vertical 3 (Auth + Quotas):** webhooks son configurados desde `/me/webhooks` (autenticado).
- **Vertical 8 (Observabilidad):** delivery worker emite métricas (success rate, p99 latency, dead-letter count).

## Hitos (links a tareas canónicas)

- **[Sub-tarea 8.3 — Webhooks](fase-8-adfree-plugins-obs.md#sub-tarea-83--webhooks-outgoing-a-clientes)** (Fase 8) — migrations webhooks + webhook_deliveries + alert_rules, `src/webhooks/` con firma HMAC + worker delivery, endpoints `/me/webhooks/*`, 3 tipos de eventos, alert_rules con conditions JSONB.

## Specs relevantes

- [`11-webhooks`](../specs/11-webhooks.md) — protocolo, firma, retry policy, dead-letter.
