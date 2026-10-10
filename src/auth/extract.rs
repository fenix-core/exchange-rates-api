// src/auth/extract.rs
//
// Axum extractors (spec 09 "Extractors y middleware"):
//
//   * [`UserAuth`]   — `Authorization: Bearer <access token>` for `/me/*`.
//                      The user is re-read on every request, so a ban or a
//                      deletion applies at once, not at token expiry.
//   * [`AuthApiKey`] — `X-Api-Key: xrk_…` for programmatic `/v1/*` use.
//                      Key + owner state are cached for [`API_KEY_CACHE_TTL`]
//                      under `auth:key:{prefix}`; revocation evicts it.
//
// Both answer 401 (problem+json, `WWW-Authenticate: Bearer`) on missing or
// invalid credentials; a known account that may not sign in gets 403.

use std::time::Duration;

use axum::extract::FromRequestParts;
use axum::http::header::AUTHORIZATION;
use axum::http::request::Parts;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use sqlx::PgPool;
use tracing::warn;
use uuid::Uuid;

use super::{api_key, jwt, tokens, AuthConfig};
use crate::app_state::AppState;
use crate::cache::Cache;
use crate::error::AppError;
use crate::repository::{api_keys_repo, users_repo};

pub const API_KEY_HEADER: &str = "x-api-key";
pub const API_KEY_CACHE_TTL: Duration = Duration::from_secs(60);

/// The signed-in user behind a valid access token.
#[derive(Debug, Clone)]
pub struct UserAuth {
	pub users_id: i64,
	pub uuid:     Uuid,
	pub role:     String,
	pub user:     users_repo::UserRow,
}

impl FromRequestParts<AppState> for UserAuth {
	type Rejection = AppError;

	async fn from_request_parts(parts: &mut Parts, state: &AppState) -> Result<Self, Self::Rejection> {
		let (config, pool) = auth_dependencies(state)?;
		let token = bearer_token(parts).ok_or(AppError::Unauthorized)?;
		let claims = jwt::decode_access(token, &config.jwt_secret)?;
		let user = users_repo::find_by_uuid(pool, claims.sub).await?.ok_or(AppError::Unauthorized)?;
		if !user.can_sign_in() {
			return Err(AppError::Forbidden(format!("account is {}", user.status)));
		}
		Ok(UserAuth { users_id: user.users_id, uuid: user.uuid, role: user.role.clone(), user })
	}
}

/// What a valid API key grants (spec 09 `ApiKeyContext`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ApiKeyContext {
	pub api_keys_id:       i64,
	pub users_id:          i64,
	pub prefix:            String,
	pub scopes:            Vec<String>,
	pub allowed_providers: Option<Vec<String>>,
	pub allowed_countries: Option<Vec<String>>,
	pub expires_at:        Option<DateTime<Utc>>,
	/// Limits resolved at lookup (see `auth::quota`). `None` = unlimited.
	pub user_daily_quota:   Option<i64>,
	pub user_monthly_quota: Option<i64>,
	pub trial_ends_at:      Option<DateTime<Utc>>,
	pub key_daily_quota:    Option<i64>,
	pub key_monthly_quota:  Option<i64>,
	key_hash:               String,
}

impl ApiKeyContext {
	/// `Forbidden` when the key is restricted to other countries.
	pub fn ensure_country_allowed(&self, country: &str) -> Result<(), AppError> {
		match &self.allowed_countries {
			Some(allowed) if !allowed.iter().any(|code| code.eq_ignore_ascii_case(country)) => {
				Err(AppError::Forbidden(format!("API key not allowed for country `{}`", country.to_uppercase())))
			}
			_ => Ok(()),
		}
	}

	/// `Forbidden` when the key is restricted to other providers (codes
	/// like `ve_bcv`).
	pub fn ensure_provider_allowed(&self, provider_code: &str) -> Result<(), AppError> {
		match &self.allowed_providers {
			Some(allowed) if !allowed.iter().any(|code| code.eq_ignore_ascii_case(provider_code)) => {
				Err(AppError::Forbidden(format!("API key not allowed for provider `{provider_code}`")))
			}
			_ => Ok(()),
		}
	}
}

