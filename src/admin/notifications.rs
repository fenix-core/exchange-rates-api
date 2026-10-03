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
use axum::Json;
use chrono::Utc;
use serde::Deserialize;
use serde_json::{json, Value as JsonValue};
use uuid::Uuid;

use crate::app_state::AppState;
use crate::error::AppError;
use crate::notifications::webhook::{self, WebhookBody};
use crate::notifications::{
	resolve, PolicyDocument, CHANNEL_WEBHOOK, EVENT_WEBHOOK_TEST, KNOWN_CHANNELS, KNOWN_EVENTS,
};
use crate::repository::notification_policy_repo;
use crate::repository::webhooks_repo::{self, NewSubscription};

fn pool(state: &AppState) -> Result<&sqlx::PgPool, AppError> {
	state
		.pool
		.as_ref()
		.ok_or_else(|| AppError::Internal("notifications require persistence, which is not configured".to_string()))
}

fn invalid(detail: impl Into<String>) -> AppError {
	AppError::bad_request("invalid-body", detail)
}

fn parse_policy(body: JsonValue) -> Result<(PolicyDocument, JsonValue), AppError> {
	let document: PolicyDocument =
		serde_json::from_value(body).map_err(|error| invalid(format!("invalid policy: {error}")))?;
	document.validate().map_err(invalid)?;
	let stored = serde_json::to_value(&document).map_err(|error| AppError::Internal(error.to_string()))?;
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
	Json(body): Json<JsonValue>,
) -> Result<Json<JsonValue>, AppError> {
	let pool = pool(&state)?;
	let (document, stored) = parse_policy(body)?;
	if document.channels.is_none() || document.events.is_none() {
		return Err(invalid("the global policy must define both `channels` and `events`"));
	}
	notification_policy_repo::set_global(pool, &stored).await?;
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
	Path(code): Path<String>,
	Json(body): Json<JsonValue>,
) -> Result<Json<JsonValue>, AppError> {
	let (_, stored) = parse_policy(body)?;
	if !notification_policy_repo::set_provider_override(pool(&state)?, &code, Some(&stored)).await? {
		return Err(AppError::NotFound(format!("provider `{code}` not found")));
	}
	provider_policy_view(&state, &code).await
}

pub async fn delete_provider_policy(
	State(state): State<AppState>,
	Path(code): Path<String>,
) -> Result<Json<JsonValue>, AppError> {
	if !notification_policy_repo::set_provider_override(pool(&state)?, &code, None).await? {
		return Err(AppError::NotFound(format!("provider `{code}` not found")));
	}
	provider_policy_view(&state, &code).await
}



// =====================================================================
// Webhook subscriptions
// =====================================================================

#[derive(Debug, Deserialize)]
pub struct CreateWebhook {
	name:       String,
	url:        String,
	#[serde(default)]
	events:     Vec<String>,
	#[serde(default)]
	providers:  Vec<String>,
	#[serde(default)]
	currencies: Vec<String>,
}

fn signing_key(state: &AppState) -> Result<&str, AppError> {
	state.notifications.signing_key.as_deref().ok_or_else(|| {
		AppError::bad_request(
			"webhooks-unavailable",
			"the webhook channel is disabled: set WEBHOOK_SIGNING_KEY (>= 32 chars)",
		)
	})
}

fn validate_url(raw: &str, allow_http: bool) -> Result<(), AppError> {
	let url = reqwest::Url::parse(raw).map_err(|error| invalid(format!("invalid `url`: {error}")))?;
	match url.scheme() {
		"https" => Ok(()),
		"http" if allow_http => Ok(()),
		other => Err(invalid(format!("`url` must be https (got `{other}`)"))),
	}
}

fn subscription_id(raw: &str) -> Result<i64, AppError> {
	raw.parse().map_err(|_| AppError::NotFound(format!("webhook `{raw}` not found")))
}

pub async fn list_webhooks(State(state): State<AppState>) -> Result<Json<JsonValue>, AppError> {
	Ok(Json(json!({ "data": webhooks_repo::list(pool(&state)?).await? })))
}

pub async fn create_webhook(
	State(state): State<AppState>,
	Json(body): Json<CreateWebhook>,
) -> Result<(StatusCode, Json<JsonValue>), AppError> {
	let pool = pool(&state)?;
	let key = signing_key(&state)?;
	if body.name.trim().is_empty() {
		return Err(invalid("`name` is required"));
	}
	validate_url(&body.url, state.notifications.allow_http)?;
	if let Some(unknown) = body.events.iter().find(|event| !KNOWN_EVENTS.contains(&event.as_str())) {
		return Err(invalid(format!("unknown event `{unknown}`; known: {KNOWN_EVENTS:?}")));
	}
	let currencies: Vec<String> = body.currencies.iter().map(|code| code.to_uppercase()).collect();
	let providers: Vec<String> = body.providers.iter().map(|code| code.to_lowercase()).collect();

	let row = webhooks_repo::create(
		pool,
		NewSubscription {
			name:       body.name.trim(),
			url:        &body.url,
			events:     &body.events,
			providers:  &providers,
			currencies: &currencies,
		},
	)
	.await?;
	let secret = webhook::subscription_secret(key, row.uuid);
	Ok((
		StatusCode::CREATED,
		Json(json!({
			"data": row,
			"secret": secret,
			"meta": {"note": "Store the secret now: it is not shown again. Verify X-Signature = sha256=HMAC_SHA256(secret, \"{X-Timestamp}.{body}\")."}
		})),
	))
}

pub async fn get_webhook(State(state): State<AppState>, Path(id): Path<String>) -> Result<Json<JsonValue>, AppError> {
	let id = subscription_id(&id)?;
	let row = webhooks_repo::find(pool(&state)?, id)
		.await?
		.ok_or_else(|| AppError::NotFound(format!("webhook `{id}` not found")))?;
	Ok(Json(json!({ "data": row })))
}

pub async fn delete_webhook(State(state): State<AppState>, Path(id): Path<String>) -> Result<StatusCode, AppError> {
	let id = subscription_id(&id)?;
	if webhooks_repo::deactivate(pool(&state)?, id).await? {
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
	let key = signing_key(&state)?;
	let row = webhooks_repo::find(pool(&state)?, id)
		.await?
		.ok_or_else(|| AppError::NotFound(format!("webhook `{id}` not found")))?;

	let data = json!({ "message": "Test event from exchange-rates-api", "webhook_id": row.webhook_subscriptions_id });
	let event_id = Uuid::new_v4();
	let body = WebhookBody { id: event_id, event_type: EVENT_WEBHOOK_TEST, created_at: Utc::now().to_rfc3339(), data: &data };
	let bytes = serde_json::to_vec(&body).map_err(|error| AppError::Internal(error.to_string()))?;
	let client = webhook::build_client(state.notifications.http_timeout);
	let outcome = webhook::send(
		&client,
		&row.url,
		&webhook::subscription_secret(key, row.uuid),
		event_id,
		EVENT_WEBHOOK_TEST,
		1,
		&bytes,
		Utc::now().timestamp(),
	)
	.await;

	Ok(Json(json!({
		"data": {
			"event_id": event_id,
			"channel": CHANNEL_WEBHOOK,
			"success": outcome.success,
			"response_code": outcome.status,
			"response_body": outcome.body,
			"error": outcome.error,
		}
	})))
}
