# Skills — Ecosistema IA del proyecto

> Skills externos instalados y recomendados. Los skills viven canónicamente en [`../.agents/skills/`](../.agents/skills/) gestionados por `npx skills add`, con symlinks en [`../.claude/skills/`](../.claude/skills/) para descubrimiento Claude Code. Estado en `skills-lock.json` al root.

> **Política del proyecto ([ADR 0007](https://github.com/fenix-core/exchange-rates-stack/blob/main/.ai/decisions/0007-only-free-tools.md)):** solo se permiten herramientas OSS, free-tier permanente, o procesadores de pago transaccionales. **No** se aceptan SaaS con trial o que se vuelvan paid pasado un umbral. Antes de instalar skills nuevos, verificar que el stack que recomiendan cumpla la política.

> **Skills propios:** `new-provider`, `new-endpoint` y `new-migration` son carpetas reales en `.claude/skills/`, remiten a su playbook y se editan a mano. Todo lo de abajo trata de los externos.

## Sintaxis CLI

```bash
npx skills add <github-org>/<repo> --skill <skill-name> --agent claude-code
npx skills list                        # lista instalados
npx skills find <query>                # busca interactivamente
npx skills update                      # update a últimas versiones
npx skills remove <name>               # desinstala
npx skills add <repo> --list           # inspecciona repo sin instalar
```

## Skills instalados (14)

### Stack core (lenguaje, framework, datos)

| Skill | Source | Cuándo invocarlo |
|---|---|---|
| `rust-best-practices` | `apollographql/skills` | Al escribir/refactorizar Rust (borrowing, error handling, performance, testing) |
| `axum-web-framework` | `manutej/luxor-claude-marketplace` | Al diseñar handlers, extractors, layers, error handling con Axum |
| `postgresql-expert` | `personamanagmentlayer/pcl` | Schema, índices, queries complejas, EXPLAIN, replicación |
| `redis-expert` | `personamanagmentlayer/pcl` | Cache patterns, TTL, locks SETNX, INCR, pub/sub |
| `rust-testing` | `affaan-m/everything-claude-code` | Tests unit/integration, mocking, snapshot, `#[sqlx::test]` |

### Calidad y seguridad

| Skill | Source | Cuándo invocarlo |
|---|---|---|
| `api-security-best-practices` | `sickn33/antigravity-awesome-skills` | Diseño de auth, scopes, rate limiting, CORS, threat modeling |
| `owasp-security` | `hoodini/ai-agents-skills` | Top 10 OWASP, XSS, SQLi, CSRF, session management |
| `rest-api-design` | `aj-geddes/useful-ai-prompts` | Convenciones REST, status codes, paginación, versionado |

### Historial de skills removidos por política

| Skill | Removido el | Razón |
|---|---|---|
| `clerk-webhooks` (`clerk/skills`) | 2026-05-02 | Excluido por [ADR 0007](https://github.com/fenix-core/exchange-rates-stack/blob/main/.ai/decisions/0007-only-free-tools.md): Clerk es free hasta 10k MAU, luego paid. Auth se construye self-hosted ([spec 09-auth.md](specs/09-auth.md)). |

> Documentar aquí cualquier skill que se instale y luego se remueva, con razón. Evita que alguien lo re-instale en el futuro sin entender por qué se descartó.

### Operaciones e infraestructura

| Skill | Source | Cuándo invocarlo |
|---|---|---|
| `docker-expert` | `sickn33/antigravity-awesome-skills` | Dockerfiles, compose, multi-stage, healthchecks, networks |
| `traefik` | `davidcastagnetoa/skills` | Reverse proxy + LB + TLS Let's Encrypt. Config Docker labels para auto-discovery. **Nota:** la skill es K8s-céntrica; adaptar a Docker Compose siguiendo [`specs/14-infrastructure.md`](https://github.com/fenix-core/exchange-rates-stack/blob/main/.ai/specs/14-infrastructure.md). |
| `github-actions-docs` | `xixu-me/skills` | CI/CD pipelines, workflows, matrix builds, secrets |

### Datos y dominio

| Skill | Source | Cuándo invocarlo |
|---|---|---|
| `csv-processor` | `curiouslearner/devkit` | Bulk importer (CSV/TSV/PSV), streaming, validación |
| `web-scraping` | `jamditis/claude-skills-journalism` | Providers que scrapean HTML (BCV, BCRA, etc.) |

### Referencia indirecta

| Skill | Source | Notas |
|---|---|---|
| `convex-cron-jobs` | `waynesutton/convexskills` | Convex es una plataforma serverless distinta al stack — útil sólo como referencia conceptual de patrones cron. Para nuestro scheduler usamos `tokio-cron-scheduler`, ver [`specs/07-scheduler.md`](specs/07-scheduler.md). Considerar `npx skills remove convex-cron-jobs` si no se usa. |

## Herramientas IA complementarias (no skills)

### `claude-mem`

Sistema de memoria persistente para asistentes AI (instalado vía `npx claude-mem install`). Mantiene contexto entre sesiones del mismo proyecto.

```bash
npx claude-mem install              # instala el plugin
npx claude-mem start                # arranca worker (requiere Bun)
npx claude-mem search <query>       # busca observaciones pasadas
npx claude-mem status               # estado del worker
npx claude-mem transcript watch     # observa transcripts en tiempo real
```

**Cuándo es útil:**
- Sesiones largas que se reinician (compactación, /clear) — `claude-mem` retiene observaciones clave.
- Onboarding de un nuevo agente IA al proyecto sin tener que re-leer todos los specs.
- Búsqueda de "qué decidimos hace 2 semanas sobre X" cuando no quedó en un ADR.

**No reemplaza:** `decisions/`, `specs/`, `playbooks/`. Esos viven en git, son la fuente de verdad. `claude-mem` complementa con observaciones efímeras y contexto conversacional.

## Skills recomendados pendientes por fase

### Fase 3-4 (auth, billing, plugins)

```bash
npx skills find stripe              # billing/payment
npx skills find shopify             # plugin Shopify (Fase 4)
npx skills find prestashop          # plugin PrestaShop (Fase 4)
```

**Nota auth:** auth se construye self-hosted siguiendo [`specs/09-auth.md`](specs/09-auth.md) (JWT + argon2). No instalar Clerk, Auth0 ni similares — excluidos por [ADR 0007](https://github.com/fenix-core/exchange-rates-stack/blob/main/.ai/decisions/0007-only-free-tools.md). Skills relevantes que sí podés sumar: `npx skills find jwt`, `npx skills find argon2`, `npx skills find session-management`.

### App móvil

```bash
npx skills find flutter             # si la app va con Flutter
```

### Fase 6 (observabilidad)

```bash
npx skills find observability
npx skills find prometheus
npx skills find opentelemetry
```

## Cómo elegir entre variantes

Cuando un mismo nombre aparece en múltiples repos:

| Criterio | Por qué |
|---|---|
| **Política proyecto** | Si el skill recomienda SaaS paid o con trial como única opción (sin alternativa OSS) → **descartar el skill**. Ver [ADR 0007](https://github.com/fenix-core/exchange-rates-stack/blob/main/.ai/decisions/0007-only-free-tools.md). |
| **Installs** | Más alto = más probada por la comunidad |
| **Especialización** | Descartar las que sean para otro stack (ej. `web-scraping-python` no sirve si scrapeás con Rust) |
| **Mantenimiento** | Fecha del último commit en GitHub |
| **Scope** | Preferir granular sobre monolítica |
| **License** | Compatible con el proyecto (BUSL-1.1 — ver [ADR 0012](https://github.com/fenix-core/exchange-rates-stack/blob/main/.ai/decisions/0012-license-busl.md)). Descartar copyleft (GPL/AGPL): es incompatible con BUSL. |

## Mapeo skill → playbook → spec

| Playbook | Skills relevantes |
|---|---|
| [`playbooks/new-provider.md`](playbooks/new-provider.md) | `rust-best-practices`, `web-scraping`, `axum-web-framework` |
| [`playbooks/new-endpoint.md`](playbooks/new-endpoint.md) | `rust-best-practices`, `axum-web-framework`, `rest-api-design`, `api-security-best-practices` (si toca auth) |
| [`playbooks/new-migration.md`](playbooks/new-migration.md) | `postgresql-expert` |

## Mapeo skill → spec técnica

| Spec | Skills aplicables |
|---|---|
| [`specs/01-framework.md`](specs/01-framework.md) | `axum-web-framework`, `rust-best-practices` |
| [`specs/02-database.md`](specs/02-database.md) | `postgresql-expert` |
| [`specs/03-orm.md`](specs/03-orm.md) | `postgresql-expert`, `rust-best-practices` |
| [`specs/04-rest-api.md`](specs/04-rest-api.md) | `rest-api-design`, `axum-web-framework` |
| [`specs/05-cache.md`](specs/05-cache.md) | `redis-expert` |
| [`specs/06-providers.md`](specs/06-providers.md) | `web-scraping`, `rust-best-practices` |
| [`specs/07-scheduler.md`](specs/07-scheduler.md) | `rust-best-practices` (`convex-cron-jobs` solo conceptual) |
| [`specs/08-importer.md`](specs/08-importer.md) | `csv-processor`, `axum-web-framework` |
| [`specs/09-auth.md`](specs/09-auth.md) | `api-security-best-practices`, `owasp-security`, `axum-web-framework` |
| [`specs/10-billing.md`](specs/10-billing.md) | `api-security-best-practices` |
| [`specs/11-webhooks.md`](specs/11-webhooks.md) | `api-security-best-practices` (HMAC, idempotencia, dead-letter). Nuestros webhooks son **outgoing** (API → cliente del SaaS) — sin dependencia de proveedores externos. |
| [`specs/12-observability.md`](specs/12-observability.md) | (pendiente: instalar observability/prometheus) |
| [`specs/13-domain-rules.md`](specs/13-domain-rules.md) | `rust-best-practices` |
| [`specs/14-infrastructure.md`](https://github.com/fenix-core/exchange-rates-stack/blob/main/.ai/specs/14-infrastructure.md) | `docker-expert`, `traefik` |

## Mantenimiento

- **Updates periódicos:** `npx skills update -p` cada 1-2 meses para fixes upstream.
- **Lock file:** `skills-lock.json` se commitea. Cambios aparecen como diff revisable.
- **No editar manualmente:** archivos en `.agents/skills/` se sobrescriben en updates. Si necesitás customizar, fork del repo upstream.
- **Auditoría:** revisar el `SKILL.md` antes de instalar — agregar credenciales o exfiltración a un skill sería un canal de ataque.
- **Convex:** si en 1 mes no se usó `convex-cron-jobs` para nada conceptual, removerlo.
