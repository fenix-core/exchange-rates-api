# Prompt para arrancar sesión con Claude

> Copiá-pegá este prompt al inicio de **cada sesión nueva** de Claude/Cursor/Copilot/etc. en este repo. Reemplazá la sección **"Lo que voy a hacer en esta sesión"** con la tarea concreta.

---

## Pre-arranque (terminal)

```bash
npx claude-mem start
```

(Solo si tenés Bun instalado y querés memoria persistente entre sesiones. Opcional pero útil.)

---

## Prompt copy-paste

```
Hola. Este es el repo `exchange-rates-api`. Antes de hacer cualquier cosa:

1. Lee .ai/CLAUDE.md — brief de entrada.
2. Lee .ai/context/MEMORY.md — índice navegable por situación.
3. Lee .ai/context/current-state.md — qué existe HOY (no asumir lo que dice el roadmap).
4. Lee .ai/playbooks/working-with-claude.md — reglas operativas de esta sesión.

## Reglas que aplican siempre

- Las decisiones de .ai/decisions/ y los comunes de ../exchange-rates-stack/.ai/decisions/ están CONGELADAS. No re-discutirlas salvo escribiendo un ADR nuevo que las supersede.
- Código + comentarios + logs en inglés (ADR 0009). Docs en .ai/ en español. Excepción: nombres propios (BCV, BCRA, VES, ARS).
- Solo OSS o free-tier permanente; cero paid SaaS / trials (ADR 0007). Excepción: procesadores fee-transaccional (Stripe, MercadoPago, BinancePay).
- Toda tabla DB: PK {tabla}_id BIGINT + uuid + is_active + status enum + timestamps + trigger updated_at (ADR 0006).
- Decimal nunca f64 para money. Siempre rust_decimal::Decimal + NUMERIC(28,12) (ADR 0002).
- Framework HTTP: Axum 0.8 + Tower (ADR 0005). No volver a actix-web.
- Naming descriptivo: index no i, currencies no arr, payload específico no genérico (ADR 0009).
- Skills externos viven en .agents/skills/, instalados con npx skills add. Catálogo en .ai/skills.md.
- Antes de proponer una librería/SaaS nueva, verificá contra ADR 0007.

## Antes de codear cosas grandes

- Si la tarea es nueva fase del roadmap (ej. "Fase 1 Tarea 1") → entrá en plan mode (Shift+Tab) y propuesta de plan ANTES de tocar código.
- Si es agregar provider nuevo → leé .ai/playbooks/new-provider.md y seguilo punto por punto.
- Si es nuevo endpoint REST → leé .ai/playbooks/new-endpoint.md.
- Si es nueva migración DB → leé .ai/playbooks/new-migration.md.

## Lo que voy a hacer en esta sesión

[REEMPLAZAR ACÁ con la tarea concreta. Ver "Variantes rápidas según tipo de sesión" más abajo en este archivo si necesitás template]

## Antes de cerrar la sesión

1. Actualizá .ai/context/current-state.md con: qué se completó hoy, qué quedó pendiente, último commit hash.
2. Si hay decisiones arquitectónicas nuevas, sugerime abrir un ADR.
3. Sugerí los commits que armarías agrupados por área/intención (no un mega-commit).
4. Si quedaron cosas a medio hacer, dejá un comentario // TODO(session-YYYY-MM-DD): ... en el código.
```

---

## Variantes rápidas según tipo de sesión

Pegá el prompt de arriba y reemplazá la sección **"Lo que voy a hacer en esta sesión"** con uno de estos:

### Continuar fase del roadmap

```
Continuar Fase 1 Tarea 1: sqlx + Postgres + Redis + provider trait.
Lee también: specs/02-database, specs/03-orm, specs/05-cache, specs/06-providers,
playbooks/new-migration, playbooks/new-provider.
Entrá en plan mode antes de tocar código.
```

### Agregar provider nuevo

```
Agregar provider BCRA (Argentina).
Lee playbooks/new-provider, specs/06-providers, specs/13-domain-rules.
Invocá skills rust-best-practices + web-scraping.
```

### Code review

```
Code review del último PR (o del branch actual).
Invocá rust-best-practices + postgresql-expert + api-security-best-practices.
Verificá: ADR 0009 (idioma código), 0006 (convención tablas), 0002 (decimal).
Foco: money handling, auth/scopes, SQL injection, secret leaks.
```

### Research / no codear

```
Esta sesión es solo investigación — no escribas código, no edites archivos del repo
salvo .ai/. Quiero que me ayudes a entender X / decidir Y. Si llegamos a una decisión
firme, sugerí un ADR pero no lo escribas hasta que confirme.
```

### Ejecutiva / "hacé lo del plan"

```
Confío en el plan de ../exchange-rates-stack/.ai/ROADMAP.md Fase X Tarea Y. Ejecutá end-to-end siguiendo el
playbook correspondiente. Pausá solo si hay decisión arquitectónica que necesite ADR
nuevo, o si encontrás un bug en el plan.
```

### Reordenar docs

```
No tocar src/. Solo .ai/ y archivos de configuración (Cargo.toml, docker-compose,
READMEs). Cambios reversibles únicamente. Después de cada edit grande, decime qué
hiciste antes de seguir con la siguiente.
```

### Debugging producción

```
Hay un bug en [descripción precisa]. Antes de proponer fix:
1. Leé el código relevante.
2. Formulá hipótesis.
3. Confirmá la causa raíz con un test mínimo o EXPLAIN si es DB.
No tocar código hasta confirmar la causa raíz.
```

### Migración / refactor grande

```
Refactor: [descripción]. Tomalo como Tarea 0 antes de cualquier feature work.
Plan mode obligatorio. ADR si la decisión es no-trivial.
Confirmar paridad funcional con tests existentes antes de mergear.
```

---

## Notas finales

- Este archivo NO es un ADR ni una spec — es un template operativo para humanos que abren sesiones de IA.
- Si querés actualizarlo, hacelo libremente. No hace falta ADR para cambiar este prompt.
- El playbook completo de cómo trabajar con Claude está en [`.ai/playbooks/working-with-claude.md`](../playbooks/working-with-claude.md).
- Si la sesión es desde claude.ai/code (web) en vez de Claude Code CLI, el `npx claude-mem start` no aplica — saltátelo.
