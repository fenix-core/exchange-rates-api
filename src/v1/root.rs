// src/v1/root.rs

use axum::{extract::State, Json};
use chrono::{DateTime, Utc};
use tracing::info;

use crate::app_state::AppState;
use crate::models::ApiInfoResponse;

// Handler for `/v1` and `/v1/`.
pub async fn api_info_handler(State(state): State<AppState>) -> Json<ApiInfoResponse> {
	info!("Request received for /v1");

	let app_version: String = env!("CARGO_PKG_VERSION").to_string();
	let available_routes: Vec<String> = state.get_api_routes_from_sources();

	let now: DateTime<Utc> = Utc::now();
	let timestamp: String = now.to_rfc3339();

	Json(ApiInfoResponse {
		version: app_version,
		available_routes,
		timestamp,
	})
}
