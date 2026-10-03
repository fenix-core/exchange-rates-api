// src/v1/history.rs
//
// `GET /v1/{country}/{provider}/{currency}/history` — historical rates of
// one pair, read from the `rates` table (spec 04-rest-api).
//
// Query params (all optional, snake_case):
//   * `from` / `to` — `YYYY-MM-DD` (provider-local day, `to` inclusive) or
//     RFC 3339 instants. Applied independently: passing only one filters by
//     that bound alone.
//   * `granularity` — `raw` (default, every publication), `daily`,
//     `weekly`, `monthly` (last publication of each local period).
//   * `skip` / `limit` — offset pagination; `limit` defaults to 100, max
//     1000. The response echoes both plus `total` (spec 15 §7).
//
// An empty range is `200` with an empty `data` list, never `404`. `404` is
// reserved for an unknown provider or a currency the provider does not
// publish.

use std::collections::HashMap;

use axum::extract::{Path, Query, State};
use axum::http::header;
use axum::response::IntoResponse;
use axum::Json;
use chrono::{DateTime, Duration, NaiveDate, NaiveTime, TimeZone, Utc};
use chrono_tz::Tz;
use rust_decimal::Decimal;
use serde::Serialize;

use crate::app_state::AppState;
use crate::error::AppError;
use crate::repository::rates_repo::{self, Granularity, HistoryQuery, RateRow};
use crate::repository::{currencies_repo, providers_repo};

const DEFAULT_LIMIT: i64 = 100;
const MAX_LIMIT: i64 = 1000;

#[derive(Debug, Serialize)]
pub struct HistoryItem {
	pub published_at:  DateTime<Utc>,
	pub valid_from:    DateTime<Utc>,
	pub valid_until:   Option<DateTime<Utc>>,
	#[serde(with = "rust_decimal::serde::str")]
	pub rate:          Decimal,
	#[serde(with = "rust_decimal::serde::str_option")]
	pub inverted_rate: Option<Decimal>,
}

impl From<RateRow> for HistoryItem {
	fn from(row: RateRow) -> Self {
		Self {
			published_at:  row.published_at,
			valid_from:    row.valid_from,
			valid_until:   row.valid_until,
			rate:          row.rate,
			inverted_rate: row.inverted_rate,
		}
	}
}

#[derive(Debug, Serialize)]
pub struct HistoryMeta {
	pub provider:      String,
	pub country:       String,
	pub currency:      String,
	pub base_currency: String,
	pub granularity:   &'static str,
	pub from:          Option<DateTime<Utc>>,
	/// Exclusive upper bound actually applied.
	pub to:            Option<DateTime<Utc>>,
	pub total:         i64,
	pub skip:          i64,
	pub limit:         i64,
}

#[derive(Debug, Serialize)]
pub struct HistoryResponse {
	pub data: Vec<HistoryItem>,
	pub meta: HistoryMeta,
}

/// Map the public path segments to the internal provider `code`
/// (`/v1/ve/bcv` → `ve_bcv`).
pub fn provider_code(country: &str, provider: &str) -> String {
	format!("{}_{}", country.to_lowercase(), provider.to_lowercase())
}

pub async fn get_rate_history_handler(
	State(state): State<AppState>,
	Path((country, provider, currency)): Path<(String, String, String)>,
	// Raw map so malformed values become problem+json instead of axum's
	// plain-text rejection.
	Query(params): Query<HashMap<String, String>>,
) -> Result<impl IntoResponse, AppError> {
	let pool = state
		.pool
		.as_ref()
		.ok_or_else(|| AppError::Upstream("history requires persistence, which is not configured".to_string()))?;

	let code = provider_code(&country, &provider);
	let summary = providers_repo::find_summary_by_code(pool, &code)
		.await?
		.ok_or_else(|| AppError::NotFound(format!("provider `{country}/{provider}` not found")))?;

	let currency = currency.to_uppercase();
	let published = currencies_repo::list_codes_for_provider(pool, summary.providers_id).await?;
	if !published.contains(&currency) {
		return Err(AppError::NotFound(format!("currency `{currency}` not published by `{code}`")));
	}
	let currencies_id = currencies_repo::find_id_by_code(pool, &currency)
		.await?
		.ok_or_else(|| AppError::NotFound(format!("currency `{currency}` not found")))?;

	let timezone: Tz = summary.timezone.parse().unwrap_or(Tz::UTC);
	let filters = HistoryFilters::from_params(&params, timezone)?;

	let query = HistoryQuery {
		providers_id: summary.providers_id,
		currencies_id,
		from: filters.from,
		to_exclusive: filters.to_exclusive,
		granularity: filters.granularity,
		timezone: &summary.timezone,
		limit: filters.limit,
		offset: filters.skip,
	};
	let (rows, total) = rates_repo::history_page(pool, &query).await?;

	let response = HistoryResponse {
		data: rows.into_iter().map(HistoryItem::from).collect(),
		meta: HistoryMeta {
			provider:      summary.code,
			country:       summary.country_code,
			currency,
			base_currency: summary.base_currency,
			granularity:   filters.granularity.as_str(),
			from:          filters.from,
			to:            filters.to_exclusive,
			total,
			skip:          filters.skip,
			limit:         filters.limit,
		},
	};
	Ok(([(header::CACHE_CONTROL, "public, max-age=60")], Json(response)))
}



// =====================================================================
// Query parsing
// =====================================================================

