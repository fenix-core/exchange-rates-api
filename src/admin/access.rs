// src/admin/access.rs
//
// Who may call `/admin/*` and what for (Fase 4 RBAC):
//
//   * `Authorization: Bearer <ADMIN_API_TOKEN>` — break-glass super admin
//     (every permission). Bootstraps the first staff roles.
//   * `Authorization: Bearer <access token>` of an active user with staff
//     roles — the permissions of the *active* role only: the assigned role
//     named in [`STAFF_ROLE_HEADER`], else the user's default role
//     (assigned roles are cached [`ROLES_CACHE_TTL`]; role changes evict).
//
// Each route requires one permission ([`ROUTE_PERMISSIONS`], keyed by the
// matched route and method); a route missing from the table is denied to
// staff, so a new admin route is closed until it is classified. 401 = no
// valid credentials, 403 = valid but not allowed.

use std::time::Duration;

use axum::extract::{FromRequestParts, MatchedPath, Request, State};
use axum::http::header::AUTHORIZATION;
use axum::http::{HeaderValue, Method};
use axum::middleware::Next;
use axum::response::Response;
use tracing::warn;

use crate::app_state::AppState;
use crate::auth::extract::UserAuth;
use crate::cache::{Cache, CacheKey};
use crate::error::AppError;
use crate::repository::rbac_repo::{self, AssignedRole};

/// Names the assigned role a request acts with.
pub const STAFF_ROLE_HEADER: &str = "x-staff-role";
pub const ROLES_CACHE_TTL: Duration = Duration::from_secs(60);

/// The caller of an admin route, available to handlers as an extension.
#[derive(Debug, Clone)]
pub enum AdminPrincipal {
	BreakGlass,
	/// `roles` holds every assigned role, the default one first; `active`
	/// is the one whose permissions apply to this request.
	Staff { users_id: i64, active: AssignedRole, roles: Vec<AssignedRole> },
}

impl AdminPrincipal {
	pub fn has(&self, permission: &str) -> bool {
		match self {
			AdminPrincipal::BreakGlass => true,
			AdminPrincipal::Staff { active, .. } => active.permissions.iter().any(|granted| granted == permission),
		}
	}

	/// Whether the request acts with that role (the break-glass token acts with any).
	pub fn acts_as(&self, role: &str) -> bool {
		match self {
			AdminPrincipal::BreakGlass => true,
			AdminPrincipal::Staff { active, .. } => active.code == role,
		}
	}

	/// The staff user's id (`None` for the break-glass token).
	pub fn users_id(&self) -> Option<i64> {
		match self {
			AdminPrincipal::BreakGlass => None,
			AdminPrincipal::Staff { users_id, .. } => Some(*users_id),
		}
	}
}

/// Deleting an account shares its route with the other status changes, so the
/// handler asks for this one on top of the route's.
pub const DELETE_USERS: &str = "users:delete";

