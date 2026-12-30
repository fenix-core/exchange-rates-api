// src/admin/limits.rs
//
// Configurable limits (roadmap Fase 4, "modificable por admin"):
//
//   GET /admin/plans                    → plans with quotas and trial days
//   PUT /admin/plans/{code}             ← {daily_quota, monthly_quota, trial_days}
//   PUT /admin/users/{id}/limits        ← {daily_quota, monthly_quota, trial_ends_at}
//   PUT /admin/api-keys/{id}/limits     ← {daily_quota, monthly_quota}
//
// PUT replaces every field: `null` (or absent) means unlimited for a plan,
// "inherit the plan" for a user override, and "no own cap" for a key. User
// and key changes evict the affected keys from the auth cache so they apply
// at once; plan changes reach cached keys within the cache TTL (60 s).

use axum::extract::{Path, State};
use axum::{Extension, Json};
use chrono::{DateTime, Utc};
use serde::Deserialize;
use serde_json::{json, Value as JsonValue};
use tracing::info;
use uuid::Uuid;

use super::access::AdminPrincipal;
use crate::app_state::AppState;
use crate::auth::extract::evict_api_key;
use crate::error::AppError;
use crate::repository::{api_keys_repo, plans_repo, users_repo};

#[derive(Debug, Deserialize)]
pub struct PlanLimits {
	#[serde(default)]
	daily_quota:   Option<i32>,
	#[serde(default)]
	monthly_quota: Option<i32>,
	#[serde(default)]
	trial_days:    i32,
}

#[derive(Debug, Deserialize)]
pub struct UserLimits {
	#[serde(default)]
	daily_quota:   Option<i32>,
	#[serde(default)]
	monthly_quota: Option<i32>,
	#[serde(default)]
	trial_ends_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Deserialize)]
pub struct KeyLimits {
	#[serde(default)]
	daily_quota:   Option<i32>,
	#[serde(default)]
	monthly_quota: Option<i32>,
}

fn pool(state: &AppState) -> Result<&sqlx::PgPool, AppError> {
	state
		.pool
		.as_ref()
		.ok_or_else(|| AppError::internal("requires persistence, which is not configured"))
}

fn ensure_non_negative(values: &[Option<i32>]) -> Result<(), AppError> {
	if values.iter().flatten().any(|value| *value < 0) {
		return Err(AppError::bad_request("invalid-limits", "quotas must be >= 0 or null (unlimited)"));
	}
	Ok(())
}

pub async fn list_plans(State(state): State<AppState>) -> Result<Json<JsonValue>, AppError> {
	Ok(Json(json!({ "data": plans_repo::list(pool(&state)?).await? })))
}

pub async fn put_plan(
	State(state): State<AppState>,
	Extension(principal): Extension<AdminPrincipal>,
	Path(code): Path<String>,
	Json(body): Json<PlanLimits>,
) -> Result<Json<JsonValue>, AppError> {
	ensure_non_negative(&[body.daily_quota, body.monthly_quota, Some(body.trial_days)])?;
	let plan = plans_repo::set_limits(pool(&state)?, &code, body.daily_quota, body.monthly_quota, body.trial_days)
		.await?
		.ok_or_else(|| AppError::NotFound(format!("plan `{code}` not found")))?;
	info!(
		target: "audit", plan = code, daily_quota = ?body.daily_quota, monthly_quota = ?body.monthly_quota,
		trial_days = body.trial_days, by = ?principal.users_id(), "plan limits changed"
	);
	Ok(Json(json!({ "data": plan })))
}

pub async fn put_user_limits(
	State(state): State<AppState>,
	Extension(principal): Extension<AdminPrincipal>,
	Path(id): Path<Uuid>,
	Json(body): Json<UserLimits>,
) -> Result<Json<JsonValue>, AppError> {
	ensure_non_negative(&[body.daily_quota, body.monthly_quota])?;
	let pool = pool(&state)?;
	let users_id = users_repo::set_limits(pool, id, body.daily_quota, body.monthly_quota, body.trial_ends_at)
		.await?
		.ok_or_else(|| AppError::NotFound(format!("user `{id}` not found")))?;
	info!(
		target: "audit", user = %id, daily_quota = ?body.daily_quota, monthly_quota = ?body.monthly_quota,
		trial_ends_at = ?body.trial_ends_at, by = ?principal.users_id(), "user limits changed"
	);
	for prefix in api_keys_repo::prefixes_for_user(pool, users_id).await? {
		evict_api_key(&state.cache, &prefix).await;
	}
	let limits = users_repo::limits_for_user(pool, users_id).await?;
	Ok(Json(json!({ "data": { "user": id, "effective": limits } })))
}

pub async fn put_key_limits(
	State(state): State<AppState>,
	Extension(principal): Extension<AdminPrincipal>,
	Path(id): Path<Uuid>,
	Json(body): Json<KeyLimits>,
) -> Result<Json<JsonValue>, AppError> {
	ensure_non_negative(&[body.daily_quota, body.monthly_quota])?;
	let prefix = api_keys_repo::set_limits(pool(&state)?, id, body.daily_quota, body.monthly_quota)
		.await?
		.ok_or_else(|| AppError::NotFound(format!("API key `{id}` not found")))?;
	info!(
		target: "audit", api_key = %id, prefix, daily_quota = ?body.daily_quota, monthly_quota = ?body.monthly_quota,
		by = ?principal.users_id(), "API key limits changed"
	);
	evict_api_key(&state.cache, &prefix).await;
	Ok(Json(json!({
		"data": { "api_key": id, "prefix": prefix, "daily_quota": body.daily_quota, "monthly_quota": body.monthly_quota }
	})))
}
