// src/providers/ve/binance_p2p.rs
//
// Binance P2P — USDT/VES, the most liquid observable proxy of Venezuela's
// parallel dollar (spec 15). Written from the spec; no third-party code.
//
//   POST https://p2p.binance.com/bapi/c2c/v2/friendly/c2c/adv/search
//   {"fiat":"VES","asset":"USDT","tradeType":"BUY","rows":20,"transAmount":"10000",…}
//   {"code":"000000","data":[{"adv":{"price":"977.000",…},"advertiser":{…}}, …]}
//
// Each cycle fetches both sides of the book — `BUY` (ask, what Venezuelans
// call "el Binance") and `SELL` (bid) — and publishes one rate per side.
// They are never averaged together: the spread is data (spec 15 §3).
//
// Rate = mean of the top-20 tradable ads (canonical); the median travels in
// `raw` and is exposed by the API as `median_rate`. All arithmetic in
// `Decimal` — prices arrive as strings and never touch `f64` (ADR 0002).
//
// With persistence, requests never hit Binance (`allow_live_fetch = false`):
// only the scheduler does, every 30 minutes, which keeps us far from its
// rate limit. Without persistence (stateless deployment) the API falls back
// to a live fetch cached for the same 30 minutes.

use std::time::Duration;

use async_trait::async_trait;
use chrono::Timelike;
use reqwest::Client;
use rust_decimal::Decimal;
use serde::Deserialize;
use serde_json::{json, Value as JsonValue};
use tracing::warn;

use crate::providers::{
	http, source_hash_key, BulkSource, CurrencyCode, ExchangeProvider, FetchContext, ProviderError,
	ProviderKind, ProviderMetadata, RawRate, ScheduleHint, TradeSide,
};

const CODE: &str = "ve_binance_p2p";
const ENDPOINT: &str = "https://p2p.binance.com/bapi/c2c/v2/friendly/c2c/adv/search";
const ASSET: &str = "USDT";
const FIAT: &str = "VES";
/// Hard API limit; no pagination — only the top of the book matters.
const ROWS: usize = 20;
const SUCCESS_CODE: &str = "000000";
const TIMEOUT: Duration = Duration::from_secs(15);
const TRANS_AMOUNT_ENV: &str = "BINANCE_P2P_TRANS_AMOUNT";
/// Reference trade size in VES. Filters out ads a regular user cannot take.
/// Spec 15 proposed `"100"`, but on 2026-10-02 that returned zero ads on
/// both sides (100 VES ≈ USD 0.10, below every ad's minimum); 10 000 VES
/// (≈ USD 10) returns a full page. VES devalues, so it is configurable.
const DEFAULT_TRANS_AMOUNT: &str = "10000";
/// Poll cadence — also the cache TTL of served rates.
const POLL_INTERVAL: Duration = Duration::from_secs(30 * 60);

pub struct BinanceP2pProvider {
	client:       Client,
	endpoint:     String,
	trans_amount: String,
}

impl BinanceP2pProvider {
	pub fn new() -> Self {
		Self::with_endpoint(ENDPOINT, trans_amount_from_env())
	}

	/// Point at another server (tests).
	pub fn with_endpoint(endpoint: impl Into<String>, trans_amount: impl Into<String>) -> Self {
		Self { client: http::build_client(TIMEOUT), endpoint: endpoint.into(), trans_amount: trans_amount.into() }
	}

	async fn fetch_side(&self, side: TradeSide, ctx: &FetchContext) -> Result<RawRate, ProviderError> {
		let response = self
			.client
			.post(&self.endpoint)
			.timeout(ctx.timeout.min(TIMEOUT))
			.json(&search_payload(trade_type(side), &self.trans_amount))
			.send()
			.await?;
		http::check_status(response.status(), response.headers())?;
		let body = response.text().await?;

		let prices = parse_prices(&body)?;
		summarise(side, prices, ctx, &self.trans_amount)
	}
}

