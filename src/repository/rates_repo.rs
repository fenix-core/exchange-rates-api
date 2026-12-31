// src/repository/rates_repo.rs
//
// Repository for the `rates` table — historical exchange rate observations
// ingested by providers/scheduler and consumed by the public REST API.
//
// References:
//   * `.ai/specs/02-database.md` — rates schema (section 4).
//   * `.ai/specs/03-orm.md` — sqlx conventions, repository pattern.
//   * `migrations/20260513025710_rates_attempts_holidays.sql` — canonical DDL.
//
// Queries use the non-macro `sqlx::query_as` form so that `cargo build` does
// not require a live Postgres or a committed `.sqlx/` cache. Migrating to the
// compile-time-verified `query_as!` macro is a follow-up once the project
// commits to running `cargo sqlx prepare` in CI.

use chrono::{DateTime, Utc};
use rust_decimal::Decimal;
use serde_json::Value as JsonValue;
use sqlx::{AssertSqlSafe, FromRow, PgPool};
use uuid::Uuid;

use crate::providers::{source_hash_key, TradeSide};

/// Workflow state mirrored from the SQL `rates_status` ENUM. Independent of
/// `is_active` (the soft-disable flag) per ADR 0006.
///
/// `#[sqlx(rename_all = "snake_case")]` controls the SQL ↔ Rust enum mapping;
/// `#[serde(rename_all = "snake_case")]` controls the JSON wire format. They
/// are independent attributes — both are required to keep the SQL enum, the
/// REST response, and the in-process value aligned.
#[derive(sqlx::Type, Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[sqlx(type_name = "rates_status", rename_all = "snake_case")]
#[serde(rename_all = "snake_case")]
pub enum RatesStatus {
	Active,
	Superseded,
	Corrected,
	Invalid,
}

/// A row of `rates` as needed by the read path (latest / previous / history).
/// `raw` carries provider extras (Binance median / sample size) and
/// `contributing_sources` the inputs of aggregator rows; `source_hash` is
/// omitted (see [`latest_source_hashes`]).
#[derive(Debug, Clone, FromRow)]
pub struct RateRow {
	pub rates_id:           i64,
	pub uuid:               Uuid,
	pub providers_id:       i64,
	pub currencies_id:      i64,
	pub base_currencies_id: i64,
	pub trade_side:         TradeSide,
	pub rate:               Decimal,
	pub inverted_rate:      Option<Decimal>,
	pub published_at:       DateTime<Utc>,
	pub valid_from:         DateTime<Utc>,
	pub valid_until:        Option<DateTime<Utc>>,
	pub fetched_at:         DateTime<Utc>,
	pub is_active:          bool,
	pub status:             RatesStatus,
	pub created_at:         DateTime<Utc>,
	pub updated_at:         DateTime<Utc>,
	pub raw:                Option<JsonValue>,
	pub contributing_sources: Option<JsonValue>,
}

/// Payload for inserting a fresh rate observation.
///
/// The repository owns the table-side defaults (`uuid`, `fetched_at`,
/// `is_active`, `status`, `created_at`, `updated_at`) — callers do not pass
/// them. Use [`InsertRate::new`] for the minimum required fields and the
/// builder setters for the optional ones.
#[derive(Debug, Clone)]
pub struct InsertRate {
	pub providers_id:         i64,
	pub currencies_id:        i64,
	pub base_currencies_id:   i64,
	/// `Mid` unless the provider publishes both sides of a book.
	pub trade_side:           TradeSide,
	pub rate:                 Decimal,
	pub inverted_rate:        Option<Decimal>,
	pub published_at:         DateTime<Utc>,
	pub valid_from:           DateTime<Utc>,
	pub valid_until:          Option<DateTime<Utc>>,
	/// Stable hash of the source payload — lets the scheduler detect
	/// "no change" without re-persisting. Optional because some providers
	/// expose no stable identifier.
	pub source_hash:          Option<String>,
	/// Raw payload snapshot (HTML fragment, JSON, CSV row) for audit.
	pub raw:                  Option<JsonValue>,
	/// For aggregator providers (Dólar Today / Monitor Dolar VE), the list of
	/// underlying sources used to compute the rate. `None` for single-source
	/// providers like BCV. See spec 02-database `rates.contributing_sources`.
	pub contributing_sources: Option<JsonValue>,
}

