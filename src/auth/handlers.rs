// src/auth/handlers.rs
//
// Account endpoints (spec 04 "Auth y cuenta", spec 09):
//
//   POST   /auth/register   {email, password, locale?}  → 201 user + tokens
//   POST   /auth/login      {email, password}           → 200 tokens
//   POST   /auth/refresh    {refresh_token}             → 200 rotated tokens
//   POST   /auth/logout     {refresh_token}             → 204 (session revoked)
//   GET    /me                                          → profile
//   PUT    /me/password     {current_password, new_password} → 200 new tokens (other sessions end)
//   GET    /me/usage                                    → plan, limits, today / month usage
//   GET    /me/keys                                     → API keys (no secrets)
//   POST   /me/keys         {name, expires_in_days?, allowed_countries?, allowed_providers?}
//                                                       → 201, full key shown once
//   DELETE /me/keys/{id}                                → 204
//   /me/webhooks…                                       → see `super::webhooks`
//
// Every response is `Cache-Control: no-store`. Login failures are a single
// generic 401 with equal cost for unknown emails (no account enumeration
// through timing); a known account that is suspended/banned gets 403. Too many
// failures on one email answer 429, whether or not it has an account.

use axum::extract::{Path, State};
use axum::http::header::{CACHE_CONTROL, PRAGMA};
use axum::http::{HeaderValue, StatusCode};
use axum::middleware;
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post, put};
use axum::{Extension, Json, Router};
use chrono::{DateTime, Duration as ChronoDuration, Utc};
use serde::{Deserialize, Serialize};
use sqlx::PgPool;
use tracing::{info, warn};
use uuid::Uuid;

use super::extract::{auth_dependencies, evict_api_key, UserAuth};
use super::{api_key, jwt, password, quota, rate_limit, tokens, webhooks, AuthConfig};
use crate::app_state::AppState;
use crate::error::AppError;
use crate::repository::refresh_tokens_repo::{self, Rotation};
use crate::repository::{api_keys_repo, users_repo};

const MAX_EMAIL_LEN: usize = 254;
const MAX_KEY_NAME_LEN: usize = 100;
const MAX_KEY_EXPIRY_DAYS: i64 = 3650;
const SUPPORTED_LOCALES: &[&str] = &["es", "en", "pt"];

/// `/auth/*` and `/me/*`. Mounted only when auth is configured. The
/// credential endpoints are rate limited per IP (brute force), and login per
/// account too.
pub fn router(state: AppState) -> Router<AppState> {
	let credentials = Router::new()
		.route("/auth/register", post(register))
		.route("/auth/login", post(login))
		.route("/auth/refresh", post(refresh))
		.route("/auth/logout", post(logout))
		.route("/me/password", put(change_password))
		.route_layer(middleware::from_fn_with_state(state, rate_limit::limit_auth_endpoints));
	Router::new()
		.merge(credentials)
		.route("/me", get(me))
		.route("/me/usage", get(usage))
		.route("/me/keys", get(list_keys).post(create_key))
		.route("/me/keys/{id}", delete(revoke_key))
		.route("/me/webhooks", get(webhooks::list).post(webhooks::create))
		.route("/me/webhooks/{id}", get(webhooks::get_one).delete(webhooks::delete_one))
		.route("/me/webhooks/{id}/deliveries", get(webhooks::deliveries))
		.route("/me/webhooks/{id}/test", post(webhooks::test))
		.layer(middleware::map_response(no_store))
}

async fn no_store(mut response: Response) -> Response {
	let headers = response.headers_mut();
	headers.insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
	headers.insert(PRAGMA, HeaderValue::from_static("no-cache"));
	response
}



// =====================================================================
// DTOs
// =====================================================================

