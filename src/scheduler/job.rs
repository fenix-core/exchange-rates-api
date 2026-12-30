// src/scheduler/job.rs
//
// Generic fetch-with-retry orchestrator consumed by every scheduled cron
// tick. Translates `provider.fetch()` into an auditable + persistable
// pipeline:
//
//   1. Look up the configured `retry_policy` for the provider.
//   2. For each attempt (1..=max_attempts):
//        - Insert a `rate_fetch_attempts` row in the `retrying` state.
//        - Call `provider.fetch(&ctx)`.
//        - Map the result to a terminal `fetch_result` (`success`,
//          `no_change`, `failed`) and close the attempt row.
//        - On success → persist each `RawRate` via `rates_repo::insert_rate`
//          (idempotent on `(providers_id, currencies_id, published_at)`).
//        - On `RateLimited` → honour the upstream-provided `retry_after_s`.
//        - On any retryable failure → exponential backoff + (optional)
//          jitter via [`RetryPolicy::delay_for_attempt`].
//   3. Return a [`FetchRunOutcome`] summarising the run for metrics /
//      callers / tests.
//
// Persistence goes through `rate_service::persist_raw_rates`, which stamps
// each row with the validity window from the provider's `validity_rule`. A
// successful run that inserted rows drops the provider's cached payload so
// the next request reads the fresh rates.
//
// Concurrency: each run takes `lock:fetch:{providers_id}` via `SET NX EX`
// on the shared cache (spec 05-cache) so only one replica fetches per tick.
// With the in-memory backend the lock is process-local, which still
// prevents overlapping ticks inside one process.
//
// `FetchContext::previous_hashes` is filled from the latest stored
// `source_hash` per currency so providers can answer `NoChange`.
//
// Out of scope (separate follow-up task already in the checklist):
//   * Webhook emission on success / failure.
//
// This module is consumed by the future job-registration code that wraps
// it inside `tokio_cron_scheduler::Job`; the cron handler clones the
// `AppState` (cheap — every field is `Arc`-backed) and calls
// [`run_fetch_with_retry`].

use std::time::Duration;

use chrono::{DateTime, Utc};
use rand::RngExt;
use serde_json::Value as JsonValue;
use tracing::{debug, error, info, warn};

use std::collections::HashMap;
use std::sync::Arc;

use sqlx::PgPool;
use uuid::Uuid;

use crate::app_state::AppState;
use crate::cache::{Cache, CacheKey};
use crate::providers::{CurrencyCode, ExchangeProvider, FetchContext, ProviderError};
use crate::providers::calendar::CalendarPolicy;
use crate::providers::holidays::HolidayCalendar;
use crate::repository::{events_repo, holidays_repo, providers_repo, rate_fetch_attempts_repo, rates_repo};
use crate::services::rate_service;

/// Default user agent used by the scheduler's fetch context. Identifies the
/// binary to upstream sites and points at the project repo for contact.
const DEFAULT_USER_AGENT: &str =
	"exchange-rates-api/0.1.0 (+https://github.com/fenix-core/exchange-rates-api)";

/// Default fetch timeout — applies to one upstream call inside one
/// `provider.fetch()` invocation. The cron tick wraps the whole retry loop
/// in this same value per attempt.
const DEFAULT_FETCH_TIMEOUT: Duration = Duration::from_secs(60);

/// Default TTL of the per-provider fetch lock. Overridable through
/// `SCHEDULER_LOCK_TTL_S`. The TTL is a safety net for crashed holders —
/// a healthy run releases the lock explicitly when it finishes.
pub(super) const DEFAULT_LOCK_TTL: Duration = Duration::from_secs(300);

/// How the wait between attempts grows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Backoff {
	/// `base × 2^(attempt-1)`, capped at `max_delay`.
	Exponential,
	/// Always `base_delay` (capped at `max_delay`) — e.g. "check BCV every
	/// 10 minutes until the new rate shows up".
	Fixed,
}

