# `.ai/` — Contexto IA del proyecto

Esta carpeta contiene la documentación específica del proyecto que asiste a desarrolladores y herramientas de IA (Claude Code, Cursor, Copilot, etc.). Se versiona con git.

> **Skills externos** (`postgresql-expert`, `rust-best-practices`, etc.) **no viven aquí** — están en [`../.agents/skills/`](../.agents/skills/) gestionados por `npx skills add`, con symlinks en [`../.claude/skills/`](../.claude/skills/) para descubrimiento Claude Code.

## Estructura

```
.ai/
├── CLAUDE.md          ← Brief de entrada para IA
├── README.md          ← Este archivo
├── ROADMAP.md         ← Plan global del producto (qué y cuándo — estratégico)
├── checklist.md       ← Índice de tareas por FASE (cronológico)
├── checklist-vertical.md ← Índice de tareas por DOMINIO funcional (organizativo)
├── checklists/        ← Archivos detallados: fase-N-*.md (canonical) + vertical-N-*.md
├── skills.md          ← Catálogo de skills externos por fase (npx skills)
│
├── context/           ← Hechos del dominio
│   ├── MEMORY.md      ← Índice navegable por situación
│   ├── current-state.md
│   ├── monetization.md
│   ├── financial-projections.md  ← Proyecciones costos/revenue/break-even
│   └── glossary.md
│
├── specs/             ← Especificaciones técnicas (cómo implementar)
│   ├── 00-overview.md
│   └── 01..13-*.md
│
├── playbooks/         ← Checklists para tareas recurrentes
│   ├── working-with-claude.md  ← Meta-playbook para sesiones IA productivas
│   ├── new-provider.md
│   ├── new-endpoint.md
│   └── new-migration.md
│
├── decisions/         ← ADRs congelados
│   └── 0001..N-*.md
│
├── prompts/           ← Prompts maestros reusables
├── commands/          ← Slash commands futuros
└── scripts/           ← SQL/seeds auxiliares
```

> **Nota:** la carpeta de checklists se llama `playbooks/` (no `agents/`) para evitar colisión con `.agents/skills/` al root, gestionado por `npx skills add`.

## Cómo navegarla

| Cuando necesites… | Ve a |
|---|---|
| Onboarding rápido (qué es esto) | [`CLAUDE.md`](CLAUDE.md) |
| Saber **qué** y **cuándo** se construye (estratégico) | [`ROADMAP.md`](ROADMAP.md) |
| Elegir **qué hacer hoy** según tiempo/prioridad disponible (vista cronológica) | [`checklist.md`](checklist.md) |
| Trabajar un dominio completo (ej. todo lo de auth, o todo lo de cache) (vista organizativa) | [`checklist-vertical.md`](checklist-vertical.md) |
| Saber **cómo** implementar un área técnica | [`specs/`](specs/) |
| Hechos del dominio (BCV, regla VE, etc.) | [`context/`](context/) |
| Tarea recurrente (nuevo proveedor, endpoint, migración) | [`playbooks/`](playbooks/) |
| Skills de Rust o PostgreSQL | [`../.agents/skills/`](../.agents/skills/) |
| Catálogo + comandos para instalar más skills | [`skills.md`](skills.md) |
| Por qué se decidió algo | [`decisions/`](decisions/) |
| Reusar prompt maestro | [`prompts/`](prompts/) |

## Para una IA leyendo esto por primera vez

1. Lee [`CLAUDE.md`](CLAUDE.md) — brief de entrada.
2. Lee [`context/MEMORY.md`](context/MEMORY.md) — índice por situación.
3. Si vas a implementar algo, lee la sección relevante de [`ROADMAP.md`](ROADMAP.md) (qué) y la spec correspondiente de [`specs/`](specs/) (cómo).
4. Si vas a tomar una decisión arquitectónica, revisa [`decisions/`](decisions/) primero — puede que ya esté resuelta.
5. Para tareas repetitivas, usa los playbooks en [`playbooks/`](playbooks/).
6. Cuando escribas Rust, invoca el skill [`rust-best-practices`](../.agents/skills/rust-best-practices/SKILL.md). Cuando diseñes SQL/schema, invoca [`postgresql-expert`](../.agents/skills/postgresql-expert/SKILL.md).

## Convenciones

- **Idioma:** español por defecto (público objetivo y equipo). Código y nombres de archivos en inglés.
- **Formato:** Markdown CommonMark. Diagramas en Mermaid si aplica.
- **ADRs:** numerados secuencialmente (`0001-`, `0002-`, …) e inmutables una vez aceptados (se crea uno nuevo que supersede al anterior).
- **Specs:** numeradas por área (`01-framework.md`, `02-database.md`, …) para orden estable.
- **Playbooks:** un archivo por tarea recurrente, con frontmatter opcional para descubrimiento.

## Skills (gestión externa)

Para agregar un skill nuevo:

```bash
npx skills add        # interactivo, seleccionar tipo claude
```

Esto:
1. Descarga el skill al `.agents/skills/{name}/`.
2. Crea symlink en `.claude/skills/{name}` → `../../.agents/skills/{name}/`.
3. Registra source + hash en `skills-lock.json`.

Para remover: `npx skills remove {name}`.

**No editar** archivos dentro de `.agents/skills/` directamente — son contenido externo y se sobrescriben en updates.
