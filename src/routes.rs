// src/routes.rs
//
// Route table for the public API. Kept separate from `main.rs` so the
// integration tests can drive the exact same router through
// `tower::ServiceExt::oneshot` without binding a socket. Cross-cutting
// middleware (tracing, CORS, compression, timeouts) is layered on in `main`.

use axum::{routing::get, Router};

use crate::admin;
use crate::app_state::AppState;
use crate::auth;
use crate::v1;

pub fn build_router(app_state: AppState) -> Router {
	let mut router = Router::new()
		.route("/", get(|| async { "Currency Rates API RESTful" }))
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

	// Accounts need both the auth settings and persistence.
	if app_state.auth.is_some() && app_state.pool.is_some() {
		router = router.merge(auth::handlers::router());
	}

	if let Some(token) = app_state.admin_token.clone() {
		router = router.merge(admin::router(token));
	}

	router.with_state(app_state)
}
