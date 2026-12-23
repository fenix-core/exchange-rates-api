// src/notifications/mod.rs
//
// Outbound notifications (ADR 0013 stage 2).
//
//   rate write path ──(same tx)──▶ domain_events (outbox)
//                                      │ dispatcher (FOR UPDATE SKIP LOCKED)
//                                      ▼
//                     effective channel policy for the event's provider
//                                      │
//                     webhook ──▶ webhook_deliveries ──▶ signed POST + retries
//                     sse     ──▶ domain_events.streamable ──▶ stream::EventHub
//                                 (each replica) ──▶ GET /v1/events
//                     (push, telegram… — later stages)
//
// Channel policy resolution, first match wins per field:
//   1. provider override (`providers.notification_policy`, NULL = inherit)
//   2. global default (`notification_settings` row `global`)
// …then intersected with the channels this deployment can actually serve.

pub mod dispatcher;
pub mod stream;
pub mod subscriptions;
pub mod target_guard;
#[cfg(test)]
mod integration_tests;
pub mod webhook;

use std::sync::Arc;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::Value as JsonValue;

pub const EVENT_RATE_PUBLISHED: &str = "rate.published";
pub const EVENT_RATE_EFFECTIVE: &str = "rate.effective";
pub const EVENT_FETCH_FAILED: &str = "provider.fetch_failed";
pub const EVENT_WEBHOOK_TEST: &str = "webhook.test";

/// Events a policy may list.
pub const KNOWN_EVENTS: &[&str] = &[EVENT_RATE_PUBLISHED, EVENT_RATE_EFFECTIVE, EVENT_FETCH_FAILED];

/// Channel names a policy may list (ADR 0013 B / B2). Only some are
/// implemented; the rest are accepted so policies can be written ahead of
/// the channel shipping.
pub const KNOWN_CHANNELS: &[&str] = &["webhook", "sse", "web_push", "push", "telegram", "discord", "slack", "email"];

pub const CHANNEL_WEBHOOK: &str = "webhook";
pub const CHANNEL_SSE: &str = "sse";

/// Default for `WEBHOOKS_MAX_PER_USER`.
pub const DEFAULT_MAX_WEBHOOKS_PER_USER: i64 = 5;

/// Minimum length of `WEBHOOK_SIGNING_KEY`.
pub const MIN_SIGNING_KEY_LEN: usize = 32;

/// Deployment-level notification settings, read once from the environment.
#[derive(Clone)]
pub struct NotificationsConfig {
	/// Master key from which every webhook subscription's secret is derived.
	/// `None` → the webhook channel is unavailable.
	pub signing_key:   Option<Arc<str>>,
	/// Accept `http://` webhook URLs (local development and tests only).
	pub allow_http:    bool,
	/// How often the dispatcher looks for due events and deliveries.
	pub poll_interval: Duration,
	/// Per-request timeout for webhook POSTs.
	pub http_timeout:  Duration,
	/// Let user-owned (`/me/webhooks`) subscriptions target loopback and
	/// private addresses — local development and tests only (SSRF guard off).
	pub allow_private_targets: bool,
	/// Active `/me/webhooks` subscriptions a user may hold.
	pub max_per_user:  i64,
	/// Serve `GET /v1/events` and route events to the `sse` channel.
	/// `SSE_ENABLED`, on by default in the binary; off in `Default` so a
	/// bare test state behaves like a deployment without the stream.
	pub sse_enabled:   bool,
}

impl std::fmt::Debug for NotificationsConfig {
	fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		formatter
			.debug_struct("NotificationsConfig")
			.field("signing_key", &self.signing_key.as_ref().map(|_| "<redacted>"))
			.field("allow_http", &self.allow_http)
			.field("poll_interval", &self.poll_interval)
			.field("http_timeout", &self.http_timeout)
			.field("allow_private_targets", &self.allow_private_targets)
			.field("max_per_user", &self.max_per_user)
			.field("sse_enabled", &self.sse_enabled)
			.finish()
	}
}

impl Default for NotificationsConfig {
	fn default() -> Self {
		Self {
			signing_key:   None,
			allow_http:    false,
			poll_interval: Duration::from_secs(10),
			http_timeout:  Duration::from_secs(10),
			allow_private_targets: false,
			max_per_user:  DEFAULT_MAX_WEBHOOKS_PER_USER,
			sse_enabled:   false,
		}
	}
}

