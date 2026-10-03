use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use tokio::sync::RwLock;
use tokio::time::{self, Instant};
use tracing::debug;

use super::error::CacheError;

const DEFAULT_CLEANUP_INTERVAL_SECS: u64 = 60;

#[derive(Debug, Clone)]
struct Entry {
	value: String,
	expires_at: Option<Instant>,
}

impl Entry {
	fn is_expired(&self, now: Instant) -> bool {
		self.expires_at.map(|deadline| deadline <= now).unwrap_or(false)
	}
}

/// Process-local cache backed by a `RwLock<HashMap>`. Entries with a TTL expire
/// passively on read and are evicted in bulk by a background sweep.
///
/// Not shared across instances — only suited for single-replica deployments or
/// when `CACHE_IS_EXTERNAL=N`. For replicated topologies, use the Redis backend.
#[derive(Debug, Clone)]
pub struct InMemoryCache {
	store: Arc<RwLock<HashMap<String, Entry>>>,
}

impl InMemoryCache {
	pub fn new() -> Self {
		let cache = Self {
			store: Arc::new(RwLock::new(HashMap::new())),
		};
		cache.spawn_cleanup_task();
		cache
	}

	fn spawn_cleanup_task(&self) {
		let interval_secs = std::env::var("CACHE_MEMORY_CLEANUP_INTERVAL_SECS")
			.ok()
			.and_then(|value| value.parse::<u64>().ok())
			.unwrap_or(DEFAULT_CLEANUP_INTERVAL_SECS);

		let store = Arc::clone(&self.store);
		tokio::spawn(async move {
			let mut ticker = time::interval(Duration::from_secs(interval_secs));
			ticker.set_missed_tick_behavior(time::MissedTickBehavior::Skip);
			loop {
				ticker.tick().await;
				let now = Instant::now();
				let mut guard = store.write().await;
				let before = guard.len();
				guard.retain(|_, entry| !entry.is_expired(now));
				let removed = before - guard.len();
				if removed > 0 {
					debug!("InMemoryCache sweep removed {} expired entries", removed);
				}
			}
		});
	}

	pub async fn get(&self, key: &str) -> Result<Option<String>, CacheError> {
		let now = Instant::now();
		let guard = self.store.read().await;
		Ok(guard
			.get(key)
			.filter(|entry| !entry.is_expired(now))
			.map(|entry| entry.value.clone()))
	}

	pub async fn set_ex(&self, key: &str, value: &str, ttl: Duration) -> Result<(), CacheError> {
		let entry = Entry {
			value: value.to_string(),
			expires_at: Some(Instant::now() + ttl),
		};
		self.store.write().await.insert(key.to_string(), entry);
		Ok(())
	}

	pub async fn set(&self, key: &str, value: &str) -> Result<(), CacheError> {
		let entry = Entry {
			value: value.to_string(),
			expires_at: None,
		};
		self.store.write().await.insert(key.to_string(), entry);
		Ok(())
	}

	pub async fn del(&self, key: &str) -> Result<(), CacheError> {
		self.store.write().await.remove(key);
		Ok(())
	}

	/// Increment an integer counter stored as a string. Creates the key with
	/// value `1` if it does not exist. Preserves any existing expiry.
	pub async fn incr(&self, key: &str) -> Result<i64, CacheError> {
		let mut guard = self.store.write().await;
		let entry = guard.entry(key.to_string()).or_insert(Entry {
			value: "0".to_string(),
			expires_at: None,
		});
		let current: i64 = entry.value.parse().map_err(|_| CacheError::InvalidCounterValue {
			key: key.to_string(),
			value: entry.value.clone(),
		})?;
		let next = current.saturating_add(1);
		entry.value = next.to_string();
		Ok(next)
	}

	/// Atomic increment + set expiry only when the key is created. Mirrors the
	/// `INCR + EXPIRE` Redis pipeline pattern used for quota counters.
	pub async fn incr_with_expire(&self, key: &str, ttl_on_create: Duration) -> Result<i64, CacheError> {
		let mut guard = self.store.write().await;
		let now = Instant::now();
		let entry = guard
			.entry(key.to_string())
			.and_modify(|existing| {
				if existing.is_expired(now) {
					existing.value = "0".to_string();
					existing.expires_at = Some(now + ttl_on_create);
				}
			})
			.or_insert(Entry {
				value: "0".to_string(),
				expires_at: Some(now + ttl_on_create),
			});
		let current: i64 = entry.value.parse().map_err(|_| CacheError::InvalidCounterValue {
			key: key.to_string(),
			value: entry.value.clone(),
		})?;
		let next = current.saturating_add(1);
		entry.value = next.to_string();
		Ok(next)
	}

