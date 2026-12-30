-- Temporary exception to TLS certificate validation, per provider.
--
-- Certificates are always validated. When a source breaks its own chain
-- (BCV has served the wrong intermediate), staff can accept its invalid
-- certificates until this instant, without restarting anything: it is read
-- before every fetch attempt. NULL or past = validated.
--
-- Meanwhile somebody intercepting that connection could forge the rate, so it
-- has its own permissions, which only `super_admin` starts with.

SET search_path TO app, public;

ALTER TABLE providers ADD COLUMN accept_invalid_certs_until TIMESTAMPTZ;

INSERT INTO permissions (code, description) VALUES
    ('providers:tls_read',  'Read whether invalid certificates of a provider are accepted'),
    ('providers:tls_write', 'Accept invalid certificates of a provider for a limited time');

INSERT INTO role_permissions (roles_id, permissions_id)
SELECT r.roles_id, p.permissions_id
FROM roles r
JOIN permissions p ON p.code IN ('providers:tls_read', 'providers:tls_write')
WHERE r.code = 'super_admin';
