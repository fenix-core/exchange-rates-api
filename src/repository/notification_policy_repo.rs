// src/repository/notification_policy_repo.rs
//
// Channel policy storage (ADR 0013): the global default
// (`notification_settings.code = 'global'`) and the per-provider override
// (`providers.notification_policy`, NULL = inherit).

use serde_json::Value as JsonValue;
use sqlx::{PgExecutor, PgPool};

const GLOBAL: &str = "global";

pub async fn global<'e, E: PgExecutor<'e>>(executor: E) -> Result<Option<JsonValue>, sqlx::Error> {
	sqlx::query_scalar(
		"SELECT policy FROM notification_settings WHERE code = $1 AND is_active AND status = 'active'",
	)
	.bind(GLOBAL)
	.fetch_optional(executor)
	.await
}

pub async fn set_global(pool: &PgPool, policy: &JsonValue) -> Result<(), sqlx::Error> {
	sqlx::query(
		"INSERT INTO notification_settings (code, policy) VALUES ($1, $2)
		 ON CONFLICT (code) DO UPDATE SET policy = EXCLUDED.policy, is_active = true, status = 'active'",
	)
	.bind(GLOBAL)
	.bind(policy)
	.execute(pool)
	.await
	.map(|_| ())
}

/// `(provider code, override)` by id. `None` when the provider is gone.
pub async fn provider_override_by_id<'e, E: PgExecutor<'e>>(
	executor:     E,
	providers_id: i64,
) -> Result<Option<(String, Option<JsonValue>)>, sqlx::Error> {
	sqlx::query_as("SELECT code, notification_policy FROM providers WHERE providers_id = $1")
		.bind(providers_id)
		.fetch_optional(executor)
		.await
}

/// Override of an active provider by code. Outer `None` = unknown provider.
pub async fn provider_override(pool: &PgPool, code: &str) -> Result<Option<Option<JsonValue>>, sqlx::Error> {
	sqlx::query_scalar(
		"SELECT notification_policy FROM providers WHERE code = $1 AND is_active AND status = 'active'",
	)
	.bind(code)
	.fetch_optional(pool)
	.await
}

/// Set (`Some`) or clear (`None` = inherit) a provider override. Returns
/// `false` when the provider does not exist.
pub async fn set_provider_override(pool: &PgPool, code: &str, policy: Option<&JsonValue>) -> Result<bool, sqlx::Error> {
	sqlx::query("UPDATE providers SET notification_policy = $2 WHERE code = $1 AND is_active AND status = 'active'")
		.bind(code)
		.bind(policy)
		.execute(pool)
		.await
		.map(|result| result.rows_affected() > 0)
}
