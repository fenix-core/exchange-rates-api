use std::time::Duration;

use redis::aio::ConnectionManager;
use redis::AsyncCommands;
use redis::Client;

use super::error::CacheError;

/// Cache backend backed by a Redis (or Redis-protocol-compatible: Valkey,
/// DragonflyDB, KeyDB, …) server through a multiplexed, auto-reconnecting
/// `ConnectionManager`.
///
/// Clone is cheap — the manager holds an `Arc` internally.
#[derive(Clone)]
pub struct RedisCache {
	connection: ConnectionManager,
}

impl std::fmt::Debug for RedisCache {
	fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		formatter.debug_struct("RedisCache").finish_non_exhaustive()
	}
}

impl RedisCache {
	/// Open a `ConnectionManager` against the given URL. Fails if the URL is
	/// malformed or the server is unreachable during the initial handshake.
	pub async fn connect(url: &str) -> Result<Self, CacheError> {
		let client = Client::open(url)?;
		let connection = ConnectionManager::new(client).await?;
		Ok(Self { connection })
	}

	/// Round-trip `PING` (readiness probe).
	pub async fn ping(&self) -> Result<(), CacheError> {
		let mut conn = self.connection.clone();
		let _: String = redis::cmd("PING").query_async(&mut conn).await?;
		Ok(())
	}

	pub async fn get(&self, key: &str) -> Result<Option<String>, CacheError> {
		let mut conn = self.connection.clone();
		let value: Option<String> = conn.get(key).await?;
		Ok(value)
	}

	pub async fn set_ex(&self, key: &str, value: &str, ttl: Duration) -> Result<(), CacheError> {
		let mut conn = self.connection.clone();
		let seconds = ttl_to_secs(ttl);
		let _: () = conn.set_ex(key, value, seconds).await?;
		Ok(())
	}

	pub async fn set(&self, key: &str, value: &str) -> Result<(), CacheError> {
		let mut conn = self.connection.clone();
		let _: () = conn.set(key, value).await?;
		Ok(())
	}

	pub async fn del(&self, key: &str) -> Result<(), CacheError> {
		let mut conn = self.connection.clone();
		let _: () = conn.del(key).await?;
		Ok(())
	}

	pub async fn incr(&self, key: &str) -> Result<i64, CacheError> {
		let mut conn = self.connection.clone();
		let next: i64 = conn.incr(key, 1_i64).await?;
		Ok(next)
	}

	/// Atomic INCR + EXPIRE pipeline. Mirrors the pattern from spec 05 used for
	/// quota counters: `EXPIRE` is a no-op if the key already exists with a TTL,
	/// but it refreshes the TTL on the bucket. Use a separate bucket per period
	/// (e.g. `quota:{id}:d:{YYYYMMDD}`) to avoid sliding-window semantics.
	pub async fn incr_with_expire(&self, key: &str, ttl_on_create: Duration) -> Result<i64, CacheError> {
		let mut conn = self.connection.clone();
		let seconds = ttl_to_secs(ttl_on_create);
		let (next,): (i64,) = redis::pipe()
			.atomic()
			.incr(key, 1_i64)
			.expire(key, seconds as i64)
			.ignore()
			.query_async(&mut conn)
			.await?;
		Ok(next)
	}

	pub async fn set_nx(&self, key: &str, value: &str, ttl: Duration) -> Result<bool, CacheError> {
		let mut conn = self.connection.clone();
		let seconds = ttl_to_secs(ttl);
		// SET key value NX EX <ttl> — returns "OK" on success, nil on collision.
		let result: Option<String> = redis::cmd("SET")
			.arg(key)
			.arg(value)
			.arg("NX")
			.arg("EX")
			.arg(seconds)
			.query_async(&mut conn)
			.await?;
		Ok(result.is_some())
	}

