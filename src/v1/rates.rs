// src/v1/rates.rs
//
// Current-rate endpoints for every provider (spec 04-rest-api):
//
//   GET /v1/{country}/{provider}             → every quote currency
//   GET /v1/{country}/{provider}/{currency}  → one quote currency
//
// Order-book providers accept `?trade_side=buy|sell` (default per provider,
// `buy` for Binance P2P); single-value providers only serve `mid`.
//
// By default the rate **in force now** is served. `?next=true` serves the
// next rate already published but not yet in force (BCV publishes on Friday
// 16:00 the rate valid from Monday 08:00); `404` when there is none. The
// current rate carries `next_valid_from` when such a rate exists.
//
// `?promedio=true` (aliases `avg`, `average`) adds the country average
// (Dólar Promedio, built from the providers flagged `affects_average`): as
// `{CURRENCY}_AVERAGE` rows in the list, and as an `average` object on a
// single rate (mapped through the pair's average currency: Binance USDT →
// the USD average).
//
// `{country}` is ISO 3166-1 alpha-2 and `{provider}` the provider slug
// (`/v1/ve/bcv`, `/v1/ar/bcra`), both case-insensitive. Resolution prefers
// the in-process `ProviderRegistry` (route slug) and falls back to the
// catalog (`providers.code = {country}_{provider}`) for providers that are
// stored but not implemented in this binary.
//
// Read path — cache → DB → live fetch:
//   1. Cache (`rate:{code}:all:current`, the full `RatesListResponse`).
//   2. DB: `rate_service::current_rate` per published currency (fills the
//      previous-rate comparison). Partial coverage counts as a miss. Cached
//      with a TTL derived from the rates' `valid_until`.
//   3. Live `provider.fetch()` — when the provider allows it
//      (`allow_live_fetch`) or when there is no persistence at all (a
//      stateless deployment must still answer; the cache TTL bounds upstream
//      calls). Persisted through the service, then re-read from the DB so
//      the response shape is identical to step 2. Without a DB the fetched
//      rates are served as-is (`status = "?"`). Aggregators without a DB are
//      computed live from the other providers of the country.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use std::collections::HashMap;

use axum::extract::{Path, Query, State};
use axum::http::HeaderMap;
use axum::response::Response;
use chrono::{DateTime, Utc};
use rust_decimal::Decimal;
use sqlx::PgPool;
use tracing::{debug, warn};

use crate::app_state::AppState;
use crate::cache::Cache;
use crate::error::AppError;
use crate::models::{RateResponse, RatesListResponse};
use crate::providers::calendar::CalendarPolicy;
use crate::providers::{ExchangeProvider, ProviderKind, RawRate, TradeSide};
use crate::repository::{currencies_repo, providers_repo};
use crate::scheduler::job::build_fetch_context;
use crate::services::rate_service::{self, RateSelection};
use crate::v1::conditional::{json_with_etag, max_age_for_rates};

/// A provider resolved from the public route.
pub struct ResolvedProvider {
	pub code:           String,
	pub display_name:   String,
	pub base_currency:  String,
	pub base_url:       String,
	/// Quote currencies, uppercase and sorted.
	pub currencies:     Vec<String>,
	pub trade_sides:    Vec<TradeSide>,
	pub default_side:   TradeSide,
	/// TTL for open-ended rates (`valid_until IS NULL`).
	pub open_ended_ttl: Duration,
	/// Publication calendar (ADR 0013) — drives `published_at` /
	/// `value_date` / the legacy `timestamp` in responses.
	pub calendar:       CalendarPolicy,
	pub implementation: Option<Arc<dyn ExchangeProvider>>,
}

impl ResolvedProvider {
	/// `?next=` → which rate to serve. Absent / `false` → the one in force.
	pub fn selection_from_params(params: &HashMap<String, String>) -> Result<RateSelection, AppError> {
		match params.get("next").map(|value| value.trim().to_ascii_lowercase()).as_deref() {
			None | Some("") | Some("false") | Some("0") | Some("no") => Ok(RateSelection::Current),
			Some("true") | Some("1") | Some("yes") => Ok(RateSelection::Next),
			Some(other) => Err(AppError::bad_request("invalid-query", format!("invalid `next` `{other}` (true/false)"))),
		}
	}

