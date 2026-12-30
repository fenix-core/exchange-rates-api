// src/repository/providers_repo.rs
//
// Repository for the `providers` table. Currently exposes the bare minimum
// needed by the BCV handler refactor: resolve a public provider `code`
// (e.g. "ve_bcv") to the internal `providers_id` consumed by other repos.
//
// Canonical reads (`find_by_id`, `find_by_uuid`, `list_active`) per spec
// 03-orm "Repository pattern" land when the first consumer needs them.
//
// References:
//   * `.ai/specs/02-database.md` — providers schema (section 3).
//   * `.ai/specs/03-orm.md` — sqlx conventions, repository pattern.

use chrono::{DateTime, Utc};
use sqlx::PgPool;

/// Resolve a provider `code` (e.g. `"ve_bcv"`, `"ar_bcra"`) to its internal
/// `providers_id`. Only returns the row when both `is_active = true` and
/// `status = 'active'`. Returns `None` when no such provider is configured.
///
/// Typical usage: the HTTP handler receives a code from the URL path, calls
/// this to get the internal `i64`, then queries downstream tables
/// (`rates`, `rate_fetch_attempts`, …) that reference `providers_id` directly.
pub async fn find_id_by_code(
	pool: &PgPool,
	code: &str,
) -> Result<Option<i64>, sqlx::Error> {
	sqlx::query_scalar::<_, i64>(
		"SELECT providers_id
		 FROM providers
		 WHERE code = $1
		   AND is_active
		   AND status = 'active'
		 LIMIT 1",
	)
	.bind(code)
	.fetch_optional(pool)
	.await
}

/// Fetch the `retry_policy` JSONB column for a provider. Returns `None`
/// when the row does not exist OR when the column is SQL NULL — defensively
/// the schema has `NOT NULL DEFAULT '{…}'` so an `Ok(Some(_))` is expected
/// in production, but the caller still has to handle `None` to stay robust
/// to operator changes.
///
/// The shape parsed downstream by `scheduler::job::RetryPolicy::from_jsonb`:
/// `{"max_attempts": int, "base_delay_s": int, "max_delay_s": int,
///   "jitter": bool}`.
pub async fn find_retry_policy_by_id(
	pool:         &PgPool,
	providers_id: i64,
) -> Result<Option<serde_json::Value>, sqlx::Error> {
	sqlx::query_scalar::<_, Option<serde_json::Value>>(
		"SELECT retry_policy
		 FROM providers
		 WHERE providers_id = $1
		 LIMIT 1",
	)
	.bind(providers_id)
	.fetch_optional(pool)
	.await
	.map(Option::flatten)
}

/// Resolve the `base_currencies_id` (FK to `currencies`) for a provider —
/// the currency every fetched rate is quoted against (e.g. VES for BCV).
/// Returns `None` when the provider row does not exist.
pub async fn find_base_currencies_id_by_id(
	pool:         &PgPool,
	providers_id: i64,
) -> Result<Option<i64>, sqlx::Error> {
	sqlx::query_scalar::<_, i64>(
		"SELECT base_currencies_id
		 FROM providers
		 WHERE providers_id = $1
		 LIMIT 1",
	)
	.bind(providers_id)
	.fetch_optional(pool)
	.await
}

/// Inputs the validity engine needs to evaluate a provider's rates: the raw
/// `validity_rule` JSONB (SQL NULL → `None`) and the ISO 3166-1 alpha-2 code
/// of the provider's country, used to load its holiday calendar.
#[derive(Debug, Clone)]
pub struct ValidityContext {
	pub validity_rule:   Option<serde_json::Value>,
	pub calendar_policy: Option<serde_json::Value>,
	pub country_code:    String,
	/// IANA zone of the provider's country — default calendar timezone.
	pub timezone:        String,
}