/// Retry policy mirroring the JSONB shape stored in `providers.retry_policy`:
/// `{"max_attempts": int, "base_delay_s": int, "max_delay_s": int,
///   "jitter": bool, "backoff": "exponential"|"fixed",
///   "retry_on_no_change": bool}`.
///
/// Use [`Self::from_jsonb`] to parse one out of the DB column. Missing or
/// invalid fields fall back to [`Self::DEFAULT`] — a permissive policy that
/// still bounds retries.
#[derive(Debug, Clone, Copy)]
pub struct RetryPolicy {
	pub max_attempts:       u16,
	pub base_delay:         Duration,
	pub max_delay:          Duration,
	pub jitter:             bool,
	pub backoff:            Backoff,
	/// Keep retrying when the upstream still serves what is already stored
	/// (`NoChange`) — for sources that publish around a known time but may
	/// be late. `false` ends the run on the first `NoChange`.
	pub retry_on_no_change: bool,
}

impl RetryPolicy {
	/// Defensive baseline applied when the DB column is missing fields or
	/// when the operator passes a malformed override. Matches the SQL-side
	/// `DEFAULT '{"max_attempts":3,"base_delay_s":60,"max_delay_s":900,
	/// "jitter":true}'::jsonb` in `migrations/20260513025357_…`.
	pub const DEFAULT: Self = Self {
		max_attempts:       3,
		base_delay:         Duration::from_secs(60),
		max_delay:          Duration::from_secs(900),
		jitter:             true,
		backoff:            Backoff::Exponential,
		retry_on_no_change: true,
	};

	/// Parse a `providers.retry_policy` JSONB value. Per-field defaults are
	/// applied independently: an object missing `jitter` keeps the rest of
	/// its supplied values intact and only inherits `jitter` from the
	/// baseline. Anything that is not a JSON object falls back to the full
	/// [`Self::DEFAULT`].
	pub fn from_jsonb(value: &JsonValue) -> Self {
		let Some(object) = value.as_object() else {
			return Self::DEFAULT;
		};

		let max_attempts = object
			.get("max_attempts")
			.and_then(JsonValue::as_u64)
			.and_then(|raw| u16::try_from(raw).ok())
			.filter(|attempts| *attempts >= 1)
			.unwrap_or(Self::DEFAULT.max_attempts);

		let base_delay = object
			.get("base_delay_s")
			.and_then(JsonValue::as_u64)
			.map(Duration::from_secs)
			.unwrap_or(Self::DEFAULT.base_delay);

		let max_delay = object
			.get("max_delay_s")
			.and_then(JsonValue::as_u64)
			.map(Duration::from_secs)
			.unwrap_or(Self::DEFAULT.max_delay);

		let jitter = object
			.get("jitter")
			.and_then(JsonValue::as_bool)
			.unwrap_or(Self::DEFAULT.jitter);

		let backoff = match object.get("backoff").and_then(JsonValue::as_str) {
			Some("fixed") => Backoff::Fixed,
			Some("exponential") | None => Backoff::Exponential,
			Some(other) => {
				warn!(backoff = other, "Unknown `retry_policy.backoff` — using exponential.");
				Backoff::Exponential
			}
		};

		let retry_on_no_change = object
			.get("retry_on_no_change")
			.and_then(JsonValue::as_bool)
			.unwrap_or(Self::DEFAULT.retry_on_no_change);

		Self { max_attempts, base_delay, max_delay, jitter, backoff, retry_on_no_change }
	}

