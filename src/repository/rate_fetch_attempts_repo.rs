// src/repository/rate_fetch_attempts_repo.rs
//
// Repository for the `rate_fetch_attempts` audit table — every scheduler
// tick that calls `provider.fetch()` should open a row at the start of an
// attempt and close it with one of the terminal `fetch_result` states.
//
// References:
//   * `.ai/specs/02-database.md` — schema (section 5).
//   * `.ai/specs/07-scheduler.md` — retry-loop integration that consumes
//     these functions.
//   * `migrations/20260513025710_rates_attempts_holidays.sql` — canonical DDL.

use sqlx::PgPool;

/// Mirrors the SQL `fetch_status` ENUM. Independent of the generic
/// `rate_fetch_attempts.status` (ADR 0006 workflow column) — `fetch_result`
/// describes how the upstream call ended, `status` tracks the row's
/// soft-disable / archival lifecycle.
///
/// Both `sqlx(rename_all)` and `serde(rename_all)` are set so JSON wire
/// format and SQL ENUM stay aligned, matching the convention from
/// `rates_repo::RatesStatus`.
#[derive(sqlx::Type, Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[sqlx(type_name = "fetch_status", rename_all = "snake_case")]
#[serde(rename_all = "snake_case")]
pub enum FetchStatus {
	Success,
	NoChange,
	Failed,
	Retrying,
}

/// Open a new attempt row in the `retrying` state. Returns the auto-assigned
/// primary key so the caller can close the row later with one of the
/// `complete_*` functions.
///
/// `attempt_n` is 1-based — the first attempt is `1`, the first retry `2`,
/// and so on. The retry policy in spec 07 caps it at `max_attempts`.
pub async fn start_attempt(
	pool:         &PgPool,
	providers_id: i64,
	attempt_n:    i16,
) -> Result<i64, sqlx::Error> {
	let row: (i64,) = sqlx::query_as(
		"INSERT INTO rate_fetch_attempts (providers_id, attempt_n, fetch_result)
		 VALUES ($1, $2, 'retrying')
		 RETURNING rate_fetch_attempts_id",
	)
	.bind(providers_id)
	.bind(attempt_n)
	.fetch_one(pool)
	.await?;

	Ok(row.0)
}

/// Close an attempt row with `fetch_result = 'success'`, stamping `ended_at`
/// and the count of rates persisted by the caller. The latter is informational
/// only — it does NOT verify against the actual row count.
pub async fn complete_success(
	pool:           &PgPool,
	attempt_id:     i64,
	rates_inserted: i32,
) -> Result<(), sqlx::Error> {
	sqlx::query(
		"UPDATE rate_fetch_attempts
		 SET fetch_result   = 'success',
		     ended_at       = now(),
		     rates_inserted = $2
		 WHERE rate_fetch_attempts_id = $1",
	)
	.bind(attempt_id)
	.bind(rates_inserted)
	.execute(pool)
	.await?;

	Ok(())
}

/// Close an attempt row with `fetch_result = 'no_change'` — the upstream
/// returned its previous `source_hash`, no new rates to persist.
pub async fn complete_no_change(
	pool:       &PgPool,
	attempt_id: i64,
) -> Result<(), sqlx::Error> {
	sqlx::query(
		"UPDATE rate_fetch_attempts
		 SET fetch_result = 'no_change',
		     ended_at     = now()
		 WHERE rate_fetch_attempts_id = $1",
	)
	.bind(attempt_id)
	.execute(pool)
	.await?;

	Ok(())
}

/// Close an attempt row with `fetch_result = 'failed'`, capturing the error
/// message for postmortem. Callers should pass the upstream-facing message
/// (`ProviderError::Network(_).to_string()`, `"rate_limited"`, …) so log
/// aggregators can group by cause without parsing.
pub async fn complete_failed(
	pool:          &PgPool,
	attempt_id:    i64,
	error_message: &str,
) -> Result<(), sqlx::Error> {
	sqlx::query(
		"UPDATE rate_fetch_attempts
		 SET fetch_result = 'failed',
		     ended_at     = now(),
		     error        = $2
		 WHERE rate_fetch_attempts_id = $1",
	)
	.bind(attempt_id)
	.bind(error_message)
	.execute(pool)
	.await?;

	Ok(())
}

#[cfg(test)]
mod tests {
	use super::*;

	// Pure unit tests over the type plumbing. Live-DB integration tests via
	// `#[sqlx::test]` belong to the broader
	// "Tests for scheduler firing, validity windows, importer happy path +
	// errors" task in `.ai/checklists/fase-1-free-functional-api.md`.

	#[test]
	fn fetch_status_serializes_as_snake_case() {
		// JSON wire format must match the SQL enum exactly so reading from
		// `rate_fetch_attempts` and reserialising round-trips without drift.
		assert_eq!(serde_json::to_string(&FetchStatus::Success).unwrap(),  "\"success\"");
		assert_eq!(serde_json::to_string(&FetchStatus::NoChange).unwrap(), "\"no_change\"");
		assert_eq!(serde_json::to_string(&FetchStatus::Failed).unwrap(),   "\"failed\"");
		assert_eq!(serde_json::to_string(&FetchStatus::Retrying).unwrap(), "\"retrying\"");
	}
}
