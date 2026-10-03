// src/services/rate_service.rs
//
// Domain service sitting between the HTTP handlers / scheduler and the
// repositories. Owns the logic that used to be duplicated (or stubbed with
// zeros) across `src/v1/ve/bcv/mod.rs` and `src/scheduler/job.rs`:
//
//   * Comparing the latest stored rate against the previous one to fill the
//     `previous_rate` / `amount_difference` / `percent_difference` / `status`
//     fields of the public `RateResponse`.
//   * Picking the cache TTL from the rate's `valid_until` (spec 05-cache:
//     `valid_until - now()` with a 30 s floor).
//   * Persisting `RawRate`s produced by a provider, stamping each row with
//     the validity window computed by the declarative engine
//     (`src/providers/validity.rs`, spec 13-domain-rules).
//
// Pure functions (`compute_change`, `cache_ttl`) are unit-tested here; the
// DB-backed functions are covered by the `#[sqlx::test]` suite in
// `src/services/integration_tests.rs`.

use std::collections::HashMap;
use std::time::Duration;

use chrono::{DateTime, Utc};
use rust_decimal::Decimal;
use serde_json::Value as JsonValue;
use sqlx::PgPool;
use tracing::{debug, warn};

use crate::models::RateResponse;
use crate::providers::validity::{StaticHolidays, ValidityRule};
use crate::providers::{RawRate, ValidityWindow};
use crate::repository::rates_repo::{self, RateRow};
use crate::repository::{currencies_repo, holidays_repo, providers_repo};

/// Lower bound for any cache TTL — spec 05-cache. Prevents a rate that is
/// about to expire from being cached for a few milliseconds and stampeding
/// the DB right after.
pub const MIN_CACHE_TTL: Duration = Duration::from_secs(30);

/// Upper bound for any cache TTL. A rate valid for days (BCV over a weekend)
/// would otherwise sit in cache for days, hiding admin corrections and fresh
/// scheduler writes that did not go through cache invalidation.
pub const MAX_CACHE_TTL: Duration = Duration::from_secs(3600);

/// TTL used when the rate has no declared expiry (`valid_until IS NULL`,
/// "valid until the next publication").
pub const DEFAULT_CACHE_TTL: Duration = Duration::from_secs(300);

/// Decimal places kept on `percent_difference`. Matches the precision shown
/// in spec 04-rest-api (`"percent": "0.6688"`).
const PERCENT_DECIMALS: u32 = 4;

/// Cache key holding the full current payload of a provider (every quote
/// currency). Shared by the HTTP handlers (read + write) and the scheduler
/// (invalidation after a successful fetch).
pub fn cache_key_all(provider_code: &str) -> String {
	format!("rate:{provider_code}:all:current")
}



// =====================================================================
// Change computation
// =====================================================================

/// Movement of the latest rate against the previous one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Direction {
	Up,
	Down,
	Same,
	Unknown,
}

impl Direction {
	/// Legacy single-character wire form used by `RateResponse.status`:
	/// `>` up, `<` down, `=` same, `?` unknown.
	pub fn as_symbol(&self) -> &'static str {
		match self {
			Self::Up => ">",
			Self::Down => "<",
			Self::Same => "=",
			Self::Unknown => "?",
		}
	}
}

/// Difference between the current rate and the previous publication. Every
/// field except `direction` is `None` when there is no previous rate.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RateChange {
	pub previous_rate:      Option<Decimal>,
	pub amount_difference:  Option<Decimal>,
	pub percent_difference: Option<Decimal>,
	pub direction:          Direction,
}

/// Compare `current` against `previous`. `percent_difference` is expressed in
/// percent (`1.5` means +1.5 %) and is `None` when `previous` is zero, since
/// a relative change against zero is undefined.
pub fn compute_change(current: Decimal, previous: Option<Decimal>) -> RateChange {
	let Some(previous) = previous else {
		return RateChange {
			previous_rate:      None,
			amount_difference:  None,
			percent_difference: None,
			direction:          Direction::Unknown,
		};
	};

	let amount = current - previous;
	let percent = if previous.is_zero() {
		None
	} else {
		(amount * Decimal::ONE_HUNDRED)
			.checked_div(previous)
			.map(|value| value.round_dp(PERCENT_DECIMALS))
	};
	let direction = match current.cmp(&previous) {
		std::cmp::Ordering::Greater => Direction::Up,
		std::cmp::Ordering::Less => Direction::Down,
		std::cmp::Ordering::Equal => Direction::Same,
	};

	RateChange {
		previous_rate:      Some(previous),
		amount_difference:  Some(amount),
		percent_difference: percent,
		direction,
	}
}

