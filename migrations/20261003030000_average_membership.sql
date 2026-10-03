-- Average membership (follow-up to spec 15 §5).
--
-- `providers.affects_average` (default true): whether a provider's rates
-- count toward its country's average ("Dólar Promedio"). A new provider
-- joins automatically unless flagged false. Aggregators never count
-- (excluded by `kind`), the flag is set false on them for clarity.
--
-- `provider_currencies.average_currencies_id` (NULL = same currency): the
-- currency a pair contributes to. Binance P2P publishes USDT but is the
-- parallel-dollar reference, so its USDT counts toward the USD average.

SET search_path TO app, public;

ALTER TABLE providers ADD COLUMN affects_average BOOLEAN NOT NULL DEFAULT true;
CREATE INDEX idx_providers_affects_average ON providers(countries_id) WHERE affects_average AND is_active;

UPDATE providers SET affects_average = false WHERE kind = 'aggregator';

ALTER TABLE provider_currencies
    ADD COLUMN average_currencies_id BIGINT REFERENCES currencies(currencies_id) ON DELETE RESTRICT;
CREATE INDEX idx_provider_currencies_average ON provider_currencies(average_currencies_id)
    WHERE average_currencies_id IS NOT NULL;

UPDATE provider_currencies pc
SET average_currencies_id = (SELECT currencies_id FROM currencies WHERE code = 'USD')
FROM providers p, currencies c
WHERE p.providers_id = pc.providers_id
  AND c.currencies_id = pc.currencies_id
  AND p.code = 've_binance_p2p'
  AND c.code = 'USDT';
