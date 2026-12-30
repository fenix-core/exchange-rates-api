// src/auth/rate_limit.rs
//
// Pre-auth rate limiting per client IP (roadmap Fase 4, anti-abuse): a
// fixed one-minute window counted in the cache (`rl:{scope}:{ip}:{minute}`)
// so the limit holds across replicas when the cache is Redis. Used for
// anonymous `/v1/*` traffic and for the credential endpoints
// (`/auth/login|register|refresh`, brute force).
//
// Sign-ins are also limited per account, so an attack spread over many IPs
// is stopped too: a fixed 15-minute window of failed attempts. An IP the
// account signed in from lately has its own counter, so failing on purpose
// does not lock the owner out of their usual network.
//
//   RATE_LIMIT_ANON_PER_MIN=0     anonymous /v1 requests per IP (0 = off)
//   RATE_LIMIT_AUTH_PER_MIN=20    /auth/* requests per IP (0 = off)
//   RATE_LIMIT_LOGIN_PER_ACCOUNT=20  failed sign-ins per account (0 = off)
//   TRUSTED_PROXY_HOPS=0          reverse proxies in front of the API
//
// The client IP is the socket peer unless `TRUSTED_PROXY_HOPS` > 0: then
// it is the `X-Forwarded-For` entry appended by the outermost trusted
// proxy (`hops` from the right), which a client cannot forge. Behind
// nginx-proxy-manager alone that is 1; NPM + Traefik (ADR 0010) is 2.
// Running behind a proxy with 0 makes every client share the proxy's IP.

use std::net::{IpAddr, SocketAddr};
use std::time::Duration;

use axum::extract::{ConnectInfo, Request, State};
use axum::middleware::Next;
use axum::response::Response;
use chrono::Utc;
use tracing::{info, warn};

use crate::app_state::AppState;
use crate::cache::{Cache, CacheKey};
use crate::config::Reader;
use crate::error::AppError;

const MINUTE_SECS: i64 = 60;
const LOGIN_WINDOW_SECS: i64 = 15 * 60;
/// How long an IP stays known to an account after signing in from it.
const KNOWN_IP_TTL: Duration = Duration::from_secs(30 * 24 * 3600);

#[derive(Debug, Clone, Copy, Default)]
pub struct RateLimitConfig {
	pub anonymous_per_minute: u32,
	pub auth_per_minute:      u32,
	/// Failed sign-ins per account every 15 minutes.
	pub login_per_account:    u32,
	pub trusted_proxy_hops:   usize,
}

impl RateLimitConfig {
	/// `0` turns a limit off; `TRUSTED_PROXY_HOPS` `0` = use the socket peer.
	pub fn read(reader: &mut Reader) -> Self {
		Self {
			anonymous_per_minute: reader.parse("RATE_LIMIT_ANON_PER_MIN", 0),
			auth_per_minute:      reader.parse("RATE_LIMIT_AUTH_PER_MIN", 20),
			login_per_account:    reader.parse("RATE_LIMIT_LOGIN_PER_ACCOUNT", 20),
			trusted_proxy_hops:   reader.parse("TRUSTED_PROXY_HOPS", 0),
		}
	}
}

/// Client IP that [`limit_auth_endpoints`] resolved, for its handlers.
#[derive(Debug, Clone, Copy)]
pub struct ClientIp(pub Option<IpAddr>);

/// Client IP of `request` per [`RateLimitConfig::trusted_proxy_hops`].
pub fn client_ip(request: &Request, trusted_proxy_hops: usize) -> Option<IpAddr> {
	if trusted_proxy_hops > 0 {
		let forwarded: Vec<IpAddr> = request
			.headers()
			.get_all("x-forwarded-for")
			.iter()
			.filter_map(|value| value.to_str().ok())
			.flat_map(|value| value.split(','))
			.filter_map(|entry| entry.trim().parse().ok())
			.collect();
		if let Some(index) = forwarded.len().checked_sub(trusted_proxy_hops) {
			return forwarded.get(index).copied();
		}
		if let Some(first) = forwarded.first() {
			return Some(*first);
		}
	}
	request.extensions().get::<ConnectInfo<SocketAddr>>().map(|info| info.0.ip())
}

