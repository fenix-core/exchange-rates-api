-- Initial migration: required extensions and the universal updated_at trigger.
-- Every table created in later migrations must use this trigger to keep
-- `updated_at` in sync. See ADR 0006 (table convention) and spec 02-database.



-- Extensions
--   pgcrypto: provides gen_random_uuid() for the `uuid` column on every table.
--   citext:   case-insensitive text used for emails, codes, etc.

CREATE EXTENSION IF NOT EXISTS "pgcrypto";
CREATE EXTENSION IF NOT EXISTS "citext";



-- Universal trigger function: rewrite `updated_at` to now() on every UPDATE.
-- Attach to each table with:
--   CREATE TRIGGER trg_<table>_updated_at BEFORE UPDATE ON <table>
--     FOR EACH ROW EXECUTE FUNCTION set_updated_at();

CREATE OR REPLACE FUNCTION set_updated_at() RETURNS TRIGGER AS $$
BEGIN
    NEW.updated_at = now();
    RETURN NEW;
END;
$$ LANGUAGE plpgsql;
