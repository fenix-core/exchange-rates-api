// src/db/url.rs
//
// Database settings: connection URLs (runtime CRUD role and migration
// role), pool sizing and startup migrations.

use std::time::Duration;

use crate::config::Reader;

const DEFAULT_DB_TYPE: &str = "postgres";
const DEFAULT_MAX_CONNECTIONS: u32 = 10;
const DEFAULT_ACQUIRE_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Clone)]
pub struct DatabaseConfig {
	/// Runtime CRUD URL (`exchange_rates_app` role). `None` = not configured.
	pub url:             Option<String>,
	/// DDL URL for migrations (`exchange_rates_migration` role); falls back
	/// to [`Self::url`] (single-role mode for dev / tests).
	pub migration_url:   Option<String>,
	/// `DB_MIGRATE` (default on): apply migrations when `serve` starts.
	pub run_migrations:  bool,
	pub max_connections: u32,
	pub acquire_timeout: Duration,
}

impl DatabaseConfig {
	/// URLs:
	///   1. `DB_URL` / `DB_MIGRATE_URL` when set.
	///   2. Otherwise `{DB_TYPE}://{user}[:{password}]@{DB_HOST}[:{DB_PORT}]/{DB_NAME}`
	///      with `DB_USER` + `DB_PASSWORD[_FILE]` (runtime) or
	///      `DB_MIGRATE_USER` + `DB_MIGRATE_PASSWORD[_FILE]` (migrations).
	///      `DB_HOST`, `DB_NAME` and the user are required to compose.
	///
	/// Credentials are NOT percent-encoded: a password containing `:`, `@`,
	/// `/`, `?`, `#` or whitespace needs a hand-encoded `DB_URL`.
	pub fn read(reader: &mut Reader) -> Self {
		let url = reader.secret("DB_URL").or_else(|| {
			let user = reader.string("DB_USER")?;
			let password = reader.secret("DB_PASSWORD");
			compose_url(reader, &user, password.as_deref())
		});
		let migration_url = reader
			.secret("DB_MIGRATE_URL")
			.or_else(|| {
				let user = reader.string("DB_MIGRATE_USER")?;
				let password = reader.secret("DB_MIGRATE_PASSWORD");
				compose_url(reader, &user, password.as_deref())
			})
			.or_else(|| url.clone());
		Self {
			url,
			migration_url,
			run_migrations: reader.flag("DB_MIGRATE", true),
			max_connections: reader.positive("DB_MAX_CONNECTIONS", DEFAULT_MAX_CONNECTIONS),
			acquire_timeout: reader.seconds("DB_ACQUIRE_TIMEOUT_SECS", DEFAULT_ACQUIRE_TIMEOUT),
		}
	}
}

/// Shared composer for both roles. `None` if `DB_HOST` or `DB_NAME` is missing.
fn compose_url(reader: &Reader, user: &str, password: Option<&str>) -> Option<String> {
	let db_type = reader.string("DB_TYPE").unwrap_or_else(|| DEFAULT_DB_TYPE.to_string());
	let host = reader.string("DB_HOST")?;
	let name = reader.string("DB_NAME")?;
	let authority = match password {
		Some(password) => format!("{user}:{password}"),
		None => user.to_string(),
	};
	let host_port = match reader.string("DB_PORT") {
		Some(port) => format!("{host}:{port}"),
		None => host,
	};
	Some(format!("{db_type}://{authority}@{host_port}/{name}"))
}

// URLs carry passwords: never print them.
impl std::fmt::Debug for DatabaseConfig {
	fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		formatter
			.debug_struct("DatabaseConfig")
			.field("url", &self.url.as_ref().map(|_| "<redacted>"))
			.field("migration_url", &self.migration_url.as_ref().map(|_| "<redacted>"))
			.field("run_migrations", &self.run_migrations)
			.field("max_connections", &self.max_connections)
			.field("acquire_timeout", &self.acquire_timeout)
			.finish()
	}
}

#[cfg(test)]
mod tests {
	use super::*;
	use crate::config::MapSource;

	fn read(pairs: &[(&str, &str)]) -> DatabaseConfig {
		let source = MapSource::new(pairs);
		let mut reader = Reader::new(&source);
		let config = DatabaseConfig::read(&mut reader);
		reader.finish().unwrap();
		config
	}

	#[test]
	fn nothing_configured() {
		let config = read(&[]);
		assert!(config.url.is_none() && config.migration_url.is_none());
		assert!(config.run_migrations);
		assert_eq!(config.max_connections, DEFAULT_MAX_CONNECTIONS);
	}

	#[test]
	fn explicit_url_wins_and_migrations_fall_back_to_it() {
		let config = read(&[("DB_URL", "postgres://a:b@h/db"), ("DB_HOST", "ignored"), ("DB_USER", "x"), ("DB_NAME", "y")]);
		assert_eq!(config.url.as_deref(), Some("postgres://a:b@h/db"));
		assert_eq!(config.migration_url, config.url);
	}

	#[test]
	fn composed_urls_per_role() {
		let config = read(&[
			("DB_HOST", "postgres"),
			("DB_PORT", "5432"),
			("DB_NAME", "rates"),
			("DB_USER", "app"),
			("DB_PASSWORD", "secret"),
			("DB_MIGRATE_USER", "owner"),
			("DB_MIGRATE_PASSWORD", "ddl"),
		]);
		assert_eq!(config.url.as_deref(), Some("postgres://app:secret@postgres:5432/rates"));
		assert_eq!(config.migration_url.as_deref(), Some("postgres://owner:ddl@postgres:5432/rates"));
	}

	#[test]
	fn incomplete_parts_mean_not_configured() {
		assert!(read(&[("DB_USER", "app"), ("DB_NAME", "rates")]).url.is_none(), "no host");
	}

	#[test]
	fn debug_redacts_urls() {
		let config = read(&[("DB_URL", "postgres://a:supersecret@h/db")]);
		assert!(!format!("{config:?}").contains("supersecret"));
	}
}