	/// `?trade_side=` → a side this provider publishes. 400 otherwise.
	pub fn side_from_params(&self, params: &HashMap<String, String>) -> Result<TradeSide, AppError> {
		let Some(raw) = params.get("trade_side").map(|value| value.trim()).filter(|value| !value.is_empty()) else {
			return Ok(self.default_side);
		};
		TradeSide::parse(raw)
			.filter(|side| self.trade_sides.contains(side))
			.ok_or_else(|| {
				let allowed: Vec<&str> = self.trade_sides.iter().map(TradeSide::as_str).collect();
				AppError::bad_request(
					"invalid-query",
					format!("invalid `trade_side` `{raw}` for {}; allowed: {allowed:?}", self.display_name),
				)
			})
	}
}

/// Map `/v1/{country}/{slug}` onto a provider. `NotFound` when neither the
/// registry nor the catalog knows it.
pub async fn resolve_provider(state: &AppState, country: &str, slug: &str) -> Result<ResolvedProvider, AppError> {
	let implementation = state.provider_registry.find_by_route(country, slug);
	let not_found = || AppError::NotFound(format!("provider `{country}/{slug}` not found"));

	let (code, display_name, base_currency, base_url, mut currencies) = match &implementation {
		Some(provider) => {
			let metadata = provider.metadata();
			(
				metadata.code,
				metadata.display_name,
				metadata.base_currency,
				metadata.base_url.unwrap_or_default(),
				provider.supported_currencies(),
			)
		}
		None => {
			let pool = state.pool.as_ref().ok_or_else(not_found)?;
			let summary = providers_repo::find_summary_by_code(pool, &format!("{}_{}", country.to_lowercase(), slug.to_lowercase()))
				.await?
				.ok_or_else(not_found)?;
			(summary.code, slug.to_uppercase(), summary.base_currency, summary.base_url.unwrap_or_default(), Vec::new())
		}
	};

	// The catalog (`provider_currencies`) is authoritative when available:
	// admins can switch a pair off without a redeploy. It also holds the
	// provider's publication calendar.
	let mut calendar = CalendarPolicy::permissive(chrono_tz::UTC);
	if let Some(pool) = state.pool.as_ref() {
		if let Some(summary) = providers_repo::find_summary_by_code(pool, &code).await? {
			calendar = CalendarPolicy::from_jsonb(
				summary.calendar_policy.as_ref(),
				summary.timezone.parse().unwrap_or(chrono_tz::UTC),
			);
			let published = currencies_repo::list_codes_for_provider(pool, summary.providers_id).await?;
			if !published.is_empty() {
				currencies = published.into_iter().collect();
			}
		}
	}
	currencies.iter_mut().for_each(|currency| *currency = currency.to_uppercase());
	currencies.sort();
	currencies.dedup();

	let trade_sides = implementation.as_ref().map_or_else(|| vec![TradeSide::Mid], |provider| provider.trade_sides());
	let default_side = implementation.as_ref().map_or(TradeSide::Mid, |provider| provider.default_trade_side());
	let open_ended_ttl = implementation
		.as_ref()
		.and_then(|provider| provider.cache_ttl_hint())
		.unwrap_or(rate_service::DEFAULT_CACHE_TTL);

	Ok(ResolvedProvider {
		code,
		display_name,
		base_currency,
		base_url,
		currencies,
		trade_sides,
		default_side,
		open_ended_ttl,
		calendar,
		implementation,
	})
}

pub async fn get_provider_rates_handler(
	State(state): State<AppState>,
	Path((country, provider)): Path<(String, String)>,
	Query(params): Query<HashMap<String, String>>,
	headers: HeaderMap,
) -> Result<Response, AppError> {
	let resolved = resolve_provider(&state, &country, &provider).await?;
	let side = resolved.side_from_params(&params)?;
	let selection = ResolvedProvider::selection_from_params(&params)?;
	let mut response = load_rates(&state, &resolved, side, selection).await?;
	if wants_average(&params)? {
		if let Some(average) = country_average(&state, &country, &resolved, selection).await {
			for (currency, rate) in average.rates {
				response.rates.insert(format!("{currency}_AVERAGE"), rate);
			}
		}
	}
	conditional_rates_response(&headers, &response)
}

