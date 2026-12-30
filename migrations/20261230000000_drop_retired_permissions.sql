-- `users:write` and `roles:write` were split into one permission per action by
-- `20261229000000_granular_permissions.sql` and kept only for the API version
-- that ran next to it during that rollout. Their grants go with them (cascade).

SET search_path TO app, public;

DELETE FROM permissions WHERE code IN ('users:write', 'roles:write');
