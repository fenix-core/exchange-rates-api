// src/v1/stateless_tests.rs
//
// Stateless deployment (no Postgres): every route must still answer by
// fetching live, bounded by the cache. Runs without external services.

use std::sync::Arc;

use axum::http::StatusCode;
use rust_decimal::Decimal;
use serde_json::Value as JsonValue;

use crate::app_state::AppState;
use crate::cache::{Cache, InMemoryCache};
use crate::providers::mock_http;
use crate::providers::ve::binance_p2p::BinanceP2pProvider;
use crate::providers::ve::dolar_promedio::DolarPromedioProvider;
use crate::providers::{ExchangeProvider, ProviderError, ProviderRegistry};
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
