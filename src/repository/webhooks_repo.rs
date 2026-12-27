// src/repository/webhooks_repo.rs
//
// Webhook subscriptions and their deliveries (spec 11, ADR 0013 stage 2).
// A subscription is staff-owned (`users_id IS NULL`, `/admin/webhooks`) or
// user-owned (`/me/webhooks`); the `*_for_user` functions always scope by
// owner so one user can never see or touch another's subscriptions. Deliveries are claimed with a lease
// (`next_attempt_at = now() + lease` under `FOR UPDATE SKIP LOCKED`) so
// several replicas never POST the same delivery concurrently, and a crashed
// worker's claim simply expires.

use std::time::Duration;

use chrono::{DateTime, Utc};
use serde::Serialize;
use serde_json::Value as JsonValue;
use sqlx::{AssertSqlSafe, FromRow, PgExecutor, PgPool};
use uuid::Uuid;

#[derive(Debug, Clone, FromRow, Serialize)]
pub struct WebhookSubscriptionRow {
	#[serde(rename = "id")]
	pub webhook_subscriptions_id: i64,
	pub uuid:                     Uuid,
	pub name:                     String,
	pub url:                      String,
	pub events:                   Vec<String>,
	pub providers:                Vec<String>,
	pub currencies:               Vec<String>,
	pub is_active:                bool,
	pub created_at:               DateTime<Utc>,
	/// Owner (`/me/webhooks`); `None` for staff subscriptions. Not exposed.
	#[serde(skip)]
	pub users_id:                 Option<i64>,
}

const SUBSCRIPTION_COLUMNS: &str =
	"webhook_subscriptions_id, uuid, name, url, events, providers, currencies, is_active, created_at, users_id";

#[derive(Debug, Clone)]
pub struct NewSubscription<'a> {
	pub name:       &'a str,
	pub url:        &'a str,
	pub events:     &'a [String],
	pub providers:  &'a [String],
	pub currencies: &'a [String],
	/// `None` = staff subscription.
	pub users_id:   Option<i64>,
}

pub async fn create(pool: &PgPool, input: NewSubscription<'_>) -> Result<WebhookSubscriptionRow, sqlx::Error> {
	sqlx::query_as::<_, WebhookSubscriptionRow>(AssertSqlSafe(format!(
		"INSERT INTO webhook_subscriptions (name, url, events, providers, currencies, users_id)
		 VALUES ($1, $2, $3, $4, $5, $6)
		 RETURNING {SUBSCRIPTION_COLUMNS}"
	)))
	.bind(input.name)
	.bind(input.url)
	.bind(input.events)
	.bind(input.providers)
	.bind(input.currencies)
	.bind(input.users_id)
	.fetch_one(pool)
	.await
}

pub async fn list(pool: &PgPool) -> Result<Vec<WebhookSubscriptionRow>, sqlx::Error> {
	sqlx::query_as::<_, WebhookSubscriptionRow>(AssertSqlSafe(format!(
		"SELECT {SUBSCRIPTION_COLUMNS} FROM webhook_subscriptions ORDER BY webhook_subscriptions_id"
	)))
	.fetch_all(pool)
	.await
}

pub async fn find(pool: &PgPool, id: i64) -> Result<Option<WebhookSubscriptionRow>, sqlx::Error> {
	sqlx::query_as::<_, WebhookSubscriptionRow>(AssertSqlSafe(format!(
		"SELECT {SUBSCRIPTION_COLUMNS} FROM webhook_subscriptions WHERE webhook_subscriptions_id = $1"
	)))
	.bind(id)
	.fetch_optional(pool)
	.await
}

/// Soft delete: stops new deliveries; history is kept.
pub async fn deactivate(pool: &PgPool, id: i64) -> Result<bool, sqlx::Error> {
	sqlx::query(
		"UPDATE webhook_subscriptions SET is_active = false, status = 'inactive'
		 WHERE webhook_subscriptions_id = $1 AND is_active",
	)
	.bind(id)
	.execute(pool)
	.await
	.map(|result| result.rows_affected() > 0)
}

