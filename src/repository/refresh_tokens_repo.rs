// src/repository/refresh_tokens_repo.rs
//
// Refresh tokens with one-time rotation and reuse detection (spec 09
// "Flujo"). Every login starts a family; each refresh marks the presented
// token `rotated` and issues its successor in the same family. A `rotated`
// token presented again can only be a stolen copy, so the whole family is
// revoked and both the thief and the victim must log in again.

use std::time::Duration;

use chrono::{DateTime, Utc};
use sqlx::{FromRow, PgExecutor, PgPool};
use uuid::Uuid;

#[derive(Debug, Clone, FromRow)]
struct TokenRow {
	refresh_tokens_id: i64,
	users_id:          i64,
	family_uuid:       Uuid,
	expires_at:        DateTime<Utc>,
	status:            String,
}

/// Outcome of presenting a refresh token.
#[derive(Debug, PartialEq, Eq)]
pub enum Rotation {
	/// Valid: the successor was stored; the caller hands it out.
	Rotated { users_id: i64 },
	/// Unknown, expired or revoked token.
	Invalid,
	/// An already-rotated token was replayed — the family is now revoked.
	ReuseDetected { users_id: i64 },
}

/// Store a new token (hash) in `family_uuid`, returning its id.
pub async fn insert<'e>(
	executor:    impl PgExecutor<'e>,
	users_id:    i64,
	family_uuid: Uuid,
	token_hash:  &str,
	ttl:         Duration,
) -> Result<i64, sqlx::Error> {
	sqlx::query_scalar(
		"INSERT INTO refresh_tokens (users_id, family_uuid, token_hash, expires_at)
		 VALUES ($1, $2, $3, now() + make_interval(secs => $4))
		 RETURNING refresh_tokens_id",
	)
	.bind(users_id)
	.bind(family_uuid)
	.bind(token_hash)
	.bind(ttl.as_secs_f64())
	.fetch_one(executor)
	.await
}

/// Validate `presented_hash` and, if valid, replace it by `successor_hash`
/// atomically (row lock on the presented token).
pub async fn rotate(
	pool:           &PgPool,
	presented_hash: &str,
	successor_hash: &str,
	ttl:            Duration,
) -> Result<Rotation, sqlx::Error> {
	let mut transaction = pool.begin().await?;
	let current = sqlx::query_as::<_, TokenRow>(
		"SELECT refresh_tokens_id, users_id, family_uuid, expires_at, status::TEXT AS status
		 FROM refresh_tokens
		 WHERE token_hash = $1
		 FOR UPDATE",
	)
	.bind(presented_hash)
	.fetch_optional(&mut *transaction)
	.await?;

	let Some(current) = current else {
		return Ok(Rotation::Invalid);
	};
	match current.status.as_str() {
		"rotated" => {
			revoke_family(&mut *transaction, current.family_uuid).await?;
			transaction.commit().await?;
			return Ok(Rotation::ReuseDetected { users_id: current.users_id });
		}
		"active" if current.expires_at > Utc::now() => {}
		_ => return Ok(Rotation::Invalid),
	}

	let successor_id = insert(&mut *transaction, current.users_id, current.family_uuid, successor_hash, ttl).await?;
	sqlx::query(
		"UPDATE refresh_tokens SET status = 'rotated', replaced_by_id = $2
		 WHERE refresh_tokens_id = $1",
	)
	.bind(current.refresh_tokens_id)
	.bind(successor_id)
	.execute(&mut *transaction)
	.await?;
	transaction.commit().await?;
	Ok(Rotation::Rotated { users_id: current.users_id })
}

/// Logout: revoke the family of `token_hash`. `false` when unknown.
pub async fn revoke_family_of(pool: &PgPool, token_hash: &str) -> Result<bool, sqlx::Error> {
	let family: Option<Uuid> = sqlx::query_scalar("SELECT family_uuid FROM refresh_tokens WHERE token_hash = $1")
		.bind(token_hash)
		.fetch_optional(pool)
		.await?;
	match family {
		Some(family_uuid) => {
			revoke_family(pool, family_uuid).await?;
			Ok(true)
		}
		None => Ok(false),
	}
}

/// Revoke every live token of a user (password change, ban).
pub async fn revoke_all_for_user<'e>(executor: impl PgExecutor<'e>, users_id: i64) -> Result<u64, sqlx::Error> {
	let result = sqlx::query(
		"UPDATE refresh_tokens SET status = 'revoked', revoked_at = now(), is_active = false
		 WHERE users_id = $1 AND status <> 'revoked'",
	)
	.bind(users_id)
	.execute(executor)
	.await?;
	Ok(result.rows_affected())
}

async fn revoke_family<'e>(executor: impl PgExecutor<'e>, family_uuid: Uuid) -> Result<(), sqlx::Error> {
	sqlx::query(
		"UPDATE refresh_tokens SET status = 'revoked', revoked_at = now(), is_active = false
		 WHERE family_uuid = $1 AND status <> 'revoked'",
	)
	.bind(family_uuid)
	.execute(executor)
	.await?;
	Ok(())
}