impl Default for BinanceP2pProvider {
	fn default() -> Self {
		Self::new()
	}
}

/// `BINANCE_P2P_TRANS_AMOUNT` when it is a positive number, else the default.
fn trans_amount_from_env() -> String {
	match std::env::var(TRANS_AMOUNT_ENV) {
		Ok(value) if value.trim().parse::<Decimal>().is_ok_and(|amount| amount > Decimal::ZERO) => value.trim().to_string(),
		Ok(value) if !value.trim().is_empty() => {
			warn!(value, "Invalid `{}` — using {}.", TRANS_AMOUNT_ENV, DEFAULT_TRANS_AMOUNT);
			DEFAULT_TRANS_AMOUNT.to_string()
		}
		_ => DEFAULT_TRANS_AMOUNT.to_string(),
	}
}

/// `tradeType` is the browsing user's perspective: `BUY` lists ads where you
/// buy USDT with VES (the ask).
fn trade_type(side: TradeSide) -> &'static str {
	match side {
		TradeSide::Sell => "SELL",
		_ => "BUY",
	}
}

/// The 16-field search body (spec 15 §1). Only `tradeType`, `transAmount`,
/// `fiat`, `asset` and `rows` vary; the rest pin the universe of ads.
fn search_payload(trade_type: &str, trans_amount: &str) -> JsonValue {
	json!({
		"fiat": FIAT,
		"page": 1,
		"rows": ROWS,
		"tradeType": trade_type,
		"asset": ASSET,
		"transAmount": trans_amount,
		"countries": [],
		"proMerchantAds": false,
		"shieldMerchantAds": false,
		"filterType": "tradable",
		"periods": [],
		"additionalKycVerifyFilter": 0,
		"publisherType": null,
		"payTypes": [],
		"classifies": ["mass", "profession", "fiat_trade"],
		"tradedWith": false,
		"followed": false,
	})
}

#[derive(Deserialize)]
struct SearchResponse {
	code: String,
	#[serde(default)]
	data: Option<Vec<Ad>>,
}

#[derive(Deserialize)]
struct Ad {
	adv: Adv,
}

#[derive(Deserialize)]
struct Adv {
	price: String,
}

/// Prices of the top `ROWS` ads. Non-JSON (typically an HTML block page) →
/// `Parse`; `code != "000000"` or no ads → `NotFound`.
fn parse_prices(body: &str) -> Result<Vec<Decimal>, ProviderError> {
	let response: SearchResponse = serde_json::from_str(body)
		.map_err(|error| ProviderError::Parse(format!("Binance body is not the expected JSON: {error}")))?;
	if response.code != SUCCESS_CODE {
		return Err(ProviderError::NotFound);
	}
	let ads = response.data.unwrap_or_default();
	if ads.is_empty() {
		return Err(ProviderError::NotFound);
	}
	ads.iter()
		.take(ROWS)
		.map(|ad| {
			ad.adv
				.price
				.trim()
				.parse::<Decimal>()
				.map_err(|error| ProviderError::Parse(format!("Binance price `{}`: {error}", ad.adv.price)))
		})
		.collect()
}

pub fn mean(values: &[Decimal]) -> Option<Decimal> {
	if values.is_empty() {
		return None;
	}
	let sum: Decimal = values.iter().sum();
	Some(sum / Decimal::from(values.len() as u64))
}

/// Median; for an even count, the mean of the two central values (not
/// `sorted[n / 2]`).
pub fn median(values: &[Decimal]) -> Option<Decimal> {
	if values.is_empty() {
		return None;
	}
	let mut sorted = values.to_vec();
	sorted.sort();
	let middle = sorted.len() / 2;
	Some(if sorted.len().is_multiple_of(2) {
		(sorted[middle - 1] + sorted[middle]) / Decimal::TWO
	} else {
		sorted[middle]
	})
}