	/// Set the key only if it does not exist. Returns `true` if the value was set.
	/// Mirrors Redis `SET NX EX` for distributed lock acquisition.
	pub async fn set_nx(&self, key: &str, value: &str, ttl: Duration) -> Result<bool, CacheError> {
		let mut guard = self.store.write().await;
		let now = Instant::now();
		match guard.get(key) {
			Some(existing) if !existing.is_expired(now) => Ok(false),
			_ => {
				guard.insert(
					key.to_string(),
					Entry {
						value: value.to_string(),
						expires_at: Some(now + ttl),
					},
				);
				Ok(true)
			}
		}
	}

	/// Set a new TTL on an existing key. Returns `true` if the key existed.
	pub async fn expire(&self, key: &str, ttl: Duration) -> Result<bool, CacheError> {
		let mut guard = self.store.write().await;
		match guard.get_mut(key) {
			Some(entry) if !entry.is_expired(Instant::now()) => {
				entry.expires_at = Some(Instant::now() + ttl);
				Ok(true)
			}
			_ => Ok(false),
		}
	}
}

impl Default for InMemoryCache {
	fn default() -> Self {
		Self::new()
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	// `start_paused = true` freezes Tokio's clock; `time::advance` moves it
	// deterministically. Works because entries use `tokio::time::Instant`
	// rather than `std::time::Instant`, so no real sleeping is involved.

	#[tokio::test(start_paused = true)]
	async fn set_ex_expires_after_ttl() {
		let cache = InMemoryCache::new();
		cache.set_ex("key", "value", Duration::from_secs(10)).await.unwrap();

		time::advance(Duration::from_secs(9)).await;
		assert_eq!(cache.get("key").await.unwrap().as_deref(), Some("value"));

		time::advance(Duration::from_secs(1)).await;
		assert_eq!(cache.get("key").await.unwrap(), None);
	}

	#[tokio::test(start_paused = true)]
	async fn set_without_ttl_never_expires() {
		let cache = InMemoryCache::new();
		cache.set("key", "value").await.unwrap();

		time::advance(Duration::from_secs(86_400)).await;
		assert_eq!(cache.get("key").await.unwrap().as_deref(), Some("value"));
	}

	#[tokio::test(start_paused = true)]
	async fn set_nx_is_reacquirable_once_expired() {
		let cache = InMemoryCache::new();
		assert!(cache.set_nx("lock", "a", Duration::from_secs(5)).await.unwrap());
		assert!(!cache.set_nx("lock", "b", Duration::from_secs(5)).await.unwrap());

		time::advance(Duration::from_secs(5)).await;
		assert!(cache.set_nx("lock", "b", Duration::from_secs(5)).await.unwrap());
		assert_eq!(cache.get("lock").await.unwrap().as_deref(), Some("b"));
	}

	#[tokio::test(start_paused = true)]
	async fn incr_with_expire_resets_counter_after_window() {
		let cache = InMemoryCache::new();
		let window = Duration::from_secs(60);
		assert_eq!(cache.incr_with_expire("quota", window).await.unwrap(), 1);
		assert_eq!(cache.incr_with_expire("quota", window).await.unwrap(), 2);

		time::advance(window).await;
		assert_eq!(cache.incr_with_expire("quota", window).await.unwrap(), 1);
	}

	#[tokio::test(start_paused = true)]
	async fn expire_extends_live_key_and_ignores_expired_one() {
		let cache = InMemoryCache::new();
		cache.set_ex("key", "value", Duration::from_secs(5)).await.unwrap();

		time::advance(Duration::from_secs(4)).await;
		assert!(cache.expire("key", Duration::from_secs(10)).await.unwrap());

		time::advance(Duration::from_secs(9)).await;
		assert_eq!(cache.get("key").await.unwrap().as_deref(), Some("value"));

		time::advance(Duration::from_secs(1)).await;
		assert!(!cache.expire("key", Duration::from_secs(10)).await.unwrap());
	}

	#[tokio::test(start_paused = true)]
	async fn cleanup_sweep_evicts_expired_entries() {
		let cache = InMemoryCache::new();
		cache.set_ex("key", "value", Duration::from_secs(1)).await.unwrap();

		// Past the TTL and past one sweep interval (default 60 s).
		time::advance(Duration::from_secs(DEFAULT_CLEANUP_INTERVAL_SECS + 1)).await;
		tokio::task::yield_now().await;
		assert!(cache.store.read().await.is_empty());
	}
}
