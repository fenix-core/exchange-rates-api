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

/// Insert a new user on the default plan, with that plan's trial.
/// `Ok(None)` when the email is already registered.
pub async fn create(pool: &PgPool, email: &str, password_hash: &str, locale: &str) -> Result<Option<UserRow>, sqlx::Error> {
	sqlx::query_as::<_, UserRow>(&format!(
		"INSERT INTO users (email, password_hash, locale, plans_id, trial_ends_at)
		 SELECT $1::CITEXT, $2, $3, p.plans_id,
		        CASE WHEN p.trial_days > 0 THEN now() + make_interval(days => p.trial_days) END
		 FROM (SELECT NULL) AS seed
		 LEFT JOIN plans p ON p.is_default AND p.is_active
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

/// A user's plan and effective user-level limits (override, else plan).
#[derive(Debug, Clone, FromRow, serde::Serialize)]
pub struct UserLimits {
	pub plan_code:     Option<String>,
	pub plan_name:     Option<String>,
	pub daily_quota:   Option<i32>,
	pub monthly_quota: Option<i32>,
	pub trial_ends_at: Option<DateTime<Utc>>,
}

pub async fn limits_for_user(pool: &PgPool, users_id: i64) -> Result<Option<UserLimits>, sqlx::Error> {
	sqlx::query_as::<_, UserLimits>(
		"SELECT p.code AS plan_code, p.name AS plan_name,
		        COALESCE(u.daily_quota_override, p.daily_quota) AS daily_quota,
		        COALESCE(u.monthly_quota_override, p.monthly_quota) AS monthly_quota,
		        u.trial_ends_at
		 FROM users u
		 LEFT JOIN plans p ON p.plans_id = COALESCE(u.plans_id, (SELECT plans_id FROM plans WHERE is_default))
		 WHERE u.users_id = $1",
	)
	.bind(users_id)
	.fetch_optional(pool)
	.await
}

/// Admin: set (or clear with `None`) a user's quota overrides and trial end.
pub async fn set_limits(
	pool:          &PgPool,
	uuid:          Uuid,
	daily_quota:   Option<i32>,
	monthly_quota: Option<i32>,
	trial_ends_at: Option<DateTime<Utc>>,
) -> Result<Option<i64>, sqlx::Error> {
	sqlx::query_scalar(
		"UPDATE users
		 SET daily_quota_override = $2, monthly_quota_override = $3, trial_ends_at = $4
		 WHERE uuid = $1
		 RETURNING users_id",
	)
	.bind(uuid)
	.bind(daily_quota)
	.bind(monthly_quota)
	.bind(trial_ends_at)
	.fetch_optional(pool)
	.await
}
