-- Binance P2P (USDT/VES) + Dólar Promedio — schema + seeds (spec 15, Fase 1
-- Task 1.4).
--
--   1. `currencies.code` CHAR(3) → VARCHAR(10): `USDT` (4 chars) does not fit.
--   2. `rates.trade_side` (`mid` | `buy` | `sell`): an order book publishes
--      both sides at the same instant. NOT NULL DEFAULT 'mid' — in Postgres
--      NULLs are distinct inside a UNIQUE, so a nullable column would stop
--      deduplicating every existing provider. Existing rows backfill to
--      `mid` ("single value, no side" — central banks).
--   3. Unique key and lookup/history indexes gain `trade_side`.
--   4. Seeds: USDT, `ve_binance_p2p` (p2p, every 30 min) and
--      `ve_dolar_promedio` (aggregator, computed in-process when BCV or
--      Binance publish — no cron).

SET search_path TO app, public;



-- =====================================================================
-- 1. currencies.code
-- =====================================================================

ALTER TABLE currencies ALTER COLUMN code TYPE VARCHAR(10);

INSERT INTO currencies (code, iso_numeric, name, symbol, decimals, is_crypto)
VALUES ('USDT', NULL, 'Tether USD', '₮', 6, true)
ON CONFLICT (code) DO NOTHING;



-- =====================================================================
-- 2-3. rates.trade_side
-- =====================================================================

CREATE TYPE rates_trade_side AS ENUM ('mid', 'buy', 'sell');

ALTER TABLE rates
    ADD COLUMN trade_side rates_trade_side NOT NULL DEFAULT 'mid';

ALTER TABLE rates DROP CONSTRAINT rates_providers_id_currencies_id_published_at_key;
ALTER TABLE rates ADD CONSTRAINT rates_provider_currency_published_side_key
    UNIQUE (providers_id, currencies_id, published_at, trade_side);

DROP INDEX idx_rates_lookup;
CREATE INDEX idx_rates_lookup ON rates(providers_id, currencies_id, trade_side, valid_from DESC)
    WHERE is_active;

DROP INDEX idx_rates_history;
CREATE INDEX idx_rates_history ON rates(providers_id, currencies_id, trade_side, published_at DESC);



-- =====================================================================
-- 4. providers
-- =====================================================================
-- `ve_binance_p2p`: continuous 24/7 market → `immediate` validity (each poll
-- supersedes the previous one; see spec 15 §4 for why not `intraday`).
-- `base_url` is the search endpoint the provider POSTs to.
--
-- `ve_dolar_promedio`: (BCV USD + Binance USDT buy) / 2, recomputed by
-- `rate_service::refresh_aggregates` whenever either input publishes.

INSERT INTO providers (
    code, name, description,
    countries_id, kind, base_currencies_id,
    base_url, schedule_cron, retry_policy, validity_rule
)
VALUES
    (
        've_binance_p2p',
        'Binance P2P (USDT/VES)',
        'Precio del USDT en el mercado P2P de Binance para Venezuela. Referencia del dólar paralelo.',
        (SELECT countries_id FROM countries WHERE code = 'VE'),
        'p2p'::provider_kind,
        (SELECT currencies_id FROM currencies WHERE code = 'VES'),
        'https://p2p.binance.com/bapi/c2c/v2/friendly/c2c/adv/search',
        '0 */30 * * * *',
        '{"max_attempts":4,"base_delay_s":30,"max_delay_s":600,"jitter":true}'::jsonb,
        '{"type": "immediate", "timezone": "America/Caracas"}'::jsonb
    ),
    (
        've_dolar_promedio',
        'Dólar Promedio (BCV + Binance P2P)',
        'Media aritmética simple entre el USD oficial del BCV y el USDT compra de Binance P2P.',
        (SELECT countries_id FROM countries WHERE code = 'VE'),
        'aggregator'::provider_kind,
        (SELECT currencies_id FROM currencies WHERE code = 'VES'),
        NULL,
        NULL,
        DEFAULT,
        '{"type": "immediate", "timezone": "America/Caracas"}'::jsonb
    )
ON CONFLICT (code) DO NOTHING;

INSERT INTO provider_currencies (providers_id, currencies_id)
SELECT p.providers_id, c.currencies_id
FROM providers p
JOIN currencies c ON (p.code = 've_binance_p2p' AND c.code = 'USDT')
                  OR (p.code = 've_dolar_promedio' AND c.code = 'USD')
ON CONFLICT (providers_id, currencies_id) DO NOTHING;