/// Count one request of `ip` in `scope`; `TooManyRequests` past `limit`.
/// `limit = 0` disables the check. Cache failures let the request through.
pub async fn check(cache: &Cache, scope: &str, ip: Option<IpAddr>, limit: u32) -> Result<(), AppError> {
	if limit == 0 {
		return Ok(());
	}
	let now = Utc::now().timestamp();
	let ip = ip.map_or_else(|| "unknown".to_string(), |ip| ip.to_string());
	let key = CacheKey::rate_limit(scope, &ip, now.div_euclid(MINUTE_SECS));
	match over_limit(cache, &key, limit, now, MINUTE_SECS).await {
		Some(retry_after) => Err(AppError::TooManyRequests {
			detail: format!("rate limit of {limit} requests per minute exceeded"),
			retry_after,
		}),
		None => Ok(()),
	}
}

/// Count one hit on `key`, which belongs to the current window. Past `limit`,
/// the seconds until the next window.
async fn over_limit(cache: &Cache, key: &CacheKey, limit: u32, now: i64, window_secs: i64) -> Option<u64> {
	let ttl = Duration::from_secs(window_secs.unsigned_abs() * 2);
	match cache.incr_with_expire(key, ttl).await {
		Ok(count) if count > i64::from(limit) => Some((window_secs - now.rem_euclid(window_secs)).unsigned_abs()),
		Ok(_) => None,
		Err(error) => {
			warn!(%error, %key, "Rate-limit counter unavailable — request allowed.");
			None
		}
	}
}

/// A sign-in attempt already counted against its account.
#[derive(Debug)]
pub struct LoginAttempt {
	counter:  CacheKey,
	known_ip: Option<CacheKey>,
}

/// Count a sign-in attempt on `account` before its password is checked, so
/// parallel attempts cannot get past the limit. `account` identifies it in
/// the cache and must be the same for every spelling of the email. `None`
/// when `limit = 0` (off).
pub async fn count_login(
	cache:   &Cache,
	account: &str,
	ip:      Option<IpAddr>,
	limit:   u32,
	now:     i64,
) -> Result<Option<LoginAttempt>, AppError> {
	if limit == 0 {
		return Ok(None);
	}
	let known_ip = ip.map(|ip| CacheKey::login_known_ip(account, ip));
	let is_known = match &known_ip {
		Some(key) => cache.get(key).await.ok().flatten().is_some(),
		None => false,
	};
	let counter = CacheKey::login_attempts(account, ip.filter(|_| is_known), now.div_euclid(LOGIN_WINDOW_SECS));
	if let Some(retry_after) = over_limit(cache, &counter, limit, now, LOGIN_WINDOW_SECS).await {
		info!(target: "auth", %counter, "login blocked: too many attempts on the account");
		return Err(AppError::TooManyRequests { detail: "too many sign-in attempts; try again later".to_string(), retry_after });
	}
	Ok(Some(LoginAttempt { counter, known_ip }))
}

impl LoginAttempt {
	/// The sign-in worked: only failures count, and the IP is now known.
	pub async fn succeeded(self, cache: &Cache) {
		if let Err(error) = cache.del(&self.counter).await {
			warn!(%error, "Login counter not cleared.");
		}
		if let Some(key) = self.known_ip
			&& let Err(error) = cache.set_ex(&key, "1", KNOWN_IP_TTL).await
		{
			warn!(%error, "Known login IP not saved.");
		}
	}
}

