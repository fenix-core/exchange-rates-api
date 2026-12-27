# `.ai/` — Brief para asistencia IA

> Este archivo es el punto de entrada cuando una IA explora `.ai/`. Si recién llegás, leé esto primero.

> El plan (roadmap, checklists) y los ADR comunes viven en el hub [`exchange-rates-stack/.ai/`](https://github.com/fenix-core/exchange-rates-stack/tree/main/.ai), localmente `../exchange-rates-stack/.ai/`.

## Qué es este folder

Documentación viva del proyecto, organizada para que herramientas de IA (Claude Code, Cursor, Copilot, agentes) tengan todo el contexto necesario sin tener que escarbar el código.

## Estructura del repo (carpetas relacionadas con IA)

```
exchange-rates-api/
├── CLAUDE.md          ← brief root, auto-cargado por Claude Code
├── skills-lock.json   ← lockfile de `npx skills add`
│
├── .ai/               ← ★ documentación de la API (este folder)
│   ├── CLAUDE.md      ← estás aquí
│   ├── README.md      ← guía detallada
│   ├── skills.md      ← catálogo de skills por fase + comandos
│   ├── context/
│   ├── specs/
│   ├── playbooks/     ← checklists para tareas recurrentes (renombrado de agents/ para evitar colisión)
│   ├── decisions/
│   ├── prompts/
│   ├── commands/
│   └── scripts/
│
├── .agents/           ← skills canónicos instalados con `npx skills add`
│   └── skills/
│       ├── postgresql-expert/SKILL.md
│       └── rust-best-practices/SKILL.md (+ references/)
│
└── .claude/           ← descubrimiento Claude Code (symlinks)
    └── skills/
        ├── postgresql-expert -> ../../.agents/skills/postgresql-expert
        └── rust-best-practices -> ../../.agents/skills/rust-best-practices
```

## Por qué la separación

| Folder | Quién lo gestiona | Qué contiene |
|---|---|---|
| `.ai/` | Manual (devs) | Documentación específica de la API: specs, ADRs, playbooks, estado actual |
| `.agents/skills/` | `npx skills add` | Skills externos (de registries como apollographql, pcl, etc.) |
| `.claude/skills/` | `npx skills add` | Symlinks para que Claude Code descubra los skills |
| `skills-lock.json` | `npx skills add` | Lockfile con source, hash, path de cada skill |

**No tocar `.agents/skills/`, `.claude/skills/` ni `skills-lock.json` manualmente** — usar siempre `npx skills add` / `npx skills remove`.

## Orden de lectura recomendado

1. `CLAUDE.md` (este archivo)
2. `README.md` — guía detallada de cada subcarpeta
3. `context/MEMORY.md` — índice navegable por situación
4. `context/current-state.md` — qué existe HOY
5. En el hub: [roadmap](https://github.com/fenix-core/exchange-rates-stack/blob/main/.ai/ROADMAP.md) (qué se construye y cuándo) y [checklist](https://github.com/fenix-core/exchange-rates-stack/blob/main/.ai/checklist.md) (qué falta, por fase o por dominio)
6. `specs/00-overview.md` — índice de specs

## Reglas de oro (locales)

1. **No re-discutir decisiones** que están en `decisions/` salvo que escribas un ADR nuevo que las supersede.
2. **Verificar `current-state.md`** antes de asumir qué existe — el roadmap describe lo planeado, no lo construido.
3. **Usar las specs como contrato** — si una spec dice "siempre `Decimal`, nunca `f64`", aplicar sin negociar.
4. **Invocar skills cuando aplique** — `rust-best-practices` para código Rust, `postgresql-expert` para SQL/schema.
5. **Idioma:** docs en español, código (identificadores + comentarios + logs) en inglés. Naming descriptivo. Detalle en [ADR 0009](https://github.com/fenix-core/exchange-rates-stack/blob/main/.ai/decisions/0009-code-conventions.md).
6. **Money en `rust_decimal::Decimal`** — nunca `f64`. Aplica a todo `rate`, `inverted_rate`, montos, comisiones, balances. Detalle en [ADR 0002](decisions/0002-decimal-precision.md).
7. **Tablas extienden la convención ADR 0006** — PK `{tabla}_id` + `uuid` externo + `is_active` + `status` + timestamps + trigger `set_updated_at`. Indexes en FKs y columnas de filtrado. Detalle en [ADR 0006](decisions/0006-table-convention.md).
8. **Validity rules en JSONB declarativo**, no hardcoded en el provider. Engine evalúa el JSONB en runtime. Detalle en [ADR 0003](decisions/0003-validity-rule-jsonb.md).
9. **Solo OSS o free-tier permanente** — ni trials, ni paid SaaS. Branch Protection de GitHub queda fuera, por eso el hook `.githooks/pre-push` es la red de seguridad. Detalle en [ADR 0007](https://github.com/fenix-core/exchange-rates-stack/blob/main/.ai/decisions/0007-only-free-tools.md).

## Convenciones de trabajo con IA

Reglas que aplican a cualquier sesión/agente IA en este repo (Claude Code, Cursor, Copilot, etc.):

- **Commits sin trailer `Co-Authored-By`**. El autor humano firma el commit; no agregar `Co-Authored-By: Claude <…>` ni similares. Tampoco "🤖 Generated with Claude Code" en el body de PRs.
- **Verificar `current-state.md` antes de asumir** qué existe — los checklists describen lo planeado, no lo construido.
- **No re-discutir decisiones** ya congeladas en `decisions/` salvo que se escriba un ADR nuevo que las supersede.
- **Nunca commits directos a `main`** — todo cambio entra vía PR desde una rama `<tipo>/<descripción>` (`feature/`, `fix/`, `hotfix/`, `chore/`, `refactor/`, `release/`). Sin excepciones, ni siquiera para hotfixes o cambios "obvios". Ver [ADR 0011](https://github.com/fenix-core/exchange-rates-stack/blob/main/.ai/decisions/0011-pr-and-branch-conventions.md) — regla cero.
- **Crear ramas con `--no-track`** desde `origin/main`: `git switch -c <tipo>/<descripcion> --no-track origin/main`. **Nunca** `git checkout origin/main -b <name>` porque configura automáticamente el upstream de la rama nueva a `origin/main` y dispara pushes accidentales a `main`.
- **Antes de cada `git add`**, ejecutar `git branch --show-current`. Si dice `main`, cambiarse a una rama tipada PRIMERO. Esta verificación es behavior-level; no depender del hook pre-push para atajar.
- **Hook pre-push activado** — el repo trae [`.githooks/pre-push`](../.githooks/pre-push) que bloquea cualquier `git push` hacia `refs/heads/main`. Activar una vez por clone con `git config core.hooksPath .githooks` (también está en el [README root](../README.md)). Branch Protection de GitHub es paid-only en repos privados (incompatible con [ADR 0007](https://github.com/fenix-core/exchange-rates-stack/blob/main/.ai/decisions/0007-only-free-tools.md)), por eso el hook local cierra el agujero.
- **PR/branch siguen Conventional Commits** + Gitflow simplificado. La primera línea del cuerpo repite el título. IA presenta en orden: **≥3 títulos** → **body** → **≥3 ramas al final**, cada opción en su propio bloque de código. Ver [ADR 0011](https://github.com/fenix-core/exchange-rates-stack/blob/main/.ai/decisions/0011-pr-and-branch-conventions.md).

## Para tareas comunes

| Tarea | Playbook |
|---|---|
| Agregar nuevo banco/casa de cambio | [`playbooks/new-provider.md`](playbooks/new-provider.md) |
| Agregar endpoint REST | [`playbooks/new-endpoint.md`](playbooks/new-endpoint.md) |
| Crear migración sqlx | [`playbooks/new-migration.md`](playbooks/new-migration.md) |

## Decisiones congeladas (no re-discutir)

- Stack: Rust + Axum + PostgreSQL + Redis ([ADR 0001](decisions/0001-stack.md), framework: [ADR 0005](decisions/0005-framework-axum.md))
- Decimal: `rust_decimal` + `NUMERIC(28,12)`, nunca `f64` ([ADR 0002](decisions/0002-decimal-precision.md))
- Validity rules: JSONB declarativo, no hardcoded ([ADR 0003](decisions/0003-validity-rule-jsonb.md))
- Cache: TTL dinámico = `valid_until - now()` ([ADR 0004](decisions/0004-cache-strategy.md))
- API docs: Swagger UI vía `utoipa` + `utoipa-axum`
- Filtering: RSQL para listings + history queries
- Framework HTTP: Axum 0.8 + Tower ([ADR 0005](decisions/0005-framework-axum.md), supersede parcialmente 0001)
- Convención de tablas: PK `{tabla}_id` + `uuid` + `is_active` + `status` + indexes en FKs y filtros ([ADR 0006](decisions/0006-table-convention.md))
- Política de herramientas: solo OSS o free-tier permanente; sin trials ni paid SaaS ([ADR 0007](https://github.com/fenix-core/exchange-rates-stack/blob/main/.ai/decisions/0007-only-free-tools.md))
- Infraestructura: Contabo Cloud VPS 20 + Cloudflare (registrar/DNS/R2) + Docker Compose + 2 replicas + zero-downtime. Registry **Docker Hub** (GHCR solo opt-in) ([ADR 0008](https://github.com/fenix-core/exchange-rates-stack/blob/main/.ai/decisions/0008-infrastructure.md), [ADR 0014](https://github.com/fenix-core/exchange-rates-stack/blob/main/.ai/decisions/0014-container-registry-docker-hub.md), [spec 14](https://github.com/fenix-core/exchange-rates-stack/blob/main/.ai/specs/14-infrastructure.md))
- Proxy 2-capas: **nginx-proxy-manager al borde** (TLS + subdominios) + **Traefik interno per-stack** (balanceo de réplicas). Supersede Traefik-único de ADR 0008 ([ADR 0010](https://github.com/fenix-core/exchange-rates-stack/blob/main/.ai/decisions/0010-proxy-two-tier.md))
- Convenciones PR + ramas: Gitflow simplificado + Conventional Commits + título repetido en body. IA presenta en orden: **≥3 títulos** → **body** → **≥3 ramas al final**, cada opción en su propio bloque de código ([ADR 0011](https://github.com/fenix-core/exchange-rates-stack/blob/main/.ai/decisions/0011-pr-and-branch-conventions.md))
- Convenciones de código: inglés en código + comentarios, docs en español, naming descriptivo, README mínimo ([ADR 0009](https://github.com/fenix-core/exchange-rates-stack/blob/main/.ai/decisions/0009-code-conventions.md))
- Licencia: **BUSL-1.1** (source-available, **no** OSI). Change License Apache-2.0, Change Date 2030-07-20, Additional Use Grant no-competitivo. **Prohibido incorporar código GPL/AGPL** — es incompatible ([ADR 0012](https://github.com/fenix-core/exchange-rates-stack/blob/main/.ai/decisions/0012-license-busl.md))
- Configuración: tipada en `src/config/`, validada al arrancar (valor inválido = no arranca, se listan todos los errores) + `APP_MODE=auto|persistent|stateless` ([ADR 0015](decisions/0015-typed-validated-config.md))
- Skills externos: instalar con `npx skills add`, viven en `.agents/skills/` — catálogo recomendado en [`skills.md`](skills.md)
