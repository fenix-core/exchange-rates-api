// src/v1/stateless_tests.rs
//
// Stateless deployment (no Postgres): every route must still answer by
// fetching live, bounded by the cache. Runs without external services.

use std::sync::Arc;

use axum::http::StatusCode;
use chrono::{DateTime, TimeZone, Utc};
use rust_decimal::Decimal;
use serde_json::Value as JsonValue;

use crate::app_state::AppState;
use crate::cache::{Cache, InMemoryCache};
use crate::providers::mock_http;
use crate::providers::ve::bcv::BcvProvider;
use crate::providers::ve::binance_p2p::BinanceP2pProvider;
use crate::providers::ve::dolar_promedio::DolarPromedioProvider;
use crate::providers::{
	BulkSource, CurrencyCode, ExchangeProvider, FetchContext, ProviderError, ProviderMetadata, ProviderRegistry, RawRate,
	ScheduleHint, ValidityWindow,
};
use crate::test_support::*;

const BINANCE_BUY: &str = include_str!("../../tests/fixtures/ve/binance_p2p/search_buy.json");

fn stateless(providers: Vec<Arc<dyn ExchangeProvider>>) -> AppState {
	AppState::new(None, Cache::InMemory(InMemoryCache::new()), ProviderRegistry::from_providers(providers))
}

async fn binance(status: StatusCode) -> Arc<dyn ExchangeProvider> {
	let (url, _) = mock_http::serve(status, BINANCE_BUY, vec![]).await;
	Arc::new(BinanceP2pProvider::with_endpoint(url, "10000"))
}

/// BCV that answers exactly once: a second upstream call would fail, so a
/// second successful response proves it came from the cache.
fn bcv_once() -> Arc<dyn ExchangeProvider> {
	ScriptedProvider::new(BCV, vec![Ok(bcv_publication("866.5612", chrono::Utc::now() - chrono::Duration::hours(1)))])
}

fn decimal(value: &JsonValue) -> Decimal {
	dec_field(value)
}

#[tokio::test]
async fn binance_is_fetched_live_without_persistence() {
	let state = stateless(vec![binance(StatusCode::OK).await]);
	let (status, buy) = get_json(state.clone(), "/v1/ve/binance/usdt").await;
	assert_eq!(status, StatusCode::OK, "{buy}");
	assert_eq!(decimal(&buy["rate"]), dec("977.76805"));
	assert_eq!(buy["trade_side"], "buy");
	assert_eq!(decimal(&buy["median_rate"]), dec("977.945"));
	assert_eq!(buy["sample_size"], 20);

	let (status, sell) = get_json(state.clone(), "/v1/ve/binance/usdt?trade_side=sell").await;
	assert_eq!(status, StatusCode::OK);
	assert_eq!(sell["trade_side"], "sell");

	let (status, list) = get_json(state, "/v1/ve/binance").await;
	assert_eq!(status, StatusCode::OK);
	assert!(list["rates"]["USDT"].is_object());
}

#[tokio::test]
async fn average_is_computed_live_without_persistence() {
	let state = stateless(vec![bcv_once(), binance(StatusCode::OK).await, Arc::new(DolarPromedioProvider)]);
	let (status, body) = get_json(state.clone(), "/v1/ve/promedio/usd").await;
	assert_eq!(status, StatusCode::OK, "{body}");
	// (866.5612 + 977.76805) / 2
	assert_eq!(decimal(&body["rate"]), dec("922.164625"));
	let sources = body["contributing_sources"]["sources"].as_array().unwrap();
	assert_eq!(sources.len(), 2);
	assert!(sources.iter().any(|source| source["provider_code"] == "ve_binance_p2p" && source["currency"] == "USDT"));

	// The list route answers too, and BCV is not fetched again (cached).
	let (status, list) = get_json(state.clone(), "/v1/ve/promedio").await;
	assert_eq!(status, StatusCode::OK, "{list}");
	let (status, bcv) = get_json(state, "/v1/ve/bcv/usd").await;
	assert_eq!(status, StatusCode::OK, "served from cache: {bcv}");
}