#[derive(Debug, PartialEq, Eq)]
struct HistoryFilters {
	from:         Option<DateTime<Utc>>,
	to_exclusive: Option<DateTime<Utc>>,
	granularity:  Granularity,
	skip:         i64,
	limit:        i64,
}

impl HistoryFilters {
	fn from_params(params: &HashMap<String, String>, timezone: Tz) -> Result<Self, AppError> {
		let get = |name: &str| params.get(name).map(|value| value.trim()).filter(|value| !value.is_empty());
		let invalid = |detail: String| AppError::bad_request("invalid-query", detail);

		let from = get("from")
			.map(|value| parse_bound(value, timezone, Bound::From).ok_or_else(|| invalid(format!("invalid `from`: `{value}`"))))
			.transpose()?;
		let to_exclusive = get("to")
			.map(|value| parse_bound(value, timezone, Bound::To).ok_or_else(|| invalid(format!("invalid `to`: `{value}`"))))
			.transpose()?;
		if let (Some(from), Some(to)) = (from, to_exclusive) {
			if from >= to {
				return Err(invalid("`from` must be before `to`".to_string()));
			}
		}

		let granularity = match get("granularity") {
			Some(value) => Granularity::parse(value)
				.ok_or_else(|| invalid(format!("invalid `granularity` `{value}` (raw, daily, weekly, monthly)")))?,
			None => Granularity::Raw,
		};

		let skip = match get("skip") {
			Some(value) => value
				.parse::<i64>()
				.ok()
				.filter(|skip| *skip >= 0)
				.ok_or_else(|| invalid(format!("invalid `skip` `{value}` (integer >= 0)")))?,
			None => 0,
		};
		let limit = match get("limit") {
			Some(value) => value
				.parse::<i64>()
				.ok()
				.filter(|limit| (1..=MAX_LIMIT).contains(limit))
				.ok_or_else(|| invalid(format!("invalid `limit` `{value}` (1..={MAX_LIMIT})")))?,
			None => DEFAULT_LIMIT,
		};

		Ok(Self { from, to_exclusive, granularity, skip, limit })
	}
}

#[derive(Clone, Copy)]
enum Bound {
	From,
	To,
}

/// Dates are provider-local days: `from=2026-05-01` starts at local
/// midnight, `to=2026-05-31` ends at the following local midnight
/// (exclusive). RFC 3339 instants are used as-is (`to` stays inclusive).
fn parse_bound(value: &str, timezone: Tz, bound: Bound) -> Option<DateTime<Utc>> {
	if let Ok(instant) = DateTime::parse_from_rfc3339(value) {
		let instant = instant.with_timezone(&Utc);
		return Some(match bound {
			Bound::From => instant,
			Bound::To => instant + Duration::microseconds(1),
		});
	}
	let date = NaiveDate::parse_from_str(value, "%Y-%m-%d").ok()?;
	let date = match bound {
		Bound::From => date,
		Bound::To => date.succ_opt()?,
	};
	timezone
		.from_local_datetime(&date.and_time(NaiveTime::MIN))
		.earliest()
		.map(|local| local.with_timezone(&Utc))
}



#[cfg(test)]
mod tests {
	use super::*;

	fn params(pairs: &[(&str, &str)]) -> HashMap<String, String> {
		pairs.iter().map(|(key, value)| (key.to_string(), value.to_string())).collect()
	}

	fn caracas() -> Tz {
		"America/Caracas".parse().unwrap()
	}

	#[test]
	fn defaults() {
		let filters = HistoryFilters::from_params(&params(&[]), caracas()).unwrap();
		assert_eq!(
			filters,
			HistoryFilters { from: None, to_exclusive: None, granularity: Granularity::Raw, skip: 0, limit: DEFAULT_LIMIT }
		);
	}

	#[test]
	fn date_bounds_are_local_days_and_independent() {
		let only_to = HistoryFilters::from_params(&params(&[("to", "2026-05-31")]), caracas()).unwrap();
		assert_eq!(only_to.from, None);
		assert_eq!(only_to.to_exclusive.unwrap().to_rfc3339(), "2026-06-01T04:00:00+00:00");

		let only_from = HistoryFilters::from_params(&params(&[("from", "2026-05-01")]), caracas()).unwrap();
		assert_eq!(only_from.from.unwrap().to_rfc3339(), "2026-05-01T04:00:00+00:00");
		assert_eq!(only_from.to_exclusive, None);
	}

	#[test]
	fn rfc3339_to_is_inclusive() {
		let filters = HistoryFilters::from_params(&params(&[("to", "2026-05-04T20:00:00Z")]), caracas()).unwrap();
		assert_eq!(filters.to_exclusive.unwrap().to_rfc3339(), "2026-05-04T20:00:00.000001+00:00");
	}

	#[test]
	fn rejects_invalid_values() {
		for pairs in [
			vec![("from", "yesterday")],
			vec![("from", "2026-05-02"), ("to", "2026-05-01")],
			vec![("granularity", "hourly")],
			vec![("skip", "-1")],
			vec![("limit", "0")],
			vec![("limit", "5000")],
		] {
			assert!(HistoryFilters::from_params(&params(&pairs), caracas()).is_err(), "{pairs:?}");
		}
	}

	#[test]
	fn provider_code_from_path() {
		assert_eq!(provider_code("VE", "BCV"), "ve_bcv");
	}
}
