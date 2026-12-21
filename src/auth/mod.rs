// src/auth/mod.rs
//
// Self-hosted authentication (spec 09, Fase 4; ADR 0007 rules out Auth0 /
// Clerk):
//
//   * Users log in with email + password (argon2id) and get a short-lived
//     HS256 access token plus an opaque refresh token (rotated on use).
//   * `/me/keys` issues API keys `xrk_{env}_{prefix}_{secret}` for
//     programmatic use of `/v1/*`; only the SHA-256 of the secret is kept.
//
// Configuration:
//
//   JWT_SECRET=<at least 32 bytes>   enables `/auth/*` and `/me/*`
//   JWT_ACCESS_TTL_S=900             access token lifetime (default 15 min)
//   JWT_REFRESH_TTL_DAYS=30          refresh token lifetime (default 30 days)
//   API_KEY_ENV=live                 `live` | `test`, embedded in new keys
//   API_KEYS_MAX_PER_USER=10         active keys a user may hold
//
// Without a (long enough) secret, or without persistence, the auth routes
// are not mounted — same opt-in model as `ADMIN_API_TOKEN`.

pub mod access;
pub mod api_key;
pub mod extract;
pub mod handlers;
pub mod jwt;
pub mod password;
pub mod quota;
pub mod rate_limit;
pub mod tokens;
pub mod usage;
pub mod webhooks;

#[cfg(test)]
mod integration_tests;

use std::env;
use std::sync::Arc;
use std::time::Duration;

use tracing::warn;

/// Minimum `JWT_SECRET` length in bytes (HS256 key ≥ hash output size).
pub const MIN_SECRET_LEN: usize = 32;

const DEFAULT_ACCESS_TTL: Duration = Duration::from_secs(15 * 60);
const DEFAULT_REFRESH_TTL_DAYS: u64 = 30;
const DEFAULT_MAX_KEYS_PER_USER: i64 = 10;

#[derive(Clone)]
pub struct AuthConfig {
	pub jwt_secret:        Arc<[u8]>,
	pub access_ttl:        Duration,
	pub refresh_ttl:       Duration,
	pub api_key_env:       &'static str,
	pub max_keys_per_user: i64,
}

impl AuthConfig {
	/// Read the `JWT_*` / `API_KEY*` variables. `None` (auth disabled) when
	/// `JWT_SECRET` is unset or shorter than [`MIN_SECRET_LEN`].
	pub fn from_env() -> Option<Self> {
		let secret = env::var("JWT_SECRET").ok()?.trim().to_string();
		if secret.is_empty() {
			return None;
		}
		if secret.len() < MIN_SECRET_LEN {
			warn!("`JWT_SECRET` is shorter than {} bytes — auth API disabled.", MIN_SECRET_LEN);
			return None;
		}
		let access_ttl = env_u64("JWT_ACCESS_TTL_S").map_or(DEFAULT_ACCESS_TTL, Duration::from_secs);
		let refresh_days = env_u64("JWT_REFRESH_TTL_DAYS").unwrap_or(DEFAULT_REFRESH_TTL_DAYS);
		let api_key_env = match env::var("API_KEY_ENV").ok().as_deref().map(str::trim) {
			Some("test") => "test",
			_ => "live",
		};
		let max_keys_per_user = env_u64("API_KEYS_MAX_PER_USER")
			.and_then(|value| i64::try_from(value).ok())
			.unwrap_or(DEFAULT_MAX_KEYS_PER_USER);
		Some(Self {
			jwt_secret: Arc::from(secret.into_bytes()),
			access_ttl,
			refresh_ttl: Duration::from_secs(refresh_days * 24 * 3600),
			api_key_env,
			max_keys_per_user,
		})
	}

	/// Fixed settings for tests.
	pub fn for_tests() -> Self {
		Self {
			jwt_secret:        Arc::from(b"test-secret-test-secret-test-secret!".to_vec()),
			access_ttl:        DEFAULT_ACCESS_TTL,
			refresh_ttl:       Duration::from_secs(DEFAULT_REFRESH_TTL_DAYS * 24 * 3600),
			api_key_env:       "test",
			max_keys_per_user: 3,
		}
	}
}

// Manual `Debug` so the secret never ends up in logs.
impl std::fmt::Debug for AuthConfig {
	fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		formatter
			.debug_struct("AuthConfig")
			.field("jwt_secret", &"<redacted>")
			.field("access_ttl", &self.access_ttl)
			.field("refresh_ttl", &self.refresh_ttl)
			.field("api_key_env", &self.api_key_env)
			.field("max_keys_per_user", &self.max_keys_per_user)
			.finish()
	}
}

fn env_u64(name: &str) -> Option<u64> {
	let raw = env::var(name).ok()?;
	match raw.trim().parse::<u64>() {
		Ok(value) if value > 0 => Some(value),
		_ => {
			warn!(variable = name, value = raw, "Invalid value — using the default.");
			None
		}
	}
}
