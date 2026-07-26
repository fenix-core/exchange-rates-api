# Fase 2 — Web frontend + ads (repo separado)

> Canonical de tareas de esta fase. Convenciones P/C y criterios viven en [`../checklist.md`](../checklist.md).
> Vista por dominio: [`../checklist-vertical.md`](../checklist-vertical.md).

> Stack: Next.js o Leptos. Repo nuevo `exchange-rates-web`. Hosting: Cloudflare Pages (free tier).

<!-- resumen-totales:start -->
| Tareas | Hechas | Pendientes | % avance | Estado |
|---|---|---|---|---|
| 12 | 0 | 12 | 0% | 🔲 Por iniciar |
<!-- resumen-totales:end -->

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
