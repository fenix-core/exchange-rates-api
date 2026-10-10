// src/admin/mod.rs
//
// `/admin/*` routes (spec 04-rest-api "Admin"), guarded by
// [`access::admin_auth`]: either the shared break-glass token
//
//   ADMIN_API_TOKEN=<at least 32 random characters>
//   Authorization: Bearer <token>
//
// or the access token of a user holding staff roles (RBAC, Fase 4), with
// one permission required per route. The routes are mounted when at least
// one of the two is available (token set, or accounts configured), so a
// default deployment exposes no admin surface.

pub mod access;
pub mod imports;
pub mod limits;
pub mod notifications;
pub mod providers;
pub mod users;

use std::env;
use std::sync::Arc;

use axum::extract::DefaultBodyLimit;
use axum::middleware;
use axum::routing::{get, post, put};
use axum::Router;
use tracing::warn;

use crate::app_state::AppState;

/// Minimum token length. Short shared secrets are brute-forceable.
pub const MIN_TOKEN_LEN: usize = 32;

/// Upload cap for bulk imports (spec 08 "Tamaño máximo"). Larger files go
/// through the offline CLI.
pub const MAX_UPLOAD_BYTES: usize = 50 * 1024 * 1024;

/// Read `ADMIN_API_TOKEN`. Returns `None` (admin API disabled) when unset,
/// empty, or shorter than [`MIN_TOKEN_LEN`].
pub fn admin_token_from_env() -> Option<Arc<str>> {
	let token = env::var("ADMIN_API_TOKEN").ok()?.trim().to_string();
	if token.is_empty() {
		return None;
	}
	if token.len() < MIN_TOKEN_LEN {
		warn!(
			"`ADMIN_API_TOKEN` is shorter than {} characters — admin API disabled.",
			MIN_TOKEN_LEN
		);
		return None;
	}
	Some(Arc::from(token))
}

/// Admin routes, all behind [`access::admin_auth`].
pub fn router(state: AppState) -> Router<AppState> {
	Router::new()
		.route("/admin/me", get(users::me))
		.route("/admin/users", get(users::list_users))
		.route("/admin/users/{id}", get(users::get_user))
		.route("/admin/users/{id}/status", put(users::put_status))
		.route("/admin/users/{id}/role", put(users::put_role))
		.route("/admin/users/{id}/staff-roles", get(users::get_staff_roles).put(users::put_staff_roles))
		.route("/admin/roles", get(users::list_roles))
		.route("/admin/providers/{code}/import", post(imports::start_import_handler))
		.route("/admin/imports/{id}", get(imports::get_import_handler))
		.route(
			"/admin/notification-policy",
			get(notifications::get_global_policy).put(notifications::put_global_policy),
		)
		.route(
			"/admin/providers/{code}/notification-policy",
			get(notifications::get_provider_policy)
				.put(notifications::put_provider_policy)
				.delete(notifications::delete_provider_policy),
		)
		.route(
			"/admin/providers/{code}/affects-average",
			get(providers::get_affects_average).put(providers::put_affects_average),
		)
		.route("/admin/webhooks", get(notifications::list_webhooks).post(notifications::create_webhook))
		.route("/admin/webhooks/{id}", get(notifications::get_webhook).delete(notifications::delete_webhook))
		.route("/admin/webhooks/{id}/deliveries", get(notifications::list_deliveries))
		.route("/admin/webhooks/{id}/test", post(notifications::test_webhook))
		.route("/admin/plans", get(limits::list_plans))
		.route("/admin/plans/{code}", put(limits::put_plan))
		.route("/admin/users/{id}/limits", put(limits::put_user_limits))
		.route("/admin/api-keys/{id}/limits", put(limits::put_key_limits))
		.layer(DefaultBodyLimit::max(MAX_UPLOAD_BYTES))
		.route_layer(middleware::from_fn_with_state(state, access::admin_auth))
}

/// Compare without short-circuiting on the first differing byte, so the
/// response time does not leak how much of the token matched.
pub(crate) fn constant_time_eq(left: &[u8], right: &[u8]) -> bool {
	if left.len() != right.len() {
		return false;
	}
	left.iter().zip(right).fold(0u8, |acc, (a, b)| acc | (a ^ b)) == 0
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn constant_time_eq_matches_only_identical_inputs() {
		assert!(constant_time_eq(b"secret-token", b"secret-token"));
		assert!(!constant_time_eq(b"secret-token", b"secret-tokem"));
		assert!(!constant_time_eq(b"secret", b"secret-token"));
	}
}
