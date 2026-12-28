# Spec 02 — Database (PostgreSQL)

> **Convención obligatoria:** ver [ADR 0006](../decisions/0006-table-convention.md). Toda tabla DEBE tener `{tabla}_id BIGINT IDENTITY PK + uuid + is_active + status + created_at + updated_at` y los índices descritos abajo.

## Versión y configuración

- **PostgreSQL 19** (Docker `postgres:19-alpine`; desde la 18 el volumen se monta en `/var/lib/postgresql`).
- Conexión vía `sqlx::PgPool` con `runtime-tokio` + `tls-rustls-aws-lc-rs`.
- Timezone del servidor: `UTC` siempre. Conversión a tz local solo en presentación.
- Extensiones: `pgcrypto` (para `gen_random_uuid()`), `citext` (emails case-insensitive).

## Convenciones (resumen — detalles en ADR 0006)

| Aspecto | Regla |
|---|---|
| **PK** | `{nombre_tabla}_id BIGINT GENERATED ALWAYS AS IDENTITY` (ej. `countries_id`, `rates_id`) |
| **UUID externo** | `uuid UUID NOT NULL UNIQUE DEFAULT gen_random_uuid()` — expuesto en API, nunca el ID numérico |
| **Soft-disable** | `is_active BOOLEAN NOT NULL DEFAULT true` |
| **Workflow state** | `status {tabla}_status NOT NULL DEFAULT 'active'` (enum por tabla) |
| **Timestamps** | `created_at`, `updated_at TIMESTAMPTZ NOT NULL DEFAULT now()` |
| **FKs** | Referencian `{tabla_destino}_id` BIGINT; `ON DELETE` explícito |
| **Naming** | snake_case, plural en tablas, prefijo `is_` en booleanos |
| **Money** | `NUMERIC(28, 12)` — ver [ADR 0002](../decisions/0002-decimal-precision.md) |
| **Tiempo** | `TIMESTAMPTZ` siempre (nunca `TIMESTAMP` sin tz) |
| **JSON** | `JSONB` siempre (nunca `JSON`) |
| **Trigger** | `set_updated_at()` en BEFORE UPDATE para cada tabla |

## Roles y schemas

El cluster Postgres maneja **5 roles** con principio de menor privilegio (1 neutral + 4 DB-scoped):

| Rol | Propósito | Creado por | Privilegios |
|---|---|---|---|
| **`postgres`** | Cluster admin neutral. Crea bases de datos, gestiona roles a nivel cluster. **Nunca usado por la app** — reservado para admin emergency / inicialización. | Docker entrypoint (`POSTGRES_USER=postgres`, default). | SUPERUSER del cluster. |
| **`exchange_rates_migration`** | DB owner. DDL en `exchange_rates` (CREATE/ALTER/DROP tablas, funciones, triggers). Corre migraciones. **Solo durante deploy/boot.** | [`docker/postgres/01-create-roles.sh`](../../docker/postgres/01-create-roles.sh) durante init. | `LOGIN NOSUPERUSER NOCREATEDB NOCREATEROLE NOINHERIT`. Owner de la DB → tiene todos los privilegios sobre objetos en ella, pero NO cluster-wide. |
| **`exchange_rates_app`** | Runtime CRUD: `SELECT/INSERT/UPDATE/DELETE` en tablas, `USAGE/SELECT` en sequences, `EXECUTE` en functions del schema `app`. | Mismo init script. | `LOGIN NOSUPERUSER NOCREATEDB NOCREATEROLE NOINHERIT`, `CONNECTION LIMIT 50`. No DDL ni en su propio schema. |
| **`exchange_rates_readonly`** | `SELECT` en **TODAS** las tablas de `app` (incluye `rate_fetch_attempts`, futuras `users`, `subscriptions`, `webhook_deliveries`, etc.). Para BI / dashboards internos / replicación lógica / reportes admin. | Mismo init script. | `LOGIN NOSUPERUSER NOCREATEDB NOCREATEROLE NOINHERIT`, `CONNECTION LIMIT 20`. Solo `SELECT`, ningún tipo de write. |
| **`exchange_rates_public`** | `SELECT` **solo** en tablas públicas (`countries`, `currencies`, `providers`, `provider_currencies`, `rates`, `holidays`). **NO** ve `rate_fetch_attempts` ni futuras tablas de auth/billing/PII. Para integraciones de partners externos / pool de lectura pública futuro. | Mismo init script. | `LOGIN NOSUPERUSER NOCREATEDB NOCREATEROLE NOINHERIT`, `CONNECTION LIMIT 50`. `SELECT` por tabla con GRANT explícito (sin DEFAULT PRIVILEGES → cada migration decide si la nueva tabla es pública o no). |

**Importante**: `postgres` (cluster admin) **no se renombra ni se reemplaza** — eso permite que el mismo cluster Postgres aloje otras bases de datos de otros proyectos sin conflictos. La separación de privilegios sucede a nivel **DB** (`exchange_rates_migration` es owner solo de esta DB).

**Diferencia `readonly` vs `public`**:

- `readonly`: ve todo. Hereda automáticamente acceso a tablas nuevas vía `DEFAULT PRIVILEGES`. Diseñado para uso **interno** (BI, replicación, admin).
- `public`: ve solo lo que se le concede explícitamente con `GRANT SELECT ... TO exchange_rates_public` en cada migration. Sin `DEFAULT PRIVILEGES` → **forza decisión consciente** cuando se agrega una tabla: ¿es pública (countries, currencies, rates) o interna (auth, audit, billing)? Por defecto, una tabla nueva NO es pública. Diseñado para uso **externo** (partners, channels read-only).

**Schemas**:

- **`public`**: solo extensions Postgres-provistas (`pgcrypto`, `citext`). Convención estándar — no tocar.
- **`app`**: TODO el dominio del proyecto (tablas, ENUMs, funciones, triggers). Creado por la primera migration.

El `search_path = app, public` configurado a nivel rol (por el init script) hace que **las queries SQL en runtime no necesiten prefijo** — `SELECT * FROM countries` resuelve a `app.countries` automáticamente. Mismo principio aplica a las migraciones: cada una empieza con `SET search_path TO app, public;` defensivo, y los `CREATE TABLE` van sin prefijo.

**Connection URLs**:

- **App URL** (`DB_URL` o partes `DB_USER`/`DB_PASSWORD`) usa el role `exchange_rates_app`.
- **Migration URL** (`DB_MIGRATE_URL` o partes `DB_MIGRATE_USER`/`DB_MIGRATE_PASSWORD`) usa el role `exchange_rates_migration`. Si las vars MIGRATE no están seteadas, fallback al app URL (modo single-role, solo dev/tests).
- **Readonly / Public**: no se exponen en el binario principal todavía. Se conectarán manualmente desde herramientas BI o desde un futuro segundo pool dedicado a lecturas externas.

