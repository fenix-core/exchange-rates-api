mod error;
mod memory;
mod redis;
mod url;

use std::time::Duration;

pub use error::CacheError;
pub use memory::InMemoryCache;
pub use redis::RedisCache;
pub use url::CacheConfig;

/// Unified cache façade. Variants are swappable at startup based on
/// `CACHE_IS_EXTERNAL` and the resolved cache URL.
///
/// Any Redis-protocol-compatible server (Redis, Valkey, DragonflyDB, KeyDB)
/// works through the `Redis` variant. The `InMemory` variant is the local
/// fallback when no external backend is configured.
// One long-lived value per process (held by `AppState`): the size gap
// between the backends does not matter, boxing would only add indirection.
#[allow(clippy::large_enum_variant)]
#[derive(Debug, Clone)]
pub enum Cache {
	InMemory(InMemoryCache),
	Redis(RedisCache),
}

impl Cache {
	pub async fn get(&self, key: &str) -> Result<Option<String>, CacheError> {
		match self {
			Self::InMemory(backend) => backend.get(key).await,
			Self::Redis(backend) => backend.get(key).await,
		}
	}

	pub async fn set(&self, key: &str, value: &str) -> Result<(), CacheError> {
		match self {
			Self::InMemory(backend) => backend.set(key, value).await,
			Self::Redis(backend) => backend.set(key, value).await,
		}
	}

	pub async fn set_ex(&self, key: &str, value: &str, ttl: Duration) -> Result<(), CacheError> {
		match self {
			Self::InMemory(backend) => backend.set_ex(key, value, ttl).await,
			Self::Redis(backend) => backend.set_ex(key, value, ttl).await,
		}
	}

	pub async fn del(&self, key: &str) -> Result<(), CacheError> {
		match self {
			Self::InMemory(backend) => backend.del(key).await,
			Self::Redis(backend) => backend.del(key).await,
		}
	}

	pub async fn incr(&self, key: &str) -> Result<i64, CacheError> {
		match self {
			Self::InMemory(backend) => backend.incr(key).await,
			Self::Redis(backend) => backend.incr(key).await,
		}
	}

	pub async fn incr_with_expire(&self, key: &str, ttl_on_create: Duration) -> Result<i64, CacheError> {
		match self {
			Self::InMemory(backend) => backend.incr_with_expire(key, ttl_on_create).await,
			Self::Redis(backend) => backend.incr_with_expire(key, ttl_on_create).await,
		}
	}

	pub async fn set_nx(&self, key: &str, value: &str, ttl: Duration) -> Result<bool, CacheError> {
		match self {
			Self::InMemory(backend) => backend.set_nx(key, value, ttl).await,
			Self::Redis(backend) => backend.set_nx(key, value, ttl).await,
		}
	}

	pub async fn expire(&self, key: &str, ttl: Duration) -> Result<bool, CacheError> {
		match self {
			Self::InMemory(backend) => backend.expire(key, ttl).await,
			Self::Redis(backend) => backend.expire(key, ttl).await,
		}
	}

	/// Check the backend answers. The in-process cache always does.
	pub async fn ping(&self) -> Result<(), CacheError> {
		match self {
			Self::InMemory(_) => Ok(()),
			Self::Redis(backend) => backend.ping().await,
		}
	}

	pub fn kind(&self) -> &'static str {
		match self {
			Self::InMemory(_) => "in-memory",
			Self::Redis(_) => "redis",
		}
	}
}

/// Build the configured cache backend: the external server when
/// [`CacheConfig::external_url`] is set, the in-process cache otherwise.
pub async fn build_cache(config: &CacheConfig) -> Result<Cache, CacheError> {
	match config.external_url.as_deref() {
		Some(url) => Ok(Cache::Redis(RedisCache::connect(url).await?)),
		None => Ok(Cache::InMemory(InMemoryCache::with_cleanup_interval(config.memory_cleanup_interval))),
	}
}