/// Permission each admin route requires: one per action, so a role can be
/// given any of them without the others.
pub const ROUTE_PERMISSIONS: &[(Method, &str, &str)] = &[
	(Method::GET, "/admin/providers/{code}/affects-average", "providers:read"),
	(Method::PUT, "/admin/providers/{code}/affects-average", "providers:write"),
	(Method::GET, "/admin/providers/{code}/tls-exception", "providers:tls_read"),
	(Method::PUT, "/admin/providers/{code}/tls-exception", "providers:tls_write"),
	(Method::DELETE, "/admin/providers/{code}/tls-exception", "providers:tls_write"),
	(Method::GET, "/admin/notification-policy", "notifications:read"),
	(Method::PUT, "/admin/notification-policy", "notifications:write"),
	(Method::GET, "/admin/providers/{code}/notification-policy", "notifications:read"),
	(Method::PUT, "/admin/providers/{code}/notification-policy", "notifications:write"),
	(Method::DELETE, "/admin/providers/{code}/notification-policy", "notifications:write"),
	(Method::GET, "/admin/webhooks", "webhooks:read"),
	(Method::POST, "/admin/webhooks", "webhooks:create"),
	(Method::GET, "/admin/webhooks/{id}", "webhooks:read"),
	(Method::DELETE, "/admin/webhooks/{id}", "webhooks:delete"),
	(Method::GET, "/admin/webhooks/{id}/deliveries", "webhooks:read"),
	(Method::POST, "/admin/webhooks/{id}/test", "webhooks:test"),
	(Method::POST, "/admin/providers/{code}/import", "imports:write"),
	(Method::GET, "/admin/providers/{code}/history-files", "imports:read"),
	(Method::POST, "/admin/providers/{code}/history-files/import", "imports:write"),
	(Method::GET, "/admin/import-formats", "imports:read"),
	(Method::GET, "/admin/imports", "imports:read"),
	(Method::GET, "/admin/imports/{id}", "imports:read"),
	(Method::GET, "/admin/plans", "billing:read"),
	(Method::PUT, "/admin/plans/{code}", "billing:write"),
	(Method::GET, "/admin/users", "users:read"),
	(Method::POST, "/admin/users", "users:create"),
	(Method::GET, "/admin/users/{id}", "users:read"),
	(Method::PUT, "/admin/users/{id}/status", "users:status"),
	(Method::PUT, "/admin/users/{id}/role", "users:role"),
	(Method::PUT, "/admin/users/{id}/limits", "users:limits"),
	(Method::PUT, "/admin/api-keys/{id}/limits", "users:key_limits"),
	(Method::GET, "/admin/users/{id}/staff-roles", "users:read"),
	(Method::PUT, "/admin/users/{id}/staff-roles", "roles:assign"),
	(Method::GET, "/admin/roles", "roles:read"),
	(Method::POST, "/admin/roles", "roles:create"),
	(Method::PUT, "/admin/roles/{code}", "roles:update"),
	(Method::DELETE, "/admin/roles/{code}", "roles:delete"),
	(Method::GET, "/admin/permissions", "roles:read"),
	(Method::PUT, "/admin/roles/{code}/permissions", "roles:permissions"),
];

/// `None` = any authenticated staff member (`/admin/me` and their own default
/// role); routes missing from the table require the impossible `"-"`.
pub fn required_permission(method: &Method, route: &str) -> Option<&'static str> {
	if matches!(route, "/admin/me" | "/admin/me/default-role") {
		return None;
	}
	let entry = ROUTE_PERMISSIONS.iter().find(|(known_method, known_route, _)| known_method == method && *known_route == route);
	Some(entry.map_or("-", |(_, _, permission)| permission))
}

pub async fn admin_auth(State(state): State<AppState>, request: Request, next: Next) -> Result<Response, AppError> {
	let route = request.extensions().get::<MatchedPath>().map(|path| path.as_str().to_string()).unwrap_or_default();
	let required = required_permission(request.method(), &route);

	let (mut parts, body) = request.into_parts();
	let principal = resolve_principal(&state, &mut parts).await?;
	if let Some(permission) = required
		&& !principal.has(permission)
	{
		return Err(AppError::Forbidden(format!("requires the `{permission}` permission")));
	}
	parts.extensions.insert(principal);
	Ok(next.run(Request::from_parts(parts, body)).await)
}

async fn resolve_principal(state: &AppState, parts: &mut axum::http::request::Parts) -> Result<AdminPrincipal, AppError> {
	let bearer = parts
		.headers
		.get(AUTHORIZATION)
		.and_then(|value| value.to_str().ok())
		.and_then(|value| value.strip_prefix("Bearer "))
		.map(str::trim)
		.ok_or(AppError::Unauthorized)?;

	if let Some(token) = state.admin_token.as_deref()
		&& super::constant_time_eq(bearer.as_bytes(), token.as_bytes())
	{
		return Ok(AdminPrincipal::BreakGlass);
	}
	if state.auth.is_none() || state.pool.is_none() {
		return Err(AppError::Unauthorized);
	}

	let user = UserAuth::from_request_parts(parts, state).await?;
	let roles = assigned_roles(state, user.users_id).await?;
	let active = active_role(&roles, parts.headers.get(STAFF_ROLE_HEADER))?.clone();
	Ok(AdminPrincipal::Staff { users_id: user.users_id, active, roles })
}

