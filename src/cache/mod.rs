mod error;
mod key;
mod memory;
mod redis;
mod url;

use std::time::Duration;

pub use error::CacheError;
pub use key::{CacheKey, QuotaPeriod};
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
	pub async fn get(&self, key: &CacheKey) -> Result<Option<String>, CacheError> {
		match self {
			Self::InMemory(backend) => backend.get(key.as_str()).await,
			Self::Redis(backend) => backend.get(key.as_str()).await,
		}
	}

	pub async fn set(&self, key: &CacheKey, value: &str) -> Result<(), CacheError> {
		match self {
			Self::InMemory(backend) => backend.set(key.as_str(), value).await,
			Self::Redis(backend) => backend.set(key.as_str(), value).await,
		}
	}

	pub async fn set_ex(&self, key: &CacheKey, value: &str, ttl: Duration) -> Result<(), CacheError> {
		match self {
			Self::InMemory(backend) => backend.set_ex(key.as_str(), value, ttl).await,
			Self::Redis(backend) => backend.set_ex(key.as_str(), value, ttl).await,
		}
	}

	pub async fn del(&self, key: &CacheKey) -> Result<(), CacheError> {
		match self {
			Self::InMemory(backend) => backend.del(key.as_str()).await,
			Self::Redis(backend) => backend.del(key.as_str()).await,
		}
	}

	pub async fn incr(&self, key: &CacheKey) -> Result<i64, CacheError> {
		match self {
			Self::InMemory(backend) => backend.incr(key.as_str()).await,
			Self::Redis(backend) => backend.incr(key.as_str()).await,
		}
	}

	pub async fn incr_with_expire(&self, key: &CacheKey, ttl_on_create: Duration) -> Result<i64, CacheError> {
		match self {
			Self::InMemory(backend) => backend.incr_with_expire(key.as_str(), ttl_on_create).await,
			Self::Redis(backend) => backend.incr_with_expire(key.as_str(), ttl_on_create).await,
		}
	}

	pub async fn set_nx(&self, key: &CacheKey, value: &str, ttl: Duration) -> Result<bool, CacheError> {
		match self {
			Self::InMemory(backend) => backend.set_nx(key.as_str(), value, ttl).await,
			Self::Redis(backend) => backend.set_nx(key.as_str(), value, ttl).await,
		}
	}

	pub async fn expire(&self, key: &CacheKey, ttl: Duration) -> Result<bool, CacheError> {
		match self {
			Self::InMemory(backend) => backend.expire(key.as_str(), ttl).await,
			Self::Redis(backend) => backend.expire(key.as_str(), ttl).await,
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
