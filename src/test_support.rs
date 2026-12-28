// src/test_support.rs
//
// Shared fixtures for the `#[sqlx::test]` integration suites. Compiled only
// for tests.

#![allow(dead_code)]

use std::collections::VecDeque;
use std::str::FromStr;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use chrono::{DateTime, Utc};
use rust_decimal::Decimal;
use serde_json::{json, Value as JsonValue};
use sqlx::PgPool;
use tower::ServiceExt;

use crate::app_state::AppState;
use crate::cache::{Cache, InMemoryCache};
use crate::providers::{
	CurrencyCode, ExchangeProvider, FetchContext, ProviderDescriptor, RateFetcher, TradeSide, ProviderError, ProviderKind,
	ProviderMetadata, ProviderRegistry, RawRate, ScheduleHint,
};
use crate::repository::{currencies_repo, providers_repo};
use crate::routes::build_router;

pub const BCV: &str = "ve_bcv";
pub const BCV_CURRENCIES: &[&str] = &["USD", "EUR", "CNY", "RUB", "TRY"];


/// Provider double that replays a scripted sequence of fetch results and
/// then reports `NotFound` forever.
pub struct ScriptedProvider {
	code:      &'static str,
	responses: Mutex<VecDeque<Result<Vec<RawRate>, ProviderError>>>,
}

impl ScriptedProvider {
	pub fn new(code: &'static str, responses: Vec<Result<Vec<RawRate>, ProviderError>>) -> Arc<Self> {
		Arc::new(Self { code, responses: Mutex::new(responses.into()) })
	}
}

impl ProviderDescriptor for ScriptedProvider {
	fn metadata(&self) -> ProviderMetadata {
		ProviderMetadata {
			code:          self.code.to_string(),
			slug:          "bcv".to_string(),
			display_name:  "BCV".to_string(),
			name:          "Scripted test provider".to_string(),
			description:   "test".to_string(),
			country_code:  "VE".to_string(),
			kind:          ProviderKind::CentralBank,
			base_currency: "VES".to_string(),
			base_url:      None,
		}
	}

	fn supported_currencies(&self) -> Vec<CurrencyCode> {
		BCV_CURRENCIES.iter().map(|code| code.to_string()).collect()
	}

	fn schedule_hint(&self) -> ScheduleHint {
		ScheduleHint { cron: "0 0 16 * * MON-FRI".to_string(), timezone: "America/Caracas".to_string() }
	}
}

#[async_trait]
impl RateFetcher for ScriptedProvider {
	async fn fetch(&self, _ctx: &FetchContext) -> Result<Vec<RawRate>, ProviderError> {
		self.responses
			.lock()
			.unwrap()
			.pop_front()
			.unwrap_or(Err(ProviderError::NotFound))
	}
}

/// Rate limits count per clock minute, so a test that crosses into the next
/// one sees its counter restart. Waits for a new minute when little is left.
pub async fn avoid_minute_rollover() {
	const NEEDED_SECONDS: i64 = 20;
	let left = 60 - Utc::now().timestamp().rem_euclid(60);
	if left < NEEDED_SECONDS {
		tokio::time::sleep(std::time::Duration::from_secs(left.unsigned_abs())).await;
	}
}

pub fn dec(value: &str) -> Decimal {
	Decimal::from_str(value).unwrap()
}

pub fn at(rfc3339: &str) -> DateTime<Utc> {
	DateTime::parse_from_rfc3339(rfc3339).unwrap().with_timezone(&Utc)
}

pub fn raw_rate(currency: &str, rate: &str, published_at: DateTime<Utc>) -> RawRate {
	RawRate {
		trade_side: TradeSide::Mid,
		currency:      currency.to_string(),
		rate:          dec(rate),
		inverted_rate: None,
		published_at,
		source_hash:   format!("{currency}|{rate}|{}", published_at.to_rfc3339()),
		raw:           json!({ "fixture": true }),
	}
}

/// One full BCV publication: every supported currency at `base + index`.
pub fn bcv_publication(base: &str, published_at: DateTime<Utc>) -> Vec<RawRate> {
	BCV_CURRENCIES
		.iter()
		.enumerate()
		.map(|(index, currency)| {
			let rate = dec(base) + Decimal::from(index as i64);
			raw_rate(currency, &rate.to_string(), published_at)
		})
		.collect()
}

pub fn state_with(pool: PgPool, providers: Vec<Arc<dyn ExchangeProvider>>) -> AppState {
	AppState::new(
		Some(pool),
		Cache::InMemory(InMemoryCache::new()),
		ProviderRegistry::from_providers(providers),
	)
}

/// Zero-delay retry policy so failure paths do not sleep for minutes.
pub async fn fast_retry_policy(pool: &PgPool, code: &str, max_attempts: u16) {
	sqlx::query(
		"UPDATE providers
		 SET retry_policy = jsonb_build_object(
		     'max_attempts', $2::INT, 'base_delay_s', 0, 'max_delay_s', 0, 'jitter', false)
		 WHERE code = $1",
	)
	.bind(code)
	.bind(i32::from(max_attempts))
	.execute(pool)
	.await
	.unwrap();
}

pub async fn ids(pool: &PgPool, provider: &str, currency: &str) -> (i64, i64) {
	let providers_id = providers_repo::find_id_by_code(pool, provider).await.unwrap().unwrap();
	let currencies_id = currencies_repo::find_id_by_code(pool, currency).await.unwrap().unwrap();
	(providers_id, currencies_id)
}

/// Parse a Decimal-as-string JSON field. Postgres returns `NUMERIC(28,12)`
/// with its full scale (`"36.425000000000"`), so compare by value.
pub fn dec_field(value: &JsonValue) -> Decimal {
	dec(value.as_str().unwrap_or_else(|| panic!("expected decimal string, got {value}")))
}

pub async fn get_json(state: AppState, uri: &str) -> (StatusCode, JsonValue) {
	let response = build_router(state)
		.oneshot(Request::builder().uri(uri).body(Body::empty()).unwrap())
		.await
		.unwrap();
	let status = response.status();
	let bytes = axum::body::to_bytes(response.into_body(), usize::MAX).await.unwrap();
	(status, serde_json::from_slice(&bytes).unwrap())
}



/// Make `provider` a plain publication-date source open every day:
/// `calendar_policy` NULL + `immediate` validity. For tests about generic
/// behaviour (history, scheduler firing) that use BCV only as a vehicle.
pub async fn plain_calendar(pool: &PgPool, provider: &str) {
	sqlx::query(
		"UPDATE providers
		 SET calendar_policy = NULL,
		     validity_rule = '{\"type\": \"immediate\", \"timezone\": \"America/Caracas\"}'::jsonb
		 WHERE code = $1",
	)
	.bind(provider)
	.execute(pool)
	.await
	.unwrap();
}

/// Send any request through the real router.
pub async fn send(state: AppState, request: Request<Body>) -> (StatusCode, axum::http::HeaderMap, JsonValue) {
	let response = build_router(state).oneshot(request).await.unwrap();
	let status = response.status();
	let headers = response.headers().clone();
	let bytes = axum::body::to_bytes(response.into_body(), usize::MAX).await.unwrap();
	let body = if bytes.is_empty() { JsonValue::Null } else { serde_json::from_slice(&bytes).unwrap_or(JsonValue::Null) };
	(status, headers, body)
}