/// Cache TTL for a rate expiring at `valid_until`, clamped to
/// [`MIN_CACHE_TTL`, `MAX_CACHE_TTL`]. Open-ended rates get
/// [`DEFAULT_CACHE_TTL`].
pub fn cache_ttl(valid_until: Option<DateTime<Utc>>, now: DateTime<Utc>) -> Duration {
	let Some(valid_until) = valid_until else {
		return DEFAULT_CACHE_TTL;
	};
	let remaining = (valid_until - now).to_std().unwrap_or(Duration::ZERO);
	remaining.clamp(MIN_CACHE_TTL, MAX_CACHE_TTL)
}



// =====================================================================
// Read path
// =====================================================================

/// Latest stored rate for a `(provider, quote currency)` pair, together with
/// its change against the previous publication.
#[derive(Debug, Clone)]
pub struct CurrentRate {
	pub latest: RateRow,
	pub change: RateChange,
}

impl CurrentRate {
	/// Map onto the public DTO. `source` / `base_currency` / `currency` are
	/// passed in because `RateRow` only carries foreign keys.
	pub fn to_response(&self, source: &str, base_currency: &str, currency: &str) -> RateResponse {
		let mut response = RateResponse::default()
			.set_source(source)
			.set_base_currency(base_currency)
			.set_currency(currency)
			.set_timestamp(self.latest.published_at.to_rfc3339())
			.set_rate(self.latest.rate)
			.set_status(self.change.direction.as_symbol());

		if let Some(inverted_rate) = self.latest.inverted_rate {
			response = response.set_inverted_rate(inverted_rate);
		}
		if let Some(previous_rate) = self.change.previous_rate {
			response = response.set_previous_rate(previous_rate);
		}
		if let Some(amount_difference) = self.change.amount_difference {
			response = response.set_amount_difference(amount_difference);
		}
		if let Some(percent_difference) = self.change.percent_difference {
			response = response.set_percent_difference(percent_difference);
		}
		response
	}

	/// Cache TTL for this rate — see [`cache_ttl`].
	pub fn cache_ttl(&self, now: DateTime<Utc>) -> Duration {
		cache_ttl(self.latest.valid_until, now)
	}
}

/// Load the latest active rate plus the previous one and compute the change.
/// Returns `None` when the pair has no stored rate yet.
pub async fn current_rate(
	pool:          &PgPool,
	providers_id:  i64,
	currencies_id: i64,
) -> Result<Option<CurrentRate>, sqlx::Error> {
	let Some(latest) = rates_repo::latest_rate(pool, providers_id, currencies_id).await? else {
		return Ok(None);
	};
	let previous = rates_repo::previous_rate(pool, providers_id, currencies_id).await?;
	let change = compute_change(latest.rate, previous.map(|row| row.rate));

	Ok(Some(CurrentRate { latest, change }))
}



// =====================================================================
// Write path
// =====================================================================

/// How [`persist_rates`] treats a row that already exists for the same
/// `(provider, currency, published_at)`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WriteMode {
	/// Keep the stored row (`ON CONFLICT DO NOTHING`). Live fetches: the
	/// first observation of a publication wins.
	InsertOnly,
	/// Overwrite when the `source_hash` differs. Bulk imports: lets an admin
	/// correct history by re-importing a fixed file.
	Upsert,
}

/// Persist every `RawRate` returned by a provider. Idempotent via
/// `rates_repo::insert_rate`'s `ON CONFLICT DO NOTHING`, so re-runs and
/// concurrent replicas are harmless. See [`persist_rates`].
pub async fn persist_raw_rates(
	pool:         &PgPool,
	providers_id: i64,
	rates:        &[RawRate],
) -> Result<u32, sqlx::Error> {
	persist_rates(pool, providers_id, rates, WriteMode::InsertOnly).await
}