impl InsertRate {
	/// Minimum-required constructor. `valid_from` defaults to `published_at`
	/// (immediate validity); override via [`Self::with_valid_window`] when the
	/// provider has a declarative `validity_rule`.
	pub fn new(
		providers_id:       i64,
		currencies_id:      i64,
		base_currencies_id: i64,
		rate:               Decimal,
		published_at:       DateTime<Utc>,
	) -> Self {
		Self {
			providers_id,
			currencies_id,
			base_currencies_id,
			trade_side:           TradeSide::Mid,
			rate,
			inverted_rate:        None,
			published_at,
			valid_from:           published_at,
			valid_until:          None,
			source_hash:          None,
			raw:                  None,
			contributing_sources: None,
		}
	}

	pub fn with_trade_side(mut self, trade_side: TradeSide) -> Self {
		self.trade_side = trade_side;
		self
	}

	pub fn with_inverted_rate(mut self, inverted_rate: Decimal) -> Self {
		self.inverted_rate = Some(inverted_rate);
		self
	}

	pub fn with_valid_window(
		mut self,
		valid_from:  DateTime<Utc>,
		valid_until: Option<DateTime<Utc>>,
	) -> Self {
		self.valid_from  = valid_from;
		self.valid_until = valid_until;
		self
	}

	pub fn with_source_hash(mut self, source_hash: impl Into<String>) -> Self {
		self.source_hash = Some(source_hash.into());
		self
	}

	pub fn with_raw(mut self, raw: JsonValue) -> Self {
		self.raw = Some(raw);
		self
	}

	pub fn with_contributing_sources(mut self, sources: JsonValue) -> Self {
		self.contributing_sources = Some(sources);
		self
	}
}

// Subset of `rates` columns returned by SELECT queries. Reused across the
// three read functions so the column list stays consistent (and any future
// addition lands in one place).
const RATE_COLUMNS: &str = "rates_id, uuid, providers_id, currencies_id, base_currencies_id, trade_side, \
                            rate, inverted_rate, \
                            published_at, valid_from, valid_until, fetched_at, \
                            is_active, status, created_at, updated_at, \
                            raw, contributing_sources";

/// Persist a freshly-observed rate. `(providers_id, currencies_id,
/// published_at, trade_side)` is unique — calling this twice with the same triple
/// is a no-op. Returns `Some(rates_id)` on insert, `None` when the row already
/// existed (idempotent — safe for scheduler retries mid-failure).
pub async fn insert_rate<'e, E: sqlx::PgExecutor<'e>>(
	executor: E,
	input:    InsertRate,
) -> Result<Option<i64>, sqlx::Error> {
	let row: Option<(i64,)> = sqlx::query_as(
		"INSERT INTO rates (
		     providers_id, currencies_id, base_currencies_id,
		     rate, inverted_rate,
		     published_at, valid_from, valid_until,
		     source_hash, raw, contributing_sources, trade_side
		 )
		 VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12)
		 ON CONFLICT (providers_id, currencies_id, published_at, trade_side) DO NOTHING
		 RETURNING rates_id",
	)
	.bind(input.providers_id)
	.bind(input.currencies_id)
	.bind(input.base_currencies_id)
	.bind(input.rate)
	.bind(input.inverted_rate)
	.bind(input.published_at)
	.bind(input.valid_from)
	.bind(input.valid_until)
	.bind(input.source_hash)
	.bind(input.raw)
	.bind(input.contributing_sources)
	.bind(input.trade_side)
	.fetch_optional(executor)
	.await?;

	Ok(row.map(|(rates_id,)| rates_id))
}

/// What storing one imported rate does, or would do, to `rates`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UpsertOutcome {
	New,
	/// Stored with another value, which is overwritten.
	Changed { old_rate: Decimal, new_rate: Decimal },
	/// Same value; only its metadata (`source_hash`, `raw`) differs.
	Refreshed,
	Unchanged,
}

