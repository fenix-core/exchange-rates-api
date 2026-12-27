// src/auth/quota.rs
//
// Request quotas for API-key traffic (roadmap Fase 4, spec 09
// `QuotaGuard`). Fixed UTC day / month buckets counted with an atomic
// INCR (+ expiry on creation) in the cache — Redis in production, so every
// replica shares the counters:
//
//   quota:u:{users_id}:d:{YYYYMMDD}   always counted (feeds /me/usage)
//   quota:u:{users_id}:m:{YYYYMM}
//   quota:k:{api_keys_id}:d:…         only when the key has its own cap
//
// User-level limits (override, else plan) do not apply while the user's
// trial runs. The request that crosses a limit is rejected with 429 and
// `Retry-After` until the bucket rolls over. A cache failure lets the
// request through: availability over enforcement.

use std::time::Duration;

use chrono::{DateTime, Datelike, NaiveDate, Utc};
use tracing::warn;

use super::extract::ApiKeyContext;
use crate::cache::{Cache, CacheKey, QuotaPeriod};
use crate::error::AppError;

const DAY_BUCKET_TTL: Duration = Duration::from_secs(2 * 24 * 3600);
const MONTH_BUCKET_TTL: Duration = Duration::from_secs(32 * 24 * 3600);

/// The most constraining limit after counting this request — what the
/// `X-RateLimit-*` headers report. `None` when nothing limits the request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct QuotaStatus {
	pub limit:      i64,
	pub remaining:  i64,
	pub reset_secs: u64,
}

pub fn day_period(now: DateTime<Utc>) -> QuotaPeriod {
	QuotaPeriod::Day(now.date_naive())
}

pub fn month_period(now: DateTime<Utc>) -> QuotaPeriod {
	QuotaPeriod::Month { year: now.year(), month: now.month() }
}

/// Period label as stored in the usage table (`d:YYYYMMDD`).
pub fn day_bucket(now: DateTime<Utc>) -> String {
	day_period(now).to_string()
}

/// Period label as stored in the usage table (`m:YYYYMM`).
pub fn month_bucket(now: DateTime<Utc>) -> String {
	month_period(now).to_string()
}

pub fn user_counter_key(users_id: i64, period: QuotaPeriod) -> CacheKey {
	CacheKey::user_quota(users_id, period)
}

/// Count one request against every applicable bucket and enforce limits.
pub async fn consume(cache: &Cache, context: &ApiKeyContext, now: DateTime<Utc>) -> Result<Option<QuotaStatus>, AppError> {
	let (day, month) = (day_period(now), month_period(now));
	let (day_reset, month_reset) = (secs_until_next_day(now), secs_until_next_month(now));
	let in_trial = context.trial_ends_at.is_some_and(|ends_at| ends_at > now);
	let user_limit = |limit: Option<i64>| if in_trial { None } else { limit };

	let counters = [
		(user_counter_key(context.users_id, day), DAY_BUCKET_TTL, user_limit(context.user_daily_quota), day_reset, "daily"),
		(
			user_counter_key(context.users_id, month),
			MONTH_BUCKET_TTL,
			user_limit(context.user_monthly_quota),
			month_reset,
			"monthly",
		),
		(CacheKey::key_quota(context.api_keys_id, day), DAY_BUCKET_TTL, context.key_daily_quota, day_reset, "key daily"),
		(
			CacheKey::key_quota(context.api_keys_id, month),
			MONTH_BUCKET_TTL,
			context.key_monthly_quota,
			month_reset,
			"key monthly",
		),
	];

	let mut tightest: Option<QuotaStatus> = None;
	for (index, (key, ttl, limit, reset_secs, label)) in counters.into_iter().enumerate() {
		// Key buckets are only kept for keys with their own cap.
		if index >= 2 && limit.is_none() {
			continue;
		}
		let count = match cache.incr_with_expire(&key, ttl).await {
			Ok(count) => count,
			Err(error) => {
				warn!(%error, %key, "Quota counter unavailable — request allowed.");
				continue;
			}
		};
		let Some(limit) = limit else {
			continue;
		};
		if count > limit {
			metrics::counter!(crate::metrics::QUOTA_EXCEEDED, "quota" => label.replace(' ', "_")).increment(1);
			return Err(AppError::TooManyRequests {
				detail:      format!("{label} quota of {limit} requests exceeded"),
				retry_after: reset_secs,
			});
		}
		let status = QuotaStatus { limit, remaining: limit - count, reset_secs };
		if tightest.is_none_or(|current| status.remaining < current.remaining) {
			tightest = Some(status);
		}
	}
	Ok(tightest)
}