	pub async fn expire(&self, key: &str, ttl: Duration) -> Result<bool, CacheError> {
		let mut conn = self.connection.clone();
		let seconds = ttl_to_secs(ttl);
		let updated: bool = conn.expire(key, seconds as i64).await?;
		Ok(updated)
	}
}

fn ttl_to_secs(ttl: Duration) -> u64 {
	ttl.as_secs().max(1)
}



#[cfg(test)]
mod integration_tests {
	//! Integration tests for the Redis backend — exercise a real Redis (or
	//! Redis-protocol-compatible) instance end-to-end. They are gated by
	//! `#[ignore]` so the default `cargo test` invocation stays self-contained;
	//! opt in explicitly to run them.
	//!
	//! Bring up the bundled cache stack first:
	//!
	//! ```bash
	//! cd docker
	//! ./generate_secrets.sh   # one-time, populates docker/secrets/*.txt
	//! ./generate-env.sh       # writes docker/.env from the template
	//! docker compose --profile cache up -d redis
	//! ```
	//!
	//! Then point the tests at it. Three configuration paths are supported,
	//! mirroring the production cache resolver in `src/cache/url.rs`:
	//!
	//! 1. **Full DSN via `REDIS_TEST_URL`** — trusted as-is. Use this when the
	//!    password contains characters that need percent-encoding (`:`, `@`,
	//!    `/`, `?`, `#`, whitespace) so the encoding is your responsibility:
	//!    ```bash
	//!    REDIS_TEST_URL='redis://default:redis@localhost:6379' \
	//!      cargo test --bin exchange-rate-api -- --ignored integration_tests
	//!    ```
	//!
	//! 2. **Docker-secrets path via `REDIS_TEST_PASSWORD_FILE`** — the helper
	//!    reads the file, trims trailing whitespace, and injects
	//!    `default:<password>@` into the URL. Highest precedence over
	//!    `REDIS_TEST_PASSWORD`. Matches what the production binary does with
	//!    `CACHE_PASSWORD_FILE`:
	//!    ```bash
	//!    REDIS_TEST_PASSWORD_FILE=$PWD/docker/secrets/redis_password.txt \
	//!      cargo test --bin exchange-rate-api -- --ignored integration_tests
	//!    ```
	//!
	//! 3. **Plain env var via `REDIS_TEST_PASSWORD`** — quick path when you
	//!    just know the password (e.g. running tests in CI). The helper
	//!    injects it into the default URL just like the `_FILE` variant:
	//!    ```bash
	//!    REDIS_TEST_PASSWORD=redis \
	//!      cargo test --bin exchange-rate-api -- --ignored integration_tests
	//!    ```
	//!
	//! When `REDIS_TEST_URL` already contains a `@` (userinfo present), the
	//! helper trusts the URL verbatim and does NOT add anything from
	//! `REDIS_TEST_PASSWORD[_FILE]`. The injected user is `default` (the
	//! implicit user Redis 6+ exposes for `requirepass`-only servers);
	//! customise via the full DSN form if you need a different user.
	//!
	//! With no env vars at all the tests default to `redis://localhost:6379`
	//! (no auth) — useful for a plain `docker run -p 6379:6379 redis:7-alpine`
	//! or any unauthenticated Redis-protocol server (Valkey, DragonflyDB,
	//! KeyDB).

	use super::*;
	use std::env;
	use std::fs;
	use std::time::Duration;
	use tokio::time::sleep;
	use uuid::Uuid;

	const DEFAULT_REDIS_URL: &str = "redis://localhost:6379";
	/// Implicit user Redis 6+ exposes for `requirepass`-only servers. AUTH
	/// against a server without an ACL definition succeeds with this user.
	const IMPLICIT_USER: &str = "default";

