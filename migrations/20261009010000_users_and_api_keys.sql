-- Users, refresh tokens and API keys — Fase 4 (spec 09-auth, spec 02 §7
-- and §10). Auth is self-hosted (ADR 0007): argon2id password hashes,
-- HS256 access tokens (stateless, 15 min), opaque refresh tokens stored
-- hashed with one-time rotation, and API keys `xrk_{env}_{prefix}_{secret}`
-- of which only the SHA-256 of the secret is kept.
--
-- None of these tables is granted to `exchange_rates_public`: they hold
-- PII and credentials. `exchange_rates_app` / `_readonly` get them through
-- the DEFAULT PRIVILEGES of the initial migration.
--
-- Email verification waits for the email-provider decision (Fase 4
-- blocker): until then users register as `active` with
-- `email_verified_at` NULL.
--
-- ADR 0006 conventions on every table.

SET search_path TO app, public;



-- =====================================================================
-- users
-- =====================================================================
-- `role` is the business/billing role (spec 02). Staff permissions for the
-- admin panel live in separate RBAC tables (later migration).

CREATE TYPE user_role    AS ENUM ('user', 'developer', 'admin');
CREATE TYPE users_status AS ENUM ('active', 'pending_verification', 'suspended', 'banned', 'deleted');

CREATE TABLE users (
    users_id          BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    uuid              UUID NOT NULL UNIQUE DEFAULT gen_random_uuid(),
    email             CITEXT NOT NULL UNIQUE,
    password_hash     TEXT NOT NULL,
    role              user_role NOT NULL DEFAULT 'user',
    locale            TEXT NOT NULL DEFAULT 'es',
    countries_id      BIGINT REFERENCES countries(countries_id) ON DELETE SET NULL,
    email_verified_at TIMESTAMPTZ,
    last_login_at     TIMESTAMPTZ,
    is_active         BOOLEAN NOT NULL DEFAULT true,
    status            users_status NOT NULL DEFAULT 'active',
    created_at        TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at        TIMESTAMPTZ NOT NULL DEFAULT now()
);

CREATE INDEX idx_users_role       ON users(role);
CREATE INDEX idx_users_country    ON users(countries_id);
CREATE INDEX idx_users_status     ON users(status);
CREATE INDEX idx_users_active     ON users(is_active);
CREATE INDEX idx_users_last_login ON users(last_login_at DESC);

CREATE TRIGGER trg_users_updated_at BEFORE UPDATE ON users
    FOR EACH ROW EXECUTE FUNCTION set_updated_at();



-- =====================================================================
-- refresh_tokens
-- =====================================================================
-- One row per issued refresh token (SHA-256 of the opaque value). Each
-- refresh rotates: the presented token becomes `rotated` and points at its
-- successor. Presenting a `rotated` token again means it leaked → every
-- token of the family (`family_uuid`) is revoked.

CREATE TYPE refresh_tokens_status AS ENUM ('active', 'rotated', 'revoked');

CREATE TABLE refresh_tokens (
    refresh_tokens_id BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    uuid              UUID NOT NULL UNIQUE DEFAULT gen_random_uuid(),
    users_id          BIGINT NOT NULL REFERENCES users(users_id) ON DELETE CASCADE,
    family_uuid       UUID NOT NULL,
    token_hash        TEXT NOT NULL UNIQUE,
    expires_at        TIMESTAMPTZ NOT NULL,
    revoked_at        TIMESTAMPTZ,
    replaced_by_id    BIGINT REFERENCES refresh_tokens(refresh_tokens_id) ON DELETE SET NULL,
    is_active         BOOLEAN NOT NULL DEFAULT true,
    status            refresh_tokens_status NOT NULL DEFAULT 'active',
    created_at        TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at        TIMESTAMPTZ NOT NULL DEFAULT now()
);

CREATE INDEX idx_refresh_tokens_user     ON refresh_tokens(users_id);
CREATE INDEX idx_refresh_tokens_family   ON refresh_tokens(family_uuid);
CREATE INDEX idx_refresh_tokens_replaced ON refresh_tokens(replaced_by_id);
CREATE INDEX idx_refresh_tokens_expires  ON refresh_tokens(expires_at) WHERE status = 'active';
CREATE INDEX idx_refresh_tokens_status   ON refresh_tokens(status);
CREATE INDEX idx_refresh_tokens_active   ON refresh_tokens(is_active);

CREATE TRIGGER trg_refresh_tokens_updated_at BEFORE UPDATE ON refresh_tokens
    FOR EACH ROW EXECUTE FUNCTION set_updated_at();



-- =====================================================================
-- api_keys
-- =====================================================================

CREATE TYPE api_keys_status AS ENUM ('active', 'revoked', 'expired', 'suspended');

CREATE TABLE api_keys (
    api_keys_id       BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    uuid              UUID NOT NULL UNIQUE DEFAULT gen_random_uuid(),
    users_id          BIGINT NOT NULL REFERENCES users(users_id) ON DELETE CASCADE,
    prefix            CHAR(8) NOT NULL UNIQUE,
    key_hash          TEXT NOT NULL,
    name              TEXT NOT NULL,
    scopes            TEXT[] NOT NULL DEFAULT '{read}',
    allowed_providers TEXT[],
    allowed_countries TEXT[],
    expires_at        TIMESTAMPTZ,
    revoked_at        TIMESTAMPTZ,
    last_used_at      TIMESTAMPTZ,
    is_active         BOOLEAN NOT NULL DEFAULT true,
    status            api_keys_status NOT NULL DEFAULT 'active',
    created_at        TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at        TIMESTAMPTZ NOT NULL DEFAULT now()
);

CREATE INDEX idx_api_keys_user       ON api_keys(users_id);
CREATE INDEX idx_api_keys_status     ON api_keys(status);
CREATE INDEX idx_api_keys_active     ON api_keys(is_active);
CREATE INDEX idx_api_keys_expires_at ON api_keys(expires_at) WHERE expires_at IS NOT NULL;
CREATE INDEX idx_api_keys_last_used  ON api_keys(last_used_at DESC);

CREATE TRIGGER trg_api_keys_updated_at BEFORE UPDATE ON api_keys
    FOR EACH ROW EXECUTE FUNCTION set_updated_at();
