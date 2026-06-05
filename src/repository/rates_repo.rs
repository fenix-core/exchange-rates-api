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
use sqlx::{FromRow, PgPool};
use uuid::Uuid;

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
/// Audit-only columns (`raw`, `contributing_sources`, `source_hash`) are
/// intentionally omitted — add them here if a consumer needs them.
#[derive(Debug, Clone, FromRow)]
pub struct RateRow {
	pub rates_id:           i64,
	pub uuid:               Uuid,
	pub providers_id:       i64,
	pub currencies_id:      i64,
	pub base_currencies_id: i64,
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
const RATE_COLUMNS: &str = "rates_id, uuid, providers_id, currencies_id, base_currencies_id, \
                            rate, inverted_rate, \
                            published_at, valid_from, valid_until, fetched_at, \
                            is_active, status, created_at, updated_at";

/// Persist a freshly-observed rate. The `(providers_id, currencies_id,
/// published_at)` triple is unique — calling this twice with the same triple
/// is a no-op. Returns `Some(rates_id)` on insert, `None` when the row already
/// existed (idempotent — safe for scheduler retries mid-failure).
pub async fn insert_rate(
	pool:  &PgPool,
	input: InsertRate,
) -> Result<Option<i64>, sqlx::Error> {
	let row: Option<(i64,)> = sqlx::query_as(
		"INSERT INTO rates (
		     providers_id, currencies_id, base_currencies_id,
		     rate, inverted_rate,
		     published_at, valid_from, valid_until,
		     source_hash, raw, contributing_sources
		 )
		 VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11)
		 ON CONFLICT (providers_id, currencies_id, published_at) DO NOTHING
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
	.fetch_optional(pool)
	.await?;

	Ok(row.map(|(rates_id,)| rates_id))
}

/// Most recent active rate for `(provider, quote currency)`, ordered by
/// `published_at DESC`. Returns `None` when the provider has never published
/// a rate for that currency (or all are soft-disabled / non-active).
pub async fn latest_rate(
	pool:          &PgPool,
	providers_id:  i64,
	currencies_id: i64,
) -> Result<Option<RateRow>, sqlx::Error> {
	let query = format!(
		"SELECT {columns}
		 FROM rates
		 WHERE providers_id = $1
		   AND currencies_id = $2
		   AND is_active
		   AND status = 'active'
		 ORDER BY published_at DESC
		 LIMIT 1",
		columns = RATE_COLUMNS,
	);

	sqlx::query_as::<_, RateRow>(&query)
		.bind(providers_id)
		.bind(currencies_id)
		.fetch_optional(pool)
		.await
}

/// Second-to-most-recent active rate for `(provider, quote currency)`. Used by
/// the service layer to compute `previous_rate` / `percent_difference` /
/// `amount_difference` on the public REST response. Returns `None` when only
/// zero or one rate exists for that pair.
pub async fn previous_rate(
	pool:          &PgPool,
	providers_id:  i64,
	currencies_id: i64,
) -> Result<Option<RateRow>, sqlx::Error> {
	let query = format!(
		"SELECT {columns}
		 FROM rates
		 WHERE providers_id = $1
		   AND currencies_id = $2
		   AND is_active
		   AND status = 'active'
		 ORDER BY published_at DESC
		 OFFSET 1 LIMIT 1",
		columns = RATE_COLUMNS,
	);

	sqlx::query_as::<_, RateRow>(&query)
		.bind(providers_id)
		.bind(currencies_id)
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
		   AND ($3::TIMESTAMPTZ IS NULL OR published_at >= $3)
		   AND ($4::TIMESTAMPTZ IS NULL OR published_at <= $4)
		 ORDER BY published_at ASC",
		columns = RATE_COLUMNS,
	);

	sqlx::query_as::<_, RateRow>(&query)
		.bind(providers_id)
		.bind(currencies_id)
		.bind(from)
		.bind(to)
		.fetch_all(pool)
		.await
}

#[cfg(test)]
mod tests {
	use super::*;
	use rust_decimal::Decimal;
	use std::str::FromStr;

	// Pure unit tests that exercise the type plumbing without touching a DB.
	// Live-DB integration tests using `#[sqlx::test]` belong to the broader
	// "Integration tests with #[sqlx::test] covering scrape → persist → cache
	// → serve" task in `.ai/checklists/fase-1-free-functional-api.md`.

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
