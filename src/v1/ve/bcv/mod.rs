// src/v1/ve/bcv/mod.rs
//
// BCV handler — serves the Banco Central de Venezuela rate endpoints with a
// cache → DB → scrape fallback chain per the Fase 1 task in
// `.ai/checklists/fase-1-free-functional-api.md`.
//
// Read path:
//   1. Try the cache (`rate:ve_bcv:all:current`) — JSON of the full
//      `RatesListResponse`. Hit returns immediately.
//   2. Try the DB — resolve `ve_bcv` to `providers_id` and pull the latest
//      active rate per supported currency. Hit caches the assembled response
//      and returns.
//   3. Fall back to a live scrape, persist each rate (best-effort) and cache
//      the assembled response.
//
// `previous_rate` / `percent_difference` / `amount_difference` / `status` are
// zeroed-out in this PR — computing them belongs to the upcoming
// `src/services/rate_service.rs` task. The DB and scrape paths produce the
// same shape so consumers see no surprise difference.

use std::collections::BTreeMap;
use std::time::Duration;

use axum::{extract::{Path, State}, Json};
use chrono::{DateTime, Utc};
use rust_decimal::Decimal;
use serde_json::Value as JsonValue;
use sqlx::PgPool;
use tracing::{debug, error, info, warn};

use crate::app_state::AppState;
use crate::cache::Cache;
use crate::error::AppError;
use crate::models::{RateResponse, RatesListResponse};
use crate::repository::{currencies_repo, providers_repo, rates_repo};
use crate::scrapers::ve::bcv_scraper;

/// Canonical provider code used to resolve the row in the `providers` table.
const PROVIDER_CODE: &str = "ve_bcv";

/// Cache key for the entire current rates payload — both endpoints share this
/// entry, the per-currency handler extracts the slice it needs.
const CACHE_KEY_ALL: &str = "rate:ve_bcv:all:current";

/// Default cache TTL while the `validity_rule` engine is not in place yet.
/// Spec 05-cache mandates `valid_until - now()` with a 30s minimum — this
/// constant is the fallback when the rate has no declared expiry. The BCV
/// validity rule task replaces this with a computed value.
const CACHE_TTL: Duration = Duration::from_secs(300);

