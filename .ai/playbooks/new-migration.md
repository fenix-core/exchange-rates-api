---
name: new-migration
description: >
  Use this agent when creating a new sqlx migration (add table, add column, add index,
  alter type, seed data). Enforces ADR 0006 table convention (PK {table}_id + uuid +
  is_active + status), naming conventions, type choices (NUMERIC for money, TIMESTAMPTZ
  for time, JSONB not JSON), index strategies on FKs and filtering columns, ON DELETE
  actions and updated_at triggers. Triggers on requests
  like "add migration", "new table", "alter schema", "agregar tabla/columna/índice/migración".
tools: Read, Write, Edit, Bash, Grep, Glob
---

# Agente: Crear una migración sqlx

> Checklist para agregar una migración SQL siguiendo las convenciones del proyecto.

> **Skills relacionados:** invocar `postgresql-expert` para diseño de schema, índices apropiados (B-tree vs GIN vs BRIN), particionamiento, y validar EXPLAIN del query plan resultante.

> **Convención obligatoria de tablas:** [ADR 0006](../decisions/0006-table-convention.md). Toda tabla nueva debe cumplir el template de abajo, **sin excepciones**.

> **Convenciones de código ([ADR 0009](https://github.com/fenix-core/exchange-rates-stack/blob/main/.ai/decisions/0009-code-conventions.md)):** nombres de tablas, columnas, índices, triggers en inglés. Comentarios SQL en inglés. Excepción: catálogos de dominio donde los códigos son nombres propios (`iso2`, `code` con valores `VES`, `BCV`, etc.).

## Información requerida

1. **Propósito:** ¿agregar tabla? ¿columna? ¿índice? ¿modificar enum? ¿seed data?
2. **Reversibilidad:** ¿necesitás `down`? (sqlx CLI no tiene down nativo, pero podés escribir `_revert.sql`).
3. **Concurrencia:** ¿es índice grande? Usar `CREATE INDEX CONCURRENTLY`.
4. **Datos:** ¿requiere migrar datos existentes? Si sí, considerar batches.

## Pasos

### 1. Crear el archivo

```bash
sqlx migrate add nombre_descriptivo_corto
```

Esto genera `migrations/{timestamp}_nombre_descriptivo_corto.sql`.

Convención de nombres:
- `create_table_{nombre}` — nueva tabla.
- `add_column_{tabla}_{columna}` — nueva columna.
- `add_index_{tabla}_{columnas}` — nuevo índice.
- `alter_{tabla}_{descripcion}` — modificación.
- `seed_{tabla}` — datos iniciales.
- `add_provider_{code}` — registrar nuevo provider.

### 2. Escribir el SQL

**Template obligatorio para toda tabla nueva (ADR 0006):**

```sql
-- migrations/20260315120000_create_alert_rules.sql

-- 1. Enum status específico de la tabla (siempre incluye 'active' como valor)
CREATE TYPE alert_rules_status AS ENUM ('active', 'paused', 'disabled');

-- 2. Tabla con las 6 columnas obligatorias:
--    {tabla}_id, uuid, is_active, status, created_at, updated_at
CREATE TABLE alert_rules (
    alert_rules_id BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    uuid           UUID NOT NULL UNIQUE DEFAULT gen_random_uuid(),
    users_id       BIGINT NOT NULL REFERENCES users(users_id) ON DELETE CASCADE,
    providers_id   BIGINT NOT NULL REFERENCES providers(providers_id) ON DELETE CASCADE,
    currencies_id  BIGINT NOT NULL REFERENCES currencies(currencies_id) ON DELETE CASCADE,
    condition      JSONB NOT NULL,
    is_active      BOOLEAN NOT NULL DEFAULT true,
    status         alert_rules_status NOT NULL DEFAULT 'active',
    created_at     TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at     TIMESTAMPTZ NOT NULL DEFAULT now()
);

-- 3. Índices obligatorios:
--    - cada FK
--    - is_active (parcial cuando aplica)
--    - status
--    - cada columna usada en WHERE/ORDER BY/JOIN frecuentes
CREATE INDEX idx_alert_rules_lookup ON alert_rules(providers_id, currencies_id) WHERE is_active AND status = 'active';
CREATE INDEX idx_alert_rules_user   ON alert_rules(users_id);
CREATE INDEX idx_alert_rules_status ON alert_rules(status);
CREATE INDEX idx_alert_rules_active ON alert_rules(is_active);

-- 4. Trigger updated_at obligatorio
CREATE TRIGGER trg_alert_rules_updated_at
    BEFORE UPDATE ON alert_rules
    FOR EACH ROW EXECUTE FUNCTION set_updated_at();
```

**Naming PK/FK:**
- PK siempre `{nombre_tabla}_id` (ej. `alert_rules_id`).
- FK referencia el `{tabla_destino}_id`. Cuando hay múltiples FKs al mismo destino, prefijar con el rol (ej. `currencies_id` y `base_currencies_id` en `rates`).

### 3. Validar localmente

```bash
# Aplicar
sqlx migrate run

# Verificar
psql $DATABASE_URL -c '\d alert_rules'

# Si querés revertir (manualmente):
psql $DATABASE_URL -c 'DROP TABLE alert_rules; DROP TYPE alert_rules_status;'
sqlx migrate revert  # opcional, marca como no aplicada

# Re-aplicar
sqlx migrate run
```

### 4. Actualizar las consultas

El proyecto no usa las macros `query!` ni `.sqlx/`: las consultas se verifican al ejecutarse. Buscar con `grep` en `src/repository/` las que usan lo que cambió, y cubrirlas con un test.

### 5. Tests

Cada `#[sqlx::test]` aplica todas las migraciones en una base nueva. Necesitan Postgres y por eso están marcados `#[ignore]`: `cargo test` solo no los corre.

```bash
cargo test -- --ignored
```

### 6. Commit

```bash
git add migrations/{timestamp}_*.sql src/repository/
git commit -m "feat: Add alert rules table"
```

## Convenciones SQL

### Naming

- Snake_case en tablas y columnas.
- Plurales en nombres de tabla (`rates`, no `rate`).
- PK: `{nombre_tabla}_id` siempre (ver [ADR 0006](../decisions/0006-table-convention.md)).
- FK: `{tabla_destino}_id` o `{rol}_{tabla_destino}_id` cuando hay múltiples.
- Enum status por tabla: `{tabla}_status` (ej. `subscriptions_status`).
- Booleanos prefijo `is_` (`is_active`, `is_crypto`) o sufijo `_at` para timestamps (`revoked_at`).

### Tipos

| Caso | Tipo |
|---|---|
| PK | `BIGINT GENERATED ALWAYS AS IDENTITY` (siempre — incluso catálogos) |
| UUID externo | `UUID NOT NULL UNIQUE DEFAULT gen_random_uuid()` (siempre — requiere `pgcrypto`) |
| FK | `BIGINT` referenciando `{tabla_destino}_id` |
| Texto corto (códigos) | `CHAR(N)` con UNIQUE (ej. `countries.code CHAR(2)`) |
| Email | `CITEXT` con UNIQUE |
| Importes monetarios | `NUMERIC(28, 12)` ([ADR 0002](../decisions/0002-decimal-precision.md)) |
| Timestamps | `TIMESTAMPTZ` (siempre) |
| Fechas (sin hora) | `DATE` |
| Datos semi-estructurados | `JSONB` (no `JSON`) |
| Listas cortas | `TEXT[]` |
| Enum status tabla | `CREATE TYPE {tabla}_status AS ENUM ('active', ...)` con default `'active'` |
| Enum dominio | `CREATE TYPE name AS ENUM (...)` (kind, role, etc.) |

### Constraints

- Toda FK con acción explícita: `ON DELETE CASCADE`, `ON DELETE RESTRICT`, `ON DELETE SET NULL`.
- `NOT NULL` por defecto (justificar si una columna admite NULL).
- `DEFAULT` cuando hay valor sensato (incluyendo `is_active`, `status`, timestamps).

### Índices

**Obligatorios por tabla (ADR 0006):**
- Cada FK (`countries_id`, `users_id`, etc.).
- `is_active` — partial `WHERE is_active = true` cuando la mayoría de queries filtran activos.
- `status` — index simple, o partial `WHERE status = 'active'` para hot-path.
- Cada código natural (`code`, `iso2`, `email`, `prefix`) — ya cubierto por UNIQUE.
- Cada columna usada en `WHERE`, `ORDER BY` o JOIN frecuente (`published_at`, `expires_at`, `last_used_at`, etc.).

**Patterns:**
- Índice compuesto en orden de selectividad: campos más selectivos primero.
- Partial indexes para hot-path: `WHERE is_active AND status = 'active'`.
- Índice descendente en columnas que se ordenan: `published_at DESC`.
- Para tablas grandes en producción: `CREATE INDEX CONCURRENTLY` (no bloquea writes).
- GIN para JSONB cuando se hacen queries por contenido del JSON.

**Ejemplo de hot-path index para `rates`:**
```sql
CREATE INDEX idx_rates_lookup
    ON rates(providers_id, currencies_id, valid_from DESC)
    WHERE is_active;
```

### Triggers

Toda tabla DEBE tener el trigger updated_at:

```sql
CREATE TRIGGER trg_{tabla}_updated_at
    BEFORE UPDATE ON {tabla}
    FOR EACH ROW EXECUTE FUNCTION set_updated_at();
```

`set_updated_at()` y la extensión `pgcrypto` se definen en la migración inicial (`setup_extensions_and_triggers.sql`).

## Casos especiales

### Modificar un enum

```sql
ALTER TYPE provider_kind ADD VALUE 'wallet' AFTER 'p2p';
```

**Importante:** los valores nuevos no son reversibles fácilmente. Considerar dos veces antes de agregar.

### Renombrar columna

```sql
ALTER TABLE rates RENAME COLUMN previous_rate TO last_rate;
```

Durante el rollout la versión anterior de la API sigue usando el nombre viejo. En vez de renombrar: agregar la columna nueva, copiar los datos, cambiar el código y eliminar la vieja en otro release.

### Agregar columna NOT NULL a tabla con datos

```sql
-- Paso 1: agregar nullable
ALTER TABLE rates ADD COLUMN source_hash TEXT;

-- Paso 2: backfill
UPDATE rates SET source_hash = encode(sha256(rate::text::bytea), 'hex') WHERE source_hash IS NULL;

-- Paso 3: hacerla NOT NULL
ALTER TABLE rates ALTER COLUMN source_hash SET NOT NULL;
```

### Migración de datos pesada

Para tablas con millones de filas, hacerlo en batches **fuera** de la migración (script o job temporal):

```sql
-- En la migración: solo el cambio de schema
ALTER TABLE rates ADD COLUMN new_field TEXT;

-- En un job aparte, ejecutado manualmente o por cron:
UPDATE rates SET new_field = ... WHERE new_field IS NULL AND rates_id BETWEEN $1 AND $2;
```

### Seed data

Para catálogos, usar UPSERT idempotente. Tras ADR 0006, los catálogos también tienen las 6 columnas obligatorias (PK auto-incrementa al insertar):

```sql
-- migrations/{ts}_seed_currencies.sql
INSERT INTO currencies (code, name, symbol, decimals, is_crypto) VALUES
    ('VES', 'Bolívar Soberano', 'Bs.', 4, false),
    ('USD', 'US Dollar', '$', 4, false),
    ('EUR', 'Euro', '€', 4, false),
    ('CNY', 'Yuan chino', '¥', 4, false),
    ('USDT', 'Tether', '$', 6, true)
ON CONFLICT (code) DO NOTHING;
```

## Checklist final

### Convención de tablas (ADR 0006)
- [ ] PK declarada como `{nombre_tabla}_id BIGINT GENERATED ALWAYS AS IDENTITY`.
- [ ] Columna `uuid UUID NOT NULL UNIQUE DEFAULT gen_random_uuid()`.
- [ ] Columna `is_active BOOLEAN NOT NULL DEFAULT true`.
- [ ] Tipo enum `{tabla}_status` declarado con `'active'` como uno de los valores.
- [ ] Columna `status {tabla}_status NOT NULL DEFAULT 'active'`.
- [ ] Columnas `created_at` y `updated_at` con default `now()`.
- [ ] Trigger `trg_{tabla}_updated_at` creado.
- [ ] FKs nombradas `{tabla_destino}_id` (o `{rol}_{tabla_destino}_id` si múltiples).
- [ ] Cada FK con `ON DELETE` explícito.

### Índices
- [ ] Index en cada FK.
- [ ] Index en `is_active` (parcial `WHERE is_active` si la mayoría filtra).
- [ ] Index en `status` (parcial `WHERE status = 'active'` si hot-path).
- [ ] Index en cada columna usada en filtros/sorts/joins.
- [ ] UNIQUE constraints en códigos naturales (`code`, `iso2`, `email`, `prefix`).
- [ ] Para tablas grandes: considerar partial indexes hot-path.

### General
- [ ] Archivo nombrado descriptivamente con timestamp.
- [ ] SQL idempotente cuando posible (`IF NOT EXISTS`, `ON CONFLICT DO NOTHING`).
- [ ] Tipos correctos (`NUMERIC(28,12)` para money, `TIMESTAMPTZ` para tiempo, `JSONB` no `JSON`).
- [ ] Probada localmente: `sqlx migrate run` sin error.
- [ ] Compatible con la versión anterior de la API.
- [ ] `cargo test -- --ignored` pasa.
- [ ] Si modifica schema usado por queries existentes → queries actualizadas.

## Errores comunes

- **PK llamada `id` en lugar de `{tabla}_id`:** viola ADR 0006. Siempre prefijar con el nombre de la tabla.
- **FK con nombre semántico legacy** (ej. `country_iso2`, `user_id`) en lugar de `countries_id`/`users_id`: viola convención.
- **Olvidar la columna `uuid`:** la API la necesita para no exponer IDs internos.
- **Olvidar `is_active`/`status`:** rompe el patrón de soft-disable y workflow tracking.
- **No declarar el enum `{tabla}_status`:** debe estar en la misma migración que la tabla.
- **No agregar índice en una FK:** queries con JOIN serán seq scan en producción.
- **Migrar datos dentro de una transacción gigantesca:** lockea la tabla. Hacer en batches fuera de la migración.
- **`JSON` en lugar de `JSONB`:** `JSON` no es indexable y es slow. Siempre `JSONB`.
- **`TIMESTAMP` en lugar de `TIMESTAMPTZ`:** `TIMESTAMP` (sin timezone) es ambiguo. Siempre `TIMESTAMPTZ`.
- **`FLOAT` o `REAL` para money:** ¡prohibido! Siempre `NUMERIC(28,12)`.
- **Correr solo `cargo test`:** no ejecuta los tests de base de datos; una consulta rota pasa sin aviso.
- **Eliminar columna usada en código:** primero remover el uso del código, deploy, luego migración.
- **Exponer `{tabla}_id` numérico en API responses:** viola ADR 0006. Siempre exponer el `uuid`.