	/// Returns the Redis URL the tests connect to.
	///
	/// Priority:
	///   1. `REDIS_TEST_URL` set + already has userinfo (`@`) → trust as-is.
	///   2. `REDIS_TEST_URL` set without userinfo (or unset, defaults to
	///      [`DEFAULT_REDIS_URL`]) + a resolved password → inject
	///      `default:<password>@` after `://`.
	///   3. No password resolvable → use the base URL as-is.
	fn redis_url() -> String {
		let base = env::var("REDIS_TEST_URL")
			.unwrap_or_else(|_| DEFAULT_REDIS_URL.to_string());

		if base.contains('@') {
			return base; // userinfo already present, trust the caller
		}

		match resolve_test_password() {
			Some(password) => inject_userinfo(&base, IMPLICIT_USER, &password),
			None => base,
		}
	}

	/// Resolve the test password with docker-secrets-file priority over plain
	/// env var. Mirrors the `resolve_secret` helper used by the production
	/// cache resolver.
	///
	/// Priority:
	///   1. `REDIS_TEST_PASSWORD_FILE` set + readable + non-empty after trim.
	///   2. `REDIS_TEST_PASSWORD` set + non-empty.
	///   3. `None`.
	fn resolve_test_password() -> Option<String> {
		if let Ok(path) = env::var("REDIS_TEST_PASSWORD_FILE") {
			if !path.is_empty() {
				if let Ok(content) = fs::read_to_string(&path) {
					let trimmed = content.trim_end().to_string();
					if !trimmed.is_empty() {
						return Some(trimmed);
					}
				}
			}
		}
		env::var("REDIS_TEST_PASSWORD")
			.ok()
			.filter(|value| !value.is_empty())
	}

	/// Insert `user:password@` between the scheme separator and the host of
	/// `base`. Bails out to the resolved-password-only default if the URL has
	/// no `://` (malformed input).
	///
	/// NOTE: this helper does NOT percent-encode the password. If your
	/// password contains `:`, `@`, `/`, `?`, `#`, or whitespace, prepare the
	/// full URL yourself via `REDIS_TEST_URL` so the encoding is correct.
	fn inject_userinfo(base: &str, user: &str, password: &str) -> String {
		match base.find("://") {
			Some(idx) => {
				let (scheme_with_sep, rest) = base.split_at(idx + 3);
				format!("{}{}:{}@{}", scheme_with_sep, user, password, rest)
			}
			None => format!("redis://{}:{}@localhost:6379", user, password),
		}
	}

	/// Build a unique key per test invocation so concurrent runs against the
	/// same Redis instance never collide.
	fn unique_key(label: &str) -> String {
		format!("test:exchange-rate-api:{}:{}", label, Uuid::new_v4())
	}

	async fn connect_cache() -> RedisCache {
		RedisCache::connect(&redis_url())
			.await
			.expect("REDIS_TEST_URL should point at a reachable Redis instance")
	}

	#[tokio::test]
	#[ignore = "requires running Redis"]
	async fn connect_succeeds() {
		let _cache = connect_cache().await;
	}

	#[tokio::test]
	#[ignore = "requires running Redis"]
	async fn ping_answers() {
		connect_cache().await.ping().await.unwrap();
	}

	#[tokio::test]
	#[ignore = "requires running Redis"]
	async fn set_and_get_roundtrip() {
		let cache = connect_cache().await;
		let key = unique_key("set_and_get");

		cache.set(&key, "hello").await.unwrap();
		let read = cache.get(&key).await.unwrap();
		assert_eq!(read.as_deref(), Some("hello"));

		cache.del(&key).await.unwrap();
	}

	#[tokio::test]
	#[ignore = "requires running Redis"]
	async fn get_missing_key_returns_none() {
		let cache = connect_cache().await;
		let key = unique_key("missing");
		let read = cache.get(&key).await.unwrap();
		assert!(read.is_none(), "non-existent key should resolve to None");
	}

