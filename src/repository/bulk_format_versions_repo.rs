// src/repository/bulk_format_versions_repo.rs
//
// Versioned native file layouts per provider (spec 08-importer "Native bulk
// formats per provider"). A version is never edited once published: a
// layout change ships as `v{N+1}` and the previous row gets a
// `deprecated_date`, so legacy files keep parsing with their own spec.

use chrono::NaiveDate;
use serde_json::Value as JsonValue;
use sqlx::{AssertSqlSafe, FromRow, PgPool};

#[derive(Debug, Clone, FromRow)]
pub struct BulkFormatVersionRow {
	pub bulk_format_versions_id: i64,
	pub providers_id:            i64,
	pub version_label:           String,
	pub spec:                    JsonValue,
	pub introduced_date:         NaiveDate,
	pub deprecated_date:         Option<NaiveDate>,
}

const COLUMNS: &str = "bulk_format_versions_id, providers_id, version_label, spec, introduced_date, deprecated_date";

/// Current version: not deprecated, newest `introduced_date` first.
pub async fn find_current(pool: &PgPool, providers_id: i64) -> Result<Option<BulkFormatVersionRow>, sqlx::Error> {
	sqlx::query_as::<_, BulkFormatVersionRow>(AssertSqlSafe(format!(
		"SELECT {COLUMNS}
		 FROM bulk_format_versions
		 WHERE providers_id = $1
		   AND deprecated_date IS NULL
		   AND is_active
		   AND status = 'active'
		 ORDER BY introduced_date DESC
		 LIMIT 1"
	)))
	.bind(providers_id)
	.fetch_optional(pool)
	.await
}

/// Provider that can import its source's own files.
#[derive(Debug, Clone, FromRow)]
pub struct ImportableProvider {
	pub code:          String,
	pub name:          String,
	pub version_label: String,
	pub format_label:  Option<String>,
	pub format_url:    Option<String>,
}

/// Active providers with a current native format, by name.
pub async fn list_importable(pool: &PgPool) -> Result<Vec<ImportableProvider>, sqlx::Error> {
	sqlx::query_as::<_, ImportableProvider>(
		"SELECT p.code, p.name, v.version_label,
		        v.spec->>'format_label' AS format_label, v.spec->>'format_url' AS format_url
		 FROM providers p
		 CROSS JOIN LATERAL (
		     SELECT version_label, spec
		     FROM bulk_format_versions
		     WHERE providers_id = p.providers_id
		       AND deprecated_date IS NULL
		       AND is_active
		       AND status = 'active'
		     ORDER BY introduced_date DESC
		     LIMIT 1
		 ) v
		 WHERE p.is_active AND p.status = 'active'
		 ORDER BY p.name",
	)
	.fetch_all(pool)
	.await
}

/// Explicit version (`v1`, `v2`, …), deprecated or not — legacy files are
/// imported with the version they were published under.
pub async fn find_by_label(
	pool:          &PgPool,
	providers_id:  i64,
	version_label: &str,
) -> Result<Option<BulkFormatVersionRow>, sqlx::Error> {
	sqlx::query_as::<_, BulkFormatVersionRow>(AssertSqlSafe(format!(
		"SELECT {COLUMNS}
		 FROM bulk_format_versions
		 WHERE providers_id = $1
		   AND version_label = $2
		   AND is_active
		 LIMIT 1"
	)))
	.bind(providers_id)
	.bind(version_label)
	.fetch_optional(pool)
	.await
}
