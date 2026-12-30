// src/admin/notifications.rs
//
// Admin surface for ADR 0013 stage 2 (behind ADMIN_API_TOKEN):
//
//   GET    /admin/notification-policy                        global policy + channel/event catalog
//   PUT    /admin/notification-policy                        replace the global policy
//   GET    /admin/providers/{code}/notification-policy       override + effective policy
//   PUT    /admin/providers/{code}/notification-policy       set the override
//   DELETE /admin/providers/{code}/notification-policy       clear it (inherit global)
//
//   GET    /admin/webhooks                                   list subscriptions
//   POST   /admin/webhooks                                   create (returns the signing secret once)
//   GET    /admin/webhooks/{id}                              one subscription
//   DELETE /admin/webhooks/{id}                              deactivate
//   GET    /admin/webhooks/{id}/deliveries                   last 100 deliveries
//   POST   /admin/webhooks/{id}/test                         send a signed `webhook.test` now

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::{Extension, Json};
use serde_json::{json, Value as JsonValue};
use tracing::info;

use super::access::AdminPrincipal;
use crate::app_state::AppState;
use crate::error::{AppError, InternalContext};
use crate::notifications::subscriptions::{self, CreateWebhook};
use crate::notifications::{resolve, PolicyDocument, KNOWN_CHANNELS, KNOWN_EVENTS};
use crate::repository::notification_policy_repo;
use crate::repository::webhooks_repo;

fn pool(state: &AppState) -> Result<&sqlx::PgPool, AppError> {
	state
		.pool
		.as_ref()
		.ok_or_else(|| AppError::internal("notifications require persistence, which is not configured"))
}

fn invalid(detail: impl Into<String>) -> AppError {
	AppError::bad_request("invalid-body", detail)
}

fn parse_policy(body: JsonValue) -> Result<(PolicyDocument, JsonValue), AppError> {
	let document: PolicyDocument =
		serde_json::from_value(body).map_err(|error| invalid(format!("invalid policy: {error}")))?;
	document.validate().map_err(invalid)?;
	let stored = serde_json::to_value(&document).internal("encode notification settings")?;
	Ok((document, stored))
}

async fn global_document(pool: &sqlx::PgPool) -> Result<PolicyDocument, AppError> {
	Ok(PolicyDocument::from_jsonb(notification_policy_repo::global(pool).await?.as_ref()))
}



// =====================================================================
// Channel policy
// =====================================================================

pub async fn get_global_policy(State(state): State<AppState>) -> Result<Json<JsonValue>, AppError> {
	let global = global_document(pool(&state)?).await?;
	Ok(Json(json!({
		"data": {
			"global": global,
			"available_channels": state.notifications.available_channels(),
			"known_channels": KNOWN_CHANNELS,
			"known_events": KNOWN_EVENTS,
		}
	})))
}

pub async fn put_global_policy(
	State(state): State<AppState>,
	Extension(principal): Extension<AdminPrincipal>,
	Json(body): Json<JsonValue>,
) -> Result<Json<JsonValue>, AppError> {
	let pool = pool(&state)?;
	let (document, stored) = parse_policy(body)?;
	if document.channels.is_none() || document.events.is_none() {
		return Err(invalid("the global policy must define both `channels` and `events`"));
	}
	notification_policy_repo::set_global(pool, &stored).await?;
	info!(target: "audit", policy = %stored, by = ?principal.users_id(), "global notification policy changed");
	Ok(Json(json!({ "data": { "global": document } })))
}

async fn provider_policy_view(state: &AppState, code: &str) -> Result<Json<JsonValue>, AppError> {
	let pool = pool(state)?;
	let stored = notification_policy_repo::provider_override(pool, code)
		.await?
		.ok_or_else(|| AppError::NotFound(format!("provider `{code}` not found")))?;
	let override_doc = PolicyDocument::from_jsonb(stored.as_ref());
	let effective = resolve(&global_document(pool).await?, &override_doc, &state.notifications.available_channels());
	Ok(Json(json!({
		"data": {
			"provider": code,
			"override": stored,
			"effective": effective,
		}
	})))
}

pub async fn get_provider_policy(
	State(state): State<AppState>,
	Path(code): Path<String>,
) -> Result<Json<JsonValue>, AppError> {
	provider_policy_view(&state, &code).await
}

