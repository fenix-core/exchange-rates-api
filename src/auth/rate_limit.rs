// src/auth/rate_limit.rs
//
// Pre-auth rate limiting per client IP (roadmap Fase 4, anti-abuse): a
// fixed one-minute window counted in the cache (`rl:{scope}:{ip}:{minute}`)
// so the limit holds across replicas when the cache is Redis. Used for
// anonymous `/v1/*` traffic and for the credential endpoints
// (`/auth/login|register|refresh`, brute force).
//
//   RATE_LIMIT_ANON_PER_MIN=0     anonymous /v1 requests per IP (0 = off)
//   RATE_LIMIT_AUTH_PER_MIN=20    /auth/* requests per IP (0 = off)
//   TRUSTED_PROXY_HOPS=0          reverse proxies in front of the API
//
// The client IP is the socket peer unless `TRUSTED_PROXY_HOPS` > 0: then
// it is the `X-Forwarded-For` entry appended by the outermost trusted
// proxy (`hops` from the right), which a client cannot forge. Behind
// nginx-proxy-manager alone that is 1; NPM + Traefik (ADR 0010) is 2.
// Running behind a proxy with 0 makes every client share the proxy's IP.

use std::env;
use std::net::{IpAddr, SocketAddr};
use std::time::Duration;

use axum::extract::{ConnectInfo, Request, State};
use axum::middleware::Next;
use axum::response::Response;
use chrono::Utc;
use tracing::warn;

use crate::app_state::AppState;
use crate::cache::Cache;
use crate::error::AppError;

const WINDOW: Duration = Duration::from_secs(60);

#[derive(Debug, Clone, Copy, Default)]
pub struct RateLimitConfig {
	pub anonymous_per_minute: u32,
	pub auth_per_minute:      u32,
	pub trusted_proxy_hops:   usize,
}

impl RateLimitConfig {
	pub fn from_env() -> Self {
		Self {
			anonymous_per_minute: env_number("RATE_LIMIT_ANON_PER_MIN").unwrap_or(0),
			auth_per_minute:      env_number("RATE_LIMIT_AUTH_PER_MIN").unwrap_or(20),
			trusted_proxy_hops:   env_number("TRUSTED_PROXY_HOPS").unwrap_or(0),
		}
	}
}

fn env_number<T: std::str::FromStr>(name: &str) -> Option<T> {
	let raw = env::var(name).ok()?;
	let parsed = raw.trim().parse().ok();
	if parsed.is_none() {
		warn!(variable = name, value = raw, "Invalid number — using the default.");
	}
	parsed
}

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
	let minute = now.div_euclid(60);
	let ip = ip.map_or_else(|| "unknown".to_string(), |ip| ip.to_string());
	let key = format!("rl:{scope}:{ip}:{minute}");
	match cache.incr_with_expire(&key, WINDOW * 2).await {
		Ok(count) if count > i64::from(limit) => Err(AppError::TooManyRequests {
			detail:      format!("rate limit of {limit} requests per minute exceeded"),
			retry_after: u64::try_from(60 - now.rem_euclid(60)).unwrap_or(60),
		}),
		Ok(_) => Ok(()),
		Err(error) => {
			warn!(%error, scope, "Rate-limit counter unavailable — request allowed.");
			Ok(())
		}
	}
}

/// Layer for the credential endpoints (`/auth/*`).
pub async fn limit_auth_endpoints(State(state): State<AppState>, request: Request, next: Next) -> Result<Response, AppError> {
	let ip = client_ip(&request, state.rate_limits.trusted_proxy_hops);
	check(&state.cache, "auth", ip, state.rate_limits.auth_per_minute).await?;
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
		let cache = Cache::InMemory(InMemoryCache::new());
		let ip = Some("203.0.113.7".parse().unwrap());
		for _ in 0..3 {
			check(&cache, "test", ip, 3).await.unwrap();
		}
		assert!(matches!(check(&cache, "test", ip, 3).await, Err(AppError::TooManyRequests { .. })));
		assert!(check(&cache, "test", Some("203.0.113.8".parse().unwrap()), 3).await.is_ok(), "other IP");
		assert!(check(&cache, "test", ip, 0).await.is_ok(), "0 = off");
	}
}
