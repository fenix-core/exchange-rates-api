# Checklist por verticales (dominios funcionales)

> **Vista organizativa por dominio.** Útil para planificar releases temáticos, identificar dependencias entre módulos y decidir assignments.
>
> **Vista cronológica por fase:** [`checklist.md`](checklist.md). Los checkboxes canónicos viven en `checklists/fase-N-*.md` y `checklists/cross-cutting.md`. Los archivos de vertical son índices de alto nivel con links a los hitos correspondientes.

## Dependencias entre verticales

```
1 (Persistencia + Providers) ────► 2 (Cache + Scheduler + Importer)
                                ├─► 3 (Auth + Quotas)
                                └─► todos los demás (datos requeridos)

2 (Cache + Scheduler)        ────► 6 (Webhooks + Alertas)
                                └─► 7 (Clientes Web + Mobile)

3 (Auth + Quotas)            ────► 4 (Billing + Suscripciones)

4 (Billing + Suscripciones)  ────► 5 (Plugins + Distribuciones)
                                └─► 7 (Clientes pagados, IAP ad-free)

5 (Plugins + Distribuciones) ────► (Plugins externos consumen webhooks)

6 (Webhooks + Alertas)       ────► 8 (Observabilidad — emite métricas de delivery)

todos ───────────────────────────► 8 (Observabilidad + Ops)
```

## Tabla de verticales

| # | Vertical | Archivo | Fases impactadas | Tareas | Hechas | Pendientes | % | Estado |
|---|---|---|---|---|---|---|---|---|
| 1 | Persistencia + Providers | [`vertical-1-persistencia-y-providers`](checklists/vertical-1-persistencia-y-providers.md) | 1, 3 | 0 | 0 | 0 | 0% | 🟡 En curso |
| 2 | Cache + Scheduler + Importer | [`vertical-2-cache-scheduler-importer`](checklists/vertical-2-cache-scheduler-importer.md) | 1 | 0 | 0 | 0 | 0% | 🟡 En curso |
| 3 | Auth + Quotas | [`vertical-3-auth-y-quotas`](checklists/vertical-3-auth-y-quotas.md) | 4 | 0 | 0 | 0 | 0% | 🔲 Por iniciar |
| 4 | Billing + Suscripciones | [`vertical-4-billing-y-suscripciones`](checklists/vertical-4-billing-y-suscripciones.md) | 5, 6 | 0 | 0 | 0 | 0% | 🔲 |
| 5 | Plugins + Distribuciones | [`vertical-5-plugins-y-distribuciones`](checklists/vertical-5-plugins-y-distribuciones.md) | 7, 8 | 0 | 0 | 0 | 0% | 🔲 |
| 6 | Webhooks + Alertas | [`vertical-6-webhooks-y-alertas`](checklists/vertical-6-webhooks-y-alertas.md) | 8 | 8 | 5 | 3 | 63% | 🟡 En progreso |
| 7 | Clientes Web + Mobile | [`vertical-7-clientes-web-mobile`](checklists/vertical-7-clientes-web-mobile.md) | 2, 3, 8 | 0 | 0 | 0 | 0% | 🔲 |
| 8 | Observabilidad + Ops | [`vertical-8-observabilidad-y-ops`](checklists/vertical-8-observabilidad-y-ops.md) | 8 + transversal | 0 | 0 | 0 | 0% | 🟡 Parcial |

## Cómo usar esta vista

- **Para planificar un release temático** ("vamos a sacar todo lo de auth en una versión"), abre el vertical 3 y verás los hitos + sus links a tareas canónicas.
- **Para asignar trabajo a alguien que conoce un stack específico** ("este dev hace Flutter") → vertical 7 lista todas las tareas relacionadas al cliente mobile, indistinto de la fase del roadmap.
- **Para identificar bloqueos** → la sección "Dependencias" de cada vertical indica qué otros verticales tienen que estar terminados primero.
- **Para ver progreso real** → click sobre un hito y vas al archivo de fase donde viven los checkboxes con estado.

## Referencias

- [`checklist.md`](checklist.md) — vista cronológica/fase.
- [`ROADMAP.md`](ROADMAP.md) — visión estratégica.
- [`context/current-state.md`](context/current-state.md) — qué existe en código HOY.
