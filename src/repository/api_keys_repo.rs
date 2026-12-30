// src/repository/api_keys_repo.rs
//
// API keys (spec 02 §10, spec 09). Looked up by `prefix` (unique index);
// the secret hash is compared by the caller in constant time.

use chrono::{DateTime, Utc};
use serde::Serialize;
use sqlx::{AssertSqlSafe, FromRow, PgPool};
use uuid::Uuid;

/// A key as shown to its owner — never the hash.
#[derive(Debug, Clone, FromRow, Serialize)]
pub struct ApiKeyRow {
	#[serde(rename = "id")]
	pub uuid:              Uuid,
	pub prefix:            String,
	pub name:              String,
	pub scopes:            Vec<String>,
	pub allowed_providers: Option<Vec<String>>,
	pub allowed_countries: Option<Vec<String>>,
	pub expires_at:        Option<DateTime<Utc>>,
	pub last_used_at:      Option<DateTime<Utc>>,
	/// The key's own caps; `None` = only the account's limits apply.
	pub daily_quota:       Option<i32>,
	pub monthly_quota:     Option<i32>,
	pub status:            String,
	pub created_at:        DateTime<Utc>,
}

const KEY_COLUMNS: &str = "uuid, prefix::TEXT AS prefix, name, scopes, allowed_providers, allowed_countries,
	expires_at, last_used_at, daily_quota, monthly_quota, status::TEXT AS status, created_at";

/// What authentication needs about a key, joined with its owner's state.
#[derive(Debug, Clone, FromRow)]
pub struct ApiKeyAuthRow {
	pub api_keys_id:       i64,
	pub users_id:          i64,
	pub key_hash:          String,
	pub scopes:            Vec<String>,
	pub allowed_providers: Option<Vec<String>>,
	pub allowed_countries: Option<Vec<String>>,
	pub expires_at:        Option<DateTime<Utc>>,
	pub usable:            bool,
	/// User-level limits: override, else the plan's (NULL = unlimited).
	pub user_daily_quota:   Option<i32>,
	pub user_monthly_quota: Option<i32>,
	pub trial_ends_at:      Option<DateTime<Utc>>,
	/// Key-level caps (NULL = none).
	pub key_daily_quota:    Option<i32>,
	pub key_monthly_quota:  Option<i32>,
}

#[derive(Debug, Clone)]
pub struct NewApiKey<'a> {
	pub users_id:          i64,
	pub prefix:            &'a str,
	pub key_hash:          &'a str,
	pub name:              &'a str,
	pub allowed_providers: Option<&'a [String]>,
	pub allowed_countries: Option<&'a [String]>,
	pub expires_at:        Option<DateTime<Utc>>,
}

pub async fn create(pool: &PgPool, input: NewApiKey<'_>) -> Result<ApiKeyRow, sqlx::Error> {
	sqlx::query_as::<_, ApiKeyRow>(AssertSqlSafe(format!(
		"INSERT INTO api_keys (users_id, prefix, key_hash, name, allowed_providers, allowed_countries, expires_at)
		 VALUES ($1, $2, $3, $4, $5, $6, $7)
		 RETURNING {KEY_COLUMNS}"
	)))
	.bind(input.users_id)
	.bind(input.prefix)
	.bind(input.key_hash)
	.bind(input.name)
	.bind(input.allowed_providers)
	.bind(input.allowed_countries)
	.bind(input.expires_at)
	.fetch_one(pool)
	.await
}

pub async fn count_active_for_user(pool: &PgPool, users_id: i64) -> Result<i64, sqlx::Error> {
	sqlx::query_scalar(
		"SELECT COUNT(*) FROM api_keys
		 WHERE users_id = $1 AND status = 'active' AND (expires_at IS NULL OR expires_at > now())",
	)
	.bind(users_id)
	.fetch_one(pool)
	.await
}

pub async fn list_for_user(pool: &PgPool, users_id: i64) -> Result<Vec<ApiKeyRow>, sqlx::Error> {
	sqlx::query_as::<_, ApiKeyRow>(AssertSqlSafe(format!(
		"SELECT {KEY_COLUMNS} FROM api_keys WHERE users_id = $1 ORDER BY created_at DESC, api_keys_id DESC"
	)))
	.bind(users_id)
	.fetch_all(pool)
	.await
}

/// Revoke one of the user's keys. Returns its prefix (to evict the cache),
/// `None` when the key does not exist, belongs to someone else, or was
/// already revoked.
pub async fn revoke_for_user(pool: &PgPool, users_id: i64, uuid: Uuid) -> Result<Option<String>, sqlx::Error> {
	sqlx::query_scalar(
		"UPDATE api_keys SET status = 'revoked', revoked_at = now(), is_active = false
		 WHERE users_id = $1 AND uuid = $2 AND status <> 'revoked'
		 RETURNING prefix::TEXT",
	)
	.bind(users_id)
	.bind(uuid)
	.fetch_optional(pool)
	.await
}

