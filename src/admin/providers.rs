// src/admin/providers.rs
//
//   GET /admin/providers/{code}/affects-average   → {"affects_average": bool}
//   PUT /admin/providers/{code}/affects-average   ← {"affects_average": bool}
//
// Whether a provider counts toward its country's average (Dólar Promedio).
// A change recomputes the average right away. Aggregators cannot be
// flagged (they never count).

use axum::extract::{Path, State};
use axum::Json;
use serde::Deserialize;
use serde_json::{json, Value as JsonValue};

use crate::app_state::AppState;
use crate::error::AppError;
use crate::repository::providers_repo;
use crate::services::rate_service;

#[derive(Debug, Deserialize)]
pub struct AffectsAverage {
	affects_average: bool,
}

fn pool(state: &AppState) -> Result<&sqlx::PgPool, AppError> {
	state
		.pool
		.as_ref()
		.ok_or_else(|| AppError::Internal("requires persistence, which is not configured".to_string()))
}

pub async fn get_affects_average(
	State(state): State<AppState>,
	Path(code): Path<String>,
) -> Result<Json<JsonValue>, AppError> {
	let value = providers_repo::affects_average(pool(&state)?, &code)
		.await?
		.ok_or_else(|| AppError::NotFound(format!("provider `{code}` not found")))?;
	Ok(Json(json!({ "data": { "provider": code, "affects_average": value } })))
}

pub async fn put_affects_average(
	State(state): State<AppState>,
	Path(code): Path<String>,
	Json(body): Json<AffectsAverage>,
) -> Result<Json<JsonValue>, AppError> {
	if !providers_repo::set_affects_average(pool(&state)?, &code, body.affects_average).await? {
		return Err(AppError::NotFound(format!("provider `{code}` not found (or is an aggregator)")));
	}
	rate_service::refresh_aggregates(&state, &code).await;
	Ok(Json(json!({ "data": { "provider": code, "affects_average": body.affects_average } })))
}
