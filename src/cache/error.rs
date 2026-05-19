use thiserror::Error;

#[derive(Debug, Error)]
pub enum CacheError {
	#[error("redis backend error: {0}")]
	Redis(#[from] redis::RedisError),

	#[error("cache value at key `{key}` is not a valid integer counter (got `{value}`)")]
	InvalidCounterValue { key: String, value: String },

	#[error("`CACHE_IS_EXTERNAL` is enabled but no cache URL is configured (set `CACHE_URL` or `CACHE_HOST`)")]
	MissingUrl,
}
