-- Migration: `bulk_format_versions` — versioned, declarative descriptions of
-- each provider's official historical file layout (spec 08-importer,
-- "Native bulk formats per provider"). The `spec` JSONB is interpreted by
-- `src/importer/native_parser.rs`; supporting a new layout is a new row,
-- not new Rust.
--
-- Versioning contract: a published version is never edited. When a central
-- bank changes its layout, insert `v{N+1}` with its `introduced_date` and set
-- `deprecated_date` on the previous one. Legacy files keep importing with
-- the version they were published under (`format_version=v{N}`).
--
-- Also extends `bulk_imports` so native jobs record which version parsed
-- them, and whether the job was a dry run.
--
-- ADR 0006: PK + uuid + is_active + status + timestamps + trigger.

SET search_path TO app, public;



-- =====================================================================
-- import_format gains `native`
-- =====================================================================
-- Allowed inside the migration transaction on PG >= 12 because the new
-- value is not used until a later migration / runtime.

ALTER TYPE import_format ADD VALUE IF NOT EXISTS 'native';



-- =====================================================================
-- bulk_format_versions
-- =====================================================================

CREATE TYPE bulk_format_versions_status AS ENUM ('active', 'inactive');

CREATE TABLE bulk_format_versions (
    bulk_format_versions_id  BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    uuid                     UUID NOT NULL UNIQUE DEFAULT gen_random_uuid(),
    providers_id             BIGINT NOT NULL REFERENCES providers(providers_id) ON DELETE CASCADE,
    version_label            TEXT NOT NULL,                     -- "v1", "v2", …
    spec                     JSONB NOT NULL,                    -- declarative layout (see spec 08)
    introduced_date          DATE NOT NULL,                     -- first publication date covered by this layout
    deprecated_date          DATE,                              -- NULL = current version
    is_active                BOOLEAN NOT NULL DEFAULT true,
    status                   bulk_format_versions_status NOT NULL DEFAULT 'active',
    created_at               TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at               TIMESTAMPTZ NOT NULL DEFAULT now(),
    UNIQUE (providers_id, version_label),
    CHECK (deprecated_date IS NULL OR deprecated_date >= introduced_date)
);

-- "Current version" lookup (`deprecated_date IS NULL`) and resolution by
-- file date (`introduced_date <= d < deprecated_date`).
CREATE INDEX idx_bulk_format_versions_current    ON bulk_format_versions(providers_id, deprecated_date);
CREATE INDEX idx_bulk_format_versions_introduced ON bulk_format_versions(providers_id, introduced_date DESC);
CREATE INDEX idx_bulk_format_versions_status     ON bulk_format_versions(status);
CREATE INDEX idx_bulk_format_versions_active     ON bulk_format_versions(is_active);

CREATE TRIGGER trg_bulk_format_versions_updated_at BEFORE UPDATE ON bulk_format_versions
    FOR EACH ROW EXECUTE FUNCTION set_updated_at();



-- =====================================================================
-- bulk_imports — link to the version used + dry-run flag
-- =====================================================================

ALTER TABLE bulk_imports
    ADD COLUMN bulk_format_versions_id BIGINT REFERENCES bulk_format_versions(bulk_format_versions_id) ON DELETE RESTRICT,
    ADD COLUMN dry_run BOOLEAN NOT NULL DEFAULT false;

CREATE INDEX idx_bulk_imports_format_version ON bulk_imports(bulk_format_versions_id)
    WHERE bulk_format_versions_id IS NOT NULL;

-- No GRANT to exchange_rates_public: import configuration is admin-internal.
-- exchange_rates_app / _readonly get access through DEFAULT PRIVILEGES.
