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
use crate::providers::{ExchangeProvider, FetchContext, ProviderKind, RawRate, TradeSide};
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

	let stateless = state.pool.is_none();
	let is_aggregator = resolved
		.implementation
		.as_ref()
		.is_some_and(|provider| provider.metadata().kind == ProviderKind::Aggregator);

	// Aggregates are derived from their inputs. The rate in force comes from
	// the stored averages when there is a DB (keeps the history comparison)
	// and is computed live otherwise; the next one (`?next=true`) is always
	// computed live — no average is stored ahead of time.
	if is_aggregator && (stateless || selection == RateSelection::Next) {
		let (response, ttl) = live_average(state, resolved, selection).await?;
		cache_write(&state.cache, &cache_key, &response, ttl).await;
		return Ok(response);
	}

	if let Some(pool) = state.pool.as_ref() {
		if let Some((mut response, mut ttl)) = db_read(pool, resolved, side, selection).await {
			debug!(provider = resolved.code, "Rates served from DB.");
			if is_aggregator {
				ttl = ttl.min(announce_next_average(state, resolved, &mut response).await);
			}
			cache_write(&state.cache, &cache_key, &response, ttl).await;
			return Ok(response);
		}
	}

	// With a DB, a "next" rate only exists once stored; without one, it may
	// still be among what the source returns (BCV's workbook), so fetch.
	if selection == RateSelection::Next && !stateless {
		return Err(AppError::NotFound(format!(
			"{} has not published a rate that takes effect later yet",
			resolved.display_name
		)));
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

	// Without a DB there is no stored history to tell the rate in force from
	// one published ahead: ask the source for its recent history too.
	let fetch_context = FetchContext { include_history: stateless, ..build_fetch_context(Default::default()) };
	let fetched = provider.fetch(&fetch_context).await.map_err(|error| {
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

	let (response, switch) = response_from_raw(resolved, provider.as_ref(), &fetched, side, selection, Utc::now());
	if response.rates.is_empty() {
		return Err(match selection {
			RateSelection::Next => AppError::NotFound(format!(
				"{} has not published a rate that takes effect later yet",
				resolved.display_name
			)),
			RateSelection::Current => {
				AppError::Upstream(format!("{} returned no usable rates", resolved.display_name))
			}
		});
	}
	let ttl = switch.map_or(resolved.open_ended_ttl, |switch| resolved.open_ended_ttl.min(switch));
	cache_write(&state.cache, &cache_key, &response, ttl).await;
	Ok(response)
}

async fn cache_read(cache: &Cache, cache_key: &str) -> Option<RatesListResponse> {
	let (result, response) = match cache.get(cache_key).await {
		Ok(Some(payload)) => match serde_json::from_str::<RatesListResponse>(&payload) {
			Ok(response) => ("hit", Some(response)),
			Err(error) => {
				warn!(cache_key, %error, "Cached payload failed to parse; ignoring.");
				("error", None)
			}
		},
		Ok(None) => ("miss", None),
		Err(error) => {
			warn!(cache_key, %error, "Cache GET failed.");
			("error", None)
		}
	};
	metrics::counter!(crate::metrics::CACHE_LOOKUPS, "result" => result).increment(1);
	response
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

/// Live average of an aggregator: per currency it publishes, the mean of
/// the rates of every other provider of its country (reference side), each
/// loaded through the normal chain (cache → DB → live fetch). A pair counts
/// as `ExchangeProvider::average_currency` (Binance USDT → USD).
///
/// * `Current` — every source's rate in force. Announces the earliest
///   `next_valid_from` among the sources (BCV publishes Monday's rate on
///   Friday), which also bounds the cache TTL.
/// * `Next` — each source's next published rate when it has one, else its
///   rate in force (Binance is continuous); compared against the current
///   average. 404 when no source has a next rate.
///
/// Fewer than two sources → 502. Returns the response and its cache TTL.
async fn live_average(
	state:     &AppState,
	resolved:  &ResolvedProvider,
	selection: RateSelection,
) -> Result<(RatesListResponse, Duration), AppError> {
	let Some(aggregator) = resolved.implementation.as_ref() else {
		return Err(AppError::Upstream(format!("{} has no implementation", resolved.display_name)));
	};
	let country = aggregator.metadata().country_code;
	let timezone: chrono_tz::Tz = aggregator.schedule_hint().timezone.parse().unwrap_or(chrono_tz::UTC);
	let now = Utc::now();

	struct Contribution {
		code:     String,
		averaged: String,
		currency: String,
		rate:     RateResponse,
		is_next:  bool,
	}

	let mut contributions: Vec<Contribution> = Vec::new();
	for metadata in state.provider_registry.list_metadata() {
		if !metadata.country_code.eq_ignore_ascii_case(&country) || metadata.kind == ProviderKind::Aggregator {
			continue;
		}
		let Some(provider) = state.provider_registry.get(&metadata.code) else {
			continue;
		};
		let Ok(input) = resolve_provider(state, &country, &metadata.slug).await else {
			continue;
		};
		let side = input.default_side;
		let mut loaded = Box::pin(load_rates(state, &input, side, selection)).await.map(|response| (response, selection));
		if selection == RateSelection::Next && loaded.is_err() {
			// No next rate for this source: it contributes its current one.
			loaded = Box::pin(load_rates(state, &input, side, RateSelection::Current))
				.await
				.map(|response| (response, RateSelection::Current));
		}
		match loaded {
			Ok((response, used)) => {
				for (currency, rate) in response.rates {
					contributions.push(Contribution {
						code: metadata.code.clone(),
						averaged: provider.average_currency(&currency),
						currency,
						rate,
						is_next: used == RateSelection::Next,
					});
				}
			}
			Err(error) => warn!(provider = metadata.code, %error, "Average input unavailable; skipped."),
		}
	}

	let current_average = match selection {
		RateSelection::Next => Box::pin(live_average(state, resolved, RateSelection::Current)).await.ok().map(|(response, _)| response),
		RateSelection::Current => None,
	};
	let parse = |value: &Option<String>| {
		value.as_deref().and_then(|text| DateTime::parse_from_rfc3339(text).ok()).map(|instant| instant.with_timezone(&Utc))
	};

	let mut rates = BTreeMap::new();
	let mut ttl = rate_service::DEFAULT_CACHE_TTL;
	for target in &resolved.currencies {
		let inputs: Vec<&Contribution> = contributions
			.iter()
			.filter(|input| input.averaged.eq_ignore_ascii_case(target) && input.rate.rate.is_some())
			.collect();
		if inputs.len() < MIN_AVERAGE_INPUTS {
			continue;
		}
		if selection == RateSelection::Next && !inputs.iter().any(|input| input.is_next) {
			continue;
		}
		let sum: Decimal = inputs.iter().filter_map(|input| input.rate.rate).sum();
		let mean = sum / Decimal::from(inputs.len() as u32);
		let valid_from = inputs.iter().filter_map(|input| parse(&input.rate.valid_from)).max().unwrap_or(now);
		let next_valid_from = match selection {
			RateSelection::Current => inputs.iter().filter_map(|input| parse(&input.rate.next_valid_from)).min(),
			RateSelection::Next => None,
		};
		let sources: Vec<serde_json::Value> = inputs
			.iter()
			.map(|input| {
				serde_json::json!({
					"provider_code": input.code,
					"currency": input.currency,
					"rate": input.rate.rate.map(|value| value.to_string()),
					"trade_side": input.rate.trade_side.clone().unwrap_or_else(|| "mid".to_string()),
					"published_at": input.rate.timestamp,
					"valid_from": input.rate.valid_from,
					"selection": if input.is_next { "next" } else { "current" },
				})
			})
			.collect();

		let previous = current_average.as_ref().and_then(|average| average.rates.get(target)).and_then(|rate| rate.rate);
		let change = rate_service::compute_change(mean, previous);
		let mut response = RateResponse::default()
			.set_source(resolved.display_name.as_str())
			.set_base_currency(resolved.base_currency.as_str())
			.set_currency(target.as_str())
			.set_timestamp(now.to_rfc3339())
			.set_rate(mean)
			.set_status(change.direction.as_symbol());
		if let Some(inverted) = (!mean.is_zero()).then(|| Decimal::ONE.checked_div(mean)).flatten() {
			response = response.set_inverted_rate(inverted);
		}
		response.previous_rate = change.previous_rate;
		response.amount_difference = change.amount_difference;
		response.percent_difference = change.percent_difference;
		response.value_date = Some(valid_from.with_timezone(&timezone).date_naive().to_string());
		response.valid_from = Some(valid_from.to_rfc3339());
		response.valid_until = next_valid_from.map(|instant| instant.to_rfc3339());
		response.next_valid_from = next_valid_from.map(|instant| instant.to_rfc3339());
		response.contributing_sources = Some(serde_json::json!({ "formula": "arithmetic_mean", "sources": sources }));

		let switch = match selection {
			RateSelection::Current => next_valid_from,
			RateSelection::Next => Some(valid_from),
		};
		if let Some(switch) = switch.filter(|instant| *instant > now) {
			ttl = ttl.min((switch - now).to_std().unwrap_or(Duration::ZERO).max(Duration::from_secs(1)));
		}
		rates.insert(target.clone(), response);
	}

	if rates.is_empty() {
		if selection == RateSelection::Next {
			return Err(AppError::NotFound(format!(
				"{} has no source with a rate that takes effect later yet",
				resolved.display_name
			)));
		}
		warn!(provider = resolved.code, "Not enough sources to compute the average live.");
		return Err(AppError::Upstream(format!(
			"{} needs at least {MIN_AVERAGE_INPUTS} sources and fewer are available right now",
			resolved.display_name
		)));
	}
	let response = RatesListResponse {
		source:        resolved.display_name.clone(),
		base_url:      resolved.base_url.clone(),
		timestamp:     now.to_rfc3339(),
		base_currency: resolved.base_currency.clone(),
		rates,
	};
	Ok((response, ttl))
}

/// Stored average in force (DB): announce when a next average applies — the
/// earliest next rate among its sources — and bound the cache TTL to it.
async fn announce_next_average(state: &AppState, resolved: &ResolvedProvider, response: &mut RatesListResponse) -> Duration {
	let Ok((next, _)) = live_average(state, resolved, RateSelection::Next).await else {
		return rate_service::MAX_CACHE_TTL;
	};
	let now = Utc::now();
	let mut ttl = rate_service::MAX_CACHE_TTL;
	for (currency, rate) in response.rates.iter_mut() {
		let Some(next_from) = next.rates.get(currency).and_then(|next| next.valid_from.clone()) else {
			continue;
		};
		if let Ok(instant) = DateTime::parse_from_rfc3339(&next_from) {
			let instant = instant.with_timezone(&Utc);
			if instant > now {
				ttl = ttl.min((instant - now).to_std().unwrap_or(Duration::ZERO).max(Duration::from_secs(1)));
				rate.next_valid_from = Some(next_from.clone());
				rate.valid_until = Some(next_from);
			}
		}
	}
	ttl
}

/// Stateless response straight from a fetch. Rates are placed on their
/// validity timeline (`ExchangeProvider::validity_window`) so the rate in
/// force — or, with `Next`, the next published one — is selected exactly as
/// with a DB, with the previous rate, the change and the validity fields.
/// Returns the response and the time until its answer switches (if known).
fn response_from_raw(
	resolved:  &ResolvedProvider,
	provider:  &dyn ExchangeProvider,
	fetched:   &[RawRate],
	side:      TradeSide,
	selection: RateSelection,
	now:       DateTime<Utc>,
) -> (RatesListResponse, Option<Duration>) {
	let timezone: chrono_tz::Tz = provider.schedule_hint().timezone.parse().unwrap_or(chrono_tz::UTC);

	// Timeline per currency, ordered by validity.
	let mut timelines: BTreeMap<String, Vec<(&RawRate, DateTime<Utc>)>> = BTreeMap::new();
	for rate in fetched.iter().filter(|rate| rate.trade_side == side) {
		let currency = rate.currency.to_uppercase();
		if !resolved.currencies.is_empty() && !resolved.currencies.contains(&currency) {
			continue;
		}
		let valid_from = provider.validity_window(rate.published_at).valid_from;
		timelines.entry(currency).or_default().push((rate, valid_from));
	}

	let mut rates = BTreeMap::new();
	let mut latest: Option<DateTime<Utc>> = None;
	let mut switch: Option<DateTime<Utc>> = None;
	for (currency, mut timeline) in timelines {
		timeline.sort_by(|left, right| left.1.cmp(&right.1).then(left.0.published_at.cmp(&right.0.published_at)));
		let in_force = timeline.iter().rposition(|(_, valid_from)| *valid_from <= now);
		let pending = timeline.iter().position(|(_, valid_from)| *valid_from > now);
		let selected = match selection {
			// Nothing in force yet → the earliest published one (as with a DB).
			RateSelection::Current => in_force.unwrap_or(0),
			RateSelection::Next => match pending {
				Some(index) => index,
				None => continue,
			},
		};
		let (rate, valid_from) = timeline[selected];
		let previous = selected.checked_sub(1).map(|index| timeline[index].0.rate);
		let following = timeline.get(selected + 1).map(|(_, valid_from)| *valid_from);
		let change = rate_service::compute_change(rate.rate, previous);

		let inverted = rate
			.inverted_rate
			.or_else(|| (!rate.rate.is_zero()).then(|| Decimal::ONE.checked_div(rate.rate)).flatten());
		let mut response = RateResponse::default()
			.set_source(resolved.display_name.as_str())
			.set_base_currency(resolved.base_currency.as_str())
			.set_currency(currency.as_str())
			.set_timestamp(rate.published_at.to_rfc3339())
			.set_rate(rate.rate)
			.set_status(change.direction.as_symbol());
		if let Some(inverted) = inverted {
			response = response.set_inverted_rate(inverted);
		}
		response.previous_rate = change.previous_rate;
		response.amount_difference = change.amount_difference;
		response.percent_difference = change.percent_difference;
		if rate.trade_side != TradeSide::Mid {
			response.trade_side = Some(rate.trade_side.as_str().to_string());
		}
		response.median_rate = rate.raw.get("median").and_then(|value| value.as_str()).and_then(|value| value.parse().ok());
		response.sample_size = rate.raw.get("sample_size").and_then(|value| value.as_u64()).and_then(|value| u32::try_from(value).ok());
		response.value_date = Some(valid_from.with_timezone(&timezone).date_naive().to_string());
		response.valid_from = Some(valid_from.to_rfc3339());
		response.valid_until = following.map(|instant| instant.to_rfc3339());
		if selection == RateSelection::Current {
			response.next_valid_from = following.filter(|instant| *instant > now).map(|instant| instant.to_rfc3339());
		}

		let boundary = match selection {
			RateSelection::Current => following,
			RateSelection::Next => Some(valid_from),
		};
		if let Some(boundary) = boundary.filter(|instant| *instant > now) {
			switch = Some(switch.map_or(boundary, |current| current.min(boundary)));
		}
		latest = Some(latest.map_or(rate.published_at, |current| current.max(rate.published_at)));
		rates.insert(currency, response);
	}

	let response = RatesListResponse {
		source:        resolved.display_name.clone(),
		base_url:      resolved.base_url.clone(),
		timestamp:     latest.unwrap_or(now).to_rfc3339(),
		base_currency: resolved.base_currency.clone(),
		rates,
	};
	let switch = switch.map(|boundary| (boundary - now).to_std().unwrap_or(Duration::ZERO).max(Duration::from_secs(1)));
	(response, switch)
}