impl UpsertOutcome {
	fn from_rates(old_rate: Option<Decimal>, new_rate: Decimal) -> Self {
		match old_rate {
			None => Self::New,
			Some(old_rate) if old_rate == new_rate => Self::Refreshed,
			Some(old_rate) => Self::Changed { old_rate, new_rate },
		}
	}
}

/// Insert-or-correct used by the bulk importer (spec 08 "ON CONFLICT
/// strategy"): an existing row for the same `(provider, currency,
/// published_at, trade_side)` is overwritten only when its `source_hash` differs, so
/// re-importing the same file is a no-op and a corrected file fixes
/// history. The replaced value is read with the row locked, in the same
/// transaction, so a concurrent update cannot falsify it. `RETURNING old`
/// would do it in one statement, but needs Postgres 18 and production runs 15.
pub async fn upsert_rate(
	pool:  &PgPool,
	input: InsertRate,
) -> Result<UpsertOutcome, sqlx::Error> {
	let mut transaction = pool.begin().await?;
	let old_rate: Option<Decimal> = sqlx::query_scalar(
		"SELECT rate FROM rates
		 WHERE providers_id = $1 AND currencies_id = $2 AND published_at = $3 AND trade_side = $4
		 FOR UPDATE",
	)
	.bind(input.providers_id)
	.bind(input.currencies_id)
	.bind(input.published_at)
	.bind(input.trade_side)
	.fetch_optional(&mut *transaction)
	.await?;

	let new_rate: Option<Decimal> = sqlx::query_scalar(
		"INSERT INTO rates (
		     providers_id, currencies_id, base_currencies_id,
		     rate, inverted_rate,
		     published_at, valid_from, valid_until,
		     source_hash, raw, contributing_sources, trade_side
		 )
		 VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12)
		 ON CONFLICT (providers_id, currencies_id, published_at, trade_side) DO UPDATE
		 SET rate          = EXCLUDED.rate,
		     inverted_rate = EXCLUDED.inverted_rate,
		     valid_from    = EXCLUDED.valid_from,
		     valid_until   = EXCLUDED.valid_until,
		     source_hash   = EXCLUDED.source_hash,
		     raw           = EXCLUDED.raw,
		     fetched_at    = now()
		 WHERE rates.source_hash IS DISTINCT FROM EXCLUDED.source_hash
		 RETURNING rate",
	)
	.bind(input.providers_id)
	.bind(input.currencies_id)
	.bind(input.base_currencies_id)
	.bind(input.rate)
	.bind(input.inverted_rate)
	.bind(input.published_at)
	.bind(input.valid_from)
	.bind(input.valid_until)
	.bind(input.source_hash)
	.bind(input.raw)
	.bind(input.contributing_sources)
	.bind(input.trade_side)
	.fetch_optional(&mut *transaction)
	.await?;
	transaction.commit().await?;

	Ok(new_rate.map_or(UpsertOutcome::Unchanged, |new_rate| UpsertOutcome::from_rates(old_rate, new_rate)))
}

/// What [`upsert_rate`] would do now, without writing. The new value is
/// rounded by the database, as it would be when stored.
pub async fn preview_upsert(pool: &PgPool, input: &InsertRate) -> Result<UpsertOutcome, sqlx::Error> {
	let row: Option<(Decimal, Decimal, bool)> = sqlx::query_as(
		"SELECT rate, $5::NUMERIC(28, 12), source_hash IS DISTINCT FROM $6
		 FROM rates
		 WHERE providers_id = $1 AND currencies_id = $2 AND published_at = $3 AND trade_side = $4",
	)
	.bind(input.providers_id)
	.bind(input.currencies_id)
	.bind(input.published_at)
	.bind(input.trade_side)
	.bind(input.rate)
	.bind(&input.source_hash)
	.fetch_optional(pool)
	.await?;

	Ok(match row {
		None => UpsertOutcome::New,
		Some((_, _, false)) => UpsertOutcome::Unchanged,
		Some((old, new, true)) => UpsertOutcome::from_rates(Some(old), new),
	})
}