#[derive(Debug, Deserialize)]
pub struct RegisterRequest {
	email:    String,
	password: String,
	#[serde(default)]
	locale:   Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct LoginRequest {
	email:    String,
	password: String,
}

#[derive(Debug, Deserialize)]
pub struct RefreshRequest {
	refresh_token: String,
}

#[derive(Debug, Deserialize)]
pub struct PasswordChange {
	current_password: String,
	new_password:     String,
}

#[derive(Debug, Serialize)]
pub struct UserView {
	id:                Uuid,
	email:             String,
	role:              String,
	locale:            String,
	status:            String,
	email_verified_at: Option<DateTime<Utc>>,
	last_login_at:     Option<DateTime<Utc>>,
	created_at:        DateTime<Utc>,
}

impl From<&users_repo::UserRow> for UserView {
	fn from(user: &users_repo::UserRow) -> Self {
		Self {
			id:                user.uuid,
			email:             user.email.clone(),
			role:              user.role.clone(),
			locale:            user.locale.clone(),
			status:            user.status.clone(),
			email_verified_at: user.email_verified_at,
			last_login_at:     user.last_login_at,
			created_at:        user.created_at,
		}
	}
}

#[derive(Debug, Serialize)]
pub struct TokenPair {
	token_type:    &'static str,
	access_token:  String,
	expires_in:    u64,
	refresh_token: String,
}

#[derive(Debug, Serialize)]
struct RegisterResponse {
	user:   UserView,
	tokens: TokenPair,
}

#[derive(Debug, Deserialize)]
pub struct CreateKeyRequest {
	name:              String,
	#[serde(default)]
	expires_in_days:   Option<i64>,
	#[serde(default)]
	allowed_countries: Option<Vec<String>>,
	#[serde(default)]
	allowed_providers: Option<Vec<String>>,
}

#[derive(Debug, Serialize)]
struct CreatedKey {
	/// The full key — shown only in this response.
	key:     String,
	#[serde(flatten)]
	details: api_keys_repo::ApiKeyRow,
}



// =====================================================================
// /auth
// =====================================================================

async fn register(State(state): State<AppState>, Json(request): Json<RegisterRequest>) -> Result<Response, AppError> {
	let (config, pool) = auth_dependencies(&state)?;
	let user = create_account(pool, request).await?;
	info!(target: "auth", user = %user.uuid, "user registered");

	let tokens = issue_tokens(config, pool, &user, Uuid::new_v4()).await?;
	Ok((StatusCode::CREATED, Json(RegisterResponse { user: UserView::from(&user), tokens })).into_response())
}

/// Validate and store a new account, with the same rules whether its owner
/// registers or staff creates it.
pub(crate) async fn create_account(pool: &PgPool, request: RegisterRequest) -> Result<users_repo::UserRow, AppError> {
	let email = normalize_email(&request.email)?;
	password::validate(&request.password)?;
	let locale = match request.locale.as_deref().map(str::trim).map(str::to_ascii_lowercase) {
		None => "es".to_string(),
		Some(locale) if SUPPORTED_LOCALES.contains(&locale.as_str()) => locale,
		Some(other) => {
			return Err(AppError::bad_request("invalid-locale", format!("unsupported locale `{other}`; use {SUPPORTED_LOCALES:?}")))
		}
	};

	let password_hash = password::hash_async(request.password).await?;
	users_repo::create(pool, &email, &password_hash, &locale)
		.await?
		.ok_or_else(|| AppError::Conflict("email already registered".to_string()))
}

async fn login(
	State(state): State<AppState>,
	Extension(rate_limit::ClientIp(ip)): Extension<rate_limit::ClientIp>,
	Json(request): Json<LoginRequest>,
) -> Result<Json<TokenPair>, AppError> {
	let (config, pool) = auth_dependencies(&state)?;
	// Malformed emails cannot match an account, but still pay the hash cost.
	let (user, attempt) = match normalize_email(&request.email) {
		Ok(email) => {
			let user = users_repo::find_by_email(pool, &email).await?;
			let account = login_account(user.as_ref(), &email);
			let limit = state.rate_limits.login_per_account;
			let attempt = rate_limit::count_login(&state.cache, &account, ip, limit, Utc::now().timestamp()).await?;
			(user, attempt)
		}
		Err(_) => (None, None),
	};
	let verified = password::verify_async(request.password, user.as_ref().map(|user| user.password_hash.clone())).await?;
	let user = match user {
		Some(user) if verified => user,
		_ => {
			info!(target: "auth", "login failed");
			return Err(AppError::Unauthorized);
		}
	};
	if !user.can_sign_in() {
		return Err(AppError::Forbidden(format!("account is {}", user.status)));
	}

	if let Some(attempt) = attempt {
		attempt.succeeded(&state.cache).await;
	}
	users_repo::touch_last_login(pool, user.users_id).await?;
	info!(target: "auth", user = %user.uuid, method = "password", "auth ok");
	issue_tokens(config, pool, &user, Uuid::new_v4()).await.map(Json)
}

/// Identifies an account in the login counters. By id when it exists, so every
/// spelling the case-insensitive email column accepts shares one counter;
/// otherwise by a hash, which keeps the email out of the cache.
fn login_account(user: Option<&users_repo::UserRow>, email: &str) -> String {
	match user {
		Some(user) => format!("u{}", user.users_id),
		None => format!("e{}", tokens::sha256_hex(&email.to_lowercase())),
	}
}

async fn refresh(State(state): State<AppState>, Json(request): Json<RefreshRequest>) -> Result<Json<TokenPair>, AppError> {
	let (config, pool) = auth_dependencies(&state)?;
	let presented = tokens::sha256_hex(request.refresh_token.trim());
	let successor = tokens::new_refresh_token();
	let users_id = match refresh_tokens_repo::rotate(pool, &presented, &tokens::sha256_hex(&successor), config.refresh_ttl).await? {
		Rotation::Rotated { users_id } => users_id,
		Rotation::Invalid => return Err(AppError::Unauthorized),
		Rotation::ReuseDetected { users_id } => {
			warn!(target: "auth", users_id, "refresh token reuse detected — session family revoked");
			return Err(AppError::Unauthorized);
		}
	};

	let user = users_repo::find_by_id(pool, users_id).await?.ok_or(AppError::Unauthorized)?;
	if !user.can_sign_in() {
		refresh_tokens_repo::revoke_all_for_user(pool, users_id).await?;
		return Err(AppError::Forbidden(format!("account is {}", user.status)));
	}
	Ok(Json(TokenPair {
		token_type:    "Bearer",
		access_token:  jwt::issue_access(user.uuid, &user.role, &config.jwt_secret, config.access_ttl)?,
		expires_in:    config.access_ttl.as_secs(),
		refresh_token: successor,
	}))
}

/// Idempotent: unknown tokens also answer 204 (nothing to reveal).
async fn logout(State(state): State<AppState>, Json(request): Json<RefreshRequest>) -> Result<StatusCode, AppError> {
	let (_, pool) = auth_dependencies(&state)?;
	refresh_tokens_repo::revoke_family_of(pool, &tokens::sha256_hex(request.refresh_token.trim())).await?;
	Ok(StatusCode::NO_CONTENT)
}



// =====================================================================
// /me
// =====================================================================

async fn me(auth: UserAuth) -> Json<UserView> {
	Json(UserView::from(&auth.user))
}

/// Ends every session, in case someone else had the old password, and starts a
/// new one for the caller. Access tokens already issued last until they expire.
/// A wrong current password is a 400: the caller's token is still valid.
async fn change_password(
	State(state): State<AppState>,
	auth: UserAuth,
	Json(request): Json<PasswordChange>,
) -> Result<Json<TokenPair>, AppError> {
	let (config, pool) = auth_dependencies(&state)?;
	password::validate(&request.new_password)?;
	let wrong = || AppError::bad_request("invalid-current-password", "the current password is not correct");
	if !password::verify_async(request.current_password, Some(auth.user.password_hash.clone())).await? {
		info!(target: "auth", user = %auth.uuid, "password change rejected");
		return Err(wrong());
	}
	let new_hash = password::hash_async(request.new_password).await?;
	if !users_repo::change_password(pool, auth.users_id, &auth.user.password_hash, &new_hash).await? {
		return Err(wrong());
	}
	info!(target: "audit", user = %auth.uuid, "password changed");
	issue_tokens(config, pool, &auth.user, Uuid::new_v4()).await.map(Json)
}

#[derive(Debug, Serialize)]
struct PeriodUsage {
	used:  i64,
	limit: Option<i64>,
}

#[derive(Debug, Serialize)]
struct UsageResponse {
	plan:          Option<String>,
	plan_name:     Option<String>,
	trial_ends_at: Option<DateTime<Utc>>,
	in_trial:      bool,
	/// Across all the user's keys, counting every attempt (rejected ones
	/// too); `limit = null` → unlimited (or trial).
	today:         PeriodUsage,
	month:         PeriodUsage,
	/// Per key, served requests from `usage_counters` (may lag up to the
	/// flush interval).
	keys:          Vec<api_keys_repo::KeyUsageRow>,
}

async fn usage(State(state): State<AppState>, auth: UserAuth) -> Result<Json<UsageResponse>, AppError> {
	let (_, pool) = auth_dependencies(&state)?;
	let now = Utc::now();
	let limits = users_repo::limits_for_user(pool, auth.users_id).await?.ok_or(AppError::Unauthorized)?;
	let in_trial = limits.trial_ends_at.is_some_and(|ends_at| ends_at > now);
	let effective = |limit: Option<i32>| if in_trial { None } else { limit.map(i64::from) };
	let (day, month) = (quota::day_period(now), quota::month_period(now));
	let today = PeriodUsage {
		used:  quota::peek(&state.cache, &quota::user_counter_key(auth.users_id, day)).await,
		limit: effective(limits.daily_quota),
	};
	let month_usage = PeriodUsage {
		used:  quota::peek(&state.cache, &quota::user_counter_key(auth.users_id, month)).await,
		limit: effective(limits.monthly_quota),
	};
	let keys = api_keys_repo::usage_for_user(pool, auth.users_id, &[day.to_string(), month.to_string()]).await?;
	Ok(Json(UsageResponse {
		plan: limits.plan_code,
		plan_name: limits.plan_name,
		trial_ends_at: limits.trial_ends_at,
		in_trial,
		today,
		month: month_usage,
		keys,
	}))
}

async fn list_keys(State(state): State<AppState>, auth: UserAuth) -> Result<Json<Vec<api_keys_repo::ApiKeyRow>>, AppError> {
	let (_, pool) = auth_dependencies(&state)?;
	Ok(Json(api_keys_repo::list_for_user(pool, auth.users_id).await?))
}

async fn create_key(
	State(state): State<AppState>,
	auth: UserAuth,
	Json(request): Json<CreateKeyRequest>,
) -> Result<Response, AppError> {
	let (config, pool) = auth_dependencies(&state)?;
	let name = request.name.trim();
	if name.is_empty() || name.chars().count() > MAX_KEY_NAME_LEN {
		return Err(AppError::bad_request("invalid-key", format!("`name` must be 1-{MAX_KEY_NAME_LEN} characters")));
	}
	let expires_at = match request.expires_in_days {
		None => None,
		Some(days) if (1..=MAX_KEY_EXPIRY_DAYS).contains(&days) => Some(Utc::now() + ChronoDuration::days(days)),
		Some(_) => {
			return Err(AppError::bad_request(
				"invalid-key",
				format!("`expires_in_days` must be 1-{MAX_KEY_EXPIRY_DAYS}"),
			))
		}
	};
	let allowed_countries = normalize_codes(request.allowed_countries, "allowed_countries", str::to_ascii_uppercase)?;
	let allowed_providers = normalize_codes(request.allowed_providers, "allowed_providers", str::to_ascii_lowercase)?;

	if api_keys_repo::count_active_for_user(pool, auth.users_id).await? >= config.max_keys_per_user {
		return Err(AppError::Conflict(format!(
			"active API key limit reached ({}); revoke one first",
			config.max_keys_per_user
		)));
	}

	let generated = api_key::generate(config.api_key_env);
	let details = api_keys_repo::create(pool, api_keys_repo::NewApiKey {
		users_id: auth.users_id,
		prefix: &generated.prefix,
		key_hash: &generated.secret_hash,
		name,
		allowed_providers: allowed_providers.as_deref(),
		allowed_countries: allowed_countries.as_deref(),
		expires_at,
	})
	.await?;
	info!(target: "auth", user = %auth.uuid, prefix = details.prefix, "API key created");
	Ok((StatusCode::CREATED, Json(CreatedKey { key: generated.full, details })).into_response())
}

async fn revoke_key(State(state): State<AppState>, auth: UserAuth, Path(id): Path<Uuid>) -> Result<StatusCode, AppError> {
	let (_, pool) = auth_dependencies(&state)?;
	let prefix = api_keys_repo::revoke_for_user(pool, auth.users_id, id)
		.await?
		.ok_or_else(|| AppError::NotFound(format!("API key `{id}` not found")))?;
	evict_api_key(&state.cache, &prefix).await;
	info!(target: "auth", user = %auth.uuid, prefix, "API key revoked");
	Ok(StatusCode::NO_CONTENT)
}



// =====================================================================
// Helpers
// =====================================================================

async fn issue_tokens(
	config:      &AuthConfig,
	pool:        &sqlx::PgPool,
	user:        &users_repo::UserRow,
	family_uuid: Uuid,
) -> Result<TokenPair, AppError> {
	let refresh_token = tokens::new_refresh_token();
	refresh_tokens_repo::insert(pool, user.users_id, family_uuid, &tokens::sha256_hex(&refresh_token), config.refresh_ttl).await?;
	Ok(TokenPair {
		token_type: "Bearer",
		access_token: jwt::issue_access(user.uuid, &user.role, &config.jwt_secret, config.access_ttl)?,
		expires_in: config.access_ttl.as_secs(),
		refresh_token,
	})
}

/// Trimmed email with a minimal shape check (one `@`, a dotted domain, no
/// whitespace). Real ownership is proven by verification, not by regex.
fn normalize_email(raw: &str) -> Result<String, AppError> {
	let email = raw.trim();
	let invalid = || AppError::bad_request("invalid-email", "invalid email address");
	if email.is_empty() || email.len() > MAX_EMAIL_LEN || email.chars().any(char::is_whitespace) {
		return Err(invalid());
	}
	let (local, domain) = email.split_once('@').ok_or_else(invalid)?;
	let domain_ok = !domain.contains('@')
		&& domain.contains('.')
		&& !domain.starts_with('.')
		&& !domain.ends_with('.')
		&& !domain.contains("..");
	if local.is_empty() || !domain_ok {
		return Err(invalid());
	}
	Ok(email.to_string())
}

/// Optional list of short codes (`VE`, `ve_bcv`): trimmed, case-folded,
/// deduplicated; empty list → 400 (use `null` for "no restriction").
fn normalize_codes(
	codes: Option<Vec<String>>,
	field: &str,
	fold:  fn(&str) -> String,
) -> Result<Option<Vec<String>>, AppError> {
	let Some(codes) = codes else {
		return Ok(None);
	};
	let mut normalized: Vec<String> = Vec::new();
	for code in codes {
		let code = fold(code.trim());
		if code.is_empty() || code.len() > 32 || !code.bytes().all(|byte| byte.is_ascii_alphanumeric() || byte == b'_') {
			return Err(AppError::bad_request("invalid-key", format!("invalid code `{code}` in `{field}`")));
		}
		if !normalized.contains(&code) {
			normalized.push(code);
		}
	}
	if normalized.is_empty() {
		return Err(AppError::bad_request("invalid-key", format!("`{field}` must not be empty; omit it for no restriction")));
	}
	Ok(Some(normalized))
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn email_shape_check() {
		assert_eq!(normalize_email("  Ana@Example.com ").unwrap(), "Ana@Example.com");
		for bad in ["", "no-at", "a@b", "a@@b.com", "a b@c.com", "@b.com", "a@.com", "a@b..com", "a@b.com."] {
			assert!(normalize_email(bad).is_err(), "{bad}");
		}
	}

	#[test]
	fn codes_are_folded_and_deduplicated() {
		let codes = normalize_codes(Some(vec![" ve".into(), "VE".into(), "ar".into()]), "c", str::to_ascii_uppercase);
		assert_eq!(codes.unwrap(), Some(vec!["VE".to_string(), "AR".to_string()]));
		assert!(normalize_codes(Some(vec![]), "c", str::to_ascii_uppercase).is_err());
		assert!(normalize_codes(Some(vec!["v e".into()]), "c", str::to_ascii_uppercase).is_err());
		assert_eq!(normalize_codes(None, "c", str::to_ascii_uppercase).unwrap(), None);
	}
}