/// Fetch the [`ValidityContext`] for a provider. Returns `None` when the
/// provider row does not exist.
pub async fn find_validity_context_by_id(
	pool:         &PgPool,
	providers_id: i64,
) -> Result<Option<ValidityContext>, sqlx::Error> {
	let row: Option<(Option<serde_json::Value>, Option<serde_json::Value>, String, String)> = sqlx::query_as(
		"SELECT p.validity_rule, p.calendar_policy, c.code::TEXT, c.default_timezone
		 FROM providers p
		 JOIN countries c ON c.countries_id = p.countries_id
		 WHERE p.providers_id = $1
		 LIMIT 1",
	)
	.bind(providers_id)
	.fetch_optional(pool)
	.await?;

	Ok(row.map(|(validity_rule, calendar_policy, country_code, timezone)| ValidityContext {
		validity_rule,
		calendar_policy,
		country_code,
		timezone,
	}))
}

/// A provider row the scheduler should register a cron job for.
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct ScheduledProvider {
	pub providers_id:  i64,
	pub code:          String,
	pub schedule_cron: String,
	/// IANA timezone of the provider's country (`countries.default_timezone`),
	/// used to interpret `schedule_cron`.
	pub timezone:      String,
}

/// Active providers with a non-empty `schedule_cron`, ordered by code.
pub async fn list_scheduled(pool: &PgPool) -> Result<Vec<ScheduledProvider>, sqlx::Error> {
	sqlx::query_as::<_, ScheduledProvider>(
		"SELECT p.providers_id, p.code, p.schedule_cron, c.default_timezone AS timezone
		 FROM providers p
		 JOIN countries c ON c.countries_id = p.countries_id
		 WHERE p.is_active
		   AND p.status = 'active'
		   AND p.schedule_cron IS NOT NULL
		   AND btrim(p.schedule_cron) <> ''
		 ORDER BY p.code",
	)
	.fetch_all(pool)
	.await
}

/// Public-facing facts about a provider, resolved from its `code`.
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct ProviderSummary {
	pub providers_id:  i64,
	pub code:          String,
	pub name:          String,
	/// ISO 3166-1 alpha-2, uppercase.
	pub country_code:  String,
	pub base_currency: String,
	/// IANA timezone of the provider's country.
	pub timezone:      String,
	pub base_url:      Option<String>,
	pub calendar_policy: Option<serde_json::Value>,
}

/// Active provider by `code`, joined with its country and base currency.
pub async fn find_summary_by_code(pool: &PgPool, code: &str) -> Result<Option<ProviderSummary>, sqlx::Error> {
	sqlx::query_as::<_, ProviderSummary>(
		"SELECT p.providers_id, p.code, p.name,
		        c.code::TEXT AS country_code,
		        b.code::TEXT AS base_currency,
		        c.default_timezone AS timezone,
		        p.base_url,
		        p.calendar_policy
		 FROM providers p
		 JOIN countries c  ON c.countries_id  = p.countries_id
		 JOIN currencies b ON b.currencies_id = p.base_currencies_id
		 WHERE p.code = $1
		   AND p.is_active
		   AND p.status = 'active'
		 LIMIT 1",
	)
	.bind(code)
	.fetch_optional(pool)
	.await
}

/// A provider pair that contributes to a country average.
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct AverageInput {
	pub providers_id:  i64,
	pub code:          String,
	/// The pair's own currency (USDT for Binance), not the averaged one.
	pub currencies_id: i64,
}

