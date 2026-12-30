// src/admin/providers.rs
//
//   GET /admin/providers/{code}/affects-average   → {"affects_average": bool}
//   PUT /admin/providers/{code}/affects-average   ← {"affects_average": bool}
//   GET    /admin/providers/{code}/tls-exception  → {"active": bool, "accept_invalid_certs_until": …}
//   PUT    /admin/providers/{code}/tls-exception  ← {"hours"?: 1-720}  (default 168)
//   DELETE /admin/providers/{code}/tls-exception
//
// Whether a provider counts toward its country's average (Dólar Promedio).
// A change recomputes the average right away. Aggregators cannot be
// flagged (they never count).
//
// The TLS exception accepts a source's invalid certificate for a limited time,
// for when the source breaks its own chain. It is read before every fetch, in
// every process, so nothing restarts. Setting it fetches the rates right away:
// the next scheduled run may be days ahead.

use axum::extract::{Path, State};
use axum::{Extension, Json};
use chrono::{DateTime, Duration, Utc};
use serde::Deserialize;
use serde_json::{json, Value as JsonValue};
use tracing::info;

use super::access::AdminPrincipal;
use crate::app_state::AppState;
use crate::error::AppError;
use crate::repository::providers_repo;
use crate::scheduler::job::run_fetch_with_retry;
use crate::services::rate_service;

const DEFAULT_TLS_EXCEPTION_HOURS: i64 = 7 * 24;
const MAX_TLS_EXCEPTION_HOURS: i64 = 30 * 24;

#[derive(Debug, Deserialize)]
pub struct AffectsAverage {
	affects_average: bool,
}

fn pool(state: &AppState) -> Result<&sqlx::PgPool, AppError> {
	state
		.pool
		.as_ref()
		.ok_or_else(|| AppError::internal("requires persistence, which is not configured"))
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
	Extension(principal): Extension<AdminPrincipal>,
	Path(code): Path<String>,
	Json(body): Json<AffectsAverage>,
) -> Result<Json<JsonValue>, AppError> {
	if !providers_repo::set_affects_average(pool(&state)?, &code, body.affects_average).await? {
		return Err(AppError::NotFound(format!("provider `{code}` not found (or is an aggregator)")));
	}
	info!(
		target: "audit", provider = code, affects_average = body.affects_average, by = ?principal.users_id(),
		"provider average membership changed"
	);
	rate_service::refresh_aggregates(&state, &code).await;
	Ok(Json(json!({ "data": { "provider": code, "affects_average": body.affects_average } })))
}

#[derive(Debug, Deserialize)]
pub struct TlsException {
	hours: Option<i64>,
}

/// 404 for a provider this binary does not run, 400 for one whose
/// certificate is always validated.
fn ensure_supports_tls_exception(state: &AppState, code: &str) -> Result<(), AppError> {
	let provider = state.provider_registry.get(code).ok_or_else(|| provider_not_found(code))?;
	if !provider.supports_invalid_certs() {
		return Err(AppError::bad_request(
			"tls-exception-unsupported",
			format!("the certificate of `{code}` is always validated"),
		));
	}
	Ok(())
}

fn provider_not_found(code: &str) -> AppError {
	AppError::NotFound(format!("provider `{code}` not found"))
}

fn tls_exception_view(code: &str, until: Option<DateTime<Utc>>) -> Json<JsonValue> {
	Json(json!({ "data": { "provider": code, "active": until.is_some(), "accept_invalid_certs_until": until } }))
}

pub async fn get_tls_exception(
	State(state): State<AppState>,
	Path(code): Path<String>,
) -> Result<Json<JsonValue>, AppError> {
	ensure_supports_tls_exception(&state, &code)?;
	let until = providers_repo::invalid_certs_until(pool(&state)?, &code).await?.ok_or_else(|| provider_not_found(&code))?;
	Ok(tls_exception_view(&code, until))
}

pub async fn put_tls_exception(
	State(state): State<AppState>,
	Extension(principal): Extension<AdminPrincipal>,
	Path(code): Path<String>,
	Json(body): Json<TlsException>,
) -> Result<Json<JsonValue>, AppError> {
	ensure_supports_tls_exception(&state, &code)?;
	let hours = body.hours.unwrap_or(DEFAULT_TLS_EXCEPTION_HOURS);
	if !(1..=MAX_TLS_EXCEPTION_HOURS).contains(&hours) {
		return Err(AppError::bad_request("invalid-hours", format!("`hours` must be between 1 and {MAX_TLS_EXCEPTION_HOURS}")));
	}
	let until = Utc::now() + Duration::hours(hours);
	if !providers_repo::set_invalid_certs_until(pool(&state)?, &code, Some(until)).await? {
		return Err(provider_not_found(&code));
	}
	info!(target: "audit", provider = code, %until, by = ?principal.users_id(), "invalid TLS certificates accepted");

	let provider_code = code.clone();
	tokio::spawn(async move {
		run_fetch_with_retry(&state, &provider_code).await;
	});
	Ok(tls_exception_view(&code, Some(until)))
}

pub async fn delete_tls_exception(
	State(state): State<AppState>,
	Extension(principal): Extension<AdminPrincipal>,
	Path(code): Path<String>,
) -> Result<Json<JsonValue>, AppError> {
	ensure_supports_tls_exception(&state, &code)?;
	if !providers_repo::set_invalid_certs_until(pool(&state)?, &code, None).await? {
		return Err(provider_not_found(&code));
	}
	info!(target: "audit", provider = code, by = ?principal.users_id(), "TLS certificates validated again");
	Ok(tls_exception_view(&code, None))
}
