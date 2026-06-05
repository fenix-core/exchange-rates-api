-- Historical `rates`, fetch audit trail and per-country holiday calendars.
-- All tables follow ADR 0006 (id + uuid + is_active + status + timestamps + trigger).
-- DDL mirrors spec 02-database (sections 4, 5, 6).

-- Ensure objects are created in `app` schema regardless of the role's default search_path.
SET search_path TO app, public;



-- =====================================================================
-- rates
-- =====================================================================
-- One row per (provider, quote currency, published_at). `rate` is always
-- expressed as base_currency → currency (e.g. USD → VES for BCV).
-- `inverted_rate` is the precomputed reciprocal for fast lookups.
-- NUMERIC(28, 12) per ADR 0002 — never f64 for money.
--
-- `contributing_sources` JSONB shape for aggregator providers (Dólar Today /
-- Monitor Dolar VE style). NULL for single-source providers like BCV.
-- Example:
--   [
--     {"source": "binance_p2p",  "weight": 0.4, "rate": "521.12"},
--     {"source": "localbitcoins","weight": 0.3, "rate": "519.80"},
--     {"source": "airtm",        "weight": 0.3, "rate": "522.50"}
--   ]

CREATE TYPE rates_status AS ENUM ('active', 'superseded', 'corrected', 'invalid');

CREATE TABLE rates (
    rates_id            BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    uuid                UUID NOT NULL UNIQUE DEFAULT gen_random_uuid(),
    providers_id        BIGINT NOT NULL REFERENCES providers(providers_id) ON DELETE RESTRICT,
    currencies_id       BIGINT NOT NULL REFERENCES currencies(currencies_id) ON DELETE RESTRICT,
    base_currencies_id  BIGINT NOT NULL REFERENCES currencies(currencies_id) ON DELETE RESTRICT,
    rate                NUMERIC(28, 12) NOT NULL,
    inverted_rate       NUMERIC(28, 12),
    published_at        TIMESTAMPTZ NOT NULL,
    valid_from          TIMESTAMPTZ NOT NULL,
    valid_until         TIMESTAMPTZ,                            -- NULL = "until next publication"
    fetched_at          TIMESTAMPTZ NOT NULL DEFAULT now(),
    source_hash         TEXT,                                   -- detect "no change"
    raw                 JSONB,                                  -- original payload
    contributing_sources JSONB,                                 -- for aggregator providers (e.g. Dólar Today): list of underlying sources used to compute this rate. NULL when N/A.
    is_active           BOOLEAN NOT NULL DEFAULT true,
    status              rates_status NOT NULL DEFAULT 'active',
    created_at          TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at          TIMESTAMPTZ NOT NULL DEFAULT now(),
    UNIQUE (providers_id, currencies_id, published_at)
);

CREATE INDEX idx_rates_lookup   ON rates(providers_id, currencies_id, valid_from DESC) WHERE is_active;
CREATE INDEX idx_rates_validity ON rates(valid_from, valid_until) WHERE is_active;
CREATE INDEX idx_rates_history  ON rates(providers_id, currencies_id, published_at DESC);
CREATE INDEX idx_rates_status   ON rates(status);
CREATE INDEX idx_rates_active   ON rates(is_active);

CREATE TRIGGER trg_rates_updated_at BEFORE UPDATE ON rates
    FOR EACH ROW EXECUTE FUNCTION set_updated_at();



-- =====================================================================
-- rate_fetch_attempts
-- =====================================================================
-- Audit row per scheduler run. `fetch_result` is the per-attempt outcome
-- (orthogonal to the generic `status` column required by ADR 0006).

CREATE TYPE fetch_status               AS ENUM ('success', 'no_change', 'failed', 'retrying');
CREATE TYPE rate_fetch_attempts_status AS ENUM ('active', 'archived');

CREATE TABLE rate_fetch_attempts (
    rate_fetch_attempts_id BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    uuid                   UUID NOT NULL UNIQUE DEFAULT gen_random_uuid(),
    providers_id           BIGINT NOT NULL REFERENCES providers(providers_id) ON DELETE CASCADE,
    started_at             TIMESTAMPTZ NOT NULL DEFAULT now(),
    ended_at               TIMESTAMPTZ,
    fetch_result           fetch_status NOT NULL,
    attempt_n              SMALLINT NOT NULL DEFAULT 1,
    error                  TEXT,
    rates_inserted         INT,
    is_active              BOOLEAN NOT NULL DEFAULT true,
    status                 rate_fetch_attempts_status NOT NULL DEFAULT 'active',
    created_at             TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at             TIMESTAMPTZ NOT NULL DEFAULT now()
);

CREATE INDEX idx_attempts_provider     ON rate_fetch_attempts(providers_id, started_at DESC);
CREATE INDEX idx_attempts_fetch_result ON rate_fetch_attempts(fetch_result);
CREATE INDEX idx_attempts_status       ON rate_fetch_attempts(status);
CREATE INDEX idx_attempts_active       ON rate_fetch_attempts(is_active);

CREATE TRIGGER trg_rate_fetch_attempts_updated_at BEFORE UPDATE ON rate_fetch_attempts
    FOR EACH ROW EXECUTE FUNCTION set_updated_at();



-- =====================================================================
-- holidays
-- =====================================================================
-- Per-country holiday dates consumed by the validity_rule engine
-- (spec 13-domain-rules) to skip publications on non-business days.

CREATE TYPE holidays_status AS ENUM ('active', 'inactive', 'observed', 'moved');

CREATE TABLE holidays (
    holidays_id   BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    uuid          UUID NOT NULL UNIQUE DEFAULT gen_random_uuid(),
    countries_id  BIGINT NOT NULL REFERENCES countries(countries_id) ON DELETE CASCADE,
    holiday_date  DATE NOT NULL,
    name          TEXT NOT NULL,
    is_active     BOOLEAN NOT NULL DEFAULT true,
    status        holidays_status NOT NULL DEFAULT 'active',
    created_at    TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at    TIMESTAMPTZ NOT NULL DEFAULT now(),
    UNIQUE (countries_id, holiday_date)
);

CREATE INDEX idx_holidays_country_date ON holidays(countries_id, holiday_date) WHERE is_active;
CREATE INDEX idx_holidays_status       ON holidays(status);
CREATE INDEX idx_holidays_active       ON holidays(is_active);

CREATE TRIGGER trg_holidays_updated_at BEFORE UPDATE ON holidays
    FOR EACH ROW EXECUTE FUNCTION set_updated_at();



-- =====================================================================
-- Grants for exchange_rates_public (read-only on public-facing tables)
-- =====================================================================
-- `rates` and `holidays` are public-facing (consumed by API endpoints).
-- `rate_fetch_attempts` is internal audit — NOT granted to public.
-- exchange_rates_readonly already auto-grants via DEFAULT PRIVILEGES in initial.sql.

GRANT SELECT ON rates    TO exchange_rates_public;
GRANT SELECT ON holidays TO exchange_rates_public;