	/// Exponential backoff: each attempt doubles the previous delay, capped
	/// at `max_delay`. `attempt` is 1-based — the first failure waits
	/// `base_delay` before the second try.
	///
	/// When `jitter = true` the deterministic value is randomised within
	/// `[capped/2, capped]` (equal-jitter), reducing thundering-herd risk
	/// across a fleet of replicas without ever returning a delay shorter
	/// than half the spec.
	pub fn delay_for_attempt(&self, attempt: u16) -> Duration {
		let attempt = attempt.max(1);
		// `attempt - 1` capped at 31 keeps the left-shift safely inside `u64`.
		let exponent = match self.backoff {
			Backoff::Exponential => u32::from((attempt - 1).min(31)),
			Backoff::Fixed => 0,
		};
		let multiplier = 1u64.checked_shl(exponent).unwrap_or(u64::MAX);
		let raw_secs = self.base_delay.as_secs().saturating_mul(multiplier);
		let capped_secs = raw_secs.min(self.max_delay.as_secs());

		if !self.jitter || capped_secs == 0 {
			return Duration::from_secs(capped_secs);
		}

		// Equal jitter — keeps the floor at half the capped delay so a
		// random unlucky run never collapses the backoff entirely.
		let half = capped_secs / 2;
		let jitter_amount = rand::rng().random_range(0..=half);
		Duration::from_secs(half + jitter_amount)
	}
}

/// Outcome of a complete `run_fetch_with_retry` run. Returned so the
/// caller can drive metrics / logging without re-reading the audit table.
#[derive(Debug, Clone)]
pub enum FetchRunOutcome {
	/// At least one `provider.fetch()` returned `Ok(rates)` and we tried
	/// to persist them. `rates_inserted` counts the rows that landed in
	/// `rates` — `ON CONFLICT DO NOTHING` collisions are excluded.
	Success { rates_inserted: u32 },

	/// The upstream replied that nothing changed since the previous
	/// `source_hash`. Treated as a terminal success — no retries.
	NoChange,

	/// Every attempt failed. The last error string is included so a
	/// caller can surface it without querying `rate_fetch_attempts`.
	FailedAfterRetries { final_error: String },

	/// `AppState.pool` was `None` — the binary is running stateless.
	/// The scheduler cannot audit attempts, so the fetch is not even
	/// attempted.
	SkippedNoPool,

	/// The code passed to `run_fetch_with_retry` is not registered in
	/// `AppState.provider_registry`. The job runner cannot dispatch.
	SkippedProviderNotRegistered,

	/// The provider code is registered in the binary but no
	/// `providers` row exists in the catalog. Without a `providers_id`
	/// we cannot audit attempts or persist rates.
	SkippedProviderNotInCatalog,

	/// Another run (this or another replica) holds
	/// `lock:fetch:{providers_id}`. The tick is skipped.
	SkippedLocked,

	/// The provider's `calendar_policy` says the source does not publish
	/// today (weekend, holiday, `skip_dates`). Nothing was fetched.
	SkippedNonBusinessDay,
}

impl FetchRunOutcome {
	/// Low-cardinality name for metrics and logs.
	pub fn label(&self) -> &'static str {
		match self {
			Self::Success { .. } => "success",
			Self::NoChange => "no_change",
			Self::FailedAfterRetries { .. } => "failed",
			Self::SkippedNoPool => "skipped_no_pool",
			Self::SkippedProviderNotRegistered => "skipped_not_registered",
			Self::SkippedProviderNotInCatalog => "skipped_not_in_catalog",
			Self::SkippedLocked => "skipped_locked",
			Self::SkippedNonBusinessDay => "skipped_non_business_day",
		}
	}
}

/// Entry point of a scheduled cron tick: honour the provider's publication
/// calendar (ADR 0013), then run [`run_fetch_with_retry`]. Calendar lookup
/// failures fail open — a DB hiccup must not silence a publication day.
pub async fn run_scheduled_tick(state: &AppState, provider_code: &str) -> FetchRunOutcome {
	let started = std::time::Instant::now();
	let outcome = run_scheduled_tick_at(state, provider_code, Utc::now()).await;
	let labels = [("provider", provider_code.to_owned()), ("outcome", outcome.label().to_owned())];
	metrics::counter!(crate::metrics::PROVIDER_FETCHES, &labels).increment(1);
	metrics::histogram!(crate::metrics::PROVIDER_FETCH_DURATION, &labels).record(started.elapsed().as_secs_f64());
	outcome
}

