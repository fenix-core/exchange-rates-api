-- Staff roles can be created, renamed and deleted, each with its own
-- permission. Only `super_admin` starts with them.
--
-- Names are unique whatever the case, so two roles cannot be confused in the
-- management app. The previous API version ignores all of this.

SET search_path TO app, public;

CREATE UNIQUE INDEX uq_roles_name ON roles (lower(name));

INSERT INTO permissions (code, description) VALUES
    ('roles:create', 'Create staff roles'),
    ('roles:update', 'Change the name and description of staff roles'),
    ('roles:delete', 'Delete staff roles nobody holds');

INSERT INTO role_permissions (roles_id, permissions_id)
SELECT r.roles_id, p.permissions_id
FROM roles r
JOIN permissions p ON p.code IN ('roles:create', 'roles:update', 'roles:delete')
WHERE r.code = 'super_admin';
