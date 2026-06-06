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
// Out of scope (separate follow-up tasks already in the checklist):
//   * Redis `SET NX EX` distributed lock (`lock:fetch:{providers_id}`).
//   * `provider.validity_window(published_at)` integration.
//   * Cache invalidation on success.
//   * Webhook emission on success / failure.
//
// This module is consumed by the future job-registration code that wraps
// it inside `tokio_cron_scheduler::Job`; the cron handler clones the
// `AppState` (cheap — every field is `Arc`-backed) and calls
// [`run_fetch_with_retry`].

use std::time::Duration;

use chrono::Utc;
use rand::Rng;
use rust_decimal::Decimal;
use serde_json::Value as JsonValue;
use sqlx::PgPool;
use tracing::{debug, error, info, warn};

use crate::app_state::AppState;
use crate::providers::{FetchContext, ProviderError, RawRate};
use crate::repository::{
	currencies_repo,
	providers_repo,
	rate_fetch_attempts_repo,
	rates_repo,
};

/// Default user agent used by the scheduler's fetch context. Identifies the
/// binary to upstream sites and points at the project repo for contact.
const DEFAULT_USER_AGENT: &str =
	"exchange-rates-api/0.1.0 (+https://github.com/fenix-core/exchange-rate-api)";

/// Default fetch timeout — applies to one upstream call inside one
/// `provider.fetch()` invocation. The cron tick wraps the whole retry loop
/// in this same value per attempt.
const DEFAULT_FETCH_TIMEOUT: Duration = Duration::from_secs(60);

/// Retry policy mirroring the JSONB shape stored in `providers.retry_policy`:
/// `{"max_attempts": int, "base_delay_s": int, "max_delay_s": int,
///   "jitter": bool}`.
///
/// Use [`Self::from_jsonb`] to parse one out of the DB column. Missing or
/// invalid fields fall back to [`Self::DEFAULT`] — a permissive policy that
/// still bounds retries.
#[derive(Debug, Clone, Copy)]
pub struct RetryPolicy {
	pub max_attempts: u16,
	pub base_delay:   Duration,
	pub max_delay:    Duration,
	pub jitter:       bool,
}

