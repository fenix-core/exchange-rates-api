-- Seed: Venezuela catalog + BCV provider for the public REST endpoints.
--
-- Lights up the DB read path in `src/v1/ve/bcv/mod.rs` — without these rows
-- the handler always falls through to a live scrape. Every INSERT here is
-- idempotent (`ON CONFLICT … DO NOTHING`) so re-running migrations is safe.
--
-- Schema references:
--   * `migrations/20260513025357_catalogs_and_providers.sql` — countries,
--     currencies, providers, provider_currencies.
--   * `.ai/specs/02-database.md` — table conventions (ADR 0006).
--   * `.ai/specs/13-domain-rules.md` — `validity_rule` JSONB shape (BCV uses
--     `publish_for_window` with five daily L-V windows: each weekday 16:00
--     publication is valid the next business day from 08:00).

SET search_path TO app, public;



-- =====================================================================
-- countries
-- =====================================================================
-- Venezuela — base country for BCV. `region = 'LATAM'` matches the macro
-- grouping convention; `holidays_calendar = 'VE'` is the key referenced by
-- the `validity_rule.holidays_calendar` field on the BCV provider below.

INSERT INTO countries (code, name, region, dial_code, default_timezone, holidays_calendar)
VALUES ('VE', 'Venezuela', 'LATAM', '+58', 'America/Caracas', 'VE')
ON CONFLICT (code) DO NOTHING;



-- =====================================================================
-- currencies
-- =====================================================================
-- VES is the BCV base currency; USD/EUR/CNY/RUB/TRY are the five quotes BCV
-- publishes today. `decimals` defaults to 4 per the schema; explicit values
-- match the presentation precision used by each currency's central bank.

INSERT INTO currencies (code, iso_numeric, name, symbol, decimals, is_crypto)
VALUES
    ('VES', 928, 'Bolívar Soberano', 'Bs.', 2, false),
    ('USD', 840, 'US Dollar',        '$',   2, false),
    ('EUR', 978, 'Euro',              '€',   2, false),
    ('CNY', 156, 'Chinese Yuan',      '¥',   2, false),
    ('RUB', 643, 'Russian Ruble',     '₽',   2, false),
    ('TRY', 949, 'Turkish Lira',      '₺',   2, false)
ON CONFLICT (code) DO NOTHING;



-- =====================================================================
-- providers — Banco Central de Venezuela
-- =====================================================================
-- `code = 've_bcv'` MUST match `PROVIDER_CODE` in
-- `src/v1/ve/bcv/mod.rs` so the handler resolves it via
-- `providers_repo::find_id_by_code`.
--
-- `schedule_cron` is a placeholder 6-field expression firing at 16:00 every
-- business day (MON-FRI) for when the scheduler task lands; the runtime
-- resolves the timezone via the `validity_rule.timezone` field.
--
-- `validity_rule` follows the `publish_for_window` shape from spec 13: BCV
-- publishes every business day at 16:00 (Caracas) for the next business day
-- 08:00, valid until the next publication. Five windows are listed
-- explicitly (one per weekday); Friday's window references `dow: "MON"`
-- which skips Sat/Sun naturally. `holiday_behavior = 'shift_forward'` keeps
-- holidays from breaking validity: if Wed is a VE holiday, Tuesday's rate
-- (whose `valid_from` would be Wed 08:00) shifts to Thu 08:00, and the
-- previous publication covers the gap until then.

INSERT INTO providers (
    code, name, description,
    countries_id, kind, base_currencies_id,
    base_url, schedule_cron,
    validity_rule
)
VALUES (
    've_bcv',
    'Banco Central de Venezuela',
    'Tasas oficiales publicadas por el Banco Central de Venezuela (BCV).',
    (SELECT countries_id FROM countries WHERE code = 'VE'),
    'central_bank'::provider_kind,
    (SELECT currencies_id FROM currencies WHERE code = 'VES'),
    'https://www.bcv.org.ve/',
    '0 0 16 * * MON-FRI',
    '{
        "type": "publish_for_window",
        "timezone": "America/Caracas",
        "holidays_calendar": "VE",
        "holiday_behavior": "shift_forward",
        "publish_windows": [
            {
                "publish_at":  {"dow": "MON", "at": "16:00"},
                "valid_from":  {"dow": "TUE", "at": "08:00"},
                "valid_until": {"next_publish": true}
            },
            {
                "publish_at":  {"dow": "TUE", "at": "16:00"},
                "valid_from":  {"dow": "WED", "at": "08:00"},
                "valid_until": {"next_publish": true}
            },
            {
                "publish_at":  {"dow": "WED", "at": "16:00"},
                "valid_from":  {"dow": "THU", "at": "08:00"},
                "valid_until": {"next_publish": true}
            },
            {
                "publish_at":  {"dow": "THU", "at": "16:00"},
                "valid_from":  {"dow": "FRI", "at": "08:00"},
                "valid_until": {"next_publish": true}
            },
            {
                "publish_at":  {"dow": "FRI", "at": "16:00"},
                "valid_from":  {"dow": "MON", "at": "08:00"},
                "valid_until": {"next_publish": true}
            }
        ]
    }'::jsonb
)
ON CONFLICT (code) DO NOTHING;



-- =====================================================================
-- provider_currencies — which currencies BCV publishes
-- =====================================================================
-- M:N between providers and currencies. BCV publishes USD/EUR/CNY/RUB/TRY
-- against VES. Adding a new pair later is one INSERT — no redeploy needed.

INSERT INTO provider_currencies (providers_id, currencies_id)
SELECT p.providers_id, c.currencies_id
FROM providers p
CROSS JOIN currencies c
WHERE p.code = 've_bcv'
  AND c.code IN ('USD', 'EUR', 'CNY', 'RUB', 'TRY')
ON CONFLICT (providers_id, currencies_id) DO NOTHING;
