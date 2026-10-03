// src/v1/sources.rs
//
// `GET /v1/{country}` — providers available for a country, built from the
// in-process `ProviderRegistry` (what this binary can actually serve).

use axum::extract::{Path, State};
use axum::Json;
use chrono::Utc;

use crate::app_state::AppState;
use crate::error::AppError;
use crate::models::{SourceInfo, SourcesListResponse};

pub async fn list_sources_handler(
	State(state): State<AppState>,
	Path(country): Path<String>,
) -> Result<Json<SourcesListResponse>, AppError> {
	let sources: Vec<SourceInfo> = state
		.provider_registry
		.list_metadata()
		.into_iter()
		.filter(|metadata| metadata.country_code.eq_ignore_ascii_case(&country))
		.map(|metadata| SourceInfo {
			name:        metadata.display_name,
			description: metadata.description,
			base_url:    format!("/v1/{}/{}", metadata.country_code.to_lowercase(), metadata.slug),
		})
		.collect();

	if sources.is_empty() {
		return Err(AppError::NotFound(format!("no providers available for country `{country}`")));
	}
	Ok(Json(SourcesListResponse { sources, timestamp: Utc::now().to_rfc3339() }))
}
