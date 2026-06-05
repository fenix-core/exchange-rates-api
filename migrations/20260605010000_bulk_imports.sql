-- Migration: `bulk_imports` table for the admin CSV/TSV/PSV/TXT importer
-- (see spec 08-importer). Tracks every historical-import job submitted via
-- `POST /admin/providers/{code}/import` — filename, format, row counts,
-- progress, and an error log per row. Polled via `GET /admin/imports/{id}`.
--
-- ADR 0006 compliance: `bulk_imports_id` PK + `uuid` + `is_active` + `status`
-- + timestamp pair + `set_updated_at` trigger. Indexes cover the four hot
-- filtering columns (`providers_id`, `users_id`, `progress`, `status`) plus
-- the standard `is_active` predicate.
--
-- Schema reference: `.ai/specs/02-database.md` section 18.

SET search_path TO app, public;



-- =====================================================================
-- Domain ENUMs
-- =====================================================================
-- `import_format` — file format of the uploaded payload. The four formats
-- map to the same parser pipeline with a different delimiter (`,` / `\t` /
-- `|` / user-supplied for `txt`).
CREATE TYPE import_format AS ENUM ('csv', 'tsv', 'psv', 'txt');

-- `import_progress` — execution lifecycle of the job. Distinct from the
-- general `status` column (workflow soft-disable) required by ADR 0006.
--   pending    → accepted, not yet started by the worker
--   processing → worker is streaming rows
--   completed  → all rows persisted (rows_err = 0)
--   failed     → fatal error before any row could be persisted
--   partial    → some rows ok, some err — error_log lists the failures
CREATE TYPE import_progress AS ENUM ('pending', 'processing', 'completed', 'failed', 'partial');

-- `bulk_imports_status` — generic ADR 0006 workflow column. `archived` is
-- used by the retention sweep to mark completed jobs older than the
-- configured TTL without losing the row.
CREATE TYPE bulk_imports_status AS ENUM ('active', 'archived');



-- =====================================================================
-- bulk_imports
-- =====================================================================
-- NOTE on `users_id`: the FK to `users(users_id)` is intentionally deferred
-- until the auth migration lands (Fase 4). Spec 02-database section 18
-- documents the final shape as
--   `users_id BIGINT NOT NULL REFERENCES users(users_id) ON DELETE RESTRICT`.
-- This migration ships the column as `NOT NULL` without the FK so the rest
-- of the schema is usable today; the constraint is added by the future
-- `users` migration via `ALTER TABLE … ADD CONSTRAINT bulk_imports_users_id_fkey`.
-- No rows can land here yet anyway — the import endpoint requires
-- authentication that only exists once `users` is in place.

CREATE TABLE bulk_imports (
    bulk_imports_id  BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    uuid             UUID NOT NULL UNIQUE DEFAULT gen_random_uuid(),
    providers_id     BIGINT NOT NULL REFERENCES providers(providers_id) ON DELETE RESTRICT,
    users_id         BIGINT NOT NULL,                                  -- FK added when `users` migration lands
    filename         TEXT NOT NULL,                                    -- original upload filename
    format           import_format NOT NULL,
    progress         import_progress NOT NULL DEFAULT 'pending',
    rows_total       INT,                                              -- estimated up front, NULL until streaming starts
    rows_ok          INT NOT NULL DEFAULT 0,
    rows_err         INT NOT NULL DEFAULT 0,
    error_log        JSONB,                                            -- list of {row_n, message} for failed rows
    started_at       TIMESTAMPTZ,
    ended_at         TIMESTAMPTZ,
    is_active        BOOLEAN NOT NULL DEFAULT true,
    status           bulk_imports_status NOT NULL DEFAULT 'active',
    created_at       TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at       TIMESTAMPTZ NOT NULL DEFAULT now()
);

CREATE INDEX idx_bulk_imports_provider ON bulk_imports(providers_id, created_at DESC);
CREATE INDEX idx_bulk_imports_user     ON bulk_imports(users_id);
CREATE INDEX idx_bulk_imports_progress ON bulk_imports(progress);
CREATE INDEX idx_bulk_imports_status   ON bulk_imports(status);
CREATE INDEX idx_bulk_imports_active   ON bulk_imports(is_active);

CREATE TRIGGER trg_bulk_imports_updated_at BEFORE UPDATE ON bulk_imports
    FOR EACH ROW EXECUTE FUNCTION set_updated_at();

-- No GRANT to exchange_rates_public: `bulk_imports` is admin-internal
-- (filename + user metadata are PII-adjacent). `exchange_rates_app` gets
-- CRUD and `exchange_rates_readonly` gets SELECT automatically via the
-- DEFAULT PRIVILEGES set in migration 1.
