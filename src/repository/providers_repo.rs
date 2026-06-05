// src/repository/providers_repo.rs
//
// Repository for the `providers` table. Currently exposes the bare minimum
// needed by the BCV handler refactor: resolve a public provider `code`
// (e.g. "ve_bcv") to the internal `providers_id` consumed by other repos.
//
// Canonical reads (`find_by_id`, `find_by_uuid`, `list_active`) per spec
// 03-orm "Repository pattern" land when the first consumer needs them.
//
// References:
//   * `.ai/specs/02-database.md` — providers schema (section 3).
//   * `.ai/specs/03-orm.md` — sqlx conventions, repository pattern.

use sqlx::PgPool;

/// Resolve a provider `code` (e.g. `"ve_bcv"`, `"ar_bcra"`) to its internal
/// `providers_id`. Only returns the row when both `is_active = true` and
/// `status = 'active'`. Returns `None` when no such provider is configured.
///
/// Typical usage: the HTTP handler receives a code from the URL path, calls
/// this to get the internal `i64`, then queries downstream tables
/// (`rates`, `rate_fetch_attempts`, …) that reference `providers_id` directly.
pub async fn find_id_by_code(
	pool: &PgPool,
	code: &str,
) -> Result<Option<i64>, sqlx::Error> {
	sqlx::query_scalar::<_, i64>(
		"SELECT providers_id
		 FROM providers
		 WHERE code = $1
		   AND is_active
		   AND status = 'active'
		 LIMIT 1",
	)
	.bind(code)
	.fetch_optional(pool)
	.await
}
