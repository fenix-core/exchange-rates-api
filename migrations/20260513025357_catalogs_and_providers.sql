-- Catalogs (countries, currencies) and the providers configuration table.
-- All tables follow ADR 0006 (id + uuid + is_active + status + timestamps + trigger).
-- DDL mirrors spec 02-database (sections 1, 2, 3).



-- =====================================================================
-- countries
-- =====================================================================

CREATE TYPE countries_status AS ENUM ('active', 'inactive', 'deprecated');

CREATE TABLE countries (
    countries_id      BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    uuid              UUID NOT NULL UNIQUE DEFAULT gen_random_uuid(),
    iso2              CHAR(2) NOT NULL UNIQUE,
    name              TEXT NOT NULL,
    default_timezone  TEXT NOT NULL,             -- IANA tz, e.g. "America/Caracas"
    holidays_calendar TEXT,                      -- calendar code referenced by `holidays`
    is_active         BOOLEAN NOT NULL DEFAULT true,
    status            countries_status NOT NULL DEFAULT 'active',
    created_at        TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at        TIMESTAMPTZ NOT NULL DEFAULT now()
);

CREATE INDEX idx_countries_iso2_active ON countries(iso2) WHERE is_active;
CREATE INDEX idx_countries_status      ON countries(status);
CREATE INDEX idx_countries_active      ON countries(is_active);

CREATE TRIGGER trg_countries_updated_at BEFORE UPDATE ON countries
    FOR EACH ROW EXECUTE FUNCTION set_updated_at();



-- =====================================================================
-- currencies
-- =====================================================================

CREATE TYPE currencies_status AS ENUM ('active', 'inactive', 'deprecated');

CREATE TABLE currencies (
    currencies_id  BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    uuid           UUID NOT NULL UNIQUE DEFAULT gen_random_uuid(),
    code           CHAR(3) NOT NULL UNIQUE,         -- ISO 4217 or crypto convention
    name           TEXT NOT NULL,
    symbol         TEXT,
    decimals       SMALLINT NOT NULL DEFAULT 4,     -- presentation decimals
    is_crypto      BOOLEAN NOT NULL DEFAULT false,
    is_active      BOOLEAN NOT NULL DEFAULT true,
    status         currencies_status NOT NULL DEFAULT 'active',
    created_at     TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at     TIMESTAMPTZ NOT NULL DEFAULT now()
);

CREATE INDEX idx_currencies_code_active ON currencies(code) WHERE is_active;
CREATE INDEX idx_currencies_status      ON currencies(status);
CREATE INDEX idx_currencies_active      ON currencies(is_active);
CREATE INDEX idx_currencies_is_crypto   ON currencies(is_crypto);

CREATE TRIGGER trg_currencies_updated_at BEFORE UPDATE ON currencies
    FOR EACH ROW EXECUTE FUNCTION set_updated_at();



-- =====================================================================
-- providers
-- =====================================================================
-- `retry_policy` JSONB shape (see spec 06-providers / 07-scheduler):
--   { "max_attempts": int, "base_delay_s": int, "max_delay_s": int, "jitter": bool }
--
-- `validity_rule` JSONB shape (see spec 13-domain-rules — declarative engine):
--   { "type": "publish_for_next_business_day",
--     "timezone": "America/Caracas",
--     "publish_windows": [ ... ],
--     "holidays_calendar": "VE" }

CREATE TYPE provider_kind    AS ENUM ('central_bank', 'commercial_bank', 'exchange_house', 'p2p', 'aggregator');
CREATE TYPE providers_status AS ENUM ('active', 'inactive', 'maintenance', 'deprecated');

CREATE TABLE providers (
    providers_id        BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    uuid                UUID NOT NULL UNIQUE DEFAULT gen_random_uuid(),
    code                TEXT NOT NULL UNIQUE,                   -- e.g. "ve_bcv", "ar_bcra"
    name                TEXT NOT NULL,
    countries_id        BIGINT NOT NULL REFERENCES countries(countries_id) ON DELETE RESTRICT,
    kind                provider_kind NOT NULL,
    base_currencies_id  BIGINT NOT NULL REFERENCES currencies(currencies_id) ON DELETE RESTRICT,
    base_url            TEXT,
    schedule_cron       TEXT,                                   -- cron expression for tokio-cron-scheduler
    retry_policy        JSONB NOT NULL DEFAULT '{"max_attempts":3,"base_delay_s":60,"max_delay_s":900,"jitter":true}'::jsonb,
    validity_rule       JSONB,
    is_active           BOOLEAN NOT NULL DEFAULT true,
    status              providers_status NOT NULL DEFAULT 'active',
    created_at          TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at          TIMESTAMPTZ NOT NULL DEFAULT now()
);

CREATE INDEX idx_providers_code          ON providers(code);
CREATE INDEX idx_providers_countries     ON providers(countries_id) WHERE is_active;
CREATE INDEX idx_providers_base_currency ON providers(base_currencies_id);
CREATE INDEX idx_providers_kind          ON providers(kind);
CREATE INDEX idx_providers_status        ON providers(status);
CREATE INDEX idx_providers_active        ON providers(is_active);

CREATE TRIGGER trg_providers_updated_at BEFORE UPDATE ON providers
    FOR EACH ROW EXECUTE FUNCTION set_updated_at();
