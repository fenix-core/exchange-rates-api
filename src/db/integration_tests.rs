// src/db/integration_tests.rs
//
// Startup migrations against an ephemeral database (`#[sqlx::test]` without
// its own migrator): the history table must live in `app` and a second run
// (every restart / rollout replica) must be a no-op, including on databases
// migrated before the history table was pinned there.

use sqlx::{PgConnection, PgPool};

use super::pool::apply_migrations;

fn migration_count() -> i64 {
	i64::try_from(sqlx::migrate!("./migrations").iter().count()).unwrap()
}

async fn history_tables(conn: &mut PgConnection) -> (bool, bool) {
	sqlx::query_as(
		"SELECT to_regclass('public._sqlx_migrations') IS NOT NULL, to_regclass('app._sqlx_migrations') IS NOT NULL",
	)
	.fetch_one(conn)
	.await
	.unwrap()
}

async fn applied_in_app(conn: &mut PgConnection) -> i64 {
	sqlx::query_scalar("SELECT count(*) FROM app._sqlx_migrations WHERE success")
		.fetch_one(conn)
		.await
		.unwrap()
}

#[sqlx::test(migrations = false)]
#[ignore = "requires Postgres (DATABASE_URL)"]
async fn repeated_runs_keep_the_history_in_app(pool: PgPool) {
	let mut conn = pool.acquire().await.unwrap();

	apply_migrations(&mut conn).await.unwrap();
	apply_migrations(&mut conn).await.expect("a second run must be a no-op");

	assert_eq!(history_tables(&mut conn).await, (false, true));
	assert_eq!(applied_in_app(&mut conn).await, migration_count());
}

#[sqlx::test(migrations = false)]
#[ignore = "requires Postgres (DATABASE_URL)"]
async fn history_left_in_public_is_moved_to_app(pool: PgPool) {
	let mut conn = pool.acquire().await.unwrap();

	// Pre-fix behavior: the first run records the history in `public`, the
	// second creates an empty copy in `app` and fails replaying migrations.
	sqlx::migrate!("./migrations").run(&mut *conn).await.unwrap();
	assert!(sqlx::migrate!("./migrations").run(&mut *conn).await.is_err());
	assert_eq!(history_tables(&mut conn).await, (true, true));

	apply_migrations(&mut conn).await.expect("the legacy history must be repaired");

	assert_eq!(history_tables(&mut conn).await, (false, true));
	assert_eq!(applied_in_app(&mut conn).await, migration_count());
}
