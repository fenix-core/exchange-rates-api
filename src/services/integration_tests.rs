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

use axum::body::Body;
use axum::http::{Request, StatusCode};
use rust_decimal::Decimal;
use serde_json::Value as JsonValue;
use sqlx::PgPool;
use tower::ServiceExt;

use crate::providers::{ProviderError, TradeSide};
use crate::repository::rates_repo;
use crate::routes::build_router;
use crate::scheduler::job::{run_fetch_with_retry, FetchRunOutcome};
use crate::services::rate_service;
use crate::test_support::*;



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

	let history = rates_repo::history_range(&pool, providers_id, usd, TradeSide::Mid, None, None).await.unwrap();
	let values: Vec<Decimal> = history.iter().map(|row| row.rate).collect();
	assert_eq!(values, vec![dec("36.10"), dec("36.20")]);

	let bounded = rates_repo::history_range(
			&pool, providers_id, usd, TradeSide::Mid, Some(at("2026-05-05T00:00:00Z")), None,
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

	assert!(rate_service::current_rate(&pool, providers_id, usd, TradeSide::Mid).await.unwrap().is_none());

	let rates = vec![
		raw_rate("USD", "36.1830", at("2026-05-04T20:00:00Z")),
		raw_rate("USD", "36.4250", at("2026-05-05T20:00:00Z")),
	];
	assert_eq!(rate_service::persist_raw_rates(&pool, providers_id, &rates).await.unwrap(), 2);

	let current = rate_service::current_rate(&pool, providers_id, usd, TradeSide::Mid).await.unwrap().unwrap();
	assert_eq!(current.latest.rate, dec("36.4250"));

	let response = current.to_response("BCV", "VES", "USD", &crate::providers::calendar::CalendarPolicy::permissive(chrono_tz::UTC));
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

	// BCV `value_date` rule: "Fecha Valor: 05/05/2026" is stored as 05/05
	// 00:00 Caracas (04:00Z) and is valid from 08:00 Caracas that day.
	let rates = vec![raw_rate("USD", "36.42", at("2026-05-05T04:00:00Z"))];
	rate_service::persist_raw_rates(&pool, providers_id, &rates).await.unwrap();

	let row = rates_repo::latest_rate(&pool, providers_id, usd, TradeSide::Mid).await.unwrap().unwrap();
	// ADR 0013: the real publication — previous business day (Mon 04/05)
	// at 16:00 Caracas — is stored as `published_at`.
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
	let cache_key = crate::cache::CacheKey::rates(BCV, crate::providers::TradeSide::Mid, rate_service::RateSelection::Current);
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
	let cached = state.cache.get(&crate::cache::CacheKey::rates(BCV, crate::providers::TradeSide::Mid, rate_service::RateSelection::Current)).await.unwrap();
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



// =====================================================================
// History endpoint
// =====================================================================

/// Three USD publications over two Caracas days + one in the next month,
/// on a plain publication-date provider (several per day allowed).
async fn seed_usd_history(pool: &PgPool) {
	plain_calendar(pool, BCV).await;
	let (providers_id, _) = ids(pool, BCV, "USD").await;
	let rates = vec![
		raw_rate("USD", "36.10", at("2026-05-04T13:00:00Z")),
		raw_rate("USD", "36.20", at("2026-05-04T20:00:00Z")),
		raw_rate("USD", "36.30", at("2026-05-05T20:00:00Z")),
		raw_rate("USD", "37.00", at("2026-06-01T20:00:00Z")),
	];
	rate_service::persist_raw_rates(pool, providers_id, &rates).await.unwrap();
}

fn rates_of(body: &JsonValue) -> Vec<Decimal> {
	body["data"].as_array().unwrap().iter().map(|item| dec_field(&item["rate"])).collect()
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires Postgres (DATABASE_URL)"]
async fn history_lists_chronologically_with_pagination(pool: PgPool) {
	seed_usd_history(&pool).await;
	let state = state_with(pool, vec![]);

	let (status, body) = get_json(state.clone(), "/v1/ve/bcv/usd/history").await;
	assert_eq!(status, StatusCode::OK);
	assert_eq!(rates_of(&body), vec![dec("36.10"), dec("36.20"), dec("36.30"), dec("37.00")]);
	assert_eq!(body["meta"]["total"], 4);
	assert_eq!(body["meta"]["provider"], "ve_bcv");
	assert_eq!(body["meta"]["base_currency"], "VES");
	assert_eq!(body["meta"]["granularity"], "raw");

	let (_, page) = get_json(state, "/v1/ve/bcv/usd/history?skip=1&limit=2").await;
	assert_eq!(rates_of(&page), vec![dec("36.20"), dec("36.30")]);
	assert_eq!(page["meta"]["total"], 4);
	assert_eq!(page["meta"]["skip"], 1);
	assert_eq!(page["meta"]["limit"], 2);
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires Postgres (DATABASE_URL)"]
async fn history_bounds_are_independent_and_empty_range_is_200(pool: PgPool) {
	seed_usd_history(&pool).await;
	let state = state_with(pool, vec![]);

	// `to` alone, as a Caracas day (inclusive).
	let (_, body) = get_json(state.clone(), "/v1/ve/bcv/usd/history?to=2026-05-04").await;
	assert_eq!(rates_of(&body), vec![dec("36.10"), dec("36.20")]);

	// `from` alone.
	let (_, body) = get_json(state.clone(), "/v1/ve/bcv/usd/history?from=2026-05-05").await;
	assert_eq!(rates_of(&body), vec![dec("36.30"), dec("37.00")]);

	let (status, body) = get_json(state, "/v1/ve/bcv/usd/history?from=2020-01-01&to=2020-12-31").await;
	assert_eq!(status, StatusCode::OK);
	assert!(body["data"].as_array().unwrap().is_empty());
	assert_eq!(body["meta"]["total"], 0);
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires Postgres (DATABASE_URL)"]
async fn history_granularity_keeps_last_publication_per_period(pool: PgPool) {
	seed_usd_history(&pool).await;
	let state = state_with(pool, vec![]);

	let (_, daily) = get_json(state.clone(), "/v1/ve/bcv/usd/history?granularity=daily").await;
	assert_eq!(rates_of(&daily), vec![dec("36.20"), dec("36.30"), dec("37.00")]);

	let (_, monthly) = get_json(state, "/v1/ve/bcv/usd/history?granularity=monthly").await;
	assert_eq!(rates_of(&monthly), vec![dec("36.30"), dec("37.00")]);
	assert_eq!(monthly["meta"]["total"], 2);
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires Postgres (DATABASE_URL)"]
async fn history_errors_are_problem_json(pool: PgPool) {
	let state = state_with(pool, vec![]);
	for (uri, expected) in [
		("/v1/ve/bcv/jpy/history", StatusCode::NOT_FOUND),
		("/v1/ve/nope/usd/history", StatusCode::NOT_FOUND),
		("/v1/ve/bcv/usd/history?granularity=hourly", StatusCode::BAD_REQUEST),
		("/v1/ve/bcv/usd/history?from=2026-05-02&to=2026-05-01", StatusCode::BAD_REQUEST),
		("/v1/ve/bcv/usd/history?limit=0", StatusCode::BAD_REQUEST),
	] {
		let response = build_router(state.clone())
			.oneshot(Request::builder().uri(uri).body(Body::empty()).unwrap())
			.await
			.unwrap();
		assert_eq!(response.status(), expected, "{uri}");
		assert_eq!(response.headers()["content-type"], "application/problem+json", "{uri}");
	}
}



// =====================================================================
// Multi-country routes (`/v1/{country}/{provider}[/{currency}]`)
// =====================================================================

const BCRA_SAMPLE: &str = r#"{"status":200,"results":[{"idVariable":5,"detalle":[{"fecha":"2026-10-02","valor":1523.08680000000},{"fecha":"2026-10-01","valor":1523.22540000000},{"fecha":"2026-09-30","valor":1517.52090000000}]}]}"#;

async fn bcra_against_mock() -> std::sync::Arc<dyn crate::providers::ExchangeProvider> {
	let (url, _) = crate::providers::mock_http::serve(StatusCode::OK, BCRA_SAMPLE, vec![]).await;
	std::sync::Arc::new(crate::providers::ar::bcra::BcraProvider::with_endpoint(url))
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires Postgres (DATABASE_URL)"]
async fn generic_route_live_fetches_persists_and_compares(pool: PgPool) {
	let state = state_with(pool.clone(), vec![bcra_against_mock().await]);

	let (status, body) = get_json(state.clone(), "/v1/AR/bcra/usd").await;
	assert_eq!(status, StatusCode::OK, "{body}");
	assert_eq!(body["source"], "BCRA");
	assert_eq!(body["base_currency"], "ARS");
	assert_eq!(dec_field(&body["rate"]), dec("1523.0868"));
	// The whole lookback window was persisted, so the previous day exists.
	assert_eq!(dec_field(&body["previous_rate"]), dec("1523.2254"));
	assert_eq!(body["status"], "<");

	let stored: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM rates").fetch_one(&pool).await.unwrap();
	assert_eq!(stored, 3);

	let (status, all) = get_json(state, "/v1/ar/bcra").await;
	assert_eq!(status, StatusCode::OK);
	assert_eq!(all["base_url"], "https://www.bcra.gob.ar/");
	assert_eq!(all["rates"].as_object().unwrap().len(), 1);
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires Postgres (DATABASE_URL)"]
async fn generic_route_without_db_serves_fetch_as_is(pool: PgPool) {
	drop(pool);
	let state = crate::app_state::AppState::new(
		None,
		crate::cache::Cache::InMemory(crate::cache::InMemoryCache::new()),
		crate::providers::ProviderRegistry::from_providers(vec![bcra_against_mock().await]),
	);
	let (status, body) = get_json(state, "/v1/ar/bcra/usd").await;
	assert_eq!(status, StatusCode::OK, "{body}");
	assert_eq!(dec_field(&body["rate"]), dec("1523.0868"), "newest of the window");
	// The fetched window is a timeline: the previous day is compared, as with a DB.
	assert_eq!(dec_field(&body["previous_rate"]), dec("1523.2254"));
	assert_eq!(body["status"], "<");
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires Postgres (DATABASE_URL)"]
async fn catalog_only_provider_without_data_is_bad_gateway(pool: PgPool) {
	// `mx_banxico` is seeded but not registered (no BANXICO_TOKEN).
	let state = state_with(pool, vec![]);
	let response = build_router(state.clone())
		.oneshot(Request::builder().uri("/v1/mx/banxico/usd").body(Body::empty()).unwrap())
		.await
		.unwrap();
	assert_eq!(response.status(), StatusCode::BAD_GATEWAY);

	let (status, _) = get_json(state, "/v1/mx/banxico/eur").await;
	assert_eq!(status, StatusCode::NOT_FOUND, "EUR is not a Banxico currency");
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires Postgres (DATABASE_URL)"]
async fn country_listing_and_route_catalog_follow_the_registry(pool: PgPool) {
	let state = state_with(pool, vec![bcra_against_mock().await]);

	let (status, body) = get_json(state.clone(), "/v1/ar").await;
	assert_eq!(status, StatusCode::OK);
	assert_eq!(body["sources"][0]["name"], "BCRA");
	assert_eq!(body["sources"][0]["base_url"], "/v1/ar/bcra");

	let (status, _) = get_json(state.clone(), "/v1/zz").await;
	assert_eq!(status, StatusCode::NOT_FOUND);

	let (_, info) = get_json(state, "/v1").await;
	let routes: Vec<&str> = info["available_routes"].as_array().unwrap().iter().map(|route| route.as_str().unwrap()).collect();
	assert!(routes.contains(&"/v1/ar"));
	assert!(routes.contains(&"/v1/ar/bcra/usd"));
}



// =====================================================================
// Binance P2P + Dólar Promedio (Task 1.4)
// =====================================================================

const BINANCE: &str = "ve_binance_p2p";
const BINANCE_BUY: &str = include_str!("../../tests/fixtures/ve/binance_p2p/search_buy.json");

async fn binance_against_mock() -> std::sync::Arc<dyn crate::providers::ExchangeProvider> {
	let (url, _) = crate::providers::mock_http::serve(StatusCode::OK, BINANCE_BUY, vec![]).await;
	std::sync::Arc::new(crate::providers::ve::binance_p2p::BinanceP2pProvider::with_endpoint(url, "10000"))
}

fn binance_registry_extras() -> Vec<std::sync::Arc<dyn crate::providers::ExchangeProvider>> {
	vec![std::sync::Arc::new(crate::providers::ve::dolar_promedio::DolarPromedioProvider)]
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires Postgres (DATABASE_URL)"]
async fn trade_side_keeps_dedup_and_allows_both_sides(pool: PgPool) {
	let (bcv_id, usd) = ids(&pool, BCV, "USD").await;
	let (_, ves) = ids(&pool, BCV, "VES").await;
	let at_ = at("2026-05-04T20:00:00Z");

	// Existing providers (implicit `mid`) still deduplicate.
	let mid = rates_repo::InsertRate::new(bcv_id, usd, ves, dec("36.10"), at_);
	assert!(rates_repo::insert_rate(&pool, mid.clone()).await.unwrap().is_some());
	assert!(rates_repo::insert_rate(&pool, mid).await.unwrap().is_none());

	// Same instant, both sides of a book: two rows, each deduplicated.
	let (binance_id, usdt) = ids(&pool, BINANCE, "USDT").await;
	for side in [TradeSide::Buy, TradeSide::Sell, TradeSide::Buy] {
		rates_repo::insert_rate(
			&pool,
			rates_repo::InsertRate::new(binance_id, usdt, ves, dec("977"), at_).with_trade_side(side),
		)
		.await
		.unwrap();
	}
	let sides: Vec<String> = sqlx::query_scalar(
		"SELECT trade_side::TEXT FROM rates WHERE providers_id = $1 ORDER BY trade_side",
	)
	.bind(binance_id)
	.fetch_all(&pool)
	.await
	.unwrap();
	assert_eq!(sides, vec!["buy".to_string(), "sell".to_string()]);

	// USDT (4 chars) fits after the `currencies.code` widening.
	let code: String = sqlx::query_scalar("SELECT code::TEXT FROM currencies WHERE code = 'USDT'")
		.fetch_one(&pool)
		.await
		.unwrap();
	assert_eq!(code, "USDT");
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires Postgres (DATABASE_URL)"]
async fn binance_scheduled_fetch_serves_both_sides_without_live_calls(pool: PgPool) {
	let mut providers = vec![binance_against_mock().await];
	providers.extend(binance_registry_extras());
	let state = state_with(pool.clone(), providers);

	// Before any scheduled fetch the API never calls Binance itself.
	let (status, _) = get_json(state.clone(), "/v1/ve/binance/usdt").await;
	assert_eq!(status, StatusCode::BAD_GATEWAY);

	assert!(matches!(run_fetch_with_retry(&state, BINANCE).await, FetchRunOutcome::Success { rates_inserted: 2 }));

	let (status, buy) = get_json(state.clone(), "/v1/ve/binance/usdt").await;
	assert_eq!(status, StatusCode::OK, "{buy}");
	assert_eq!(buy["source"], "Binance P2P");
	assert_eq!(buy["trade_side"], "buy");
	assert_eq!(dec_field(&buy["rate"]), dec("977.76805"));
	assert_eq!(dec_field(&buy["median_rate"]), dec("977.945"));
	assert_eq!(buy["sample_size"], 20);

	let (status, sell) = get_json(state.clone(), "/v1/ve/binance/usdt?trade_side=sell").await;
	assert_eq!(status, StatusCode::OK);
	assert_eq!(sell["trade_side"], "sell");

	let (status, _) = get_json(state.clone(), "/v1/ve/binance/usdt?trade_side=mid").await;
	assert_eq!(status, StatusCode::BAD_REQUEST, "Binance has no mid side");

	let (status, history) = get_json(state.clone(), "/v1/ve/binance/usdt/history?trade_side=sell").await;
	assert_eq!(status, StatusCode::OK);
	assert_eq!(history["meta"]["total"], 1);

	// BCV keeps its payload shape: no book-side fields.
	let (_, bcv_error) = get_json(state, "/v1/ve/bcv/usd?trade_side=buy").await;
	assert!(bcv_error["type"].as_str().unwrap().ends_with("invalid-query"));
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires Postgres (DATABASE_URL)"]
async fn dolar_promedio_needs_both_inputs_and_is_auditable(pool: PgPool) {
	let mut providers = vec![
		binance_against_mock().await,
		ScriptedProvider::new(BCV, vec![Ok(bcv_publication("870", at("2026-10-02T04:00:00Z")))]) as std::sync::Arc<dyn crate::providers::ExchangeProvider>,
	];
	providers.extend(binance_registry_extras());
	let state = state_with(pool.clone(), providers);

	// Only BCV → no average is published.
	run_fetch_with_retry(&state, BCV).await;
	let count: i64 = sqlx::query_scalar(
		"SELECT COUNT(*) FROM rates r JOIN providers p USING (providers_id) WHERE p.code = 've_dolar_promedio'",
	)
	.fetch_one(&pool)
	.await
	.unwrap();
	assert_eq!(count, 0);

	// Binance publishes → (870 + 977.76805) / 2.
	run_fetch_with_retry(&state, BINANCE).await;
	let (status, body) = get_json(state.clone(), "/v1/ve/promedio/usd").await;
	assert_eq!(status, StatusCode::OK, "{body}");
	assert_eq!(dec_field(&body["rate"]), dec("923.884025"));
	let sources = body["contributing_sources"]["sources"].as_array().unwrap();
	assert_eq!(body["contributing_sources"]["formula"], "arithmetic_mean");
	assert_eq!(sources.len(), 2);
	assert_eq!(sources[0]["provider_code"], "ve_bcv");
	assert_eq!(sources[1]["provider_code"], "ve_binance_p2p");
	assert_eq!(sources[1]["trade_side"], "buy");
	assert!(sources.iter().all(|source| source["rates_id"].is_i64()));

	// Recomputing with the same inputs is a no-op.
	assert_eq!(rate_service::compute_dolar_promedio(&pool, chrono::Utc::now()).await.unwrap(), None);
}




// =====================================================================
// Current vs next rate (`?next=true`)
// =====================================================================

/// Value date `days` from today, as the BCV provider stores it (local
/// midnight Caracas).
fn bcv_value_date(days: i64) -> chrono::DateTime<chrono::Utc> {
	use chrono::TimeZone;
	let caracas = chrono_tz::America::Caracas;
	let today = chrono::Utc::now().with_timezone(&caracas).date_naive();
	caracas
		.from_local_datetime(&(today + chrono::Duration::days(days)).and_time(chrono::NaiveTime::MIN))
		.unwrap()
		.with_timezone(&chrono::Utc)
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires Postgres (DATABASE_URL)"]
async fn current_rate_by_default_next_rate_on_request(pool: PgPool) {
	// The value dates are relative to today. Around a holiday both can share
	// the previous business day, i.e. the same `published_at`, and the second
	// row is dropped as a duplicate. Without holidays that cannot happen: the
	// dates are 3 days apart and a weekend only spans 2.
	sqlx::query("DELETE FROM holidays").execute(&pool).await.unwrap();

	let (providers_id, _) = ids(&pool, BCV, "USD").await;
	// In force: value date yesterday. Published ahead: value date in 2 days.
	let mut rates = bcv_publication("866.5612", bcv_value_date(-1));
	rates.extend(bcv_publication("871.3689", bcv_value_date(2)));
	rate_service::persist_raw_rates(&pool, providers_id, &rates).await.unwrap();
	let state = state_with(pool, vec![]);
	let next_valid_from = (bcv_value_date(2) + chrono::Duration::hours(8)).to_rfc3339();

	let (status, current) = get_json(state.clone(), "/v1/ve/bcv/usd").await;
	assert_eq!(status, StatusCode::OK, "{current}");
	assert_eq!(dec_field(&current["rate"]), dec("866.5612"), "default = rate in force");
	assert_eq!(current["valid_from"], (bcv_value_date(-1) + chrono::Duration::hours(8)).to_rfc3339());
	assert_eq!(current["valid_until"], next_valid_from);
	assert_eq!(current["next_valid_from"], next_valid_from, "clients can offer the toggle");

	let (status, next) = get_json(state.clone(), "/v1/ve/bcv/usd?next=true").await;
	assert_eq!(status, StatusCode::OK, "{next}");
	assert_eq!(dec_field(&next["rate"]), dec("871.3689"));
	assert_eq!(next["valid_from"], next_valid_from);
	assert_eq!(dec_field(&next["previous_rate"]), dec("866.5612"), "compared with the rate in force");
	assert_eq!(next["status"], ">");
	assert!(next["next_valid_from"].is_null());

	// The two selections are cached separately.
	let (_, current_again) = get_json(state.clone(), "/v1/ve/bcv/usd").await;
	assert_eq!(dec_field(&current_again["rate"]), dec("866.5612"));

	let (status, _) = get_json(state, "/v1/ve/bcv/usd?next=maybe").await;
	assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires Postgres (DATABASE_URL)"]
async fn next_rate_is_404_until_published(pool: PgPool) {
	let (providers_id, _) = ids(&pool, BCV, "USD").await;
	rate_service::persist_raw_rates(&pool, providers_id, &bcv_publication("866.5612", bcv_value_date(-1)))
		.await
		.unwrap();
	let state = state_with(pool, vec![]);

	let (status, current) = get_json(state.clone(), "/v1/ve/bcv/usd").await;
	assert_eq!(status, StatusCode::OK);
	assert!(current["next_valid_from"].is_null());
	assert!(current["valid_until"].is_null());

	let (status, body) = get_json(state, "/v1/ve/bcv/usd?next=true").await;
	assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires Postgres (DATABASE_URL)"]
async fn only_a_future_rate_stored_is_served_as_current(pool: PgPool) {
	// Fresh install on a Friday night: only Monday's rate exists.
	let (providers_id, _) = ids(&pool, BCV, "USD").await;
	rate_service::persist_raw_rates(&pool, providers_id, &bcv_publication("871.3689", bcv_value_date(2)))
		.await
		.unwrap();
	let (status, current) = get_json(state_with(pool, vec![]), "/v1/ve/bcv/usd").await;
	assert_eq!(status, StatusCode::OK);
	assert_eq!(dec_field(&current["rate"]), dec("871.3689"));
	assert_eq!(current["valid_from"], (bcv_value_date(2) + chrono::Duration::hours(8)).to_rfc3339());
}




// =====================================================================
// ADR 0013 — publication vs value date, holidays, conditional GET
// =====================================================================

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires Postgres (DATABASE_URL)"]
async fn bcv_response_carries_both_dates_and_the_legacy_timestamp(pool: PgPool) {
	let (providers_id, _) = ids(&pool, BCV, "USD").await;
	// Value date Monday 05/10/2026 (stored by the provider as 00:00 Caracas).
	rate_service::persist_raw_rates(&pool, providers_id, &bcv_publication("871.3689", at("2026-10-05T04:00:00Z")))
		.await
		.unwrap();
	let (status, body) = get_json(state_with(pool, vec![]), "/v1/ve/bcv/usd").await;
	assert_eq!(status, StatusCode::OK, "{body}");
	assert_eq!(body["published_at"], "2026-10-02T20:00:00+00:00", "Friday 16:00 Caracas");
	assert_eq!(body["value_date"], "2026-10-05");
	assert_eq!(body["valid_from"], "2026-10-05T12:00:00+00:00", "Monday 08:00 Caracas");
	assert_eq!(body["timestamp"], "2026-10-05T04:00:00+00:00", "/v1 timestamp unchanged: value date");
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires Postgres (DATABASE_URL)"]
async fn holidays_endpoint(pool: PgPool) {
	let state = state_with(pool.clone(), vec![]);
	let (status, body) = get_json(state.clone(), "/v1/ve/holidays?year=2026").await;
	assert_eq!(status, StatusCode::OK, "{body}");
	assert_eq!(body["meta"]["country"], "VE");
	assert_eq!(body["meta"]["total"], 12);
	assert_eq!(body["data"][0]["date"], "2026-01-01");

	// Recurring rules: years never seeded row by row still get their days,
	// Carnaval and Semana Santa computed from Easter (2030-04-21). In 2030
	// Viernes Santo falls on 19 de abril: one entry per date → 11.
	let (status, body) = get_json(state.clone(), "/v1/ve/holidays?year=2030").await;
	assert_eq!(status, StatusCode::OK, "{body}");
	assert_eq!(body["meta"]["total"], 11, "{body}");
	assert_eq!(body["data"][1]["date"], "2030-03-04");
	assert_eq!(body["data"][1]["name"], "Lunes de Carnaval");
	assert_eq!(body["data"][4]["date"], "2030-04-19", "Viernes Santo");

	// A decree moves one year's holiday: the original date is marked
	// `moved` and the new one added — the rule itself is untouched.
	sqlx::query(
		"INSERT INTO holidays (countries_id, holiday_date, name, status)
		 SELECT countries_id, d, n, s::holidays_status FROM countries,
		   (VALUES (DATE '2030-07-05', 'Día de la Independencia', 'moved'),
		           (DATE '2030-07-08', 'Día de la Independencia (trasladado)', 'active')) AS v(d, n, s)
		 WHERE code = 'VE'",
	)
	.execute(&pool)
	.await
	.unwrap();
	let (_, body) = get_json(state.clone(), "/v1/ve/holidays?year=2030").await;
	let dates: Vec<&str> = body["data"].as_array().unwrap().iter().map(|day| day["date"].as_str().unwrap()).collect();
	assert!(!dates.contains(&"2030-07-05") && dates.contains(&"2030-07-08"), "{dates:?}");
	let (_, body) = get_json(state.clone(), "/v1/ve/holidays?year=2031").await;
	assert_eq!(body["meta"]["total"], 12, "other years keep the rule");
	assert!(body["data"].as_array().unwrap().iter().any(|day| day["date"] == "2031-07-05"), "{body}");

	let (status, empty) = get_json(state.clone(), "/v1/ar/holidays?year=2026").await;
	assert_eq!(status, StatusCode::OK, "known country, no rows yet");
	assert_eq!(empty["meta"]["total"], 0);

	let (status, _) = get_json(state.clone(), "/v1/zz/holidays").await;
	assert_eq!(status, StatusCode::NOT_FOUND);
	let (status, _) = get_json(state, "/v1/ve/holidays?year=abc").await;
	assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires Postgres (DATABASE_URL)"]
async fn rates_support_conditional_get(pool: PgPool) {
	let (providers_id, _) = ids(&pool, BCV, "USD").await;
	rate_service::persist_raw_rates(&pool, providers_id, &bcv_publication("866.5612", at("2026-10-02T04:00:00Z")))
		.await
		.unwrap();
	let state = state_with(pool, vec![]);

	let request = || Request::builder().uri("/v1/ve/bcv/usd");
	let first = build_router(state.clone()).oneshot(request().body(Body::empty()).unwrap()).await.unwrap();
	assert_eq!(first.status(), StatusCode::OK);
	let etag = first.headers()["etag"].clone();
	assert!(first.headers()["cache-control"].to_str().unwrap().starts_with("public, max-age="));

	let second = build_router(state)
		.oneshot(request().header("if-none-match", etag.clone()).body(Body::empty()).unwrap())
		.await
		.unwrap();
	assert_eq!(second.status(), StatusCode::NOT_MODIFIED);
	assert_eq!(second.headers()["etag"], etag);
	let bytes = axum::body::to_bytes(second.into_body(), usize::MAX).await.unwrap();
	assert!(bytes.is_empty());
}


#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires Postgres (DATABASE_URL)"]
async fn widget_serves_compact_json_and_an_embeddable_card(pool: PgPool) {
	let (providers_id, _) = ids(&pool, BCV, "USD").await;
	rate_service::persist_raw_rates(&pool, providers_id, &bcv_publication("866.5612", at("2026-10-02T04:00:00Z")))
		.await
		.unwrap();
	let state = state_with(pool, vec![]);

	let (status, body) = get_json(state.clone(), "/v1/public/widget/ve/bcv?currencies=usd,eur").await;
	assert_eq!(status, StatusCode::OK, "{body}");
	assert_eq!(body["source"], "ve_bcv");
	assert_eq!(body["base_currency"], "VES");
	let currencies: Vec<&str> = body["rates"].as_array().unwrap().iter().map(|rate| rate["currency"].as_str().unwrap()).collect();
	assert_eq!(currencies, ["USD", "EUR"], "requested order");
	assert_eq!(dec_field(&body["rates"][0]["rate"]), dec("866.5612"));
	assert_eq!(body["rates"][0]["direction"], "unknown", "first publication");

	let request = || Request::builder().uri("/v1/public/widget/ve/bcv?format=html&theme=dark");
	let first = build_router(state.clone()).oneshot(request().body(Body::empty()).unwrap()).await.unwrap();
	assert_eq!(first.status(), StatusCode::OK);
	assert_eq!(first.headers()["content-type"], "text/html; charset=utf-8");
	let cache_control = first.headers()["cache-control"].to_str().unwrap().to_string();
	assert!(cache_control.starts_with("public, max-age=") && cache_control.ends_with("stale-while-revalidate=600"), "{cache_control}");
	let etag = first.headers()["etag"].clone();
	let html = String::from_utf8(axum::body::to_bytes(first.into_body(), usize::MAX).await.unwrap().to_vec()).unwrap();
	assert!(html.contains("data-theme=\"dark\"") && html.contains("USD/VES"), "{html}");

	let second = build_router(state.clone())
		.oneshot(request().header("if-none-match", etag).body(Body::empty()).unwrap())
		.await
		.unwrap();
	assert_eq!(second.status(), StatusCode::NOT_MODIFIED);

	let (status, _) = get_json(state.clone(), "/v1/public/widget/ve/bcv?currencies=jpy").await;
	assert_eq!(status, StatusCode::BAD_REQUEST);
	let (status, _) = get_json(state, "/v1/public/widget/zz/nope").await;
	assert_eq!(status, StatusCode::NOT_FOUND);
}


// =====================================================================
// Average: /average alias, affects_average flag, ?promedio=true
// =====================================================================

/// BCV USD in force (866.5612) + Binance USDT buy (977.76805) → average.
async fn seed_average_inputs(pool: &PgPool) -> crate::app_state::AppState {
	let mut providers = vec![binance_against_mock().await];
	providers.extend(binance_registry_extras());
	let state = state_with(pool.clone(), providers);
	let (bcv_id, _) = ids(pool, BCV, "USD").await;
	rate_service::persist_raw_rates(pool, bcv_id, &bcv_publication("866.5612", bcv_value_date(-1))).await.unwrap();
	run_fetch_with_retry(&state, BINANCE).await;
	state
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires Postgres (DATABASE_URL)"]
async fn average_alias_serves_the_same_rate(pool: PgPool) {
	let state = seed_average_inputs(&pool).await;
	let (status, promedio) = get_json(state.clone(), "/v1/ve/promedio/usd").await;
	assert_eq!(status, StatusCode::OK, "{promedio}");
	let (status, average) = get_json(state, "/v1/ve/average/usd").await;
	assert_eq!(status, StatusCode::OK);
	assert_eq!(promedio["rate"], average["rate"]);
	// (866.5612 + 977.76805) / 2
	assert_eq!(dec_field(&average["rate"]), dec("922.164625"));
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires Postgres (DATABASE_URL)"]
async fn only_flagged_providers_count_toward_the_average(pool: PgPool) {
	let state = seed_average_inputs(&pool).await;
	// A third VE provider publishing USD, flagged out of the average.
	for statement in [
		"INSERT INTO providers (code, name, countries_id, kind, base_currencies_id, affects_average)
		 SELECT 've_casa_cambio', 'Casa de cambio', countries_id, 'exchange_house', base_currencies_id, false
		 FROM providers WHERE code = 've_bcv'",
		"INSERT INTO provider_currencies (providers_id, currencies_id)
		 SELECT p.providers_id, c.currencies_id FROM providers p, currencies c
		 WHERE p.code = 've_casa_cambio' AND c.code = 'USD'",
	] {
		sqlx::query(statement).execute(&pool).await.unwrap();
	}
	let (casa_id, _) = ids(&pool, "ve_casa_cambio", "USD").await;
	rate_service::persist_raw_rates(&pool, casa_id, &[raw_rate("USD", "1000", chrono::Utc::now() - chrono::Duration::minutes(5))])
		.await
		.unwrap();

	let average = |pool: PgPool| async move {
		let (_, body) = get_json(state_with(pool, binance_registry_extras()), "/v1/ve/promedio/usd").await;
		dec_field(&body["rate"])
	};
	assert_eq!(average(pool.clone()).await, dec("922.164625"), "flagged out: unchanged");

	// Flag it in through the admin endpoint → recomputed with three sources.
	let admin_state = state.with_admin_token(Some(std::sync::Arc::from("test-admin-token-0123456789abcdef")));
	let request = Request::builder()
		.method("PUT")
		.uri("/admin/providers/ve_casa_cambio/affects-average")
		.header("authorization", "Bearer test-admin-token-0123456789abcdef")
		.header("content-type", "application/json")
		.body(Body::from(r#"{"affects_average": true}"#))
		.unwrap();
	let (status, _, body) = send(admin_state.clone(), request).await;
	assert_eq!(status, StatusCode::OK, "{body}");
	// (866.5612 + 977.76805 + 1000) / 3
	assert_eq!(average(pool.clone()).await.round_dp(6), dec("948.109750"));

	// Binance out → BCV + casa de cambio.
	sqlx::query("UPDATE providers SET affects_average = false WHERE code = 've_binance_p2p'").execute(&pool).await.unwrap();
	rate_service::compute_dolar_promedio(&pool, chrono::Utc::now()).await.unwrap();
	assert_eq!(average(pool.clone()).await, dec("933.2806"));

	// A single source left → no new average is published.
	sqlx::query("UPDATE providers SET affects_average = false WHERE code = 've_casa_cambio'").execute(&pool).await.unwrap();
	assert_eq!(rate_service::compute_dolar_promedio(&pool, chrono::Utc::now()).await.unwrap(), None);
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires Postgres (DATABASE_URL)"]
async fn average_query_parameter_adds_the_country_average(pool: PgPool) {
	let state = seed_average_inputs(&pool).await;

	let (status, list) = get_json(state.clone(), "/v1/ve/bcv?promedio=true").await;
	assert_eq!(status, StatusCode::OK, "{list}");
	assert_eq!(dec_field(&list["rates"]["USD_AVERAGE"]["rate"]), dec("922.164625"));
	assert_eq!(list["rates"]["USD_AVERAGE"]["source"], "Dólar Promedio");
	assert!(list["rates"]["EUR"].is_object(), "regular rows untouched");

	let (_, plain) = get_json(state.clone(), "/v1/ve/bcv").await;
	assert!(plain["rates"]["USD_AVERAGE"].is_null(), "only on request");

	let (_, usd) = get_json(state.clone(), "/v1/ve/bcv/usd?avg=true").await;
	assert_eq!(dec_field(&usd["rate"]), dec("866.5612"));
	assert_eq!(dec_field(&usd["average"]["rate"]), dec("922.164625"));

	// Binance USDT maps to the USD average.
	let (_, usdt) = get_json(state.clone(), "/v1/ve/binance/usdt?average=true").await;
	assert_eq!(dec_field(&usdt["average"]["rate"]), dec("922.164625"));

	// The average route itself does not nest itself.
	let (_, own) = get_json(state.clone(), "/v1/ve/average/usd?average=true").await;
	assert!(own["average"].is_null());

	let (status, _) = get_json(state, "/v1/ve/bcv?promedio=maybe").await;
	assert_eq!(status, StatusCode::BAD_REQUEST);
}
