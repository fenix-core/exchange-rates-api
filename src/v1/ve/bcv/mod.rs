// src/v1/ve/bcv/mod.rs
//
// BCV handler — serves the Banco Central de Venezuela rate endpoints with a
// cache → DB → scrape fallback chain.
//
// Read path:
//   1. Try the cache (`rate:ve_bcv:all:current`) — JSON of the full
//      `RatesListResponse`. Hit returns immediately.
//   2. Try the DB — resolve `ve_bcv` to `providers_id` and pull the current
//      rate per supported currency through `rate_service::current_rate`,
//      which also fills `previous_rate` / `amount_difference` /
//      `percent_difference` / `status`. Hit caches the assembled response
//      with a TTL derived from the rates' `valid_until` and returns.
//   3. Fall back to a live scrape, persist each rate (best-effort) through
//      `rate_service::persist_raw_rates`, then re-read from the DB so the
//      response carries the same change fields as step 2. Without a DB the
//      scraped payload is served as-is (`status = "?"`).

use std::collections::BTreeMap;
use std::time::Duration;

use axum::{extract::{Path, State}, Json};
use chrono::{DateTime, Utc};
use serde_json::Value as JsonValue;
use sqlx::PgPool;
use tracing::{debug, error, info, warn};

use crate::app_state::AppState;
use crate::cache::Cache;
use crate::error::AppError;
use crate::models::{RateResponse, RatesListResponse};
use crate::providers::{rate_source_hash, RawRate};
use crate::repository::{currencies_repo, providers_repo};
use crate::scrapers::ve::bcv_scraper;
use crate::services::rate_service;

/// Canonical provider code used to resolve the row in the `providers` table.
const PROVIDER_CODE: &str = "ve_bcv";

/// Currencies BCV publishes today (mirrors the scraper's `CURRENCY_IDS`).
/// The DB path reads the current rate for each of these in order.
const SUPPORTED_CURRENCIES: &[&str] = &["USD", "EUR", "CNY", "RUB", "TRY"];

/// Root handler for `/v1/ve/bcv` and `/v1/ve/bcv/` — returns every supported rate.
pub async fn get_bcv_rates_handler(
	State(state): State<AppState>,
) -> Result<Json<RatesListResponse>, AppError> {
	info!("Request received for /v1/ve/bcv");
	let response = load_bcv_rates(&state).await?;
	Ok(Json(response))
}

/// Generic handler for `/v1/ve/bcv/{currency}`. Supports usd, eur, cny, rub, try
/// (case-insensitive). Replaces the five per-currency handlers from the Actix
/// version.
pub async fn get_currency_rate_handler(
	State(state): State<AppState>,
	Path(currency): Path<String>,
) -> Result<Json<RateResponse>, AppError> {
	let currency_upper = currency.to_uppercase();
	info!("Request received for /v1/ve/bcv/{}", currency_upper);

	if !SUPPORTED_CURRENCIES.contains(&currency_upper.as_str()) {
		return Err(AppError::NotFound(format!(
			"currency `{currency_upper}` not supported by BCV; supported: {SUPPORTED_CURRENCIES:?}"
		)));
	}

	let mut response = load_bcv_rates(&state).await?;
	response
		.rates
		.remove(&currency_upper)
		.map(Json)
		.ok_or_else(|| {
			error!("{currency_upper} rate not found after BCV resolution.");
			AppError::NotFound(format!("{currency_upper} rate not found in BCV response"))
		})
}



// =====================================================================
// Fallback chain — cache → DB → scrape
// =====================================================================

