// src/admin/mod.rs
//
// `/admin/*` routes (spec 04-rest-api "Admin"). Real role-based auth
// arrives with users/API keys in Fase 4; until then the admin surface is
// protected by a single shared bearer token:
//
//   ADMIN_API_TOKEN=<at least 32 random characters>
//   Authorization: Bearer <token>
//
// Without a (long enough) token the admin routes are not mounted at all,
// so a default deployment exposes no admin surface.

pub mod imports;
pub mod limits;
pub mod notifications;
pub mod providers;

use std::env;
use std::sync::Arc;

use axum::extract::{DefaultBodyLimit, Request, State};
use axum::http::header::AUTHORIZATION;
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post, put};
use axum::Router;
use tracing::warn;

use crate::app_state::AppState;
use crate::error::AppError;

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

/// Admin routes, all behind [`require_admin_token`].
pub fn router(token: Arc<str>) -> Router<AppState> {
	Router::new()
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
		.route_layer(middleware::from_fn_with_state(token, require_admin_token))
}

async fn require_admin_token(State(token): State<Arc<str>>, request: Request, next: Next) -> Response {
	let presented = request
		.headers()
		.get(AUTHORIZATION)
		.and_then(|value| value.to_str().ok())
		.and_then(|value| value.strip_prefix("Bearer "))
		.map(str::trim);

	match presented {
		Some(presented) if constant_time_eq(presented.as_bytes(), token.as_bytes()) => next.run(request).await,
		_ => AppError::Unauthorized.into_response(),
	}
}

/// Compare without short-circuiting on the first differing byte, so the
/// response time does not leak how much of the token matched.
fn constant_time_eq(left: &[u8], right: &[u8]) -> bool {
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