/// `?promedio=` / `?avg=` / `?average=` — any truthy one asks for the
/// country average. Invalid values → 400.
fn wants_average(params: &HashMap<String, String>) -> Result<bool, AppError> {
	let mut wanted = false;
	for key in ["promedio", "avg", "average"] {
		match params.get(key).map(|value| value.trim().to_ascii_lowercase()).as_deref() {
			None | Some("") | Some("false") | Some("0") | Some("no") => {}
			Some("true") | Some("1") | Some("yes") => wanted = true,
			Some(other) => {
				return Err(AppError::bad_request("invalid-query", format!("invalid `{key}` `{other}` (true/false)")))
			}
		}
	}
	Ok(wanted)
}

/// The country's average provider (an aggregator in the registry), loaded
/// with the same selection. `None` when the country has none, the request
/// already targets it, or it has no data yet — the average is an extra,
/// never a reason to fail the main response.
async fn country_average(
	state:     &AppState,
	country:   &str,
	resolved:  &ResolvedProvider,
	selection: RateSelection,
) -> Option<RatesListResponse> {
	let aggregator = state
		.provider_registry
		.list_metadata()
		.into_iter()
		.find(|metadata| metadata.country_code.eq_ignore_ascii_case(country) && metadata.kind == ProviderKind::Aggregator)?;
	if aggregator.code == resolved.code {
		return None;
	}
	let average = resolve_provider(state, country, &aggregator.slug).await.ok()?;
	load_rates(state, &average, TradeSide::Mid, selection).await.ok()
}

/// Rate payloads go out with `ETag` / `304` and a `max-age` bounded by the
/// next validity switch (ADR 0013).
fn conditional_rates_response<T: serde::Serialize>(headers: &HeaderMap, body: &T) -> Result<Response, AppError> {
	let value = serde_json::to_value(body).map_err(|error| AppError::Internal(format!("encode response: {error}")))?;
	let max_age = max_age_for_rates(&value, Utc::now());
	json_with_etag(headers, &value, max_age)
}

pub async fn get_currency_rate_handler(
	State(state): State<AppState>,
	Path((country, provider, currency)): Path<(String, String, String)>,
	Query(params): Query<HashMap<String, String>>,
	headers: HeaderMap,
) -> Result<Response, AppError> {
	let resolved = resolve_provider(&state, &country, &provider).await?;
	let side = resolved.side_from_params(&params)?;
	let selection = ResolvedProvider::selection_from_params(&params)?;
	let currency = currency.to_uppercase();
	if !resolved.currencies.contains(&currency) {
		return Err(AppError::NotFound(format!(
			"currency `{currency}` not supported by {}; supported: {:?}",
			resolved.display_name, resolved.currencies
		)));
	}

	let mut response = load_rates(&state, &resolved, side, selection).await?;
	let mut rate = response
		.rates
		.remove(&currency)
		.ok_or_else(|| AppError::NotFound(format!("{currency} rate not available from {}", resolved.display_name)))?;
	if wants_average(&params)? {
		if let Some(mut average) = country_average(&state, &country, &resolved, selection).await {
			let averaged = average_currency_of(&state, &resolved, &currency).await;
			rate.average = average.rates.remove(&averaged).map(Box::new);
		}
	}
	conditional_rates_response(&headers, &rate)
}



// =====================================================================
// Fallback chain
// =====================================================================

/// Currency a pair contributes to the average (Binance `USDT` → `USD`);
/// itself when unknown.
async fn average_currency_of(state: &AppState, resolved: &ResolvedProvider, currency: &str) -> String {
	let Some(pool) = state.pool.as_ref() else {
		return currency.to_string();
	};
	let Ok(Some(providers_id)) = providers_repo::find_id_by_code(pool, &resolved.code).await else {
		return currency.to_string();
	};
	providers_repo::average_currency_map(pool, providers_id)
		.await
		.ok()
		.and_then(|map| map.get(currency).cloned())
		.unwrap_or_else(|| currency.to_string())
}

