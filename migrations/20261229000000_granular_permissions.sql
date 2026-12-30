-- One permission per action. The first catalog (`20261009030000`) bundled
-- several: `users:write` covered creating, suspending and limits, and
-- `providers:*` also covered webhooks and the notification policy.
--
-- Every role keeps exactly the access it has now, including roles whose
-- permissions were edited: each new permission goes to the holders of the one
-- it is split from.
--
-- `users:write` and `roles:write` are fully replaced, but stay active because
-- the previous API version still requires them during the rollout. This version
-- hides them (`rbac_repo::RETIRED_PERMISSIONS`); a later migration deletes them.

SET search_path TO app, public;

INSERT INTO permissions (code, description) VALUES
    ('notifications:read',  'Read the notification policy, global and per provider'),
    ('notifications:write', 'Change the notification policy, global and per provider'),
    ('webhooks:read',       'Read webhooks and their deliveries'),
    ('webhooks:create',     'Create webhooks'),
    ('webhooks:test',       'Send test deliveries to webhooks'),
    ('webhooks:delete',     'Deactivate webhooks'),
    ('imports:read',        'Read the progress and result of bulk imports'),
    ('users:create',        'Create accounts'),
    ('users:status',        'Suspend, ban and reactivate accounts'),
    ('users:delete',        'Delete accounts'),
    ('users:role',          'Change the business role of accounts'),
    ('users:limits',        'Change the quotas and trial of accounts'),
    ('users:key_limits',    'Change the quotas of API keys'),
    ('roles:read',          'Read staff roles and the permissions they grant'),
    ('roles:assign',        'Assign staff roles to accounts and remove them'),
    ('roles:permissions',   'Change the permissions staff roles grant');

INSERT INTO role_permissions (roles_id, permissions_id)
SELECT rp.roles_id, added.permissions_id
FROM (VALUES
    ('providers:read',  'notifications:read'),
    ('providers:read',  'webhooks:read'),
    ('providers:write', 'notifications:write'),
    ('providers:write', 'webhooks:create'),
    ('providers:write', 'webhooks:test'),
    ('providers:write', 'webhooks:delete'),
    ('imports:write',   'imports:read'),
    ('users:write',     'users:create'),
    ('users:write',     'users:status'),
    ('users:write',     'users:delete'),
    ('users:write',     'users:role'),
    ('users:write',     'users:limits'),
    ('users:write',     'users:key_limits'),
    ('users:read',      'roles:read'),
    ('roles:write',     'roles:assign'),
    ('roles:write',     'roles:permissions')
) AS split (old_code, new_code)
JOIN permissions old      ON old.code = split.old_code
JOIN permissions added    ON added.code = split.new_code
JOIN role_permissions rp  ON rp.permissions_id = old.permissions_id AND rp.is_active AND rp.status = 'active';

UPDATE permissions SET description = 'Read whether providers count towards the average' WHERE code = 'providers:read';
UPDATE permissions SET description = 'Change whether providers count towards the average' WHERE code = 'providers:write';
UPDATE permissions SET description = 'Read accounts, with their roles, limits and API keys' WHERE code = 'users:read';

-- No route requires these two: granting them did nothing. The migration that
-- brings their first endpoint reactivates them.
UPDATE permissions SET is_active = false, status = 'inactive' WHERE code IN ('scheduler:operate', 'audit:read');