/// Layer for the credential endpoints (`/auth/*`).
pub async fn limit_auth_endpoints(State(state): State<AppState>, mut request: Request, next: Next) -> Result<Response, AppError> {
	let ip = client_ip(&request, state.rate_limits.trusted_proxy_hops);
	check(&state.cache, "auth", ip, state.rate_limits.auth_per_minute).await?;
	request.extensions_mut().insert(ClientIp(ip));
	Ok(next.run(request).await)
}

#[cfg(test)]
mod tests {
	use axum::body::Body;

	use super::*;
	use crate::cache::InMemoryCache;

	fn request(forwarded: &str) -> Request {
		let mut request = Request::builder().uri("/").header("x-forwarded-for", forwarded).body(Body::empty()).unwrap();
		request.extensions_mut().insert(ConnectInfo(SocketAddr::from(([10, 0, 0, 9], 4000))));
		request
	}

	#[test]
	fn client_ip_ignores_entries_a_client_can_forge() {
		let spoofed = request("6.6.6.6, 203.0.113.7, 10.0.0.2");
		assert_eq!(client_ip(&spoofed, 0), Some("10.0.0.9".parse().unwrap()), "peer when no proxy is trusted");
		assert_eq!(client_ip(&spoofed, 2), Some("203.0.113.7".parse().unwrap()), "NPM + Traefik");
		assert_eq!(client_ip(&spoofed, 1), Some("10.0.0.2".parse().unwrap()));
	}

	#[tokio::test]
	async fn the_window_caps_requests_per_ip() {
		crate::test_support::avoid_minute_rollover().await;
		let cache = Cache::InMemory(InMemoryCache::new());
		let ip = Some("203.0.113.7".parse().unwrap());
		for _ in 0..3 {
			check(&cache, "test", ip, 3).await.unwrap();
		}
		assert!(matches!(check(&cache, "test", ip, 3).await, Err(AppError::TooManyRequests { .. })));
		assert!(check(&cache, "test", Some("203.0.113.8".parse().unwrap()), 3).await.is_ok(), "other IP");
		assert!(check(&cache, "test", ip, 0).await.is_ok(), "0 = off");
	}

	fn ip(last: u8) -> Option<IpAddr> {
		Some(IpAddr::from([203, 0, 113, last]))
	}

	#[tokio::test]
	async fn an_account_is_blocked_whatever_the_ip() {
		let cache = Cache::InMemory(InMemoryCache::new());
		let now = LOGIN_WINDOW_SECS * 1000 + 60;
		for last in 0..3 {
			assert!(count_login(&cache, "u1", ip(last), 3, now).await.unwrap().is_some());
		}
		match count_login(&cache, "u1", ip(9), 3, now).await {
			Err(AppError::TooManyRequests { retry_after, .. }) => assert_eq!(retry_after, 14 * 60),
			other => panic!("expected 429, got {other:?}"),
		}
		assert!(count_login(&cache, "u2", ip(9), 3, now).await.is_ok(), "other account");
		assert!(count_login(&cache, "u1", ip(9), 0, now).await.unwrap().is_none(), "0 = off");
		assert!(count_login(&cache, "u1", ip(9), 3, now + LOGIN_WINDOW_SECS).await.is_ok(), "next window");
	}

	#[tokio::test]
	async fn a_known_ip_has_its_own_counter() {
		let cache = Cache::InMemory(InMemoryCache::new());
		let now = LOGIN_WINDOW_SECS * 1000;
		let attempt = |last| count_login(&cache, "u1", ip(last), 2, now);

		// Two failures' worth of attempts, the second one right: starts over.
		attempt(1).await.unwrap();
		attempt(1).await.unwrap().unwrap().succeeded(&cache).await;

		attempt(2).await.unwrap();
		attempt(3).await.unwrap();
		assert!(attempt(4).await.is_err(), "unknown IPs share the account's counter");

		attempt(1).await.unwrap();
		attempt(1).await.unwrap();
		assert!(attempt(1).await.is_err(), "a known IP is limited too");
	}
}
