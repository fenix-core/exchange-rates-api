-- Per-provider publication calendar (ADR 0013 stage 1).
--
-- `providers.calendar_policy` JSONB — interpreted by
-- `src/providers/calendar.rs`:
--   timezone              IANA zone of the calendar (default: country zone)
--   business_days         ["MON", …] days the source publishes (default: all)
--   holidays_calendar     `holidays` calendar code (country code)
--   skip_holidays         true → holidays are non-business days
--   skip_dates            ["YYYY-MM-DD", …] one-off days without publication
--   extra_business_dates  ["YYYY-MM-DD", …] exceptional publication days
--   publish_time          "HH:MM" nominal publication time
--   source_date           "publication" (default) | "value_date"
--
-- Uses: the scheduler skips ticks on non-business days without calling the
-- source; for `source_date = value_date` sources (BCV reports its "Fecha
-- Valor") the write path derives the real publication instant — previous
-- business day at `publish_time` — so every rate carries both dates:
-- `published_at` (operation) and `valid_from` (validity). NULL policy =
-- every day is a business day (previous behaviour).

SET search_path TO app, public;

ALTER TABLE providers ADD COLUMN calendar_policy JSONB;

UPDATE providers SET calendar_policy = '{
    "timezone": "America/Caracas",
    "business_days": ["MON", "TUE", "WED", "THU", "FRI"],
    "holidays_calendar": "VE",
    "skip_holidays": true,
    "skip_dates": [],
    "extra_business_dates": [],
    "publish_time": "16:00",
    "source_date": "value_date"
}'::jsonb WHERE code = 've_bcv';

UPDATE providers SET calendar_policy = '{
    "timezone": "America/Argentina/Buenos_Aires",
    "business_days": ["MON", "TUE", "WED", "THU", "FRI"],
    "holidays_calendar": "AR",
    "skip_holidays": true,
    "source_date": "publication"
}'::jsonb WHERE code = 'ar_bcra';

UPDATE providers SET calendar_policy = '{
    "timezone": "America/Bogota",
    "business_days": ["MON", "TUE", "WED", "THU", "FRI"],
    "holidays_calendar": "CO",
    "skip_holidays": true,
    "source_date": "publication"
}'::jsonb WHERE code = 'co_banrep';

UPDATE providers SET calendar_policy = '{
    "timezone": "America/Mexico_City",
    "business_days": ["MON", "TUE", "WED", "THU", "FRI"],
    "holidays_calendar": "MX",
    "skip_holidays": true,
    "source_date": "publication"
}'::jsonb WHERE code = 'mx_banxico';

-- Continuous 24/7 market: never skip.
UPDATE providers SET calendar_policy = '{
    "timezone": "America/Caracas",
    "business_days": ["MON", "TUE", "WED", "THU", "FRI", "SAT", "SUN"],
    "skip_holidays": false,
    "source_date": "publication"
}'::jsonb WHERE code IN ('ve_binance_p2p', 've_dolar_promedio');



-- =====================================================================
-- BCV rows: `published_at` held the value date (local midnight). Derive the
-- real publication instant — previous business day (Mon-Fri, not a VE
-- holiday) before the value date, at 16:00 Caracas. `valid_from` (value
-- date 08:00, migration 20261003000000) is the source of the value date.
-- New times are 16:00 vs the old 00:00, so the unique key never collides
-- mid-update.
-- =====================================================================

WITH bcv AS (
    SELECT providers_id, countries_id FROM providers WHERE code = 've_bcv'
),
target AS (
    SELECT r.rates_id, (r.valid_from AT TIME ZONE 'America/Caracas')::date AS value_date
    FROM rates r
    JOIN bcv ON bcv.providers_id = r.providers_id
),
derived AS (
    SELECT t.rates_id,
           (SELECT g.day::date
            FROM generate_series((t.value_date - 1)::timestamp, (t.value_date - 31)::timestamp, INTERVAL '-1 day') AS g(day)
            WHERE EXTRACT(ISODOW FROM g.day) < 6
              AND NOT EXISTS (
                  SELECT 1 FROM holidays h, bcv
                  WHERE h.countries_id = bcv.countries_id
                    AND h.holiday_date = g.day::date
                    AND h.is_active
                    AND h.status = 'active'
              )
            ORDER BY g.day DESC
            LIMIT 1) AS publish_day
    FROM target t
)
UPDATE rates r
SET published_at = ((d.publish_day + TIME '16:00') AT TIME ZONE 'America/Caracas')
FROM derived d
WHERE r.rates_id = d.rates_id
  AND d.publish_day IS NOT NULL;