	#[tokio::test]
	#[ignore = "requires running Redis"]
	async fn set_ex_short_ttl_expires() {
		let cache = connect_cache().await;
		let key = unique_key("set_ex_expires");

		cache.set_ex(&key, "transient", Duration::from_secs(1)).await.unwrap();

		// Within TTL: visible.
		let immediate = cache.get(&key).await.unwrap();
		assert_eq!(immediate.as_deref(), Some("transient"));

		// Past TTL: gone. Redis EXPIRE granularity is up to ~1s, so the
		// 1.5s sleep gives a comfortable margin past the 1s boundary.
		sleep(Duration::from_millis(1500)).await;
		let after_expiry = cache.get(&key).await.unwrap();
		assert!(after_expiry.is_none(), "key should have expired after TTL");
	}

	#[tokio::test]
	#[ignore = "requires running Redis"]
	async fn del_removes_key() {
		let cache = connect_cache().await;
		let key = unique_key("del");

		cache.set(&key, "remove me").await.unwrap();
		cache.del(&key).await.unwrap();
		let read = cache.get(&key).await.unwrap();
		assert!(read.is_none(), "deleted key should be gone");
	}

	#[tokio::test]
	#[ignore = "requires running Redis"]
	async fn incr_increments_monotonically() {
		let cache = connect_cache().await;
		let key = unique_key("incr");

		let first  = cache.incr(&key).await.unwrap();
		let second = cache.incr(&key).await.unwrap();
		let third  = cache.incr(&key).await.unwrap();
		assert_eq!((first, second, third), (1, 2, 3));

		cache.del(&key).await.unwrap();
	}

	#[tokio::test]
	#[ignore = "requires running Redis"]
	async fn set_nx_first_wins_then_blocks() {
		let cache = connect_cache().await;
		let key = unique_key("set_nx");

		let first_acquired = cache.set_nx(&key, "owner-1", Duration::from_secs(60)).await.unwrap();
		assert!(first_acquired, "first set_nx should acquire the key");

		let second_acquired = cache.set_nx(&key, "owner-2", Duration::from_secs(60)).await.unwrap();
		assert!(!second_acquired, "second set_nx should be denied while the key exists");

		let read = cache.get(&key).await.unwrap();
		assert_eq!(read.as_deref(), Some("owner-1"), "first owner's value must survive");

		cache.del(&key).await.unwrap();
	}

	#[tokio::test]
	#[ignore = "requires running Redis"]
	async fn expire_extends_ttl_on_existing_key() {
		let cache = connect_cache().await;
		let key = unique_key("expire");

		// Start with a 1s TTL, then push it out before it fires.
		cache.set_ex(&key, "renewed", Duration::from_secs(1)).await.unwrap();
		let extended = cache.expire(&key, Duration::from_secs(60)).await.unwrap();
		assert!(extended, "expire should report success on an existing key");

		// Wait past the original 1s TTL — the key must still be present.
		sleep(Duration::from_millis(1500)).await;
		let read = cache.get(&key).await.unwrap();
		assert_eq!(read.as_deref(), Some("renewed"), "expire should have extended the TTL");

		cache.del(&key).await.unwrap();
	}

	#[tokio::test]
	#[ignore = "requires running Redis"]
	async fn expire_on_missing_key_returns_false() {
		let cache = connect_cache().await;
		let key = unique_key("expire_missing");
		let updated = cache.expire(&key, Duration::from_secs(60)).await.unwrap();
		assert!(!updated, "expire on a non-existent key should return false");
	}

	#[tokio::test]
	#[ignore = "requires running Redis"]
	async fn incr_with_expire_creates_counter_with_ttl() {
		let cache = connect_cache().await;
		let key = unique_key("incr_expire");

		let first  = cache.incr_with_expire(&key, Duration::from_secs(60)).await.unwrap();
		let second = cache.incr_with_expire(&key, Duration::from_secs(60)).await.unwrap();
		assert_eq!((first, second), (1, 2));

		cache.del(&key).await.unwrap();
	}
}
