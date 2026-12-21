// src/notifications/webhook.rs
//
// Webhook channel (spec 11): signing, retry schedule and the HTTP POST.
//
// Headers sent:
//   Content-Type: application/json
//   User-Agent: ExchangeRatesAPI-Webhook/1.0
//   X-Event-Type / X-Event-Id / X-Timestamp / X-Delivery-Attempt
//   X-Signature: sha256=<hex HMAC-SHA256(secret, "{timestamp}.{body}")>
//
// The subscription secret is never stored: it is derived as
// hex(HMAC-SHA256(WEBHOOK_SIGNING_KEY, subscription uuid)). Rotating the
// master key rotates every secret (subscribers must update theirs).

use std::time::Duration;

use hmac::{Hmac, KeyInit, Mac};
use reqwest::{redirect, Client, StatusCode};
use serde::Serialize;
use sha2::Sha256;
use uuid::Uuid;

type HmacSha256 = Hmac<Sha256>;

pub const USER_AGENT: &str = "ExchangeRatesAPI-Webhook/1.0";

/// Delay before attempt N+1 after N failed attempts (spec 11). After the
/// last one the delivery is dead-lettered.
pub const RETRY_SCHEDULE: [Duration; 6] = [
	Duration::from_secs(30),
	Duration::from_secs(2 * 60),
	Duration::from_secs(10 * 60),
	Duration::from_secs(60 * 60),
	Duration::from_secs(6 * 60 * 60),
	Duration::from_secs(24 * 60 * 60),
];

/// Total attempts before `dead_letter` (first try + the schedule).
pub const MAX_ATTEMPTS: i32 = RETRY_SCHEDULE.len() as i32 + 1;

/// Stored response bodies are truncated to this many bytes.
pub const RESPONSE_BODY_LIMIT: usize = 1024;

fn hex(bytes: &[u8]) -> String {
	bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn hmac_hex(key: &[u8], parts: &[&[u8]]) -> String {
	let mut mac = HmacSha256::new_from_slice(key).expect("HMAC accepts keys of any length");
	for part in parts {
		mac.update(part);
	}
	hex(&mac.finalize().into_bytes())
}

/// Signing secret of one subscription.
pub fn subscription_secret(signing_key: &str, subscription_uuid: Uuid) -> String {
	hmac_hex(signing_key.as_bytes(), &[subscription_uuid.to_string().as_bytes()])
}

/// `X-Signature` value for `body` sent at `timestamp` (unix seconds).
pub fn signature(secret: &str, timestamp: i64, body: &[u8]) -> String {
	format!("sha256={}", hmac_hex(secret.as_bytes(), &[format!("{timestamp}.").as_bytes(), body]))
}

/// Delay before the next attempt after `attempts_made` failures, or `None`
/// when the delivery must be dead-lettered. A `Retry-After` from the
/// receiver (429/503) is honoured when it asks for longer.
pub fn next_delay(attempts_made: i32, retry_after: Option<Duration>) -> Option<Duration> {
	let index = usize::try_from(attempts_made - 1).ok()?;
	let scheduled = *RETRY_SCHEDULE.get(index)?;
	Some(retry_after.map_or(scheduled, |requested| requested.max(scheduled)))
}

/// Body of every webhook.
#[derive(Debug, Clone, Serialize)]
pub struct WebhookBody<'a> {
	pub id:         Uuid,
	#[serde(rename = "type")]
	pub event_type: &'a str,
	pub created_at: String,
	pub data:       &'a serde_json::Value,
}

/// What happened when POSTing one delivery.
#[derive(Debug, Clone)]
pub struct SendOutcome {
	pub success:     bool,
	pub status:      Option<u16>,
	pub body:        Option<String>,
	pub error:       Option<String>,
	pub retry_after: Option<Duration>,
}

/// HTTP client for deliveries: up to 5 redirects (spec 11), bounded timeout.
pub fn build_client(timeout: Duration) -> Client {
	Client::builder()
		.user_agent(USER_AGENT)
		.timeout(timeout)
		.redirect(redirect::Policy::limited(5))
		.build()
		.expect("webhook client with static configuration")
}

/// Delivery client for subscriptions a user owns (`/me/webhooks`): no
/// redirects and, unless `allow_private_targets`, DNS answers filtered to
/// public addresses (see [`super::target_guard`]).
pub fn build_guarded_client(timeout: Duration, allow_private_targets: bool) -> Client {
	let builder = Client::builder().user_agent(USER_AGENT).timeout(timeout).redirect(redirect::Policy::none());
	let builder = if allow_private_targets {
		builder
	} else {
		builder.dns_resolver(std::sync::Arc::new(super::target_guard::PublicOnlyResolver))
	};
	builder.build().expect("guarded webhook client with static configuration")
}

