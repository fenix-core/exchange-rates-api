use std::env;

const DEFAULT_CACHE_TYPE: &str = "redis";
const DEFAULT_CACHE_PORT: &str = "6379";

/// Whether the app should connect to an external cache backend.
///
/// Controlled by `CACHE_IS_EXTERNAL`. Defaults to `false` — the app falls back
/// to an in-process in-memory cache. Set `Y`/`YES`/`TRUE`/`T`/`1` (case-insensitive)
/// to require an external backend (Redis or any Redis-protocol-compatible server
/// such as Valkey, DragonflyDB, KeyDB).
pub fn is_external_enabled() -> bool {
	match env::var("CACHE_IS_EXTERNAL") {
		Ok(value) if !value.is_empty() => matches!(
			value.to_ascii_uppercase().as_str(),
			"Y" | "YES" | "TRUE" | "T" | "1"
		),
		_ => false,
	}
}

/// Resolve the external cache connection URL.
///
/// Priority:
///   1. `CACHE_URL` env var if set and non-empty.
///   2. Compose `{CACHE_TYPE}://[:{CACHE_PASSWORD}@]{CACHE_HOST}[:{CACHE_PORT}]`
///      from discrete env vars. `CACHE_TYPE` defaults to `"redis"`, `CACHE_PORT`
///      defaults to `"6379"`. Only `CACHE_HOST` is strictly required; user is
///      typically empty for Redis (uses default user).
///
/// Returns `None` if neither `CACHE_URL` nor `CACHE_HOST` is configured.
///
/// Special characters in `CACHE_USER` / `CACHE_PASSWORD` are NOT percent-encoded —
/// if the password contains `:`, `@`, `/`, `?`, `#`, or whitespace, set `CACHE_URL`
/// directly with a properly encoded value.
pub fn resolve_cache_url() -> Option<String> {
	if let Ok(cache_url) = env::var("CACHE_URL") {
		if !cache_url.is_empty() {
			return Some(cache_url);
		}
	}

	let cache_type = env::var("CACHE_TYPE")
		.ok()
		.filter(|value| !value.is_empty())
		.unwrap_or_else(|| DEFAULT_CACHE_TYPE.to_string());

	let host = non_empty_env("CACHE_HOST")?;
	let port = non_empty_env("CACHE_PORT").unwrap_or_else(|| DEFAULT_CACHE_PORT.to_string());

	let user = non_empty_env("CACHE_USER");
	let password = non_empty_env("CACHE_PASSWORD");

	let authority = match (user.as_deref(), password.as_deref()) {
		(Some(user_value), Some(password_value)) => format!("{}:{}@", user_value, password_value),
		(None, Some(password_value)) => format!(":{}@", password_value),
		(Some(user_value), None) => format!("{}@", user_value),
		(None, None) => String::new(),
	};

	Some(format!("{}://{}{}:{}", cache_type, authority, host, port))
}

fn non_empty_env(key: &str) -> Option<String> {
	env::var(key).ok().filter(|value| !value.is_empty())
}