/// Resolve the current BCV rates list following the cache → DB → scrape
/// chain. Returns the assembled `RatesListResponse`; the caller filters down
/// to a single currency if needed.
async fn load_bcv_rates(state: &AppState) -> Result<RatesListResponse, AppError> {
	let cache_key = rate_service::cache_key_all(PROVIDER_CODE);

	// 1. Cache lookup.
	if let Some(cached) = try_cache_read(&state.cache, &cache_key).await {
		debug!("BCV rates served from cache.");
		return Ok(cached);
	}

	// 2. DB lookup. Skipped when there is no pool configured or the catalog
	//    rows have not been seeded yet — in either case we fall through to
	//    the live scrape.
	if let Some(pool) = state.pool.as_ref() {
		match try_db_read(pool).await {
			Some((response, ttl)) => {
				debug!("BCV rates served from DB.");
				cache_write(&state.cache, &cache_key, &response, ttl).await;
				return Ok(response);
			}
			None => debug!("BCV rates not available from DB; falling back to scrape."),
		}
	} else {
		debug!("No DB pool configured; falling back to scrape.");
	}

	// 3. Live scrape — last resort, always attempts a network call.
	let rates = bcv_scraper::fetch_bcv_rates().await.map_err(|raw| {
		error!("Failed to fetch BCV rates: {}", raw);
		AppError::Upstream(raw)
	})?;

	let scraped = RatesListResponse {
		source:        bcv_scraper::SOURCE.to_string(),
		base_url:      bcv_scraper::BASE_URL.to_string(),
		timestamp:     Utc::now().to_rfc3339(),
		base_currency: bcv_scraper::BASE_CURRENCY.to_string(),
		rates,
	};

	// Best-effort persistence. A failure does not block the response — the
	// user already has fresh data. On success, re-read so the response
	// carries the previous-rate comparison computed by the service.
	if let Some(pool) = state.pool.as_ref() {
		match persist_scraped_rates(pool, &scraped).await {
			Ok(()) => {
				if let Some((response, ttl)) = try_db_read(pool).await {
					cache_write(&state.cache, &cache_key, &response, ttl).await;
					return Ok(response);
				}
			}
			Err(error) => warn!("Failed to persist scraped BCV rates: {}", error),
		}
	}

	cache_write(&state.cache, &cache_key, &scraped, rate_service::DEFAULT_CACHE_TTL).await;
	Ok(scraped)
}

/// Cache lookup. Returns `None` on miss, on a deserialisation error, or when
/// the backend itself errors out — every failure is recoverable via the next
/// step of the chain, so they are logged and swallowed here.
async fn try_cache_read(cache: &Cache, cache_key: &str) -> Option<RatesListResponse> {
	match cache.get(cache_key).await {
		Ok(Some(payload)) => match serde_json::from_str::<RatesListResponse>(&payload) {
			Ok(response) => Some(response),
			Err(error) => {
				warn!(
					"Cache hit for `{}` but JSON failed to parse ({}); ignoring.",
					cache_key, error
				);
				None
			}
		},
		Ok(None) => None,
		Err(error) => {
			warn!("Cache GET failed for `{}`: {}", cache_key, error);
			None
		}
	}
}

/// Write the assembled response back to the cache. Failures are logged and
/// swallowed — the cache is an optimisation, never a dependency.
async fn cache_write(cache: &Cache, cache_key: &str, response: &RatesListResponse, ttl: Duration) {
	let payload = match serde_json::to_string(response) {
		Ok(payload) => payload,
		Err(error) => {
			warn!("Failed to encode BCV rates for cache: {}", error);
			return;
		}
	};
	if let Err(error) = cache.set_ex(cache_key, &payload, ttl).await {
		warn!("Failed to cache BCV rates under `{}`: {}", cache_key, error);
	}
}

