// src/admin/users.rs
//
// Account administration (Fase 4):
//
//   GET /admin/me                         → caller's kind, roles, active role and its permissions
//   PUT /admin/me/default-role            ← {"role": "…"}  (one of the caller's own roles)
//   GET /admin/users?status=&email=&role=&skip=&limit=
//   POST /admin/users                     ← {"email", "password", "locale"?}  → 201, without staff roles
//   GET /admin/users/{id}                 → account + staff roles + limits
//   PUT /admin/users/{id}/status          ← {"status": "active|suspended|banned|deleted"}
//   PUT /admin/users/{id}/role            ← {"role": "user|developer|admin"}   (business role)
//   GET /admin/users/{id}/staff-roles
//   PUT /admin/users/{id}/staff-roles     ← {"roles": ["provider_manager", …], "default_role"?: "…"} (replaces)
//   GET /admin/roles                      → staff roles with their permissions
//   GET /admin/permissions                → every permission a role can grant
//   PUT /admin/roles/{code}/permissions   ← {"permissions": ["users:read", …]} (replaces)
//
// Taking an account out of `active` revokes its sessions and evicts its
// API keys and permissions from the cache, so it loses access at once.
// Only `super_admin` gives or takes away that role, or changes the status of
// an account that holds it: `roles:assign` and `users:status` alone cannot.
// Anyone else gives only roles that grant nothing beyond their active one.
// Staff cannot change their own status, nor their own staff roles unless
// they act as `super_admin` and keep it (no self-lockout, no
// self-escalation); the break-glass token can. Choosing which of their own
// roles they start with is neither, so any staff member may.

use std::collections::{BTreeSet, HashMap};

use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::{Extension, Json};
use serde::Deserialize;
use serde_json::{json, Value as JsonValue};
use tracing::info;
use uuid::Uuid;

use super::access::{evict_permissions, AdminPrincipal, DELETE_USERS};
use crate::app_state::AppState;
use crate::auth::extract::evict_api_key;
use crate::auth::handlers::{create_account, RegisterRequest, UserView};
use crate::error::AppError;
use crate::repository::rbac_repo::{self, AssignedRole, RolePermissionsUpdate};
use crate::repository::{api_keys_repo, refresh_tokens_repo, users_repo};

const DEFAULT_PAGE: i64 = 50;
const MAX_PAGE: i64 = 200;
const STATUSES: &[&str] = &["active", "suspended", "banned", "deleted"];
/// Only edited by someone acting with it, and never without
/// [`SUPER_ADMIN_PERMISSIONS`]: with those it can grant itself the rest back,
/// so no edit leaves the system without someone able to manage roles.
const SUPER_ADMIN: &str = "super_admin";
const SUPER_ADMIN_PERMISSIONS: &[&str] = &["users:read", "roles:read", "roles:assign", "roles:permissions"];
const BUSINESS_ROLES: &[&str] = &["user", "developer", "admin"];

#[derive(Debug, Deserialize)]
pub struct StatusChange {
	status: String,
}

#[derive(Debug, Deserialize)]
pub struct RoleChange {
	role: String,
}

