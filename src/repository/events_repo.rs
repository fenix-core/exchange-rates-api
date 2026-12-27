// src/repository/events_repo.rs
//
// `domain_events` — transactional outbox (ADR 0013 stage 2). Writers call
// these with the same executor (transaction) used to store the rate, so a
// rate and its events commit or roll back together.

use serde_json::Value as JsonValue;
use chrono::{DateTime, Utc};
use sqlx::{AssertSqlSafe, PgExecutor, PgPool};
use uuid::Uuid;

use crate::notifications::{EVENT_FETCH_FAILED, EVENT_RATE_EFFECTIVE, EVENT_RATE_PUBLISHED};

/// Record `rate.published` (due now) and `rate.effective` (due at
/// `valid_from`, or now when already in force) for `rates_id` — **only if it
/// is the newest publication of its pair and side**. Back-filled history
/// (BCRA's 10-day window, gaps) produces no events. Idempotent per
/// `(rates_id, event_type)`. Returns how many events were recorded.
pub async fn record_rate_events<'e, E: PgExecutor<'e>>(executor: E, rates_id: i64) -> Result<u64, sqlx::Error> {
	sqlx::query(
		"INSERT INTO domain_events (event_type, providers_id, rates_id, payload, occurs_at)
		 SELECT et.event_type, r.providers_id, r.rates_id,
		        jsonb_build_object(
		            'provider',      p.code,
		            'country',       co.code::TEXT,
		            'currency',      c.code::TEXT,
		            'base_currency', b.code::TEXT,
		            'trade_side',    r.trade_side::TEXT,
		            'rate',          r.rate::TEXT,
		            'inverted_rate', r.inverted_rate::TEXT,
		            'published_at',  r.published_at,
		            'value_date',    ((r.valid_from AT TIME ZONE co.default_timezone)::date)::TEXT,
		            'valid_from',    r.valid_from,
		            'contributing_sources', r.contributing_sources
		        ),
		        CASE et.event_type WHEN $3 THEN GREATEST(r.valid_from, now()) ELSE now() END
		 FROM rates r
		 JOIN providers p   ON p.providers_id   = r.providers_id
		 JOIN countries co  ON co.countries_id  = p.countries_id
		 JOIN currencies c  ON c.currencies_id  = r.currencies_id
		 JOIN currencies b  ON b.currencies_id  = r.base_currencies_id
		 CROSS JOIN (VALUES ($2), ($3)) AS et(event_type)
		 WHERE r.rates_id = $1
		   AND NOT EXISTS (
		       SELECT 1 FROM rates newer
		       WHERE newer.providers_id  = r.providers_id
		         AND newer.currencies_id = r.currencies_id
		         AND newer.trade_side    = r.trade_side
		         AND newer.published_at  > r.published_at
		         AND newer.is_active
		   )
		 ON CONFLICT (rates_id, event_type) DO NOTHING",
	)
	.bind(rates_id)
	.bind(EVENT_RATE_PUBLISHED)
	.bind(EVENT_RATE_EFFECTIVE)
	.execute(executor)
	.await
	.map(|result| result.rows_affected())
}

/// `provider.fetch_failed` after the retry policy was exhausted.
pub async fn record_fetch_failed<'e, E: PgExecutor<'e>>(
	executor:     E,
	providers_id: i64,
	payload:      JsonValue,
) -> Result<(), sqlx::Error> {
	sqlx::query("INSERT INTO domain_events (event_type, providers_id, payload) VALUES ($1, $2, $3)")
		.bind(EVENT_FETCH_FAILED)
		.bind(providers_id)
		.bind(payload)
		.execute(executor)
		.await
		.map(|_| ())
}

/// A due event claimed by the dispatcher.
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct DueEvent {
	pub domain_events_id: i64,
	pub uuid:             Uuid,
	pub event_type:       String,
	pub providers_id:     Option<i64>,
	pub payload:          JsonValue,
}

