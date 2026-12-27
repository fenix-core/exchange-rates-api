# MEMORY.md — Índice por situación

> Complementa la tabla de [`AGENTS.md`](../../AGENTS.md): abrir solo lo de la situación que corresponda. Los enlaces a `exchange-rates-stack` apuntan al hub; localmente, `../exchange-rates-stack/.ai/`.

## Por situación

### "Voy a implementar la Fase X del roadmap"

1. Lee la sección "Fase X" de [`../ROADMAP.md`](https://github.com/fenix-core/exchange-rates-stack/blob/main/.ai/ROADMAP.md) — entregables y verificación.
2. Lee las specs listadas como "Specs relevantes" en esa fase.
3. Lee [`current-state.md`](current-state.md) para saber el punto de partida.
4. Lee los ADR que el [índice](../decisions/README.md) señale para esa área.

### "Voy a agregar un proveedor nuevo (banco, casa de cambio)"

1. Sigue el playbook [`new-provider`](../playbooks/new-provider.md) — checklist completo.
2. Lee [`../specs/06-providers.md`](../specs/06-providers.md) — trait `ExchangeProvider` y patrones.
3. Lee [`../specs/13-domain-rules.md`](../specs/13-domain-rules.md) si el país tiene reglas de validez especiales.
4. Invoca el skill [`rust-best-practices`](../../.agents/skills/rust-best-practices/SKILL.md) al escribir el módulo.

### "Voy a crear un endpoint nuevo"

1. Sigue el playbook [`new-endpoint`](../playbooks/new-endpoint.md) — checklist.
2. Lee [`../specs/04-rest-api.md`](../specs/04-rest-api.md) — convenciones.
3. Lee [`../specs/01-framework.md`](../specs/01-framework.md) — extractors y middleware.

### "Voy a tocar la base de datos"

1. Sigue el playbook [`new-migration`](../playbooks/new-migration.md) — checklist.
2. Lee [`../specs/02-database.md`](../specs/02-database.md) — schema completo y convenciones.
3. Lee [`../specs/03-orm.md`](../specs/03-orm.md) — sqlx patterns.
4. Invoca el skill [`postgresql-expert`](../../.agents/skills/postgresql-expert/SKILL.md) para diseño avanzado, índices, EXPLAIN.

### "Voy a escribir/refactorizar código Rust"

1. Invoca el skill [`rust-best-practices`](../../.agents/skills/rust-best-practices/SKILL.md) — guía de Apollo (borrowing, error handling, performance, testing).
2. Lee [`../specs/01-framework.md`](../specs/01-framework.md) si el código vive en la capa Axum (handlers, extractors, layers).

### "Voy a tomar una decisión arquitectónica grande"

1. Revisa los dos índices de ADR — puede que ya esté resuelta.
2. Si decides algo nuevo, escribe un ADR con el próximo número libre del índice del hub.

### "Necesito entender el negocio / monetización"

1. Lee [`monetization.md`](https://github.com/fenix-core/exchange-rates-stack/blob/main/.ai/context/monetization.md) — modelo de negocio resumido.
2. Lee [`financial-projections.md`](https://github.com/fenix-core/exchange-rates-stack/blob/main/.ai/context/financial-projections.md) — proyecciones de costos, break-even, escenarios de revenue, recuperación de labor.
3. Lee la sección "Otras vías de monetización" de [`../ROADMAP.md`](https://github.com/fenix-core/exchange-rates-stack/blob/main/.ai/ROADMAP.md).
4. Lee [`../specs/10-billing.md`](../specs/10-billing.md) para detalles de planes/quotas/licencias.

### "No entiendo un término del dominio (BCV, USDT, BCRA, ...)"

1. Lee [`glossary.md`](https://github.com/fenix-core/exchange-rates-stack/blob/main/.ai/context/glossary.md).

## "¿Esto ya está decidido?"

- Decisiones de la API: [índice](../decisions/README.md).
- Decisiones comunes: [índice del hub](https://github.com/fenix-core/exchange-rates-stack/blob/main/.ai/decisions/README.md).
