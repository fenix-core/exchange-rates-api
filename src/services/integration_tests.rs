// src/services/integration_tests.rs
//
// `#[sqlx::test]` suite covering the full rate pipeline against a real
// Postgres: provider fetch → persist (scheduler job runner) → cache → serve
// (Axum router). Each test gets a fresh database with every migration (and
// therefore the VE seeds) applied.
//
// Ignored by default because they need a running Postgres. Run with:
//
//   DATABASE_URL=postgres://postgres:postgres@localhost:5432/postgres \
//     cargo test -- --ignored
//
// The cluster must first be bootstrapped with `.github/ci/test-db-roles.sql`
// (project roles + `search_path`). CI does this in the `integration` job.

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
	BulkSource, CurrencyCode, ExchangeProvider, FetchContext, ProviderError, ProviderKind,
	ProviderMetadata, ProviderRegistry, RawRate, ScheduleHint,
};
use crate::repository::{currencies_repo, providers_repo, rates_repo};
use crate::routes::build_router;
use crate::scheduler::job::{run_fetch_with_retry, FetchRunOutcome};
use crate::services::rate_service;

const BCV: &str = "ve_bcv";
const BCV_CURRENCIES: &[&str] = &["USD", "EUR", "CNY", "RUB", "TRY"];



// =====================================================================
// Fixtures
// =====================================================================

/// Provider double that replays a scripted sequence of fetch results and
/// then reports `NotFound` forever.
struct ScriptedProvider {
	code:      &'static str,
	responses: Mutex<VecDeque<Result<Vec<RawRate>, ProviderError>>>,
}

impl ScriptedProvider {
	fn new(code: &'static str, responses: Vec<Result<Vec<RawRate>, ProviderError>>) -> Arc<Self> {
		Arc::new(Self { code, responses: Mutex::new(responses.into()) })
	}
}