/// Currencies BCV publishes today (mirrors the scraper's `CURRENCY_IDS`).
/// The DB path reads `latest_rate` for each of these in order.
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
	// 1. Cache lookup.
	if let Some(cached) = try_cache_read(&state.cache).await {
		debug!("BCV rates served from cache.");
		return Ok(cached);
	}

	// 2. DB lookup. Skipped when there is no pool configured or the catalog
	//    rows have not been seeded yet — in either case we fall through to
	//    the live scrape.
	if let Some(pool) = state.pool.as_ref() {
		match try_db_read(pool).await {
			Some(response) => {
				debug!("BCV rates served from DB.");
				if let Err(error) = cache_write(&state.cache, &response).await {
					warn!("Failed to cache BCV rates after DB read: {}", error);
				}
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

	let response = RatesListResponse {
		source:        bcv_scraper::SOURCE.to_string(),
		base_url:      bcv_scraper::BASE_URL.to_string(),
		timestamp:     Utc::now().to_rfc3339(),
		base_currency: bcv_scraper::BASE_CURRENCY.to_string(),
		rates,
	};

	// Best-effort persistence + cache write. A failure on either side does
	// not block the response — the user already has fresh data.
	if let Some(pool) = state.pool.as_ref() {
		if let Err(error) = persist_scraped_rates(pool, &response).await {
			warn!("Failed to persist scraped BCV rates: {}", error);
		}
	}
	if let Err(error) = cache_write(&state.cache, &response).await {
		warn!("Failed to cache scraped BCV rates: {}", error);
	}

	Ok(response)
}

/// Cache lookup. Returns `None` on miss, on a deserialisation error, or when
/// the backend itself errors out — every failure is recoverable via the next
/// step of the chain, so they are logged and swallowed here.
async fn try_cache_read(cache: &Cache) -> Option<RatesListResponse> {
	match cache.get(CACHE_KEY_ALL).await {
		Ok(Some(payload)) => match serde_json::from_str::<RatesListResponse>(&payload) {
			Ok(response) => Some(response),
			Err(error) => {
				warn!(
					"Cache hit for `{}` but JSON failed to parse ({}); ignoring.",
					CACHE_KEY_ALL, error
				);
				None
			}
		},
		Ok(None) => None,
		Err(error) => {
			warn!("Cache GET failed for `{}`: {}", CACHE_KEY_ALL, error);
			None
		}
	}
}

/// Write the assembled response back to the cache under the all-rates key.
/// Centralises the JSON encoding + TTL pick so cache writes from the DB and
/// scrape paths stay identical.
async fn cache_write(cache: &Cache, response: &RatesListResponse) -> Result<(), String> {
	let payload = serde_json::to_string(response).map_err(|error| error.to_string())?;
	cache
		.set_ex(CACHE_KEY_ALL, &payload, CACHE_TTL)
		.await
		.map_err(|error| error.to_string())
}

/// DB lookup. Returns `Some(response)` only when the provider exists in the
/// catalog AND there is at least one supported currency with an active rate.
/// Partial coverage (some currencies missing) is treated as a miss to avoid
/// shipping an incomplete payload to consumers.
async fn try_db_read(pool: &PgPool) -> Option<RatesListResponse> {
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

	let mut rates: BTreeMap<String, RateResponse> = BTreeMap::new();
	let mut latest_timestamp: Option<DateTime<Utc>> = None;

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

		let row = match rates_repo::latest_rate(pool, providers_id, currencies_id).await {
			Ok(Some(row)) => row,
			Ok(None) => {
				debug!(
					"No active rate stored for `{}`/`{}`; DB read aborted.",
					PROVIDER_CODE, currency_code
				);
				return None;
			}
			Err(error) => {
				warn!(
					"DB error reading latest rate for `{}`/`{}`: {}",
					PROVIDER_CODE, currency_code, error
				);
				return None;
			}
		};

		let timestamp_rfc3339 = row.published_at.to_rfc3339();
		latest_timestamp = Some(match latest_timestamp {
			Some(prev) if prev >= row.published_at => prev,
			_ => row.published_at,
		});

		let response = RateResponse::default()
			.set_source(bcv_scraper::SOURCE.to_string())
			.set_base_currency(bcv_scraper::BASE_CURRENCY.to_string())
			.set_currency(currency_code.to_string())
			.set_timestamp(timestamp_rfc3339)
			.set_rate(row.rate)
			.set_inverted_rate(row.inverted_rate.unwrap_or(Decimal::ZERO))
			// previous_rate / percent_difference / amount_difference / status
			// land with the upcoming `src/services/rate_service.rs` task.
			.set_previous_rate(Decimal::ZERO)
			.set_amount_difference(Decimal::ZERO)
			.set_percent_difference(Decimal::ZERO)
			.set_status(String::default());

		rates.insert(currency_code.to_string(), response);
	}

	let timestamp = latest_timestamp
		.unwrap_or_else(Utc::now)
		.to_rfc3339();

	Some(RatesListResponse {
		source:        bcv_scraper::SOURCE.to_string(),
		base_url:      bcv_scraper::BASE_URL.to_string(),
		timestamp,
		base_currency: bcv_scraper::BASE_CURRENCY.to_string(),
		rates,
	})
}

/// Persist every freshly-scraped rate into the `rates` table. Idempotent
/// because [`rates_repo::insert_rate`] uses `ON CONFLICT DO NOTHING` on the
/// `(providers_id, currencies_id, published_at)` unique triple.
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

	let base_currencies_id = currencies_repo::find_id_by_code(pool, &response.base_currency)
		.await
		.map_err(|error| format!("base currency lookup failed: {}", error))?
		.ok_or_else(|| {
			format!(
				"base currency `{}` not seeded — skipping persist.",
				response.base_currency
			)
		})?;

	for (currency_code, rate_response) in response.rates.iter() {
		let currencies_id = match currencies_repo::find_id_by_code(pool, currency_code)
			.await
			.map_err(|error| format!("currency `{}` lookup failed: {}", currency_code, error))?
		{
			Some(id) => id,
			None => {
				warn!(
					"Currency `{}` not seeded — skipping insert for this rate.",
					currency_code
				);
				continue;
			}
		};

		// `RateResponse.rate` is `Option<Decimal>` because the DTO shape allows
		// nulls; in practice the scraper always sets a value, so missing here
		// means the scrape returned an unexpected shape — skip with a warning
		// rather than failing the whole batch.
		let rate = match rate_response.rate {
			Some(value) => value,
			None => {
				warn!(
					"Scraped rate for `{}` had no value — skipping insert.",
					currency_code
				);
				continue;
			}
		};

		let published_at = rate_response
			.timestamp
			.as_deref()
			.and_then(|s| DateTime::parse_from_rfc3339(s).ok())
			.map(|dt| dt.with_timezone(&Utc))
			.unwrap_or_else(Utc::now);

		let mut insert = rates_repo::InsertRate::new(
			providers_id,
			currencies_id,
			base_currencies_id,
			rate,
			published_at,
		);
		if let Some(inverted) = rate_response.inverted_rate {
			insert = insert.with_inverted_rate(inverted);
		}
		// Snapshot the original DTO as the audit `raw` payload so future
		// debugging can diff prod responses against what we persisted.
		if let Ok(raw) = serde_json::to_value(rate_response) {
			if raw != JsonValue::Null {
				insert = insert.with_raw(raw);
			}
		}

		if let Err(error) = rates_repo::insert_rate(pool, insert).await {
			warn!(
				"Insert failed for `{}`/`{}`: {} — skipping this row.",
				PROVIDER_CODE, currency_code, error
			);
		}
	}

	Ok(())
}