pub async fn load_rates(
	state:     &AppState,
	resolved:  &ResolvedProvider,
	side:      TradeSide,
	selection: RateSelection,
) -> Result<RatesListResponse, AppError> {
	let cache_key = rate_service::cache_key_for(&resolved.code, side, selection);

	if let Some(cached) = cache_read(&state.cache, &cache_key).await {
		debug!(provider = resolved.code, "Rates served from cache.");
		return Ok(cached);
	}

	if let Some(pool) = state.pool.as_ref() {
		if let Some((response, ttl)) = db_read(pool, resolved, side, selection).await {
			debug!(provider = resolved.code, "Rates served from DB.");
			cache_write(&state.cache, &cache_key, &response, ttl).await;
			return Ok(response);
		}
	}

	// A "next" rate only exists once published; fetching cannot conjure it.
	if selection == RateSelection::Next {
		return Err(AppError::NotFound(format!(
			"{} has not published a rate that takes effect later yet",
			resolved.display_name
		)));
	}

	let stateless = state.pool.is_none();
	if stateless
		&& resolved
			.implementation
			.as_ref()
			.is_some_and(|provider| provider.metadata().kind == ProviderKind::Aggregator)
	{
		let response = live_average(state, resolved).await?;
		cache_write(&state.cache, &cache_key, &response, rate_service::DEFAULT_CACHE_TTL).await;
		return Ok(response);
	}

	let Some(provider) = resolved
		.implementation
		.as_ref()
		.filter(|provider| provider.allow_live_fetch() || stateless)
	else {
		warn!(provider = resolved.code, "No stored rates and live fetching is disabled for this provider.");
		return Err(AppError::Upstream(format!(
			"no stored rates for {} yet and live fetching is not available",
			resolved.display_name
		)));
	};

	let fetched = provider.fetch(&build_fetch_context(Default::default())).await.map_err(|error| {
		warn!(provider = resolved.code, %error, "Live fetch failed.");
		AppError::Upstream(format!("{} fetch failed: {error}", resolved.display_name))
	})?;

	if let Some(pool) = state.pool.as_ref() {
		match persist(state, pool, &resolved.code, &fetched).await {
			Ok(()) => {
				if let Some((response, ttl)) = db_read(pool, resolved, side, selection).await {
					cache_write(&state.cache, &cache_key, &response, ttl).await;
					return Ok(response);
				}
			}
			Err(error) => warn!(provider = resolved.code, %error, "Failed to persist live-fetched rates."),
		}
	}

	let response = response_from_raw(resolved, &fetched, side);
	if response.rates.is_empty() {
		return Err(AppError::Upstream(format!("{} returned no usable rates", resolved.display_name)));
	}
	cache_write(&state.cache, &cache_key, &response, resolved.open_ended_ttl).await;
	Ok(response)
}

async fn cache_read(cache: &Cache, cache_key: &str) -> Option<RatesListResponse> {
	match cache.get(cache_key).await {
		Ok(Some(payload)) => match serde_json::from_str::<RatesListResponse>(&payload) {
			Ok(response) => Some(response),
			Err(error) => {
				warn!(cache_key, %error, "Cached payload failed to parse; ignoring.");
				None
			}
		},
		Ok(None) => None,
		Err(error) => {
			warn!(cache_key, %error, "Cache GET failed.");
			None
		}
	}
}

/// Best-effort: the cache is an optimisation, never a dependency.
async fn cache_write(cache: &Cache, cache_key: &str, response: &RatesListResponse, ttl: Duration) {
	match serde_json::to_string(response) {
		Ok(payload) => {
			if let Err(error) = cache.set_ex(cache_key, &payload, ttl).await {
				warn!(cache_key, %error, "Cache SET failed.");
			}
		}
		Err(error) => warn!(cache_key, %error, "Failed to encode rates for cache."),
	}
}

