# ADR 0006 — Convención obligatoria de tablas

- **Status:** Aceptado
- **Fecha:** 2026-05-02
- **Supersede parcialmente:** [ADR 0001](0001-stack.md) (sección DB sketch), [ADR 0002](0002-decimal-precision.md) (sigue aplicando para tipos monetarios)

## Contexto

Necesitamos uniformidad en el diseño de tablas para:
- Identificación dual: numérica para joins/performance interno + UUID para exposición externa estable.
- Marcar registros inactivos sin borrarlos (soft-disable).
- Workflow states explícitos por tabla.
- Performance de consultas con índices proactivos en columnas de filtrado.
- Predictibilidad para devs e IA al escribir migraciones.

## Decisión

**Toda tabla nueva o existente DEBE cumplir esta convención sin excepciones.**

### Columnas obligatorias

```sql
{nombre_tabla}_id   BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
uuid                UUID   NOT NULL UNIQUE DEFAULT gen_random_uuid(),
is_active           BOOLEAN NOT NULL DEFAULT true,
status              {tabla}_status NOT NULL DEFAULT 'active',
created_at          TIMESTAMPTZ NOT NULL DEFAULT now(),
updated_at          TIMESTAMPTZ NOT NULL DEFAULT now()
```

**Reglas:**
1. **PK:** se llama `{nombre_tabla}_id` (singular del nombre del recurso + `_id`). Ej: `countries_id`, `rates_id`, `users_id`. Tipo `BIGINT IDENTITY`. Es la fuente única de verdad para FKs internas.
2. **`uuid`:** identificador externo expuesto en API. Generado por DB (`gen_random_uuid()`, requiere extensión `pgcrypto` o `uuid-ossp`). Inmutable.
3. **`is_active`:** soft-disable rápido. Cuando es `false`, el registro no debe aparecer en consultas públicas pero queda en DB para auditoría/restauración.
4. **`status`:** workflow state específico de cada tabla (enum propio `{tabla}_status`). Siempre tiene `'active'` como uno de los valores válidos. Es ortogonal a `is_active` (ej. una suscripción puede tener `is_active=true, status='past_due'`).
5. **`created_at` / `updated_at`:** TIMESTAMPTZ con default `now()`. `updated_at` mantenido por trigger universal `set_updated_at()`.

### Foreign keys

- Referencian `{tabla_destino}_id` (BIGINT) — nunca el UUID.
- Nombre de columna FK: `{tabla_destino}_id` cuando hay una sola FK al destino, o `{rol}_{tabla_destino}_id` cuando hay múltiples (ej. `quote_currencies_id`, `base_currencies_id`).
- Toda FK con `ON DELETE` explícito (`CASCADE`, `RESTRICT`, `SET NULL`).

### Índices obligatorios por tabla

Cada tabla DEBE tener índices en:

1. **`uuid`** — UNIQUE (creado automático por la constraint).
2. **`is_active`** — partial index `WHERE is_active = true` cuando la mayoría de queries filtran activos.
3. **`status`** — index simple, o partial `WHERE status = 'active'` para queries hot-path.
4. **Cada FK** — index simple en la columna FK (ej. `providers_id` en `rates`).
5. **Columnas de filtrado o búsqueda** — toda columna que aparezca en `WHERE`, `ORDER BY`, o JOIN (ej. `code`, `email`, `published_at`, `expires_at`, `last_used_at`).
6. **Códigos naturales** (`code`, `iso2`, `email`, `prefix`, etc.) — UNIQUE index, indexed para lookup O(log n).

Composición sugerida cuando hay queries combinadas:
```sql
CREATE INDEX idx_rates_lookup ON rates(providers_id, currencies_id, valid_from DESC) WHERE is_active;
```

### Enum `status` por tabla

Cada tabla declara su enum:

```sql
CREATE TYPE countries_status     AS ENUM ('active', 'inactive', 'deprecated');
CREATE TYPE currencies_status    AS ENUM ('active', 'inactive', 'deprecated');
CREATE TYPE providers_status     AS ENUM ('active', 'inactive', 'maintenance', 'deprecated');
CREATE TYPE rates_status         AS ENUM ('active', 'superseded', 'corrected', 'invalid');
CREATE TYPE users_status         AS ENUM ('active', 'pending_verification', 'suspended', 'banned', 'deleted');
CREATE TYPE plans_status         AS ENUM ('active', 'inactive', 'deprecated');
CREATE TYPE subscriptions_status AS ENUM ('active', 'past_due', 'canceled', 'trialing', 'paused');
CREATE TYPE api_keys_status      AS ENUM ('active', 'revoked', 'expired', 'suspended');
CREATE TYPE webhooks_status      AS ENUM ('active', 'paused', 'disabled');
-- ... etc, definido en cada migración
```

Nombre del tipo: `{tabla_plural}_status`. Default siempre `'active'`.

### Naming general

- Tablas en **plural snake_case**: `users`, `api_keys`, `webhook_deliveries`.
- Columnas en **snake_case**.
- Booleanos prefijo `is_` (`is_active`, `is_crypto`) o sufijo `_at` para timestamps booleano-equivalentes (`revoked_at NULL = activo`).
- Enums en plural: `countries_status`.

## Alternativas consideradas

### PK simple `id`