/// Most recent active rate for `(provider, quote currency)`, ordered by
/// `published_at DESC`. Returns `None` when the provider has never published
/// a rate for that currency (or all are soft-disabled / non-active).
pub async fn latest_rate(
	pool:          &PgPool,
	providers_id:  i64,
	currencies_id: i64,
	trade_side:    TradeSide,
) -> Result<Option<RateRow>, sqlx::Error> {
	let query = format!(
		"SELECT {columns}
		 FROM rates
		 WHERE providers_id = $1
		   AND currencies_id = $2
		   AND trade_side = $3
		   AND is_active
		   AND status = 'active'
		 ORDER BY published_at DESC
		 LIMIT 1",
		columns = RATE_COLUMNS,
	);

	sqlx::query_as::<_, RateRow>(AssertSqlSafe(query))
		.bind(providers_id)
		.bind(currencies_id)
		.bind(trade_side)
		.fetch_optional(pool)
		.await
}

/// Active rates for `(provider, quote currency)` whose `published_at` falls in
/// `[from, to]` (inclusive on both ends), ordered chronologically. Each bound
/// is optional — pass `None` to leave that side open.
pub async fn history_range(
	pool:          &PgPool,
	providers_id:  i64,
	currencies_id: i64,
	trade_side:    TradeSide,
	from:          Option<DateTime<Utc>>,
	to:            Option<DateTime<Utc>>,
) -> Result<Vec<RateRow>, sqlx::Error> {
	// `$3::TIMESTAMPTZ IS NULL OR …` lets a single bound be left open without
	// branching the SQL. The explicit cast disambiguates the type for the
	// planner since `$3 IS NULL` alone is ambiguous.
	let query = format!(
		"SELECT {columns}
		 FROM rates
		 WHERE providers_id = $1
		   AND currencies_id = $2
		   AND is_active
		   AND status = 'active'
		   AND trade_side = $5
		   AND ($3::TIMESTAMPTZ IS NULL OR published_at >= $3)
		   AND ($4::TIMESTAMPTZ IS NULL OR published_at <= $4)
		 ORDER BY published_at ASC",
		columns = RATE_COLUMNS,
	);

	sqlx::query_as::<_, RateRow>(AssertSqlSafe(query))
		.bind(providers_id)
		.bind(currencies_id)
		.bind(from)
		.bind(to)
		.bind(trade_side)
		.fetch_all(pool)
		.await
}

/// Rate in force at `at`: the newest row whose `valid_from <= at`. Rates
/// published ahead of time (BCV publishes Friday what applies Monday) are
/// not returned until they take effect — see [`next_after`].
pub async fn valid_at(
	pool:          &PgPool,
	providers_id:  i64,
	currencies_id: i64,
	trade_side:    TradeSide,
	at:            DateTime<Utc>,
) -> Result<Option<RateRow>, sqlx::Error> {
	select_one(
		pool,
		providers_id,
		currencies_id,
		trade_side,
		at,
		"valid_from <= $4 ORDER BY valid_from DESC, published_at DESC",
	)
	.await
}

/// The next published rate that is not in force yet at `at`: the earliest
/// row whose `valid_from > at`.
pub async fn next_after(
	pool:          &PgPool,
	providers_id:  i64,
	currencies_id: i64,
	trade_side:    TradeSide,
	at:            DateTime<Utc>,
) -> Result<Option<RateRow>, sqlx::Error> {
	select_one(
		pool,
		providers_id,
		currencies_id,
		trade_side,
		at,
		"valid_from > $4 ORDER BY valid_from ASC, published_at DESC",
	)
	.await
}

/// The rate that was in force right before `valid_from`: the newest row
/// with an earlier `valid_from`. Used for the previous-rate comparison.
pub async fn valid_before(
	pool:          &PgPool,
	providers_id:  i64,
	currencies_id: i64,
	trade_side:    TradeSide,
	valid_from:    DateTime<Utc>,
) -> Result<Option<RateRow>, sqlx::Error> {
	select_one(
		pool,
		providers_id,
		currencies_id,
		trade_side,
		valid_from,
		"valid_from < $4 ORDER BY valid_from DESC, published_at DESC",
	)
	.await
}

