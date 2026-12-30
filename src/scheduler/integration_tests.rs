// src/scheduler/integration_tests.rs
//
// `#[sqlx::test]` coverage for the scheduler: cron jobs registered from the
// `providers` table actually fire, the distributed fetch lock, and
// `NoChange` detection fed by stored `source_hash`es. Ignored by default —
// see `src/services/integration_tests.rs` for how to run them.

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use sqlx::PgPool;

use super::job::{run_fetch_with_retry, FetchRunOutcome};
use super::{register_provider_jobs, sync_provider_jobs, Scheduler, SchedulerConfig, SyncReport};
use crate::providers::{
	CurrencyCode, FetchContext, ProviderDescriptor, ProviderError, ProviderKind, RateFetcher,
	ProviderMetadata, RawRate, ScheduleHint,
};
use crate::repository::providers_repo;
use crate::test_support::*;

/// Always returns the same publication, and answers `NoChange` when the
/// scheduler hands it back the hashes it produced last time — the contract
/// real providers follow.
struct StableProvider;

impl ProviderDescriptor for StableProvider {
	fn metadata(&self) -> ProviderMetadata {
		ProviderMetadata {
			code:          BCV.to_string(),
			slug:          "bcv".to_string(),
			display_name:  "BCV".to_string(),
			name:          "Stable test provider".to_string(),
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
		ScheduleHint { cron: "* * * * * *".to_string(), timezone: "UTC".to_string() }
	}
}

#[async_trait]
impl RateFetcher for StableProvider {
	async fn fetch(&self, ctx: &FetchContext) -> Result<Vec<RawRate>, ProviderError> {
		let rates = bcv_publication("36", at("2026-05-04T20:00:00Z"));
		let unchanged = rates
			.iter()
			.all(|rate| ctx.previous_hashes.get(&rate.currency) == Some(&rate.source_hash));
		if unchanged {
			Err(ProviderError::NoChange)
		} else {
			Ok(rates)
		}
	}
}

async fn rates_count(pool: &PgPool) -> i64 {
	sqlx::query_scalar("SELECT COUNT(*) FROM rates").fetch_one(pool).await.unwrap()
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires Postgres (DATABASE_URL)"]
async fn registered_cron_job_fires_and_persists(pool: PgPool) {
	// Open every day: this test must pass on weekends too.
	plain_calendar(&pool, BCV).await;
	sqlx::query("UPDATE providers SET schedule_cron = '* * * * * *' WHERE code = $1")
		.bind(BCV)
		.execute(&pool)
		.await
		.unwrap();
	let state = state_with(pool.clone(), vec![Arc::new(StableProvider)]);

	let scheduler = Scheduler::start(SchedulerConfig::default()).await.unwrap();
	assert_eq!(register_provider_jobs(&scheduler, &state).await, 1);

	// Wait for a *closed* successful attempt: the runner marks the attempt
	// as `success` only after every rate of the batch is persisted, so
	// counting `rates` before that races with the inserts.
	let mut completed = false;
	for _ in 0..50 {
		tokio::time::sleep(Duration::from_millis(100)).await;
		let successes: i64 =
			sqlx::query_scalar("SELECT COUNT(*) FROM rate_fetch_attempts WHERE fetch_result = 'success'")
				.fetch_one(&pool)
				.await
				.unwrap();
		if successes > 0 {
			completed = true;
			break;
		}
	}
	scheduler.shutdown().await.unwrap();
	assert!(completed, "the every-second job never completed a fetch");
	assert_eq!(rates_count(&pool).await, 5, "one publication persisted");
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires Postgres (DATABASE_URL)"]
async fn providers_without_implementation_are_not_registered(pool: PgPool) {
	// `ve_bcv` has a cron in the seed but nothing is registered in-process.
	let state = state_with(pool, vec![]);
	let scheduler = Scheduler::start(SchedulerConfig::default()).await.unwrap();
	assert_eq!(register_provider_jobs(&scheduler, &state).await, 0);
	scheduler.shutdown().await.unwrap();
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires Postgres (DATABASE_URL)"]
async fn invalid_cron_is_skipped_without_failing_registration(pool: PgPool) {
	sqlx::query("UPDATE providers SET schedule_cron = 'not a cron' WHERE code = $1")
		.bind(BCV)
		.execute(&pool)
		.await
		.unwrap();
	let state = state_with(pool, vec![Arc::new(StableProvider)]);
	let scheduler = Scheduler::start(SchedulerConfig::default()).await.unwrap();
	assert_eq!(register_provider_jobs(&scheduler, &state).await, 0);
	scheduler.shutdown().await.unwrap();
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires Postgres (DATABASE_URL)"]
async fn held_lock_skips_the_tick_and_success_releases_it(pool: PgPool) {
	let providers_id = providers_repo::find_id_by_code(&pool, BCV).await.unwrap().unwrap();
	let lock_key = crate::cache::CacheKey::fetch_lock(providers_id);
	let state = state_with(pool.clone(), vec![Arc::new(StableProvider)]);

	state.cache.set_nx(&lock_key, "other-replica", Duration::from_secs(60)).await.unwrap();
	assert!(matches!(run_fetch_with_retry(&state, BCV).await, FetchRunOutcome::SkippedLocked));
	assert_eq!(rates_count(&pool).await, 0);

	state.cache.del(&lock_key).await.unwrap();
	assert!(matches!(run_fetch_with_retry(&state, BCV).await, FetchRunOutcome::Success { rates_inserted: 5 }));
	assert_eq!(state.cache.get(&lock_key).await.unwrap(), None, "lock released after the run");
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires Postgres (DATABASE_URL)"]
async fn stored_hashes_turn_an_identical_fetch_into_no_change(pool: PgPool) {
	fast_retry_policy(&pool, BCV, 1).await;
	let state = state_with(pool.clone(), vec![Arc::new(StableProvider)]);

	assert!(matches!(run_fetch_with_retry(&state, BCV).await, FetchRunOutcome::Success { rates_inserted: 5 }));
	assert!(matches!(run_fetch_with_retry(&state, BCV).await, FetchRunOutcome::NoChange));

	let results: Vec<String> =
		sqlx::query_scalar("SELECT fetch_result::TEXT FROM rate_fetch_attempts ORDER BY rate_fetch_attempts_id")
			.fetch_all(&pool)
			.await
			.unwrap();
	assert_eq!(results, vec!["success".to_string(), "no_change".to_string()]);
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires Postgres (DATABASE_URL)"]
async fn sync_applies_catalog_changes_without_restart(pool: PgPool) {
	let state = state_with(pool.clone(), vec![Arc::new(StableProvider)]);
	let scheduler = Scheduler::start(SchedulerConfig::default()).await.unwrap();
	let set_cron = |cron: Option<&'static str>| {
		let pool = pool.clone();
		async move {
			sqlx::query("UPDATE providers SET schedule_cron = $2 WHERE code = $1")
				.bind(BCV)
				.bind(cron)
				.execute(&pool)
				.await
				.unwrap();
		}
	};

	let first = sync_provider_jobs(&scheduler, &state).await;
	assert_eq!(first, SyncReport { added: 1, ..SyncReport::default() });

	let idle = sync_provider_jobs(&scheduler, &state).await;
	assert_eq!(idle, SyncReport { unchanged: 1, ..SyncReport::default() });
	assert!(!idle.changed());

	set_cron(Some("0 0 17 * * MON-FRI")).await;
	let updated = sync_provider_jobs(&scheduler, &state).await;
	assert_eq!(updated, SyncReport { updated: 1, ..SyncReport::default() });
	assert_eq!(updated.active(), 1);

	set_cron(None).await;
	let removed = sync_provider_jobs(&scheduler, &state).await;
	assert_eq!(removed, SyncReport { removed: 1, ..SyncReport::default() });
	assert_eq!(removed.active(), 0);

	scheduler.shutdown().await.unwrap();
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires Postgres (DATABASE_URL)"]
async fn retry_on_no_change_is_configurable(pool: PgPool) {
	let state = state_with(pool.clone(), vec![Arc::new(StableProvider)]);
	let set_policy = |retry_on_no_change: bool| {
		let pool = pool.clone();
		async move {
			sqlx::query(
				"UPDATE providers SET retry_policy = jsonb_build_object(
				     'max_attempts', 3, 'base_delay_s', 0, 'max_delay_s', 0,
				     'backoff', 'fixed', 'jitter', false, 'retry_on_no_change', $2::BOOLEAN)
				 WHERE code = $1",
			)
			.bind(BCV)
			.bind(retry_on_no_change)
			.execute(&pool)
			.await
			.unwrap();
		}
	};
	let attempts = |pool: PgPool| async move {
		let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM rate_fetch_attempts WHERE fetch_result = 'no_change'")
			.fetch_one(&pool)
			.await
			.unwrap();
		count
	};

	set_policy(true).await;
	assert!(matches!(run_fetch_with_retry(&state, BCV).await, FetchRunOutcome::Success { .. }));
	assert!(matches!(run_fetch_with_retry(&state, BCV).await, FetchRunOutcome::NoChange));
	assert_eq!(attempts(pool.clone()).await, 3, "kept polling for a late publication");

	set_policy(false).await;
	assert!(matches!(run_fetch_with_retry(&state, BCV).await, FetchRunOutcome::NoChange));
	assert_eq!(attempts(pool.clone()).await, 4, "stopped after the first NoChange");
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires Postgres (DATABASE_URL)"]
async fn bcv_seed_uses_value_date_rule_and_fixed_retries(pool: PgPool) {
	let (rule, policy): (serde_json::Value, serde_json::Value) =
		sqlx::query_as("SELECT validity_rule, retry_policy FROM providers WHERE code = 've_bcv'")
			.fetch_one(&pool)
			.await
			.unwrap();
	assert_eq!(rule["type"], "value_date");
	assert_eq!(rule["valid_from_at"], "08:00");
	let policy = super::job::RetryPolicy::from_jsonb(&policy);
	assert_eq!(policy.backoff, super::job::Backoff::Fixed);
	assert!(policy.retry_on_no_change);
	assert_eq!(policy.max_attempts, 7);
	assert_eq!(policy.delay_for_attempt(3), Duration::from_secs(600));
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires Postgres (DATABASE_URL)"]
async fn scheduled_tick_honours_the_publication_calendar(pool: PgPool) {
	use chrono::{DateTime, Utc};
	use super::job::run_scheduled_tick_at;

	let at = |rfc3339: &str| DateTime::parse_from_rfc3339(rfc3339).unwrap().with_timezone(&Utc);
	let attempts = |pool: PgPool| async move {
		let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM rate_fetch_attempts").fetch_one(&pool).await.unwrap();
		count
	};
	sqlx::query(
		"UPDATE providers SET calendar_policy = calendar_policy || '{\"skip_dates\": [\"2026-10-15\"]}'::jsonb
		 WHERE code = $1",
	)
	.bind(BCV)
	.execute(&pool)
	.await
	.unwrap();
	let state = state_with(pool.clone(), vec![Arc::new(StableProvider)]);

	// 16:00 Caracas (20:00Z) on: Saturday, VE holiday (12/10), skip_dates.
	for instant in ["2026-10-03T20:00:00Z", "2026-10-12T20:00:00Z", "2026-10-15T20:00:00Z"] {
		assert!(
			matches!(run_scheduled_tick_at(&state, BCV, at(instant)).await, FetchRunOutcome::SkippedNonBusinessDay),
			"{instant} should be skipped"
		);
	}
	assert_eq!(attempts(pool.clone()).await, 0, "the source was never called");

	// A regular Friday runs.
	assert!(matches!(
		run_scheduled_tick_at(&state, BCV, at("2026-10-02T20:00:00Z")).await,
		FetchRunOutcome::Success { .. }
	));

	// Binance trades 24/7: Saturday runs too.
	let binance_state = state_with(pool.clone(), vec![]);
	assert!(!matches!(
		run_scheduled_tick_at(&binance_state, "ve_binance_p2p", at("2026-10-03T20:00:00Z")).await,
		FetchRunOutcome::SkippedNonBusinessDay
	));
}

/// The TLS exception end to end against a server nobody trusts: rejected,
/// accepted while the exception lasts, rejected again — same `AppState`
/// throughout, so nothing had to restart.
#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires Postgres (DATABASE_URL)"]
async fn tls_exception_applies_without_restart(pool: PgPool) {
	use axum::body::Body;
	use axum::http::{Request, StatusCode};
	use serde_json::json;

	use crate::providers::{mock_http, ve::bcv::BcvProvider};

	const TOKEN: &str = "test-admin-token-0123456789abcdef";
	const URI: &str = "/admin/providers/ve_bcv/tls-exception";

	let homepage = r#"<span class="date-display-single" content="2026-10-05T00:00:00-04:00">x</span>
		<div class="views-row views-row-1"><div id="dolar"><div class="centrado"><strong>871,3689</strong></div></div></div>"#;
	let url = mock_http::serve_self_signed(homepage.into()).await;
	let bcv = Arc::new(BcvProvider::with_endpoints(format!("{url}/"), format!("{url}/files/")));
	let state = state_with(pool.clone(), vec![bcv, ScriptedProvider::new("ve_binance_p2p", vec![])])
		.with_admin_token(Some(Arc::from(TOKEN)));
	fast_retry_policy(&pool, BCV, 1).await;
	let call = |method: &str, uri: &str, body: &str| {
		let request = Request::builder()
			.method(method)
			.uri(uri)
			.header("authorization", format!("Bearer {TOKEN}"))
			.header("content-type", "application/json")
			.body(Body::from(body.to_string()))
			.unwrap();
		send(state.clone(), request)
	};

	assert!(matches!(run_fetch_with_retry(&state, BCV).await, FetchRunOutcome::FailedAfterRetries { .. }), "validated by default");
	let (status, _, body) = call("GET", URI, "").await;
	assert_eq!((status, &body["data"]["active"]), (StatusCode::OK, &json!(false)), "{body}");

	for hours in ["0", "721"] {
		assert_eq!(call("PUT", URI, &format!(r#"{{"hours": {hours}}}"#)).await.0, StatusCode::BAD_REQUEST);
	}
	let (status, _, body) = call("PUT", "/admin/providers/ve_binance_p2p/tls-exception", "{}").await;
	assert_eq!(status, StatusCode::BAD_REQUEST, "always validated: {body}");
	assert_eq!(call("PUT", "/admin/providers/ve_nope/tls-exception", "{}").await.0, StatusCode::NOT_FOUND);
	assert_eq!(rates_count(&pool).await, 0);

	// Setting it also fetches the rates, in the background.
	let (status, _, body) = call("PUT", URI, "{}").await;
	assert_eq!((status, &body["data"]["active"]), (StatusCode::OK, &json!(true)), "{body}");
	for _ in 0..100 {
		if rates_count(&pool).await > 0 {
			break;
		}
		tokio::time::sleep(Duration::from_millis(50)).await;
	}
	assert_eq!(rates_count(&pool).await, 1, "fetched right away");

	// What a scheduled tick or a live request would do, without the lock.
	let provider = state.provider_registry.get(BCV).unwrap();
	let accepted = || super::job::accept_invalid_certs(Some(&pool), provider.as_ref(), BCV);
	assert!(accepted().await);
	assert!(!super::job::accept_invalid_certs(None, provider.as_ref(), BCV).await, "no database: validated");

	sqlx::query("UPDATE providers SET accept_invalid_certs_until = now() - interval '1 second' WHERE code = $1")
		.bind(BCV)
		.execute(&pool)
		.await
		.unwrap();
	assert!(!accepted().await, "expired");
	assert_eq!(call("GET", URI, "").await.2["data"]["active"], json!(false));

	assert_eq!(call("PUT", URI, r#"{"hours": 1}"#).await.0, StatusCode::OK);
	assert!(accepted().await);
	let (status, _, body) = call("DELETE", URI, "").await;
	assert_eq!((status, &body["data"]["active"]), (StatusCode::OK, &json!(false)), "{body}");
	assert!(!accepted().await, "removed");
}
