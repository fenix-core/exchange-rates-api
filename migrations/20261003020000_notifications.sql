-- Notifications — ADR 0013 stage 2: event outbox, channel policy (global
-- default + per-provider override) and admin-managed webhooks.
--
-- Flow: the write path inserts the rate and its events in ONE transaction
-- (`domain_events` = transactional outbox); a dispatcher claims due events
-- (`FOR UPDATE SKIP LOCKED`, safe across replicas), resolves the effective
-- channel policy for the event's provider and fans out to each channel
-- (today: webhooks → `webhook_deliveries`, delivered with retries).
--
-- ADR 0006 conventions on every table.

SET search_path TO app, public;



-- =====================================================================
-- domain_events — transactional outbox
-- =====================================================================
-- event_type: rate.published | rate.effective | provider.fetch_failed
-- occurs_at:  when the event is due. `rate.effective` of a rate published
--             ahead of time (BCV Friday → Monday 08:00) waits until then.
-- payload:    snapshot sent to consumers (`data` of the webhook body).

CREATE TYPE domain_events_status AS ENUM ('pending', 'dispatched');

CREATE TABLE domain_events (
    domain_events_id  BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    uuid              UUID NOT NULL UNIQUE DEFAULT gen_random_uuid(),
    event_type        TEXT NOT NULL,
    providers_id      BIGINT REFERENCES providers(providers_id) ON DELETE CASCADE,
    rates_id          BIGINT REFERENCES rates(rates_id) ON DELETE CASCADE,
    payload           JSONB NOT NULL,
    occurs_at         TIMESTAMPTZ NOT NULL DEFAULT now(),
    dispatched_at     TIMESTAMPTZ,
    is_active         BOOLEAN NOT NULL DEFAULT true,
    status            domain_events_status NOT NULL DEFAULT 'pending',
    created_at        TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at        TIMESTAMPTZ NOT NULL DEFAULT now(),
    UNIQUE (rates_id, event_type)
);

-- Dispatcher scan: pending events that are due.
CREATE INDEX idx_domain_events_due      ON domain_events(occurs_at) WHERE status = 'pending';
CREATE INDEX idx_domain_events_provider ON domain_events(providers_id, created_at DESC);
CREATE INDEX idx_domain_events_type     ON domain_events(event_type);
CREATE INDEX idx_domain_events_active   ON domain_events(is_active);

CREATE TRIGGER trg_domain_events_updated_at BEFORE UPDATE ON domain_events
    FOR EACH ROW EXECUTE FUNCTION set_updated_at();



-- =====================================================================
-- Channel policy: global default + per-provider override
-- =====================================================================
-- Policy JSONB: {"channels": [...], "events": [...]}. A provider override
-- replaces each field it defines; missing fields (or NULL override) inherit
-- the global. Effective channels are further intersected with what this
-- deployment supports (e.g. webhooks need WEBHOOK_SIGNING_KEY).

CREATE TYPE notification_settings_status AS ENUM ('active', 'inactive');

CREATE TABLE notification_settings (
    notification_settings_id  BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    uuid                      UUID NOT NULL UNIQUE DEFAULT gen_random_uuid(),
    code                      TEXT NOT NULL UNIQUE,          -- 'global'
    policy                    JSONB NOT NULL,
    is_active                 BOOLEAN NOT NULL DEFAULT true,
    status                    notification_settings_status NOT NULL DEFAULT 'active',
    created_at                TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at                TIMESTAMPTZ NOT NULL DEFAULT now()
);

CREATE INDEX idx_notification_settings_status ON notification_settings(status);
CREATE INDEX idx_notification_settings_active ON notification_settings(is_active);

CREATE TRIGGER trg_notification_settings_updated_at BEFORE UPDATE ON notification_settings
    FOR EACH ROW EXECUTE FUNCTION set_updated_at();

INSERT INTO notification_settings (code, policy)
VALUES ('global', '{
    "channels": ["webhook", "sse"],
    "events": ["rate.published", "rate.effective", "provider.fetch_failed"]
}'::jsonb)
ON CONFLICT (code) DO NOTHING;

ALTER TABLE providers ADD COLUMN notification_policy JSONB;



