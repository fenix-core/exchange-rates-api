-- Plans, quotas and usage — Fase 4 (spec 02 §8 and §11, roadmap "Sistema
-- de límites configurable"). Still no billing: the only plan is Free.
--
-- Effective limits of a request made with an API key:
--   * user level  = users.{daily,monthly}_quota_override, else the user's
--                   plan quota (users.plans_id, else the default plan).
--                   Counted across ALL the user's keys, so extra keys do
--                   not multiply the quota. Unlimited while the trial runs
--                   (users.trial_ends_at in the future).
--   * key level   = api_keys.{daily,monthly}_quota when set (an owner or an
--                   admin capping one integration), counted per key.
-- NULL quota = unlimited. Hot counters live in the cache (Redis INCR per
-- UTC day / month bucket); `usage_counters` keeps the per-key history,
-- flushed in batches.

SET search_path TO app, public;



-- =====================================================================
-- plans
-- =====================================================================

CREATE TYPE plans_status AS ENUM ('active', 'inactive', 'deprecated');

CREATE TABLE plans (
    plans_id      BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    uuid          UUID NOT NULL UNIQUE DEFAULT gen_random_uuid(),
    code          TEXT NOT NULL UNIQUE,
    name          TEXT NOT NULL,
    daily_quota   INT CHECK (daily_quota >= 0),
    monthly_quota INT CHECK (monthly_quota >= 0),
    trial_days    INT NOT NULL DEFAULT 0 CHECK (trial_days >= 0),
    is_default    BOOLEAN NOT NULL DEFAULT false,
    price_usd     NUMERIC(10, 2),
    features      JSONB NOT NULL DEFAULT '{}'::jsonb,
    is_active     BOOLEAN NOT NULL DEFAULT true,
    status        plans_status NOT NULL DEFAULT 'active',
    created_at    TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at    TIMESTAMPTZ NOT NULL DEFAULT now()
);

-- At most one default plan (the one new users get).
CREATE UNIQUE INDEX idx_plans_single_default ON plans(is_default) WHERE is_default;
CREATE INDEX idx_plans_status ON plans(status);
CREATE INDEX idx_plans_active ON plans(is_active);

CREATE TRIGGER trg_plans_updated_at BEFORE UPDATE ON plans
    FOR EACH ROW EXECUTE FUNCTION set_updated_at();

INSERT INTO plans (code, name, daily_quota, monthly_quota, trial_days, is_default, price_usd)
VALUES ('free', 'Free', 100, 1000, 14, true, 0);



-- =====================================================================
-- Per-user and per-key limits
-- =====================================================================

ALTER TABLE users
    ADD COLUMN plans_id               BIGINT REFERENCES plans(plans_id) ON DELETE SET NULL,
    ADD COLUMN trial_ends_at          TIMESTAMPTZ,
    ADD COLUMN daily_quota_override   INT CHECK (daily_quota_override >= 0),
    ADD COLUMN monthly_quota_override INT CHECK (monthly_quota_override >= 0);

CREATE INDEX idx_users_plan ON users(plans_id);

UPDATE users
SET plans_id = (SELECT plans_id FROM plans WHERE is_default)
WHERE plans_id IS NULL;

ALTER TABLE api_keys
    ADD COLUMN daily_quota   INT CHECK (daily_quota >= 0),
    ADD COLUMN monthly_quota INT CHECK (monthly_quota >= 0);



-- =====================================================================
-- usage_counters — per key and period bucket ('d:20261009', 'm:202610')
-- =====================================================================

CREATE TYPE usage_counters_status AS ENUM ('active', 'archived');

CREATE TABLE usage_counters (
    usage_counters_id BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    uuid              UUID NOT NULL UNIQUE DEFAULT gen_random_uuid(),
    api_keys_id       BIGINT NOT NULL REFERENCES api_keys(api_keys_id) ON DELETE CASCADE,
    period_bucket     TEXT NOT NULL,
    count             BIGINT NOT NULL DEFAULT 0,
    is_active         BOOLEAN NOT NULL DEFAULT true,
    status            usage_counters_status NOT NULL DEFAULT 'active',
    created_at        TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at        TIMESTAMPTZ NOT NULL DEFAULT now(),
    UNIQUE (api_keys_id, period_bucket)
);

CREATE INDEX idx_usage_counters_bucket ON usage_counters(period_bucket);
CREATE INDEX idx_usage_counters_status ON usage_counters(status);

CREATE TRIGGER trg_usage_counters_updated_at BEFORE UPDATE ON usage_counters
    FOR EACH ROW EXECUTE FUNCTION set_updated_at();