/// Every published currency must have a stored rate; partial coverage is a
/// miss so consumers never get an incomplete payload. The TTL is the
/// shortest across currencies.
async fn db_read(
	pool:      &PgPool,
	resolved:  &ResolvedProvider,
	side:      TradeSide,
	selection: RateSelection,
) -> Option<(RatesListResponse, Duration)> {
	let providers_id = match providers_repo::find_id_by_code(pool, &resolved.code).await {
		Ok(Some(id)) => id,
		Ok(None) => return None,
		Err(error) => {
			warn!(provider = resolved.code, %error, "DB error resolving provider.");
			return None;
		}
	};
	if resolved.currencies.is_empty() {
		return None;
	}

	let now = Utc::now();
	let mut rates = BTreeMap::new();
	let mut latest: Option<DateTime<Utc>> = None;
	let mut ttl = rate_service::MAX_CACHE_TTL;

	for currency in &resolved.currencies {
		let currencies_id = match currencies_repo::find_id_by_code(pool, currency).await {
			Ok(Some(id)) => id,
			Ok(None) => return None,
			Err(error) => {
				warn!(provider = resolved.code, currency, %error, "DB error resolving currency.");
				return None;
			}
		};
		let current = match rate_service::rate_at(pool, providers_id, currencies_id, side, selection, now).await {
			Ok(Some(current)) => current,
			Ok(None) => {
				debug!(provider = resolved.code, currency, "No stored rate; DB read is a miss.");
				return None;
			}
			Err(error) => {
				warn!(provider = resolved.code, currency, %error, "DB error reading current rate.");
				return None;
			}
		};
		let stamp = current.legacy_timestamp(&resolved.calendar);
		latest = Some(latest.map_or(stamp, |prev| prev.max(stamp)));
		let rate_ttl = match current.latest.valid_until {
			Some(_) => current.cache_ttl(now),
			None => resolved.open_ended_ttl,
		};
		ttl = ttl.min(rate_ttl);
		// Never cache past the moment the answer changes (next rate takes
		// effect) — the 30 s floor of `cache_ttl` does not apply here.
		if let Some(switch) = current.time_to_switch(now, selection) {
			ttl = ttl.min(switch);
		}
		rates.insert(
			currency.clone(),
			current.to_response(&resolved.display_name, &resolved.base_currency, currency, &resolved.calendar),
		);
	}

	let response = RatesListResponse {
		source:        resolved.display_name.clone(),
		base_url:      resolved.base_url.clone(),
		timestamp:     latest.unwrap_or(now).to_rfc3339(),
		base_currency: resolved.base_currency.clone(),
		rates,
	};
	Some((response, ttl))
}

async fn persist(state: &AppState, pool: &PgPool, code: &str, rates: &[RawRate]) -> Result<(), String> {
	let providers_id = providers_repo::find_id_by_code(pool, code)
		.await
		.map_err(|error| format!("provider lookup failed: {error}"))?
		.ok_or_else(|| format!("provider `{code}` not in the catalog"))?;
	let inserted = rate_service::persist_raw_rates(pool, providers_id, rates)
		.await
		.map_err(|error| format!("persist failed: {error}"))?;
	if inserted > 0 {
		rate_service::refresh_aggregates(state, code).await;
	}
	Ok(())
}

/// Minimum sources for an average — never published from one side.
const MIN_AVERAGE_INPUTS: usize = 2;

