use sqlx::{postgres::PgPoolOptions, ConnectOptions, Connection, PgConnection, PgPool};

use super::DatabaseConfig;

/// Build the runtime Postgres pool.
pub async fn connect(config: &DatabaseConfig, database_url: &str) -> Result<PgPool, sqlx::Error> {
	PgPoolOptions::new()
		.max_connections(config.max_connections)
		.acquire_timeout(config.acquire_timeout)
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
	apply_migrations(&mut conn).await?;
	conn.close().await?;
	Ok(())
}

/// Apply every pending migration on `conn`, keeping sqlx's history table in `app`.
pub(crate) async fn apply_migrations(conn: &mut PgConnection) -> Result<(), sqlx::Error> {
	pin_migrations_table(conn).await?;
	sqlx::migrate!("./migrations").run(conn).await?;
	Ok(())
}

/// sqlx resolves `_sqlx_migrations` through the role's `search_path`
/// (`app, public`). On a fresh database `app` does not exist until migration 1,
/// so the history table used to land in `public`; every later run then created
/// an empty one in `app` and replayed migration 1 onwards until one failed.
///
/// Creating `app` first pins the table there. Databases migrated before this
/// fix get their `public` history moved once, dropping the partial `app` copy
/// that the replay left behind (its versions are always a subset of `public`).
async fn pin_migrations_table(conn: &mut PgConnection) -> Result<(), sqlx::Error> {
	sqlx::query("CREATE SCHEMA IF NOT EXISTS app").execute(&mut *conn).await?;
	sqlx::query(
		r"
		DO $$
		BEGIN
			IF to_regclass('public._sqlx_migrations') IS NULL THEN
				RETURN;
			END IF;
			IF to_regclass('app._sqlx_migrations') IS NOT NULL THEN
				IF EXISTS (
					SELECT version FROM app._sqlx_migrations
					EXCEPT
					SELECT version FROM public._sqlx_migrations
				) THEN
					RAISE EXCEPTION 'app._sqlx_migrations has versions missing from public._sqlx_migrations: reconcile them by hand';
				END IF;
				DROP TABLE app._sqlx_migrations;
			END IF;
			ALTER TABLE public._sqlx_migrations SET SCHEMA app;
		END $$
		",
	)
	.execute(&mut *conn)
	.await?;
	Ok(())
}