/// Key + owner state for authentication. `usable` folds every reason a key
/// may not be used (revoked, expired, owner not active).
pub async fn find_for_auth(pool: &PgPool, prefix: &str) -> Result<Option<ApiKeyAuthRow>, sqlx::Error> {
	sqlx::query_as::<_, ApiKeyAuthRow>(
		"SELECT k.api_keys_id, k.users_id, k.key_hash, k.scopes, k.allowed_providers, k.allowed_countries,
		        k.expires_at,
		        (k.is_active AND k.status = 'active' AND k.revoked_at IS NULL
		         AND (k.expires_at IS NULL OR k.expires_at > now())
		         AND u.is_active AND u.status = 'active') AS usable,
		        COALESCE(u.daily_quota_override, p.daily_quota) AS user_daily_quota,
		        COALESCE(u.monthly_quota_override, p.monthly_quota) AS user_monthly_quota,
		        u.trial_ends_at,
		        k.daily_quota AS key_daily_quota,
		        k.monthly_quota AS key_monthly_quota
		 FROM api_keys k
		 JOIN users u ON u.users_id = k.users_id
		 LEFT JOIN plans p ON p.plans_id = COALESCE(u.plans_id, (SELECT plans_id FROM plans WHERE is_default))
		 WHERE k.prefix = $1",
	)
	.bind(prefix)
	.fetch_optional(pool)
	.await
}

/// Admin: set (or clear) a key's own caps. Returns its prefix (to evict
/// the auth cache), `None` when unknown.
pub async fn set_limits(
	pool:          &PgPool,
	uuid:          Uuid,
	daily_quota:   Option<i32>,
	monthly_quota: Option<i32>,
) -> Result<Option<String>, sqlx::Error> {
	sqlx::query_scalar(
		"UPDATE api_keys SET daily_quota = $2, monthly_quota = $3
		 WHERE uuid = $1
		 RETURNING prefix::TEXT",
	)
	.bind(uuid)
	.bind(daily_quota)
	.bind(monthly_quota)
	.fetch_optional(pool)
	.await
}

/// Prefixes of every key of a user (cache eviction after a user change).
pub async fn prefixes_for_user(pool: &PgPool, users_id: i64) -> Result<Vec<String>, sqlx::Error> {
	sqlx::query_scalar("SELECT prefix::TEXT FROM api_keys WHERE users_id = $1")
		.bind(users_id)
		.fetch_all(pool)
		.await
}

/// Add `delta` requests to each `(api_keys_id, period_bucket)` and stamp
/// `last_used_at`. Deltas are additive, so every replica can flush its own.
pub async fn record_usage(pool: &PgPool, deltas: &[(i64, String, i64)]) -> Result<(), sqlx::Error> {
	if deltas.is_empty() {
		return Ok(());
	}
	let ids: Vec<i64> = deltas.iter().map(|(id, _, _)| *id).collect();
	let buckets: Vec<String> = deltas.iter().map(|(_, bucket, _)| bucket.clone()).collect();
	let counts: Vec<i64> = deltas.iter().map(|(_, _, count)| *count).collect();
	let mut transaction = pool.begin().await?;
	sqlx::query(
		"INSERT INTO usage_counters (api_keys_id, period_bucket, count)
		 SELECT * FROM UNNEST($1::BIGINT[], $2::TEXT[], $3::BIGINT[])
		 ON CONFLICT (api_keys_id, period_bucket) DO UPDATE SET count = usage_counters.count + EXCLUDED.count",
	)
	.bind(&ids)
	.bind(&buckets)
	.bind(&counts)
	.execute(&mut *transaction)
	.await?;
	sqlx::query("UPDATE api_keys SET last_used_at = now() WHERE api_keys_id = ANY($1)")
		.bind(&ids)
		.execute(&mut *transaction)
		.await?;
	transaction.commit().await
}

/// Per-key usage in `buckets` for one user (`/me/usage`).
#[derive(Debug, Clone, FromRow, Serialize)]
pub struct KeyUsageRow {
	#[serde(rename = "id")]
	pub uuid:          Uuid,
	pub prefix:        String,
	pub name:          String,
	pub period_bucket: String,
	pub count:         i64,
}

pub async fn usage_for_user(pool: &PgPool, users_id: i64, buckets: &[String]) -> Result<Vec<KeyUsageRow>, sqlx::Error> {
	sqlx::query_as::<_, KeyUsageRow>(
		"SELECT k.uuid, k.prefix::TEXT AS prefix, k.name, c.period_bucket, c.count
		 FROM usage_counters c
		 JOIN api_keys k ON k.api_keys_id = c.api_keys_id
		 WHERE k.users_id = $1 AND c.period_bucket = ANY($2)
		 ORDER BY k.created_at, c.period_bucket",
	)
	.bind(users_id)
	.bind(buckets)
	.fetch_all(pool)
	.await
}
