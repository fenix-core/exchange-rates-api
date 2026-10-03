-- Seed: Argentina, Colombia and Mexico — countries, currencies and their
-- central-bank providers (Fase 1, Task 1.3). Idempotent (`ON CONFLICT DO
-- NOTHING`), same conventions as `20260605000000_seed_ve_catalog.sql`.
--
-- Provider codes MUST match the `ExchangeProvider` implementations:
--   * `ar_bcra`    — src/providers/ar/bcra.rs   (A3500 wholesale reference, ARS per USD)
--   * `co_banrep`  — src/providers/co/banrep.rs (TRM, COP per USD)
--   * `mx_banxico` — src/providers/mx/banxico.rs (FIX SF43718, MXN per USD;
--                    only scheduled when `BANXICO_TOKEN` is configured)
--
-- `schedule_cron` is a 6-field expression evaluated in the country's
-- `default_timezone`. All three use `immediate` validity: the publication
-- date is the date the rate applies from (`published_at`), valid until the
-- next publication. Holiday calendars for these countries are not seeded
-- yet — no rule here depends on them.

SET search_path TO app, public;



-- =====================================================================
-- countries
-- =====================================================================

INSERT INTO countries (code, name, region, dial_code, default_timezone, holidays_calendar)
VALUES
    ('AR', 'Argentina', 'LATAM', '+54', 'America/Argentina/Buenos_Aires', 'AR'),
    ('CO', 'Colombia',  'LATAM', '+57', 'America/Bogota',                 'CO'),
    ('MX', 'México',    'LATAM', '+52', 'America/Mexico_City',            'MX')
ON CONFLICT (code) DO NOTHING;



-- =====================================================================
-- currencies
-- =====================================================================

INSERT INTO currencies (code, iso_numeric, name, symbol, decimals, is_crypto)
VALUES
    ('ARS',  32, 'Peso argentino',  '$', 2, false),
    ('COP', 170, 'Peso colombiano', '$', 2, false),
    ('MXN', 484, 'Peso mexicano',   '$', 2, false)
ON CONFLICT (code) DO NOTHING;



-- =====================================================================
-- providers
-- =====================================================================

INSERT INTO providers (
    code, name, description,
    countries_id, kind, base_currencies_id,
    base_url, schedule_cron, validity_rule
)
VALUES
    (
        'ar_bcra',
        'Banco Central de la República Argentina',
        'Tipo de cambio mayorista de referencia (Comunicación "A" 3500), pesos por dólar.',
        (SELECT countries_id FROM countries WHERE code = 'AR'),
        'central_bank'::provider_kind,
        (SELECT currencies_id FROM currencies WHERE code = 'ARS'),
        'https://www.bcra.gob.ar/',
        '0 0 18 * * MON-FRI',
        '{"type": "immediate", "timezone": "America/Argentina/Buenos_Aires"}'::jsonb
    ),
    (
        'co_banrep',
        'Banco de la República (TRM)',
        'Tasa Representativa del Mercado certificada por la Superintendencia Financiera, pesos por dólar.',
        (SELECT countries_id FROM countries WHERE code = 'CO'),
        'central_bank'::provider_kind,
        (SELECT currencies_id FROM currencies WHERE code = 'COP'),
        'https://www.banrep.gov.co/',
        '0 30 18 * * MON-FRI',
        '{"type": "immediate", "timezone": "America/Bogota"}'::jsonb
    ),
    (
        'mx_banxico',
        'Banco de México',
        'Tipo de cambio FIX (serie SF43718), pesos por dólar.',
        (SELECT countries_id FROM countries WHERE code = 'MX'),
        'central_bank'::provider_kind,
        (SELECT currencies_id FROM currencies WHERE code = 'MXN'),
        'https://www.banxico.org.mx/',
        '0 30 12 * * MON-FRI',
        '{"type": "immediate", "timezone": "America/Mexico_City"}'::jsonb
    )
ON CONFLICT (code) DO NOTHING;



-- =====================================================================
-- provider_currencies — all three quote USD
-- =====================================================================

INSERT INTO provider_currencies (providers_id, currencies_id)
SELECT p.providers_id, c.currencies_id
FROM providers p
CROSS JOIN currencies c
WHERE p.code IN ('ar_bcra', 'co_banrep', 'mx_banxico')
  AND c.code = 'USD'
ON CONFLICT (providers_id, currencies_id) DO NOTHING;
