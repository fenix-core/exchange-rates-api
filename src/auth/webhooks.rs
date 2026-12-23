// src/auth/webhooks.rs
//
// Self-service webhook subscriptions (plan 2026-12-20, spec 11):
//
//   GET    /me/webhooks                  the caller's subscriptions
//   POST   /me/webhooks                  {name, url, events?, providers?, currencies?}
//                                        → 201, signing secret shown once
//   GET    /me/webhooks/{id}             one subscription (id = uuid)
//   DELETE /me/webhooks/{id}             deactivate → 204
//   GET    /me/webhooks/{id}/deliveries  last 100 deliveries
//   POST   /me/webhooks/{id}/test        send a signed `webhook.test` now
//
// Same events, filters, signature and retry schedule as `/admin/webhooks`;
// on top of that the target must be a public address (SSRF guard), there
// is a per-user cap (`WEBHOOKS_MAX_PER_USER`) and the test endpoint is
// throttled per user. Another user's subscription answers 404.

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::Json;
use chrono::{DateTime, Utc};
use serde::Serialize;
use serde_json::{json, Value as JsonValue};
use tracing::{info, warn};
use uuid::Uuid;

use super::extract::{auth_dependencies, UserAuth};
use crate::cache::CacheKey;
use crate::app_state::AppState;
use crate::error::AppError;
use crate::notifications::subscriptions::{self, CreateWebhook};
use crate::repository::webhooks_repo::{self, WebhookSubscriptionRow};

/// `POST /me/webhooks/{id}/test` calls a user may make per minute.
const TESTS_PER_MINUTE: i64 = 5;

/// Public view: the uuid is the id; internal ids and the owner stay inside.
#[derive(Debug, Serialize)]
pub struct WebhookView {
	pub id:         Uuid,
	pub name:       String,
	pub url:        String,
	pub events:     Vec<String>,
	pub providers:  Vec<String>,
	pub currencies: Vec<String>,
	pub is_active:  bool,
	pub created_at: DateTime<Utc>,
}

impl From<WebhookSubscriptionRow> for WebhookView {
	fn from(row: WebhookSubscriptionRow) -> Self {
		Self {
			id:         row.uuid,
			name:       row.name,
			url:        row.url,
			events:     row.events,
			providers:  row.providers,
			currencies: row.currencies,
			is_active:  row.is_active,
			created_at: row.created_at,
		}
	}
}

async fn owned(state: &AppState, auth: &UserAuth, id: Uuid) -> Result<WebhookSubscriptionRow, AppError> {
	let (_, pool) = auth_dependencies(state)?;
	webhooks_repo::find_for_user(pool, auth.users_id, id)
		.await?
		.ok_or_else(|| AppError::NotFound(format!("webhook `{id}` not found")))
}

pub async fn list(State(state): State<AppState>, auth: UserAuth) -> Result<Json<JsonValue>, AppError> {
	let (_, pool) = auth_dependencies(&state)?;
	let rows = webhooks_repo::list_for_user(pool, auth.users_id).await?;
	let views: Vec<WebhookView> = rows.into_iter().map(WebhookView::from).collect();
	Ok(Json(json!({ "data": views, "meta": {"limit": state.notifications.max_per_user} })))
}

pub async fn create(
	State(state): State<AppState>,
	auth: UserAuth,
	Json(body): Json<CreateWebhook>,
) -> Result<(StatusCode, Json<JsonValue>), AppError> {
	let (_, pool) = auth_dependencies(&state)?;
	let limit = state.notifications.max_per_user;
	// Checked before the insert; two racing creates can overshoot by one,
	// which is harmless for a soft cap.
	if webhooks_repo::count_active_for_user(pool, auth.users_id).await? >= limit {
		return Err(AppError::Conflict(format!("active webhook limit reached ({limit}); delete one first")));
	}
	let (row, secret) = subscriptions::create(pool, &state.notifications, body, Some(auth.users_id)).await?;
	info!(target: "auth", user = %auth.uuid, webhook = %row.uuid, "Webhook subscription created");
	Ok((
		StatusCode::CREATED,
		Json(json!({ "data": WebhookView::from(row), "secret": secret, "meta": {"note": subscriptions::SECRET_NOTE} })),
	))
}

pub async fn get_one(State(state): State<AppState>, auth: UserAuth, Path(id): Path<Uuid>) -> Result<Json<JsonValue>, AppError> {
	let row = owned(&state, &auth, id).await?;
	Ok(Json(json!({ "data": WebhookView::from(row) })))
}

pub async fn delete_one(State(state): State<AppState>, auth: UserAuth, Path(id): Path<Uuid>) -> Result<StatusCode, AppError> {
	let row = owned(&state, &auth, id).await?;
	let (_, pool) = auth_dependencies(&state)?;
	if webhooks_repo::deactivate(pool, row.webhook_subscriptions_id).await? {
		info!(target: "auth", user = %auth.uuid, webhook = %id, "Webhook subscription deactivated");
		Ok(StatusCode::NO_CONTENT)
	} else {
		Err(AppError::NotFound(format!("active webhook `{id}` not found")))
	}
}

pub async fn deliveries(State(state): State<AppState>, auth: UserAuth, Path(id): Path<Uuid>) -> Result<Json<JsonValue>, AppError> {
	let row = owned(&state, &auth, id).await?;
	let (_, pool) = auth_dependencies(&state)?;
	Ok(Json(json!({ "data": webhooks_repo::list_deliveries(pool, row.webhook_subscriptions_id).await? })))
}

pub async fn test(State(state): State<AppState>, auth: UserAuth, Path(id): Path<Uuid>) -> Result<Json<JsonValue>, AppError> {
	let row = owned(&state, &auth, id).await?;
	if !row.is_active {
		return Err(AppError::Conflict(format!("webhook `{id}` is inactive")));
	}
	throttle_tests(&state, &auth).await?;
	Ok(Json(json!({ "data": subscriptions::send_test(&state.notifications, &row).await? })))
}

/// The test endpoint makes this server send a request on demand: cap it per
/// user so it cannot be used to hammer a third party.
async fn throttle_tests(state: &AppState, auth: &UserAuth) -> Result<(), AppError> {
	let now = Utc::now().timestamp();
	let key = CacheKey::webhook_test_limit(auth.uuid, now.div_euclid(60));
	match state.cache.incr_with_expire(&key, std::time::Duration::from_secs(120)).await {
		Ok(count) if count > TESTS_PER_MINUTE => Err(AppError::TooManyRequests {
			detail:      format!("at most {TESTS_PER_MINUTE} webhook tests per minute"),
			retry_after: u64::try_from(60 - now.rem_euclid(60)).unwrap_or(60),
		}),
		Ok(_) => Ok(()),
		Err(error) => {
			warn!(%error, "Webhook test counter unavailable — request allowed.");
			Ok(())
		}
	}
}
