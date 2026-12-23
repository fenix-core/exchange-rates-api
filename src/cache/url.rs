// src/cache/url.rs
//
// Cache settings: in-process (default) or an external Redis-protocol server
// (Redis, Valkey, DragonflyDB, KeyDB).

use std::time::Duration;

use crate::config::Reader;

const DEFAULT_CACHE_TYPE: &str = "redis";
const DEFAULT_CACHE_PORT: &str = "6379";
pub(super) const DEFAULT_CLEANUP_INTERVAL: Duration = Duration::from_secs(60);

#[derive(Clone)]
pub struct CacheConfig {
	/// `Some` when `CACHE_IS_EXTERNAL` is on: the server to connect to.
	pub external_url:            Option<String>,
	/// In-memory backend: how often expired entries are swept.
	pub memory_cleanup_interval: Duration,
}

impl Default for CacheConfig {
	fn default() -> Self {
		Self { external_url: None, memory_cleanup_interval: DEFAULT_CLEANUP_INTERVAL }
	}
}

impl CacheConfig {
	/// `CACHE_IS_EXTERNAL` (default off). When on, the URL is `CACHE_URL`, or
	/// `{CACHE_TYPE}://[{CACHE_USER}][:{CACHE_PASSWORD[_FILE]}@]{CACHE_HOST}[:{CACHE_PORT}]`;
	/// external without a resolvable URL is a configuration error.
	///
	/// Credentials are NOT percent-encoded: special characters need a
	/// hand-encoded `CACHE_URL`.
	pub fn read(reader: &mut Reader) -> Self {
		let external = reader.flag("CACHE_IS_EXTERNAL", false);
		let external_url = if external {
			let url = reader.secret("CACHE_URL").or_else(|| compose_url(reader));
			if url.is_none() {
				reader.error("CACHE_IS_EXTERNAL", "is on but neither `CACHE_URL` nor `CACHE_HOST` is set");
			}
			url
		} else {
			None
		};
		Self {
			external_url,
			memory_cleanup_interval: reader.seconds("CACHE_MEMORY_CLEANUP_INTERVAL_SECS", DEFAULT_CLEANUP_INTERVAL),
		}
	}
}

fn compose_url(reader: &mut Reader) -> Option<String> {
	let cache_type = reader.string("CACHE_TYPE").unwrap_or_else(|| DEFAULT_CACHE_TYPE.to_string());
	let host = reader.string("CACHE_HOST")?;
	let port = reader.string("CACHE_PORT").unwrap_or_else(|| DEFAULT_CACHE_PORT.to_string());
	let user = reader.string("CACHE_USER");
	let password = reader.secret("CACHE_PASSWORD");
	let authority = match (user.as_deref(), password.as_deref()) {
		(Some(user), Some(password)) => format!("{user}:{password}@"),
		(None, Some(password)) => format!(":{password}@"),
		(Some(user), None) => format!("{user}@"),
		(None, None) => String::new(),
	};
	Some(format!("{cache_type}://{authority}{host}:{port}"))
}

// The URL may carry a password.
impl std::fmt::Debug for CacheConfig {
	fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		formatter
			.debug_struct("CacheConfig")
			.field("external_url", &self.external_url.as_ref().map(|_| "<redacted>"))
			.field("memory_cleanup_interval", &self.memory_cleanup_interval)
			.finish()
	}
}

#[cfg(test)]
mod tests {
	use super::*;
	use crate::config::MapSource;

	fn read(pairs: &[(&str, &str)]) -> Result<CacheConfig, crate::config::ConfigErrors> {
		let source = MapSource::new(pairs);
		let mut reader = Reader::new(&source);
		let config = CacheConfig::read(&mut reader);
		reader.finish().map(|_| config)
	}

	#[test]
	fn in_memory_by_default() {
		assert!(read(&[("CACHE_HOST", "redis")]).unwrap().external_url.is_none());
	}

	#[test]
	fn external_url_composed_with_the_secret_file() {
		let source = MapSource::new(&[
			("CACHE_IS_EXTERNAL", "Y"),
			("CACHE_HOST", "redis"),
			("CACHE_PASSWORD_FILE", "/run/secrets/redis"),
		])
		.with_file("/run/secrets/redis", "pw\n");
		let mut reader = Reader::new(&source);
		let config = CacheConfig::read(&mut reader);
		reader.finish().unwrap();
		assert_eq!(config.external_url.as_deref(), Some("redis://:pw@redis:6379"));
	}

	#[test]
	fn external_without_a_server_is_an_error() {
		let errors = read(&[("CACHE_IS_EXTERNAL", "true")]).unwrap_err();
		assert_eq!(errors.0[0].key, "CACHE_IS_EXTERNAL");
	}
}