/// Hash over the sorted prices + side: identical books hash identically,
/// so the scheduler can answer `NoChange`.
fn book_hash(side: TradeSide, prices: &[Decimal]) -> String {
	let mut sorted: Vec<String> = prices.iter().map(|price| price.normalize().to_string()).collect();
	sorted.sort();
	format!("{}|{}", side.as_str(), sorted.join(","))
}

fn summarise(side: TradeSide, prices: Vec<Decimal>, ctx: &FetchContext, trans_amount: &str) -> Result<RawRate, ProviderError> {
	let average = mean(&prices).ok_or(ProviderError::NotFound)?;
	let middle = median(&prices).ok_or(ProviderError::NotFound)?;
	// Continuous market: publication time = observation time (second precision).
	let published_at = ctx.now.with_nanosecond(0).unwrap_or(ctx.now);
	Ok(RawRate {
		currency: ASSET.to_string(),
		trade_side: side,
		rate: average,
		inverted_rate: None,
		published_at,
		source_hash: book_hash(side, &prices),
		raw: json!({
			"trade_type": trade_type(side),
			"trade_side": side.as_str(),
			"average": average.to_string(),
			"median": middle.to_string(),
			"sample_size": prices.len(),
			"prices": prices.iter().map(Decimal::to_string).collect::<Vec<_>>(),
			"trans_amount": trans_amount,
			"rows": ROWS,
		}),
	})
}

#[async_trait]
impl ExchangeProvider for BinanceP2pProvider {
	fn metadata(&self) -> ProviderMetadata {
		ProviderMetadata {
			code:          CODE.to_string(),
			slug:          "binance".to_string(),
			display_name:  "Binance P2P".to_string(),
			name:          "Binance P2P (USDT/VES)".to_string(),
			description:   "USDT price in Binance's P2P market for Venezuela — parallel-dollar reference (buy/sell)."
				.to_string(),
			country_code:  "VE".to_string(),
			kind:          ProviderKind::P2P,
			base_currency: FIAT.to_string(),
			base_url:      Some(ENDPOINT.to_string()),
		}
	}

	fn supported_currencies(&self) -> Vec<CurrencyCode> {
		vec![ASSET.to_string()]
	}

	fn schedule_hint(&self) -> ScheduleHint {
		ScheduleHint { cron: "0 */30 * * * *".to_string(), timezone: "America/Caracas".to_string() }
	}

	async fn fetch(&self, ctx: &FetchContext) -> Result<Vec<RawRate>, ProviderError> {
		let buy = self.fetch_side(TradeSide::Buy, ctx).await?;
		let sell = self.fetch_side(TradeSide::Sell, ctx).await?;

		// Publish only the sides whose book changed.
		let changed: Vec<RawRate> = [buy, sell]
			.into_iter()
			.filter(|rate| {
				ctx.previous_hashes.get(&source_hash_key(&rate.currency, rate.trade_side)) != Some(&rate.source_hash)
			})
			.collect();
		if changed.is_empty() {
			return Err(ProviderError::NoChange);
		}
		Ok(changed)
	}

	fn parse_bulk(&self, _source: BulkSource) -> Result<Vec<RawRate>, ProviderError> {
		Err(ProviderError::InvalidBulkFormat("Binance P2P has no historical export".to_string()))
	}

	fn allow_live_fetch(&self) -> bool {
		false
	}

	fn trade_sides(&self) -> Vec<TradeSide> {
		vec![TradeSide::Buy, TradeSide::Sell]
	}

	fn cache_ttl_hint(&self) -> Option<Duration> {
		Some(POLL_INTERVAL)
	}

	fn average_currency(&self, currency: &str) -> String {
		if currency.eq_ignore_ascii_case(ASSET) {
			"USD".to_string()
		} else {
			currency.to_string()
		}
	}
}

#[cfg(test)]
mod tests {
	use std::collections::HashMap;
	use std::str::FromStr;

