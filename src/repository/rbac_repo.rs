// src/repository/rbac_repo.rs
//
// Staff RBAC for `/admin/*` (migration `20261009030000_admin_rbac.sql`):
// users ─< user_roles >─ roles ─< role_permissions >─ permissions. Only
// active rows count at every hop.

use serde::{Deserialize, Serialize};
use sqlx::{FromRow, PgConnection, PgPool};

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
		 LEFT JOIN permissions p       ON p.permissions_id = rp.permissions_id AND p.is_active AND p.status = 'active'
		 WHERE r.is_active AND r.status = 'active'
		 GROUP BY r.roles_id
		 ORDER BY r.roles_id",
	)
	.fetch_all(pool)
	.await
}

#[derive(Debug)]
pub enum RoleCreation {
	Created(RoleRow),
	NameTaken,
	UnknownPermissions(Vec<String>),
}

/// Create a role. Its code is `base_code`, with a number added when taken.
pub async fn create_role(
	pool:             &PgPool,
	base_code:        &str,
	name:             &str,
	description:      Option<&str>,
	permission_codes: &[String],
) -> Result<RoleCreation, sqlx::Error> {
	let unknown = unknown_permissions(pool, permission_codes).await?;
	if !unknown.is_empty() {
		return Ok(RoleCreation::UnknownPermissions(unknown));
	}
	let mut transaction = pool.begin().await?;
	let mut code = base_code.to_string();
	let mut suffix = 1;
	let roles_id: i64 = loop {
		let created = sqlx::query_scalar(
			"INSERT INTO roles (code, name, description) VALUES ($1, $2, $3) ON CONFLICT DO NOTHING RETURNING roles_id",
		)
		.bind(&code)
		.bind(name)
		.bind(description)
		.fetch_optional(&mut *transaction)
		.await?;
		if let Some(roles_id) = created {
			break roles_id;
		}
		let name_taken: bool = sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM roles WHERE lower(name) = lower($1))")
			.bind(name)
			.fetch_one(&mut *transaction)
			.await?;
		if name_taken {
			return Ok(RoleCreation::NameTaken);
		}
		suffix += 1;
		code = format!("{base_code}_{suffix}");
	};
	grant(&mut transaction, roles_id, permission_codes).await?;
	transaction.commit().await?;
	Ok(RoleCreation::Created(RoleRow {
		code,
		name: name.to_string(),
		description: description.map(str::to_string),
		is_system: false,
		permissions: permission_codes.to_vec(),
	}))
}

#[derive(Debug, PartialEq, Eq)]
pub enum RoleRename {
	/// Saved; carries the users holding the role, whose cached roles are stale.
	Saved(Vec<i64>),
	UnknownRole,
	BuiltIn,
	NameTaken,
}

pub async fn rename_role(pool: &PgPool, code: &str, name: &str, description: Option<&str>) -> Result<RoleRename, sqlx::Error> {
	let mut transaction = pool.begin().await?;
	let (roles_id, is_system) = match lock_role(&mut transaction, code).await? {
		Some(role) => role,
		None => return Ok(RoleRename::UnknownRole),
	};
	if is_system {
		return Ok(RoleRename::BuiltIn);
	}
	let renamed = sqlx::query("UPDATE roles SET name = $2, description = $3 WHERE roles_id = $1")
		.bind(roles_id)
		.bind(name)
		.bind(description)
		.execute(&mut *transaction)
		.await;
	match renamed {
		Err(sqlx::Error::Database(error)) if error.is_unique_violation() => return Ok(RoleRename::NameTaken),
		other => other?,
	};
	let holders = holders(&mut transaction, roles_id).await?;
	transaction.commit().await?;
	Ok(RoleRename::Saved(holders))
}

#[derive(Debug, PartialEq, Eq)]
pub enum RoleDeletion {
	Deleted,
	UnknownRole,
	BuiltIn,
	/// Accounts holding it, which would lose their access.
	InUse(i64),
}

/// Delete a role nobody holds. Deleted accounts do not count.
pub async fn delete_role(pool: &PgPool, code: &str) -> Result<RoleDeletion, sqlx::Error> {
	let mut transaction = pool.begin().await?;
	// The lock also holds back an assignment made at the same time.
	let (roles_id, is_system) = match lock_role(&mut transaction, code).await? {
		Some(role) => role,
		None => return Ok(RoleDeletion::UnknownRole),
	};
	if is_system {
		return Ok(RoleDeletion::BuiltIn);
	}
	let in_use: i64 = sqlx::query_scalar(
		"SELECT COUNT(*) FROM user_roles ur JOIN users u ON u.users_id = ur.users_id
		 WHERE ur.roles_id = $1 AND u.status <> 'deleted'",
	)
	.bind(roles_id)
	.fetch_one(&mut *transaction)
	.await?;
	if in_use > 0 {
		return Ok(RoleDeletion::InUse(in_use));
	}
	sqlx::query("DELETE FROM roles WHERE roles_id = $1").bind(roles_id).execute(&mut *transaction).await?;
	transaction.commit().await?;
	Ok(RoleDeletion::Deleted)
}