-- =====================================================================
-- webhook_subscriptions — admin-managed endpoints (spec 11 without the
-- self-service `/me/webhooks` part, which needs users — Fase 4)
-- =====================================================================
-- No secret column: each subscription's signing secret is derived as
-- HMAC-SHA256(WEBHOOK_SIGNING_KEY, uuid) and shown once on creation, so
-- the database never holds a usable secret. Empty filter arrays = all.

CREATE TYPE webhook_subscriptions_status AS ENUM ('active', 'inactive');

CREATE TABLE webhook_subscriptions (
    webhook_subscriptions_id  BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    uuid                      UUID NOT NULL UNIQUE DEFAULT gen_random_uuid(),
    name                      TEXT NOT NULL,
    url                       TEXT NOT NULL,
    events                    TEXT[] NOT NULL DEFAULT '{}',
    providers                 TEXT[] NOT NULL DEFAULT '{}',   -- provider codes
    currencies                TEXT[] NOT NULL DEFAULT '{}',   -- quote currency codes
    is_active                 BOOLEAN NOT NULL DEFAULT true,
    status                    webhook_subscriptions_status NOT NULL DEFAULT 'active',
    created_at                TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at                TIMESTAMPTZ NOT NULL DEFAULT now()
);

CREATE INDEX idx_webhook_subscriptions_status ON webhook_subscriptions(status);
CREATE INDEX idx_webhook_subscriptions_active ON webhook_subscriptions(is_active);

CREATE TRIGGER trg_webhook_subscriptions_updated_at BEFORE UPDATE ON webhook_subscriptions
    FOR EACH ROW EXECUTE FUNCTION set_updated_at();



-- =====================================================================
-- webhook_deliveries — one row per (subscription, event), retried with the
-- spec 11 schedule (0, 30 s, 2 min, 10 min, 1 h, 6 h, 24 h → dead_letter)
-- =====================================================================

CREATE TYPE delivery_result AS ENUM ('pending', 'retrying', 'success', 'dead_letter');
CREATE TYPE webhook_deliveries_status AS ENUM ('active', 'archived');

CREATE TABLE webhook_deliveries (
    webhook_deliveries_id     BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    uuid                      UUID NOT NULL UNIQUE DEFAULT gen_random_uuid(),
    webhook_subscriptions_id  BIGINT NOT NULL REFERENCES webhook_subscriptions(webhook_subscriptions_id) ON DELETE CASCADE,
    domain_events_id          BIGINT NOT NULL REFERENCES domain_events(domain_events_id) ON DELETE CASCADE,
    result                    delivery_result NOT NULL DEFAULT 'pending',
    attempts                  INT NOT NULL DEFAULT 0,
    next_attempt_at           TIMESTAMPTZ NOT NULL DEFAULT now(),
    last_response_code        INT,
    last_response_body        TEXT,                       -- truncated to 1 KB
    last_error                TEXT,
    delivered_at              TIMESTAMPTZ,
    is_active                 BOOLEAN NOT NULL DEFAULT true,
    status                    webhook_deliveries_status NOT NULL DEFAULT 'active',
    created_at                TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at                TIMESTAMPTZ NOT NULL DEFAULT now(),
    UNIQUE (webhook_subscriptions_id, domain_events_id)
);

CREATE INDEX idx_webhook_deliveries_due          ON webhook_deliveries(next_attempt_at) WHERE result IN ('pending', 'retrying');
CREATE INDEX idx_webhook_deliveries_subscription ON webhook_deliveries(webhook_subscriptions_id, created_at DESC);
CREATE INDEX idx_webhook_deliveries_event        ON webhook_deliveries(domain_events_id);
CREATE INDEX idx_webhook_deliveries_status       ON webhook_deliveries(status);
CREATE INDEX idx_webhook_deliveries_active       ON webhook_deliveries(is_active);

CREATE TRIGGER trg_webhook_deliveries_updated_at BEFORE UPDATE ON webhook_deliveries
    FOR EACH ROW EXECUTE FUNCTION set_updated_at();

-- No GRANT to exchange_rates_public: all of this is internal / admin.