/// Lock up to `limit` pending, due events (`FOR UPDATE SKIP LOCKED`: other
/// replicas skip them). Must run inside the dispatcher's transaction.
pub async fn claim_due<'e, E: PgExecutor<'e>>(executor: E, limit: i64) -> Result<Vec<DueEvent>, sqlx::Error> {
	sqlx::query_as::<_, DueEvent>(
		"SELECT domain_events_id, uuid, event_type, providers_id, payload
		 FROM domain_events
		 WHERE status = 'pending' AND is_active AND occurs_at <= now()
		 ORDER BY domain_events_id
		 LIMIT $1
		 FOR UPDATE SKIP LOCKED",
	)
	.bind(limit)
	.fetch_all(executor)
	.await
}

/// Mark `ids` dispatched; those in `streamable` also go to the live stream
/// (`GET /v1/events`) — their provider's policy routes them to `sse`.
pub async fn mark_dispatched<'e, E: PgExecutor<'e>>(executor: E, ids: &[i64], streamable: &[i64]) -> Result<(), sqlx::Error> {
	sqlx::query(
		"UPDATE domain_events
		 SET status = 'dispatched', dispatched_at = now(), streamable = (domain_events_id = ANY($2))
		 WHERE domain_events_id = ANY($1)",
	)
	.bind(ids)
	.bind(streamable)
	.execute(executor)
	.await
	.map(|_| ())
}

/// A dispatched event visible on the live stream.
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct StreamRow {
	pub domain_events_id: i64,
	pub uuid:             Uuid,
	pub event_type:       String,
	pub provider:         Option<String>,
	pub country:          Option<String>,
	pub payload:          JsonValue,
	pub occurs_at:        DateTime<Utc>,
	pub dispatched_at:    DateTime<Utc>,
}

const STREAM_COLUMNS: &str = "e.domain_events_id, e.uuid, e.event_type, p.code AS provider, co.code::TEXT AS country, \
	 e.payload, e.occurs_at, e.dispatched_at";

/// Streamable events dispatched at or after `since`, oldest first.
pub async fn stream_since(pool: &PgPool, since: DateTime<Utc>, limit: i64) -> Result<Vec<StreamRow>, sqlx::Error> {
	sqlx::query_as::<_, StreamRow>(AssertSqlSafe(format!(
		"SELECT {STREAM_COLUMNS}
		 FROM domain_events e
		 LEFT JOIN providers p ON p.providers_id = e.providers_id
		 LEFT JOIN countries co ON co.countries_id = p.countries_id
		 WHERE e.streamable AND e.is_active AND e.dispatched_at >= $1
		 ORDER BY e.dispatched_at, e.domain_events_id
		 LIMIT $2"
	)))
	.bind(since)
	.bind(limit)
	.fetch_all(pool)
	.await
}

/// Streamable events after the one with `uuid` (the client's
/// `Last-Event-ID`), never older than `not_before`. Unknown or expired
/// `uuid` → empty: the client simply resumes live.
pub async fn stream_after(
	pool:       &PgPool,
	uuid:       Uuid,
	not_before: DateTime<Utc>,
	limit:      i64,
) -> Result<Vec<StreamRow>, sqlx::Error> {
	sqlx::query_as::<_, StreamRow>(AssertSqlSafe(format!(
		"WITH last AS (
		     SELECT dispatched_at, domain_events_id FROM domain_events
		     WHERE uuid = $1 AND streamable AND dispatched_at >= $2
		 )
		 SELECT {STREAM_COLUMNS}
		 FROM domain_events e
		 JOIN last ON (e.dispatched_at, e.domain_events_id) > (last.dispatched_at, last.domain_events_id)
		 LEFT JOIN providers p ON p.providers_id = e.providers_id
		 LEFT JOIN countries co ON co.countries_id = p.countries_id
		 WHERE e.streamable AND e.is_active
		 ORDER BY e.dispatched_at, e.domain_events_id
		 LIMIT $3"
	)))
	.bind(uuid)
	.bind(not_before)
	.bind(limit)
	.fetch_all(pool)
	.await
}