/// Persist `rates` for a provider.
///
/// Each row gets the validity window computed from the provider's
/// `validity_rule` (falling back to `immediate` when the rule is missing or
/// malformed). Currencies not seeded in the catalog are skipped with a
/// warning so one bad row never blocks the batch.
///
/// Returns the number of rows that were inserted (or, in
/// [`WriteMode::Upsert`], updated).
pub async fn persist_rates(
	pool:         &PgPool,
	providers_id: i64,
	rates:        &[RawRate],
	mode:         WriteMode,
) -> Result<u32, sqlx::Error> {
	let Some(base_currencies_id) =
		providers_repo::find_base_currencies_id_by_id(pool, providers_id).await?
	else {
		warn!(providers_id, "Provider row not found — skipping persist.");
		return Ok(0);
	};

	let validity = load_validity(pool, providers_id).await;
	let mut currency_ids: HashMap<String, Option<i64>> = HashMap::new();

	let mut inserted: u32 = 0;
	for raw in rates {
		let currencies_id = match currency_ids.get(&raw.currency) {
			Some(cached) => *cached,
			None => {
				let resolved = currencies_repo::find_id_by_code(pool, &raw.currency).await?;
				currency_ids.insert(raw.currency.clone(), resolved);
				resolved
			}
		};
		let Some(currencies_id) = currencies_id else {
			warn!(
				providers_id,
				currency = raw.currency,
				"Quote currency not seeded in the catalog — skipping this rate."
			);
			continue;
		};

		let window = validity.window_for(raw.published_at);
		let mut insert = rates_repo::InsertRate::new(
				providers_id,
				currencies_id,
				base_currencies_id,
				raw.rate,
				raw.published_at,
			)
			.with_valid_window(window.valid_from, window.valid_until)
			.with_source_hash(raw.source_hash.clone());

		// Compute `1 / rate` when the provider did not. A zero rate keeps the
		// column NULL ("unknown") rather than failing the division.
		if let Some(inverted) = raw.inverted_rate.or_else(|| invert(raw.rate)) {
			insert = insert.with_inverted_rate(inverted);
		}
		if raw.raw != JsonValue::Null {
			insert = insert.with_raw(raw.raw.clone());
		}

		let written = match mode {
			WriteMode::InsertOnly => rates_repo::insert_rate(pool, insert).await,
			WriteMode::Upsert => rates_repo::upsert_rate(pool, insert).await,
		};
		match written {
			Ok(Some(_)) => inserted += 1,
			Ok(None) => debug!(
				providers_id,
				currency = raw.currency,
				"Rate already persisted (idempotent skip)."
			),
			Err(error) => warn!(
				providers_id,
				currency = raw.currency,
				%error,
				"Failed to insert rate — skipping this row."
			),
		}
	}

	Ok(inserted)
}

fn invert(rate: Decimal) -> Option<Decimal> {
	if rate.is_zero() {
		None
	} else {
		Decimal::ONE.checked_div(rate)
	}
}

/// Validity rule + holiday snapshot for one provider, loaded once per batch.
struct ProviderValidity {
	rule:     Option<ValidityRule>,
	holidays: StaticHolidays,
}

impl ProviderValidity {
	fn window_for(&self, published_at: DateTime<Utc>) -> ValidityWindow {
		match &self.rule {
			Some(rule) => rule.evaluate(published_at, &self.holidays),
			None => ValidityWindow::immediate(published_at),
		}
	}
}

/// Best-effort load of the validity inputs. Any DB error degrades to the
/// `immediate` rule — a missing window must never block persisting a rate.
async fn load_validity(pool: &PgPool, providers_id: i64) -> ProviderValidity {
	let context = match providers_repo::find_validity_context_by_id(pool, providers_id).await {
		Ok(Some(context)) => context,
		Ok(None) => {
			return ProviderValidity { rule: None, holidays: StaticHolidays::new() };
		}
		Err(error) => {
			warn!(providers_id, %error, "DB error reading `validity_rule` — using immediate validity.");
			return ProviderValidity { rule: None, holidays: StaticHolidays::new() };
		}
	};

	let rule = context.validity_rule.as_ref().and_then(ValidityRule::from_jsonb);
	let holidays = match holidays_repo::load_static_for_country(pool, &context.country_code).await {
		Ok(holidays) => holidays,
		Err(error) => {
			warn!(
				providers_id,
				country = context.country_code,
				%error,
				"DB error loading holidays — evaluating validity without them."
			);
			StaticHolidays::new()
		}
	};

	ProviderValidity { rule, holidays }
}