#[tokio::test]
async fn average_needs_two_sources() {
	let failing_bcv = ScriptedProvider::new(BCV, vec![Err(ProviderError::NotFound)]);
	let state = stateless(vec![failing_bcv, binance(StatusCode::OK).await, Arc::new(DolarPromedioProvider)]);
	let (status, body) = get_json(state, "/v1/ve/promedio/usd").await;
	assert_eq!(status, StatusCode::BAD_GATEWAY, "{body}");
	assert!(body["detail"].as_str().unwrap().contains("at least 2 sources"));
}

#[tokio::test]
async fn average_parameter_and_alias_work_without_persistence() {
	let state = stateless(vec![bcv_once(), binance(StatusCode::OK).await, Arc::new(DolarPromedioProvider)]);
	let (status, usd) = get_json(state.clone(), "/v1/ve/bcv/usd?promedio=true").await;
	assert_eq!(status, StatusCode::OK, "{usd}");
	assert_eq!(decimal(&usd["average"]["rate"]), dec("922.164625"));
	let (status, alias) = get_json(state, "/v1/ve/average/usd").await;
	assert_eq!(status, StatusCode::OK);
	assert_eq!(decimal(&alias["rate"]), dec("922.164625"));
}



// =====================================================================
// Rate in force vs next (BCV publishes Monday's rate on Friday)
// =====================================================================

/// Scripted BCV with the real BCV validity semantics (valid from 08:00
/// Caracas on the value date carried in `published_at`).
struct ValueDatedBcv {
	scripted: Arc<ScriptedProvider>,
	real:     BcvProvider,
}

#[async_trait::async_trait]
impl ExchangeProvider for ValueDatedBcv {
	fn metadata(&self) -> ProviderMetadata {
		self.scripted.metadata()
	}

	fn supported_currencies(&self) -> Vec<CurrencyCode> {
		self.scripted.supported_currencies()
	}

	fn schedule_hint(&self) -> ScheduleHint {
		self.scripted.schedule_hint()
	}

	async fn fetch(&self, ctx: &FetchContext) -> Result<Vec<RawRate>, ProviderError> {
		assert!(ctx.include_history, "stateless fetches ask for history");
		self.scripted.fetch(ctx).await
	}

	fn validity_window(&self, published_at: DateTime<Utc>) -> ValidityWindow {
		self.real.validity_window(published_at)
	}

	fn parse_bulk(&self, source: BulkSource) -> Result<Vec<RawRate>, ProviderError> {
		self.scripted.parse_bulk(source)
	}
}

fn caracas_midnight(days_from_today: i64) -> DateTime<Utc> {
	let caracas: chrono_tz::Tz = "America/Caracas".parse().unwrap();
	let day = (Utc::now().with_timezone(&caracas) + chrono::Duration::days(days_from_today)).date_naive();
	caracas.from_local_datetime(&day.and_hms_opt(0, 0, 0).unwrap()).unwrap().with_timezone(&Utc)
}

fn eight_caracas(days_from_today: i64) -> DateTime<Utc> {
	caracas_midnight(days_from_today) + chrono::Duration::hours(8)
}

/// Value dates: 3 days ago (previous), yesterday (in force) and, when
/// `with_next`, tomorrow (published ahead). Every fetch returns them all.
fn bcv_timeline(with_next: bool) -> Arc<dyn ExchangeProvider> {
	let mut rates = vec![raw_rate("USD", "860.10", caracas_midnight(-3)), raw_rate("USD", "866.5612", caracas_midnight(-1))];
	if with_next {
		rates.push(raw_rate("USD", "871.3689", caracas_midnight(1)));
	}
	Arc::new(ValueDatedBcv { scripted: ScriptedProvider::new(BCV, (0..6).map(|_| Ok(rates.clone())).collect()), real: BcvProvider::new() })
}

fn instant(value: &JsonValue) -> DateTime<Utc> {
	DateTime::parse_from_rfc3339(value.as_str().unwrap_or_else(|| panic!("instant expected, got {value}"))).unwrap().with_timezone(&Utc)
}