#[async_trait]
impl ExchangeProvider for ScriptedProvider {
	fn metadata(&self) -> ProviderMetadata {
		ProviderMetadata {
			code:          self.code.to_string(),
			name:          "Scripted test provider".to_string(),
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

	async fn fetch(&self, _ctx: &FetchContext) -> Result<Vec<RawRate>, ProviderError> {
		self.responses
			.lock()
			.unwrap()
			.pop_front()
			.unwrap_or(Err(ProviderError::NotFound))
	}

	fn parse_bulk(&self, _source: BulkSource) -> Result<Vec<RawRate>, ProviderError> {
		Err(ProviderError::InvalidBulkFormat("not supported".to_string()))
	}
}

fn dec(value: &str) -> Decimal {
	Decimal::from_str(value).unwrap()
}

fn at(rfc3339: &str) -> DateTime<Utc> {
	DateTime::parse_from_rfc3339(rfc3339).unwrap().with_timezone(&Utc)
}

fn raw_rate(currency: &str, rate: &str, published_at: DateTime<Utc>) -> RawRate {
	RawRate {
		currency:      currency.to_string(),
		rate:          dec(rate),
		inverted_rate: None,
		published_at,
		source_hash:   format!("{currency}|{rate}|{}", published_at.to_rfc3339()),
		raw:           json!({ "fixture": true }),
	}
}

/// One full BCV publication: every supported currency at `base + index`.
fn bcv_publication(base: &str, published_at: DateTime<Utc>) -> Vec<RawRate> {
	BCV_CURRENCIES
		.iter()
		.enumerate()
		.map(|(index, currency)| {
			let rate = dec(base) + Decimal::from(index as i64);
			raw_rate(currency, &rate.to_string(), published_at)
		})
		.collect()
}

fn state_with(pool: PgPool, providers: Vec<Arc<dyn ExchangeProvider>>) -> AppState {
	AppState::new(
		Some(pool),
		Cache::InMemory(InMemoryCache::new()),
		ProviderRegistry::from_providers(providers),
	)
}

/// Zero-delay retry policy so failure paths do not sleep for minutes.
async fn fast_retry_policy(pool: &PgPool, code: &str, max_attempts: u16) {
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

async fn ids(pool: &PgPool, provider: &str, currency: &str) -> (i64, i64) {
	let providers_id = providers_repo::find_id_by_code(pool, provider).await.unwrap().unwrap();
	let currencies_id = currencies_repo::find_id_by_code(pool, currency).await.unwrap().unwrap();
	(providers_id, currencies_id)
}

/// Parse a Decimal-as-string JSON field. Postgres returns `NUMERIC(28,12)`
/// with its full scale (`"36.425000000000"`), so compare by value.
fn dec_field(value: &JsonValue) -> Decimal {
	dec(value.as_str().unwrap_or_else(|| panic!("expected decimal string, got {value}")))
}

async fn get_json(state: AppState, uri: &str) -> (StatusCode, JsonValue) {
	let response = build_router(state)
		.oneshot(Request::builder().uri(uri).body(Body::empty()).unwrap())
		.await
		.unwrap();
	let status = response.status();
	let bytes = axum::body::to_bytes(response.into_body(), usize::MAX).await.unwrap();
	(status, serde_json::from_slice(&bytes).unwrap())
}



// =====================================================================
// Repository + service
// =====================================================================

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires Postgres (DATABASE_URL)"]
async fn insert_rate_is_idempotent_and_history_is_chronological(pool: PgPool) {
	let (providers_id, usd) = ids(&pool, BCV, "USD").await;
	let (_, ves) = ids(&pool, BCV, "VES").await;

	let first = rates_repo::InsertRate::new(providers_id, usd, ves, dec("36.10"), at("2026-05-04T20:00:00Z"));
	let second = rates_repo::InsertRate::new(providers_id, usd, ves, dec("36.20"), at("2026-05-05T20:00:00Z"));

	assert!(rates_repo::insert_rate(&pool, first.clone()).await.unwrap().is_some());
	assert!(rates_repo::insert_rate(&pool, first).await.unwrap().is_none(), "duplicate must be a no-op");
	assert!(rates_repo::insert_rate(&pool, second).await.unwrap().is_some());

	let history = rates_repo::history_range(&pool, providers_id, usd, None, None).await.unwrap();
	let values: Vec<Decimal> = history.iter().map(|row| row.rate).collect();
	assert_eq!(values, vec![dec("36.10"), dec("36.20")]);

	let bounded = rates_repo::history_range(
			&pool, providers_id, usd, Some(at("2026-05-05T00:00:00Z")), None,
		)
		.await
		.unwrap();
	assert_eq!(bounded.len(), 1);
	assert_eq!(bounded[0].rate, dec("36.20"));
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires Postgres (DATABASE_URL)"]
async fn current_rate_compares_against_previous_publication(pool: PgPool) {
	let (providers_id, usd) = ids(&pool, BCV, "USD").await;

	assert!(rate_service::current_rate(&pool, providers_id, usd).await.unwrap().is_none());

	let rates = vec![
		raw_rate("USD", "36.1830", at("2026-05-04T20:00:00Z")),
		raw_rate("USD", "36.4250", at("2026-05-05T20:00:00Z")),
	];
	assert_eq!(rate_service::persist_raw_rates(&pool, providers_id, &rates).await.unwrap(), 2);

	let current = rate_service::current_rate(&pool, providers_id, usd).await.unwrap().unwrap();
	assert_eq!(current.latest.rate, dec("36.4250"));

	let response = current.to_response("BCV", "VES", "USD");
	assert_eq!(response.previous_rate, Some(dec("36.1830")));
	assert_eq!(response.amount_difference, Some(dec("0.2420")));
	assert_eq!(response.percent_difference, Some(dec("0.6688")));
	assert_eq!(response.status.as_deref(), Some(">"));
	assert!(response.inverted_rate.is_some(), "inverted rate computed when the provider omits it");
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires Postgres (DATABASE_URL)"]
async fn persist_raw_rates_applies_provider_validity_rule(pool: PgPool) {
	let (providers_id, usd) = ids(&pool, BCV, "USD").await;

	// Monday 2026-05-04 16:00 Caracas (UTC-4) → BCV seed rule makes it valid
	// from Tuesday 08:00 Caracas.
	let rates = vec![raw_rate("USD", "36.42", at("2026-05-04T20:00:00Z"))];
	rate_service::persist_raw_rates(&pool, providers_id, &rates).await.unwrap();

	let row = rates_repo::latest_rate(&pool, providers_id, usd).await.unwrap().unwrap();
	assert_eq!(row.published_at, at("2026-05-04T20:00:00Z"));
	assert_eq!(row.valid_from, at("2026-05-05T12:00:00Z"));
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires Postgres (DATABASE_URL)"]
async fn persist_raw_rates_skips_unknown_currencies(pool: PgPool) {
	let (providers_id, _) = ids(&pool, BCV, "USD").await;
	let rates = vec![
		raw_rate("USD", "36.42", at("2026-05-04T20:00:00Z")),
		raw_rate("XXX", "1.00", at("2026-05-04T20:00:00Z")),
	];
	assert_eq!(rate_service::persist_raw_rates(&pool, providers_id, &rates).await.unwrap(), 1);
}



// =====================================================================
// Scheduler job runner
// =====================================================================

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires Postgres (DATABASE_URL)"]
async fn scheduled_fetch_persists_rates_and_invalidates_cache(pool: PgPool) {
	let provider = ScriptedProvider::new(BCV, vec![Ok(bcv_publication("36", at("2026-05-04T20:00:00Z")))]);
	let state = state_with(pool.clone(), vec![provider]);
	let cache_key = rate_service::cache_key_all(BCV);
	state.cache.set(&cache_key, "stale").await.unwrap();

	let outcome = run_fetch_with_retry(&state, BCV).await;
	assert!(matches!(outcome, FetchRunOutcome::Success { rates_inserted: 5 }), "{outcome:?}");
	assert_eq!(state.cache.get(&cache_key).await.unwrap(), None, "stale payload dropped");

	let results: Vec<(String, Option<i32>)> = sqlx::query_as(
		"SELECT fetch_result::TEXT, rates_inserted FROM rate_fetch_attempts ORDER BY attempt_n",
	)
	.fetch_all(&pool)
	.await
	.unwrap();
	assert_eq!(results, vec![("success".to_string(), Some(5))]);
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires Postgres (DATABASE_URL)"]
async fn scheduled_fetch_retries_then_reports_failure(pool: PgPool) {
	fast_retry_policy(&pool, BCV, 2).await;
	let provider = ScriptedProvider::new(
		BCV,
		vec![
			Err(ProviderError::Parse("garbled".to_string())),
			Err(ProviderError::SchemaChanged("HTTP 503".to_string())),
		],
	);
	let state = state_with(pool.clone(), vec![provider]);

	let outcome = run_fetch_with_retry(&state, BCV).await;
	match outcome {
		FetchRunOutcome::FailedAfterRetries { final_error } => assert!(final_error.contains("HTTP 503")),
		other => panic!("unexpected outcome {other:?}"),
	}

	let results: Vec<(i16, String)> = sqlx::query_as(
		"SELECT attempt_n, fetch_result::TEXT FROM rate_fetch_attempts ORDER BY attempt_n",
	)
	.fetch_all(&pool)
	.await
	.unwrap();
	assert_eq!(results, vec![(1, "failed".to_string()), (2, "failed".to_string())]);
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires Postgres (DATABASE_URL)"]
async fn scheduled_fetch_recovers_on_second_attempt(pool: PgPool) {
	fast_retry_policy(&pool, BCV, 3).await;
	let provider = ScriptedProvider::new(
		BCV,
		vec![
			Err(ProviderError::Parse("garbled".to_string())),
			Ok(bcv_publication("36", at("2026-05-04T20:00:00Z"))),
		],
	);
	let state = state_with(pool.clone(), vec![provider]);

	let outcome = run_fetch_with_retry(&state, BCV).await;
	assert!(matches!(outcome, FetchRunOutcome::Success { rates_inserted: 5 }), "{outcome:?}");
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires Postgres (DATABASE_URL)"]
async fn scheduled_fetch_skips_unregistered_provider(pool: PgPool) {
	let state = state_with(pool, vec![]);
	assert!(matches!(
		run_fetch_with_retry(&state, BCV).await,
		FetchRunOutcome::SkippedProviderNotRegistered
	));
}



// =====================================================================
// End to end: fetch → persist → cache → serve
// =====================================================================

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires Postgres (DATABASE_URL)"]
async fn fetch_persist_cache_serve(pool: PgPool) {
	let provider = ScriptedProvider::new(
		BCV,
		vec![
			Ok(bcv_publication("36.1830", at("2026-05-04T20:00:00Z"))),
			Ok(bcv_publication("36.4250", at("2026-05-05T20:00:00Z"))),
		],
	);
	let state = state_with(pool.clone(), vec![provider]);

	// Two scheduler ticks → two publications persisted.
	for _ in 0..2 {
		let outcome = run_fetch_with_retry(&state, BCV).await;
		assert!(matches!(outcome, FetchRunOutcome::Success { rates_inserted: 5 }), "{outcome:?}");
	}

	// Serve from DB: change fields come from the service.
	let (status, body) = get_json(state.clone(), "/v1/ve/bcv/usd").await;
	assert_eq!(status, StatusCode::OK);
	assert_eq!(body["currency"], "USD");
	assert_eq!(dec_field(&body["rate"]), dec("36.4250"));
	assert_eq!(dec_field(&body["previous_rate"]), dec("36.1830"));
	assert_eq!(dec_field(&body["amount_difference"]), dec("0.2420"));
	assert_eq!(dec_field(&body["percent_difference"]), dec("0.6688"));
	assert_eq!(body["status"], ">");

	// The DB read populated the shared all-rates cache entry.
	let cached = state.cache.get(&rate_service::cache_key_all(BCV)).await.unwrap();
	let cached: JsonValue = serde_json::from_str(&cached.expect("cache populated")).unwrap();
	assert_eq!(dec_field(&cached["rates"]["EUR"]["rate"]), dec("37.4250"));

	// Wipe the DB: the next request must still be served from cache.
	sqlx::query("DELETE FROM rates").execute(&pool).await.unwrap();
	let (status, body) = get_json(state, "/v1/ve/bcv").await;
	assert_eq!(status, StatusCode::OK);
	assert_eq!(body["rates"].as_object().unwrap().len(), BCV_CURRENCIES.len());
	assert_eq!(dec_field(&body["rates"]["TRY"]["previous_rate"]), dec("40.1830"));
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires Postgres (DATABASE_URL)"]
async fn unsupported_currency_is_problem_json_404(pool: PgPool) {
	let state = state_with(pool, vec![]);
	let response = build_router(state)
		.oneshot(Request::builder().uri("/v1/ve/bcv/jpy").body(Body::empty()).unwrap())
		.await
		.unwrap();
	assert_eq!(response.status(), StatusCode::NOT_FOUND);
	assert_eq!(response.headers()["content-type"], "application/problem+json");
}