/// [`run_scheduled_tick`] with an explicit clock (tests).
pub async fn run_scheduled_tick_at(state: &AppState, provider_code: &str, now: DateTime<Utc>) -> FetchRunOutcome {
	if let Some(pool) = state.pool.as_ref()
		&& let Some(local_date) = non_business_day(pool, provider_code, now).await
	{
		info!(provider = provider_code, %local_date, "Not a business day for this provider — tick skipped.");
		return FetchRunOutcome::SkippedNonBusinessDay;
	}
	run_fetch_with_retry(state, provider_code).await
}

/// `Some(local date)` when `now` falls on a non-business day of the
/// provider's calendar; `None` when it is a business day or when the
/// calendar cannot be loaded.
async fn non_business_day(pool: &PgPool, provider_code: &str, now: DateTime<Utc>) -> Option<chrono::NaiveDate> {
	let providers_id = providers_repo::find_id_by_code(pool, provider_code).await.ok()??;
	let context = match providers_repo::find_validity_context_by_id(pool, providers_id).await {
		Ok(Some(context)) => context,
		Ok(None) => return None,
		Err(error) => {
			warn!(provider = provider_code, %error, "DB error loading calendar_policy — running the tick anyway.");
			return None;
		}
	};
	let calendar = CalendarPolicy::from_jsonb(
		context.calendar_policy.as_ref(),
		context.timezone.parse().unwrap_or(chrono_tz::UTC),
	);
	let holidays = holidays_repo::load_calendar_for_country(pool, &context.country_code)
		.await
		.unwrap_or_else(|error| {
			warn!(provider = provider_code, %error, "DB error loading holidays — ignoring them for this tick.");
			HolidayCalendar::empty()
		});
	let local_date = calendar.local_date(now);
	(!calendar.is_business_day(local_date, &holidays)).then_some(local_date)
}

/// Drive one cron tick for `provider_code`. See the module-level docs for
/// the full pipeline; pre/post-conditions:
///
/// * **Pre**: `state.pool` is `Some(_)`, `provider_code` is registered in
///   both `state.provider_registry` AND the `providers` table. Missing any
///   of these returns a `Skipped*` outcome and does NOT panic.
/// * **Post**: zero or more rows in `rate_fetch_attempts` describing every
///   attempt; zero or more rows added to `rates` on success.
///
/// This function NEVER panics — every fallible operation is logged at an
/// appropriate level and surfaced as a `FetchRunOutcome`. The cron
/// scheduler treats every tick as best-effort and the next tick recovers
/// from any transient issue.
pub async fn run_fetch_with_retry(state: &AppState, provider_code: &str) -> FetchRunOutcome {
	let Some(pool) = state.pool.as_ref() else {
		warn!(provider = provider_code, "No DB pool configured — skipping scheduled fetch.");
		return FetchRunOutcome::SkippedNoPool;
	};

	let Some(provider) = state.provider_registry.get(provider_code) else {
		warn!(
			provider = provider_code,
			"Provider not registered in the in-process registry — skipping scheduled fetch."
		);
		return FetchRunOutcome::SkippedProviderNotRegistered;
	};

	let providers_id = match providers_repo::find_id_by_code(pool, provider_code).await {
		Ok(Some(id)) => id,
		Ok(None) => {
			warn!(
				provider = provider_code,
				"Provider not seeded in the `providers` catalog — skipping scheduled fetch."
			);
			return FetchRunOutcome::SkippedProviderNotInCatalog;
		}
		Err(error) => {
			error!(
				provider = provider_code,
				%error,
				"DB error resolving provider id — skipping scheduled fetch."
			);
			return FetchRunOutcome::SkippedProviderNotInCatalog;
		}
	};

	let policy = match providers_repo::find_retry_policy_by_id(pool, providers_id).await {
		Ok(Some(value)) => RetryPolicy::from_jsonb(&value),
		Ok(None) => {
			debug!(
				provider = provider_code,
				"`providers.retry_policy` is NULL or missing — using default policy."
			);
			RetryPolicy::DEFAULT
		}
		Err(error) => {
			warn!(
				provider = provider_code,
				%error,
				"DB error reading `retry_policy` — using default policy."
			);
			RetryPolicy::DEFAULT
		}
	};

	let lock_key = CacheKey::fetch_lock(providers_id);
	let lock_token = Uuid::new_v4().to_string();
	match state.cache.set_nx(&lock_key, &lock_token, state.settings.fetch_lock_ttl).await {
		Ok(true) => {}
		Ok(false) => {
			info!(provider = provider_code, "Fetch lock held by another run — skipping this tick.");
			return FetchRunOutcome::SkippedLocked;
		}
		Err(error) => warn!(
			provider = provider_code,
			%error,
			"Cache error acquiring fetch lock — proceeding without it."
		),
	}

	let outcome = run_attempts(state, pool, provider, provider_code, providers_id, policy).await;
	release_lock(&state.cache, &lock_key, &lock_token).await;
	outcome
}