/// The role a request acts with. A requested role that is not assigned is an
/// error, never a silent fallback to another role's permissions.
fn active_role<'a>(roles: &'a [AssignedRole], requested: Option<&HeaderValue>) -> Result<&'a AssignedRole, AppError> {
	let default = roles.first().ok_or_else(|| AppError::Forbidden("not a staff member".to_string()))?;
	let Some(requested) = requested else {
		return Ok(default);
	};
	roles
		.iter()
		.find(|role| role.code.as_bytes() == requested.as_bytes())
		.ok_or_else(|| AppError::Forbidden("the requested staff role is not assigned to this account".to_string()))
}

async fn assigned_roles(state: &AppState, users_id: i64) -> Result<Vec<AssignedRole>, AppError> {
	let key = CacheKey::permissions(users_id);
	if let Some(cached) = state.cache.get(&key).await.ok().flatten().and_then(|raw| serde_json::from_str(&raw).ok()) {
		return Ok(cached);
	}
	let pool = state.pool.as_ref().ok_or(AppError::Unauthorized)?;
	let roles = rbac_repo::roles_for_user(pool, users_id).await?;
	if let Ok(serialized) = serde_json::to_string(&roles)
		&& let Err(error) = state.cache.set_ex(&key, &serialized, ROLES_CACHE_TTL).await
	{
		warn!(%error, "Could not cache staff roles.");
	}
	Ok(roles)
}

/// Drop a user's cached staff roles and permissions (roles or status changed).
pub async fn evict_permissions(cache: &Cache, users_id: i64) {
	if let Err(error) = cache.del(&CacheKey::permissions(users_id)).await {
		warn!(users_id, %error, "Could not evict staff permissions — they expire within the TTL.");
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn routes_missing_from_the_table_are_closed() {
		assert_eq!(required_permission(&Method::POST, "/admin/users"), Some("users:create"));
		assert_eq!(required_permission(&Method::GET, "/admin/me"), None);
		assert_eq!(required_permission(&Method::PUT, "/admin/me/default-role"), None);
		assert_eq!(required_permission(&Method::GET, "/admin/new-thing"), Some("-"));
		assert_eq!(required_permission(&Method::DELETE, "/admin/users/{id}"), Some("-"), "known route, unknown method");
	}

	#[test]
	fn break_glass_has_everything_staff_only_their_set() {
		assert!(AdminPrincipal::BreakGlass.has("roles:assign"));
		let roles = vec![role("read_only_auditor", &["users:read"]), role("user_manager", &["users:read", "users:status"])];
		let staff = AdminPrincipal::Staff { users_id: 1, active: roles[0].clone(), roles };
		assert!(staff.has("users:read"));
		assert!(!staff.has("users:status"), "only the active role counts");
		assert!(staff.acts_as("read_only_auditor"));
		assert!(!staff.acts_as("user_manager"), "assigned but not active");
	}

	fn role(code: &str, permissions: &[&str]) -> AssignedRole {
		AssignedRole {
			code:        code.to_string(),
			name:        code.to_string(),
			permissions: permissions.iter().map(ToString::to_string).collect(),
		}
	}

	#[test]
	fn active_role_is_the_requested_one_or_the_default() {
		let roles = [role("read_only_auditor", &[]), role("user_manager", &[])];
		assert_eq!(active_role(&roles, None).unwrap().code, "read_only_auditor");
		assert_eq!(active_role(&roles, Some(&HeaderValue::from_static("user_manager"))).unwrap().code, "user_manager");
		assert!(active_role(&roles, Some(&HeaderValue::from_static("super_admin"))).is_err(), "not assigned");
		assert!(active_role(&[], None).is_err(), "not staff");
	}
}
