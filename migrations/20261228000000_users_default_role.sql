-- Default staff role (plan 2026-12-28).
--
-- An account may hold several staff roles (`user_roles`) but works with one
-- at a time: the active role. `users.default_roles_id` is the one it starts
-- with after signing in. The composite key only accepts a role assigned to
-- that same user, and clears the default when the assignment is removed.
--
-- NULL with roles assigned (rows written by the previous API version) means
-- "the first assigned role", which is also how existing staff is filled in.
--
-- No extra index: the referential check looks users up by `users_id`, the PK.

SET search_path TO app, public;

ALTER TABLE users
    ADD COLUMN default_roles_id BIGINT,
    ADD CONSTRAINT fk_users_default_role
        FOREIGN KEY (users_id, default_roles_id)
        REFERENCES user_roles (users_id, roles_id)
        ON DELETE SET NULL (default_roles_id);

UPDATE users u
SET default_roles_id = assigned.roles_id
FROM (
    SELECT ur.users_id, MIN(ur.roles_id) AS roles_id
    FROM user_roles ur
    JOIN roles r ON r.roles_id = ur.roles_id AND r.is_active AND r.status = 'active'
    WHERE ur.is_active AND ur.status = 'active'
    GROUP BY ur.users_id
) AS assigned
WHERE assigned.users_id = u.users_id;