**Rechazado.** El user prefiere convención `{tabla}_id` para evitar ambigüedad en joins:
```sql
SELECT u.users_id, k.api_keys_id FROM users u JOIN api_keys k ON u.users_id = k.users_id;
```
vs
```sql
SELECT u.id, k.id FROM users u JOIN api_keys k ON u.id = k.user_id;  -- ambiguo
```

### Solo UUID como PK (sin BIGINT)

**Rechazado.** UUIDs son 16 bytes (vs 8 BIGINT), índices más grandes, joins ~30% más lentos a escala. Para `rates` (proyección: 100M+ filas en 5 años) esto se nota. Patrón dual da lo mejor de ambos.

### Solo BIGINT (sin UUID)

**Rechazado.** Exponer IDs incrementales en API:
- Filtra info del negocio (cantidad de records, ritmo de creación).
- Permite enumeration attacks (`/v1/rates/1`, `/v1/rates/2`, …).
- Hace difícil migrar entre entornos sin re-mapear IDs.

UUID externo + BIGINT interno resuelve ambos.

### Eximir tablas catálogo

**Rechazado por el user.** Convención aplica sin excepciones. Implica:
- `countries`: PK ahora `countries_id BIGINT`, `iso2 CHAR(2)` queda como `UNIQUE NOT NULL` indexado.
- `currencies`: PK `currencies_id BIGINT`, `code CHAR(3)` UNIQUE indexado.
- FKs de `providers` cambian: `country_iso2` → `countries_id`; `base_currency` → `base_currencies_id`.

### Eximir tablas junction (`licensed_keys`, `holidays`, `usage_counters`)

**Rechazado por el user.** Aplica también:
- `usage_counters` tendrá su propio `usage_counters_id` PK + UUID, en lugar de PK compuesta.
- `holidays` igual: `holidays_id` PK; `(countries_id, date)` queda como UNIQUE constraint.
- `licensed_keys`: `licensed_keys_id` PK + UUID propios.

## Consecuencias

### Positivas
- Joins más explícitos, queries auto-documentadas (`u.users_id = a.users_id`).
- IDs externos opacos (UUIDs) protegen contra enumeration y filtraciones de métricas.
- `is_active + status` cubren tanto soft-disable como workflow state sin colisión.
- Indexing proactivo evita "slow query reports" tardíos.
- Trigger `updated_at` universal — sin lógica en aplicación.
- Migraciones predictibles para devs e IA: el playbook ya tiene template.

### Negativas
- **Storage overhead:** ~24 bytes extra por fila vs schema mínimo (BIGINT 8 + UUID 16). Para `rates` con 100M filas = ~2.4GB extra. Aceptable a costo de disco actual ($).
- **Insert/update perf:** triggers + más índices = writes ~15-20% más lentos. Mitigado: el sistema es read-heavy (SLO p95 < 50ms en GET cacheado vs writes batch del scheduler).
- **Refactor catálogos:** `countries` y `currencies` cambian PK → toda FK existente en spec se renombra. **Una sola vez** durante la migración inicial Fase 1, no en producción.
- **Verbosidad:** `countries_id` es más largo que `id`. Trade aceptado por claridad.
- **`status` enum por tabla:** si el dominio crece a 30+ tablas, hay 30+ tipos enum. Mantener un naming consistente lo hace manejable.

## Reglas operativas

1. **Todo nuevo migration** debe seguir el template de [`playbooks/new-migration.md`](../playbooks/new-migration.md), que incluye:
   - Las 6 columnas obligatorias.
   - Enum `{tabla}_status` definido en la misma migración.
   - Trigger `updated_at` aplicado.
   - Índices en cada FK y cada columna de filtrado declarada.

2. **Code review checklist:** rechazar PR de migración si falta cualquiera de estas columnas/índices.

3. **Queries en repositories:**
   - Por defecto filtrar `WHERE is_active` (lectura pública).
   - Filtrar `WHERE status = 'active'` cuando aplique (workflow).
   - Endpoints admin pueden bypass-ear (param `?include_inactive=true`).

4. **API responses:** exponer `uuid` como identificador, **nunca** el `{tabla}_id` numérico interno.

5. **Excepciones:** ninguna. Si una tabla parece no necesitar `status`, usar default `'active'` y no usar el campo. Si parece no necesitar `uuid` (ej. tabla puramente interna como `rate_fetch_attempts`), igual incluirlo — costo marginal y consistencia.

## Migración de catálogos existentes

Para `countries` y `currencies` (que hoy en specs tienen PK natural):

```sql
-- Antes: countries (iso2 CHAR(2) PK, ...)
-- Ahora:
CREATE TYPE countries_status AS ENUM ('active', 'inactive', 'deprecated');

CREATE TABLE countries (
    countries_id     BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    uuid             UUID NOT NULL UNIQUE DEFAULT gen_random_uuid(),
    iso2             CHAR(2) NOT NULL UNIQUE,
    name             TEXT NOT NULL,
    default_timezone TEXT NOT NULL,
    holidays_calendar TEXT,
    is_active        BOOLEAN NOT NULL DEFAULT true,
    status           countries_status NOT NULL DEFAULT 'active',
    created_at       TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at       TIMESTAMPTZ NOT NULL DEFAULT now()
);

CREATE INDEX idx_countries_iso2_active ON countries(iso2) WHERE is_active;
CREATE INDEX idx_countries_status ON countries(status);
```

FKs en otras tablas referencian `countries_id` no `iso2`. Para queries por código se hace JOIN o lookup previo (cacheado en Redis con TTL largo, ya que catálogos cambian rara vez).
