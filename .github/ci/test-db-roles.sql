-- Test-cluster bootstrap for `#[sqlx::test]` integration tests (CI + local).
--
-- Migration 1 fails fast unless the four project roles exist, and every
-- repository query relies on `search_path = app, public` (the runtime roles
-- get it from `docker/postgres/01-create-roles.sh`). `#[sqlx::test]` connects
-- as the cluster admin and creates one throwaway database per test, so:
--
--   * the roles only need to exist (NOLOGIN — nobody authenticates as them);
--   * the admin role gets the same search_path, applied to every fresh DB.
--
-- Never run this against a shared or production cluster.

DO $$
DECLARE
    role_name TEXT;
BEGIN
    FOREACH role_name IN ARRAY ARRAY[
        'exchange_rates_migration',
        'exchange_rates_app',
        'exchange_rates_readonly',
        'exchange_rates_public'
    ] LOOP
        IF NOT EXISTS (SELECT 1 FROM pg_roles WHERE rolname = role_name) THEN
            EXECUTE format('CREATE ROLE %I NOLOGIN', role_name);
        END IF;
    END LOOP;
END $$;

ALTER ROLE CURRENT_USER SET search_path TO app, public;