/// Id of an active role and whether it is built in. The lock makes
/// simultaneous changes to one role apply one after the other.
async fn lock_role(connection: &mut PgConnection, code: &str) -> Result<Option<(i64, bool)>, sqlx::Error> {
	sqlx::query_as("SELECT roles_id, is_system FROM roles WHERE code = $1 AND is_active AND status = 'active' FOR UPDATE")
		.bind(code)
		.fetch_optional(connection)
		.await
}

async fn holders(connection: &mut PgConnection, roles_id: i64) -> Result<Vec<i64>, sqlx::Error> {
	sqlx::query_scalar("SELECT users_id FROM user_roles WHERE roles_id = $1").bind(roles_id).fetch_all(connection).await
}

/// Change the default among the roles already assigned to the user. `false`
/// when `role_code` is not one of them.
pub async fn set_default_role(pool: &PgPool, users_id: i64, role_code: &str) -> Result<bool, sqlx::Error> {
	let updated = sqlx::query(
		"UPDATE users u
		 SET default_roles_id = ur.roles_id
		 FROM user_roles ur
		 JOIN roles r ON r.roles_id = ur.roles_id AND r.is_active AND r.status = 'active'
		 WHERE u.users_id = $1 AND ur.users_id = u.users_id AND ur.is_active AND ur.status = 'active' AND r.code = $2",
	)
	.bind(users_id)
	.bind(role_code)
	.execute(pool)
	.await?;
	Ok(updated.rows_affected() > 0)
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

#[derive(Debug, Clone, FromRow, Serialize)]
pub struct PermissionRow {
	pub code:        String,
	pub description: String,
}

pub async fn list_permissions(pool: &PgPool) -> Result<Vec<PermissionRow>, sqlx::Error> {
	sqlx::query_as::<_, PermissionRow>(
		"SELECT code, description FROM permissions WHERE is_active AND status = 'active' ORDER BY permissions_id",
	)
	.fetch_all(pool)
	.await
}

#[derive(Debug, PartialEq, Eq)]
pub enum RolePermissionsUpdate {
	/// Saved; carries the users holding the role, whose cached roles are stale.
	Saved(Vec<i64>),
	UnknownRole,
	UnknownPermissions(Vec<String>),
}

async fn unknown_permissions(pool: &PgPool, codes: &[String]) -> Result<Vec<String>, sqlx::Error> {
	let known: Vec<String> =
		sqlx::query_scalar("SELECT code FROM permissions WHERE code = ANY($1) AND is_active AND status = 'active'")
			.bind(codes)
			.fetch_all(pool)
			.await?;
	Ok(codes.iter().filter(|code| !known.contains(code)).cloned().collect())
}

async fn grant(connection: &mut PgConnection, roles_id: i64, permission_codes: &[String]) -> Result<(), sqlx::Error> {
	sqlx::query(
		"INSERT INTO role_permissions (roles_id, permissions_id)
		 SELECT $1, permissions_id FROM permissions WHERE code = ANY($2)
		 ON CONFLICT (roles_id, permissions_id) DO UPDATE SET is_active = true, status = 'active'",
	)
	.bind(roles_id)
	.bind(permission_codes)
	.execute(connection)
	.await?;
	Ok(())
}

/// Replace the permissions a role grants. Nothing changes unless `Saved`.
pub async fn set_role_permissions(
	pool:             &PgPool,
	role_code:        &str,
	permission_codes: &[String],
) -> Result<RolePermissionsUpdate, sqlx::Error> {
	let unknown = unknown_permissions(pool, permission_codes).await?;
	if !unknown.is_empty() {
		return Ok(RolePermissionsUpdate::UnknownPermissions(unknown));
	}

	let mut transaction = pool.begin().await?;
	let Some((roles_id, _)) = lock_role(&mut transaction, role_code).await? else {
		return Ok(RolePermissionsUpdate::UnknownRole);
	};
	sqlx::query(
		"DELETE FROM role_permissions rp USING permissions p
		 WHERE rp.permissions_id = p.permissions_id AND rp.roles_id = $1 AND NOT (p.code = ANY($2))",
	)
	.bind(roles_id)
	.bind(permission_codes)
	.execute(&mut *transaction)
	.await?;
	grant(&mut transaction, roles_id, permission_codes).await?;
	let holders = holders(&mut transaction, roles_id).await?;
	transaction.commit().await?;
	Ok(RolePermissionsUpdate::Saved(holders))
}