	use axum::http::StatusCode;
	use chrono::{DateTime, Utc};

	use super::*;
	use crate::providers::mock_http;

	const BUY_SAMPLE: &str = include_str!("../../../tests/fixtures/ve/binance_p2p/search_buy.json");
	const SELL_SAMPLE: &str = include_str!("../../../tests/fixtures/ve/binance_p2p/search_sell.json");

	fn dec(value: &str) -> Decimal {
		Decimal::from_str(value).unwrap()
	}

	fn context() -> FetchContext {
		let mut ctx = FetchContext::new(Duration::from_secs(5), "test");
		ctx.now = DateTime::parse_from_rfc3339("2026-10-02T22:03:17.123Z").unwrap().with_timezone(&Utc);
		ctx
	}

	#[test]
	fn mean_and_median_use_decimal() {
		let values = [dec("1.1"), dec("2.2"), dec("3.3")];
		assert_eq!(mean(&values), Some(dec("2.2")));
		assert_eq!(median(&values), Some(dec("2.2")));
		assert_eq!(mean(&[]), None);
		assert_eq!(median(&[]), None);
	}

	#[test]
	fn even_median_averages_the_two_central_values() {
		let values = [dec("4"), dec("1"), dec("3"), dec("2")];
		// sorted = 1,2,3,4 → (2 + 3) / 2, not sorted[2] = 3.
		assert_eq!(median(&values), Some(dec("2.5")));
	}

	#[test]
	fn parses_captured_books() {
		let buy = parse_prices(BUY_SAMPLE).unwrap();
		let sell = parse_prices(SELL_SAMPLE).unwrap();
		assert_eq!(buy.len(), 20);
		assert_eq!(sell.len(), 20);
		// Captured 2026-10-02 with transAmount = 10000 VES.
		assert_eq!(mean(&buy), Some(dec("977.76805")));
		assert_eq!(median(&buy), Some(dec("977.945")));
		assert_eq!(mean(&sell), Some(dec("970.54595")));
		assert_eq!(median(&sell), Some(dec("970.460")));
		assert!(mean(&buy) > mean(&sell), "ask above bid");
	}