#[tokio::test]
async fn bcv_serves_the_rate_in_force_not_the_one_published_ahead() {
	let state = stateless(vec![bcv_timeline(true)]);
	let (status, usd) = get_json(state.clone(), "/v1/ve/bcv/usd").await;
	assert_eq!(status, StatusCode::OK, "{usd}");
	assert_eq!(decimal(&usd["rate"]), dec("866.5612"));
	assert_eq!(decimal(&usd["previous_rate"]), dec("860.10"));
	assert_eq!(usd["status"], ">");
	assert_eq!(instant(&usd["valid_from"]), eight_caracas(-1));
	assert_eq!(instant(&usd["valid_until"]), eight_caracas(1));
	assert_eq!(instant(&usd["next_valid_from"]), eight_caracas(1));
	assert_eq!(usd["value_date"], caracas_midnight(-1).with_timezone(&chrono_tz::America::Caracas).date_naive().to_string());

	let (status, next) = get_json(state, "/v1/ve/bcv/usd?next=true").await;
	assert_eq!(status, StatusCode::OK, "{next}");
	assert_eq!(decimal(&next["rate"]), dec("871.3689"));
	assert_eq!(decimal(&next["previous_rate"]), dec("866.5612"), "compared with the rate in force");
	assert_eq!(instant(&next["valid_from"]), eight_caracas(1));
	assert!(next.get("next_valid_from").is_none(), "{next}");
}

#[tokio::test]
async fn bcv_next_is_not_found_until_published() {
	let state = stateless(vec![bcv_timeline(false)]);
	let (status, usd) = get_json(state.clone(), "/v1/ve/bcv/usd").await;
	assert_eq!(status, StatusCode::OK);
	assert!(usd.get("next_valid_from").is_none() && usd.get("valid_until").is_none(), "{usd}");
	let (status, body) = get_json(state, "/v1/ve/bcv/usd?next=true").await;
	assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
}

#[tokio::test]
async fn average_uses_the_rate_in_force_and_next_on_request() {
	let state = stateless(vec![bcv_timeline(true), binance(StatusCode::OK).await, Arc::new(DolarPromedioProvider)]);

	let (status, current) = get_json(state.clone(), "/v1/ve/promedio/usd").await;
	assert_eq!(status, StatusCode::OK, "{current}");
	// (866.5612 + 977.76805) / 2 — not Monday's 871.3689.
	assert_eq!(decimal(&current["rate"]), dec("922.164625"));
	assert_eq!(instant(&current["next_valid_from"]), eight_caracas(1), "announces when BCV's next rate applies");
	assert_eq!(instant(&current["valid_until"]), eight_caracas(1));

	let (status, next) = get_json(state.clone(), "/v1/ve/promedio/usd?next=true").await;
	assert_eq!(status, StatusCode::OK, "{next}");
	// (871.3689 + 977.76805) / 2 — Binance has no "next": its current rate counts.
	assert_eq!(decimal(&next["rate"]), dec("924.568475"));
	assert_eq!(decimal(&next["previous_rate"]), dec("922.164625"), "compared with the average in force");
	assert_eq!(next["status"], ">");
	assert_eq!(instant(&next["valid_from"]), eight_caracas(1));
	let sources = next["contributing_sources"]["sources"].as_array().unwrap();
	let selection = |code: &str| sources.iter().find(|source| source["provider_code"] == code).unwrap()["selection"].clone();
	assert_eq!(selection("ve_bcv"), "next");
	assert_eq!(selection("ve_binance_p2p"), "current");

	// `?promedio=true` on BCV's route follows the same selection.
	let (status, bcv_next) = get_json(state, "/v1/ve/bcv/usd?next=true&promedio=true").await;
	assert_eq!(status, StatusCode::OK, "{bcv_next}");
	assert_eq!(decimal(&bcv_next["average"]["rate"]), dec("924.568475"));
}

#[tokio::test]
async fn average_next_is_not_found_when_no_source_has_one() {
	let state = stateless(vec![bcv_timeline(false), binance(StatusCode::OK).await, Arc::new(DolarPromedioProvider)]);
	let (status, body) = get_json(state, "/v1/ve/promedio/usd?next=true").await;
	assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
}
