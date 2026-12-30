# exchange-rates-api

API REST de tasas de cambio de varios países: Rust, Axum, sqlx, PostgreSQL y Redis. Incluye scheduler, importador, cuentas, API keys con cuotas, webhooks y stream SSE. Versiones en [`Cargo.toml`](Cargo.toml) y [`rust-toolchain.toml`](rust-toolchain.toml).

La documentación propia vive en [`.ai/`](.ai/README.md). El plan, los checklists y los ADR comunes, en el hub [`exchange-rates-stack`](https://github.com/fenix-core/exchange-rates-stack/tree/main/.ai) (localmente `../exchange-rates-stack/.ai/`).

## Reglas duras

1. **Montos:** siempre `rust_decimal::Decimal` y `NUMERIC(28,12)`, nunca `f64`. En JSON van como string ([ADR 0002](.ai/decisions/0002-decimal-precision.md)).
2. **Tablas:** PK `{tabla}_id`, `uuid`, `is_active`, `status`, fechas y trigger ([ADR 0006](.ai/decisions/0006-table-convention.md)). La API expone el `uuid`, nunca el id numérico.
3. **Migraciones** ya mergeadas no se editan: se corrige con otra. Deben servir a la versión anterior de la API, porque en el rollout corren las dos.
4. **Vigencia de las tasas:** reglas declarativas en JSONB, no en código ([ADR 0003](.ai/decisions/0003-validity-rule-jsonb.md)).
5. **Configuración:** solo con `config::Reader` (`src/config/`), nunca `env::var` suelto. Un valor inválido impide arrancar ([ADR 0015](.ai/decisions/0015-typed-validated-config.md)).
6. **Errores:** `AppError` (`src/error.rs`), que responde RFC 7807. La causa interna va al log, no al cliente.
7. **Idioma:** código, comentarios, logs, commits y PR en inglés; docs de `.ai/` en español. README en ambos (`README.md` y `README.es.md`: todo cambio va en los dos). Nombres descriptivos (`index`, no `i`).
8. **Dependencias:** solo OSS o con capa gratuita permanente, y nunca GPL/AGPL: la licencia es BUSL-1.1.
9. **Git:** nunca commit directo a `main`; rama `<tipo>/<kebab>` con `--no-track` y PR. Sin `Co-Authored-By`. Activar el hook una vez: `git config core.hooksPath .githooks`.
10. **No re-discutir** un ADR aceptado: se cambia con otro ADR.

## Qué leer según la tarea

| Tarea | Leer / usar |
|---|---|
| Qué existe hoy | [`.ai/context/current-state.md`](.ai/context/current-state.md) |
| ¿Ya está decidido? | [ADR de la API](.ai/decisions/README.md) y [ADR comunes](https://github.com/fenix-core/exchange-rates-stack/blob/main/.ai/decisions/README.md) |
| Agregar un proveedor de tasas | [`.ai/playbooks/new-provider.md`](.ai/playbooks/new-provider.md) |
| Agregar un endpoint | [`.ai/playbooks/new-endpoint.md`](.ai/playbooks/new-endpoint.md) |
| Crear una migración | [`.ai/playbooks/new-migration.md`](.ai/playbooks/new-migration.md) |
| Diseño de un área | [Índice de specs](.ai/specs/00-overview.md) |
| Qué falta por hacer | [Checklist del hub](https://github.com/fenix-core/exchange-rates-stack/blob/main/.ai/checklist.md) |
| Término del dominio | [Glosario del hub](https://github.com/fenix-core/exchange-rates-stack/blob/main/.ai/context/glossary.md) |
| Texto de un PR | [ADR 0011](https://github.com/fenix-core/exchange-rates-stack/blob/main/.ai/decisions/0011-pr-and-branch-conventions.md), enmendado por el [0018](https://github.com/fenix-core/exchange-rates-stack/blob/main/.ai/decisions/0018-single-pr-proposal.md) |

Las specs mezclan lo construido con lo planeado. **Si una spec y el código no coinciden, manda el código**; avisar de la diferencia.

Reglas por carpeta, que Claude Code carga solo: [migraciones y repositorios](.claude/rules/database.md), [rutas HTTP](.claude/rules/http-layer.md) y [proveedores](.claude/rules/providers.md). Otras herramientas deben leerlas antes de tocar esas carpetas.

## Verificación

```bash
cargo clippy --all-targets -- -D warnings
cargo test                 # sin servicios externos
cargo test -- --ignored    # integración: Postgres (DATABASE_URL) y Redis
cargo run                  # http://localhost:8181/v1/ve/bcv/usd
```

La integración necesita los roles de `.github/ci/test-db-roles.sql`. Si no se corrió, decirlo.