/// Subscriptions owned by `users_id`, active first, newest first.
pub async fn list_for_user(pool: &PgPool, users_id: i64) -> Result<Vec<WebhookSubscriptionRow>, sqlx::Error> {
	sqlx::query_as::<_, WebhookSubscriptionRow>(AssertSqlSafe(format!(
		"SELECT {SUBSCRIPTION_COLUMNS} FROM webhook_subscriptions
		 WHERE users_id = $1
		 ORDER BY is_active DESC, webhook_subscriptions_id DESC"
	)))
	.bind(users_id)
	.fetch_all(pool)
	.await
}

/// One subscription by public uuid, only if `users_id` owns it.
pub async fn find_for_user(
	pool: &PgPool,
	users_id: i64,
	uuid: Uuid,
) -> Result<Option<WebhookSubscriptionRow>, sqlx::Error> {
	sqlx::query_as::<_, WebhookSubscriptionRow>(AssertSqlSafe(format!(
		"SELECT {SUBSCRIPTION_COLUMNS} FROM webhook_subscriptions WHERE uuid = $1 AND users_id = $2"
	)))
	.bind(uuid)
	.bind(users_id)
	.fetch_optional(pool)
	.await
}

pub async fn count_active_for_user(pool: &PgPool, users_id: i64) -> Result<i64, sqlx::Error> {
	sqlx::query_scalar("SELECT count(*) FROM webhook_subscriptions WHERE users_id = $1 AND is_active")
		.bind(users_id)
		.fetch_one(pool)
		.await
}

/// Create one pending delivery per active subscription whose filters match
/// the event (empty filter = everything). A user-owned subscription only
/// receives events while its owner may sign in (suspended / banned accounts
/// stop getting webhooks). Idempotent per (subscription, event).
pub async fn enqueue_for_event<'e, E: PgExecutor<'e>>(
	executor:         E,
	domain_events_id: i64,
	event_type:       &str,
	provider_code:    Option<&str>,
	currency:         Option<&str>,
) -> Result<u64, sqlx::Error> {
	sqlx::query(
		"INSERT INTO webhook_deliveries (webhook_subscriptions_id, domain_events_id)
		 SELECT s.webhook_subscriptions_id, $1
		 FROM webhook_subscriptions s
		 LEFT JOIN users u ON u.users_id = s.users_id
		 WHERE s.is_active AND s.status = 'active'
		   AND (s.users_id IS NULL OR (u.is_active AND u.status = 'active'))
		   AND (cardinality(s.events) = 0 OR $2 = ANY(s.events))
		   AND (cardinality(s.providers) = 0 OR $3 = ANY(s.providers))
		   AND (cardinality(s.currencies) = 0 OR $4 = ANY(s.currencies))
		 ON CONFLICT (webhook_subscriptions_id, domain_events_id) DO NOTHING",
	)
	.bind(domain_events_id)
	.bind(event_type)
	.bind(provider_code)
	.bind(currency)
	.execute(executor)
	.await
	.map(|result| result.rows_affected())
}

/// A delivery ready to be POSTed.
#[derive(Debug, Clone, FromRow)]
pub struct ClaimedDelivery {
	pub webhook_deliveries_id: i64,
	pub attempts:              i32,
	pub url:                   String,
	pub subscription_uuid:     Uuid,
	pub subscription_active:   bool,
	/// Delivered through the SSRF-guarded client.
	pub user_owned:            bool,
	pub event_uuid:            Uuid,
	pub event_type:            String,
	pub payload:               JsonValue,
	pub occurs_at:             DateTime<Utc>,
}

