// src/repository/rbac_repo.rs
//
// Staff RBAC for `/admin/*` (migration `20261009030000_admin_rbac.sql`):
// users ─< user_roles >─ roles ─< role_permissions >─ permissions. Only
// active rows count at every hop.

use serde::{Deserialize, Serialize};
use sqlx::{FromRow, PgPool};

/// A staff role assigned to a user, with the permissions it grants.
#[derive(Debug, Clone, FromRow, Serialize, Deserialize)]
pub struct AssignedRole {
	pub code:        String,
	pub name:        String,
	pub permissions: Vec<String>,
}

/// Staff roles of a user, the default one first. Without a stored default,
/// the first role assigned in catalog order takes its place.
pub async fn roles_for_user(pool: &PgPool, users_id: i64) -> Result<Vec<AssignedRole>, sqlx::Error> {
	sqlx::query_as::<_, AssignedRole>(
		"SELECT r.code, r.name,
		        COALESCE(ARRAY_AGG(p.code ORDER BY p.code) FILTER (WHERE p.code IS NOT NULL), '{}') AS permissions
		 FROM user_roles ur
		 JOIN users u ON u.users_id = ur.users_id
		 JOIN roles r ON r.roles_id = ur.roles_id AND r.is_active AND r.status = 'active'
		 LEFT JOIN role_permissions rp ON rp.roles_id = r.roles_id AND rp.is_active AND rp.status = 'active'
		 LEFT JOIN permissions p       ON p.permissions_id = rp.permissions_id AND p.is_active AND p.status = 'active'
		 WHERE ur.users_id = $1 AND ur.is_active AND ur.status = 'active'
		 GROUP BY r.roles_id, u.default_roles_id
		 ORDER BY (r.roles_id = u.default_roles_id) DESC NULLS LAST, r.roles_id",
	)
	.bind(users_id)
	.fetch_all(pool)
	.await
}

#[derive(Debug, Clone, FromRow, Serialize)]
pub struct RoleRow {
	pub code:        String,
	pub name:        String,
	pub description: Option<String>,
	pub is_system:   bool,
	pub permissions: Vec<String>,
}

pub async fn list_roles(pool: &PgPool) -> Result<Vec<RoleRow>, sqlx::Error> {
	sqlx::query_as::<_, RoleRow>(
		"SELECT r.code, r.name, r.description, r.is_system,
		        COALESCE(ARRAY_AGG(p.code ORDER BY p.code) FILTER (WHERE p.code IS NOT NULL), '{}') AS permissions
		 FROM roles r
		 LEFT JOIN role_permissions rp ON rp.roles_id = r.roles_id AND rp.is_active AND rp.status = 'active'
		 LEFT JOIN permissions p       ON p.permissions_id = rp.permissions_id AND p.is_active
		 WHERE r.is_active AND r.status = 'active'
		 GROUP BY r.roles_id
		 ORDER BY r.roles_id",
	)
	.fetch_all(pool)
	.await
}

/// Replace a user's staff roles with `role_codes`. `default_role` must be one
/// of them; without it the current default stays while still assigned, else
/// the first role takes its place. `Err(unknown)` lists codes that are not
/// active roles (nothing is changed then).
pub async fn set_user_roles(
	pool:         &PgPool,
	users_id:     i64,
	role_codes:   &[String],
	default_role: Option<&str>,
	granted_by:   Option<i64>,
) -> Result<Result<(), Vec<String>>, sqlx::Error> {
	let known: Vec<String> =
		sqlx::query_scalar("SELECT code FROM roles WHERE code = ANY($1) AND is_active AND status = 'active'")
			.bind(role_codes)
			.fetch_all(pool)
			.await?;
	let unknown: Vec<String> = role_codes.iter().filter(|code| !known.contains(code)).cloned().collect();
	if !unknown.is_empty() {
		return Ok(Err(unknown));
	}

	let mut transaction = pool.begin().await?;
	sqlx::query(
		"DELETE FROM user_roles ur USING roles r
		 WHERE ur.roles_id = r.roles_id AND ur.users_id = $1 AND NOT (r.code = ANY($2))",
	)
	.bind(users_id)
	.bind(role_codes)
	.execute(&mut *transaction)
	.await?;
	sqlx::query(
		"INSERT INTO user_roles (users_id, roles_id, granted_by)
		 SELECT $1, roles_id, $3 FROM roles WHERE code = ANY($2)
		 ON CONFLICT (users_id, roles_id) DO UPDATE SET is_active = true, status = 'active'",
	)
	.bind(users_id)
	.bind(role_codes)
	.bind(granted_by)
	.execute(&mut *transaction)
	.await?;
	// Removing the default's assignment has already cleared it (foreign key).
	sqlx::query(
		"UPDATE users u
		 SET default_roles_id = COALESCE(
		     (SELECT roles_id FROM roles WHERE code = $2),
		     u.default_roles_id,
		     (SELECT MIN(roles_id) FROM user_roles WHERE users_id = $1))
		 WHERE u.users_id = $1",
	)
	.bind(users_id)
	.bind(default_role)
	.execute(&mut *transaction)
	.await?;
	transaction.commit().await?;
	Ok(Ok(()))
}