impl RetryPolicy {
	/// Defensive baseline applied when the DB column is missing fields or
	/// when the operator passes a malformed override. Matches the SQL-side
	/// `DEFAULT '{"max_attempts":3,"base_delay_s":60,"max_delay_s":900,
	/// "jitter":true}'::jsonb` in `migrations/20260513025357_…`.
	pub const DEFAULT: Self = Self {
		max_attempts: 3,
		base_delay:   Duration::from_secs(60),
		max_delay:    Duration::from_secs(900),
		jitter:       true,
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

		Self { max_attempts, base_delay, max_delay, jitter }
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
		let exponent = u32::from((attempt - 1).min(31));
		let multiplier = 1u64.checked_shl(exponent).unwrap_or(u64::MAX);
		let raw_secs = self.base_delay.as_secs().saturating_mul(multiplier);
		let capped_secs = raw_secs.min(self.max_delay.as_secs());

		if !self.jitter || capped_secs == 0 {
			return Duration::from_secs(capped_secs);
		}

		// Equal jitter — keeps the floor at half the capped delay so a
		// random unlucky run never collapses the backoff entirely.
		let half = capped_secs / 2;
		let jitter_amount = rand::thread_rng().gen_range(0..=half);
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

		let ctx = build_fetch_context();
		match provider.fetch(&ctx).await {
			Ok(rates) => {
				let inserted = persist_rates(pool, providers_id, &rates).await;
				if attempt_id >= 0 {
					if let Err(error) = rate_fetch_attempts_repo::complete_success(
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
				if attempt_id >= 0 {
					if let Err(error) =
						rate_fetch_attempts_repo::complete_no_change(pool, attempt_id).await
					{
						warn!(
							provider = provider_code,
							attempt,
							%error,
							"Failed to close `rate_fetch_attempts` row as no_change."
						);
					}
				}
				// Spec 07 keeps retrying on `NoChange` to catch slightly
				// delayed publications. After the final attempt we return
				// `NoChange` as a terminal success.
				if attempt < policy.max_attempts {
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
				if attempt_id >= 0 {
					if let Err(error) = rate_fetch_attempts_repo::complete_failed(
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

			Err(error) => {
				let message = error.to_string();
				if attempt_id >= 0 {
					if let Err(audit_error) = rate_fetch_attempts_repo::complete_failed(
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

/// Build a minimal [`FetchContext`] for the next attempt. The
/// `previous_hashes` map is intentionally empty in this PR — populating it
/// from the DB requires either widening `rates_repo::RateRow` to expose
/// `source_hash` or a dedicated `latest_source_hashes_by_provider` query,
/// both of which belong to the rate_service / cache-invalidation tasks.
fn build_fetch_context() -> FetchContext {
	FetchContext {
		now:              Utc::now(),
		previous_hashes:  Default::default(),
		timeout:          DEFAULT_FETCH_TIMEOUT,
		user_agent:       DEFAULT_USER_AGENT.to_string(),
	}
}

/// Persist every `RawRate` returned by `provider.fetch()`. Idempotent via
/// `rates_repo::insert_rate`'s `ON CONFLICT DO NOTHING` on
/// `(providers_id, currencies_id, published_at)` — re-runs are no-ops.
///
/// Returns the count of rows that actually landed (Some-results from
/// `insert_rate`). Currencies that are not seeded in the catalog are
/// skipped with a warning so a single bad row never blocks the whole
/// batch.
async fn persist_rates(pool: &PgPool, providers_id: i64, rates: &[RawRate]) -> u32 {
	let base_currencies_id =
		match providers_repo::find_base_currencies_id_by_id(pool, providers_id).await {
			Ok(Some(id)) => id,
			Ok(None) => {
				warn!(
					providers_id,
					"Provider has no `base_currencies_id` row — skipping persist."
				);
				return 0;
			}
			Err(error) => {
				warn!(
					providers_id,
					%error,
					"DB error reading `base_currencies_id` — skipping persist."
				);
				return 0;
			}
		};

	let mut inserted: u32 = 0;
	for raw in rates {
		let currencies_id = match currencies_repo::find_id_by_code(pool, &raw.currency).await {
			Ok(Some(id)) => id,
			Ok(None) => {
				warn!(
					providers_id,
					currency = raw.currency,
					"Quote currency not seeded in the catalog — skipping this rate."
				);
				continue;
			}
			Err(error) => {
				warn!(
					providers_id,
					currency = raw.currency,
					%error,
					"DB error resolving quote currency — skipping this rate."
				);
				continue;
			}
		};

		let mut insert = rates_repo::InsertRate::new(
			providers_id,
			currencies_id,
			base_currencies_id,
			raw.rate,
			raw.published_at,
		);
		if let Some(inverted) = raw.inverted_rate {
			insert = insert.with_inverted_rate(inverted);
		} else if let Some(inverted) = inverted_or_zero(raw.rate) {
			// Compute when the provider did not. ZERO is preserved as
			// `None` so the column reflects "unknown" rather than
			// "infinitely small".
			insert = insert.with_inverted_rate(inverted);
		}
		insert = insert.with_source_hash(raw.source_hash.clone());
		if raw.raw != JsonValue::Null {
			insert = insert.with_raw(raw.raw.clone());
		}

		match rates_repo::insert_rate(pool, insert).await {
			Ok(Some(_)) => inserted += 1,
			Ok(None) => debug!(
				providers_id,
				currency = raw.currency,
				"Rate already persisted (idempotent skip)."
			),
			Err(error) => warn!(
				providers_id,
				currency = raw.currency,
				%error,
				"Failed to insert rate — skipping this row."
			),
		}
	}

	inserted
}

/// Compute `1 / rate` defensively. Returns `None` on division-by-zero so
/// the caller can decide whether to omit the column.
fn inverted_or_zero(rate: Decimal) -> Option<Decimal> {
	if rate.is_zero() {
		None
	} else {
		Decimal::ONE.checked_div(rate)
	}
}



#[cfg(test)]
mod tests {
	use super::*;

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
		};
		// `attempt - 1` shifted by ~65535 must NOT overflow `u64`.
		assert_eq!(policy.delay_for_attempt(u16::MAX), Duration::from_secs(900));
	}
}
