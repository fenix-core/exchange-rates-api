-- BCV: validity from the "fecha valor" + configurable retries.
--
-- The BCV page states the date its rate applies from ("Fecha Valor"): a
-- rate published Tuesday 16:00 applies Wednesday, one published Friday
-- 16:00 applies Monday. That date is what we store as `published_at`
-- (local midnight). The previous `publish_for_window` rule expected the
-- real publication time (16:00), never matched, and fell back to
-- `immediate` with a warning per currency on every fetch/import.
--
-- New rule `value_date`: valid from 08:00 Caracas on the value date until
-- the next rate takes effect. The API serves the rate in force by default
-- and the already-published next one with `?next=true`.
--
-- Retries: BCV publishes around 16:00 but is often late. The fetch fires
-- at 16:00 and, while the page still shows the rate already stored
-- (`NoChange`), retries every 10 minutes up to 7 attempts (until ~17:00).
-- Every knob lives in `retry_policy` and can be tuned per provider without
-- a deploy:
--   max_attempts       — total attempts per scheduled run
--   base_delay_s       — wait between attempts (exact with backoff=fixed)
--   max_delay_s        — cap for exponential backoff
--   backoff            — "fixed" | "exponential"
--   jitter             — randomise waits (useful with several replicas)
--   retry_on_no_change — keep retrying while nothing new is published

SET search_path TO app, public;

UPDATE providers
SET validity_rule = '{
        "type": "value_date",
        "timezone": "America/Caracas",
        "valid_from_at": "08:00"
    }'::jsonb,
    retry_policy = '{
        "max_attempts": 7,
        "base_delay_s": 600,
        "max_delay_s": 600,
        "backoff": "fixed",
        "jitter": false,
        "retry_on_no_change": true
    }'::jsonb
WHERE code = 've_bcv';

-- Recompute the window of BCV rows already stored: valid from 08:00
-- Caracas on their value date; `valid_until` stays open (derived from the
-- next rate at read time).
UPDATE rates r
SET valid_from  = (((r.published_at AT TIME ZONE 'America/Caracas')::date + TIME '08:00')
                   AT TIME ZONE 'America/Caracas'),
    valid_until = NULL
FROM providers p
WHERE p.providers_id = r.providers_id
  AND p.code = 've_bcv';
