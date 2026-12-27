# exchange-rates-api

API REST en Rust + Axum para servir tasas de cambio multi-país (BCV, BCRA, Banrep, etc.) con persistencia, cache, scheduler, autenticación, planes de suscripción y webhooks.

**Estado actual:** 6 proveedores en 4 países, con persistencia, cache, scheduler, cuentas, API keys, cuotas, webhooks y stream SSE; sin billing. Detalle en [`.ai/context/current-state.md`](.ai/context/current-state.md). Plan completo de evolución a SaaS en [`.ai/ROADMAP.md`](https://github.com/fenix-core/exchange-rates-stack/blob/main/.ai/ROADMAP.md).

## Documentación viva del proyecto

El contexto de la API para asistencia IA vive en [`.ai/`](.ai/). El plan, los checklists y los ADR comunes viven en el hub [`exchange-rates-stack`](https://github.com/fenix-core/exchange-rates-stack/tree/main/.ai) (localmente `../exchange-rates-stack/.ai/`). **Empezar por [`.ai/README.md`](.ai/README.md)** — explica la estructura. El índice navegable está en [`.ai/context/MEMORY.md`](.ai/context/MEMORY.md).

| Necesito | Archivo |
|---|---|
| Plan global del producto (qué y cuándo, estratégico) | [`.ai/ROADMAP.md`](https://github.com/fenix-core/exchange-rates-stack/blob/main/.ai/ROADMAP.md) |
| Checklist operacional con prioridad/complejidad (qué hacer hoy) | [`.ai/checklist.md`](https://github.com/fenix-core/exchange-rates-stack/blob/main/.ai/checklist.md) (vista por fase) o [`.ai/checklist-vertical.md`](https://github.com/fenix-core/exchange-rates-stack/blob/main/.ai/checklist-vertical.md) (vista por dominio) |
| Specs técnicas por área (cómo implementar) | [`.ai/specs/`](.ai/specs/) |
| Estado actual del repo HOY | [`.ai/context/current-state.md`](.ai/context/current-state.md) |
| Decisiones arquitectónicas congeladas | [`.ai/decisions/`](.ai/decisions/) |
| Playbooks: agregar proveedor / endpoint / migración / trabajar con IA | [`.ai/playbooks/`](.ai/playbooks/) |
| Prompt copy-paste para arrancar sesión nueva | [`.ai/prompts/session-bootstrap.md`](.ai/prompts/session-bootstrap.md) |

## Skills externos (gestionados por `npx skills add`)

Los skills viven canónicamente en [`.agents/skills/`](.agents/skills/) y Claude Code los descubre vía symlinks en [`.claude/skills/`](.claude/skills/). El estado está trackeado en `skills-lock.json` al root.

| Skill | Cuándo invocar |
|---|---|
| [`rust-best-practices`](.agents/skills/rust-best-practices/SKILL.md) | Al escribir/refactorizar Rust (borrowing, error handling, performance, testing) |
| [`postgresql-expert`](.agents/skills/postgresql-expert/SKILL.md) | Al diseñar schema, índices, queries complejas, EXPLAIN, replicación |

Para agregar más: ver [`.ai/skills.md`](.ai/skills.md) — catálogo recomendado por fase con comandos exactos. Sintaxis general: `npx skills add <org>/<repo> --skill <name> --agent claude-code`.

## Stack

- **Lenguaje:** Rust 1.101.0 (edición 2024; versión fijada en [`rust-toolchain.toml`](rust-toolchain.toml))
- **HTTP:** Axum 0.8 + Tower ([ADR 0005](.ai/decisions/0005-framework-axum.md))
- **DB:** PostgreSQL 19 + sqlx 0.9
- **Cache:** Redis 8 o en memoria
- **Scheduler:** tokio-cron-scheduler
- **Decimal:** rust_decimal + NUMERIC(28,12) (obligatorio para money — ver [ADR 0002](.ai/decisions/0002-decimal-precision.md))
- **API docs:** Swagger UI vía utoipa (planeado)
- **Filtering:** RSQL para query params complejos (planeado)

## Convenciones rápidas

- **Idioma:** ver [ADR 0009](https://github.com/fenix-core/exchange-rates-stack/blob/main/.ai/decisions/0009-code-conventions.md). Resumen:
  - Código (identificadores, comentarios, log/error técnicos) → **inglés siempre**.
  - Docs en `.ai/` (specs, ADRs, playbooks, roadmap) → **español**.
  - Excepción: nombres propios (BCV, BCRA, VES, etc.) sin traducir.
- **Naming:** descriptivo (`index` no `i`, `currencies` no `arr`). Ver ADR 0009.
- **Errores:** `thiserror` + `IntoResponse` Axum → respuestas RFC 7807 problem+json.
- **Tests:** `#[sqlx::test]` con DB efímera por test.
- **Decimal:** nunca `f64` para money. Siempre `rust_decimal::Decimal`.
- **Validity rules:** declarativas en JSONB, no hardcoded ([ADR 0003](.ai/decisions/0003-validity-rule-jsonb.md)).
- **Tablas:** PK `{tabla}_id` + `uuid` + `is_active` + `status` siempre, índices en FKs y columnas de filtrado ([ADR 0006](.ai/decisions/0006-table-convention.md)).
- **Herramientas:** solo OSS, free-tier permanente o procesadores fee-transaccional. Sin trials ni SaaS paid ([ADR 0007](https://github.com/fenix-core/exchange-rates-stack/blob/main/.ai/decisions/0007-only-free-tools.md)).
- **Infra:** Contabo Cloud VPS 20 + Cloudflare (registrar + DNS + R2 ready) + Docker Compose + 2 replicas + zero-downtime via `docker-rollout`. Imágenes: **Docker Hub** (GHCR solo opt-in: repos privados pagan el storage — [ADR 0014](https://github.com/fenix-core/exchange-rates-stack/blob/main/.ai/decisions/0014-container-registry-docker-hub.md)). Ver [ADR 0008](https://github.com/fenix-core/exchange-rates-stack/blob/main/.ai/decisions/0008-infrastructure.md) y [spec 14](https://github.com/fenix-core/exchange-rates-stack/blob/main/.ai/specs/14-infrastructure.md).
- **Proxy 2-capas:** **nginx-proxy-manager al borde** (TLS Let's Encrypt + subdominios) + **Traefik interno per-stack** (descubre réplicas vía labels Docker). Supersede Traefik-único de ADR 0008. Ver [ADR 0010](https://github.com/fenix-core/exchange-rates-stack/blob/main/.ai/decisions/0010-proxy-two-tier.md).
- **Convenciones PR + ramas:** Gitflow simplificado (`feature/`, `fix/`, `chore/`, …) + Conventional Commits + título repetido en la primera línea del body. IA presenta en orden: (1) **≥3 títulos**, (2) **body completo**, (3) **≥3 ramas al final** — **cada opción en su propio bloque de código**, sin numeración. Ver [ADR 0011](https://github.com/fenix-core/exchange-rates-stack/blob/main/.ai/decisions/0011-pr-and-branch-conventions.md).
- **Regla cero — nunca commits directos a `main`:** todo cambio entra vía PR desde una rama tipada. Crear ramas con `git switch -c <tipo>/<descripcion> --no-track origin/main` (el `--no-track` previene push accidentales). Hook [`.githooks/pre-push`](.githooks/pre-push) bloquea el escape — activar one-time por clone (ver "Setup local" abajo).
- **Configuración:** leer variables solo vía `config::Reader` (`src/config/`), nunca `env::var` suelto; valor inválido = no arranca. `APP_MODE=persistent` en producción ([ADR 0015](.ai/decisions/0015-typed-validated-config.md)).
- **Licencia:** **BUSL-1.1** (source-available, **no** es OSI/open source). Change License Apache-2.0, Change Date 2030-07-20, Additional Use Grant no-competitivo. **Nunca incorporar código GPL/AGPL** — es incompatible con BUSL. Ver [ADR 0012](https://github.com/fenix-core/exchange-rates-stack/blob/main/.ai/decisions/0012-license-busl.md) y [`LICENSE`](LICENSE).

## Setup local (una vez por clone)

```bash
git config core.hooksPath .githooks   # activa el pre-push hook que bloquea pushes a main
```

Branch Protection de GitHub es paid-only en repos privados ([ADR 0007](https://github.com/fenix-core/exchange-rates-stack/blob/main/.ai/decisions/0007-only-free-tools.md)), por eso el hook local es la red de seguridad. Detalles en [`.githooks/README.md`](.githooks/README.md).

## Cómo correr

```bash
docker compose up         # cuando estén PG + Redis (Fase 1)
cargo run                 # bind en :8181
curl http://localhost:8181/v1/ve/bcv/usd
```

Variables de entorno en `.env` (ver `.env.example` cuando exista en Fase 1).