#[cfg(test)]
mod tests {
	use std::str::FromStr;

	use super::*;

	fn dec(value: &str) -> Decimal {
		Decimal::from_str(value).unwrap()
	}

	fn at(rfc3339: &str) -> DateTime<Utc> {
		DateTime::parse_from_rfc3339(rfc3339).unwrap().with_timezone(&Utc)
	}

	#[test]
	fn compute_change_without_previous_is_unknown() {
		let change = compute_change(dec("36.42"), None);
		assert_eq!(change.direction, Direction::Unknown);
		assert_eq!(change.direction.as_symbol(), "?");
		assert!(change.previous_rate.is_none());
		assert!(change.amount_difference.is_none());
		assert!(change.percent_difference.is_none());
	}

	#[test]
	fn compute_change_up_matches_spec_example() {
		// Spec 04-rest-api: 36.1830 → 36.4250 = +0.2420 / +0.6688 %.
		let change = compute_change(dec("36.4250"), Some(dec("36.1830")));
		assert_eq!(change.direction, Direction::Up);
		assert_eq!(change.direction.as_symbol(), ">");
		assert_eq!(change.previous_rate, Some(dec("36.1830")));
		assert_eq!(change.amount_difference, Some(dec("0.2420")));
		assert_eq!(change.percent_difference, Some(dec("0.6688")));
	}

	#[test]
	fn compute_change_down_is_negative() {
		let change = compute_change(dec("90"), Some(dec("100")));
		assert_eq!(change.direction, Direction::Down);
		assert_eq!(change.direction.as_symbol(), "<");
		assert_eq!(change.amount_difference, Some(dec("-10")));
		assert_eq!(change.percent_difference, Some(dec("-10")));
	}

	#[test]
	fn compute_change_same_is_zero() {
		let change = compute_change(dec("100.00"), Some(dec("100")));
		assert_eq!(change.direction, Direction::Same);
		assert_eq!(change.direction.as_symbol(), "=");
		assert!(change.amount_difference.unwrap().is_zero());
		assert!(change.percent_difference.unwrap().is_zero());
	}

	#[test]
	fn compute_change_against_zero_has_no_percent() {
		let change = compute_change(dec("5"), Some(Decimal::ZERO));
		assert_eq!(change.direction, Direction::Up);
		assert_eq!(change.amount_difference, Some(dec("5")));
		assert!(change.percent_difference.is_none());
	}

	#[test]
	fn cache_ttl_defaults_when_open_ended() {
		assert_eq!(cache_ttl(None, Utc::now()), DEFAULT_CACHE_TTL);
	}

	#[test]
	fn cache_ttl_uses_remaining_validity() {
		let now = at("2026-05-02T12:00:00Z");
		let valid_until = at("2026-05-02T12:10:00Z");
		assert_eq!(cache_ttl(Some(valid_until), now), Duration::from_secs(600));
	}

	#[test]
	fn cache_ttl_has_floor_for_expiring_or_expired_rates() {
		let now = at("2026-05-02T12:00:00Z");
		assert_eq!(cache_ttl(Some(at("2026-05-02T12:00:05Z")), now), MIN_CACHE_TTL);
		assert_eq!(cache_ttl(Some(at("2026-05-01T12:00:00Z")), now), MIN_CACHE_TTL);
	}

	#[test]
	fn cache_ttl_has_ceiling_for_long_windows() {
		let now = at("2026-05-02T12:00:00Z");
		assert_eq!(cache_ttl(Some(at("2026-05-05T08:00:00Z")), now), MAX_CACHE_TTL);
	}

	#[test]
	fn cache_key_all_is_namespaced_by_provider() {
		assert_eq!(cache_key_all("ve_bcv"), "rate:ve_bcv:all:current");
	}
}