impl NotificationsConfig {
	/// `WEBHOOK_SIGNING_KEY` (≥ 32 chars), `WEBHOOK_ALLOW_HTTP` (Y/N),
	/// `WEBHOOK_ALLOW_PRIVATE_TARGETS` (Y/N), `WEBHOOKS_MAX_PER_USER`,
	/// `NOTIFICATIONS_POLL_INTERVAL_S`, `WEBHOOK_TIMEOUT_S`, `SSE_ENABLED`
	/// (Y/N, default Y).
	pub fn from_env() -> Self {
		let defaults = Self::default();
		let signing_key = std::env::var("WEBHOOK_SIGNING_KEY")
			.ok()
			.map(|key| key.trim().to_string())
			.filter(|key| {
				if !key.is_empty() && key.len() < MIN_SIGNING_KEY_LEN {
					tracing::warn!("`WEBHOOK_SIGNING_KEY` shorter than {MIN_SIGNING_KEY_LEN} chars — webhooks disabled.");
				}
				key.len() >= MIN_SIGNING_KEY_LEN
			})
			.map(Arc::from);
		let flag = |name: &str| {
			std::env::var(name)
				.map(|value| matches!(value.trim().to_ascii_uppercase().as_str(), "Y" | "YES" | "TRUE" | "T" | "1"))
				.unwrap_or(false)
		};
		let allow_http = flag("WEBHOOK_ALLOW_HTTP");
		let sse_enabled = std::env::var("SSE_ENABLED").map_or(true, |value| value.trim().is_empty() || flag("SSE_ENABLED"));
		let allow_private_targets = flag("WEBHOOK_ALLOW_PRIVATE_TARGETS");
		if allow_private_targets {
			tracing::warn!("`WEBHOOK_ALLOW_PRIVATE_TARGETS` is on — user webhooks may reach internal hosts (dev only).");
		}
		let max_per_user = std::env::var("WEBHOOKS_MAX_PER_USER")
			.ok()
			.and_then(|value| value.trim().parse::<i64>().ok())
			.filter(|max| *max > 0)
			.unwrap_or(defaults.max_per_user);
		let seconds = |name: &str, default: Duration| {
			std::env::var(name)
				.ok()
				.and_then(|value| value.parse::<u64>().ok())
				.filter(|secs| *secs > 0)
				.map(Duration::from_secs)
				.unwrap_or(default)
		};
		Self {
			signing_key,
			allow_http,
			poll_interval: seconds("NOTIFICATIONS_POLL_INTERVAL_S", defaults.poll_interval),
			http_timeout: seconds("WEBHOOK_TIMEOUT_S", defaults.http_timeout),
			allow_private_targets,
			max_per_user,
			sse_enabled,
		}
	}

	/// Channels this deployment can deliver to right now.
	pub fn available_channels(&self) -> Vec<String> {
		let mut channels = Vec::new();
		if self.signing_key.is_some() {
			channels.push(CHANNEL_WEBHOOK.to_string());
		}
		if self.sse_enabled {
			channels.push(CHANNEL_SSE.to_string());
		}
		channels
	}
}



// =====================================================================
// Policy
// =====================================================================

/// A stored policy (global or provider override). `None` fields inherit.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PolicyDocument {
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub channels: Option<Vec<String>>,
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub events:   Option<Vec<String>>,
}

impl PolicyDocument {
	/// Parse a stored JSONB value. Non-objects / NULL → empty (inherit all).
	pub fn from_jsonb(value: Option<&JsonValue>) -> Self {
		value.and_then(|value| serde_json::from_value(value.clone()).ok()).unwrap_or_default()
	}

	/// Validate names against [`KNOWN_CHANNELS`] / [`KNOWN_EVENTS`] — used
	/// by the admin endpoints before storing.
	pub fn validate(&self) -> Result<(), String> {
		for channel in self.channels.iter().flatten() {
			if !KNOWN_CHANNELS.contains(&channel.as_str()) {
				return Err(format!("unknown channel `{channel}`; known: {KNOWN_CHANNELS:?}"));
			}
		}
		for event in self.events.iter().flatten() {
			if !KNOWN_EVENTS.contains(&event.as_str()) {
				return Err(format!("unknown event `{event}`; known: {KNOWN_EVENTS:?}"));
			}
		}
		Ok(())
	}
}

