-- What each import did to `rates`: an existing rate is overwritten when the
-- file has another value, and the old one was lost without a trace.
--
-- On dry runs these hold the expected effect. NULL = the job has not ended, or
-- is older than this migration.

SET search_path TO app, public;

ALTER TABLE bulk_imports
    ADD COLUMN rates_new       INT,
    ADD COLUMN rates_changed   INT,
    ADD COLUMN rates_unchanged INT,
    ADD COLUMN change_log      JSONB;

COMMENT ON COLUMN bulk_imports.change_log IS
    '{changes: [{currency, trade_side, value_date, old_rate, new_rate}], truncated}, at most 1000 changes';
