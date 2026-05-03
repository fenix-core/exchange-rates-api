// src/v1/ve/sources.rs

use axum::Json;
use chrono::Utc;
use tracing::info;

use crate::models::{SourceInfo, SourcesListResponse};

// Handler for `/v1/ve` and `/v1/ve/`. Lists available exchange rate sources.
pub async fn list_sources_handler() -> Json<SourcesListResponse> {
	info!("Request received for /v1/ve");

	let mut sources: Vec<SourceInfo> = Vec::new();

	let bcv_source: SourceInfo = SourceInfo {
		name: "BCV".to_string(),
		description: "Official exchange rates from the Central Bank of Venezuela.".to_string(),
		base_url: "/v1/ve/bcv".to_string(),
	};
	sources.push(bcv_source);

	// Additional sources are appended here as they are implemented.

	Json(SourcesListResponse {
		sources,
		timestamp: Utc::now().to_rfc3339(),
	})
}