/// Shared body of the validity-window lookups. `condition_and_order` is a
/// static SQL fragment that uses `$4` as the instant.
async fn select_one(
	pool:                &PgPool,
	providers_id:        i64,
	currencies_id:       i64,
	trade_side:          TradeSide,
	instant:             DateTime<Utc>,
	condition_and_order: &'static str,
) -> Result<Option<RateRow>, sqlx::Error> {
	let query = format!(
		"SELECT {columns}
		 FROM rates
		 WHERE providers_id = $1
		   AND currencies_id = $2
		   AND trade_side = $3
		   AND is_active
		   AND status = 'active'
		   AND {condition_and_order}
		 LIMIT 1",
		columns = RATE_COLUMNS,
	);
	sqlx::query_as::<_, RateRow>(AssertSqlSafe(query))
		.bind(providers_id)
		.bind(currencies_id)
		.bind(trade_side)
		.bind(instant)
		.fetch_optional(pool)
		.await
}

/// Bucket size for [`history_page`]. `Raw` returns every publication;
/// the others keep the last publication of each local day / ISO week /
/// month.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Granularity {
	Raw,
	Daily,
	Weekly,
	Monthly,
}

impl Granularity {
	pub fn parse(value: &str) -> Option<Self> {
		match value.trim().to_ascii_lowercase().as_str() {
			"raw" => Some(Self::Raw),
			"daily" | "day" => Some(Self::Daily),
			"weekly" | "week" => Some(Self::Weekly),
			"monthly" | "month" => Some(Self::Monthly),
			_ => None,
		}
	}

	pub fn as_str(&self) -> &'static str {
		match self {
			Self::Raw => "raw",
			Self::Daily => "daily",
			Self::Weekly => "weekly",
			Self::Monthly => "monthly",
		}
	}

	/// `date_trunc` field. `microseconds` leaves every publication in its
	/// own bucket (they are unique per pair).
	fn date_trunc_field(&self) -> &'static str {
		match self {
			Self::Raw => "microseconds",
			Self::Daily => "day",
			Self::Weekly => "week",
			Self::Monthly => "month",
		}
	}
}

/// Filters for [`history_page`]. `from` is inclusive, `to_exclusive` is
/// exclusive; each bound is optional and applied independently.
#[derive(Debug, Clone)]
pub struct HistoryQuery<'a> {
	pub providers_id:  i64,
	pub currencies_id: i64,
	pub trade_side:    TradeSide,
	pub from:          Option<DateTime<Utc>>,
	pub to_exclusive:  Option<DateTime<Utc>>,
	pub granularity:   Granularity,
	/// IANA timezone that defines "day" / "week" / "month" boundaries.
	pub timezone:      &'a str,
	pub limit:         i64,
	pub offset:        i64,
}

/// One page of history in chronological order plus the total number of
/// rows (buckets) matching the filters.
pub async fn history_page(pool: &PgPool, query: &HistoryQuery<'_>) -> Result<(Vec<RateRow>, i64), sqlx::Error> {
	// `DISTINCT ON (bucket) … ORDER BY bucket, published_at DESC` keeps the
	// last publication per bucket.
	let picked = format!(
		"WITH filtered AS (
		     SELECT {columns},
		            date_trunc($5, published_at AT TIME ZONE $6) AS bucket
		     FROM rates
		     WHERE providers_id = $1
		       AND currencies_id = $2
		       AND trade_side = $7
		       AND is_active
		       AND status = 'active'
		       AND ($3::TIMESTAMPTZ IS NULL OR published_at >= $3)
		       AND ($4::TIMESTAMPTZ IS NULL OR published_at <  $4)
		 ),
		 picked AS (
		     SELECT DISTINCT ON (bucket) *
		     FROM filtered
		     ORDER BY bucket, published_at DESC
		 )",
		columns = RATE_COLUMNS,
	);

	let rows = sqlx::query_as::<_, RateRow>(AssertSqlSafe(format!(
		"{picked}
		 SELECT {columns} FROM picked
		 ORDER BY published_at ASC
		 LIMIT $8 OFFSET $9",
		columns = RATE_COLUMNS,
	)))
	.bind(query.providers_id)
	.bind(query.currencies_id)
	.bind(query.from)
	.bind(query.to_exclusive)
	.bind(query.granularity.date_trunc_field())
	.bind(query.timezone)
	.bind(query.trade_side)
	.bind(query.limit)
	.bind(query.offset)
	.fetch_all(pool)
	.await?;

	let total: i64 = sqlx::query_scalar(AssertSqlSafe(format!("{picked} SELECT COUNT(*) FROM picked")))
		.bind(query.providers_id)
		.bind(query.currencies_id)
		.bind(query.from)
		.bind(query.to_exclusive)
		.bind(query.granularity.date_trunc_field())
		.bind(query.timezone)
		.bind(query.trade_side)
		.fetch_one(pool)
		.await?;

	Ok((rows, total))
}