## Provisioning contract

Las migraciones **asumen** que los 4 roles del proyecto existen antes de correr.
Migration 1 incluye un fail-fast check al inicio: si falta alguno, aborta con
mensaje claro `Missing project roles: …` apuntando a esta sección.

**Stack bundled** ([`docker-compose.yaml`](../../docker/docker-compose.yaml)):

- [`docker/postgres/01-create-roles.sh`](../../docker/postgres/01-create-roles.sh) corre como `/docker-entrypoint-initdb.d/` en el primer boot del container.
- Crea los 4 roles con passwords leídas de docker secrets.
- Transfiere DB ownership a `exchange_rates_migration`.
- Setea `search_path = app, public` por rol.
- Nada que hacer manualmente — sale del docker init.

**Stack externo / managed / shared** (RDS, Supabase, [`fenix-core/database-stack`](https://github.com/fenix-core/database-stack), VPS con Postgres instalado a mano, etc.):

- Nuestro init script **no corre** — la imagen de Postgres no es nuestra y los `/docker-entrypoint-initdb.d/` scripts no se montan ahí.
- El operador debe ejecutar manualmente el equivalente como cluster admin (`postgres` o quien tenga `CREATEROLE`), por ej:

  ```sql
  -- 1. Crear DB (si no existe) y los 4 roles
  CREATE DATABASE exchange_rates;
  CREATE ROLE exchange_rates_migration LOGIN PASSWORD '<...>' NOSUPERUSER NOCREATEDB NOCREATEROLE NOINHERIT;
  CREATE ROLE exchange_rates_app      LOGIN PASSWORD '<...>' NOSUPERUSER NOCREATEDB NOCREATEROLE NOINHERIT CONNECTION LIMIT 50;
  CREATE ROLE exchange_rates_readonly LOGIN PASSWORD '<...>' NOSUPERUSER NOCREATEDB NOCREATEROLE NOINHERIT CONNECTION LIMIT 20;
  CREATE ROLE exchange_rates_public   LOGIN PASSWORD '<...>' NOSUPERUSER NOCREATEDB NOCREATEROLE NOINHERIT CONNECTION LIMIT 50;

  -- 2. Permisos mínimos a nivel DB
  GRANT CONNECT, CREATE, TEMPORARY ON DATABASE exchange_rates TO exchange_rates_migration;
  GRANT CONNECT ON DATABASE exchange_rates TO exchange_rates_app, exchange_rates_readonly, exchange_rates_public;

  -- 3. search_path por rol — defensa contra search_path injection (CVE-2018-1058)
  ALTER ROLE exchange_rates_migration SET search_path = app, public;
  ALTER ROLE exchange_rates_app       SET search_path = app, public;
  ALTER ROLE exchange_rates_readonly  SET search_path = app, public;
  ALTER ROLE exchange_rates_public    SET search_path = app, public;

  -- 4. Transferir ownership de la DB al migration role (preferred).
  -- Si no podés ceder ownership (managed services como RDS suelen no permitirlo),
  -- saltea este paso: migration 1 detecta que current_user es member de postgres
  -- y agrega `ALTER DEFAULT PRIVILEGES FOR ROLE postgres` adicional para cubrir
  -- el caso en que postgres siga siendo owner.
  ALTER DATABASE exchange_rates OWNER TO exchange_rates_migration;
  ```

- Luego `DB_MIGRATE_URL`/`DB_MIGRATE_USER`/`DB_MIGRATE_PASSWORD` apuntan al
  `exchange_rates_migration` recién creado, y `sqlx migrate run` ejecuta las
  migrations contra esa DB. Migration 1 valida que los 4 roles existan y aborta
  si falta alguno.

## Setup base (extensiones + schema `app` + DEFAULT PRIVILEGES + función trigger)

Los roles ya existen (creados por el init script de docker antes de que corran las migraciones). Esta es la primera migration:

```sql
-- Extensions en `public` (trusted, instalables por el DB owner)
CREATE EXTENSION IF NOT EXISTS "pgcrypto";   -- gen_random_uuid()
CREATE EXTENSION IF NOT EXISTS "citext";     -- email case-insensitive

-- Schema dedicado para datos del proyecto
CREATE SCHEMA IF NOT EXISTS app;
SET search_path TO app, public;  -- defensivo, esta sesión

-- Defense in depth: PUBLIC no hereda acceso al schema. Todo grant es explícito.
REVOKE ALL ON SCHEMA app FROM PUBLIC;

-- USAGE para los 3 roles no-owner (sin CREATE → no DDL)
GRANT USAGE ON SCHEMA app TO exchange_rates_app, exchange_rates_readonly, exchange_rates_public;

-- DEFAULT PRIVILEGES — app role: CRUD completo sobre objetos futuros.
-- `FOR ROLE exchange_rates_migration` explícito: las defaults se scope-an al rol
-- que crea el objeto. Si un día se aplica una migration como `postgres` (recovery,
-- por ejemplo), las tablas creadas por postgres NO recibirían el auto-grant y el
-- runtime fallaría con "permission denied for table X". Fijar el rol al canónico
-- de migraciones documenta el contrato y sobrevive drift futuro.
ALTER DEFAULT PRIVILEGES FOR ROLE exchange_rates_migration IN SCHEMA app GRANT SELECT, INSERT, UPDATE, DELETE ON TABLES    TO exchange_rates_app;
ALTER DEFAULT PRIVILEGES FOR ROLE exchange_rates_migration IN SCHEMA app GRANT USAGE, SELECT                  ON SEQUENCES TO exchange_rates_app;
ALTER DEFAULT PRIVILEGES FOR ROLE exchange_rates_migration IN SCHEMA app GRANT EXECUTE                        ON FUNCTIONS TO exchange_rates_app;

-- DEFAULT PRIVILEGES — readonly: SELECT sobre toda tabla futura (incluye audit, futura auth/billing).
ALTER DEFAULT PRIVILEGES FOR ROLE exchange_rates_migration IN SCHEMA app GRANT SELECT          ON TABLES    TO exchange_rates_readonly;
ALTER DEFAULT PRIVILEGES FOR ROLE exchange_rates_migration IN SCHEMA app GRANT USAGE, SELECT   ON SEQUENCES TO exchange_rates_readonly;

-- exchange_rates_public: SIN default privileges. Cada migration debe GRANT SELECT
-- explícitamente sobre las tablas que decida exponer públicamente. Esto fuerza
-- decisión consciente cuando se agrega una nueva tabla (auth, billing, PII
-- quedan invisibles al rol público por default).

-- Función trigger universal — sin prefijo, search_path la mete en `app`
CREATE OR REPLACE FUNCTION set_updated_at() RETURNS TRIGGER AS $$
BEGIN NEW.updated_at = now(); RETURN NEW; END $$ LANGUAGE plpgsql;
```

**Patrón en migrations subsiguientes** — al final de cada migration que cree una tabla pública:

```sql
-- Solo para tablas de cara al consumidor de la API pública.
GRANT SELECT ON countries           TO exchange_rates_public;
GRANT SELECT ON currencies          TO exchange_rates_public;
GRANT SELECT ON providers           TO exchange_rates_public;
GRANT SELECT ON provider_currencies TO exchange_rates_public;
GRANT SELECT ON rates               TO exchange_rates_public;
GRANT SELECT ON holidays            TO exchange_rates_public;
-- NO se concede a: rate_fetch_attempts (audit interno), users, api_keys,
--                  subscriptions, webhook_deliveries, bulk_imports, etc.
```

**Health-check para verificar la separación** (en una DB recién provisionada):

```bash
# 1. App role: CRUD ok, pero no puede crear ni borrar tablas
psql -U exchange_rates_app -d exchange_rates -c "CREATE TABLE pwned (id INT)"
# Esperado: ERROR:  permission denied for schema app   ← confirma que app no puede DDL

psql -U exchange_rates_app -d exchange_rates -c "DROP TABLE countries"
# Esperado: ERROR:  must be owner of relation countries   ← defense-in-depth

# 2. Migration role: DDL ok pero no es cluster admin
psql -U exchange_rates_migration -d exchange_rates -c "CREATE DATABASE evil"
# Esperado: ERROR:  permission denied to create database   ← confirma que migration no es cluster admin

# 3. Readonly role: ve todo, no escribe nada
psql -U exchange_rates_readonly -d exchange_rates -c "SELECT count(*) FROM rate_fetch_attempts"
# Esperado: ejecuta (devuelve cualquier número >= 0)

psql -U exchange_rates_readonly -d exchange_rates -c "INSERT INTO countries(code, name, default_timezone) VALUES ('XX', 'Test', 'UTC')"
# Esperado: ERROR:  permission denied for table countries   ← readonly no escribe

# 4. Public role: ve solo tablas públicas, NO ve audit ni futuras tablas privadas
psql -U exchange_rates_public -d exchange_rates -c "SELECT count(*) FROM rates"
# Esperado: ejecuta (rates es pública)

psql -U exchange_rates_public -d exchange_rates -c "SELECT count(*) FROM rate_fetch_attempts"
# Esperado: ERROR:  permission denied for table rate_fetch_attempts   ← audit oculta al público
```

## DDL completo

### 1. `countries`

```sql
CREATE TYPE countries_status AS ENUM ('active', 'inactive', 'deprecated');

CREATE TABLE countries (
    countries_id      BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    uuid              UUID NOT NULL UNIQUE DEFAULT gen_random_uuid(),
    code              CHAR(2) NOT NULL UNIQUE,         -- ISO 3166-1 alpha-2
    name              TEXT NOT NULL,
    region            TEXT,                            -- macro grouping: 'LATAM', 'EU', 'NA', 'APAC', 'MEA'
    dial_code         TEXT,                            -- código telefónico internacional, ej. '+58' (VE), '+1' (US/CA), '+598' (UY). NULL si no se setea.
    default_timezone  TEXT NOT NULL,                   -- IANA tz, ej. "America/Caracas"
    holidays_calendar TEXT,                            -- código del calendario en `holidays`
    is_active         BOOLEAN NOT NULL DEFAULT true,
    status            countries_status NOT NULL DEFAULT 'active',
    created_at        TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at        TIMESTAMPTZ NOT NULL DEFAULT now()
);

CREATE INDEX idx_countries_code_active ON countries(code) WHERE is_active;
CREATE INDEX idx_countries_region      ON countries(region) WHERE is_active;
CREATE INDEX idx_countries_status      ON countries(status);
CREATE INDEX idx_countries_active      ON countries(is_active);

CREATE TRIGGER trg_countries_updated_at BEFORE UPDATE ON countries
    FOR EACH ROW EXECUTE FUNCTION set_updated_at();
```

### 2. `currencies`

```sql
CREATE TYPE currencies_status AS ENUM ('active', 'inactive', 'deprecated');

CREATE TABLE currencies (
    currencies_id  BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    uuid           UUID NOT NULL UNIQUE DEFAULT gen_random_uuid(),
    code           VARCHAR(10) NOT NULL UNIQUE,     -- ISO 4217 alpha (USD, EUR, …) o convención cripto (USDT, USDC). VARCHAR(10), no CHAR(3): las cripto exceden 3 caracteres — ver spec 15.
    iso_numeric    SMALLINT UNIQUE,                 -- ISO 4217 numérico (840 USD, 978 EUR, 928 VES). NULL para cripto.
    name           TEXT NOT NULL,
    symbol         TEXT,
    decimals       SMALLINT NOT NULL DEFAULT 4,     -- decimales para presentar
    is_crypto      BOOLEAN NOT NULL DEFAULT false,
    is_active      BOOLEAN NOT NULL DEFAULT true,
    status         currencies_status NOT NULL DEFAULT 'active',
    created_at     TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at     TIMESTAMPTZ NOT NULL DEFAULT now()
);

CREATE INDEX idx_currencies_code_active   ON currencies(code) WHERE is_active;
CREATE INDEX idx_currencies_iso_numeric   ON currencies(iso_numeric) WHERE iso_numeric IS NOT NULL;
CREATE INDEX idx_currencies_status        ON currencies(status);
CREATE INDEX idx_currencies_active        ON currencies(is_active);
CREATE INDEX idx_currencies_is_crypto     ON currencies(is_crypto);

CREATE TRIGGER trg_currencies_updated_at BEFORE UPDATE ON currencies
    FOR EACH ROW EXECUTE FUNCTION set_updated_at();
```

### 3. `providers`

```sql
CREATE TYPE provider_kind AS ENUM ('central_bank', 'commercial_bank', 'exchange_house', 'p2p', 'aggregator');
CREATE TYPE providers_status AS ENUM ('active', 'inactive', 'maintenance', 'deprecated');

CREATE TABLE providers (
    providers_id        BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    uuid                UUID NOT NULL UNIQUE DEFAULT gen_random_uuid(),
    code                TEXT NOT NULL UNIQUE,                   -- ej. "ve_bcv", "ar_bcra"
    name                TEXT NOT NULL,
    description         TEXT,                                   -- texto largo para UI / Swagger
    countries_id        BIGINT NOT NULL REFERENCES countries(countries_id) ON DELETE RESTRICT,
    kind                provider_kind NOT NULL,
    base_currencies_id  BIGINT NOT NULL REFERENCES currencies(currencies_id) ON DELETE RESTRICT,
    base_url            TEXT,
    schedule_cron       TEXT,                                   -- cron de tokio-cron-scheduler
    retry_policy        JSONB NOT NULL DEFAULT '{"max_attempts":3,"base_delay_s":60,"max_delay_s":900,"jitter":true}'::jsonb,
    validity_rule       JSONB,                                  -- ver spec 13-domain-rules.md
    is_active           BOOLEAN NOT NULL DEFAULT true,
    status              providers_status NOT NULL DEFAULT 'active',
    created_at          TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at          TIMESTAMPTZ NOT NULL DEFAULT now()
);

CREATE INDEX idx_providers_code ON providers(code);
CREATE INDEX idx_providers_countries ON providers(countries_id) WHERE is_active;
CREATE INDEX idx_providers_base_currency ON providers(base_currencies_id);
CREATE INDEX idx_providers_kind ON providers(kind);
CREATE INDEX idx_providers_status ON providers(status);
CREATE INDEX idx_providers_active ON providers(is_active);

CREATE TRIGGER trg_providers_updated_at BEFORE UPDATE ON providers
    FOR EACH ROW EXECUTE FUNCTION set_updated_at();
```

### 3b. `provider_currencies` (M:N detalle)

Tabla detalle que registra qué monedas expone cada provider. Reemplaza la lista
hardcoded en `BcvProvider::supported_currencies()` y permite enable/disable por
par sin redeploy.

```sql
CREATE TYPE provider_currencies_status AS ENUM ('active', 'inactive', 'deprecated');

CREATE TABLE provider_currencies (
    provider_currencies_id  BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    uuid                    UUID NOT NULL UNIQUE DEFAULT gen_random_uuid(),
    providers_id            BIGINT NOT NULL REFERENCES providers(providers_id) ON DELETE CASCADE,
    currencies_id           BIGINT NOT NULL REFERENCES currencies(currencies_id) ON DELETE RESTRICT,
    is_active               BOOLEAN NOT NULL DEFAULT true,
    status                  provider_currencies_status NOT NULL DEFAULT 'active',
    created_at              TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at              TIMESTAMPTZ NOT NULL DEFAULT now(),
    UNIQUE (providers_id, currencies_id)
);

CREATE INDEX idx_provider_currencies_provider ON provider_currencies(providers_id) WHERE is_active;
CREATE INDEX idx_provider_currencies_currency ON provider_currencies(currencies_id) WHERE is_active;
CREATE INDEX idx_provider_currencies_status   ON provider_currencies(status);
CREATE INDEX idx_provider_currencies_active   ON provider_currencies(is_active);

CREATE TRIGGER trg_provider_currencies_updated_at BEFORE UPDATE ON provider_currencies
    FOR EACH ROW EXECUTE FUNCTION set_updated_at();
```

### 4. `rates`

```sql
CREATE TYPE rates_status AS ENUM ('active', 'superseded', 'corrected', 'invalid');
CREATE TYPE rates_trade_side AS ENUM ('mid', 'buy', 'sell');

CREATE TABLE rates (
    rates_id            BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    uuid                UUID NOT NULL UNIQUE DEFAULT gen_random_uuid(),
    providers_id        BIGINT NOT NULL REFERENCES providers(providers_id) ON DELETE RESTRICT,
    currencies_id       BIGINT NOT NULL REFERENCES currencies(currencies_id) ON DELETE RESTRICT,
    base_currencies_id  BIGINT NOT NULL REFERENCES currencies(currencies_id) ON DELETE RESTRICT,
    rate                NUMERIC(28, 12) NOT NULL,
    inverted_rate       NUMERIC(28, 12),
    trade_side          rates_trade_side NOT NULL DEFAULT 'mid',  -- 'mid' = tasa única sin lado (bancos centrales). 'buy'/'sell' = bid/ask en fuentes P2P — ver spec 15.
    published_at        TIMESTAMPTZ NOT NULL,
    valid_from          TIMESTAMPTZ NOT NULL,
    valid_until         TIMESTAMPTZ,                            -- NULL = "hasta próxima publicación"
    fetched_at          TIMESTAMPTZ NOT NULL DEFAULT now(),
    source_hash         TEXT,                                   -- detectar "no cambió"
    raw                 JSONB,                                  -- payload original
    contributing_sources JSONB,                                 -- para providers tipo agregador (Dólar Today, Dólar Promedio): lista de fuentes subyacentes. NULL si N/A.
    is_active           BOOLEAN NOT NULL DEFAULT true,
    status              rates_status NOT NULL DEFAULT 'active',
    created_at          TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at          TIMESTAMPTZ NOT NULL DEFAULT now(),
    UNIQUE (providers_id, currencies_id, published_at, trade_side)
);

CREATE INDEX idx_rates_lookup ON rates(providers_id, currencies_id, trade_side, valid_from DESC) WHERE is_active;
CREATE INDEX idx_rates_validity ON rates(valid_from, valid_until) WHERE is_active;
CREATE INDEX idx_rates_history ON rates(providers_id, currencies_id, trade_side, published_at DESC);
CREATE INDEX idx_rates_status ON rates(status);
CREATE INDEX idx_rates_active ON rates(is_active);

CREATE TRIGGER trg_rates_updated_at BEFORE UPDATE ON rates
    FOR EACH ROW EXECUTE FUNCTION set_updated_at();
```

**`contributing_sources` shape** — usado solo por providers tipo agregador (Dólar Today / Monitor Dolar VE). NULL para providers de fuente única como BCV. Ejemplo:

```json
[
  {"source": "binance_p2p",   "weight": 0.4, "rate": "521.12"},
  {"source": "localbitcoins", "weight": 0.3, "rate": "519.80"},
  {"source": "airtm",         "weight": 0.3, "rate": "522.50"}
]
```

El campo `weight` permite reconstruir el ponderado; `rate` snapshotea la cotización que cada fuente aportó al momento del fetch (útil para auditoría posterior).

**`trade_side` — por qué `NOT NULL DEFAULT 'mid'` y no nullable.** En PostgreSQL los `NULL` se consideran **distintos entre sí** dentro de un `UNIQUE`. Si `trade_side` fuera nullable, la constraint `UNIQUE (providers_id, currencies_id, published_at, trade_side)` dejaría de deduplicar a todos los providers de fuente única: se podrían insertar N filas idénticas con `trade_side IS NULL`. Con `NOT NULL DEFAULT 'mid'` las filas de bancos centrales caen solas en `'mid'` y la semántica de deduplicación queda intacta.

`'mid'` significa *tasa única, sin lado* — el caso del BCV y de cualquier banco central, que publica un valor y no un par bid/ask. `'buy'`/`'sell'` sólo aplican a fuentes con libro de órdenes (P2P). Ver [spec 15](15-provider-binance-p2p.md).

### 5. `rate_fetch_attempts`

```sql
CREATE TYPE fetch_status AS ENUM ('success', 'no_change', 'failed', 'retrying');
CREATE TYPE rate_fetch_attempts_status AS ENUM ('active', 'archived');

CREATE TABLE rate_fetch_attempts (
    rate_fetch_attempts_id BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    uuid                   UUID NOT NULL UNIQUE DEFAULT gen_random_uuid(),
    providers_id           BIGINT NOT NULL REFERENCES providers(providers_id) ON DELETE CASCADE,
    started_at             TIMESTAMPTZ NOT NULL DEFAULT now(),
    ended_at               TIMESTAMPTZ,
    fetch_result           fetch_status NOT NULL,                -- distinto de "status" general
    attempt_n              SMALLINT NOT NULL DEFAULT 1,
    error                  TEXT,
    rates_inserted         INT,
    is_active              BOOLEAN NOT NULL DEFAULT true,
    status                 rate_fetch_attempts_status NOT NULL DEFAULT 'active',
    created_at             TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at             TIMESTAMPTZ NOT NULL DEFAULT now()
);

CREATE INDEX idx_attempts_provider ON rate_fetch_attempts(providers_id, started_at DESC);
CREATE INDEX idx_attempts_fetch_result ON rate_fetch_attempts(fetch_result);
CREATE INDEX idx_attempts_status ON rate_fetch_attempts(status);
CREATE INDEX idx_attempts_active ON rate_fetch_attempts(is_active);

CREATE TRIGGER trg_rate_fetch_attempts_updated_at BEFORE UPDATE ON rate_fetch_attempts
    FOR EACH ROW EXECUTE FUNCTION set_updated_at();
```

### 6. `holidays`

```sql
CREATE TYPE holidays_status AS ENUM ('active', 'inactive', 'observed', 'moved');

CREATE TABLE holidays (
    holidays_id   BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    uuid          UUID NOT NULL UNIQUE DEFAULT gen_random_uuid(),
    countries_id  BIGINT NOT NULL REFERENCES countries(countries_id) ON DELETE CASCADE,
    holiday_date  DATE NOT NULL,
    name          TEXT NOT NULL,
    is_active     BOOLEAN NOT NULL DEFAULT true,
    status        holidays_status NOT NULL DEFAULT 'active',
    recurrence_type    holidays_recurrence NOT NULL DEFAULT 'none',
    easter_offset_days SMALLINT,      -- solo con recurrence_type = 'easter_offset'
    recurrence_until   DATE,          -- fin opcional de una regla recurrente
    created_at    TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at    TIMESTAMPTZ NOT NULL DEFAULT now(),
    UNIQUE (countries_id, holiday_date)
);

CREATE INDEX idx_holidays_country_date ON holidays(countries_id, holiday_date) WHERE is_active;
CREATE INDEX idx_holidays_status ON holidays(status);
CREATE INDEX idx_holidays_recurring ON holidays(countries_id) WHERE recurrence_type <> 'none';

CREATE TRIGGER trg_holidays_updated_at BEFORE UPDATE ON holidays
    FOR EACH ROW EXECUTE FUNCTION set_updated_at();
```

**Recurrencia anual** (migración `20261009000000_recurring_holidays.sql`, modelo del ERP):

| `recurrence_type` | Significado |
|---|---|
| `none` | Feriado de una sola fecha (decretos, cierres puntuales). |
| `yearly_fixed` | Mismo día/mes todos los años desde `YEAR(holiday_date)` (Año Nuevo, 5 de Julio…). |
| `easter_offset` | Domingo de Pascua + `easter_offset_days` desde `YEAR(holiday_date)` (Carnaval −48/−47, Jueves/Viernes Santo −3/−2). |

La expansión ocurre en la API (`src/providers/holidays.rs`, Pascua por el algoritmo gregoriano anónimo). Una fila fechada **inactiva** (`is_active = false` o `status` `moved`/`inactive`) cancela la ocurrencia recurrente de esa fecha: un decreto que traslada el feriado de un año agrega esa fila + una activa en la fecha nueva, sin tocar la regla. `GET /v1/{country}/holidays` devuelve una entrada por fecha (si dos reglas coinciden — p. ej. Viernes Santo el 19 de abril de 2030 — se lista una).

### 7. `users`

```sql
CREATE TYPE user_role AS ENUM ('user', 'developer', 'admin');
CREATE TYPE users_status AS ENUM ('active', 'pending_verification', 'suspended', 'banned', 'deleted');

CREATE TABLE users (
    users_id          BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    uuid              UUID NOT NULL UNIQUE DEFAULT gen_random_uuid(),
    email             CITEXT NOT NULL UNIQUE,
    password_hash     TEXT NOT NULL,                            -- argon2id
    role              user_role NOT NULL DEFAULT 'user',
    default_roles_id  BIGINT,                                   -- rol de staff al iniciar sesión; FK (users_id, default_roles_id) → user_roles
    locale            TEXT NOT NULL DEFAULT 'es',
    countries_id      BIGINT REFERENCES countries(countries_id) ON DELETE SET NULL,
    email_verified_at TIMESTAMPTZ,
    last_login_at     TIMESTAMPTZ,
    is_active         BOOLEAN NOT NULL DEFAULT true,
    status            users_status NOT NULL DEFAULT 'pending_verification',
    created_at        TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at        TIMESTAMPTZ NOT NULL DEFAULT now()
);

CREATE INDEX idx_users_email ON users(email) WHERE is_active;
CREATE INDEX idx_users_role ON users(role);
CREATE INDEX idx_users_country ON users(countries_id);
CREATE INDEX idx_users_status ON users(status);
CREATE INDEX idx_users_active ON users(is_active);
CREATE INDEX idx_users_last_login ON users(last_login_at DESC);

CREATE TRIGGER trg_users_updated_at BEFORE UPDATE ON users
    FOR EACH ROW EXECUTE FUNCTION set_updated_at();
```

### 8. `plans`

```sql
CREATE TYPE plans_status AS ENUM ('active', 'inactive', 'deprecated');

CREATE TABLE plans (
    plans_id      BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    uuid          UUID NOT NULL UNIQUE DEFAULT gen_random_uuid(),
    code          TEXT NOT NULL UNIQUE,                          -- 'free', 'pro', 'developer', 'enterprise'
    name          TEXT NOT NULL,
    daily_quota   INT,                                           -- NULL = ilimitado
    monthly_quota INT,
    price_usd     NUMERIC(10, 2),
    features      JSONB NOT NULL DEFAULT '{}'::jsonb,
    is_active     BOOLEAN NOT NULL DEFAULT true,
    status        plans_status NOT NULL DEFAULT 'active',
    created_at    TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at    TIMESTAMPTZ NOT NULL DEFAULT now()
);

CREATE INDEX idx_plans_code ON plans(code) WHERE is_active;
CREATE INDEX idx_plans_status ON plans(status);
CREATE INDEX idx_plans_active ON plans(is_active);

CREATE TRIGGER trg_plans_updated_at BEFORE UPDATE ON plans
    FOR EACH ROW EXECUTE FUNCTION set_updated_at();
```

### 9. `subscriptions`

```sql
CREATE TYPE subscriptions_status AS ENUM ('active', 'past_due', 'canceled', 'trialing', 'paused');

CREATE TABLE subscriptions (
    subscriptions_id     BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    uuid                 UUID NOT NULL UNIQUE DEFAULT gen_random_uuid(),
    users_id             BIGINT NOT NULL REFERENCES users(users_id) ON DELETE CASCADE,
    plans_id             BIGINT NOT NULL REFERENCES plans(plans_id) ON DELETE RESTRICT,
    started_at           TIMESTAMPTZ NOT NULL,
    ends_at              TIMESTAMPTZ,
    payment_provider     TEXT,                                   -- 'stripe', 'mercadopago', 'binance_pay'
    payment_provider_ref TEXT,                                   -- subscription id en el provider
    is_active            BOOLEAN NOT NULL DEFAULT true,
    status               subscriptions_status NOT NULL DEFAULT 'active',
    created_at           TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at           TIMESTAMPTZ NOT NULL DEFAULT now()
);

CREATE INDEX idx_subs_user_status ON subscriptions(users_id, status) WHERE is_active;
CREATE INDEX idx_subs_plan ON subscriptions(plans_id);
CREATE INDEX idx_subs_status ON subscriptions(status);
CREATE INDEX idx_subs_active ON subscriptions(is_active);
CREATE INDEX idx_subs_ends_at ON subscriptions(ends_at) WHERE ends_at IS NOT NULL;

CREATE TRIGGER trg_subscriptions_updated_at BEFORE UPDATE ON subscriptions
    FOR EACH ROW EXECUTE FUNCTION set_updated_at();
```

### 10. `api_keys`

```sql
CREATE TYPE api_keys_status AS ENUM ('active', 'revoked', 'expired', 'suspended');

CREATE TABLE api_keys (
    api_keys_id         BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    uuid                UUID NOT NULL UNIQUE DEFAULT gen_random_uuid(),
    users_id            BIGINT NOT NULL REFERENCES users(users_id) ON DELETE CASCADE,
    prefix              CHAR(8) NOT NULL UNIQUE,                -- visible en UI
    key_hash            TEXT NOT NULL,                          -- SHA-256 del secret
    name                TEXT NOT NULL,
    scopes              TEXT[] NOT NULL DEFAULT '{read}',
    allowed_providers   TEXT[],                                 -- NULL = todos del scope geográfico
    allowed_countries   TEXT[],                                 -- NULL = todos del plan
    expires_at          TIMESTAMPTZ,
    revoked_at          TIMESTAMPTZ,
    last_used_at        TIMESTAMPTZ,
    is_active           BOOLEAN NOT NULL DEFAULT true,
    status              api_keys_status NOT NULL DEFAULT 'active',
    created_at          TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at          TIMESTAMPTZ NOT NULL DEFAULT now()
);

CREATE INDEX idx_api_keys_prefix ON api_keys(prefix) WHERE is_active AND status = 'active';
CREATE INDEX idx_api_keys_user ON api_keys(users_id);
CREATE INDEX idx_api_keys_status ON api_keys(status);
CREATE INDEX idx_api_keys_active ON api_keys(is_active);
CREATE INDEX idx_api_keys_expires_at ON api_keys(expires_at) WHERE expires_at IS NOT NULL;
CREATE INDEX idx_api_keys_last_used ON api_keys(last_used_at DESC);

CREATE TRIGGER trg_api_keys_updated_at BEFORE UPDATE ON api_keys
    FOR EACH ROW EXECUTE FUNCTION set_updated_at();
```

### 11. `usage_counters`

```sql
CREATE TYPE usage_counters_status AS ENUM ('active', 'archived');

CREATE TABLE usage_counters (
    usage_counters_id BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    uuid              UUID NOT NULL UNIQUE DEFAULT gen_random_uuid(),
    api_keys_id       BIGINT NOT NULL REFERENCES api_keys(api_keys_id) ON DELETE CASCADE,
    period_bucket     TEXT NOT NULL,                            -- 'd:20260502' o 'm:202605'
    count             BIGINT NOT NULL DEFAULT 0,
    is_active         BOOLEAN NOT NULL DEFAULT true,
    status            usage_counters_status NOT NULL DEFAULT 'active',
    created_at        TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at        TIMESTAMPTZ NOT NULL DEFAULT now(),
    UNIQUE (api_keys_id, period_bucket)
);

CREATE INDEX idx_usage_counters_lookup ON usage_counters(api_keys_id, period_bucket);
CREATE INDEX idx_usage_counters_status ON usage_counters(status);

CREATE TRIGGER trg_usage_counters_updated_at BEFORE UPDATE ON usage_counters
    FOR EACH ROW EXECUTE FUNCTION set_updated_at();
```

### 12. `developer_licenses`

```sql
CREATE TYPE license_type AS ENUM ('developer', 'reseller', 'agency');
CREATE TYPE developer_licenses_status AS ENUM ('active', 'suspended', 'expired', 'revoked');

CREATE TABLE developer_licenses (
    developer_licenses_id BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    uuid                  UUID NOT NULL UNIQUE DEFAULT gen_random_uuid(),
    users_id              BIGINT NOT NULL REFERENCES users(users_id) ON DELETE CASCADE,
    license_type          license_type NOT NULL DEFAULT 'developer',
    country_scope         TEXT[] NOT NULL,                       -- ['VE','CO','MX']
    max_subkeys           INT NOT NULL DEFAULT 50,
    is_active             BOOLEAN NOT NULL DEFAULT true,
    status                developer_licenses_status NOT NULL DEFAULT 'active',
    created_at            TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at            TIMESTAMPTZ NOT NULL DEFAULT now()
);

CREATE INDEX idx_dev_licenses_user ON developer_licenses(users_id) WHERE is_active;
CREATE INDEX idx_dev_licenses_type ON developer_licenses(license_type);
CREATE INDEX idx_dev_licenses_status ON developer_licenses(status);
CREATE INDEX idx_dev_licenses_active ON developer_licenses(is_active);

CREATE TRIGGER trg_developer_licenses_updated_at BEFORE UPDATE ON developer_licenses
    FOR EACH ROW EXECUTE FUNCTION set_updated_at();
```

### 13. `licensed_keys`

```sql
CREATE TYPE licensed_keys_status AS ENUM ('active', 'revoked');

CREATE TABLE licensed_keys (
    licensed_keys_id      BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    uuid                  UUID NOT NULL UNIQUE DEFAULT gen_random_uuid(),
    developer_licenses_id BIGINT NOT NULL REFERENCES developer_licenses(developer_licenses_id) ON DELETE CASCADE,
    child_users_id        BIGINT REFERENCES users(users_id) ON DELETE SET NULL,
    api_keys_id           BIGINT NOT NULL REFERENCES api_keys(api_keys_id) ON DELETE CASCADE,
    client_label          TEXT,                                  -- "Cliente X — store demo"
    is_active             BOOLEAN NOT NULL DEFAULT true,
    status                licensed_keys_status NOT NULL DEFAULT 'active',
    created_at            TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at            TIMESTAMPTZ NOT NULL DEFAULT now()
);

CREATE INDEX idx_licensed_keys_license ON licensed_keys(developer_licenses_id) WHERE is_active;
CREATE INDEX idx_licensed_keys_api_key ON licensed_keys(api_keys_id);
CREATE INDEX idx_licensed_keys_child_user ON licensed_keys(child_users_id);
CREATE INDEX idx_licensed_keys_status ON licensed_keys(status);
CREATE INDEX idx_licensed_keys_active ON licensed_keys(is_active);

CREATE TRIGGER trg_licensed_keys_updated_at BEFORE UPDATE ON licensed_keys
    FOR EACH ROW EXECUTE FUNCTION set_updated_at();
```

### 14. `plugin_keys`

```sql
CREATE TYPE plugin_kind AS ENUM ('shopify', 'prestashop', 'woocommerce', 'wordpress');
CREATE TYPE plugin_keys_status AS ENUM ('active', 'revoked', 'suspended');

CREATE TABLE plugin_keys (
    plugin_keys_id    BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    uuid              UUID NOT NULL UNIQUE DEFAULT gen_random_uuid(),
    plugin            plugin_kind NOT NULL,
    purchase_token    TEXT NOT NULL UNIQUE,                     -- token del marketplace
    shop_domain       TEXT NOT NULL,
    api_keys_id       BIGINT NOT NULL REFERENCES api_keys(api_keys_id) ON DELETE CASCADE,
    allowed_endpoints TEXT[] NOT NULL DEFAULT '{rate_current}',
    revoked_at        TIMESTAMPTZ,
    is_active         BOOLEAN NOT NULL DEFAULT true,
    status            plugin_keys_status NOT NULL DEFAULT 'active',
    created_at        TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at        TIMESTAMPTZ NOT NULL DEFAULT now()
);

CREATE INDEX idx_plugin_keys_token ON plugin_keys(purchase_token) WHERE is_active AND status = 'active';
CREATE INDEX idx_plugin_keys_plugin ON plugin_keys(plugin);
CREATE INDEX idx_plugin_keys_shop ON plugin_keys(shop_domain);
CREATE INDEX idx_plugin_keys_api_key ON plugin_keys(api_keys_id);
CREATE INDEX idx_plugin_keys_status ON plugin_keys(status);
CREATE INDEX idx_plugin_keys_active ON plugin_keys(is_active);

CREATE TRIGGER trg_plugin_keys_updated_at BEFORE UPDATE ON plugin_keys
    FOR EACH ROW EXECUTE FUNCTION set_updated_at();
```

### 15. `webhooks`

```sql
CREATE TYPE webhooks_status AS ENUM ('active', 'paused', 'disabled');

CREATE TABLE webhooks (
    webhooks_id    BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    uuid           UUID NOT NULL UNIQUE DEFAULT gen_random_uuid(),
    users_id       BIGINT NOT NULL REFERENCES users(users_id) ON DELETE CASCADE,
    url            TEXT NOT NULL,
    secret         TEXT NOT NULL,                               -- 32 bytes random b64
    event_filters  JSONB NOT NULL DEFAULT '{}'::jsonb,          -- {events:[...], providers:[...]}
    is_active      BOOLEAN NOT NULL DEFAULT true,
    status         webhooks_status NOT NULL DEFAULT 'active',
    created_at     TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at     TIMESTAMPTZ NOT NULL DEFAULT now()
);

CREATE INDEX idx_webhooks_user ON webhooks(users_id) WHERE is_active;
CREATE INDEX idx_webhooks_status ON webhooks(status);
CREATE INDEX idx_webhooks_active ON webhooks(is_active);

CREATE TRIGGER trg_webhooks_updated_at BEFORE UPDATE ON webhooks
    FOR EACH ROW EXECUTE FUNCTION set_updated_at();
```

### 16. `webhook_deliveries`

```sql
CREATE TYPE delivery_result AS ENUM ('pending', 'success', 'failed', 'dead_letter');
CREATE TYPE webhook_deliveries_status AS ENUM ('active', 'archived');

CREATE TABLE webhook_deliveries (
    webhook_deliveries_id BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    uuid                  UUID NOT NULL UNIQUE DEFAULT gen_random_uuid(),
    webhooks_id           BIGINT NOT NULL REFERENCES webhooks(webhooks_id) ON DELETE CASCADE,
    event_type            TEXT NOT NULL,
    payload               JSONB NOT NULL,
    delivery_result       delivery_result NOT NULL DEFAULT 'pending',
    attempts              SMALLINT NOT NULL DEFAULT 0,
    last_attempt_at       TIMESTAMPTZ,
    next_attempt_at       TIMESTAMPTZ,
    response_code         SMALLINT,
    response_body         TEXT,
    is_active             BOOLEAN NOT NULL DEFAULT true,
    status                webhook_deliveries_status NOT NULL DEFAULT 'active',
    created_at            TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at            TIMESTAMPTZ NOT NULL DEFAULT now()
);

CREATE INDEX idx_deliveries_pending ON webhook_deliveries(next_attempt_at)
    WHERE delivery_result IN ('pending', 'failed') AND is_active;
CREATE INDEX idx_deliveries_webhook ON webhook_deliveries(webhooks_id, created_at DESC);
CREATE INDEX idx_deliveries_event_type ON webhook_deliveries(event_type);
CREATE INDEX idx_deliveries_result ON webhook_deliveries(delivery_result);
CREATE INDEX idx_deliveries_status ON webhook_deliveries(status);

CREATE TRIGGER trg_webhook_deliveries_updated_at BEFORE UPDATE ON webhook_deliveries
    FOR EACH ROW EXECUTE FUNCTION set_updated_at();
```

### 17. `alert_rules`

```sql
CREATE TYPE alert_rules_status AS ENUM ('active', 'paused', 'disabled');

CREATE TABLE alert_rules (
    alert_rules_id BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    uuid           UUID NOT NULL UNIQUE DEFAULT gen_random_uuid(),
    users_id       BIGINT NOT NULL REFERENCES users(users_id) ON DELETE CASCADE,
    providers_id   BIGINT NOT NULL REFERENCES providers(providers_id) ON DELETE CASCADE,
    currencies_id  BIGINT NOT NULL REFERENCES currencies(currencies_id) ON DELETE CASCADE,
    condition      JSONB NOT NULL,                              -- {"type":"abs_change_pct","value":5}
    is_active      BOOLEAN NOT NULL DEFAULT true,
    status         alert_rules_status NOT NULL DEFAULT 'active',
    created_at     TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at     TIMESTAMPTZ NOT NULL DEFAULT now()
);

CREATE INDEX idx_alert_rules_lookup ON alert_rules(providers_id, currencies_id) WHERE is_active AND status = 'active';
CREATE INDEX idx_alert_rules_user ON alert_rules(users_id);
CREATE INDEX idx_alert_rules_status ON alert_rules(status);
CREATE INDEX idx_alert_rules_active ON alert_rules(is_active);

CREATE TRIGGER trg_alert_rules_updated_at BEFORE UPDATE ON alert_rules
    FOR EACH ROW EXECUTE FUNCTION set_updated_at();
```

### 18. `bulk_imports`

```sql
CREATE TYPE import_format AS ENUM ('csv', 'tsv', 'psv', 'txt');
CREATE TYPE import_progress AS ENUM ('pending', 'processing', 'completed', 'failed', 'partial');
CREATE TYPE bulk_imports_status AS ENUM ('active', 'archived');

CREATE TABLE bulk_imports (
    bulk_imports_id  BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    uuid             UUID NOT NULL UNIQUE DEFAULT gen_random_uuid(),
    providers_id     BIGINT NOT NULL REFERENCES providers(providers_id) ON DELETE RESTRICT,
    users_id         BIGINT NOT NULL REFERENCES users(users_id) ON DELETE RESTRICT,
    filename         TEXT NOT NULL,
    format           import_format NOT NULL,
    progress         import_progress NOT NULL DEFAULT 'pending',
    rows_total       INT,
    rows_ok          INT NOT NULL DEFAULT 0,
    rows_err         INT NOT NULL DEFAULT 0,
    error_log        JSONB,
    started_at       TIMESTAMPTZ,
    ended_at         TIMESTAMPTZ,
    is_active        BOOLEAN NOT NULL DEFAULT true,
    status           bulk_imports_status NOT NULL DEFAULT 'active',
    created_at       TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at       TIMESTAMPTZ NOT NULL DEFAULT now()
);

CREATE INDEX idx_bulk_imports_provider ON bulk_imports(providers_id, created_at DESC);
CREATE INDEX idx_bulk_imports_user ON bulk_imports(users_id);
CREATE INDEX idx_bulk_imports_progress ON bulk_imports(progress);
CREATE INDEX idx_bulk_imports_status ON bulk_imports(status);
CREATE INDEX idx_bulk_imports_active ON bulk_imports(is_active);

CREATE TRIGGER trg_bulk_imports_updated_at BEFORE UPDATE ON bulk_imports
    FOR EACH ROW EXECUTE FUNCTION set_updated_at();
```

## Notas operativas

### Diferencia `is_active` vs `status`

- `is_active`: **soft-disable rápido**, ortogonal al workflow. Útil para "ocultar temporalmente sin perder estado". Default queries públicos: `WHERE is_active = true`.
- `status`: **estado del workflow** específico de la entidad. Una `subscription` puede ser `is_active=true, status='past_due'` (existe activa pero falló el cobro reciente).

Ambos campos se filtran combinados en queries hot-path: `WHERE is_active AND status = 'active'`.

### API responses

Exponer **siempre** el `uuid`, **nunca** el `{tabla}_id` numérico. Permite:
- Migrar datos entre entornos sin re-mapear IDs.
- Ocultar señales de negocio (volumen, ritmo de creación).
- Bloquear enumeration attacks.

```json
// ✓ correcto
{ "id": "01J5XQA6...", "rate": "36.4250", ... }

// ✗ MAL — expone interno
{ "id": 12345, "rate": "36.4250", ... }
```

### Resolver UUID → ID interno

Endpoints que reciben UUID en el path:
```rust
let providers_id: i64 = sqlx::query_scalar!(
    "SELECT providers_id FROM providers WHERE uuid = $1 AND is_active",
    uuid
).fetch_one(pool).await?;
```

Cachear lookup (`Redis: uuid:provider:{uuid} -> {providers_id}`, TTL 1h) si es hot-path.

### Resolver `code` → ID interno

Para endpoints REST públicos `/v1/{country}/{provider}/{currency}` que vienen con códigos:
```rust
let countries_id: i64 = countries_repo::find_id_by_code(pool, &country_code).await?;
```

Cachear con TTL largo (1 día) en Redis — los códigos cambian raramente.

## Migrations layout

```
migrations/
├── 20260101000001_setup_extensions_and_triggers.sql
├── 20260101000002_create_catalogs.sql       # countries, currencies
├── 20260101000003_create_providers.sql
├── 20260101000004_create_rates.sql          # rates, rate_fetch_attempts, holidays
├── 20260101000005_create_users_auth.sql     # users, plans, subscriptions, api_keys, usage_counters
├── 20260101000006_create_developer_license.sql
├── 20260101000007_create_plugins.sql
├── 20260101000008_create_webhooks.sql       # webhooks, webhook_deliveries, alert_rules
└── 20260101000009_create_bulk_imports.sql
```

## Tipos especiales en sqlx

| PostgreSQL | Rust |
|---|---|
| `BIGINT IDENTITY` | `i64` |
| `UUID` | `uuid::Uuid` |
| `NUMERIC(28,12)` | `rust_decimal::Decimal` |
| `TIMESTAMPTZ` | `chrono::DateTime<Utc>` |
| `JSONB` | `serde_json::Value` o `sqlx::types::Json<T>` |
| `TEXT[]` | `Vec<String>` |
| `ENUM` | derive `sqlx::Type` con `#[sqlx(type_name = "...", rename_all = "snake_case")]` |
| `CITEXT` | `String` (sqlx no tiene wrapper, comparación case-insensitive la hace PG) |

## Referencias

- Convención completa: [`decisions/0006-table-convention.md`](../decisions/0006-table-convention.md).
- Decimal precision: [`decisions/0002-decimal-precision.md`](../decisions/0002-decimal-precision.md).
- ORM patterns: [`03-orm.md`](03-orm.md).
- Playbook para migraciones: [`../playbooks/new-migration.md`](../playbooks/new-migration.md).
