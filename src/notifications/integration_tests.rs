// src/notifications/integration_tests.rs
//
// `#[sqlx::test]` coverage for ADR 0013 stage 2: outbox events, channel
// policy (global + per-provider override), and signed webhook deliveries
// with retries — end to end against a local receiver. Ignored by default;
// see `src/services/integration_tests.rs` for how to run them.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use axum::body::{Body, Bytes};
use axum::extract::State;
use axum::http::{HeaderMap, Request, StatusCode};
use axum::response::IntoResponse;
use axum::Router;
use serde_json::{json, Value as JsonValue};
use sqlx::PgPool;

use super::dispatcher::{self, TickReport};
use super::webhook;
use super::NotificationsConfig;
use crate::app_state::AppState;
use crate::repository::providers_repo;
use crate::services::rate_service::{self, WriteMode};
use crate::test_support::*;

const ADMIN_TOKEN: &str = "test-admin-token-0123456789abcdef";
const SIGNING_KEY: &str = "test-signing-key-0123456789abcdef0123";

/// What the receiver saw.
#[derive(Debug, Clone)]
struct Received {
	headers: HeaderMap,
	body:    Bytes,
}

#[derive(Clone)]
struct Receiver {
	received: Arc<Mutex<Vec<Received>>>,
	statuses: Arc<Mutex<VecDeque<StatusCode>>>,
}

async fn receive(State(receiver): State<Receiver>, headers: HeaderMap, body: Bytes) -> impl IntoResponse {
	receiver.received.lock().unwrap().push(Received { headers, body });
	receiver.statuses.lock().unwrap().pop_front().unwrap_or(StatusCode::OK)
}

/// Local webhook receiver answering the given statuses in order, then 200.
async fn receiver(statuses: Vec<StatusCode>) -> (String, Arc<Mutex<Vec<Received>>>) {
	let state = Receiver { received: Arc::default(), statuses: Arc::new(Mutex::new(statuses.into())) };
	let received = Arc::clone(&state.received);
	let app = Router::new().fallback(receive).with_state(state);
	let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
	let address = listener.local_addr().unwrap();
	tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
	(format!("http://{address}/hooks"), received)
}

fn config() -> NotificationsConfig {
	NotificationsConfig {
		signing_key: Some(Arc::from(SIGNING_KEY)),
		allow_http: true,
		allow_private_targets: true,
		..NotificationsConfig::default()
	}
}

fn notifying_state(pool: PgPool) -> AppState {
	state_with(pool, vec![]).with_admin_token(Some(Arc::from(ADMIN_TOKEN))).with_notifications(config())
}

async fn admin(state: &AppState, method: &str, uri: &str, body: Option<JsonValue>) -> (StatusCode, JsonValue) {
	let mut builder = Request::builder().method(method).uri(uri).header("authorization", format!("Bearer {ADMIN_TOKEN}"));
	let body = match body {
		Some(value) => {
			builder = builder.header("content-type", "application/json");
			Body::from(value.to_string())
		}
		None => Body::empty(),
	};
	let (status, _, json) = send(state.clone(), builder.body(body).unwrap()).await;
	(status, json)
}

async fn subscribe(state: &AppState, url: &str, extra: JsonValue) -> (i64, String) {
	let mut body = json!({"name": "erp", "url": url});
	for (key, value) in extra.as_object().unwrap() {
		body[key] = value.clone();
	}
	let (status, created) = admin(state, "POST", "/admin/webhooks", Some(body)).await;
	assert_eq!(status, StatusCode::CREATED, "{created}");
	(created["data"]["id"].as_i64().unwrap(), created["secret"].as_str().unwrap().to_string())
}

async fn tick(pool: &PgPool) -> TickReport {
	dispatcher::tick(pool, &config(), &webhook::Clients::new(&config())).await.unwrap()
}

async fn count(pool: &PgPool, sql: &'static str) -> i64 {
	sqlx::query_scalar(sql).fetch_one(pool).await.unwrap()
}

/// Publish one USD rate on a plain (immediate, every-day) BCV.
async fn publish_usd(pool: &PgPool, rate: &str, published_at: &str) {
	plain_calendar(pool, BCV).await;
	let providers_id = providers_repo::find_id_by_code(pool, BCV).await.unwrap().unwrap();
	rate_service::persist_raw_rates(pool, providers_id, &[raw_rate("USD", rate, at(published_at))]).await.unwrap();
}



