use std::{env, fs};

use tracing::warn;

const DEFAULT_DB_TYPE: &str = "postgres";

/// Resolve the runtime CRUD database URL (used by handlers/repositories).
///
/// Priority:
///   1. `DB_URL` env var if set and non-empty.
///   2. Compose `{DB_TYPE}://{DB_USER}[:{DB_PASSWORD}]@{DB_HOST}[:{DB_PORT}]/{DB_NAME}`
///      from discrete env vars. `DB_TYPE` defaults to `"postgres"`; `DB_PORT`
///      and `DB_PASSWORD` are optional; `DB_HOST`, `DB_NAME` and `DB_USER` are required.
///      The password is resolved via [`resolve_secret`] — `DB_PASSWORD_FILE`
///      (docker secret path) takes precedence over `DB_PASSWORD`.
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

	let user = non_empty_env("DB_USER")?;
	let password = resolve_secret("DB_PASSWORD");
	compose_url(&user, password.as_deref())
}

/// Resolve the URL used for DDL operations (migrations).
///
/// Priority:
///   1. `DB_MIGRATE_URL` env var if set and non-empty.
///   2. Compose from `DB_TYPE`/`DB_HOST`/`DB_PORT`/`DB_NAME` + `DB_MIGRATE_USER`/`DB_MIGRATE_PASSWORD`.
///      The password is resolved via [`resolve_secret`] — `DB_MIGRATE_PASSWORD_FILE`
///      (docker secret path) takes precedence over `DB_MIGRATE_PASSWORD`.
///   3. Fallback: [`resolve_database_url`] (single-role mode for dev / tests where
///      no separate `exchange_rates_migration` role exists).
pub fn resolve_migration_url() -> Option<String> {
	if let Ok(migration_url) = env::var("DB_MIGRATE_URL") {
		if !migration_url.is_empty() {
			return Some(migration_url);
		}
	}

	match non_empty_env("DB_MIGRATE_USER") {
		Some(user) => {
			let password = resolve_secret("DB_MIGRATE_PASSWORD");
			compose_url(&user, password.as_deref())
		}
		None => resolve_database_url(),
	}
}

/// Shared composer used by both runtime (`DB_USER`) and migrations
/// (`DB_MIGRATE_USER`). Reads `DB_TYPE`/`DB_HOST`/`DB_PORT`/`DB_NAME` once.
/// Returns `None` if `DB_HOST` or `DB_NAME` is missing.
fn compose_url(user: &str, password: Option<&str>) -> Option<String> {
	let db_type = env::var("DB_TYPE")
		.ok()
		.filter(|value| !value.is_empty())
		.unwrap_or_else(|| DEFAULT_DB_TYPE.to_string());

	let host = non_empty_env("DB_HOST")?;
	let name = non_empty_env("DB_NAME")?;
	let port = non_empty_env("DB_PORT");

	let authority = match password {
		Some(password_value) => format!("{}:{}", user, password_value),
		None => user.to_string(),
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

/// Resolve a secret with docker-secrets-file priority over plain env var.
///
/// Priority:
///   1. `{key}_FILE` env var set and non-empty + file readable → file content
///      with trailing whitespace trimmed (`generate_secrets.sh` writes a `\n`).
///   2. `{key}` env var if set and non-empty → that value.
///   3. `None`.
///
/// When `{key}_FILE` is set but the file cannot be read, logs a warning and
/// falls back to `{key}` rather than failing — keeps dev ergonomics intact when
/// the docker secret mount is missing.
fn resolve_secret(key: &str) -> Option<String> {
	let file_key = format!("{}_FILE", key);
	if let Ok(path) = env::var(&file_key) {
		if !path.is_empty() {
			match fs::read_to_string(&path) {
				Ok(content) => return Some(content.trim_end().to_string()),
				Err(err) => warn!(
					target = "config",
					env_var = %file_key,
					path = %path,
					error = %err,
					"Could not read secret file; falling back to {} env var",
					key
				),
			}
		}
	}
	non_empty_env(key)
}
