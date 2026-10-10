// src/repository/users_repo.rs
//
// `users` (spec 02 §7, spec 09). `email` is CITEXT, so lookups are
// case-insensitive without lowercasing in Rust — as long as the parameter
// is cast to CITEXT too (`text = text` would compare case-sensitively).
// Enum columns are read as TEXT to keep the row types free of sqlx enum
// derives.

use chrono::{DateTime, Utc};
use sqlx::{FromRow, PgPool};
use uuid::Uuid;

#[derive(Debug, Clone, FromRow)]
pub struct UserRow {
	pub users_id:          i64,
	pub uuid:              Uuid,
	pub email:             String,
	pub password_hash:     String,
	pub role:              String,
	pub locale:            String,
	pub email_verified_at: Option<DateTime<Utc>>,
	pub last_login_at:     Option<DateTime<Utc>>,
	pub is_active:         bool,
	pub status:            String,
	pub created_at:        DateTime<Utc>,
}

impl UserRow {
	/// Whether the account may authenticate at all.
	pub fn can_sign_in(&self) -> bool {
		self.is_active && self.status == "active"
	}
}

const USER_COLUMNS: &str = "users_id, uuid, email::TEXT AS email, password_hash, role::TEXT AS role, locale,
	email_verified_at, last_login_at, is_active, status::TEXT AS status, created_at";

/// Insert a new user. `Ok(None)` when the email is already registered.
pub async fn create(pool: &PgPool, email: &str, password_hash: &str, locale: &str) -> Result<Option<UserRow>, sqlx::Error> {
	sqlx::query_as::<_, UserRow>(&format!(
		"INSERT INTO users (email, password_hash, locale)
		 VALUES ($1::CITEXT, $2, $3)
		 ON CONFLICT (email) DO NOTHING
		 RETURNING {USER_COLUMNS}"
	))
	.bind(email)
	.bind(password_hash)
	.bind(locale)
	.fetch_optional(pool)
	.await
}

pub async fn find_by_email(pool: &PgPool, email: &str) -> Result<Option<UserRow>, sqlx::Error> {
	sqlx::query_as::<_, UserRow>(&format!("SELECT {USER_COLUMNS} FROM users WHERE email = $1::CITEXT"))
		.bind(email)
		.fetch_optional(pool)
		.await
}

pub async fn find_by_uuid(pool: &PgPool, uuid: Uuid) -> Result<Option<UserRow>, sqlx::Error> {
	sqlx::query_as::<_, UserRow>(&format!("SELECT {USER_COLUMNS} FROM users WHERE uuid = $1"))
		.bind(uuid)
		.fetch_optional(pool)
		.await
}

pub async fn find_by_id(pool: &PgPool, users_id: i64) -> Result<Option<UserRow>, sqlx::Error> {
	sqlx::query_as::<_, UserRow>(&format!("SELECT {USER_COLUMNS} FROM users WHERE users_id = $1"))
		.bind(users_id)
		.fetch_optional(pool)
		.await
}

pub async fn touch_last_login(pool: &PgPool, users_id: i64) -> Result<(), sqlx::Error> {
	sqlx::query("UPDATE users SET last_login_at = now() WHERE users_id = $1")
		.bind(users_id)
		.execute(pool)
		.await?;
	Ok(())
}
