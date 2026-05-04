// src/v1/root.rs

use std::env;

use axum::{extract::State, Json};
use chrono::{DateTime, Utc};
use tracing::{info, warn};

use crate::app_state::AppState;
use crate::models::ApiInfoResponse;

// Handler for `/v1` and `/v1/`.
pub async fn api_info_handler(State(state): State<AppState>) -> Json<ApiInfoResponse> {
	info!("Request received for /v1");

	let app_version: String = match env::var("VERSION") {
		Ok(value) => value,
		Err(_) => {
			warn!("The `VERSION` Not found from enviroment");
			"0.0.1".to_owned()
		}.to_owned()
	};

	let app_version_date: String = match env::var("VERSION_DATE") {
		Ok(value) => value,
		Err(_) => {
			warn!("The `VERSION_DATE` Not found from enviroment");
			"1970-01-01T00:00:00Z".to_owned()
		}
	};

	let available_routes: Vec<String> = state.get_api_routes_from_sources();

	let now: DateTime<Utc> = Utc::now();
	let timestamp: String = now.to_rfc3339();

	Json(ApiInfoResponse {
		version: app_version,
		version_date: app_version_date,
		available_routes,
		timestamp,
	})
}
