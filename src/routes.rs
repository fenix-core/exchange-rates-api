// src/routes.rs
//
// Route table for the public API. Kept separate from `main.rs` so the
// integration tests can drive the exact same router through
// `tower::ServiceExt::oneshot` without binding a socket. Cross-cutting
// middleware (tracing, CORS, compression, timeouts) is layered on in `main`.

use axum::middleware;
use axum::{routing::get, Router};

use crate::admin;
use crate::app_state::AppState;
use crate::auth;
use crate::health;
use crate::metrics;
use crate::v1;

/// Router of an `APP_ROLE=worker` process: the probes only, so the
/// orchestrator health check works the same way on every role.
pub fn build_health_router(app_state: AppState) -> Router {
	Router::new()
		.route("/health/live", get(health::live_handler))
		.route("/health/ready", get(health::ready_handler))
		.layer(middleware::from_fn(metrics::track_http))
		.with_state(app_state)
}

pub fn build_router(app_state: AppState) -> Router {
	// Everything under /v1 goes through the access policy (API key quotas
	// or per-IP limit — see `auth::access`).
	let mut v1 = Router::new()
		.route("/v1", get(v1::root::api_info_handler))
		.route("/v1/", get(v1::root::api_info_handler))
		.route("/v1/{country}", get(v1::sources::list_sources_handler))
		.route("/v1/{country}/", get(v1::sources::list_sources_handler))
		.route("/v1/{country}/holidays", get(v1::holidays::list_holidays_handler))
		.route("/v1/public/widget/{country}/{provider}", get(v1::widget::get_widget_handler))
		.route("/v1/{country}/{provider}", get(v1::rates::get_provider_rates_handler))
		.route("/v1/{country}/{provider}/", get(v1::rates::get_provider_rates_handler))
		.route(
			"/v1/{country}/{provider}/{currency}",
			get(v1::rates::get_currency_rate_handler),
		)
		.route(
			"/v1/{country}/{provider}/{currency}/history",
			get(v1::history::get_rate_history_handler),
		);
	// Live stream of rate events: needs the outbox (database) and the hub.
	if app_state.events.is_some() && app_state.pool.is_some() {
		v1 = v1.route("/v1/events", get(v1::events::stream_events_handler));
	}
	let v1 = v1
		.route_layer(middleware::from_fn_with_state(app_state.clone(), auth::access::v1_access));

	let mut router = Router::new()
		.route("/", get(|| async { "Currency Rates API RESTful" }))
		// Probes: outside `/v1`, so no API key, rate limit or quota.
		.route("/health/live", get(health::live_handler))
		.route("/health/ready", get(health::ready_handler))
		.merge(v1);

	// Accounts need both the auth settings and persistence.
	if app_state.auth.is_some() && app_state.pool.is_some() {
		router = router.merge(auth::handlers::router(app_state.clone()));
	}

	// Admin: break-glass token and/or staff accounts.
	if app_state.admin_token.is_some() || (app_state.auth.is_some() && app_state.pool.is_some()) {
		router = router.merge(admin::router(app_state.clone()));
	}

	// Innermost of the router layers so the matched route template is
	// known; a no-op unless `METRICS_PORT` installed a recorder.
	router.layer(middleware::from_fn(metrics::track_http)).with_state(app_state)
}