/// A request authenticated with a valid `X-Api-Key`.
#[derive(Debug, Clone)]
pub struct AuthApiKey(pub ApiKeyContext);

impl FromRequestParts<AppState> for AuthApiKey {
	type Rejection = AppError;

	async fn from_request_parts(parts: &mut Parts, state: &AppState) -> Result<Self, Self::Rejection> {
		let header = parts
			.headers
			.get(API_KEY_HEADER)
			.and_then(|value| value.to_str().ok())
			.ok_or(AppError::Unauthorized)?;
		authenticate_api_key(state, header).await.map(AuthApiKey)
	}
}

/// Validate a raw `X-Api-Key` value: format, cache → DB lookup, constant-
/// time secret check, expiry. Any failure is a plain 401 (no hint whether
/// the prefix exists).
pub async fn authenticate_api_key(state: &AppState, raw_key: &str) -> Result<ApiKeyContext, AppError> {
	let pool = state.pool.as_ref().ok_or(AppError::Unauthorized)?;
	let (prefix, secret) = api_key::parse(raw_key).ok_or(AppError::Unauthorized)?;
	let secret_hash = tokens::sha256_hex(secret);

	let context = match cached_context(&state.cache, prefix).await {
		Some(context) => context,
		None => {
			let row = api_keys_repo::find_for_auth(pool, prefix).await?.ok_or(AppError::Unauthorized)?;
			if !row.usable {
				return Err(AppError::Unauthorized);
			}
			let context = ApiKeyContext {
				api_keys_id:       row.api_keys_id,
				users_id:          row.users_id,
				prefix:            prefix.to_string(),
				scopes:            row.scopes,
				allowed_providers: row.allowed_providers,
				allowed_countries: row.allowed_countries,
				expires_at:        row.expires_at,
				user_daily_quota:   row.user_daily_quota.map(i64::from),
				user_monthly_quota: row.user_monthly_quota.map(i64::from),
				trial_ends_at:      row.trial_ends_at,
				key_daily_quota:    row.key_daily_quota.map(i64::from),
				key_monthly_quota:  row.key_monthly_quota.map(i64::from),
				key_hash:           row.key_hash,
			};
			cache_context(&state.cache, &context).await;
			context
		}
	};

	if !tokens::digest_matches(&context.key_hash, &secret_hash) {
		return Err(AppError::Unauthorized);
	}
	if context.expires_at.is_some_and(|expires_at| expires_at <= Utc::now()) {
		return Err(AppError::Unauthorized);
	}
	Ok(context)
}

/// Drop a key from the auth cache (revocation, owner banned).
pub async fn evict_api_key(cache: &Cache, prefix: &str) {
	if let Err(error) = cache.del(&cache_key(prefix)).await {
		warn!(prefix, %error, "Could not evict API key from cache — it expires within the TTL.");
	}
}

fn cache_key(prefix: &str) -> String {
	format!("auth:key:{prefix}")
}

async fn cached_context(cache: &Cache, prefix: &str) -> Option<ApiKeyContext> {
	let raw = cache.get(&cache_key(prefix)).await.ok()??;
	serde_json::from_str(&raw).ok()
}

async fn cache_context(cache: &Cache, context: &ApiKeyContext) {
	let Ok(serialized) = serde_json::to_string(context) else {
		return;
	};
	if let Err(error) = cache.set_ex(&cache_key(&context.prefix), &serialized, API_KEY_CACHE_TTL).await {
		warn!(%error, "Could not cache API key context.");
	}
}

pub(crate) fn auth_dependencies(state: &AppState) -> Result<(&AuthConfig, &PgPool), AppError> {
	match (state.auth.as_ref(), state.pool.as_ref()) {
		(Some(config), Some(pool)) => Ok((config, pool)),
		_ => Err(AppError::Unauthorized),
	}
}

fn bearer_token(parts: &Parts) -> Option<&str> {
	let value = parts.headers.get(AUTHORIZATION)?.to_str().ok()?;
	let (scheme, token) = value.split_once(' ')?;
	scheme.eq_ignore_ascii_case("bearer").then(|| token.trim()).filter(|token| !token.is_empty())
}
