// src/repository/bulk_imports_repo.rs
//
// Lifecycle of `bulk_imports` rows (spec 08-importer "Tracking en DB"):
// `create` (pending) → `mark_processing` → `update_progress`* → `finish`
// (completed / partial / failed). Polled by `GET /admin/imports/{id}`.
//
// References:
//   * `migrations/20260605010000_bulk_imports.sql` — base DDL.
//   * `migrations/20261002000000_bulk_format_versions.sql` — `native`
//     format, `bulk_format_versions_id`, `dry_run`.

use chrono::{DateTime, Utc};
use serde::Serialize;
use serde_json::Value as JsonValue;
use sqlx::{FromRow, PgPool};
use uuid::Uuid;

/// `bulk_imports.users_id` placeholder for imports authenticated with the
/// interim admin token (no `users` table until Fase 4) and for the offline
/// CLI. Replaced by the real user id once auth lands.
pub const SYSTEM_USERS_ID: i64 = 0;

#[derive(Debug, Clone)]
pub struct NewBulkImport<'a> {
	pub providers_id:            i64,
	pub users_id:                i64,
	pub filename:                &'a str,
	/// `import_format` enum value: `csv`, `tsv`, `psv`, `txt`, `native`.
	pub format:                  &'a str,
	pub bulk_format_versions_id: Option<i64>,
	pub dry_run:                 bool,
}

#[derive(Debug, Clone, FromRow, Serialize)]
pub struct BulkImportRow {
	pub bulk_imports_id:         i64,
	pub uuid:                    Uuid,
	pub providers_id:            i64,
	pub filename:                String,
	pub format:                  String,
	pub bulk_format_versions_id: Option<i64>,
	pub dry_run:                 bool,
	pub progress:                String,
	pub rows_total:              Option<i32>,
	pub rows_ok:                 i32,
	pub rows_err:                i32,
	pub error_log:               Option<JsonValue>,
	pub started_at:              Option<DateTime<Utc>>,
	pub ended_at:                Option<DateTime<Utc>>,
	pub created_at:              DateTime<Utc>,
}

pub async fn create(pool: &PgPool, input: NewBulkImport<'_>) -> Result<i64, sqlx::Error> {
	sqlx::query_scalar(
		"INSERT INTO bulk_imports (providers_id, users_id, filename, format, bulk_format_versions_id, dry_run)
		 VALUES ($1, $2, $3, $4::import_format, $5, $6)
		 RETURNING bulk_imports_id",
	)
	.bind(input.providers_id)
	.bind(input.users_id)
	.bind(input.filename)
	.bind(input.format)
	.bind(input.bulk_format_versions_id)
	.bind(input.dry_run)
	.fetch_one(pool)
	.await
}

pub async fn mark_processing(pool: &PgPool, bulk_imports_id: i64, rows_total: Option<i32>) -> Result<(), sqlx::Error> {
	sqlx::query(
		"UPDATE bulk_imports
		 SET progress = 'processing', started_at = now(), rows_total = $2
		 WHERE bulk_imports_id = $1",
	)
	.bind(bulk_imports_id)
	.bind(rows_total)
	.execute(pool)
	.await
	.map(|_| ())
}

pub async fn update_progress(pool: &PgPool, bulk_imports_id: i64, rows_ok: i32, rows_err: i32) -> Result<(), sqlx::Error> {
	sqlx::query("UPDATE bulk_imports SET rows_ok = $2, rows_err = $3 WHERE bulk_imports_id = $1")
		.bind(bulk_imports_id)
		.bind(rows_ok)
		.bind(rows_err)
		.execute(pool)
		.await
		.map(|_| ())
}

/// Close the job. `progress` is one of `completed`, `partial`, `failed`.
pub async fn finish(
	pool:            &PgPool,
	bulk_imports_id: i64,
	progress:        &str,
	rows_total:      i32,
	rows_ok:         i32,
	rows_err:        i32,
	error_log:       Option<JsonValue>,
) -> Result<(), sqlx::Error> {
	sqlx::query(
		"UPDATE bulk_imports
		 SET progress = $2::import_progress, rows_total = $3, rows_ok = $4, rows_err = $5,
		     error_log = $6, started_at = COALESCE(started_at, now()), ended_at = now()
		 WHERE bulk_imports_id = $1",
	)
	.bind(bulk_imports_id)
	.bind(progress)
	.bind(rows_total)
	.bind(rows_ok)
	.bind(rows_err)
	.bind(error_log)
	.execute(pool)
	.await
	.map(|_| ())
}

pub async fn find_by_id(pool: &PgPool, bulk_imports_id: i64) -> Result<Option<BulkImportRow>, sqlx::Error> {
	sqlx::query_as::<_, BulkImportRow>(
		"SELECT bulk_imports_id, uuid, providers_id, filename, format::TEXT AS format,
		        bulk_format_versions_id, dry_run, progress::TEXT AS progress,
		        rows_total, rows_ok, rows_err, error_log, started_at, ended_at, created_at
		 FROM bulk_imports
		 WHERE bulk_imports_id = $1 AND is_active",
	)
	.bind(bulk_imports_id)
	.fetch_optional(pool)
	.await
}

/// Row of the admin list: no `error_log`, which can hold 1000 entries.
#[derive(Debug, Clone, FromRow, Serialize)]
pub struct BulkImportSummary {
	#[serde(rename = "id")]
	pub bulk_imports_id: i64,
	pub provider:        String,
	pub provider_name:   String,
	pub filename:        String,
	pub format:          String,
	pub dry_run:         bool,
	#[serde(rename = "status")]
	pub progress:        String,
	pub rows_total:      Option<i32>,
	pub rows_ok:         i32,
	pub rows_err:        i32,
	pub created_at:      DateTime<Utc>,
	pub ended_at:        Option<DateTime<Utc>>,
}

/// Latest imports, newest first.
pub async fn list_recent(pool: &PgPool, limit: i64) -> Result<Vec<BulkImportSummary>, sqlx::Error> {
	sqlx::query_as::<_, BulkImportSummary>(
		"SELECT i.bulk_imports_id, p.code AS provider, p.name AS provider_name, i.filename,
		        i.format::TEXT AS format, i.dry_run, i.progress::TEXT AS progress,
		        i.rows_total, i.rows_ok, i.rows_err, i.created_at, i.ended_at
		 FROM bulk_imports i
		 JOIN providers p USING (providers_id)
		 WHERE i.is_active
		 ORDER BY i.bulk_imports_id DESC
		 LIMIT $1",
	)
	.bind(limit)
	.fetch_all(pool)
	.await
}
