use std::time::Duration;

use sqlx::{postgres::PgPoolOptions, ConnectOptions, Connection, PgConnection, PgPool};

const DEFAULT_MAX_CONNECTIONS: u32 = 10;
const DEFAULT_ACQUIRE_TIMEOUT_SECS: u64 = 5;

/// Build a Postgres connection pool from a database URL.
///
/// Pool sizing comes from env vars `DB_MAX_CONNECTIONS` and
/// `DB_ACQUIRE_TIMEOUT_SECS`, falling back to safe defaults.
pub async fn connect(database_url: &str) -> Result<PgPool, sqlx::Error> {
	let max_connections = std::env::var("DB_MAX_CONNECTIONS")
		.ok()
		.and_then(|value| value.parse::<u32>().ok())
		.unwrap_or(DEFAULT_MAX_CONNECTIONS);

	let acquire_timeout_secs = std::env::var("DB_ACQUIRE_TIMEOUT_SECS")
		.ok()
		.and_then(|value| value.parse::<u64>().ok())
		.unwrap_or(DEFAULT_ACQUIRE_TIMEOUT_SECS);

	PgPoolOptions::new()
		.max_connections(max_connections)
		.acquire_timeout(Duration::from_secs(acquire_timeout_secs))
		.connect(database_url)
		.await
}

/// Apply every pending migration under `./migrations` using a one-shot connection
/// opened with the supplied URL. The URL **should belong to the privileged owner role**
/// (`exchange_rates_migration`), not the runtime app role — migrations are DDL.
///
/// Migrations are embedded at compile time by the `sqlx::migrate!` macro, so the
/// runtime binary carries them; no filesystem access at deploy time.
pub async fn run_migrations(migration_url: &str) -> Result<(), sqlx::Error> {
	let mut conn: PgConnection = migration_url.parse::<sqlx::postgres::PgConnectOptions>()?
		.connect()
		.await?;
	sqlx::migrate!("./migrations").run(&mut conn).await?;
	conn.close().await?;
	Ok(())
}

/// Whether the `serve` mode should auto-apply migrations at startup.
///
/// Controlled by the `DB_MIGRATE` env var. Defaults to `true` so that fresh
/// deployments come up with the latest schema. Accepted truthy values:
/// `Y`, `YES`, `TRUE`, `T`, `1` (case-insensitive). Anything else is treated as false.
pub fn should_run_migrations() -> bool {
	match std::env::var("DB_MIGRATE") {
		Ok(value) if !value.is_empty() => matches!(
			value.to_ascii_uppercase().as_str(),
			"Y" | "YES" | "TRUE" | "T" | "1"
		),
		_ => true,
	}
}