/// Aggregator without persistence: the mean, per currency it publishes, of
/// the current rate of every other provider of its country (its reference
/// side), each loaded through the normal chain (cache → live fetch). A
/// pair counts as `ExchangeProvider::average_currency` (Binance USDT → USD).
/// Fewer than two sources → 502, as with persistence.
async fn live_average(state: &AppState, resolved: &ResolvedProvider) -> Result<RatesListResponse, AppError> {
	let Some(aggregator) = resolved.implementation.as_ref() else {
		return Err(AppError::Upstream(format!("{} has no implementation", resolved.display_name)));
	};
	let country = aggregator.metadata().country_code;

	// (provider code, provider's own currency, rate) per contributing pair.
	let mut contributions: Vec<(String, String, String, RateResponse)> = Vec::new();
	for metadata in state.provider_registry.list_metadata() {
		if !metadata.country_code.eq_ignore_ascii_case(&country) || metadata.kind == ProviderKind::Aggregator {
			continue;
		}
		let Some(provider) = state.provider_registry.get(&metadata.code) else {
			continue;
		};
		let input = match resolve_provider(state, &country, &metadata.slug).await {
			Ok(input) => input,
			Err(_) => continue,
		};
		let side = input.default_side;
		match Box::pin(load_rates(state, &input, side, RateSelection::Current)).await {
			Ok(response) => {
				for (currency, rate) in response.rates {
					contributions.push((metadata.code.clone(), provider.average_currency(&currency), currency, rate));
				}
			}
			Err(error) => warn!(provider = metadata.code, %error, "Average input unavailable; skipped."),
		}
	}

	let mut rates = BTreeMap::new();
	for target in &resolved.currencies {
		let inputs: Vec<&(String, String, String, RateResponse)> = contributions
			.iter()
			.filter(|(_, averaged, _, rate)| averaged.eq_ignore_ascii_case(target) && rate.rate.is_some())
			.collect();
		if inputs.len() < MIN_AVERAGE_INPUTS {
			continue;
		}
		let sum: Decimal = inputs.iter().filter_map(|(_, _, _, rate)| rate.rate).sum();
		let mean = sum / Decimal::from(inputs.len() as u32);
		let sources: Vec<serde_json::Value> = inputs
			.iter()
			.map(|(code, _, currency, rate)| {
				serde_json::json!({
					"provider_code": code,
					"currency": currency,
					"rate": rate.rate.map(|value| value.to_string()),
					"trade_side": rate.trade_side.clone().unwrap_or_else(|| "mid".to_string()),
					"published_at": rate.timestamp,
				})
			})
			.collect();
		let mut response = RateResponse::default()
			.set_source(resolved.display_name.as_str())
			.set_base_currency(resolved.base_currency.as_str())
			.set_currency(target.as_str())
			.set_timestamp(Utc::now().to_rfc3339())
			.set_rate(mean)
			.set_status("?");
		if let Some(inverted) = (!mean.is_zero()).then(|| Decimal::ONE.checked_div(mean)).flatten() {
			response = response.set_inverted_rate(inverted);
		}
		response.contributing_sources = Some(serde_json::json!({ "formula": "arithmetic_mean", "sources": sources }));
		rates.insert(target.clone(), response);
	}

	if rates.is_empty() {
		warn!(provider = resolved.code, "Not enough sources to compute the average live.");
		return Err(AppError::Upstream(format!(
			"{} needs at least {MIN_AVERAGE_INPUTS} sources and fewer are available right now",
			resolved.display_name
		)));
	}
	Ok(RatesListResponse {
		source:        resolved.display_name.clone(),
		base_url:      resolved.base_url.clone(),
		timestamp:     Utc::now().to_rfc3339(),
		base_currency: resolved.base_currency.clone(),
		rates,
	})
}

/// Stateless response straight from a fetch: newest rate per currency, no
/// history comparison available.
fn response_from_raw(resolved: &ResolvedProvider, fetched: &[RawRate], side: TradeSide) -> RatesListResponse {
	let mut newest: BTreeMap<String, &RawRate> = BTreeMap::new();
	for rate in fetched.iter().filter(|rate| rate.trade_side == side) {
		let currency = rate.currency.to_uppercase();
		if !resolved.currencies.is_empty() && !resolved.currencies.contains(&currency) {
			continue;
		}
		newest
			.entry(currency)
			.and_modify(|current| {
				if rate.published_at > current.published_at {
					*current = rate;
				}
			})
			.or_insert(rate);
	}

	let latest = newest.values().map(|rate| rate.published_at).max().unwrap_or_else(Utc::now);
	let rates = newest
		.into_iter()
		.map(|(currency, rate)| {
			let inverted = rate
				.inverted_rate
				.or_else(|| (!rate.rate.is_zero()).then(|| Decimal::ONE.checked_div(rate.rate)).flatten());
			let mut response = RateResponse::default()
				.set_source(resolved.display_name.as_str())
				.set_base_currency(resolved.base_currency.as_str())
				.set_currency(currency.as_str())
				.set_timestamp(rate.published_at.to_rfc3339())
				.set_rate(rate.rate)
				.set_status("?");
			if let Some(inverted) = inverted {
				response = response.set_inverted_rate(inverted);
			}
			if rate.trade_side != TradeSide::Mid {
				response.trade_side = Some(rate.trade_side.as_str().to_string());
			}
			response.median_rate = rate.raw.get("median").and_then(|value| value.as_str()).and_then(|value| value.parse().ok());
			response.sample_size = rate.raw.get("sample_size").and_then(|value| value.as_u64()).and_then(|value| u32::try_from(value).ok());
			(currency, response)
		})
		.collect();

	RatesListResponse {
		source:        resolved.display_name.clone(),
		base_url:      resolved.base_url.clone(),
		timestamp:     latest.to_rfc3339(),
		base_currency: resolved.base_currency.clone(),
		rates,
	}
}
