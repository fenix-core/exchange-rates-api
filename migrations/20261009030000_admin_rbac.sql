-- Admin RBAC — Fase 4 (decision 2026-06-20: full normalized model over a
-- flat role). Staff permissions for `/admin/*` live here, decoupled from
-- `users.role` (the business/billing role: user | developer | admin):
--
--   users ─< user_roles >─ roles ─< role_permissions >─ permissions
--
-- The backend resolves user → roles → permissions on every admin request
-- (cached briefly) and checks the permission the route requires. The
-- `ADMIN_API_TOKEN` shared token keeps working as a break-glass super
-- admin, which is also how the first staff role gets assigned.
--
-- Permission vocabulary (`resource:action`):
--   providers:read|write  catalog, notification policy, average flag, webhooks
--   imports:write         bulk imports
--   users:read|write      accounts, status, business role, limits
--   roles:write           assign staff roles (privilege escalation → super admin only)
--   billing:read|write    plans and quotas
--   scheduler:operate     scheduler operations
--   audit:read            audit trail
--
-- ADR 0006 conventions on every table.

SET search_path TO app, public;

CREATE TYPE rbac_status AS ENUM ('active', 'inactive');



CREATE TABLE permissions (
    permissions_id BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    uuid           UUID NOT NULL UNIQUE DEFAULT gen_random_uuid(),
    code           TEXT NOT NULL UNIQUE,
    description    TEXT NOT NULL,
    is_active      BOOLEAN NOT NULL DEFAULT true,
    status         rbac_status NOT NULL DEFAULT 'active',
    created_at     TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at     TIMESTAMPTZ NOT NULL DEFAULT now()
);

CREATE INDEX idx_permissions_status ON permissions(status);
CREATE INDEX idx_permissions_active ON permissions(is_active);

CREATE TRIGGER trg_permissions_updated_at BEFORE UPDATE ON permissions
    FOR EACH ROW EXECUTE FUNCTION set_updated_at();



CREATE TABLE roles (
    roles_id    BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    uuid        UUID NOT NULL UNIQUE DEFAULT gen_random_uuid(),
    code        TEXT NOT NULL UNIQUE,
    name        TEXT NOT NULL,
    description TEXT,
    is_system   BOOLEAN NOT NULL DEFAULT false,
    is_active   BOOLEAN NOT NULL DEFAULT true,
    status      rbac_status NOT NULL DEFAULT 'active',
    created_at  TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at  TIMESTAMPTZ NOT NULL DEFAULT now()
);

CREATE INDEX idx_roles_status ON roles(status);
CREATE INDEX idx_roles_active ON roles(is_active);

CREATE TRIGGER trg_roles_updated_at BEFORE UPDATE ON roles
    FOR EACH ROW EXECUTE FUNCTION set_updated_at();



CREATE TABLE role_permissions (
    role_permissions_id BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    uuid                UUID NOT NULL UNIQUE DEFAULT gen_random_uuid(),
    roles_id            BIGINT NOT NULL REFERENCES roles(roles_id) ON DELETE CASCADE,
    permissions_id      BIGINT NOT NULL REFERENCES permissions(permissions_id) ON DELETE CASCADE,
    is_active           BOOLEAN NOT NULL DEFAULT true,
    status              rbac_status NOT NULL DEFAULT 'active',
    created_at          TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at          TIMESTAMPTZ NOT NULL DEFAULT now(),
    UNIQUE (roles_id, permissions_id)
);

CREATE INDEX idx_role_permissions_permission ON role_permissions(permissions_id);
CREATE INDEX idx_role_permissions_status     ON role_permissions(status);
CREATE INDEX idx_role_permissions_active     ON role_permissions(is_active);

CREATE TRIGGER trg_role_permissions_updated_at BEFORE UPDATE ON role_permissions
    FOR EACH ROW EXECUTE FUNCTION set_updated_at();



CREATE TABLE user_roles (
    user_roles_id BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    uuid          UUID NOT NULL UNIQUE DEFAULT gen_random_uuid(),
    users_id      BIGINT NOT NULL REFERENCES users(users_id) ON DELETE CASCADE,
    roles_id      BIGINT NOT NULL REFERENCES roles(roles_id) ON DELETE CASCADE,
    granted_by    BIGINT REFERENCES users(users_id) ON DELETE SET NULL,
    is_active     BOOLEAN NOT NULL DEFAULT true,
    status        rbac_status NOT NULL DEFAULT 'active',
    created_at    TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at    TIMESTAMPTZ NOT NULL DEFAULT now(),
    UNIQUE (users_id, roles_id)
);

CREATE INDEX idx_user_roles_role       ON user_roles(roles_id);
CREATE INDEX idx_user_roles_granted_by ON user_roles(granted_by);
CREATE INDEX idx_user_roles_status     ON user_roles(status);
CREATE INDEX idx_user_roles_active     ON user_roles(is_active);

CREATE TRIGGER trg_user_roles_updated_at BEFORE UPDATE ON user_roles
    FOR EACH ROW EXECUTE FUNCTION set_updated_at();



-- =====================================================================
-- Seeds
-- =====================================================================

INSERT INTO permissions (code, description) VALUES
    ('providers:read',    'Read providers, notification policy, average flag and webhooks'),
    ('providers:write',   'Change providers, notification policy, average flag and webhooks'),
    ('imports:write',     'Run bulk imports'),
    ('users:read',        'Read accounts, their roles and limits'),
    ('users:write',       'Change account status, business role and limits'),
    ('roles:write',       'Assign staff roles'),
    ('billing:read',      'Read plans and quotas'),
    ('billing:write',     'Change plans and quotas'),
    ('scheduler:operate', 'Operate the scheduler'),
    ('audit:read',        'Read the audit trail');

INSERT INTO roles (code, name, description, is_system) VALUES
    ('super_admin',       'Super admin',       'Every permission',                         true),
    ('provider_manager',  'Provider manager',  'Catalog, imports, notifications, scheduler', true),
    ('user_manager',      'User manager',      'Accounts and their limits',                true),
    ('billing_manager',   'Billing manager',   'Plans and quotas',                         true),
    ('read_only_auditor', 'Read-only auditor', 'Read everything, change nothing',          true);

INSERT INTO role_permissions (roles_id, permissions_id)
SELECT r.roles_id, p.permissions_id
FROM roles r
JOIN permissions p ON
    r.code = 'super_admin'
    OR (r.code = 'provider_manager'  AND p.code IN ('providers:read', 'providers:write', 'imports:write', 'scheduler:operate'))
    OR (r.code = 'user_manager'      AND p.code IN ('users:read', 'users:write'))
    OR (r.code = 'billing_manager'   AND p.code IN ('billing:read', 'billing:write', 'users:read'))
    OR (r.code = 'read_only_auditor' AND p.code IN ('providers:read', 'users:read', 'billing:read', 'audit:read'));