/// The retry loop proper. Split from [`run_fetch_with_retry`] so the lock
/// is released on every exit path.
async fn run_attempts(
	state:         &AppState,
	pool:          &PgPool,
	provider:      Arc<dyn ExchangeProvider>,
	provider_code: &str,
	providers_id:  i64,
	policy:        RetryPolicy,
) -> FetchRunOutcome {
	let previous_hashes = match rates_repo::latest_source_hashes(pool, providers_id).await {
		Ok(hashes) => hashes,
		Err(error) => {
			warn!(
				provider = provider_code,
				%error,
				"DB error loading previous source hashes — NoChange detection disabled for this run."
			);
			HashMap::new()
		}
	};

	let mut last_error: Option<String> = None;

	for attempt in 1..=policy.max_attempts {
		let attempt_id =
			match rate_fetch_attempts_repo::start_attempt(pool, providers_id, attempt as i16).await {
				Ok(id) => id,
				Err(error) => {
					// We cannot audit this attempt — keep retrying anyway,
					// but log loudly so the operator sees the gap.
					error!(
						provider = provider_code,
						attempt,
						%error,
						"Failed to insert `rate_fetch_attempts` row — proceeding without audit."
					);
					-1
				}
			};

		// Read on every attempt: an exception set meanwhile applies to the next one.
		let ctx = FetchContext {
			accept_invalid_certs: accept_invalid_certs(Some(pool), provider.as_ref(), provider_code).await,
			..build_fetch_context(previous_hashes.clone())
		};
		match provider.fetch(&ctx).await {
			Ok(rates) => {
				let inserted = match rate_service::persist_raw_rates(pool, providers_id, &rates).await {
					Ok(inserted) => inserted,
					Err(error) => {
						warn!(
							provider = provider_code,
							attempt,
							%error,
							"DB error persisting fetched rates."
						);
						0
					}
				};
				if inserted > 0 {
					rate_service::invalidate_cache(&state.cache, provider_code).await;
					rate_service::refresh_aggregates(state, provider_code).await;
				}
				if attempt_id >= 0
					&& let Err(error) = rate_fetch_attempts_repo::complete_success(
						pool,
						attempt_id,
						inserted as i32,
					)
					.await
				{
					warn!(
						provider = provider_code,
						attempt,
						%error,
						"Failed to close `rate_fetch_attempts` row as success."
					);
				}
				info!(
					provider = provider_code,
					attempt,
					inserted,
					"Scheduled fetch succeeded."
				);
				return FetchRunOutcome::Success { rates_inserted: inserted };
			}

			Err(ProviderError::NoChange) => {
				if attempt_id >= 0
					&& let Err(error) =
						rate_fetch_attempts_repo::complete_no_change(pool, attempt_id).await
				{
					warn!(
						provider = provider_code,
						attempt,
						%error,
						"Failed to close `rate_fetch_attempts` row as no_change."
					);
				}
				// Spec 07 keeps retrying on `NoChange` to catch slightly
				// delayed publications (configurable per provider). After
				// the final attempt we return `NoChange` as a terminal
				// success.
				if policy.retry_on_no_change && attempt < policy.max_attempts {
					let delay = policy.delay_for_attempt(attempt);
					debug!(
						provider = provider_code,
						attempt,
						?delay,
						"Upstream returned NoChange; sleeping before retry."
					);
					tokio::time::sleep(delay).await;
					continue;
				}
				info!(provider = provider_code, "Scheduled fetch terminated with NoChange.");
				return FetchRunOutcome::NoChange;
			}

			Err(ProviderError::RateLimited { retry_after_s }) => {
				let message = format!("rate_limited (retry_after={retry_after_s}s)");
				if attempt_id >= 0
					&& let Err(error) = rate_fetch_attempts_repo::complete_failed(
						pool, attempt_id, &message,
					)
					.await
				{
					warn!(
						provider = provider_code,
						attempt,
						%error,
						"Failed to close `rate_fetch_attempts` row as failed."
					);
				}
				last_error = Some(message);
				if attempt < policy.max_attempts {
					let upstream_delay = Duration::from_secs(retry_after_s);
					warn!(
						provider = provider_code,
						attempt,
						?upstream_delay,
						"Upstream rate-limited us; honouring Retry-After before retry."
					);
					tokio::time::sleep(upstream_delay).await;
					continue;
				}
			}

			// Circuit open: retrying inside this run would only be rejected
			// again. Record it and stop; the next scheduled run tries again.
			Err(error @ ProviderError::Unavailable { .. }) => {
				let message = error.to_string();
				if attempt_id >= 0
					&& let Err(audit_error) = rate_fetch_attempts_repo::complete_failed(pool, attempt_id, &message).await
				{
					warn!(provider = provider_code, attempt, %audit_error, "Failed to close `rate_fetch_attempts` row as failed.");
				}
				warn!(provider = provider_code, error = %message, "Scheduled fetch skipped — circuit open.");
				last_error = Some(message);
				break;
			}

			Err(error) => {
				let message = error.to_string();
				if attempt_id >= 0
					&& let Err(audit_error) = rate_fetch_attempts_repo::complete_failed(
						pool, attempt_id, &message,
					)
					.await
				{
					warn!(
						provider = provider_code,
						attempt,
						%audit_error,
						"Failed to close `rate_fetch_attempts` row as failed."
					);
				}
				last_error = Some(message.clone());
				if attempt < policy.max_attempts {
					let delay = policy.delay_for_attempt(attempt);
					warn!(
						provider = provider_code,
						attempt,
						?delay,
						error = %message,
						"Scheduled fetch attempt failed; retrying after backoff."
					);
					tokio::time::sleep(delay).await;
					continue;
				}
			}
		}
	}

	let final_error =
		last_error.unwrap_or_else(|| "fetch failed after max_attempts".to_string());
	let payload = serde_json::json!({
		"provider": provider_code,
		"attempts": policy.max_attempts,
		"error": final_error,
		"failed_at": Utc::now(),
	});
	if let Err(error) = events_repo::record_fetch_failed(pool, providers_id, payload).await {
		warn!(provider = provider_code, %error, "Failed to record provider.fetch_failed event.");
	}
	error!(
		provider = provider_code,
		max_attempts = policy.max_attempts,
		error = %final_error,
		"Scheduled fetch failed after exhausting retries."
	);
	FetchRunOutcome::FailedAfterRetries { final_error }
}