/// Lease up to `limit` due deliveries for `lease` and return what is needed
/// to send them.
pub async fn claim_due(pool: &PgPool, limit: i64, lease: Duration) -> Result<Vec<ClaimedDelivery>, sqlx::Error> {
	let lease_secs = i64::try_from(lease.as_secs()).unwrap_or(300);
	sqlx::query_as::<_, ClaimedDelivery>(
		"WITH claimed AS (
		     UPDATE webhook_deliveries d
		     SET next_attempt_at = now() + make_interval(secs => $2)
		     WHERE d.webhook_deliveries_id IN (
		         SELECT webhook_deliveries_id FROM webhook_deliveries
		         WHERE result IN ('pending', 'retrying') AND is_active AND next_attempt_at <= now()
		         ORDER BY next_attempt_at
		         LIMIT $1
		         FOR UPDATE SKIP LOCKED
		     )
		     RETURNING d.webhook_deliveries_id, d.attempts, d.webhook_subscriptions_id, d.domain_events_id
		 )
		 SELECT c.webhook_deliveries_id, c.attempts, s.url, s.uuid AS subscription_uuid,
		        (s.is_active AND s.status = 'active') AS subscription_active,
		        (s.users_id IS NOT NULL) AS user_owned,
		        e.uuid AS event_uuid, e.event_type, e.payload, e.occurs_at
		 FROM claimed c
		 JOIN webhook_subscriptions s ON s.webhook_subscriptions_id = c.webhook_subscriptions_id
		 JOIN domain_events e         ON e.domain_events_id         = c.domain_events_id",
	)
	.bind(limit)
	.bind(lease_secs as f64)
	.fetch_all(pool)
	.await
}

/// Final or intermediate outcome of one attempt.
#[derive(Debug, Clone)]
pub enum AttemptResult {
	Success,
	Retry { after: Duration },
	DeadLetter,
}

pub async fn record_attempt(
	pool:          &PgPool,
	delivery_id:   i64,
	attempts:      i32,
	result:        &AttemptResult,
	response_code: Option<i32>,
	response_body: Option<&str>,
	error:         Option<&str>,
) -> Result<(), sqlx::Error> {
	let (label, delay_secs, delivered) = match result {
		AttemptResult::Success => ("success", 0.0, true),
		AttemptResult::Retry { after } => ("retrying", after.as_secs_f64(), false),
		AttemptResult::DeadLetter => ("dead_letter", 0.0, false),
	};
	sqlx::query(
		"UPDATE webhook_deliveries
		 SET result             = $2::delivery_result,
		     attempts           = $3,
		     next_attempt_at    = now() + make_interval(secs => $4),
		     last_response_code = $5,
		     last_response_body = $6,
		     last_error         = $7,
		     delivered_at       = CASE WHEN $8 THEN now() ELSE delivered_at END
		 WHERE webhook_deliveries_id = $1",
	)
	.bind(delivery_id)
	.bind(label)
	.bind(attempts)
	.bind(delay_secs)
	.bind(response_code)
	.bind(response_body)
	.bind(error)
	.bind(delivered)
	.execute(pool)
	.await
	.map(|_| ())
}

#[derive(Debug, Clone, FromRow, Serialize)]
pub struct DeliveryRow {
	#[serde(rename = "id")]
	pub webhook_deliveries_id: i64,
	pub event_id:              Uuid,
	pub event_type:            String,
	pub result:                String,
	pub attempts:              i32,
	pub next_attempt_at:       DateTime<Utc>,
	pub last_response_code:    Option<i32>,
	pub last_response_body:    Option<String>,
	pub last_error:            Option<String>,
	pub delivered_at:          Option<DateTime<Utc>>,
	pub created_at:            DateTime<Utc>,
}

/// Last 100 deliveries of a subscription, newest first.
pub async fn list_deliveries(pool: &PgPool, subscription_id: i64) -> Result<Vec<DeliveryRow>, sqlx::Error> {
	sqlx::query_as::<_, DeliveryRow>(
		"SELECT d.webhook_deliveries_id, e.uuid AS event_id, e.event_type, d.result::TEXT AS result,
		        d.attempts, d.next_attempt_at, d.last_response_code, d.last_response_body,
		        d.last_error, d.delivered_at, d.created_at
		 FROM webhook_deliveries d
		 JOIN domain_events e ON e.domain_events_id = d.domain_events_id
		 WHERE d.webhook_subscriptions_id = $1
		 ORDER BY d.webhook_deliveries_id DESC
		 LIMIT 100",
	)
	.bind(subscription_id)
	.fetch_all(pool)
	.await
}