#[derive(Debug, Deserialize)]
pub struct StaffRoles {
	roles:        Vec<String>,
	default_role: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct RolePermissions {
	permissions: Vec<String>,
}

fn pool(state: &AppState) -> Result<&sqlx::PgPool, AppError> {
	state
		.pool
		.as_ref()
		.ok_or_else(|| AppError::internal("requires persistence, which is not configured"))
}

async fn user_by_uuid(pool: &sqlx::PgPool, id: Uuid) -> Result<users_repo::UserRow, AppError> {
	users_repo::find_by_uuid(pool, id).await?.ok_or_else(|| AppError::NotFound(format!("user `{id}` not found")))
}

async fn holds_super_admin(pool: &sqlx::PgPool, users_id: i64) -> Result<bool, AppError> {
	Ok(rbac_repo::roles_for_user(pool, users_id).await?.iter().any(|role| role.code == SUPER_ADMIN))
}

/// Nobody gives a role that grants what their active role does not: with a
/// second account it would be a way to get any permission. Roles the account
/// already has may stay.
async fn ensure_can_assign(
	pool:      &sqlx::PgPool,
	principal: &AdminPrincipal,
	users_id:  i64,
	roles:     &[String],
) -> Result<(), AppError> {
	let current = rbac_repo::roles_for_user(pool, users_id).await?;
	let catalog = rbac_repo::list_roles(pool).await?;
	let beyond: Vec<&str> = catalog
		.iter()
		.filter(|role| roles.contains(&role.code) && !current.iter().any(|held| held.code == role.code))
		.filter(|role| !role.permissions.iter().all(|permission| principal.has(permission)))
		.map(|role| role.code.as_str())
		.collect();
	if !beyond.is_empty() {
		return Err(AppError::Forbidden(format!("cannot give roles that grant more than yours: {beyond:?}")));
	}
	Ok(())
}

fn ensure_not_self(principal: &AdminPrincipal, users_id: i64, what: &str) -> Result<(), AppError> {
	if principal.users_id() == Some(users_id) {
		return Err(AppError::Forbidden(format!("staff cannot change their own {what}")));
	}
	Ok(())
}

pub async fn me(Extension(principal): Extension<AdminPrincipal>) -> Json<JsonValue> {
	Json(match principal {
		AdminPrincipal::BreakGlass => json!({ "data": { "kind": "break_glass", "permissions": ["*"] } }),
		AdminPrincipal::Staff { active, roles, .. } => json!({
			"data": {
				"kind": "staff",
				"permissions": active.permissions,
				"active_role": active.code,
				"default_role": default_role(&roles),
				"roles": roles.iter().map(|role| json!({ "code": role.code, "name": role.name })).collect::<Vec<_>>(),
			}
		}),
	})
}

pub async fn put_my_default_role(
	State(state): State<AppState>,
	Extension(principal): Extension<AdminPrincipal>,
	Json(body): Json<RoleChange>,
) -> Result<Json<JsonValue>, AppError> {
	let role = body.role.trim();
	let users_id = principal
		.users_id()
		.ok_or_else(|| AppError::bad_request("no-account", "the shared admin token has no default role"))?;
	if !rbac_repo::set_default_role(pool(&state)?, users_id, role).await? {
		return Err(AppError::bad_request("invalid-default-role", format!("`{role}` is not one of your roles")));
	}
	evict_permissions(&state.cache, users_id).await;
	info!(target: "audit", users_id, role, "own default staff role changed");
	Ok(Json(json!({ "data": { "default_role": role } })))
}

/// Repositories return the default role first.
fn default_role(roles: &[AssignedRole]) -> Option<&str> {
	roles.first().map(|role| role.code.as_str())
}

fn role_codes(roles: &[AssignedRole]) -> BTreeSet<&str> {
	roles.iter().map(|role| role.code.as_str()).collect()
}

/// `permissions` is everything the user can reach by switching roles.
fn staff_roles_body(id: Uuid, roles: &[AssignedRole]) -> Json<JsonValue> {
	let permissions: BTreeSet<&String> = roles.iter().flat_map(|role| &role.permissions).collect();
	Json(json!({
		"data": {
			"id": id,
			"roles": role_codes(roles),
			"default_role": default_role(roles),
			"permissions": permissions,
		}
	}))
}

pub async fn list_users(
	State(state): State<AppState>,
	Query(params): Query<HashMap<String, String>>,
) -> Result<Json<JsonValue>, AppError> {
	let number = |key: &str, default: i64| -> Result<i64, AppError> {
		match params.get(key).map(|value| value.trim()).filter(|value| !value.is_empty()) {
			None => Ok(default),
			Some(raw) => raw
				.parse::<i64>()
				.ok()
				.filter(|value| *value >= 0)
				.ok_or_else(|| AppError::bad_request("invalid-query", format!("invalid `{key}` `{raw}`"))),
		}
	};
	let skip = number("skip", 0)?;
	let limit = number("limit", DEFAULT_PAGE)?.clamp(1, MAX_PAGE);
	let status = params.get("status").map(|value| value.trim()).filter(|value| !value.is_empty());
	if let Some(status) = status
		&& !STATUSES.contains(&status) && status != "pending_verification"
	{
		return Err(AppError::bad_request("invalid-query", format!("invalid `status` `{status}`")));
	}
	let email = params.get("email").map(|value| value.trim()).filter(|value| !value.is_empty());
	let role = params.get("role").map(|value| value.trim()).filter(|value| !value.is_empty());

	let (users, total) =
		users_repo::list_for_admin(pool(&state)?, users_repo::UserFilter { status, email, role, skip, limit }).await?;
	Ok(Json(json!({ "data": users, "meta": { "total": total, "skip": skip, "limit": limit } })))
}

/// The account starts active and without staff roles: granting them needs
/// `roles:assign`, through `PUT /admin/users/{id}/staff-roles`.
pub async fn create_user(
	State(state): State<AppState>,
	Extension(principal): Extension<AdminPrincipal>,
	Json(body): Json<RegisterRequest>,
) -> Result<(StatusCode, Json<JsonValue>), AppError> {
	let user = create_account(pool(&state)?, body).await?;
	info!(target: "audit", user = %user.uuid, by = ?principal.users_id(), "account created");
	Ok((StatusCode::CREATED, Json(json!({ "data": UserView::from(&user) }))))
}

pub async fn get_user(State(state): State<AppState>, Path(id): Path<Uuid>) -> Result<Json<JsonValue>, AppError> {
	let pool = pool(&state)?;
	let user = user_by_uuid(pool, id).await?;
	let staff_roles = rbac_repo::roles_for_user(pool, user.users_id).await?;
	let limits = users_repo::limits_for_user(pool, user.users_id).await?;
	let keys = api_keys_repo::list_for_user(pool, user.users_id).await?;
	Ok(Json(json!({
		"data": {
			"id": user.uuid,
			"email": user.email,
			"role": user.role,
			"status": user.status,
			"locale": user.locale,
			"email_verified_at": user.email_verified_at,
			"last_login_at": user.last_login_at,
			"created_at": user.created_at,
			"staff_roles": role_codes(&staff_roles),
			"default_role": default_role(&staff_roles),
			"limits": limits,
			"api_keys": keys,
		}
	})))
}

pub async fn put_status(
	State(state): State<AppState>,
	Extension(principal): Extension<AdminPrincipal>,
	Path(id): Path<Uuid>,
	Json(body): Json<StatusChange>,
) -> Result<Json<JsonValue>, AppError> {
	let status = body.status.trim();
	if !STATUSES.contains(&status) {
		return Err(AppError::bad_request("invalid-status", format!("`status` must be one of {STATUSES:?}")));
	}
	if status == "deleted" && !principal.has(DELETE_USERS) {
		return Err(AppError::Forbidden(format!("requires the `{DELETE_USERS}` permission")));
	}
	let pool = pool(&state)?;
	let user = user_by_uuid(pool, id).await?;
	ensure_not_self(&principal, user.users_id, "status")?;
	if !principal.acts_as(SUPER_ADMIN) && holds_super_admin(pool, user.users_id).await? {
		return Err(AppError::Forbidden(format!("only `{SUPER_ADMIN}` can change the status of a `{SUPER_ADMIN}` account")));
	}

	users_repo::set_status(pool, id, status).await?;
	if status != "active" {
		refresh_tokens_repo::revoke_all_for_user(pool, user.users_id).await?;
	}
	for prefix in api_keys_repo::prefixes_for_user(pool, user.users_id).await? {
		evict_api_key(&state.cache, &prefix).await;
	}
	evict_permissions(&state.cache, user.users_id).await;
	info!(target: "audit", user = %id, status, by = ?principal.users_id(), "account status changed");
	Ok(Json(json!({ "data": { "id": id, "status": status } })))
}

pub async fn put_role(
	State(state): State<AppState>,
	Extension(principal): Extension<AdminPrincipal>,
	Path(id): Path<Uuid>,
	Json(body): Json<RoleChange>,
) -> Result<Json<JsonValue>, AppError> {
	let role = body.role.trim();
	if !BUSINESS_ROLES.contains(&role) {
		return Err(AppError::bad_request("invalid-role", format!("`role` must be one of {BUSINESS_ROLES:?}")));
	}
	users_repo::set_role(pool(&state)?, id, role).await?.ok_or_else(|| AppError::NotFound(format!("user `{id}` not found")))?;
	info!(target: "audit", user = %id, role, by = ?principal.users_id(), "business role changed");
	Ok(Json(json!({ "data": { "id": id, "role": role } })))
}

pub async fn get_staff_roles(State(state): State<AppState>, Path(id): Path<Uuid>) -> Result<Json<JsonValue>, AppError> {
	let pool = pool(&state)?;
	let user = user_by_uuid(pool, id).await?;
	let roles = rbac_repo::roles_for_user(pool, user.users_id).await?;
	Ok(staff_roles_body(id, &roles))
}

pub async fn put_staff_roles(
	State(state): State<AppState>,
	Extension(principal): Extension<AdminPrincipal>,
	Path(id): Path<Uuid>,
	Json(body): Json<StaffRoles>,
) -> Result<Json<JsonValue>, AppError> {
	let pool = pool(&state)?;
	let user = user_by_uuid(pool, id).await?;
	if !principal.acts_as(SUPER_ADMIN) {
		ensure_not_self(&principal, user.users_id, "staff roles")?;
	}
	let mut roles: Vec<String> = body.roles.iter().map(|role| role.trim().to_string()).filter(|role| !role.is_empty()).collect();
	roles.sort();
	roles.dedup();
	if principal.users_id() == Some(user.users_id) && !roles.iter().any(|role| role == SUPER_ADMIN) {
		return Err(AppError::Forbidden(format!("staff cannot remove their own `{SUPER_ADMIN}` role")));
	}
	if !principal.acts_as(SUPER_ADMIN)
		&& holds_super_admin(pool, user.users_id).await? != roles.iter().any(|role| role == SUPER_ADMIN)
	{
		return Err(AppError::Forbidden(format!("only `{SUPER_ADMIN}` can give or take away the `{SUPER_ADMIN}` role")));
	}
	if !principal.acts_as(SUPER_ADMIN) {
		ensure_can_assign(pool, &principal, user.users_id, &roles).await?;
	}
	let default_role = body.default_role.as_deref().map(str::trim).filter(|role| !role.is_empty());
	if let Some(role) = default_role
		&& !roles.iter().any(|assigned| assigned == role)
	{
		return Err(AppError::bad_request("invalid-default-role", format!("`default_role` `{role}` must be one of `roles`")));
	}

	if let Err(unknown) = rbac_repo::set_user_roles(pool, user.users_id, &roles, default_role, principal.users_id()).await? {
		return Err(AppError::bad_request("invalid-roles", format!("unknown roles: {unknown:?}")));
	}
	evict_permissions(&state.cache, user.users_id).await;
	info!(target: "audit", user = %id, roles = ?roles, default_role, by = ?principal.users_id(), "staff roles changed");
	Ok(staff_roles_body(id, &rbac_repo::roles_for_user(pool, user.users_id).await?))
}

pub async fn list_roles(State(state): State<AppState>) -> Result<Json<JsonValue>, AppError> {
	Ok(Json(json!({ "data": rbac_repo::list_roles(pool(&state)?).await? })))
}

pub async fn list_permissions(State(state): State<AppState>) -> Result<Json<JsonValue>, AppError> {
	Ok(Json(json!({ "data": rbac_repo::list_permissions(pool(&state)?).await? })))
}

/// Except `super_admin`, nobody adds to a role a permission their active role
/// lacks: otherwise `roles:permissions` would be a way to get all of them.
pub async fn put_role_permissions(
	State(state): State<AppState>,
	Extension(principal): Extension<AdminPrincipal>,
	Path(code): Path<String>,
	Json(body): Json<RolePermissions>,
) -> Result<Json<JsonValue>, AppError> {
	if code == SUPER_ADMIN && !principal.acts_as(SUPER_ADMIN) {
		return Err(AppError::Forbidden(format!("only `{SUPER_ADMIN}` can change its own permissions")));
	}
	let permissions: BTreeSet<String> =
		body.permissions.iter().map(|code| code.trim().to_string()).filter(|code| !code.is_empty()).collect();
	if permissions.is_empty() {
		return Err(AppError::bad_request("invalid-permissions", "a role needs at least one permission"));
	}
	if code == SUPER_ADMIN && !SUPER_ADMIN_PERMISSIONS.iter().all(|required| permissions.contains(*required)) {
		return Err(AppError::bad_request(
			"invalid-permissions",
			format!("`{SUPER_ADMIN}` must keep {SUPER_ADMIN_PERMISSIONS:?}"),
		));
	}
	if !principal.acts_as(SUPER_ADMIN) {
		let roles = rbac_repo::list_roles(pool(&state)?).await?;
		let current = roles.iter().find(|role| role.code == code).map_or(&[][..], |role| &role.permissions);
		let beyond: Vec<&String> =
			permissions.iter().filter(|permission| !current.contains(permission) && !principal.has(permission)).collect();
		if !beyond.is_empty() {
			return Err(AppError::Forbidden(format!("cannot grant permissions you do not have: {beyond:?}")));
		}
	}
	let permissions: Vec<String> = permissions.into_iter().collect();
	match rbac_repo::set_role_permissions(pool(&state)?, &code, &permissions).await? {
		RolePermissionsUpdate::UnknownRole => Err(AppError::NotFound(format!("role `{code}` not found"))),
		RolePermissionsUpdate::UnknownPermissions(unknown) => {
			Err(AppError::bad_request("invalid-permissions", format!("unknown permissions: {unknown:?}")))
		}
		RolePermissionsUpdate::Saved(holders) => {
			for users_id in holders {
				evict_permissions(&state.cache, users_id).await;
			}
			info!(target: "audit", role = %code, permissions = ?permissions, by = ?principal.users_id(), "role permissions changed");
			Ok(Json(json!({ "data": { "code": code, "permissions": permissions } })))
		}
	}
}