// =====================================================================
// Helpers
// =====================================================================

/// Build the [`FetchContext`] for a fetch attempt (scheduler retries and
/// live HTTP fallbacks share timeout + user agent).
pub fn build_fetch_context(previous_hashes: HashMap<CurrencyCode, String>) -> FetchContext {
	FetchContext {
		now:              Utc::now(),
		previous_hashes,
		timeout:          DEFAULT_FETCH_TIMEOUT,
		user_agent:       DEFAULT_USER_AGENT.to_string(),
		include_history:  false,
		accept_invalid_certs: false,
	}
}

/// Whether staff currently accept invalid TLS certificates from this source.
/// Certificates are validated in every other case: no database, database
/// error, or a provider that does not support the exception.
pub async fn accept_invalid_certs(pool: Option<&PgPool>, provider: &dyn ExchangeProvider, provider_code: &str) -> bool {
	let Some(pool) = pool.filter(|_| provider.supports_invalid_certs()) else {
		return false;
	};
	providers_repo::accepts_invalid_certs(pool, provider_code).await.unwrap_or_else(|error| {
		warn!(provider = provider_code, %error, "DB error reading the TLS exception — validating the certificate.");
		false
	})
}

/// Release the fetch lock only when we still own it. GET + DEL is not
/// atomic: if our TTL expired and another run took the lock between both
/// calls we could drop theirs. The window is tiny (TTL ≫ run time) and the
/// worst case is one duplicate, idempotent fetch.
async fn release_lock(cache: &Cache, lock_key: &CacheKey, lock_token: &str) {
	match cache.get(lock_key).await {
		Ok(Some(current)) if current == lock_token => {
			if let Err(error) = cache.del(lock_key).await {
				warn!(%lock_key, %error, "Failed to release fetch lock; it will expire on its own.");
			}
		}
		Ok(_) => debug!(%lock_key, "Fetch lock no longer ours (expired or taken over)."),
		Err(error) => warn!(%lock_key, %error, "Cache error releasing fetch lock; it will expire on its own."),
	}
}