/// Current value of a counter without counting (`/me/usage`).
pub async fn peek(cache: &Cache, key: &CacheKey) -> i64 {
	cache.get(key).await.ok().flatten().and_then(|value| value.parse().ok()).unwrap_or(0)
}

fn secs_until_next_day(now: DateTime<Utc>) -> u64 {
	let tomorrow = now.date_naive().succ_opt().unwrap_or(NaiveDate::MAX);
	secs_until(now, tomorrow)
}

fn secs_until_next_month(now: DateTime<Utc>) -> u64 {
	let date = now.date_naive();
	let (year, month) = if date.month() == 12 { (date.year() + 1, 1) } else { (date.year(), date.month() + 1) };
	secs_until(now, NaiveDate::from_ymd_opt(year, month, 1).unwrap_or(NaiveDate::MAX))
}

fn secs_until(now: DateTime<Utc>, date: NaiveDate) -> u64 {
	let boundary = date.and_hms_opt(0, 0, 0).map(|naive| naive.and_utc()).unwrap_or(now);
	u64::try_from((boundary - now).num_seconds()).unwrap_or(0).max(1)
}

#[cfg(test)]
mod tests {
	use super::*;
	use crate::cache::InMemoryCache;

	fn at(rfc3339: &str) -> DateTime<Utc> {
		DateTime::parse_from_rfc3339(rfc3339).unwrap().with_timezone(&Utc)
	}

	fn context(daily: Option<i64>, monthly: Option<i64>) -> ApiKeyContext {
		serde_json::from_value(serde_json::json!({
			"api_keys_id": 7, "users_id": 3, "prefix": "abcdefgh", "scopes": ["read"],
			"allowed_providers": null, "allowed_countries": null, "expires_at": null,
			"user_daily_quota": daily, "user_monthly_quota": monthly, "trial_ends_at": null,
			"key_daily_quota": null, "key_monthly_quota": null, "key_hash": "x"
		}))
		.unwrap()
	}

	#[tokio::test]
	async fn the_request_over_the_limit_gets_429_until_the_day_rolls_over() {
		let cache = Cache::InMemory(InMemoryCache::new());
		let now = at("2026-10-09T23:00:00Z");
		let key = context(Some(2), Some(100));
		assert_eq!(consume(&cache, &key, now).await.unwrap().unwrap().remaining, 1);
		assert_eq!(consume(&cache, &key, now).await.unwrap().unwrap().remaining, 0);
		match consume(&cache, &key, now).await {
			Err(AppError::TooManyRequests { retry_after, .. }) => assert_eq!(retry_after, 3600),
			other => panic!("expected 429, got {other:?}"),
		}
		let tomorrow = at("2026-10-10T00:00:01Z");
		assert!(consume(&cache, &key, tomorrow).await.is_ok(), "new bucket");
	}

	#[tokio::test]
	async fn trial_lifts_user_limits_but_still_counts() {
		let cache = Cache::InMemory(InMemoryCache::new());
		let now = at("2026-10-09T12:00:00Z");
		let mut key = context(Some(1), Some(1));
		key.trial_ends_at = Some(at("2026-10-20T00:00:00Z"));
		for _ in 0..3 {
			assert_eq!(consume(&cache, &key, now).await.unwrap(), None);
		}
		assert_eq!(peek(&cache, &user_counter_key(3, day_period(now))).await, 3);
	}

	#[tokio::test]
	async fn key_caps_apply_on_top_of_the_plan() {
		let cache = Cache::InMemory(InMemoryCache::new());
		let now = at("2026-10-09T12:00:00Z");
		let mut key = context(None, None);
		key.key_daily_quota = Some(1);
		assert!(consume(&cache, &key, now).await.is_ok());
		assert!(matches!(consume(&cache, &key, now).await, Err(AppError::TooManyRequests { .. })));
	}

	#[test]
	fn resets_are_the_next_utc_boundaries() {
		assert_eq!(secs_until_next_month(at("2026-12-31T23:59:00Z")), 60);
		assert_eq!(month_bucket(at("2026-10-09T12:00:00Z")), "m:202610");
		assert_eq!(day_bucket(at("2026-10-09T12:00:00Z")), "d:20261009");
	}
}