// =====================================================================
// Outbox
// =====================================================================

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires Postgres (DATABASE_URL)"]
async fn only_the_newest_publication_emits_events_and_imports_never_do(pool: PgPool) {
	plain_calendar(&pool, BCV).await;
	let providers_id = providers_repo::find_id_by_code(&pool, BCV).await.unwrap().unwrap();
	// A back-filled window: three days at once.
	let window = vec![
		raw_rate("USD", "36.10", at("2026-09-30T20:00:00Z")),
		raw_rate("USD", "36.30", at("2026-10-02T20:00:00Z")),
		raw_rate("USD", "36.20", at("2026-10-01T20:00:00Z")),
	];
	rate_service::persist_raw_rates(&pool, providers_id, &window).await.unwrap();
	let events: Vec<(String, JsonValue)> =
		sqlx::query_as("SELECT event_type, payload FROM domain_events ORDER BY domain_events_id").fetch_all(&pool).await.unwrap();
	assert_eq!(events.len(), 2, "rate.published + rate.effective for the newest only");
	assert_eq!(events[0].0, "rate.published");
	assert_eq!(events[0].1["rate"], "36.300000000000");
	assert_eq!(events[0].1["provider"], "ve_bcv");
	assert_eq!(events[0].1["currency"], "USD");

	// An older backfill later never notifies.
	rate_service::persist_raw_rates(&pool, providers_id, &[raw_rate("USD", "35.90", at("2026-09-29T20:00:00Z"))])
		.await
		.unwrap();
	// Bulk imports (upsert) never notify.
	rate_service::persist_rates(&pool, providers_id, &[raw_rate("EUR", "39.00", at("2026-10-02T20:00:00Z"))], WriteMode::Upsert)
		.await
		.unwrap();
	assert_eq!(count(&pool, "SELECT COUNT(*) FROM domain_events").await, 2);
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires Postgres (DATABASE_URL)"]
async fn rate_effective_waits_until_the_rate_takes_effect(pool: PgPool) {
	// Real BCV calendar: value date 3 days ahead → effective at 08:00 then.
	let providers_id = providers_repo::find_id_by_code(&pool, BCV).await.unwrap().unwrap();
	let value_date = (chrono::Utc::now() + chrono::Duration::days(3)).date_naive();
	let reported = chrono::TimeZone::from_local_datetime(&chrono_tz::America::Caracas, &value_date.and_time(chrono::NaiveTime::MIN))
		.unwrap()
		.with_timezone(&chrono::Utc);
	rate_service::persist_raw_rates(&pool, providers_id, &[raw_rate("USD", "871.3689", reported)]).await.unwrap();

	let report = tick(&pool).await;
	assert_eq!(report.events_dispatched, 1, "only rate.published is due");
	let pending: Vec<(String, chrono::DateTime<chrono::Utc>)> =
		sqlx::query_as("SELECT event_type, occurs_at FROM domain_events WHERE status = 'pending'").fetch_all(&pool).await.unwrap();
	assert_eq!(pending.len(), 1);
	assert_eq!(pending[0].0, "rate.effective");
	assert!(pending[0].1 > chrono::Utc::now() + chrono::Duration::days(2));
}



// =====================================================================
// Webhooks end to end
// =====================================================================

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires Postgres (DATABASE_URL)"]
async fn signed_webhooks_are_delivered(pool: PgPool) {
	let state = notifying_state(pool.clone());
	let (url, received) = receiver(vec![]).await;
	let (webhook_id, secret) = subscribe(&state, &url, json!({})).await;

	publish_usd(&pool, "36.42", "2026-10-02T20:00:00Z").await;
	let report = tick(&pool).await;
	assert_eq!(report.events_dispatched, 2);
	assert_eq!(report.deliveries_created, 2);
	assert_eq!(report.delivered, 2);

	let received = received.lock().unwrap().clone();
	assert_eq!(received.len(), 2);
	for request in &received {
		let timestamp: i64 = request.headers["x-timestamp"].to_str().unwrap().parse().unwrap();
		assert_eq!(
			request.headers["x-signature"].to_str().unwrap(),
			webhook::signature(&secret, timestamp, &request.body),
			"receiver can verify with the secret returned on creation"
		);
		assert_eq!(request.headers["user-agent"], webhook::USER_AGENT);
		assert_eq!(request.headers["x-delivery-attempt"], "1");
		let body: JsonValue = serde_json::from_slice(&request.body).unwrap();
		assert_eq!(body["type"], request.headers["x-event-type"].to_str().unwrap());
		assert_eq!(body["id"], request.headers["x-event-id"].to_str().unwrap());
		assert_eq!(body["data"]["provider"], "ve_bcv");
	}

	let (status, deliveries) = admin(&state, "GET", &format!("/admin/webhooks/{webhook_id}/deliveries"), None).await;
	assert_eq!(status, StatusCode::OK);
	assert!(deliveries["data"].as_array().unwrap().iter().all(|delivery| delivery["result"] == "success"));
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires Postgres (DATABASE_URL)"]
async fn failed_deliveries_retry_then_succeed_or_dead_letter(pool: PgPool) {
	let state = notifying_state(pool.clone());
	let (url, received) = receiver(vec![StatusCode::INTERNAL_SERVER_ERROR]).await;
	subscribe(&state, &url, json!({"events": ["rate.published"]})).await;
	publish_usd(&pool, "36.42", "2026-10-02T20:00:00Z").await;

	let first = tick(&pool).await;
	assert_eq!((first.delivered, first.retrying), (0, 1));
	let (result, attempts): (String, i32) =
		sqlx::query_as("SELECT result::TEXT, attempts FROM webhook_deliveries").fetch_one(&pool).await.unwrap();
	assert_eq!((result.as_str(), attempts), ("retrying", 1));

	// Not due yet (30 s backoff): nothing happens.
	assert_eq!(tick(&pool).await.delivered, 0);

	sqlx::query("UPDATE webhook_deliveries SET next_attempt_at = now()").execute(&pool).await.unwrap();
	assert_eq!(tick(&pool).await.delivered, 1);
	assert_eq!(received.lock().unwrap().last().unwrap().headers["x-delivery-attempt"], "2");

	// A receiver that never recovers ends in dead_letter after 7 attempts.
	let (dead_url, _) = receiver(vec![StatusCode::SERVICE_UNAVAILABLE; 7]).await;
	sqlx::query("UPDATE webhook_subscriptions SET url = $1").bind(&dead_url).execute(&pool).await.unwrap();
	publish_usd(&pool, "36.50", "2026-10-03T20:00:00Z").await;
	for _ in 0..7 {
		sqlx::query("UPDATE webhook_deliveries SET next_attempt_at = now() WHERE result = 'retrying'").execute(&pool).await.unwrap();
		tick(&pool).await;
	}
	let (result, attempts): (String, i32) = sqlx::query_as(
		"SELECT result::TEXT, attempts FROM webhook_deliveries ORDER BY webhook_deliveries_id DESC LIMIT 1",
	)
	.fetch_one(&pool)
	.await
	.unwrap();
	assert_eq!((result.as_str(), attempts), ("dead_letter", 7));
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires Postgres (DATABASE_URL)"]
async fn subscription_filters_select_providers_and_currencies(pool: PgPool) {
	let state = notifying_state(pool.clone());
	let (bcra_url, bcra_received) = receiver(vec![]).await;
	let (eur_url, eur_received) = receiver(vec![]).await;
	subscribe(&state, &bcra_url, json!({"providers": ["ar_bcra"]})).await;
	subscribe(&state, &eur_url, json!({"currencies": ["eur"]})).await;

	publish_usd(&pool, "36.42", "2026-10-02T20:00:00Z").await;
	tick(&pool).await;
	assert!(bcra_received.lock().unwrap().is_empty(), "BCV event, BCRA-only subscription");
	assert!(eur_received.lock().unwrap().is_empty(), "USD event, EUR-only subscription");
}



// =====================================================================
// Channel policy
// =====================================================================

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires Postgres (DATABASE_URL)"]
async fn provider_override_replaces_the_global_policy(pool: PgPool) {
	let state = notifying_state(pool.clone());
	let (url, received) = receiver(vec![]).await;
	subscribe(&state, &url, json!({})).await;

	let (status, view) = admin(&state, "GET", "/admin/providers/ve_bcv/notification-policy", None).await;
	assert_eq!(status, StatusCode::OK);
	assert!(view["data"]["override"].is_null());
	assert_eq!(view["data"]["effective"]["channels"], json!(["webhook"]));
	assert_eq!(view["data"]["effective"]["unavailable_channels"], json!(["sse"]));
	assert_eq!(view["data"]["effective"]["channels_source"], "global");

	// BCV: only rate.effective.
	let (status, view) =
		admin(&state, "PUT", "/admin/providers/ve_bcv/notification-policy", Some(json!({"events": ["rate.effective"]}))).await;
	assert_eq!(status, StatusCode::OK, "{view}");
	assert_eq!(view["data"]["effective"]["events"], json!(["rate.effective"]));
	assert_eq!(view["data"]["effective"]["events_source"], "provider");
	assert_eq!(view["data"]["effective"]["channels_source"], "global");

	publish_usd(&pool, "36.42", "2026-10-02T20:00:00Z").await;
	tick(&pool).await;
	let types: Vec<String> = received
		.lock()
		.unwrap()
		.iter()
		.map(|request| request.headers["x-event-type"].to_str().unwrap().to_string())
		.collect();
	assert_eq!(types, vec!["rate.effective"]);

	// No channels at all for BCV.
	admin(&state, "PUT", "/admin/providers/ve_bcv/notification-policy", Some(json!({"channels": []}))).await;
	publish_usd(&pool, "36.50", "2026-10-03T20:00:00Z").await;
	tick(&pool).await;
	assert_eq!(received.lock().unwrap().len(), 1, "nothing new delivered");

	// DELETE → inherit the global again.
	let (_, view) = admin(&state, "DELETE", "/admin/providers/ve_bcv/notification-policy", None).await;
	assert!(view["data"]["override"].is_null());
	assert_eq!(view["data"]["effective"]["channels_source"], "global");
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires Postgres (DATABASE_URL)"]
async fn global_policy_drives_every_provider_without_override(pool: PgPool) {
	let state = notifying_state(pool.clone());
	let (url, received) = receiver(vec![]).await;
	subscribe(&state, &url, json!({})).await;

	let (status, body) = admin(
		&state,
		"PUT",
		"/admin/notification-policy",
		Some(json!({"channels": ["webhook", "telegram"], "events": ["rate.published"]})),
	)
	.await;
	assert_eq!(status, StatusCode::OK, "{body}");
	let (_, global) = admin(&state, "GET", "/admin/notification-policy", None).await;
	assert_eq!(global["data"]["available_channels"], json!(["webhook"]));

	publish_usd(&pool, "36.42", "2026-10-02T20:00:00Z").await;
	tick(&pool).await;
	assert_eq!(received.lock().unwrap().len(), 1, "global now sends rate.published only");

	for invalid in [json!({"channels": ["pigeon"], "events": []}), json!({"channels": ["webhook"]})] {
		let (status, _) = admin(&state, "PUT", "/admin/notification-policy", Some(invalid)).await;
		assert_eq!(status, StatusCode::BAD_REQUEST);
	}
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires Postgres (DATABASE_URL)"]
async fn fetch_failures_become_events(pool: PgPool) {
	fast_retry_policy(&pool, BCV, 1).await;
	let state = state_with(pool.clone(), vec![ScriptedProvider::new(BCV, vec![Err(crate::providers::ProviderError::NotFound)])]);
	crate::scheduler::job::run_fetch_with_retry(&state, BCV).await;
	let payload: JsonValue =
		sqlx::query_scalar("SELECT payload FROM domain_events WHERE event_type = 'provider.fetch_failed'").fetch_one(&pool).await.unwrap();
	assert_eq!(payload["provider"], "ve_bcv");
	assert_eq!(payload["attempts"], 1);
}



// =====================================================================
// Admin validation
// =====================================================================

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires Postgres (DATABASE_URL)"]
async fn webhook_admin_validation_and_test_endpoint(pool: PgPool) {
	let state = notifying_state(pool.clone());

	for body in [
		json!({"name": "x", "url": "ftp://example.com"}),
		json!({"name": "x", "url": "not a url"}),
		json!({"name": "", "url": "https://example.com"}),
		json!({"name": "x", "url": "https://example.com", "events": ["rate.updated"]}),
	] {
		let (status, response) = admin(&state, "POST", "/admin/webhooks", Some(body)).await;
		assert_eq!(status, StatusCode::BAD_REQUEST, "{response}");
	}

	let strict = state_with(pool.clone(), vec![])
		.with_admin_token(Some(Arc::from(ADMIN_TOKEN)))
		.with_notifications(NotificationsConfig { allow_http: false, ..config() });
	let (status, _) = admin(&strict, "POST", "/admin/webhooks", Some(json!({"name": "x", "url": "http://example.com"}))).await;
	assert_eq!(status, StatusCode::BAD_REQUEST, "http rejected outside dev");

	let keyless = state_with(pool.clone(), vec![]).with_admin_token(Some(Arc::from(ADMIN_TOKEN)));
	let (status, response) = admin(&keyless, "POST", "/admin/webhooks", Some(json!({"name": "x", "url": "https://e.com"}))).await;
	assert_eq!(status, StatusCode::BAD_REQUEST);
	assert!(response["type"].as_str().unwrap().ends_with("webhooks-unavailable"));

	let (url, received) = receiver(vec![]).await;
	let (id, secret) = subscribe(&state, &url, json!({})).await;
	let (status, test) = admin(&state, "POST", &format!("/admin/webhooks/{id}/test"), None).await;
	assert_eq!(status, StatusCode::OK);
	assert_eq!(test["data"]["success"], true);
	let request = received.lock().unwrap()[0].clone();
	assert_eq!(request.headers["x-event-type"], "webhook.test");
	let timestamp: i64 = request.headers["x-timestamp"].to_str().unwrap().parse().unwrap();
	assert_eq!(request.headers["x-signature"].to_str().unwrap(), webhook::signature(&secret, timestamp, &request.body));

	let (status, _) = admin(&state, "DELETE", &format!("/admin/webhooks/{id}"), None).await;
	assert_eq!(status, StatusCode::NO_CONTENT);
	let (_, listed) = admin(&state, "GET", "/admin/webhooks", None).await;
	assert_eq!(listed["data"][0]["is_active"], false);
}



// =====================================================================
// Self-service webhooks (`/me/webhooks`)
// =====================================================================

const PASSWORD: &str = "correct horse battery";

fn self_service_state(pool: PgPool, notifications: NotificationsConfig) -> AppState {
	state_with(pool, vec![])
		.with_admin_token(Some(Arc::from(ADMIN_TOKEN)))
		.with_auth(Some(crate::auth::AuthConfig::for_tests()))
		.with_notifications(notifications)
}

/// Register `email` and return its access token.
async fn user_token(state: &AppState, email: &str) -> String {
	let request = Request::builder()
		.method("POST")
		.uri("/auth/register")
		.header("content-type", "application/json")
		.body(Body::from(json!({"email": email, "password": PASSWORD}).to_string()))
		.unwrap();
	let (status, _, body) = send(state.clone(), request).await;
	assert_eq!(status, StatusCode::CREATED, "{body}");
	body["tokens"]["access_token"].as_str().unwrap().to_string()
}

async fn me(state: &AppState, token: &str, method: &str, uri: &str, body: Option<JsonValue>) -> (StatusCode, JsonValue) {
	let mut builder = Request::builder().method(method).uri(uri).header("authorization", format!("Bearer {token}"));
	let body = match body {
		Some(value) => {
			builder = builder.header("content-type", "application/json");
			Body::from(value.to_string())
		}
		None => Body::empty(),
	};
	let (status, _, json) = send(state.clone(), builder.body(body).unwrap()).await;
	(status, json)
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires Postgres (DATABASE_URL)"]
async fn me_webhooks_are_private_capped_and_delivered(pool: PgPool) {
	let state = self_service_state(pool.clone(), NotificationsConfig { max_per_user: 2, ..config() });
	let ana = user_token(&state, "ana@example.com").await;
	let bob = user_token(&state, "bob@example.com").await;
	let (url, received) = receiver(vec![]).await;

	let (status, created) =
		me(&state, &ana, "POST", "/me/webhooks", Some(json!({"name": "erp", "url": url, "currencies": ["usd"]}))).await;
	assert_eq!(status, StatusCode::CREATED, "{created}");
	let id = created["data"]["id"].as_str().unwrap().to_string();
	let secret = created["secret"].as_str().unwrap().to_string();
	assert!(id.parse::<uuid::Uuid>().is_ok(), "public id is the uuid");
	assert_eq!(created["data"]["currencies"], json!(["USD"]));
	assert!(created["data"].get("users_id").is_none(), "owner not exposed");

	// Another user sees none of it.
	let (_, listed) = me(&state, &bob, "GET", "/me/webhooks", None).await;
	assert_eq!(listed["data"], json!([]));
	for (method, uri) in [
		("GET", format!("/me/webhooks/{id}")),
		("DELETE", format!("/me/webhooks/{id}")),
		("GET", format!("/me/webhooks/{id}/deliveries")),
		("POST", format!("/me/webhooks/{id}/test")),
	] {
		let (status, _) = me(&state, &bob, method, &uri, None).await;
		assert_eq!(status, StatusCode::NOT_FOUND, "{method} {uri} for a foreign subscription");
	}
	let (status, _) = me(&state, "not-a-token", "GET", "/me/webhooks", None).await;
	assert_eq!(status, StatusCode::UNAUTHORIZED);

	// Per-user cap.
	let (status, _) = me(&state, &ana, "POST", "/me/webhooks", Some(json!({"name": "two", "url": url}))).await;
	assert_eq!(status, StatusCode::CREATED);
	let (status, _) = me(&state, &ana, "POST", "/me/webhooks", Some(json!({"name": "three", "url": url}))).await;
	assert_eq!(status, StatusCode::CONFLICT);
	let (_, listed) = me(&state, &ana, "GET", "/me/webhooks", None).await;
	assert_eq!(listed["data"].as_array().unwrap().len(), 2);
	assert_eq!(listed["meta"]["limit"], 2);

	// Test endpoint: signed with the secret returned on creation.
	let (status, test) = me(&state, &ana, "POST", &format!("/me/webhooks/{id}/test"), None).await;
	assert_eq!(status, StatusCode::OK, "{test}");
	assert_eq!(test["data"]["success"], true);
	let request = received.lock().unwrap().pop().unwrap();
	let timestamp: i64 = request.headers["x-timestamp"].to_str().unwrap().parse().unwrap();
	assert_eq!(request.headers["x-signature"].to_str().unwrap(), webhook::signature(&secret, timestamp, &request.body));
	received.lock().unwrap().clear();

	// Real events reach user subscriptions through the dispatcher.
	publish_usd(&pool, "36.42", "2026-10-02T20:00:00Z").await;
	let report = tick(&pool).await;
	assert_eq!(report.delivered, 4, "2 events × 2 subscriptions");
	let (_, deliveries) = me(&state, &ana, "GET", &format!("/me/webhooks/{id}/deliveries"), None).await;
	assert_eq!(deliveries["data"].as_array().unwrap().len(), 2);

	// A suspended owner stops receiving webhooks.
	sqlx::query("UPDATE users SET status = 'suspended' WHERE email = 'ana@example.com'").execute(&pool).await.unwrap();
	publish_usd(&pool, "36.50", "2026-10-03T20:00:00Z").await;
	assert_eq!(tick(&pool).await.deliveries_created, 0);

	// Delete = deactivate; frees a slot.
	sqlx::query("UPDATE users SET status = 'active' WHERE email = 'ana@example.com'").execute(&pool).await.unwrap();
	let (status, _) = me(&state, &ana, "DELETE", &format!("/me/webhooks/{id}"), None).await;
	assert_eq!(status, StatusCode::NO_CONTENT);
	let (status, _) = me(&state, &ana, "DELETE", &format!("/me/webhooks/{id}"), None).await;
	assert_eq!(status, StatusCode::NOT_FOUND);
	let (status, _) = me(&state, &ana, "POST", &format!("/me/webhooks/{id}/test"), None).await;
	assert_eq!(status, StatusCode::CONFLICT, "inactive subscriptions cannot be tested");
	let (status, _) = me(&state, &ana, "POST", "/me/webhooks", Some(json!({"name": "three", "url": url}))).await;
	assert_eq!(status, StatusCode::CREATED);
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires Postgres (DATABASE_URL)"]
async fn me_webhooks_refuse_internal_targets(pool: PgPool) {
	let guarded = NotificationsConfig { allow_private_targets: false, ..config() };
	let state = self_service_state(pool.clone(), guarded.clone());
	let ana = user_token(&state, "ana@example.com").await;

	for url in [
		"http://127.0.0.1:8181/hook",
		"http://localhost:8181/hook",
		"http://10.0.0.5/hook",
		"http://192.168.1.10/hook",
		"http://169.254.169.254/latest/meta-data",
		"http://[::1]/hook",
		"http://[::ffff:127.0.0.1]/hook",
		"https://user:pass@example.com/hook",
	] {
		let (status, response) = me(&state, &ana, "POST", "/me/webhooks", Some(json!({"name": "x", "url": url}))).await;
		assert_eq!(status, StatusCode::BAD_REQUEST, "{url} → {response}");
	}

	// Staff subscriptions may target internal hosts (an ERP on the LAN).
	let (url, received) = receiver(vec![]).await;
	let (status, _) = admin(&state, "POST", "/admin/webhooks", Some(json!({"name": "lan", "url": url}))).await;
	assert_eq!(status, StatusCode::CREATED);

	// Rows that point inside anyway (created before the guard, or by hand)
	// are refused at send time, by literal IP and by resolver.
	let localhost_url = url.replace("127.0.0.1", "localhost");
	for target in [&url, &localhost_url] {
		sqlx::query(
			"INSERT INTO webhook_subscriptions (name, url, users_id)
			 SELECT 'sneaky', $1, users_id FROM users WHERE email = 'ana@example.com'",
		)
		.bind(target)
		.execute(&pool)
		.await
		.unwrap();
	}
	publish_usd(&pool, "36.42", "2026-10-02T20:00:00Z").await;
	let report = dispatcher::tick(&pool, &guarded, &webhook::Clients::new(&guarded)).await.unwrap();
	assert_eq!(report.deliveries_created, 6, "2 events × (staff + 2 user rows)");
	assert_eq!(report.delivered, 2, "only the staff subscription");
	assert_eq!(report.retrying, 4);
	assert_eq!(received.lock().unwrap().len(), 2);
	let errors: Vec<Option<String>> =
		sqlx::query_scalar("SELECT last_error FROM webhook_deliveries WHERE result = 'retrying'").fetch_all(&pool).await.unwrap();
	assert!(errors.iter().all(Option::is_some));
}



// =====================================================================
// Event stream (`GET /v1/events`)
// =====================================================================

fn sse_config() -> NotificationsConfig {
	NotificationsConfig { sse_enabled: true, ..config() }
}

async fn streamable_count(pool: &PgPool) -> i64 {
	count(pool, "SELECT count(*) FROM domain_events WHERE streamable").await
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires Postgres (DATABASE_URL)"]
async fn the_sse_channel_policy_decides_what_is_streamable(pool: PgPool) {
	publish_usd(&pool, "36.10", "2026-05-04T13:00:00Z").await;
	dispatcher::tick(&pool, &config(), &webhook::Clients::new(&config())).await.unwrap();
	assert_eq!(streamable_count(&pool).await, 0, "deployment without the stream");

	publish_usd(&pool, "36.20", "2026-05-05T13:00:00Z").await;
	dispatcher::tick(&pool, &sse_config(), &webhook::Clients::new(&sse_config())).await.unwrap();
	assert_eq!(streamable_count(&pool).await, 2, "global policy lists sse");

	sqlx::query("UPDATE providers SET notification_policy = '{\"channels\": [\"webhook\"]}' WHERE code = $1")
		.bind(BCV)
		.execute(&pool)
		.await
		.unwrap();
	publish_usd(&pool, "36.30", "2026-05-06T13:00:00Z").await;
	dispatcher::tick(&pool, &sse_config(), &webhook::Clients::new(&sse_config())).await.unwrap();
	assert_eq!(streamable_count(&pool).await, 2, "provider override without sse");
	assert_eq!(count(&pool, "SELECT count(*) FROM domain_events WHERE status = 'pending'").await, 0);
}

mod event_stream {
	use std::time::Duration;

	use axum::body::BodyDataStream;
	use tokio_stream::StreamExt;
	use tower::ServiceExt;

	use super::*;
	use crate::notifications::stream::{EventHub, Poller, StreamConfig};
	use crate::routes::build_router;

	fn stream_state(pool: PgPool, hub: &EventHub) -> AppState {
		state_with(pool, vec![]).with_notifications(sse_config()).with_event_hub(Some(hub.clone()))
	}

	async fn connect(state: &AppState, uri: &str, last_event_id: Option<&str>) -> (StatusCode, HeaderMap, BodyDataStream) {
		let mut builder = Request::builder().uri(uri);
		if let Some(id) = last_event_id {
			builder = builder.header("last-event-id", id);
		}
		let response = build_router(state.clone()).oneshot(builder.body(Body::empty()).unwrap()).await.unwrap();
		let (parts, body) = response.into_parts();
		(parts.status, parts.headers, body.into_data_stream())
	}

	/// Next SSE message that is not a bare comment.
	async fn next_message(body: &mut BodyDataStream) -> String {
		loop {
			let chunk = tokio::time::timeout(Duration::from_secs(5), body.next())
				.await
				.expect("no SSE message within 5 s")
				.expect("stream ended")
				.unwrap();
			let text = String::from_utf8(chunk.to_vec()).unwrap();
			if text.lines().any(|line| line.starts_with("data:")) {
				return text;
			}
		}
	}

	fn field<'a>(message: &'a str, name: &str) -> &'a str {
		message
			.lines()
			.find_map(|line| line.strip_prefix(&format!("{name}:")))
			.map(str::trim)
			.unwrap_or_default()
	}

	#[sqlx::test(migrations = "./migrations")]
	#[ignore = "requires Postgres (DATABASE_URL)"]
	async fn streams_live_events_through_filters_and_replays_after_last_event_id(pool: PgPool) {
		let hub = EventHub::new(StreamConfig::default());
		let state = stream_state(pool.clone(), &hub);

		let (status, headers, mut body) = connect(&state, "/v1/events?events=rate.published&currency=usd", None).await;
		assert_eq!(status, StatusCode::OK);
		assert_eq!(headers["content-type"], "text/event-stream");
		assert_eq!(headers["x-accel-buffering"], "no");
		assert_eq!(hub.open_connections(), 1);
		// Let the client task subscribe before the poller runs.
		tokio::time::sleep(Duration::from_millis(50)).await;

		publish_usd(&pool, "36.10", "2026-05-04T13:00:00Z").await;
		dispatcher::tick(&pool, &sse_config(), &webhook::Clients::new(&sse_config())).await.unwrap();
		let mut poller = Poller::default();
		assert_eq!(poller.poll(&pool, &hub).await.unwrap(), 2, "published + effective");
		assert_eq!(poller.poll(&pool, &hub).await.unwrap(), 0, "lookback never re-sends");

		let message = next_message(&mut body).await;
		assert_eq!(field(&message, "event"), "rate.published", "effective filtered out");
		let data: JsonValue = serde_json::from_str(field(&message, "data")).unwrap();
		assert_eq!(data["type"], "rate.published");
		assert_eq!(data["data"]["currency"], "USD");
		assert_eq!(data["data"]["rate"], "36.100000000000");
		assert_eq!(field(&message, "id"), data["id"].as_str().unwrap());

		// Reconnect after the first event of the pair: the second is replayed.
		let ids: Vec<uuid::Uuid> =
			sqlx::query_scalar("SELECT uuid FROM domain_events WHERE streamable ORDER BY dispatched_at, domain_events_id")
				.fetch_all(&pool)
				.await
				.unwrap();
		let first = ids[0].to_string();
		let (status, _, mut replay) = connect(&state, "/v1/events", Some(&first)).await;
		assert_eq!(status, StatusCode::OK);
		let message = next_message(&mut replay).await;
		assert_eq!(field(&message, "id"), ids[1].to_string());

		drop(body);
		drop(replay);
		tokio::time::sleep(Duration::from_millis(50)).await;
		assert_eq!(hub.open_connections(), 0, "slots released when clients leave");
	}

	#[sqlx::test(migrations = "./migrations")]
	#[ignore = "requires Postgres (DATABASE_URL)"]
	async fn rejects_bad_queries_and_caps_connections_per_ip(pool: PgPool) {
		let hub = EventHub::new(StreamConfig { max_per_ip: 1, ..StreamConfig::default() });
		let state = stream_state(pool, &hub);

		let (status, _, _) = connect(&state, "/v1/events?events=rate.updated", None).await;
		assert_eq!(status, StatusCode::BAD_REQUEST);
		let (status, _, _) = connect(&state, "/v1/events", Some("not-a-uuid")).await;
		assert_eq!(status, StatusCode::BAD_REQUEST);

		let (status, _, _open) = connect(&state, "/v1/events", None).await;
		assert_eq!(status, StatusCode::OK);
		let (status, headers, _) = connect(&state, "/v1/events", None).await;
		assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
		assert!(headers.contains_key("retry-after"));
	}

	#[sqlx::test(migrations = "./migrations")]
	#[ignore = "requires Postgres (DATABASE_URL)"]
	async fn is_not_mounted_without_a_hub(pool: PgPool) {
		let state = state_with(pool, vec![]);
		let (status, _, _) = connect(&state, "/v1/events", None).await;
		assert_ne!(status, StatusCode::OK);
	}
}
