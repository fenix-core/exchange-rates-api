// src/repository/currencies_repo.rs
//
// Repository for the `currencies` table. Currently exposes the bare minimum
// needed by the BCV handler refactor: resolve an ISO 4217 alpha code
// (`"USD"`, `"EUR"`, …) to the internal `currencies_id`.
//
// Canonical reads (`find_by_id`, `find_by_uuid`, `list_active`) per spec
// 03-orm "Repository pattern" land when the first consumer needs them.
//
// References:
//   * `.ai/specs/02-database.md` — currencies schema (section 2).
//   * `.ai/specs/03-orm.md` — sqlx conventions, repository pattern.

use sqlx::PgPool;

/// Resolve a currency `code` (`"USD"`, `"EUR"`, `"VES"`, crypto convention…)
/// to its internal `currencies_id`. Only returns the row when both
/// `is_active = true` and `status = 'active'`. Returns `None` when no such
/// currency exists in the catalog.
///
/// The lookup is case-sensitive — `code` should already be normalised by
/// the caller (`code.to_uppercase()` in the handler) since the schema stores
/// uppercase ISO codes.
pub async fn find_id_by_code(
	pool: &PgPool,
	code: &str,
) -> Result<Option<i64>, sqlx::Error> {
	sqlx::query_scalar::<_, i64>(
		"SELECT currencies_id
		 FROM currencies
		 WHERE code = $1
		   AND is_active
		   AND status = 'active'
		 LIMIT 1",
	)
	.bind(code)
	.fetch_optional(pool)
	.await
}
