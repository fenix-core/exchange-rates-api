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
