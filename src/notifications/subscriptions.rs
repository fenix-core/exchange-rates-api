// src/notifications/subscriptions.rs
//
// Webhook subscription logic shared by the staff surface (`/admin/webhooks`)
// and the self-service one (`/me/webhooks`): request validation, creation
// (the signing secret is returned once, never stored) and the signed
// `webhook.test` send. The only difference between the two is the owner,
// which turns on the SSRF guard (see [`super::target_guard`]).

use chrono::Utc;
use serde::Deserialize;
use serde_json::{json, Value as JsonValue};
use sqlx::PgPool;
use uuid::Uuid;

use super::webhook::{self, WebhookBody};
use super::{target_guard, NotificationsConfig, CHANNEL_WEBHOOK, EVENT_WEBHOOK_TEST, KNOWN_EVENTS};
use crate::error::{AppError, InternalContext};
use crate::repository::webhooks_repo::{self, NewSubscription, WebhookSubscriptionRow};

const MAX_NAME_LEN: usize = 100;
const MAX_URL_LEN: usize = 2048;
const MAX_FILTER_ITEMS: usize = 50;

#[derive(Debug, Deserialize)]
pub struct CreateWebhook {
	pub name:       String,
	pub url:        String,
	#[serde(default)]
	pub events:     Vec<String>,
	#[serde(default)]
	pub providers:  Vec<String>,
	#[serde(default)]
	pub currencies: Vec<String>,
}

fn invalid(detail: impl Into<String>) -> AppError {
	AppError::bad_request("invalid-body", detail)
}

/// The master key, or the "webhooks unavailable" error.
pub fn signing_key(config: &NotificationsConfig) -> Result<&str, AppError> {
	config.signing_key.as_deref().ok_or_else(|| {
		AppError::bad_request(
			"webhooks-unavailable",
			"the webhook channel is disabled: set WEBHOOK_SIGNING_KEY (>= 32 chars)",
		)
	})
}

/// Scheme check (https, or http when allowed) and, for user-owned
/// subscriptions, the public-address check.
async fn validate_url(raw: &str, config: &NotificationsConfig, user_owned: bool) -> Result<(), AppError> {
	if raw.len() > MAX_URL_LEN {
		return Err(invalid(format!("`url` longer than {MAX_URL_LEN} characters")));
	}
	let url = reqwest::Url::parse(raw).map_err(|error| invalid(format!("invalid `url`: {error}")))?;
	match url.scheme() {
		"https" => {}
		"http" if config.allow_http => {}
		other => return Err(invalid(format!("`url` must be https (got `{other}`)"))),
	}
	if !url.username().is_empty() || url.password().is_some() {
		return Err(invalid("`url` must not embed credentials"));
	}
	if user_owned && !config.allow_private_targets {
		target_guard::check_url(&url).await.map_err(|error| invalid(error.to_string()))?;
	}
	Ok(())
}

/// Validate `body` and store the subscription for `users_id` (`None` =
/// staff). Returns the row and its signing secret (shown once).
pub async fn create(
	pool: &PgPool,
	config: &NotificationsConfig,
	body: CreateWebhook,
	users_id: Option<i64>,
) -> Result<(WebhookSubscriptionRow, String), AppError> {
	let key = signing_key(config)?;
	let name = body.name.trim();
	if name.is_empty() {
		return Err(invalid("`name` is required"));
	}
	if name.chars().count() > MAX_NAME_LEN {
		return Err(invalid(format!("`name` longer than {MAX_NAME_LEN} characters")));
	}
	validate_url(&body.url, config, users_id.is_some()).await?;
	if let Some(unknown) = body.events.iter().find(|event| !KNOWN_EVENTS.contains(&event.as_str())) {
		return Err(invalid(format!("unknown event `{unknown}`; known: {KNOWN_EVENTS:?}")));
	}
	if [body.events.len(), body.providers.len(), body.currencies.len()].into_iter().any(|len| len > MAX_FILTER_ITEMS) {
		return Err(invalid(format!("filters accept at most {MAX_FILTER_ITEMS} items each")));
	}
	let currencies: Vec<String> = body.currencies.iter().map(|code| code.trim().to_uppercase()).collect();
	let providers: Vec<String> = body.providers.iter().map(|code| code.trim().to_lowercase()).collect();

	let row = webhooks_repo::create(
		pool,
		NewSubscription {
			name,
			url: &body.url,
			events: &body.events,
			providers: &providers,
			currencies: &currencies,
			users_id,
		},
	)
	.await?;
	let secret = webhook::subscription_secret(key, row.uuid);
	Ok((row, secret))
}

/// Note returned next to a freshly created secret.
pub const SECRET_NOTE: &str = "Store the secret now: it is not shown again. \
	Verify X-Signature = sha256=HMAC_SHA256(secret, \"{X-Timestamp}.{body}\").";

/// Send a signed `webhook.test` to `row` right away and report the answer.
/// User-owned subscriptions go through the guarded client.
pub async fn send_test(config: &NotificationsConfig, row: &WebhookSubscriptionRow) -> Result<JsonValue, AppError> {
	let key = signing_key(config)?;
	let data = json!({ "message": "Test event from exchange-rates-api", "webhook_id": row.uuid });
	let event_id = Uuid::new_v4();
	let body = WebhookBody { id: event_id, event_type: EVENT_WEBHOOK_TEST, created_at: Utc::now().to_rfc3339(), data: &data };
	let bytes = serde_json::to_vec(&body).internal("encode webhook test body")?;
	let clients = webhook::Clients::new(config);
	let user_owned = row.users_id.is_some();
	let outcome = match clients.refusal(user_owned, &row.url) {
		Some(reason) => webhook::refused(reason),
		None => {
			webhook::send(
				clients.for_owner(user_owned),
				&row.url,
				&webhook::subscription_secret(key, row.uuid),
				event_id,
				EVENT_WEBHOOK_TEST,
				1,
				&bytes,
				Utc::now().timestamp(),
			)
			.await
		}
	};

	Ok(json!({
		"event_id": event_id,
		"channel": CHANNEL_WEBHOOK,
		"success": outcome.success,
		"response_code": outcome.status,
		"response_body": outcome.body,
		"error": outcome.error,
	}))
}
