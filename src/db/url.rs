use std::env;

const DEFAULT_DB_TYPE: &str = "postgres";

/// Resolve the database connection URL.
///
/// Priority:
///   1. `DB_URL` env var if set and non-empty.
///   2. Compose `{DB_TYPE}://{DB_USER}[:{DB_PASSWORD}]@{DB_HOST}[:{DB_PORT}]/{DB_NAME}`
///      from discrete env vars. `DB_TYPE` defaults to `"postgres"`; `DB_PORT`
///      and `DB_PASSWORD` are optional; `DB_HOST`, `DB_NAME` and `DB_USER` are required.
///
/// Returns `None` if neither `DB_URL` is set nor the required `DB_*` fields
/// are present, so callers can decide whether to run without persistence.
///
/// Special characters in `DB_USER` / `DB_PASSWORD` are NOT percent-encoded — if
/// the password contains `:`, `@`, `/`, `?`, `#`, or whitespace, set `DB_URL`
/// directly with a properly encoded value.
pub fn resolve_database_url() -> Option<String> {
	if let Ok(database_url) = env::var("DB_URL") {
		if !database_url.is_empty() {
			return Some(database_url);
		}
	}

	let db_type = env::var("DB_TYPE")
		.ok()
		.filter(|value| !value.is_empty())
		.unwrap_or_else(|| DEFAULT_DB_TYPE.to_string());

	let host = non_empty_env("DB_HOST")?;
	let name = non_empty_env("DB_NAME")?;
	let user = non_empty_env("DB_USER")?;

	let port = non_empty_env("DB_PORT");
	let password = non_empty_env("DB_PASSWORD");

	let authority = match password {
		Some(password_value) => format!("{}:{}", user, password_value),
		None => user,
	};

	let host_port = match port {
		Some(port_value) => format!("{}:{}", host, port_value),
		None => host,
	};

	Some(format!("{}://{}@{}/{}", db_type, authority, host_port, name))
}

fn non_empty_env(key: &str) -> Option<String> {
	env::var(key).ok().filter(|value| !value.is_empty())
}
