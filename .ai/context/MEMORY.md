# MEMORY.md — Índice del contexto IA

> Primer archivo a leer en cualquier sesión nueva. Apunta a la documentación relevante por situación.

> Los enlaces a `exchange-rates-stack` apuntan al hub del ecosistema; localmente, `../exchange-rates-stack/.ai/`.

## Lectura mínima recomendada (en orden)

1. [`../CLAUDE.md`](../CLAUDE.md) — brief de entrada (qué es `.ai/`).
2. [`../README.md`](../README.md) — estructura completa con tabla de navegación.
3. [`current-state.md`](current-state.md) — qué existe HOY en el repo (a diferencia de lo planeado).
4. [`../ROADMAP.md`](https://github.com/fenix-core/exchange-rates-stack/blob/main/.ai/ROADMAP.md) — qué se construye y cuándo (estratégico).
5. [`../checklist.md`](https://github.com/fenix-core/exchange-rates-stack/blob/main/.ai/checklist.md) — índice de tareas por FASE (cronológico). Tareas canónicas en [`../checklists/fase-N-*.md`](https://github.com/fenix-core/exchange-rates-stack/tree/main/.ai/checklists).
6. [`../checklist-vertical.md`](https://github.com/fenix-core/exchange-rates-stack/blob/main/.ai/checklist-vertical.md) — vista alternativa de las mismas tareas por DOMINIO funcional (auth, cache, billing, clientes, etc.) con grafo de dependencias.
7. [`../specs/00-overview.md`](../specs/00-overview.md) — índice de specs técnicas.
8. [`../playbooks/working-with-claude.md`](../playbooks/working-with-claude.md) — reglas operativas para sesiones IA productivas.
9. [`../skills.md`](../skills.md) — catálogo de skills externos a instalar por fase.

## Por situación

### "Voy a implementar la Fase X del roadmap"

1. Lee la sección "Fase X" de [`../ROADMAP.md`](https://github.com/fenix-core/exchange-rates-stack/blob/main/.ai/ROADMAP.md) — entregables y verificación.
2. Lee las specs listadas como "Specs relevantes" en esa fase.
3. Lee [`current-state.md`](current-state.md) para saber el punto de partida.
4. Lee los ADRs activos en [`../decisions/`](../decisions/).

### "Voy a agregar un proveedor nuevo (banco, casa de cambio)"

1. Invoca el agent [`new-provider`](../playbooks/new-provider.md) — checklist completo.
2. Lee [`../specs/06-providers.md`](../specs/06-providers.md) — trait `ExchangeProvider` y patrones.
3. Lee [`../specs/13-domain-rules.md`](../specs/13-domain-rules.md) si el país tiene reglas de validez especiales.
4. Invoca el skill [`rust-best-practices`](../../.agents/skills/rust-best-practices/SKILL.md) al escribir el módulo.

### "Voy a crear un endpoint nuevo"

1. Invoca el agent [`new-endpoint`](../playbooks/new-endpoint.md) — checklist.
2. Lee [`../specs/04-rest-api.md`](../specs/04-rest-api.md) — convenciones (incluye Swagger/utoipa y RSQL filtering).
3. Lee [`../specs/01-framework.md`](../specs/01-framework.md) — extractors y middleware.

### "Voy a tocar la base de datos"

1. Invoca el agent [`new-migration`](../playbooks/new-migration.md) — checklist.
2. Lee [`../specs/02-database.md`](../specs/02-database.md) — schema completo y convenciones.
3. Lee [`../specs/03-orm.md`](../specs/03-orm.md) — sqlx patterns.
4. Invoca el skill [`postgresql-expert`](../../.agents/skills/postgresql-expert/SKILL.md) para diseño avanzado, índices, EXPLAIN.

### "Voy a escribir/refactorizar código Rust"

1. Invoca el skill [`rust-best-practices`](../../.agents/skills/rust-best-practices/SKILL.md) — guía de Apollo (borrowing, error handling, performance, testing).
2. Lee [`../specs/01-framework.md`](../specs/01-framework.md) si el código vive en la capa Axum (handlers, extractors, layers).

### "Voy a tomar una decisión arquitectónica grande"

1. Revisa todos los ADRs en [`../decisions/`](../decisions/) — puede que ya esté resuelta.
2. Si decides algo nuevo, escribe un ADR nuevo (`000N-titulo.md`).

### "Necesito entender el negocio / monetización"

1. Lee [`monetization.md`](https://github.com/fenix-core/exchange-rates-stack/blob/main/.ai/context/monetization.md) — modelo de negocio resumido.
2. Lee [`financial-projections.md`](https://github.com/fenix-core/exchange-rates-stack/blob/main/.ai/context/financial-projections.md) — proyecciones de costos, break-even, escenarios de revenue, recuperación de labor.
3. Lee la sección "Otras vías de monetización" de [`../ROADMAP.md`](https://github.com/fenix-core/exchange-rates-stack/blob/main/.ai/ROADMAP.md).
4. Lee [`../specs/10-billing.md`](../specs/10-billing.md) para detalles de planes/quotas/licencias.

### "No entiendo un término del dominio (BCV, USDT, BCRA, ...)"

1. Lee [`glossary.md`](https://github.com/fenix-core/exchange-rates-stack/blob/main/.ai/context/glossary.md).

## Decisiones congeladas (no re-discutir sin nuevo ADR)

- **Stack:** Rust + Axum + PostgreSQL + Redis. Ver [`../decisions/0001-stack.md`](../decisions/0001-stack.md) (framework HTTP reemplazado por el [ADR 0005](../decisions/0005-framework-axum.md)).
- **Decimal:** `rust_decimal::Decimal` + `NUMERIC(28,12)`. Nunca `f64`. Ver [`../decisions/0002-decimal-precision.md`](../decisions/0002-decimal-precision.md).
- **Validity rules:** declarativas en JSONB, no hardcoded. Ver [`../decisions/0003-validity-rule-jsonb.md`](../decisions/0003-validity-rule-jsonb.md).
- **Cache TTL:** dinámico (`valid_until - now()`), no fijo. Ver [`../decisions/0004-cache-strategy.md`](../decisions/0004-cache-strategy.md).
- **Carpeta IA:** `.ai/` (no `.claude/` ni `.ia/`).
- **API docs:** Swagger UI vía `utoipa` + `utoipa-axum` en `/docs`, JSON en `/openapi.json`.
- **Filtros complejos:** RSQL como query param `?filter=...` con whitelist de campos.
- **Framework HTTP:** Axum 0.8 + Tower (migración Tarea 0 Fase 1). Ver [`../decisions/0005-framework-axum.md`](../decisions/0005-framework-axum.md).
- **Convención de tablas:** PK `{tabla}_id` + `uuid` + `is_active` + `status` + timestamps en TODA tabla. Índices en cada FK + columnas de filtrado. Ver [`../decisions/0006-table-convention.md`](../decisions/0006-table-convention.md).
- **Política de herramientas:** solo OSS, free-tier permanente o procesadores fee-transaccional. Excluidos: Clerk, Auth0, Datadog, Sentry SaaS, etc. Ver [`../decisions/0007-only-free-tools.md`](https://github.com/fenix-core/exchange-rates-stack/blob/main/.ai/decisions/0007-only-free-tools.md).
- **Infraestructura:** Contabo Cloud VPS 20 + Cloudflare (registrar + DNS + R2 ready) + Docker Compose + 2 replicas API + zero-downtime via `docker-rollout`. Registry: Docker Hub (ver abajo, ADR 0014). Ver [`../decisions/0008-infrastructure.md`](https://github.com/fenix-core/exchange-rates-stack/blob/main/.ai/decisions/0008-infrastructure.md) y [`../specs/14-infrastructure.md`](https://github.com/fenix-core/exchange-rates-stack/blob/main/.ai/specs/14-infrastructure.md).
- **Proxy en 2 capas:** **nginx-proxy-manager al borde** (TLS Let's Encrypt + subdominios para todos los proyectos del VPS) + **Traefik interno per-stack** para balanceo dinámico entre réplicas. Supersede la decisión de Traefik-único del ADR 0008. Ver [`../decisions/0010-proxy-two-tier.md`](https://github.com/fenix-core/exchange-rates-stack/blob/main/.ai/decisions/0010-proxy-two-tier.md).
- **Registry Docker Hub:** imágenes a **Docker Hub** por defecto (cuenta `fenixcoreenterprises`); registry configurable por repo con las variables `DOCKER_HUB_*` (GHCR solo apuntándolas explícitamente) porque en repos privados consume storage pago. Supersede el "GHCR primary" del ADR 0008. Ver [`../decisions/0014-container-registry-docker-hub.md`](https://github.com/fenix-core/exchange-rates-stack/blob/main/.ai/decisions/0014-container-registry-docker-hub.md).
- **Configuración tipada:** toda variable se lee con `config::Reader` (nunca `env::var` suelto) y se valida al arrancar: inválida = el proceso termina con la lista completa. `APP_MODE=persistent` en producción (DB obligatoria, dependencias arriba o no arranca). Ver [`../decisions/0015-typed-validated-config.md`](../decisions/0015-typed-validated-config.md).
- **Convenciones PR + ramas:** Gitflow simplificado (`feature/`, `fix/`, `hotfix/`, `chore/`, `refactor/`, `release/`). Títulos en Conventional Commits, primera línea del body repite el título. IA debe entregar en este orden: (1) **≥3 títulos**, (2) **body**, (3) **≥3 ramas al final** — **cada opción en su propio bloque de código**, sin numeración. Ver [`../decisions/0011-pr-and-branch-conventions.md`](https://github.com/fenix-core/exchange-rates-stack/blob/main/.ai/decisions/0011-pr-and-branch-conventions.md).
- **Convenciones código:** identificadores + comentarios + logs en **inglés**. Naming **descriptivo** (`index` > `i`, `currencies` > `arr`). Excepción: nombres propios (BCV, BCRA, VES). Docs en `.ai/` en español. READMEs mínimos. Ver [`../decisions/0009-code-conventions.md`](https://github.com/fenix-core/exchange-rates-stack/blob/main/.ai/decisions/0009-code-conventions.md).

## Convenciones rápidas

- Idioma: español en docs, inglés en código.
- Naming Rust: `snake_case` funciones/módulos, `PascalCase` tipos.
- Naming SQL: `snake_case`, plurales para tablas.
- Errores: `thiserror` para tipos propios, `ResponseError` para HTTP.
- Tests integración: `#[sqlx::test]` con DB efímera.
