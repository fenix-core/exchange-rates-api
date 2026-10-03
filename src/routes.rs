// src/routes.rs
//
// Route table for the public API. Kept separate from `main.rs` so the
// integration tests can drive the exact same router through
// `tower::ServiceExt::oneshot` without binding a socket. Cross-cutting
// middleware (tracing, CORS, compression, timeouts) is layered on in `main`.

use axum::{routing::get, Router};

use crate::admin;
use crate::app_state::AppState;
use crate::v1;

pub fn build_router(app_state: AppState) -> Router {
	let mut router = Router::new()
		.route("/", get(|| async { "Currency Rates API RESTful" }))
		.route("/v1", get(v1::root::api_info_handler))
		.route("/v1/", get(v1::root::api_info_handler))
		.route("/v1/ve", get(v1::ve::sources::list_sources_handler))
		.route("/v1/ve/", get(v1::ve::sources::list_sources_handler))
		.route("/v1/ve/bcv", get(v1::ve::bcv::get_bcv_rates_handler))
		.route("/v1/ve/bcv/", get(v1::ve::bcv::get_bcv_rates_handler))
		.route(
			"/v1/ve/bcv/{currency}",
			get(v1::ve::bcv::get_currency_rate_handler),
		)
		.route(
			"/v1/{country}/{provider}/{currency}/history",
			get(v1::history::get_rate_history_handler),
		);

	if let Some(token) = app_state.admin_token.clone() {
		router = router.merge(admin::router(token));
	}

	router.with_state(app_state)
}