/// The two delivery clients: staff subscriptions and user-owned ones.
#[derive(Debug, Clone)]
pub struct Clients {
	pub staff: Client,
	pub user:  Client,
	/// Whether user-owned targets are restricted to public addresses.
	pub guard_user_targets: bool,
}

impl Clients {
	pub fn new(config: &super::NotificationsConfig) -> Self {
		Self {
			staff: build_client(config.http_timeout),
			user:  build_guarded_client(config.http_timeout, config.allow_private_targets),
			guard_user_targets: !config.allow_private_targets,
		}
	}

	/// Why a user-owned delivery to `url` must not be sent, if it must not.
	/// Hostnames are filtered by the guarded resolver; this catches literal
	/// IP hosts, which never reach it.
	pub fn refusal(&self, user_owned: bool, url: &str) -> Option<String> {
		if !(user_owned && self.guard_user_targets) {
			return None;
		}
		super::target_guard::non_public_literal(url).map(|address| format!("target {address} is not a public address"))
	}

	/// Client for a subscription with (`true`) or without an owner.
	pub fn for_owner(&self, user_owned: bool) -> &Client {
		if user_owned { &self.user } else { &self.staff }
	}
}

/// Outcome recorded when a delivery is refused before sending.
pub fn refused(reason: String) -> SendOutcome {
	SendOutcome { success: false, status: None, body: None, error: Some(reason), retry_after: None }
}

/// POST one delivery. Any 2xx is success; everything else (network error,
/// 3xx beyond the redirect limit, 4xx, 5xx) is a retryable failure.
/// One argument per signed header / body part, on purpose.
#[allow(clippy::too_many_arguments)]
pub async fn send(
	client:      &Client,
	url:         &str,
	secret:      &str,
	event_id:    Uuid,
	event_type:  &str,
	attempt:     i32,
	body:        &[u8],
	timestamp:   i64,
) -> SendOutcome {
	let response = client
		.post(url)
		.header("Content-Type", "application/json")
		.header("X-Event-Type", event_type)
		.header("X-Event-Id", event_id.to_string())
		.header("X-Timestamp", timestamp.to_string())
		.header("X-Delivery-Attempt", attempt.to_string())
		.header("X-Signature", signature(secret, timestamp, body))
		.body(body.to_vec())
		.send()
		.await;

	match response {
		Ok(response) => {
			let status = response.status();
			let retry_after = response
				.headers()
				.get(reqwest::header::RETRY_AFTER)
				.and_then(|value| value.to_str().ok())
				.and_then(|value| value.trim().parse::<u64>().ok())
				.map(Duration::from_secs);
			let mut text = response.text().await.unwrap_or_default();
			if text.len() > RESPONSE_BODY_LIMIT {
				let mut cut = RESPONSE_BODY_LIMIT;
				while !text.is_char_boundary(cut) {
					cut -= 1;
				}
				text.truncate(cut);
			}
			SendOutcome {
				success: status.is_success(),
				status: Some(status.as_u16()),
				body: Some(text),
				error: (!status.is_success()).then(|| describe(status)),
				retry_after,
			}
		}
		Err(error) => SendOutcome {
			success:     false,
			status:      None,
			body:        None,
			error:       Some(error.to_string()),
			retry_after: None,
		},
	}
}

fn describe(status: StatusCode) -> String {
	format!("receiver answered HTTP {}", status.as_u16())
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn signature_matches_the_spec_formula() {
		// Independent check: HMAC-SHA256("secret", "1714694400.{}") computed
		// with `openssl dgst -sha256 -hmac secret`.
		assert_eq!(
			signature("secret", 1_714_694_400, b"{}"),
			"sha256=a1ff3ca12bc3df121a603ae7b4ef69a5a6da6942c4108dc2106e079d17a3fca4"
		);
	}

	#[test]
	fn secrets_differ_per_subscription_and_key() {
		let a = Uuid::from_u128(1);
		let b = Uuid::from_u128(2);
		let key = "k".repeat(32);
		assert_eq!(subscription_secret(&key, a), subscription_secret(&key, a));
		assert_ne!(subscription_secret(&key, a), subscription_secret(&key, b));
		assert_ne!(subscription_secret(&key, a), subscription_secret(&"j".repeat(32), a));
		assert_eq!(subscription_secret(&key, a).len(), 64);
	}

	#[test]
	fn retry_schedule_then_dead_letter() {
		assert_eq!(MAX_ATTEMPTS, 7);
		assert_eq!(next_delay(1, None), Some(Duration::from_secs(30)));
		assert_eq!(next_delay(6, None), Some(Duration::from_secs(86_400)));
		assert_eq!(next_delay(7, None), None, "7 attempts → dead letter");
		assert_eq!(next_delay(1, Some(Duration::from_secs(300))), Some(Duration::from_secs(300)), "Retry-After longer wins");
		assert_eq!(next_delay(1, Some(Duration::from_secs(5))), Some(Duration::from_secs(30)), "never shorter than the schedule");
	}
}
