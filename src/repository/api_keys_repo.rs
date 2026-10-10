// src/repository/api_keys_repo.rs
//
// API keys (spec 02 §10, spec 09). Looked up by `prefix` (unique index);
// the secret hash is compared by the caller in constant time.

use chrono::{DateTime, Utc};
use serde::Serialize;
use sqlx::{FromRow, PgPool};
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
	pub status:            String,
	pub created_at:        DateTime<Utc>,
}

const KEY_COLUMNS: &str = "uuid, prefix::TEXT AS prefix, name, scopes, allowed_providers, allowed_countries,
	expires_at, last_used_at, status::TEXT AS status, created_at";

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
	sqlx::query_as::<_, ApiKeyRow>(&format!(
		"INSERT INTO api_keys (users_id, prefix, key_hash, name, allowed_providers, allowed_countries, expires_at)
		 VALUES ($1, $2, $3, $4, $5, $6, $7)
		 RETURNING {KEY_COLUMNS}"
	))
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
	sqlx::query_as::<_, ApiKeyRow>(&format!(
		"SELECT {KEY_COLUMNS} FROM api_keys WHERE users_id = $1 ORDER BY created_at DESC, api_keys_id DESC"
	))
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
		         AND u.is_active AND u.status = 'active') AS usable
		 FROM api_keys k
		 JOIN users u ON u.users_id = k.users_id
		 WHERE k.prefix = $1",
	)
	.bind(prefix)
	.fetch_optional(pool)
	.await
}