/// Resolved policy for one provider.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct EffectivePolicy {
	/// Channels the events of this provider go to (configured ∩ available).
	pub channels:            Vec<String>,
	pub events:              Vec<String>,
	/// Configured but not deliverable in this deployment.
	pub unavailable_channels: Vec<String>,
	/// Where each field came from: `provider` or `global`.
	pub channels_source:     &'static str,
	pub events_source:       &'static str,
}

impl EffectivePolicy {
	pub fn delivers(&self, channel: &str, event_type: &str) -> bool {
		self.channels.iter().any(|candidate| candidate == channel) && self.events.iter().any(|candidate| candidate == event_type)
	}
}

/// Field-by-field override: a provider field replaces the global one
/// entirely; an absent field inherits.
pub fn resolve(global: &PolicyDocument, provider: &PolicyDocument, available: &[String]) -> EffectivePolicy {
	let (configured_channels, channels_source) = match &provider.channels {
		Some(channels) => (channels.clone(), "provider"),
		None => (global.channels.clone().unwrap_or_default(), "global"),
	};
	let (events, events_source) = match &provider.events {
		Some(events) => (events.clone(), "provider"),
		None => (global.events.clone().unwrap_or_default(), "global"),
	};
	let (channels, unavailable_channels): (Vec<String>, Vec<String>) =
		configured_channels.into_iter().partition(|channel| available.contains(channel));
	EffectivePolicy { channels, events, unavailable_channels, channels_source, events_source }
}

#[cfg(test)]
mod tests {
	use serde_json::json;

	use super::*;

	fn doc(value: JsonValue) -> PolicyDocument {
		PolicyDocument::from_jsonb(Some(&value))
	}

	fn global() -> PolicyDocument {
		doc(json!({"channels": ["webhook", "sse"], "events": ["rate.published", "rate.effective", "provider.fetch_failed"]}))
	}

	fn available() -> Vec<String> {
		vec!["webhook".to_string()]
	}

	#[test]
	fn provider_without_override_inherits_global() {
		let effective = resolve(&global(), &PolicyDocument::from_jsonb(None), &available());
		assert_eq!(effective.channels, vec!["webhook"]);
		assert_eq!(effective.unavailable_channels, vec!["sse"], "sse not implemented yet");
		assert_eq!(effective.events.len(), 3);
		assert_eq!((effective.channels_source, effective.events_source), ("global", "global"));
	}

	#[test]
	fn override_replaces_each_field_it_defines() {
		let effective = resolve(&global(), &doc(json!({"channels": ["sse"]})), &available());
		assert!(effective.channels.is_empty(), "sse only → nothing deliverable today");
		assert_eq!(effective.channels_source, "provider");
		assert_eq!(effective.events_source, "global", "events still inherited");

		let effective = resolve(&global(), &doc(json!({"events": ["rate.effective"]})), &available());
		assert_eq!(effective.channels, vec!["webhook"]);
		assert!(effective.delivers("webhook", "rate.effective"));
		assert!(!effective.delivers("webhook", "rate.published"));
	}

	#[test]
	fn empty_list_disables_explicitly() {
		let effective = resolve(&global(), &doc(json!({"channels": []})), &available());
		assert!(effective.channels.is_empty());
		assert!(effective.unavailable_channels.is_empty());
	}

	#[test]
	fn deployment_without_webhook_key_delivers_nothing() {
		let effective = resolve(&global(), &PolicyDocument::default(), &[]);
		assert!(!effective.delivers("webhook", "rate.published"));
	}

	#[test]
	fn validation_rejects_unknown_names() {
		assert!(doc(json!({"channels": ["webhook", "telegram"]})).validate().is_ok());
		assert!(doc(json!({"channels": ["pigeon"]})).validate().unwrap_err().contains("pigeon"));
		assert!(doc(json!({"events": ["rate.updated"]})).validate().unwrap_err().contains("rate.updated"));
	}

	#[test]
	fn available_channels_follow_the_signing_key() {
		assert!(NotificationsConfig::default().available_channels().is_empty());
		let config = NotificationsConfig { signing_key: Some(Arc::from("k".repeat(32))), ..Default::default() };
		assert_eq!(config.available_channels(), vec!["webhook"]);
		assert!(!format!("{config:?}").contains("kkkk"), "key redacted from Debug");
		let config = NotificationsConfig { sse_enabled: true, ..config };
		assert_eq!(config.available_channels(), vec!["webhook", "sse"]);
	}
}
