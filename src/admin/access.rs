// src/admin/access.rs
//
// Who may call `/admin/*` and what for (Fase 4 RBAC):
//
//   * `Authorization: Bearer <ADMIN_API_TOKEN>` — break-glass super admin
//     (every permission). Bootstraps the first staff roles.
//   * `Authorization: Bearer <access token>` of an active user with staff
//     roles — the permissions of those roles (resolved user → roles →
//     permissions, cached [`PERMISSIONS_CACHE_TTL`]; role changes evict).
//
// Each route requires one permission ([`required_permission`], keyed by the
// matched route and method); a route missing from the table is denied to
// staff, so a new admin route is closed until it is classified. 401 = no
// valid credentials, 403 = valid but not allowed.

use std::collections::BTreeSet;
use std::time::Duration;

use axum::extract::{FromRequestParts, MatchedPath, Request, State};
use axum::http::header::AUTHORIZATION;
use axum::http::Method;
use axum::middleware::Next;
use axum::response::Response;
use tracing::warn;

use crate::app_state::AppState;
use crate::auth::extract::UserAuth;
use crate::cache::Cache;
use crate::error::AppError;
use crate::repository::rbac_repo;

pub const PERMISSIONS_CACHE_TTL: Duration = Duration::from_secs(60);

/// The caller of an admin route, available to handlers as an extension.
#[derive(Debug, Clone)]
pub enum AdminPrincipal {
	BreakGlass,
	Staff { users_id: i64, permissions: BTreeSet<String> },
}

impl AdminPrincipal {
	pub fn has(&self, permission: &str) -> bool {
		match self {
			AdminPrincipal::BreakGlass => true,
			AdminPrincipal::Staff { permissions, .. } => permissions.contains(permission),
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

/// Permission each admin route requires. `None` = any authenticated staff
/// member (`/admin/me`); unknown routes require the impossible `"-"`.
pub fn required_permission(method: &Method, route: &str) -> Option<&'static str> {
	let read = *method == Method::GET;
	let pick = |read_permission: &'static str, write_permission: &'static str| {
		Some(if read { read_permission } else { write_permission })
	};
	match route {
		"/admin/me" => None,
		"/admin/providers/{code}/import" | "/admin/imports/{id}" => Some("imports:write"),
		"/admin/notification-policy"
		| "/admin/providers/{code}/notification-policy"
		| "/admin/providers/{code}/affects-average"
		| "/admin/webhooks"
		| "/admin/webhooks/{id}"
		| "/admin/webhooks/{id}/deliveries"
		| "/admin/webhooks/{id}/test" => pick("providers:read", "providers:write"),
		"/admin/plans" | "/admin/plans/{code}" => pick("billing:read", "billing:write"),
		"/admin/users"
		| "/admin/users/{id}"
		| "/admin/users/{id}/status"
		| "/admin/users/{id}/role"
		| "/admin/users/{id}/limits"
		| "/admin/api-keys/{id}/limits"
		| "/admin/roles" => pick("users:read", "users:write"),
		"/admin/users/{id}/staff-roles" => pick("users:read", "roles:write"),
		_ => Some("-"),
	}
}

pub async fn admin_auth(State(state): State<AppState>, request: Request, next: Next) -> Result<Response, AppError> {
	let route = request.extensions().get::<MatchedPath>().map(|path| path.as_str().to_string()).unwrap_or_default();
	let required = required_permission(request.method(), &route);

	let (mut parts, body) = request.into_parts();
	let principal = resolve_principal(&state, &mut parts).await?;
	if let Some(permission) = required {
		if !principal.has(permission) {
			return Err(AppError::Forbidden(format!("requires the `{permission}` permission")));
		}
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

	if let Some(token) = state.admin_token.as_deref() {
		if super::constant_time_eq(bearer.as_bytes(), token.as_bytes()) {
			return Ok(AdminPrincipal::BreakGlass);
		}
	}
	if state.auth.is_none() || state.pool.is_none() {
		return Err(AppError::Unauthorized);
	}

	let user = UserAuth::from_request_parts(parts, state).await?;
	let permissions = permissions_of(state, user.users_id).await?;
	if permissions.is_empty() {
		return Err(AppError::Forbidden("not a staff member".to_string()));
	}
	Ok(AdminPrincipal::Staff { users_id: user.users_id, permissions })
}

async fn permissions_of(state: &AppState, users_id: i64) -> Result<BTreeSet<String>, AppError> {
	let key = permissions_cache_key(users_id);
	if let Some(cached) = state.cache.get(&key).await.ok().flatten().and_then(|raw| serde_json::from_str(&raw).ok()) {
		return Ok(cached);
	}
	let pool = state.pool.as_ref().ok_or(AppError::Unauthorized)?;
	let permissions: BTreeSet<String> = rbac_repo::permissions_for_user(pool, users_id).await?.into_iter().collect();
	if let Ok(serialized) = serde_json::to_string(&permissions) {
		if let Err(error) = state.cache.set_ex(&key, &serialized, PERMISSIONS_CACHE_TTL).await {
			warn!(%error, "Could not cache staff permissions.");
		}
	}
	Ok(permissions)
}

/// Drop a user's cached permissions (staff roles or status changed).
pub async fn evict_permissions(cache: &Cache, users_id: i64) {
	if let Err(error) = cache.del(&permissions_cache_key(users_id)).await {
		warn!(users_id, %error, "Could not evict staff permissions — they expire within the TTL.");
	}
}

fn permissions_cache_key(users_id: i64) -> String {
	format!("auth:perms:{users_id}")
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn reads_and_writes_map_to_distinct_permissions() {
		assert_eq!(required_permission(&Method::GET, "/admin/webhooks"), Some("providers:read"));
		assert_eq!(required_permission(&Method::POST, "/admin/webhooks"), Some("providers:write"));
		assert_eq!(required_permission(&Method::PUT, "/admin/users/{id}/staff-roles"), Some("roles:write"));
		assert_eq!(required_permission(&Method::GET, "/admin/me"), None);
		assert_eq!(required_permission(&Method::GET, "/admin/new-thing"), Some("-"), "closed by default");
	}

	#[test]
	fn break_glass_has_everything_staff_only_their_set() {
		assert!(AdminPrincipal::BreakGlass.has("roles:write"));
		let staff = AdminPrincipal::Staff { users_id: 1, permissions: BTreeSet::from(["users:read".to_string()]) };
		assert!(staff.has("users:read"));
		assert!(!staff.has("users:write"));
	}
}
