-- Self-service webhooks (`/me/webhooks`, plan 2026-12-20).
--
-- A subscription now has an optional owner: NULL = created by staff through
-- `/admin/webhooks` (may target internal hosts); a user id = created by
-- that user through `/me/webhooks` (delivered through the SSRF-guarded
-- client, no redirects). Deleting the user removes their subscriptions and,
-- by cascade, their delivery log.

ALTER TABLE webhook_subscriptions
    ADD COLUMN users_id BIGINT REFERENCES users(users_id) ON DELETE CASCADE;

CREATE INDEX idx_webhook_subscriptions_user ON webhook_subscriptions(users_id);
