// src/cache/key.rs
//
// Every key the application stores in the cache. `CacheKey` can only be built
// through the named constructors below, so each namespace has exactly one
// definition: readers, writers and invalidation cannot drift apart, and two
// features cannot collide on a prefix. The wire formats are unchanged from
// the previous ad-hoc `format!` calls, so deploying this keeps existing
// entries valid.

use std::fmt;
use std::net::IpAddr;

use uuid::Uuid;

use crate::providers::TradeSide;
use crate::services::rate_service::RateSelection;

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct CacheKey(String);

/// Quota period of a usage counter.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QuotaPeriod {
	/// `YYYYMMDD` (UTC).
	Day(chrono::NaiveDate),
	/// `YYYYMM` (UTC).
	Month { year: i32, month: u32 },
}

impl fmt::Display for QuotaPeriod {
	fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
		match self {
			Self::Day(date) => write!(formatter, "d:{}", date.format("%Y%m%d")),
			Self::Month { year, month } => write!(formatter, "m:{year:04}{month:02}"),
		}
	}
}

impl CacheKey {
	/// Full payload of a provider (every quote currency) for one book side
	/// and selection. `Mid` keeps the historical `rate:{code}:all:current`.
	pub fn rates(provider_code: &str, side: TradeSide, selection: RateSelection) -> Self {
		let base = match side {
			TradeSide::Mid => format!("rate:{provider_code}:all:current"),
			side => format!("rate:{provider_code}:{}:all:current", side.as_str()),
		};
		Self(match selection {
			RateSelection::Current => base,
			RateSelection::Next => format!("{base}:next"),
		})
	}

	/// Every rates key of a provider (all sides, current and next).
	pub fn all_rates(provider_code: &str) -> Vec<Self> {
		let mut keys = Vec::with_capacity(6);
		for side in [TradeSide::Mid, TradeSide::Buy, TradeSide::Sell] {
			for selection in [RateSelection::Current, RateSelection::Next] {
				keys.push(Self::rates(provider_code, side, selection));
			}
		}
		keys
	}

	/// Resolved API key context, by public key prefix.
	pub fn api_key(prefix: &str) -> Self {
		Self(format!("auth:key:{prefix}"))
	}

	/// Assigned staff roles of a user, with their permissions.
	pub fn permissions(users_id: i64) -> Self {
		Self(format!("auth:perms:{users_id}"))
	}

	/// Distributed lock of a provider's scheduled fetch.
	pub fn fetch_lock(providers_id: i64) -> Self {
		Self(format!("lock:fetch:{providers_id}"))
	}

	/// Per-IP request counter of a rate-limit scope for one minute.
	pub fn rate_limit(scope: &str, client: &str, minute: i64) -> Self {
		Self(format!("rl:{scope}:{client}:{minute}"))
	}

	/// Sign-in attempts on an account in one window: from any IP, or only
	/// from `known_ip`.
	pub fn login_attempts(account: &str, known_ip: Option<IpAddr>, window: i64) -> Self {
		Self(match known_ip {
			Some(ip) => format!("rl:login:{account}:ip:{ip}:{window}"),
			None => format!("rl:login:{account}:{window}"),
		})
	}

	/// Marks an IP the account signed in from.
	pub fn login_known_ip(account: &str, ip: IpAddr) -> Self {
		Self(format!("auth:known-ip:{account}:{ip}"))
	}

	/// Webhook test sends of a user for one minute.
	pub fn webhook_test_limit(user: Uuid, minute: i64) -> Self {
		Self(format!("rl:webhook-test:{user}:{minute}"))
	}

	/// Usage counter of a user (all of their keys) for a period.
	pub fn user_quota(users_id: i64, period: QuotaPeriod) -> Self {
		Self(format!("quota:u:{users_id}:{period}"))
	}

	/// Usage counter of one API key for a period.
	pub fn key_quota(api_keys_id: i64, period: QuotaPeriod) -> Self {
		Self(format!("quota:k:{api_keys_id}:{period}"))
	}

	pub fn as_str(&self) -> &str {
		&self.0
	}
}

impl fmt::Display for CacheKey {
	fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
		formatter.write_str(&self.0)
	}
}

#[cfg(test)]
mod tests {
	use chrono::NaiveDate;

	use super::*;

	#[test]
	fn wire_formats_are_unchanged() {
		assert_eq!(CacheKey::rates("ve_bcv", TradeSide::Mid, RateSelection::Current).as_str(), "rate:ve_bcv:all:current");
		assert_eq!(
			CacheKey::rates("ve_binance_p2p", TradeSide::Buy, RateSelection::Next).as_str(),
			"rate:ve_binance_p2p:buy:all:current:next"
		);
		assert_eq!(CacheKey::api_key("ab12").as_str(), "auth:key:ab12");
		assert_eq!(CacheKey::permissions(7).as_str(), "auth:perms:7");
		assert_eq!(CacheKey::fetch_lock(3).as_str(), "lock:fetch:3");
		assert_eq!(CacheKey::rate_limit("anon", "10.0.0.1", 42).as_str(), "rl:anon:10.0.0.1:42");
		let ip = IpAddr::from([10, 0, 0, 1]);
		assert_eq!(CacheKey::login_attempts("u7", None, 42).as_str(), "rl:login:u7:42");
		assert_eq!(CacheKey::login_attempts("u7", Some(ip), 42).as_str(), "rl:login:u7:ip:10.0.0.1:42");
		assert_eq!(CacheKey::login_known_ip("u7", ip).as_str(), "auth:known-ip:u7:10.0.0.1");
		assert_eq!(CacheKey::webhook_test_limit(Uuid::nil(), 1).as_str(), format!("rl:webhook-test:{}:1", Uuid::nil()));
		let day = QuotaPeriod::Day(NaiveDate::from_ymd_opt(2026, 1, 5).unwrap());
		assert_eq!(CacheKey::user_quota(9, day).as_str(), "quota:u:9:d:20260105");
		assert_eq!(CacheKey::key_quota(4, QuotaPeriod::Month { year: 2026, month: 1 }).as_str(), "quota:k:4:m:202601");
	}

	#[test]
	fn all_rates_covers_every_side_and_selection() {
		let keys = CacheKey::all_rates("ve_bcv");
		assert_eq!(keys.len(), 6);
		assert!(keys.contains(&CacheKey::rates("ve_bcv", TradeSide::Sell, RateSelection::Next)));
	}
}