#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn retry_policy_parses_backoff_and_no_change_flag() {
		let value = serde_json::json!({
			"max_attempts": 7, "base_delay_s": 600, "max_delay_s": 600,
			"jitter": false, "backoff": "fixed", "retry_on_no_change": false,
		});
		let policy = RetryPolicy::from_jsonb(&value);
		assert_eq!(policy.backoff, Backoff::Fixed);
		assert!(!policy.retry_on_no_change);
		// Fixed: every wait is the base delay.
		for attempt in 1..=6 {
			assert_eq!(policy.delay_for_attempt(attempt), Duration::from_secs(600));
		}
		assert_eq!(RetryPolicy::from_jsonb(&serde_json::json!({})).backoff, Backoff::Exponential);
		assert!(RetryPolicy::from_jsonb(&serde_json::json!({})).retry_on_no_change);
	}

	#[test]
	fn retry_policy_default_matches_db_seed() {
		let policy = RetryPolicy::DEFAULT;
		assert_eq!(policy.max_attempts, 3);
		assert_eq!(policy.base_delay,   Duration::from_secs(60));
		assert_eq!(policy.max_delay,    Duration::from_secs(900));
		assert!(policy.jitter);
	}

	#[test]
	fn retry_policy_from_jsonb_parses_full_object() {
		let value = serde_json::json!({
			"max_attempts": 5,
			"base_delay_s": 30,
			"max_delay_s":  600,
			"jitter":       false,
		});
		let policy = RetryPolicy::from_jsonb(&value);
		assert_eq!(policy.max_attempts, 5);
		assert_eq!(policy.base_delay,   Duration::from_secs(30));
		assert_eq!(policy.max_delay,    Duration::from_secs(600));
		assert!(!policy.jitter);
	}

	#[test]
	fn retry_policy_from_jsonb_falls_back_per_field() {
		// Missing fields inherit from DEFAULT individually rather than
		// taking the whole baseline — operators can override one knob
		// without restating the rest.
		let value = serde_json::json!({ "max_attempts": 7 });
		let policy = RetryPolicy::from_jsonb(&value);
		assert_eq!(policy.max_attempts, 7);
		assert_eq!(policy.base_delay,   RetryPolicy::DEFAULT.base_delay);
		assert_eq!(policy.max_delay,    RetryPolicy::DEFAULT.max_delay);
		assert_eq!(policy.jitter,       RetryPolicy::DEFAULT.jitter);
	}

	#[test]
	fn retry_policy_from_jsonb_rejects_non_object() {
		let value = serde_json::json!("oops");
		let policy = RetryPolicy::from_jsonb(&value);
		assert_eq!(policy.max_attempts, RetryPolicy::DEFAULT.max_attempts);
		assert_eq!(policy.base_delay,   RetryPolicy::DEFAULT.base_delay);
	}

	#[test]
	fn retry_policy_from_jsonb_rejects_invalid_max_attempts() {
		// `0` would loop forever (or never) — fall back to the default.
		let value = serde_json::json!({ "max_attempts": 0 });
		let policy = RetryPolicy::from_jsonb(&value);
		assert_eq!(policy.max_attempts, RetryPolicy::DEFAULT.max_attempts);
	}

	#[test]
	fn delay_for_attempt_doubles_until_cap_without_jitter() {
		let policy = RetryPolicy {
			max_attempts: 10,
			base_delay:   Duration::from_secs(10),
			max_delay:    Duration::from_secs(200),
			jitter:       false,
			..RetryPolicy::DEFAULT
		};
		assert_eq!(policy.delay_for_attempt(1), Duration::from_secs(10));
		assert_eq!(policy.delay_for_attempt(2), Duration::from_secs(20));
		assert_eq!(policy.delay_for_attempt(3), Duration::from_secs(40));
		assert_eq!(policy.delay_for_attempt(4), Duration::from_secs(80));
		assert_eq!(policy.delay_for_attempt(5), Duration::from_secs(160));
		// Capped at max_delay from attempt 6 onwards.
		assert_eq!(policy.delay_for_attempt(6), Duration::from_secs(200));
		assert_eq!(policy.delay_for_attempt(7), Duration::from_secs(200));
	}

	#[test]
	fn delay_for_attempt_with_jitter_stays_in_equal_band() {
		let policy = RetryPolicy {
			max_attempts: 10,
			base_delay:   Duration::from_secs(100),
			max_delay:    Duration::from_secs(100),
			jitter:       true,
			..RetryPolicy::DEFAULT
		};
		// Capped value = 100 → equal-jitter band [50, 100].
		for _ in 0..32 {
			let delay = policy.delay_for_attempt(1).as_secs();
			assert!(
				(50..=100).contains(&delay),
				"jittered delay {} fell outside [50, 100]",
				delay
			);
		}
	}

	#[test]
	fn delay_for_attempt_handles_attempt_zero_as_one() {
		let policy = RetryPolicy {
			max_attempts: 3,
			base_delay:   Duration::from_secs(10),
			max_delay:    Duration::from_secs(100),
			jitter:       false,
			..RetryPolicy::DEFAULT
		};
		// Defensive — 0 should not panic on the underflow in `attempt - 1`.
		assert_eq!(policy.delay_for_attempt(0), Duration::from_secs(10));
	}

	#[test]
	fn delay_for_attempt_caps_large_attempt_without_overflow() {
		let policy = RetryPolicy {
			max_attempts: u16::MAX,
			base_delay:   Duration::from_secs(60),
			max_delay:    Duration::from_secs(900),
			jitter:       false,
			..RetryPolicy::DEFAULT
		};
		// `attempt - 1` shifted by ~65535 must NOT overflow `u64`.
		assert_eq!(policy.delay_for_attempt(u16::MAX), Duration::from_secs(900));
	}
}