/// `source_hash` of the latest active rate per quote currency for a provider,
/// keyed by [`source_hash_key`] (currency, plus `:buy`/`:sell` for book
/// sides). Feeds `FetchContext::previous_hashes` so providers
/// can short-circuit with `ProviderError::NoChange`. Rows without a hash are
/// omitted.
pub async fn latest_source_hashes(
	pool:         &PgPool,
	providers_id: i64,
) -> Result<std::collections::HashMap<String, String>, sqlx::Error> {
	let rows: Vec<(String, TradeSide, String)> = sqlx::query_as(
		"SELECT DISTINCT ON (r.currencies_id, r.trade_side) c.code::TEXT, r.trade_side, r.source_hash
		 FROM rates r
		 JOIN currencies c ON c.currencies_id = r.currencies_id
		 WHERE r.providers_id = $1
		   AND r.is_active
		   AND r.status = 'active'
		   AND r.source_hash IS NOT NULL
		 ORDER BY r.currencies_id, r.trade_side, r.published_at DESC",
	)
	.bind(providers_id)
	.fetch_all(pool)
	.await?;

	Ok(rows
		.into_iter()
		.map(|(currency, side, hash)| (source_hash_key(&currency, side), hash))
		.collect())
}

#[cfg(test)]
mod tests {
	use super::*;
	use rust_decimal::Decimal;
	use std::str::FromStr;

	// Pure unit tests that exercise the type plumbing without touching a DB.
	// Live-DB integration tests using `#[sqlx::test]` belong to the broader
	// "Integration tests with #[sqlx::test] covering scrape → persist → cache
	// → serve" task in the Fase 1 checklist (exchange-rates-stack).

	fn sample_timestamp() -> DateTime<Utc> {
		DateTime::parse_from_rfc3339("2026-05-23T16:00:00Z")
			.unwrap()
			.with_timezone(&Utc)
	}

	#[test]
	fn rates_status_serializes_as_snake_case() {
		// JSON serialisation goes through serde, which respects the
		// `rename_all = "snake_case"` convention used by the SQL enum.
		let json = serde_json::to_string(&RatesStatus::Superseded).unwrap();
		assert_eq!(json, "\"superseded\"");
	}

	#[test]
	fn insert_rate_new_defaults_valid_from_to_published_at() {
		let published_at = sample_timestamp();
		let input = InsertRate::new(
			42,
			7,
			3,
			Decimal::from_str("520.91").unwrap(),
			published_at,
		);

		assert_eq!(input.valid_from, published_at);
		assert!(input.valid_until.is_none());
		assert!(input.inverted_rate.is_none());
		assert!(input.source_hash.is_none());
		assert!(input.raw.is_none());
		assert!(input.contributing_sources.is_none());
	}

	#[test]
	fn insert_rate_builders_compose() {
		let published_at = sample_timestamp();
		let valid_until  = published_at + chrono::Duration::hours(24);
		let input = InsertRate::new(
				42,
				7,
				3,
				Decimal::from_str("520.91").unwrap(),
				published_at,
			)
			.with_inverted_rate(Decimal::from_str("0.0019196").unwrap())
			.with_valid_window(published_at, Some(valid_until))
			.with_source_hash("abc123")
			.with_raw(serde_json::json!({ "html": "<td>520,91</td>" }));

		assert_eq!(input.inverted_rate, Some(Decimal::from_str("0.0019196").unwrap()));
		assert_eq!(input.valid_until,   Some(valid_until));
		assert_eq!(input.source_hash.as_deref(), Some("abc123"));
		assert!(input.raw.is_some());
	}
}