/// DB lookup. Returns the response plus its cache TTL only when the provider
/// exists in the catalog AND every supported currency has an active rate.
/// Partial coverage is treated as a miss to avoid shipping an incomplete
/// payload to consumers.
///
/// The TTL is the shortest one across currencies so the cached payload never
/// outlives any of the rates it contains.
async fn try_db_read(pool: &PgPool) -> Option<(RatesListResponse, Duration)> {
	let providers_id = match providers_repo::find_id_by_code(pool, PROVIDER_CODE).await {
		Ok(Some(id)) => id,
		Ok(None) => {
			debug!("Provider `{}` not seeded yet; DB read skipped.", PROVIDER_CODE);
			return None;
		}
		Err(error) => {
			warn!("DB error resolving provider `{}`: {}", PROVIDER_CODE, error);
			return None;
		}
	};

	let now = Utc::now();
	let mut rates: BTreeMap<String, RateResponse> = BTreeMap::new();
	let mut latest_timestamp: Option<DateTime<Utc>> = None;
	let mut ttl = rate_service::MAX_CACHE_TTL;

	for &currency_code in SUPPORTED_CURRENCIES {
		let currencies_id = match currencies_repo::find_id_by_code(pool, currency_code).await {
			Ok(Some(id)) => id,
			Ok(None) => {
				debug!("Currency `{}` not seeded; DB read aborted.", currency_code);
				return None;
			}
			Err(error) => {
				warn!("DB error resolving currency `{}`: {}", currency_code, error);
				return None;
			}
		};

		let current = match rate_service::current_rate(pool, providers_id, currencies_id).await {
			Ok(Some(current)) => current,
			Ok(None) => {
				debug!(
					"No active rate stored for `{}`/`{}`; DB read aborted.",
					PROVIDER_CODE, currency_code
				);
				return None;
			}
			Err(error) => {
				warn!(
					"DB error reading current rate for `{}`/`{}`: {}",
					PROVIDER_CODE, currency_code, error
				);
				return None;
			}
		};

		let published_at = current.latest.published_at;
		latest_timestamp = Some(latest_timestamp.map_or(published_at, |prev| prev.max(published_at)));
		ttl = ttl.min(current.cache_ttl(now));

		let response = current.to_response(
			bcv_scraper::SOURCE,
			bcv_scraper::BASE_CURRENCY,
			currency_code,
		);
		rates.insert(currency_code.to_string(), response);
	}

	let timestamp = latest_timestamp.unwrap_or(now).to_rfc3339();

	let response = RatesListResponse {
		source:        bcv_scraper::SOURCE.to_string(),
		base_url:      bcv_scraper::BASE_URL.to_string(),
		timestamp,
		base_currency: bcv_scraper::BASE_CURRENCY.to_string(),
		rates,
	};
	Some((response, ttl))
}

/// Persist every freshly-scraped rate through the shared service write path
/// (idempotent, validity window computed from the provider's rule).
///
/// Failures bubble up as a `String` for the caller to log; they MUST NOT
/// block returning the response to the user — fresh data already exists in
/// memory at this point.
async fn persist_scraped_rates(
	pool: &PgPool,
	response: &RatesListResponse,
) -> Result<(), String> {
	let providers_id = providers_repo::find_id_by_code(pool, PROVIDER_CODE)
		.await
		.map_err(|error| format!("provider lookup failed: {}", error))?
		.ok_or_else(|| format!("provider `{}` not seeded — skipping persist.", PROVIDER_CODE))?;

	let raw_rates: Vec<RawRate> = response
		.rates
		.iter()
		.filter_map(|(currency_code, rate_response)| to_raw_rate(currency_code, rate_response))
		.collect();

	rate_service::persist_raw_rates(pool, providers_id, &raw_rates)
		.await
		.map(|_| ())
		.map_err(|error| format!("persist failed: {}", error))
}

/// Convert a scraped DTO into the provider-domain `RawRate`. Returns `None`
/// (with a warning) when the scrape produced a row without a value.
fn to_raw_rate(currency_code: &str, rate_response: &RateResponse) -> Option<RawRate> {
	let Some(rate) = rate_response.rate else {
		warn!("Scraped rate for `{}` had no value — skipping insert.", currency_code);
		return None;
	};

	let published_at = rate_response
		.timestamp
		.as_deref()
		.and_then(|value| DateTime::parse_from_rfc3339(value).ok())
		.map(|datetime| datetime.with_timezone(&Utc))
		.unwrap_or_else(Utc::now);

	// Snapshot the original DTO as the audit `raw` payload so future
	// debugging can diff prod responses against what we persisted.
	let raw = serde_json::to_value(rate_response).unwrap_or(JsonValue::Null);

	Some(RawRate {
		currency: currency_code.to_string(),
		rate,
		inverted_rate: rate_response.inverted_rate.filter(|value| !value.is_zero()),
		published_at,
		source_hash: rate_source_hash(currency_code, rate, published_at),
		raw,
	})
}