pub async fn put_provider_policy(
	State(state): State<AppState>,
	Extension(principal): Extension<AdminPrincipal>,
	Path(code): Path<String>,
	Json(body): Json<JsonValue>,
) -> Result<Json<JsonValue>, AppError> {
	let (_, stored) = parse_policy(body)?;
	if !notification_policy_repo::set_provider_override(pool(&state)?, &code, Some(&stored)).await? {
		return Err(AppError::NotFound(format!("provider `{code}` not found")));
	}
	info!(target: "audit", provider = code, policy = %stored, by = ?principal.users_id(), "provider notification policy changed");
	provider_policy_view(&state, &code).await
}

pub async fn delete_provider_policy(
	State(state): State<AppState>,
	Extension(principal): Extension<AdminPrincipal>,
	Path(code): Path<String>,
) -> Result<Json<JsonValue>, AppError> {
	if !notification_policy_repo::set_provider_override(pool(&state)?, &code, None).await? {
		return Err(AppError::NotFound(format!("provider `{code}` not found")));
	}
	info!(target: "audit", provider = code, by = ?principal.users_id(), "provider notification policy cleared");
	provider_policy_view(&state, &code).await
}



// =====================================================================
// Webhook subscriptions
// =====================================================================

fn subscription_id(raw: &str) -> Result<i64, AppError> {
	raw.parse().map_err(|_| AppError::NotFound(format!("webhook `{raw}` not found")))
}

pub async fn list_webhooks(State(state): State<AppState>) -> Result<Json<JsonValue>, AppError> {
	Ok(Json(json!({ "data": webhooks_repo::list(pool(&state)?).await? })))
}

pub async fn create_webhook(
	State(state): State<AppState>,
	Extension(principal): Extension<AdminPrincipal>,
	Json(body): Json<CreateWebhook>,
) -> Result<(StatusCode, Json<JsonValue>), AppError> {
	let (row, secret) = subscriptions::create(pool(&state)?, &state.notifications, body, None).await?;
	// Not the URL: it may carry the receiver's token.
	info!(
		target: "audit", webhook = row.webhook_subscriptions_id, name = row.name, events = ?row.events,
		providers = ?row.providers, currencies = ?row.currencies, by = ?principal.users_id(), "webhook created"
	);
	Ok((
		StatusCode::CREATED,
		Json(json!({ "data": row, "secret": secret, "meta": {"note": subscriptions::SECRET_NOTE} })),
	))
}

pub async fn get_webhook(State(state): State<AppState>, Path(id): Path<String>) -> Result<Json<JsonValue>, AppError> {
	let id = subscription_id(&id)?;
	let row = webhooks_repo::find(pool(&state)?, id)
		.await?
		.ok_or_else(|| AppError::NotFound(format!("webhook `{id}` not found")))?;
	Ok(Json(json!({ "data": row })))
}

pub async fn delete_webhook(
	State(state): State<AppState>,
	Extension(principal): Extension<AdminPrincipal>,
	Path(id): Path<String>,
) -> Result<StatusCode, AppError> {
	let id = subscription_id(&id)?;
	if webhooks_repo::deactivate(pool(&state)?, id).await? {
		info!(target: "audit", webhook = id, by = ?principal.users_id(), "webhook deactivated");
		Ok(StatusCode::NO_CONTENT)
	} else {
		Err(AppError::NotFound(format!("active webhook `{id}` not found")))
	}
}

pub async fn list_deliveries(State(state): State<AppState>, Path(id): Path<String>) -> Result<Json<JsonValue>, AppError> {
	let id = subscription_id(&id)?;
	let pool = pool(&state)?;
	webhooks_repo::find(pool, id).await?.ok_or_else(|| AppError::NotFound(format!("webhook `{id}` not found")))?;
	Ok(Json(json!({ "data": webhooks_repo::list_deliveries(pool, id).await? })))
}

/// Send a signed `webhook.test` right away and report the receiver's answer.
pub async fn test_webhook(State(state): State<AppState>, Path(id): Path<String>) -> Result<Json<JsonValue>, AppError> {
	let id = subscription_id(&id)?;
	let row = webhooks_repo::find(pool(&state)?, id)
		.await?
		.ok_or_else(|| AppError::NotFound(format!("webhook `{id}` not found")))?;
	Ok(Json(json!({ "data": subscriptions::send_test(&state.notifications, &row).await? })))
}