/// Pairs counting toward the average of `average_currencies_id` in the
/// country of the aggregator `aggregator_id`: active, non-aggregator
/// providers flagged `affects_average`, whose pair contributes to that
/// currency (`provider_currencies.average_currencies_id`, default itself).
pub async fn list_average_inputs(
	pool:                  &PgPool,
	aggregator_id:         i64,
	average_currencies_id: i64,
) -> Result<Vec<AverageInput>, sqlx::Error> {
	sqlx::query_as::<_, AverageInput>(
		"SELECT p.providers_id, p.code, pc.currencies_id
		 FROM providers p
		 JOIN provider_currencies pc ON pc.providers_id = p.providers_id
		 WHERE p.countries_id = (SELECT countries_id FROM providers WHERE providers_id = $1)
		   AND p.kind <> 'aggregator'
		   AND p.affects_average
		   AND p.is_active AND p.status = 'active'
		   AND pc.is_active AND pc.status = 'active'
		   AND COALESCE(pc.average_currencies_id, pc.currencies_id) = $2
		 ORDER BY p.code",
	)
	.bind(aggregator_id)
	.bind(average_currencies_id)
	.fetch_all(pool)
	.await
}

/// Currency each pair of a provider contributes to the average, keyed by
/// the pair's own code (`USDT` → `USD` for Binance; `USD` → `USD`).
pub async fn average_currency_map(
	pool:         &PgPool,
	providers_id: i64,
) -> Result<std::collections::HashMap<String, String>, sqlx::Error> {
	let rows: Vec<(String, String)> = sqlx::query_as(
		"SELECT c.code::TEXT, COALESCE(a.code, c.code)::TEXT
		 FROM provider_currencies pc
		 JOIN currencies c      ON c.currencies_id = pc.currencies_id
		 LEFT JOIN currencies a ON a.currencies_id = pc.average_currencies_id
		 WHERE pc.providers_id = $1 AND pc.is_active",
	)
	.bind(providers_id)
	.fetch_all(pool)
	.await?;
	Ok(rows.into_iter().collect())
}

/// Read / set `affects_average`. `None` / `false` when the provider does
/// not exist.
pub async fn affects_average(pool: &PgPool, code: &str) -> Result<Option<bool>, sqlx::Error> {
	sqlx::query_scalar("SELECT affects_average FROM providers WHERE code = $1 AND is_active")
		.bind(code)
		.fetch_optional(pool)
		.await
}

pub async fn set_affects_average(pool: &PgPool, code: &str, value: bool) -> Result<bool, sqlx::Error> {
	sqlx::query("UPDATE providers SET affects_average = $2 WHERE code = $1 AND is_active AND kind <> 'aggregator'")
		.bind(code)
		.bind(value)
		.execute(pool)
		.await
		.map(|result| result.rows_affected() > 0)
}

/// Whether the provider's invalid TLS certificates are accepted right now
/// (`accept_invalid_certs_until` still ahead).
pub async fn accepts_invalid_certs(pool: &PgPool, code: &str) -> Result<bool, sqlx::Error> {
	sqlx::query_scalar::<_, bool>("SELECT COALESCE(accept_invalid_certs_until > now(), false) FROM providers WHERE code = $1")
		.bind(code)
		.fetch_optional(pool)
		.await
		.map(|accepted| accepted.unwrap_or(false))
}

/// End of the exception in force. Outer `None`: no such provider; inner
/// `None`: certificates are validated (never set, removed or expired).
pub async fn invalid_certs_until(pool: &PgPool, code: &str) -> Result<Option<Option<DateTime<Utc>>>, sqlx::Error> {
	sqlx::query_scalar(
		"SELECT CASE WHEN accept_invalid_certs_until > now() THEN accept_invalid_certs_until END
		 FROM providers WHERE code = $1 AND is_active",
	)
	.bind(code)
	.fetch_optional(pool)
	.await
}

/// Set (or, with `None`, remove) the exception. `false`: no such provider.
pub async fn set_invalid_certs_until(
	pool:  &PgPool,
	code:  &str,
	until: Option<DateTime<Utc>>,
) -> Result<bool, sqlx::Error> {
	sqlx::query("UPDATE providers SET accept_invalid_certs_until = $2 WHERE code = $1 AND is_active")
		.bind(code)
		.bind(until)
		.execute(pool)
		.await
		.map(|result| result.rows_affected() > 0)
}
