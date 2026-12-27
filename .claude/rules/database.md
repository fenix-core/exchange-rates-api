---
paths:
  - "migrations/**"
  - "src/repository/**"
  - "src/db/**"
---
# Migraciones y repositorios

- Las consultas se verifican al ejecutarse: `sqlx::query_as::<_, T>(…)` con `.bind()`. No se usan las macros `query!` ni existe `.sqlx/`. Por eso cada consulta nueva necesita su test con `#[sqlx::test]`.
- El SQL vive en `src/repository/`, no en handlers ni servicios.
- Migración: `YYYYMMDDHHMMSS_descripcion.sql`, posterior a la última de `origin/main`, con un comentario inicial que diga para qué es. Una mergeada no se edita.
- Tabla nueva: convención del [ADR 0006](../../.ai/decisions/0006-table-convention.md), índice en cada FK y `ON DELETE` explícito.
- Los roles `_app` y `_readonly` reciben permisos solos; `exchange_rates_public` necesita su `GRANT SELECT`, y solo en tablas públicas.
- Columna que se elimina o renombra: en dos releases, primero el código y después la migración.
- Pasos completos: [`new-migration`](../../.ai/playbooks/new-migration.md).
