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
// (`/v1/ve/bcv`, `/v1/ar/bcra`), both case-insensitive. Resolution and the
// cache → DB → live-fetch chain live in `services::rate_query`; this module
// only parses the request and shapes the HTTP response.

use std::collections::HashMap;

use axum::extract::{Path, Query, State};
use axum::http::HeaderMap;
use axum::response::Response;
use chrono::Utc;

use crate::app_state::AppState;
use crate::error::{AppError, InternalContext};
use crate::providers::TradeSide;
use crate::services::rate_query::RateQuery;
pub use crate::services::rate_query::ResolvedProvider;
use crate::services::rate_service::RateSelection;
use crate::v1::conditional::{json_with_etag, max_age_for_rates};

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

pub async fn get_provider_rates_handler(
	State(state): State<AppState>,
	Path((country, provider)): Path<(String, String)>,
	Query(params): Query<HashMap<String, String>>,
	headers: HeaderMap,
) -> Result<Response, AppError> {
	let query = RateQuery::new(&state);
	let resolved = query.resolve(&country, &provider).await?;
	let side = resolved.side_from_params(&params)?;
	let selection = ResolvedProvider::selection_from_params(&params)?;
	let mut response = query.rates(&resolved, side, selection).await?;
	if wants_average(&params)? {
		if let Some(average) = query.country_average(&country, &resolved, selection).await {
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

/// Rate payloads go out with `ETag` / `304` and a `max-age` bounded by the
/// next validity switch (ADR 0013).
fn conditional_rates_response<T: serde::Serialize>(headers: &HeaderMap, body: &T) -> Result<Response, AppError> {
	let value = serde_json::to_value(body).internal("encode response")?;
	let max_age = max_age_for_rates(&value, Utc::now());
	json_with_etag(headers, &value, max_age)
}

pub async fn get_currency_rate_handler(
	State(state): State<AppState>,
	Path((country, provider, currency)): Path<(String, String, String)>,
	Query(params): Query<HashMap<String, String>>,
	headers: HeaderMap,
) -> Result<Response, AppError> {
	let query = RateQuery::new(&state);
	let resolved = query.resolve(&country, &provider).await?;
	let side = resolved.side_from_params(&params)?;
	let selection = ResolvedProvider::selection_from_params(&params)?;
	let currency = currency.to_uppercase();
	if !resolved.currencies.contains(&currency) {
		return Err(AppError::NotFound(format!(
			"currency `{currency}` not supported by {}; supported: {:?}",
			resolved.display_name, resolved.currencies
		)));
	}

	let mut response = query.rates(&resolved, side, selection).await?;
	let mut rate = response
		.rates
		.remove(&currency)
		.ok_or_else(|| AppError::NotFound(format!("{currency} rate not available from {}", resolved.display_name)))?;
	if wants_average(&params)? {
		if let Some(mut average) = query.country_average(&country, &resolved, selection).await {
			let averaged = query.average_currency_of(&resolved, &currency).await;
			rate.average = average.rates.remove(&averaged).map(Box::new);
		}
	}
	conditional_rates_response(&headers, &rate)
}