	#[test]
	fn parse_errors_follow_the_spec() {
		assert!(matches!(parse_prices("<html>Access denied</html>"), Err(ProviderError::Parse(_))));
		assert!(matches!(parse_prices(r#"{"code":"000002","data":null}"#), Err(ProviderError::NotFound)));
		assert!(matches!(parse_prices(r#"{"code":"000000","data":[]}"#), Err(ProviderError::NotFound)));
		assert!(matches!(
			parse_prices(r#"{"code":"000000","data":[{"adv":{"price":"n/a"}}]}"#),
			Err(ProviderError::Parse(_))
		));
	}

	#[test]
	fn more_than_twenty_ads_are_truncated() {
		let ads: Vec<String> = (0..21).map(|index| format!(r#"{{"adv":{{"price":"{}"}}}}"#, 900 + index)).collect();
		let body = format!(r#"{{"code":"000000","data":[{}]}}"#, ads.join(","));
		assert_eq!(parse_prices(&body).unwrap().len(), ROWS);
	}

	#[test]
	fn book_hash_ignores_order_and_scale() {
		let a = book_hash(TradeSide::Buy, &[dec("2.0"), dec("1")]);
		let b = book_hash(TradeSide::Buy, &[dec("1.00"), dec("2")]);
		assert_eq!(a, b);
		assert_ne!(a, book_hash(TradeSide::Sell, &[dec("1"), dec("2")]));
	}

	#[test]
	fn payload_has_the_sixteen_fixed_fields() {
		let payload = search_payload("SELL", "10000");
		let object = payload.as_object().unwrap();
		// The spec calls it "16 campos" but its own example lists 17 keys.
		assert_eq!(object.len(), 17);
		assert_eq!(payload["tradeType"], "SELL");
		assert_eq!(payload["transAmount"], "10000", "string, not number");
		assert_eq!(payload["filterType"], "tradable");
		assert_eq!(payload["rows"], 20);
	}

	#[tokio::test]
	async fn fetch_publishes_both_sides_and_skips_unchanged_ones() {
		let (url, recorded) = mock_http::serve(StatusCode::OK, BUY_SAMPLE, vec![]).await;
		let provider = BinanceP2pProvider::with_endpoint(url, "10000");

		let rates = provider.fetch(&context()).await.unwrap();
		assert_eq!(rates.iter().map(|rate| rate.trade_side).collect::<Vec<_>>(), vec![TradeSide::Buy, TradeSide::Sell]);
		assert_eq!(rates[0].published_at.to_rfc3339(), "2026-10-02T22:03:17+00:00");
		assert_eq!(rates[0].raw["median"], "977.945");
		assert_eq!(rates[0].raw["sample_size"], 20);
		let request = recorded.lock().unwrap().clone().unwrap();
		assert_eq!(request.headers["content-type"], "application/json");
		assert!(request.headers["user-agent"].to_str().unwrap().starts_with("Mozilla/5.0"));

		// Buy book already stored → only Sell would be published…
		let mut ctx = context();
		ctx.previous_hashes = HashMap::from([(source_hash_key("USDT", TradeSide::Buy), rates[0].source_hash.clone())]);
		let changed = provider.fetch(&ctx).await.unwrap();
		assert_eq!(changed.len(), 1);
		assert_eq!(changed[0].trade_side, TradeSide::Sell);

		// …and with both stored, NoChange.
		ctx.previous_hashes.insert(source_hash_key("USDT", TradeSide::Sell), changed[0].source_hash.clone());
		assert!(matches!(provider.fetch(&ctx).await, Err(ProviderError::NoChange)));
	}

	#[tokio::test]
	async fn fetch_maps_rate_limit_waf_and_html() {
		let (url, _) = mock_http::serve(StatusCode::TOO_MANY_REQUESTS, "", vec![("retry-after", "120")]).await;
		assert!(matches!(
			BinanceP2pProvider::with_endpoint(url, "10000").fetch(&context()).await,
			Err(ProviderError::RateLimited { retry_after_s: 120 })
		));

		let (url, _) = mock_http::serve(StatusCode::FORBIDDEN, "<html>blocked</html>", vec![]).await;
		assert!(matches!(
			BinanceP2pProvider::with_endpoint(url, "10000").fetch(&context()).await,
			Err(ProviderError::SchemaChanged(_))
		));

		let (url, _) = mock_http::serve(StatusCode::OK, "<html>captcha</html>", vec![]).await;
		assert!(matches!(
			BinanceP2pProvider::with_endpoint(url, "10000").fetch(&context()).await,
			Err(ProviderError::Parse(_))
		));
	}

	#[test]
	fn provider_never_fetches_from_requests() {
		let provider = BinanceP2pProvider::with_endpoint("http://unused", "10000");
		assert!(!provider.allow_live_fetch());
		assert_eq!(provider.default_trade_side(), TradeSide::Buy);
		assert_eq!(provider.cache_ttl_hint(), Some(POLL_INTERVAL));
	}

	/// Real upstream call; opt-in with `LIVE_PROVIDER_TESTS=1`.
	#[tokio::test]
	async fn live_fetch() {
		if std::env::var("LIVE_PROVIDER_TESTS").as_deref() != Ok("1") {
			return;
		}
		let rates = BinanceP2pProvider::new().fetch(&FetchContext::new(Duration::from_secs(20), "test")).await.unwrap();
		assert_eq!(rates.len(), 2);
		println!(
			"Binance live: {:?}",
			rates.iter().map(|rate| (rate.trade_side.as_str(), rate.rate.to_string(), rate.raw["median"].clone())).collect::<Vec<_>>()
		);
	}
}
