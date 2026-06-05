-- Initial migration: required extensions, dedicated `app` schema, DEFAULT PRIVILEGES
-- for the limited app role, and the universal updated_at trigger.
--
-- Runs AS `exchange_rates_migration` (DB owner) on the bundled stack. On external
-- / managed / shared Postgres (e.g. fenix-core/database-stack, RDS, Supabase),
-- the operator must provision the 4 project roles manually before this runs —
-- see .ai/specs/02-database.md → "Provisioning contract".
--
-- See .ai/specs/02-database.md → "Roles y schemas" for the full role model.



-- ============================================================
-- Provisioning contract check
-- ============================================================
-- Fail fast with a useful message if any of the 4 project roles is missing.
-- The bundled stack creates them via docker/postgres/01-create-roles.sh; for
-- external Postgres (different host, managed service, shared cluster like
-- fenix-core/database-stack), an operator must `CREATE ROLE` for each one
-- before running migrations. Silently skipping GRANTs would let migrations
-- "succeed" but leave the runtime broken with permission-denied on first query.
DO $$
DECLARE
    missing TEXT[] := ARRAY[]::TEXT[];
    role_name TEXT;
BEGIN
    FOREACH role_name IN ARRAY ARRAY[
        'exchange_rates_migration',
        'exchange_rates_app',
        'exchange_rates_readonly',
        'exchange_rates_public'
    ] LOOP
        IF NOT EXISTS (SELECT 1 FROM pg_roles WHERE rolname = role_name) THEN
            missing := array_append(missing, role_name);
        END IF;
    END LOOP;

    IF array_length(missing, 1) > 0 THEN
        RAISE EXCEPTION
            'Missing project roles: %. Provision them before running migrations — see docker/postgres/01-create-roles.sh (bundled stack) or spec 02-database "Provisioning contract" (external/managed/shared Postgres).',
            array_to_string(missing, ', ');
    END IF;
END $$;



-- Extensions live in `public` (Postgres convention).
-- `pgcrypto` and `citext` are "trusted" extensions, installable by the DB owner.
--   pgcrypto: gen_random_uuid() for `uuid` columns.
--   citext:   case-insensitive text for emails, codes.
CREATE EXTENSION IF NOT EXISTS "pgcrypto";
CREATE EXTENSION IF NOT EXISTS "citext";



-- Dedicated schema for all project data. The role's default search_path already
-- points to `app, public` so subsequent CREATE statements land here naturally.
CREATE SCHEMA IF NOT EXISTS app;

-- search_path for THIS session (defensive — ensures the rest of this migration
-- creates objects in `app` even if some tool overrides the role default).
SET search_path TO app, public;

-- Defense in depth: revoke any implicit access the PUBLIC pseudo-role might
-- inherit on `app`. Every grant from now on is explicit per role.
REVOKE ALL ON SCHEMA app FROM PUBLIC;

-- USAGE on schema for the 3 non-owner roles. None of them gets CREATE
-- (only the DB owner, exchange_rates_migration, can DDL).
GRANT USAGE ON SCHEMA app TO exchange_rates_app, exchange_rates_readonly, exchange_rates_public;

-- DEFAULT PRIVILEGES — auto-grant when `exchange_rates_migration` creates future
-- objects in `app`.
--
-- `FOR ROLE exchange_rates_migration` is EXPLICIT (not implicit current_user)
-- because without it the defaults are scoped to whoever ran this migration.
-- If a future maintainer applies migrations as `postgres` (e.g. an emergency
-- recovery, or running against an external Postgres where only the cluster
-- admin is available), the tables they create get NO auto-grant and the
-- runtime hits "permission denied for table X" on first query. Locking the
-- scope to the canonical migration role makes the contract clear and survives
-- drift.
--
-- The `pg_has_role(current_user, 'postgres', 'MEMBER')` guard below covers the
-- "migrations applied as postgres" edge case: only members of `postgres` can
-- `ALTER DEFAULT PRIVILEGES FOR ROLE postgres`, so the guard prevents a
-- permission error on the happy path (current_user = exchange_rates_migration,
-- not a member of postgres → guard short-circuits, no harm done) while still
-- adding the FOR ROLE postgres defaults when the cluster admin runs migrations.
--
-- exchange_rates_app: full CRUD on every future table + sequence + function.
ALTER DEFAULT PRIVILEGES FOR ROLE exchange_rates_migration IN SCHEMA app
    GRANT SELECT, INSERT, UPDATE, DELETE ON TABLES TO exchange_rates_app;
ALTER DEFAULT PRIVILEGES FOR ROLE exchange_rates_migration IN SCHEMA app
    GRANT USAGE, SELECT ON SEQUENCES TO exchange_rates_app;
ALTER DEFAULT PRIVILEGES FOR ROLE exchange_rates_migration IN SCHEMA app
    GRANT EXECUTE ON FUNCTIONS TO exchange_rates_app;
DO $$
BEGIN
    IF pg_has_role(current_user, 'postgres', 'MEMBER') THEN
        EXECUTE 'ALTER DEFAULT PRIVILEGES FOR ROLE postgres IN SCHEMA app GRANT SELECT, INSERT, UPDATE, DELETE ON TABLES TO exchange_rates_app';
        EXECUTE 'ALTER DEFAULT PRIVILEGES FOR ROLE postgres IN SCHEMA app GRANT USAGE, SELECT ON SEQUENCES TO exchange_rates_app';
        EXECUTE 'ALTER DEFAULT PRIVILEGES FOR ROLE postgres IN SCHEMA app GRANT EXECUTE ON FUNCTIONS TO exchange_rates_app';
    END IF;
END $$;

-- exchange_rates_readonly: SELECT on every future table (incl. audit, future auth).
-- USAGE/SELECT on sequences so it can read current values.
ALTER DEFAULT PRIVILEGES FOR ROLE exchange_rates_migration IN SCHEMA app
    GRANT SELECT ON TABLES TO exchange_rates_readonly;
ALTER DEFAULT PRIVILEGES FOR ROLE exchange_rates_migration IN SCHEMA app
    GRANT USAGE, SELECT ON SEQUENCES TO exchange_rates_readonly;
DO $$
BEGIN
    IF pg_has_role(current_user, 'postgres', 'MEMBER') THEN
        EXECUTE 'ALTER DEFAULT PRIVILEGES FOR ROLE postgres IN SCHEMA app GRANT SELECT ON TABLES TO exchange_rates_readonly';
        EXECUTE 'ALTER DEFAULT PRIVILEGES FOR ROLE postgres IN SCHEMA app GRANT USAGE, SELECT ON SEQUENCES TO exchange_rates_readonly';
    END IF;
END $$;

-- exchange_rates_public: NO default privileges. Each public-facing table must
-- be granted explicitly in its migration (e.g. `GRANT SELECT ON countries TO exchange_rates_public`).
-- This forces a conscious decision when adding new tables — auth, audit, billing
-- tables stay invisible to the public role by default.



-- Universal trigger function: rewrite `updated_at` to now() on every UPDATE.
-- Lives in `app` schema (resolved by search_path — no explicit `app.` prefix).
-- Attach to each table with:
--   CREATE TRIGGER trg_<table>_updated_at BEFORE UPDATE ON <table>
--     FOR EACH ROW EXECUTE FUNCTION set_updated_at();
CREATE OR REPLACE FUNCTION set_updated_at() RETURNS TRIGGER AS $$
BEGIN
    NEW.updated_at = now();
    RETURN NEW;
END;
$$ LANGUAGE plpgsql;
