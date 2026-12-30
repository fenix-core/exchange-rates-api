// src/auth/integration_tests.rs
//
// Account flows through the real router against an ephemeral database
// (`#[sqlx::test]`): register → login → refresh rotation (+ reuse
// detection) → logout, `/me`, API key lifecycle and status checks.

use axum::body::Body;
use axum::http::{Request, StatusCode};
use serde_json::{json, Value as JsonValue};
use sqlx::PgPool;

use super::extract::authenticate_api_key;
use super::AuthConfig;
use crate::app_state::AppState;
use crate::error::AppError;
use crate::test_support::*;

const PASSWORD: &str = "correct horse battery";

fn auth_state(pool: PgPool) -> AppState {
	state_with(pool, vec![]).with_auth(Some(AuthConfig::for_tests()))
}

fn post(uri: &str, body: JsonValue, bearer: Option<&str>) -> Request<Body> {
	let mut builder = Request::builder().method("POST").uri(uri).header("content-type", "application/json");
	if let Some(token) = bearer {
		builder = builder.header("authorization", format!("Bearer {token}"));
	}
	builder.body(Body::from(body.to_string())).unwrap()
}

fn get(uri: &str, bearer: &str) -> Request<Body> {
	Request::builder().uri(uri).header("authorization", format!("Bearer {bearer}")).body(Body::empty()).unwrap()
}

/// Register `email` and return the response body (user + tokens).
async fn register(state: &AppState, email: &str) -> JsonValue {
	let (status, _, body) = send(state.clone(), post("/auth/register", json!({"email": email, "password": PASSWORD}), None)).await;
	assert_eq!(status, StatusCode::CREATED, "{body}");
	body
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires Postgres (DATABASE_URL)"]
async fn register_login_and_me(pool: PgPool) {
	let state = auth_state(pool);
	let registered = register(&state, "Ana@Example.com").await;
	assert_eq!(registered["user"]["email"], "Ana@Example.com");
	assert_eq!(registered["user"]["role"], "user");
	assert_eq!(registered["tokens"]["token_type"], "Bearer");

	// Email is case-insensitive (CITEXT): same address → 409.
	let (status, headers, _) =
		send(state.clone(), post("/auth/register", json!({"email": "ana@example.com", "password": PASSWORD}), None)).await;
	assert_eq!(status, StatusCode::CONFLICT);
	assert_eq!(headers["cache-control"], "no-store");

	let (status, _, _) = send(state.clone(), post("/auth/register", json!({"email": "x@y.com", "password": "short"}), None)).await;
	assert_eq!(status, StatusCode::BAD_REQUEST);

	let (status, _, wrong) = send(state.clone(), post("/auth/login", json!({"email": "ana@example.com", "password": "nope nope nope"}), None)).await;
	assert_eq!(status, StatusCode::UNAUTHORIZED, "{wrong}");
	let (status, _, unknown) = send(state.clone(), post("/auth/login", json!({"email": "ghost@example.com", "password": PASSWORD}), None)).await;
	assert_eq!(status, StatusCode::UNAUTHORIZED);
	assert_eq!(wrong["detail"], unknown["detail"], "no account enumeration");

	let (status, _, tokens) = send(state.clone(), post("/auth/login", json!({"email": "ANA@example.com", "password": PASSWORD}), None)).await;
	assert_eq!(status, StatusCode::OK, "{tokens}");
	let access = tokens["access_token"].as_str().unwrap();

	let (status, _, me) = send(state.clone(), get("/me", access)).await;
	assert_eq!(status, StatusCode::OK, "{me}");
	assert_eq!(me["email"], "Ana@Example.com");
	assert!(me["last_login_at"].is_string());
	assert!(me.get("password_hash").is_none());

	let (status, _, _) = send(state.clone(), get("/me", "not-a-jwt")).await;
	assert_eq!(status, StatusCode::UNAUTHORIZED);
	let (status, _, _) = send(state, Request::builder().uri("/me").body(Body::empty()).unwrap()).await;
	assert_eq!(status, StatusCode::UNAUTHORIZED);
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires Postgres (DATABASE_URL)"]
async fn refresh_rotates_and_reuse_revokes_the_family(pool: PgPool) {
	let state = auth_state(pool);
	let registered = register(&state, "bob@example.com").await;
	let first = registered["tokens"]["refresh_token"].as_str().unwrap().to_string();

	let (status, _, rotated) = send(state.clone(), post("/auth/refresh", json!({"refresh_token": first}), None)).await;
	assert_eq!(status, StatusCode::OK, "{rotated}");
	let second = rotated["refresh_token"].as_str().unwrap().to_string();
	assert_ne!(first, second);

	// Replaying the rotated token: rejected, and the live successor dies too.
	let (status, _, _) = send(state.clone(), post("/auth/refresh", json!({"refresh_token": first}), None)).await;
	assert_eq!(status, StatusCode::UNAUTHORIZED);
	let (status, _, _) = send(state.clone(), post("/auth/refresh", json!({"refresh_token": second}), None)).await;
	assert_eq!(status, StatusCode::UNAUTHORIZED, "family revoked after reuse");

	// Logout ends a fresh session.
	let (_, _, login) = send(state.clone(), post("/auth/login", json!({"email": "bob@example.com", "password": PASSWORD}), None)).await;
	let refresh = login["refresh_token"].as_str().unwrap().to_string();
	let (status, _, _) = send(state.clone(), post("/auth/logout", json!({"refresh_token": refresh}), None)).await;
	assert_eq!(status, StatusCode::NO_CONTENT);
	let (status, _, _) = send(state.clone(), post("/auth/refresh", json!({"refresh_token": refresh}), None)).await;
	assert_eq!(status, StatusCode::UNAUTHORIZED);
	let (status, _, _) = send(state, post("/auth/logout", json!({"refresh_token": "unknown"}), None)).await;
	assert_eq!(status, StatusCode::NO_CONTENT, "idempotent");
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires Postgres (DATABASE_URL)"]
async fn changing_the_password_ends_the_other_sessions(pool: PgPool) {
	const NEW_PASSWORD: &str = "a different battery";
	let state = auth_state(pool);
	let (_, token, refresh) = account(&state, "ana@example.com").await;
	let change = |bearer: &str, current: &str, new: &str| {
		let mut request = post("/me/password", json!({"current_password": current, "new_password": new}), Some(bearer));
		*request.method_mut() = axum::http::Method::PUT;
		send(state.clone(), request)
	};
	let login = |password: &str| send(state.clone(), post("/auth/login", json!({"email": "ana@example.com", "password": password}), None));
	let renew = |token: &str| send(state.clone(), post("/auth/refresh", json!({"refresh_token": token}), None));

	assert_eq!(change("wrong", PASSWORD, NEW_PASSWORD).await.0, StatusCode::UNAUTHORIZED);
	let (status, _, body) = change(&token, "not the password", NEW_PASSWORD).await;
	assert_eq!(status, StatusCode::BAD_REQUEST);
	assert!(body["type"].as_str().unwrap().ends_with("invalid-current-password"), "{body}");
	assert_eq!(change(&token, PASSWORD, "short").await.0, StatusCode::BAD_REQUEST);
	assert_eq!(login(PASSWORD).await.0, StatusCode::OK, "nothing changed yet");

	let (status, headers, tokens) = change(&token, PASSWORD, NEW_PASSWORD).await;
	assert_eq!(status, StatusCode::OK, "{tokens}");
	assert_eq!(headers["cache-control"], "no-store");
	assert_eq!(login(PASSWORD).await.0, StatusCode::UNAUTHORIZED);
	assert_eq!(login(NEW_PASSWORD).await.0, StatusCode::OK);
	assert_eq!(renew(&refresh).await.0, StatusCode::UNAUTHORIZED, "previous sessions ended");
	assert_eq!(renew(tokens["refresh_token"].as_str().unwrap()).await.0, StatusCode::OK, "the caller stays signed in");
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires Postgres (DATABASE_URL)"]
async fn api_keys_are_shown_once_validated_and_revocable(pool: PgPool) {
	let state = auth_state(pool.clone());
	let registered = register(&state, "dev@example.com").await;
	let access = registered["tokens"]["access_token"].as_str().unwrap().to_string();

	let (status, _, created) = send(
		state.clone(),
		post("/me/keys", json!({"name": "ERP", "allowed_countries": ["ve"], "expires_in_days": 30}), Some(&access)),
	)
	.await;
	assert_eq!(status, StatusCode::CREATED, "{created}");
	let key = created["key"].as_str().unwrap().to_string();
	assert!(key.starts_with("xrk_test_"));
	assert_eq!(created["allowed_countries"], json!(["VE"]));

	let (status, _, listed) = send(state.clone(), get("/me/keys", &access)).await;
	assert_eq!(status, StatusCode::OK);
	assert_eq!(listed.as_array().unwrap().len(), 1);
	assert!(listed[0].get("key").is_none() && listed[0].get("key_hash").is_none(), "secret never listed");

	let context = authenticate_api_key(&state, &key).await.unwrap();
	assert!(context.ensure_country_allowed("ve").is_ok());
	assert!(matches!(context.ensure_country_allowed("ar"), Err(AppError::Forbidden(_))));
	let mut forged = key.clone();
	forged.replace_range(key.len() - 4.., "AAAA");
	assert!(authenticate_api_key(&state, &forged).await.is_err(), "wrong secret, cached prefix");

	// Per-user key limit (3 in tests).
	for name in ["b", "c"] {
		let (status, _, _) = send(state.clone(), post("/me/keys", json!({"name": name}), Some(&access))).await;
		assert_eq!(status, StatusCode::CREATED);
	}
	let (status, _, _) = send(state.clone(), post("/me/keys", json!({"name": "d"}), Some(&access))).await;
	assert_eq!(status, StatusCode::CONFLICT);

	let id = created["id"].as_str().unwrap();
	let revoke = Request::builder()
		.method("DELETE")
		.uri(format!("/me/keys/{id}"))
		.header("authorization", format!("Bearer {access}"))
		.body(Body::empty())
		.unwrap();
	let (status, _, _) = send(state.clone(), revoke).await;
	assert_eq!(status, StatusCode::NO_CONTENT);
	assert!(authenticate_api_key(&state, &key).await.is_err(), "revocation evicts the cache");

	// Another user cannot see or revoke it.
	let other = register(&state, "eve@example.com").await;
	let other_access = other["tokens"]["access_token"].as_str().unwrap();
	let (_, _, listed) = send(state.clone(), get("/me/keys", other_access)).await;
	assert_eq!(listed, json!([]));
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires Postgres (DATABASE_URL)"]
async fn suspended_accounts_lose_access_immediately(pool: PgPool) {
	let state = auth_state(pool.clone());
	let registered = register(&state, "mal@example.com").await;
	let access = registered["tokens"]["access_token"].as_str().unwrap().to_string();
	let refresh = registered["tokens"]["refresh_token"].as_str().unwrap().to_string();
	let (_, _, created) = send(state.clone(), post("/me/keys", json!({"name": "k"}), Some(&access))).await;
	let key = created["key"].as_str().unwrap().to_string();

	sqlx::query("UPDATE users SET status = 'suspended' WHERE email = 'mal@example.com'").execute(&pool).await.unwrap();
	state.cache.del(&crate::cache::CacheKey::api_key(created["prefix"].as_str().unwrap())).await.unwrap();

	let (status, _, _) = send(state.clone(), get("/me", &access)).await;
	assert_eq!(status, StatusCode::FORBIDDEN, "valid JWT, suspended account");
	let (status, _, _) = send(state.clone(), post("/auth/login", json!({"email": "mal@example.com", "password": PASSWORD}), None)).await;
	assert_eq!(status, StatusCode::FORBIDDEN);
	let (status, _, _) = send(state.clone(), post("/auth/refresh", json!({"refresh_token": refresh}), None)).await;
	assert_eq!(status, StatusCode::FORBIDDEN);
	assert!(authenticate_api_key(&state, &key).await.is_err());
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires Postgres (DATABASE_URL)"]
async fn auth_routes_are_absent_without_configuration(pool: PgPool) {
	let state = state_with(pool, vec![]);
	let (status, _, _) = send(state, post("/auth/register", json!({"email": "a@b.com", "password": PASSWORD}), None)).await;
	assert_eq!(status, StatusCode::NOT_FOUND);
}



// =====================================================================
// Quotas, per-IP limits and usage (Fase 4, second slice)
// =====================================================================

const ADMIN_TOKEN: &str = "admin-token-admin-token-admin-token!";

fn with_key(uri: &str, key: &str) -> Request<Body> {
	Request::builder().uri(uri).header("x-api-key", key).body(Body::empty()).unwrap()
}

fn admin_put(uri: &str, body: JsonValue) -> Request<Body> {
	Request::builder()
		.method("PUT")
		.uri(uri)
		.header("authorization", format!("Bearer {ADMIN_TOKEN}"))
		.header("content-type", "application/json")
		.body(Body::from(body.to_string()))
		.unwrap()
}

/// Register a user, create a key, return (state, access token, user id, key).
async fn user_with_key(pool: PgPool, key_body: JsonValue) -> (AppState, String, String, JsonValue) {
	let state = auth_state(pool).with_admin_token(Some(std::sync::Arc::from(ADMIN_TOKEN)));
	let registered = register(&state, "quota@example.com").await;
	let access = registered["tokens"]["access_token"].as_str().unwrap().to_string();
	let user_id = registered["user"]["id"].as_str().unwrap().to_string();
	let (status, _, created) = send(state.clone(), post("/me/keys", key_body, Some(&access))).await;
	assert_eq!(status, StatusCode::CREATED, "{created}");
	(state, access, user_id, created)
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires Postgres (DATABASE_URL)"]
async fn new_users_get_the_free_plan_with_a_trial(pool: PgPool) {
	let (state, access, _, created) = user_with_key(pool, json!({"name": "k"})).await;
	let key = created["key"].as_str().unwrap();
	for _ in 0..3 {
		let (status, headers, _) = send(state.clone(), with_key("/v1", key)).await;
		assert_eq!(status, StatusCode::OK);
		assert!(headers.get("x-ratelimit-limit").is_none(), "trial: no limit applies");
	}
	let (status, _, usage) = send(state, get("/me/usage", &access)).await;
	assert_eq!(status, StatusCode::OK, "{usage}");
	assert_eq!(usage["plan"], "free");
	assert_eq!(usage["in_trial"], true);
	assert_eq!(usage["today"]["used"], 3);
	assert_eq!(usage["today"]["limit"], JsonValue::Null);
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires Postgres (DATABASE_URL)"]
async fn quotas_reject_with_429_and_usage_is_recorded(pool: PgPool) {
	let (state, access, user_id, created) = user_with_key(pool.clone(), json!({"name": "k"})).await;
	let key = created["key"].as_str().unwrap();

	// Trial over, daily quota of 2 for this user (admin override).
	let (status, _, body) = send(
		state.clone(),
		admin_put(&format!("/admin/users/{user_id}/limits"), json!({"daily_quota": 2, "monthly_quota": 1000})),
	)
	.await;
	assert_eq!(status, StatusCode::OK, "{body}");
	assert_eq!(body["data"]["effective"]["daily_quota"], 2);

	let (status, headers, _) = send(state.clone(), with_key("/v1", key)).await;
	assert_eq!(status, StatusCode::OK);
	assert_eq!(headers["x-ratelimit-limit"], "2");
	assert_eq!(headers["x-ratelimit-remaining"], "1");
	let (status, _, _) = send(state.clone(), with_key("/v1", key)).await;
	assert_eq!(status, StatusCode::OK);
	let (status, headers, problem) = send(state.clone(), with_key("/v1", key)).await;
	assert_eq!(status, StatusCode::TOO_MANY_REQUESTS, "{problem}");
	assert!(headers["retry-after"].to_str().unwrap().parse::<u64>().unwrap() > 0);
	assert_eq!(problem["type"], "https://api.dolaraldia.com/errors/too-many-requests");

	// Anonymous traffic is not affected by the key's quota.
	let (status, _, _) = send(state.clone(), Request::builder().uri("/v1").body(Body::empty()).unwrap()).await;
	assert_eq!(status, StatusCode::OK);

	// Usage history: per key, per day and month bucket, flushed in batch.
	state.usage.flush(&pool).await.unwrap();
	let (_, _, usage) = send(state.clone(), get("/me/usage", &access)).await;
	assert_eq!(usage["in_trial"], false);
	assert_eq!(usage["today"]["used"], 3, "the rejected request counts too");
	assert_eq!(usage["today"]["limit"], 2);
	let keys = usage["keys"].as_array().unwrap();
	assert_eq!(keys.len(), 2, "{usage}");
	assert!(keys.iter().all(|row| row["count"] == 2), "history counts served requests only");
	let (_, _, listed) = send(state, get("/me/keys", &access)).await;
	assert!(listed[0]["last_used_at"].is_string());
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires Postgres (DATABASE_URL)"]
async fn keys_are_checked_against_route_scope_and_their_own_caps(pool: PgPool) {
	let (state, _, user_id, created) = user_with_key(pool, json!({"name": "ve only", "allowed_countries": ["VE"]})).await;
	let key = created["key"].as_str().unwrap();

	let (status, _, _) = send(state.clone(), with_key("/v1/ve/holidays?year=2026", key)).await;
	assert_eq!(status, StatusCode::OK);
	let (status, _, _) = send(state.clone(), with_key("/v1/ar/holidays?year=2026", key)).await;
	assert_eq!(status, StatusCode::FORBIDDEN);
	let (status, _, _) = send(state.clone(), with_key("/v1/ve", "xrk_test_aaaaaaaa_nope")).await;
	assert_eq!(status, StatusCode::UNAUTHORIZED, "malformed key is not silently anonymous");

	// Key cap during the trial: applies even though the user is unlimited.
	let key_id = created["id"].as_str().unwrap();
	let (status, _, _) = send(state.clone(), admin_put(&format!("/admin/api-keys/{key_id}/limits"), json!({"daily_quota": 1}))).await;
	assert_eq!(status, StatusCode::OK);
	let (_, _, account) = send(state.clone(), admin_request("GET", &format!("/admin/users/{user_id}"), ADMIN_TOKEN, None)).await;
	assert_eq!(account["data"]["api_keys"][0]["daily_quota"], 1);
	assert_eq!(account["data"]["api_keys"][0]["monthly_quota"], JsonValue::Null);
	let (status, _, _) = send(state.clone(), with_key("/v1/ve/holidays", key)).await;
	assert_eq!(status, StatusCode::OK);
	let (status, _, _) = send(state, with_key("/v1/ve/holidays", key)).await;
	assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires Postgres (DATABASE_URL)"]
async fn per_ip_limits_for_anonymous_and_credential_routes(pool: PgPool) {
	let limits = super::rate_limit::RateLimitConfig {
		anonymous_per_minute: 2,
		auth_per_minute: 1,
		trusted_proxy_hops: 1,
		..Default::default()
	};
	let state = auth_state(pool).with_rate_limits(limits);
	let anonymous = |ip: &str| Request::builder().uri("/v1").header("x-forwarded-for", ip).body(Body::empty()).unwrap();

	avoid_minute_rollover().await;
	for _ in 0..2 {
		assert_eq!(send(state.clone(), anonymous("203.0.113.1")).await.0, StatusCode::OK);
	}
	let (status, headers, _) = send(state.clone(), anonymous("203.0.113.1")).await;
	assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
	assert!(headers.contains_key("retry-after"));
	assert_eq!(send(state.clone(), anonymous("203.0.113.2")).await.0, StatusCode::OK, "other client");

	let login = |ip: &str| {
		Request::builder()
			.method("POST")
			.uri("/auth/login")
			.header("content-type", "application/json")
			.header("x-forwarded-for", ip)
			.body(Body::from(json!({"email": "a@b.com", "password": PASSWORD}).to_string()))
			.unwrap()
	};
	avoid_minute_rollover().await;
	assert_eq!(send(state.clone(), login("198.51.100.1")).await.0, StatusCode::UNAUTHORIZED);
	assert_eq!(send(state, login("198.51.100.1")).await.0, StatusCode::TOO_MANY_REQUESTS);
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires Postgres (DATABASE_URL)"]
async fn login_is_limited_per_account_across_ips(pool: PgPool) {
	let limits = super::rate_limit::RateLimitConfig { login_per_account: 2, trusted_proxy_hops: 1, ..Default::default() };
	let state = auth_state(pool).with_rate_limits(limits);
	register(&state, "ana@example.com").await;
	let login = |email: &str, password: &str, ip: &str| {
		let mut request = post("/auth/login", json!({"email": email, "password": password}), None);
		request.headers_mut().insert("x-forwarded-for", ip.parse().unwrap());
		send(state.clone(), request)
	};

	// Login windows start on a minute boundary, so this covers them too.
	avoid_minute_rollover().await;
	assert_eq!(login("ana@example.com", PASSWORD, "198.51.100.1").await.0, StatusCode::OK, "makes the IP known");

	// Another IP each time, and another spelling of the same address.
	assert_eq!(login("ana@example.com", "wrong password", "203.0.113.1").await.0, StatusCode::UNAUTHORIZED);
	assert_eq!(login("ANA@example.com", "wrong password", "203.0.113.2").await.0, StatusCode::UNAUTHORIZED);
	let (status, headers, blocked) = login("ana@example.com", PASSWORD, "203.0.113.3").await;
	assert_eq!(status, StatusCode::TOO_MANY_REQUESTS, "even with the right password: {blocked}");
	assert!(headers.contains_key("retry-after"));
	assert_eq!(login("ana@example.com", PASSWORD, "198.51.100.1").await.0, StatusCode::OK, "the owner's usual IP");

	// An email without an account behaves the same: nothing to enumerate.
	assert_eq!(login("ghost@example.com", PASSWORD, "203.0.113.1").await.0, StatusCode::UNAUTHORIZED);
	assert_eq!(login("Ghost@example.com", PASSWORD, "203.0.113.2").await.0, StatusCode::UNAUTHORIZED);
	let (status, _, ghost) = login("ghost@example.com", PASSWORD, "203.0.113.3").await;
	assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
	assert_eq!(ghost, blocked);
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires Postgres (DATABASE_URL)"]
async fn admins_edit_plan_quotas(pool: PgPool) {
	let state = auth_state(pool).with_admin_token(Some(std::sync::Arc::from(ADMIN_TOKEN)));
	let (status, _, body) =
		send(state.clone(), admin_put("/admin/plans/free", json!({"daily_quota": 50, "monthly_quota": null, "trial_days": 7}))).await;
	assert_eq!(status, StatusCode::OK, "{body}");
	assert_eq!(body["data"]["daily_quota"], 50);
	assert_eq!(body["data"]["monthly_quota"], JsonValue::Null);
	let (status, _, _) = send(state.clone(), admin_put("/admin/plans/free", json!({"daily_quota": -1}))).await;
	assert_eq!(status, StatusCode::BAD_REQUEST);
	let (status, _, _) = send(state, admin_put("/admin/plans/gold", json!({}))).await;
	assert_eq!(status, StatusCode::NOT_FOUND);
}



// =====================================================================
// Admin RBAC (Fase 4, third slice)
// =====================================================================

fn admin_request(method: &str, uri: &str, bearer: &str, body: Option<JsonValue>) -> Request<Body> {
	let builder = Request::builder().method(method).uri(uri).header("authorization", format!("Bearer {bearer}"));
	match body {
		Some(body) => builder.header("content-type", "application/json").body(Body::from(body.to_string())).unwrap(),
		None => builder.body(Body::empty()).unwrap(),
	}
}

/// Register `email`; returns (user id, access token, refresh token).
async fn account(state: &AppState, email: &str) -> (String, String, String) {
	let body = register(state, email).await;
	(
		body["user"]["id"].as_str().unwrap().to_string(),
		body["tokens"]["access_token"].as_str().unwrap().to_string(),
		body["tokens"]["refresh_token"].as_str().unwrap().to_string(),
	)
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires Postgres (DATABASE_URL)"]
async fn staff_roles_grant_exactly_their_permissions(pool: PgPool) {
	let state = auth_state(pool).with_admin_token(Some(std::sync::Arc::from(ADMIN_TOKEN)));
	let (alice, alice_token, _) = account(&state, "alice@example.com").await;
	let (bob, bob_token, bob_refresh) = account(&state, "bob@example.com").await;

	// Not staff yet: valid account, no admin access.
	let (status, _, _) = send(state.clone(), admin_request("GET", "/admin/users", &alice_token, None)).await;
	assert_eq!(status, StatusCode::FORBIDDEN);
	let (status, _, _) = send(state.clone(), Request::builder().uri("/admin/users").body(Body::empty()).unwrap()).await;
	assert_eq!(status, StatusCode::UNAUTHORIZED);

	// Break-glass bootstraps alice as user manager.
	let (status, _, body) = send(
		state.clone(),
		admin_request("PUT", &format!("/admin/users/{alice}/staff-roles"), ADMIN_TOKEN, Some(json!({"roles": ["user_manager"]}))),
	)
	.await;
	assert_eq!(status, StatusCode::OK, "{body}");
	assert_eq!(body["data"]["permissions"], json!(["roles:read", "users:create", "users:delete", "users:key_limits", "users:limits", "users:read", "users:role", "users:status"]));
	let (status, _, _) = send(
		state.clone(),
		admin_request("PUT", &format!("/admin/users/{bob}/staff-roles"), ADMIN_TOKEN, Some(json!({"roles": ["root"]}))),
	)
	.await;
	assert_eq!(status, StatusCode::BAD_REQUEST, "unknown role");

	let (status, _, me) = send(state.clone(), admin_request("GET", "/admin/me", &alice_token, None)).await;
	assert_eq!(status, StatusCode::OK);
	assert_eq!(me["data"]["kind"], "staff");
	let (status, _, listed) = send(state.clone(), admin_request("GET", "/admin/users?email=example", &alice_token, None)).await;
	assert_eq!(status, StatusCode::OK, "{listed}");
	assert_eq!(listed["meta"]["total"], 2);
	let (status, _, _) = send(state.clone(), admin_request("GET", "/admin/plans", &alice_token, None)).await;
	assert_eq!(status, StatusCode::FORBIDDEN, "billing is not hers");
	let (status, _, _) = send(state.clone(), admin_request("GET", "/admin/webhooks", &alice_token, None)).await;
	assert_eq!(status, StatusCode::FORBIDDEN, "providers are not hers");
	let (status, _, _) = send(
		state.clone(),
		admin_request("PUT", &format!("/admin/users/{bob}/staff-roles"), &alice_token, Some(json!({"roles": ["super_admin"]}))),
	)
	.await;
	assert_eq!(status, StatusCode::FORBIDDEN, "no self-service escalation (roles:assign)");
	let (status, _, _) = send(
		state.clone(),
		admin_request("PUT", &format!("/admin/users/{alice}/status"), &alice_token, Some(json!({"status": "banned"}))),
	)
	.await;
	assert_eq!(status, StatusCode::FORBIDDEN, "not on herself");

	// She suspends bob: his session, refresh token and keys die at once.
	let (status, _, created) = send(state.clone(), post("/me/keys", json!({"name": "k"}), Some(&bob_token))).await;
	assert_eq!(status, StatusCode::CREATED);
	let bob_key = created["key"].as_str().unwrap().to_string();
	assert!(authenticate_api_key(&state, &bob_key).await.is_ok(), "now cached");
	let (status, _, _) = send(
		state.clone(),
		admin_request("PUT", &format!("/admin/users/{bob}/status"), &alice_token, Some(json!({"status": "suspended"}))),
	)
	.await;
	assert_eq!(status, StatusCode::OK);
	assert_eq!(send(state.clone(), get("/me", &bob_token)).await.0, StatusCode::FORBIDDEN);
	let (status, _, _) = send(state.clone(), post("/auth/refresh", json!({"refresh_token": bob_refresh}), None)).await;
	assert_eq!(status, StatusCode::UNAUTHORIZED, "sessions revoked");
	assert!(authenticate_api_key(&state, &bob_key).await.is_err(), "key evicted from the cache");

	// Removing her roles ends her admin access immediately.
	let (status, _, _) = send(
		state.clone(),
		admin_request("PUT", &format!("/admin/users/{alice}/staff-roles"), ADMIN_TOKEN, Some(json!({"roles": []}))),
	)
	.await;
	assert_eq!(status, StatusCode::OK);
	let (status, _, _) = send(state.clone(), admin_request("GET", "/admin/users", &alice_token, None)).await;
	assert_eq!(status, StatusCode::FORBIDDEN);

	let (_, _, roles) = send(state, admin_request("GET", "/admin/roles", ADMIN_TOKEN, None)).await;
	assert_eq!(roles["data"].as_array().unwrap().len(), 5);
}

fn as_role(mut request: Request<Body>, role: &str) -> Request<Body> {
	request.headers_mut().insert(crate::admin::access::STAFF_ROLE_HEADER, role.parse().unwrap());
	request
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires Postgres (DATABASE_URL)"]
async fn staff_act_with_one_role_at_a_time_starting_with_the_default(pool: PgPool) {
	let state = auth_state(pool.clone()).with_admin_token(Some(std::sync::Arc::from(ADMIN_TOKEN)));
	let (carol, token, _) = account(&state, "carol@example.com").await;
	let staff_roles = format!("/admin/users/{carol}/staff-roles");
	let assign = |body: JsonValue| send(state.clone(), admin_request("PUT", &staff_roles, ADMIN_TOKEN, Some(body)));
	let me = || admin_request("GET", "/admin/me", &token, None);

	let (status, _, _) = assign(json!({"roles": ["user_manager"], "default_role": "billing_manager"})).await;
	assert_eq!(status, StatusCode::BAD_REQUEST, "the default must be assigned");
	let (status, _, body) =
		assign(json!({"roles": ["user_manager", "read_only_auditor"], "default_role": "read_only_auditor"})).await;
	assert_eq!(status, StatusCode::OK, "{body}");
	assert_eq!(body["data"]["roles"], json!(["read_only_auditor", "user_manager"]));
	assert_eq!(body["data"]["default_role"], "read_only_auditor");

	// Without the header: the default role, and none of the other's permissions.
	let (_, _, body) = send(state.clone(), me()).await;
	assert_eq!(body["data"]["active_role"], "read_only_auditor");
	assert_eq!(body["data"]["roles"].as_array().unwrap().len(), 2);
	assert!(!body["data"]["permissions"].as_array().unwrap().contains(&json!("users:status")));
	let (_, dave_token, _) = account(&state, "dave@example.com").await;
	let (_, _, dave) = send(state.clone(), get("/me", &dave_token)).await;
	let suspend = || {
		let uri = format!("/admin/users/{}/status", dave["id"].as_str().unwrap());
		admin_request("PUT", &uri, &token, Some(json!({"status": "suspended"})))
	};
	assert_eq!(send(state.clone(), suspend()).await.0, StatusCode::FORBIDDEN);

	// Switched: the other role's permissions, and no longer the auditor's.
	assert_eq!(send(state.clone(), as_role(suspend(), "user_manager")).await.0, StatusCode::OK);
	let plans = || admin_request("GET", "/admin/plans", &token, None);
	assert_eq!(send(state.clone(), plans()).await.0, StatusCode::OK);
	assert_eq!(send(state.clone(), as_role(plans(), "user_manager")).await.0, StatusCode::FORBIDDEN);
	assert_eq!(send(state.clone(), as_role(me(), "super_admin")).await.0, StatusCode::FORBIDDEN, "not assigned");

	// She picks which of her own roles she starts with; only among those.
	let own_default = |token: &str, role: &str| {
		send(state.clone(), admin_request("PUT", "/admin/me/default-role", token, Some(json!({"role": role}))))
	};
	assert_eq!(own_default(&token, "super_admin").await.0, StatusCode::BAD_REQUEST, "not assigned");
	assert_eq!(own_default(ADMIN_TOKEN, "super_admin").await.0, StatusCode::BAD_REQUEST, "no account");
	assert_eq!(own_default(&dave_token, "user_manager").await.0, StatusCode::FORBIDDEN, "suspended, and not staff");
	assert_eq!(own_default(&token, "user_manager").await.0, StatusCode::OK);
	let (_, _, body) = send(state.clone(), me()).await;
	assert_eq!(body["data"]["active_role"], "user_manager", "next request without the header");

	// The list shows the default and filters by role.
	let (_, _, listed) = send(state.clone(), admin_request("GET", "/admin/users?role=user_manager", ADMIN_TOKEN, None)).await;
	assert_eq!(listed["meta"]["total"], 1);
	assert_eq!(listed["data"][0]["default_role"], "user_manager");
	let (_, _, listed) = send(state.clone(), admin_request("GET", "/admin/users?role=super_admin", ADMIN_TOKEN, None)).await;
	assert_eq!(listed["meta"]["total"], 0);
	let (_, _, listed) = send(state.clone(), admin_request("GET", "/admin/users?email=dave", ADMIN_TOKEN, None)).await;
	assert_eq!(listed["data"][0]["default_role"], JsonValue::Null);
	assert_eq!(own_default(&token, "read_only_auditor").await.0, StatusCode::OK);

	// Omitting the default keeps it; removing its role hands it to another.
	let (_, _, body) = assign(json!({"roles": ["billing_manager", "read_only_auditor"]})).await;
	assert_eq!(body["data"]["default_role"], "read_only_auditor");
	let (_, _, body) = assign(json!({"roles": ["billing_manager"]})).await;
	assert_eq!(body["data"]["default_role"], "billing_manager");
	let (_, _, body) = send(state.clone(), me()).await;
	assert_eq!(body["data"]["active_role"], "billing_manager", "cached roles evicted");

	// Rows written by the previous API version carry no default.
	sqlx::query("UPDATE users SET default_roles_id = NULL").execute(&pool).await.unwrap();
	let (_, _, body) = send(state.clone(), admin_request("GET", &staff_roles, ADMIN_TOKEN, None)).await;
	assert_eq!(body["data"]["default_role"], "billing_manager");

	let (_, _, body) = assign(json!({"roles": []})).await;
	assert_eq!(body["data"]["default_role"], JsonValue::Null);
	assert_eq!(send(state.clone(), me()).await.0, StatusCode::FORBIDDEN);

	// The mutual references between `users` and `user_roles` do not block deletion.
	assign(json!({"roles": ["billing_manager"]})).await;
	let deleted = sqlx::query("DELETE FROM users WHERE email = 'carol@example.com'").execute(&pool).await.unwrap();
	assert_eq!(deleted.rows_affected(), 1);
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires Postgres (DATABASE_URL)"]
async fn role_permissions_can_be_edited(pool: PgPool) {
	let state = auth_state(pool).with_admin_token(Some(std::sync::Arc::from(ADMIN_TOKEN)));
	let (erin, token, _) = account(&state, "erin@example.com").await;
	let assign = admin_request("PUT", &format!("/admin/users/{erin}/staff-roles"), ADMIN_TOKEN, Some(json!({"roles": ["user_manager"]})));
	assert_eq!(send(state.clone(), assign).await.0, StatusCode::OK);
	let edit = |role: &str, bearer: &str, permissions: JsonValue| {
		let uri = format!("/admin/roles/{role}/permissions");
		send(state.clone(), admin_request("PUT", &uri, bearer, Some(json!({"permissions": permissions}))))
	};
	let plans = || send(state.clone(), admin_request("GET", "/admin/plans", &token, None));

	let (_, _, catalog) = send(state.clone(), admin_request("GET", "/admin/permissions", &token, None)).await;
	assert_eq!(catalog["data"].as_array().unwrap().len(), 27);
	assert_eq!(catalog["data"][0]["code"], "providers:read");

	assert_eq!(plans().await.0, StatusCode::FORBIDDEN, "now cached");
	assert_eq!(edit("user_manager", &token, json!(["roles:assign"])).await.0, StatusCode::FORBIDDEN, "no self-escalation");
	assert_eq!(edit("user_manager", ADMIN_TOKEN, json!([])).await.0, StatusCode::BAD_REQUEST);
	assert_eq!(edit("user_manager", ADMIN_TOKEN, json!(["users:read", "users:fly"])).await.0, StatusCode::BAD_REQUEST);
	assert_eq!(edit("nobody", ADMIN_TOKEN, json!(["users:read"])).await.0, StatusCode::NOT_FOUND);

	let (status, _, body) = edit("user_manager", ADMIN_TOKEN, json!(["users:read", "billing:read"])).await;
	assert_eq!(status, StatusCode::OK, "{body}");
	assert_eq!(plans().await.0, StatusCode::OK, "granted at once: the holders' cache is evicted");
	let (_, _, me) = send(state.clone(), admin_request("GET", "/admin/me", &token, None)).await;
	assert_eq!(me["data"]["permissions"], json!(["billing:read", "users:read"]), "users:status is gone");

	// `super_admin` is edited only by whoever acts with it, and cannot lock itself out.
	let safe = json!(["users:read", "roles:read", "roles:assign", "roles:permissions"]);
	let (status, _, body) = edit("user_manager", ADMIN_TOKEN, safe.clone()).await;
	assert_eq!(status, StatusCode::OK, "{body}");
	assert_eq!(edit("super_admin", &token, safe.clone()).await.0, StatusCode::FORBIDDEN, "roles:permissions through another role");
	let (sam, sam_token, _) = account(&state, "sam@example.com").await;
	let assign = admin_request("PUT", &format!("/admin/users/{sam}/staff-roles"), ADMIN_TOKEN, Some(json!({"roles": ["super_admin"]})));
	assert_eq!(send(state.clone(), assign).await.0, StatusCode::OK);
	assert_eq!(edit("super_admin", &sam_token, json!(["users:read", "roles:read", "roles:assign"])).await.0, StatusCode::BAD_REQUEST, "no self-lockout");
	assert_eq!(edit("super_admin", ADMIN_TOKEN, json!(["roles:permissions"])).await.0, StatusCode::BAD_REQUEST, "nor through the token");
	assert_eq!(edit("super_admin", &sam_token, safe).await.0, StatusCode::OK);
	let everything: Vec<_> = catalog["data"].as_array().unwrap().iter().map(|permission| permission["code"].clone()).collect();
	assert_eq!(edit("super_admin", &sam_token, json!(everything)).await.0, StatusCode::OK, "it can grant itself the rest back");
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires Postgres (DATABASE_URL)"]
async fn nobody_grants_permissions_they_lack(pool: PgPool) {
	let state = auth_state(pool).with_admin_token(Some(std::sync::Arc::from(ADMIN_TOKEN)));
	let (mia, token, _) = account(&state, "mia@example.com").await;
	let uri = format!("/admin/users/{mia}/staff-roles");
	let roles = json!({"roles": ["user_manager", "read_only_auditor"], "default_role": "user_manager"});
	assert_eq!(send(state.clone(), admin_request("PUT", &uri, ADMIN_TOKEN, Some(roles))).await.0, StatusCode::OK);
	let edit = |role: &str, bearer: &str, permissions: JsonValue| {
		let uri = format!("/admin/roles/{role}/permissions");
		send(state.clone(), admin_request("PUT", &uri, bearer, Some(json!({"permissions": permissions}))))
	};
	let own = json!(["users:read", "roles:read", "roles:permissions"]);
	assert_eq!(edit("user_manager", ADMIN_TOKEN, own).await.0, StatusCode::OK);

	let wider = json!(["users:read", "roles:read", "roles:permissions", "roles:assign"]);
	assert_eq!(edit("user_manager", &token, wider).await.0, StatusCode::FORBIDDEN, "her own role");
	assert_eq!(edit("provider_manager", &token, json!(["users:delete"])).await.0, StatusCode::FORBIDDEN, "nor another");
	assert_eq!(
		edit("provider_manager", &token, json!(["providers:read", "billing:read"])).await.0,
		StatusCode::FORBIDDEN,
		"granted by a role she holds but is not acting with"
	);
	assert_eq!(edit("nobody", &token, json!(["users:read"])).await.0, StatusCode::NOT_FOUND);

	// She may keep what the role already had, remove from it and add what she has.
	assert_eq!(edit("provider_manager", &token, json!(["providers:read", "users:read"])).await.0, StatusCode::OK);
	assert_eq!(edit("provider_manager", &token, json!(["providers:read", "providers:write"])).await.0, StatusCode::FORBIDDEN, "removed: not hers to return");
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires Postgres (DATABASE_URL)"]
async fn roles_are_created_renamed_and_deleted(pool: PgPool) {
	let state = auth_state(pool).with_admin_token(Some(std::sync::Arc::from(ADMIN_TOKEN)));
	let (mia, token, _) = account(&state, "mia@example.com").await;
	let (leo, leo_token, _) = account(&state, "leo@example.com").await;
	let call = |method: &str, uri: &str, bearer: &str, body: Option<JsonValue>| send(state.clone(), admin_request(method, uri, bearer, body));
	let assign = |user: &str, roles: JsonValue| {
		let uri = format!("/admin/users/{user}/staff-roles");
		send(state.clone(), admin_request("PUT", &uri, ADMIN_TOKEN, Some(json!({"roles": roles}))))
	};
	let role = |name: &str, permissions: JsonValue| Some(json!({"name": name, "description": " Tickets ", "permissions": permissions}));

	let (status, _, body) = call("POST", "/admin/roles", ADMIN_TOKEN, role(" Atención al cliente ", json!(["users:read", "roles:read"]))).await;
	assert_eq!(status, StatusCode::CREATED, "{body}");
	assert_eq!(
		body["data"],
		json!({"code": "atencion_al_cliente", "name": "Atención al cliente", "description": "Tickets",
			"is_system": false, "permissions": ["roles:read", "users:read"]})
	);
	for (name, permissions, expected) in [
		("ATENCIÓN AL CLIENTE", json!(["users:read"]), StatusCode::CONFLICT),
		("super admin", json!(["users:read"]), StatusCode::CONFLICT),
		("  ", json!(["users:read"]), StatusCode::BAD_REQUEST),
		(&"x".repeat(61), json!(["users:read"]), StatusCode::BAD_REQUEST),
		("Empty", json!([]), StatusCode::BAD_REQUEST),
		("Unknown", json!(["users:fly"]), StatusCode::BAD_REQUEST),
	] {
		assert_eq!(call("POST", "/admin/roles", ADMIN_TOKEN, role(name, permissions)).await.0, expected, "{name}");
	}
	let (_, _, body) = call("POST", "/admin/roles", ADMIN_TOKEN, role("Super-admin", json!(["users:read"]))).await;
	assert_eq!(body["data"]["code"], "super_admin_2", "never the code of another role");

	// Whoever creates roles gives them only what they have.
	let creator = role("Creator", json!(["users:read", "roles:read", "roles:create"]));
	assert_eq!(call("POST", "/admin/roles", ADMIN_TOKEN, creator).await.0, StatusCode::CREATED);
	assert_eq!(assign(&mia, json!(["creator"])).await.0, StatusCode::OK);
	assert_eq!(call("POST", "/admin/roles", &token, role("Mine", json!(["users:read"]))).await.0, StatusCode::CREATED);
	assert_eq!(call("POST", "/admin/roles", &token, role("More", json!(["users:read", "users:status"]))).await.0, StatusCode::FORBIDDEN);

	// The new role works, and a rename reaches its holders at once.
	assert_eq!(assign(&leo, json!(["atencion_al_cliente"])).await.0, StatusCode::OK);
	assert_eq!(call("GET", "/admin/users", &leo_token, None).await.0, StatusCode::OK);
	let uri = "/admin/roles/atencion_al_cliente";
	assert_eq!(call("PUT", uri, ADMIN_TOKEN, Some(json!({"name": "Creator"}))).await.0, StatusCode::CONFLICT);
	assert_eq!(call("PUT", uri, ADMIN_TOKEN, Some(json!({"name": "Soporte"}))).await.0, StatusCode::OK);
	assert_eq!(call("PUT", uri, ADMIN_TOKEN, Some(json!({"name": "SOPORTE"}))).await.0, StatusCode::OK, "its own name");
	let (_, _, me) = call("GET", "/admin/me", &leo_token, None).await;
	assert_eq!(me["data"]["roles"], json!([{"code": "atencion_al_cliente", "name": "SOPORTE"}]));

	// Deleted only once nobody holds it; deleted accounts do not count.
	assert_eq!(call("DELETE", uri, ADMIN_TOKEN, None).await.0, StatusCode::CONFLICT);
	let deleted = Some(json!({"status": "deleted"}));
	assert_eq!(call("PUT", &format!("/admin/users/{leo}/status"), ADMIN_TOKEN, deleted).await.0, StatusCode::OK);
	assert_eq!(call("DELETE", uri, ADMIN_TOKEN, None).await.0, StatusCode::NO_CONTENT);
	assert_eq!(call("DELETE", uri, ADMIN_TOKEN, None).await.0, StatusCode::NOT_FOUND);
	assert_eq!(call("PUT", uri, ADMIN_TOKEN, Some(json!({"name": "Gone"}))).await.0, StatusCode::NOT_FOUND);

	for built_in in ["super_admin", "user_manager"] {
		let uri = format!("/admin/roles/{built_in}");
		assert_eq!(call("DELETE", &uri, ADMIN_TOKEN, None).await.0, StatusCode::FORBIDDEN, "{built_in}");
		assert_eq!(call("PUT", &uri, ADMIN_TOKEN, Some(json!({"name": "Other"}))).await.0, StatusCode::FORBIDDEN, "{built_in}");
	}
}

/// Each permission opens its own routes and no other, and the catalog offers
/// nothing that is not required somewhere.
#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires Postgres (DATABASE_URL)"]
async fn every_permission_opens_only_its_own_routes(pool: PgPool) {
	use crate::admin::access::{DELETE_USERS, ROUTE_PERMISSIONS};
	use std::collections::BTreeSet;

	let state = auth_state(pool).with_admin_token(Some(std::sync::Arc::from(ADMIN_TOKEN)));
	let (gus, token, _) = account(&state, "gus@example.com").await;
	let assign = admin_request("PUT", &format!("/admin/users/{gus}/staff-roles"), ADMIN_TOKEN, Some(json!({"roles": ["user_manager"]})));
	assert_eq!(send(state.clone(), assign).await.0, StatusCode::OK);

	let (_, _, catalog) = send(state.clone(), admin_request("GET", "/admin/permissions", ADMIN_TOKEN, None)).await;
	let offered: BTreeSet<&str> = catalog["data"].as_array().unwrap().iter().map(|entry| entry["code"].as_str().unwrap()).collect();
	let required: BTreeSet<&str> = ROUTE_PERMISSIONS.iter().map(|(_, _, permission)| *permission).chain([DELETE_USERS]).collect();
	assert_eq!(offered, required);

	let status_uri = format!("/admin/users/{}/status", uuid::Uuid::new_v4());
	for granted in &offered {
		let edit = admin_request("PUT", "/admin/roles/user_manager/permissions", ADMIN_TOKEN, Some(json!({"permissions": [granted]})));
		assert_eq!(send(state.clone(), edit).await.0, StatusCode::OK, "{granted}");
		for (method, route, permission) in ROUTE_PERMISSIONS {
			// Nothing has this id or code, so an allowed request changes nothing.
			let id = if route.contains("webhooks") || route.contains("imports") { "0".to_string() } else { uuid::Uuid::new_v4().to_string() };
			let uri = route.replace("{id}", &id).replace("{code}", "none");
			let body = (*method != axum::http::Method::GET).then(|| json!({}));
			let (status, _, answer) = send(state.clone(), admin_request(method.as_str(), &uri, &token, body)).await;
			assert_eq!(status != StatusCode::FORBIDDEN, granted == permission, "{granted} on {method} {route}: {status} {answer}");
		}
		let delete = admin_request("PUT", &status_uri, &token, Some(json!({"status": "deleted"})));
		assert_eq!(send(state.clone(), delete).await.0, StatusCode::FORBIDDEN, "{granted} alone does not delete");
	}
	let both = json!({"permissions": ["users:status", "users:delete"]});
	send(state.clone(), admin_request("PUT", "/admin/roles/user_manager/permissions", ADMIN_TOKEN, Some(both))).await;
	let delete = admin_request("PUT", &status_uri, &token, Some(json!({"status": "deleted"})));
	assert_eq!(send(state, delete).await.0, StatusCode::NOT_FOUND);
}

/// Permissions are granted row by row, so a migration that adds one must also
/// give it to `super_admin`.
#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires Postgres (DATABASE_URL)"]
async fn super_admin_starts_with_every_permission(pool: PgPool) {
	use crate::repository::rbac_repo::{list_permissions, list_roles};

	let roles = list_roles(&pool).await.unwrap();
	let granted = &roles.iter().find(|role| role.code == "super_admin").unwrap().permissions;
	let catalog = list_permissions(&pool).await.unwrap();
	assert!(!catalog.is_empty());
	let missing: Vec<&str> =
		catalog.iter().map(|permission| permission.code.as_str()).filter(|code| !granted.iter().any(|held| held == code)).collect();
	assert!(missing.is_empty(), "grant these to `super_admin` in the migration that adds them: {missing:?}");
}

/// The seeded roles, plus one edited before the split.
#[sqlx::test(migrations = false)]
#[ignore = "requires Postgres (DATABASE_URL)"]
async fn splitting_permissions_keeps_the_access_of_every_role(pool: PgPool) {
	const SPLIT: i64 = 20_261_229_000_000;
	let all = sqlx::migrate!("./migrations");
	let mut before = sqlx::migrate!("./migrations");
	before.migrations = all.iter().filter(|migration| migration.version < SPLIT).cloned().collect::<Vec<_>>().into();
	before.run(&pool).await.unwrap();
	sqlx::query(
		"DELETE FROM role_permissions rp USING roles r, permissions p
		 WHERE rp.roles_id = r.roles_id AND rp.permissions_id = p.permissions_id
		   AND r.code = 'provider_manager' AND p.code = 'providers:write'",
	)
	.execute(&pool)
	.await
	.unwrap();
	// Not `all.run`: the history table was created before the `app` schema existed
	// and would no longer be found.
	for migration in all.iter().filter(|migration| migration.version >= SPLIT) {
		sqlx::raw_sql(migration.sql.clone()).execute(&pool).await.unwrap();
	}

	let roles = crate::repository::rbac_repo::list_roles(&pool).await.unwrap();
	let of = |code: &str| roles.iter().find(|role| role.code == code).unwrap().permissions.join(" ");
	assert_eq!(roles.iter().find(|role| role.code == "super_admin").unwrap().permissions.len(), 27);
	assert_eq!(of("provider_manager"), "imports:read imports:write notifications:read providers:read webhooks:read", "edited role");
	assert_eq!(of("billing_manager"), "billing:read billing:write roles:read users:read");
	assert_eq!(of("read_only_auditor"), "billing:read notifications:read providers:read roles:read users:read webhooks:read");
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires Postgres (DATABASE_URL)"]
async fn staff_create_accounts(pool: PgPool) {
	let state = auth_state(pool).with_admin_token(Some(std::sync::Arc::from(ADMIN_TOKEN)));
	let (mia, token, _) = account(&state, "mia@example.com").await;
	let create = |bearer: &str, email: &str, password: &str| {
		let body = json!({"email": email, "password": password, "locale": "en"});
		send(state.clone(), admin_request("POST", "/admin/users", bearer, Some(body)))
	};
	let assign = |roles: JsonValue| {
		let uri = format!("/admin/users/{mia}/staff-roles");
		send(state.clone(), admin_request("PUT", &uri, ADMIN_TOKEN, Some(json!({"roles": roles}))))
	};

	assert_eq!(create("wrong", "new@example.com", PASSWORD).await.0, StatusCode::UNAUTHORIZED);
	assert_eq!(assign(json!(["read_only_auditor"])).await.0, StatusCode::OK);
	assert_eq!(create(&token, "new@example.com", PASSWORD).await.0, StatusCode::FORBIDDEN, "needs users:create");
	assert_eq!(assign(json!(["user_manager"])).await.0, StatusCode::OK);

	let (status, _, body) = create(&token, " new@example.com ", PASSWORD).await;
	assert_eq!(status, StatusCode::CREATED, "{body}");
	assert_eq!(body["data"]["email"], "new@example.com");
	assert_eq!(body["data"]["locale"], "en");
	assert_eq!(body["data"]["status"], "active");
	assert!(body.get("tokens").is_none() && body["data"].get("password_hash").is_none());
	let uri = format!("/admin/users/{}", body["data"]["id"].as_str().unwrap());
	let (_, _, detail) = send(state.clone(), admin_request("GET", &uri, &token, None)).await;
	assert_eq!(detail["data"]["staff_roles"], json!([]));

	assert_eq!(create(&token, "NEW@example.com", PASSWORD).await.0, StatusCode::CONFLICT);
	assert_eq!(create(&token, "not-an-email", PASSWORD).await.0, StatusCode::BAD_REQUEST);
	assert_eq!(create(&token, "other@example.com", "short").await.0, StatusCode::BAD_REQUEST);

	let login = post("/auth/login", json!({"email": "new@example.com", "password": PASSWORD}), None);
	assert_eq!(send(state.clone(), login).await.0, StatusCode::OK);
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires Postgres (DATABASE_URL)"]
async fn only_super_admins_change_their_own_roles_and_keep_that_one(pool: PgPool) {
	let state = auth_state(pool).with_admin_token(Some(std::sync::Arc::from(ADMIN_TOKEN)));
	let (sam, token, _) = account(&state, "sam@example.com").await;
	let uri = format!("/admin/users/{sam}/staff-roles");
	let assign = |bearer: &str, roles: JsonValue| admin_request("PUT", &uri, bearer, Some(json!({"roles": roles})));

	assert_eq!(send(state.clone(), assign(ADMIN_TOKEN, json!(["super_admin"]))).await.0, StatusCode::OK);
	let both = json!(["super_admin", "user_manager"]);
	let (status, _, body) = send(state.clone(), assign(&token, both.clone())).await;
	assert_eq!(status, StatusCode::OK, "{body}");
	assert_eq!(body["data"]["roles"], both);
	assert_eq!(body["data"]["default_role"], "super_admin");
	assert_eq!(send(state.clone(), assign(&token, json!(["user_manager"]))).await.0, StatusCode::FORBIDDEN, "no self-lockout");
	assert_eq!(send(state.clone(), assign(&token, json!([]))).await.0, StatusCode::FORBIDDEN, "no self-lockout");

	// `roles:assign` through another role is not enough, even holding super_admin.
	let grant = json!({"permissions": ["users:read", "roles:assign"]});
	let edit = admin_request("PUT", "/admin/roles/user_manager/permissions", ADMIN_TOKEN, Some(grant));
	assert_eq!(send(state.clone(), edit).await.0, StatusCode::OK);
	let as_manager = as_role(assign(&token, both), "user_manager");
	assert_eq!(send(state.clone(), as_manager).await.0, StatusCode::FORBIDDEN);

	assert_eq!(send(state.clone(), assign(&token, json!(["super_admin"]))).await.0, StatusCode::OK);
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires Postgres (DATABASE_URL)"]
async fn only_super_admins_give_or_take_away_that_role(pool: PgPool) {
	let state = auth_state(pool).with_admin_token(Some(std::sync::Arc::from(ADMIN_TOKEN)));
	let (sam, sam_token, _) = account(&state, "sam@example.com").await;
	let (mia, mia_token, _) = account(&state, "mia@example.com").await;
	let (leo, _, _) = account(&state, "leo@example.com").await;
	let assign = |bearer: &str, user: &str, roles: JsonValue| {
		let uri = format!("/admin/users/{user}/staff-roles");
		send(state.clone(), admin_request("PUT", &uri, bearer, Some(json!({"roles": roles}))))
	};
	assert_eq!(assign(ADMIN_TOKEN, &sam, json!(["super_admin"])).await.0, StatusCode::OK);
	assert_eq!(assign(ADMIN_TOKEN, &mia, json!(["user_manager"])).await.0, StatusCode::OK);
	let grant = json!({"permissions": ["users:read", "roles:read", "roles:assign", "billing:read", "billing:write"]});
	let edit = admin_request("PUT", "/admin/roles/user_manager/permissions", ADMIN_TOKEN, Some(grant));
	assert_eq!(send(state.clone(), edit).await.0, StatusCode::OK);

	// With `roles:assign`, roles within one's own permissions but never that one.
	assert_eq!(assign(&mia_token, &leo, json!(["billing_manager"])).await.0, StatusCode::OK);
	assert_eq!(assign(&mia_token, &leo, json!(["billing_manager", "super_admin"])).await.0, StatusCode::FORBIDDEN);
	assert_eq!(assign(&mia_token, &sam, json!([])).await.0, StatusCode::FORBIDDEN);
	assert_eq!(assign(&mia_token, &sam, json!(["super_admin", "billing_manager"])).await.0, StatusCode::OK, "kept");

	assert_eq!(assign(&sam_token, &leo, json!(["super_admin"])).await.0, StatusCode::OK);
	assert_eq!(assign(&sam_token, &leo, json!([])).await.0, StatusCode::OK);
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires Postgres (DATABASE_URL)"]
async fn nobody_gives_roles_wider_than_their_own(pool: PgPool) {
	let state = auth_state(pool).with_admin_token(Some(std::sync::Arc::from(ADMIN_TOKEN)));
	let (mia, token, _) = account(&state, "mia@example.com").await;
	let (leo, _, _) = account(&state, "leo@example.com").await;
	let assign = |bearer: &str, user: &str, roles: JsonValue| {
		let uri = format!("/admin/users/{user}/staff-roles");
		send(state.clone(), admin_request("PUT", &uri, bearer, Some(json!({"roles": roles, "default_role": roles[0]}))))
	};
	let edit = |role: &str, permissions: JsonValue| {
		let uri = format!("/admin/roles/{role}/permissions");
		send(state.clone(), admin_request("PUT", &uri, ADMIN_TOKEN, Some(json!({"permissions": permissions}))))
	};
	assert_eq!(edit("user_manager", json!(["users:read", "roles:read", "roles:assign", "billing:read"])).await.0, StatusCode::OK);
	assert_eq!(edit("billing_manager", json!(["users:read", "billing:read"])).await.0, StatusCode::OK);
	assert_eq!(assign(ADMIN_TOKEN, &mia, json!(["user_manager", "provider_manager"])).await.0, StatusCode::OK);

	assert_eq!(assign(&token, &leo, json!(["billing_manager"])).await.0, StatusCode::OK, "within hers");
	assert_eq!(assign(&token, &leo, json!(["billing_manager", "read_only_auditor"])).await.0, StatusCode::FORBIDDEN);
	assert_eq!(assign(&token, &leo, json!(["provider_manager"])).await.0, StatusCode::FORBIDDEN, "hers, but not the active one");
	assert_eq!(assign(&token, &leo, json!(["billing_manager", "nobody"])).await.0, StatusCode::BAD_REQUEST);

	// What someone else gave may stay or be removed, not be given back.
	assert_eq!(assign(ADMIN_TOKEN, &leo, json!(["read_only_auditor"])).await.0, StatusCode::OK);
	assert_eq!(assign(&token, &leo, json!(["read_only_auditor", "billing_manager"])).await.0, StatusCode::OK);
	assert_eq!(assign(&token, &leo, json!(["billing_manager"])).await.0, StatusCode::OK);
	assert_eq!(assign(&token, &leo, json!(["read_only_auditor"])).await.0, StatusCode::FORBIDDEN);
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires Postgres (DATABASE_URL)"]
async fn only_super_admins_change_the_status_of_one(pool: PgPool) {
	let state = auth_state(pool).with_admin_token(Some(std::sync::Arc::from(ADMIN_TOKEN)));
	let (sam, sam_token, _) = account(&state, "sam@example.com").await;
	let (kim, _, _) = account(&state, "kim@example.com").await;
	let (mia, mia_token, _) = account(&state, "mia@example.com").await;
	for (user, role) in [(&sam, "super_admin"), (&kim, "super_admin"), (&mia, "user_manager")] {
		let uri = format!("/admin/users/{user}/staff-roles");
		let assign = admin_request("PUT", &uri, ADMIN_TOKEN, Some(json!({"roles": [role]})));
		assert_eq!(send(state.clone(), assign).await.0, StatusCode::OK);
	}
	let set = |bearer: &str, user: &str, status: &str| {
		let uri = format!("/admin/users/{user}/status");
		send(state.clone(), admin_request("PUT", &uri, bearer, Some(json!({"status": status}))))
	};

	for status in ["suspended", "banned", "deleted", "active"] {
		assert_eq!(set(&mia_token, &kim, status).await.0, StatusCode::FORBIDDEN, "{status}");
	}
	assert_eq!(set(&sam_token, &kim, "suspended").await.0, StatusCode::OK);
	assert_eq!(set(&mia_token, &kim, "active").await.0, StatusCode::FORBIDDEN, "nor bring one back");
	assert_eq!(set(&sam_token, &mia, "suspended").await.0, StatusCode::OK);
	assert_eq!(set(ADMIN_TOKEN, &kim, "active").await.0, StatusCode::OK);
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires Postgres (DATABASE_URL)"]
async fn admin_routes_mount_with_accounts_even_without_the_shared_token(pool: PgPool) {
	let state = auth_state(pool);
	let (_, token, _) = account(&state, "user@example.com").await;
	let (status, _, _) = send(state.clone(), admin_request("GET", "/admin/me", &token, None)).await;
	assert_eq!(status, StatusCode::FORBIDDEN, "mounted, but not staff");
	let (status, _, _) = send(state, admin_request("GET", "/admin/me", ADMIN_TOKEN, None)).await;
	assert_eq!(status, StatusCode::UNAUTHORIZED, "no shared token configured");
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires Postgres (DATABASE_URL)"]
async fn tls_exception_needs_its_own_permission(pool: PgPool) {
	let state = auth_state(pool).with_admin_token(Some(std::sync::Arc::from(ADMIN_TOKEN)));
	let (ana, token, _) = account(&state, "ana@example.com").await;
	let roles = json!({"roles": ["provider_manager"]});
	let (status, _, body) = send(state.clone(), admin_request("PUT", &format!("/admin/users/{ana}/staff-roles"), ADMIN_TOKEN, Some(roles))).await;
	assert_eq!(status, StatusCode::OK, "{body}");
	assert!(body["data"]["permissions"].as_array().unwrap().contains(&json!("providers:write")));

	let uri = "/admin/providers/ve_bcv/tls-exception";
	for (method, payload) in [("GET", None), ("PUT", Some(json!({}))), ("DELETE", None)] {
		let (status, _, body) = send(state.clone(), admin_request(method, uri, &token, payload)).await;
		assert_eq!(status, StatusCode::FORBIDDEN, "{method}: {body}");
	}
}



// =====================================================================
// Audit log of admin changes
// =====================================================================

/// Log output kept in memory, for asserting on the `audit` lines.
#[derive(Clone, Default)]
struct CapturedLog(std::sync::Arc<std::sync::Mutex<Vec<u8>>>);

impl std::io::Write for CapturedLog {
	fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
		self.0.lock().unwrap().extend_from_slice(bytes);
		Ok(bytes.len())
	}

	fn flush(&mut self) -> std::io::Result<()> {
		Ok(())
	}
}

impl CapturedLog {
	/// Everything logged since the last call.
	fn take(&self) -> String {
		String::from_utf8(std::mem::take(&mut *self.0.lock().unwrap())).unwrap()
	}
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires Postgres (DATABASE_URL)"]
async fn admin_changes_are_audited_with_their_author(pool: PgPool) {
	let (state, access, user_id, created) = user_with_key(pool.clone(), json!({"name": "k"})).await;
	let state = state.with_notifications(crate::notifications::NotificationsConfig {
		signing_key: Some(std::sync::Arc::from("audit-test-signing-key-0123456789")),
		allow_http: true,
		allow_private_targets: true,
		..Default::default()
	});
	let key_id = created["id"].as_str().unwrap();
	let staff_roles = format!("/admin/users/{user_id}/staff-roles");
	let (status, _, body) = send(state.clone(), admin_put(&staff_roles, json!({"roles": ["super_admin"]}))).await;
	assert_eq!(status, StatusCode::OK, "{body}");
	let users_id: i64 =
		sqlx::query_scalar("SELECT users_id FROM users WHERE uuid = $1::uuid").bind(&user_id).fetch_one(&pool).await.unwrap();
	let author = format!("by=Some({users_id})");

	let log = CapturedLog::default();
	let writer = log.clone();
	let subscriber = tracing_subscriber::fmt().with_ansi(false).with_writer(move || writer.clone()).finish();
	let _guard = tracing::subscriber::set_default(subscriber);

	let policy = json!({"channels": ["webhook"], "events": ["rate.published"]});
	let changes = [
		("PUT", "/admin/plans/free".to_string(), Some(json!({"daily_quota": 50})), "plan limits changed"),
		("PUT", format!("/admin/users/{user_id}/limits"), Some(json!({"daily_quota": 5})), "user limits changed"),
		("PUT", format!("/admin/api-keys/{key_id}/limits"), Some(json!({"daily_quota": 5})), "API key limits changed"),
		(
			"PUT",
			"/admin/providers/ve_bcv/affects-average".to_string(),
			Some(json!({"affects_average": false})),
			"provider average membership changed",
		),
		("PUT", "/admin/notification-policy".to_string(), Some(policy.clone()), "global notification policy changed"),
		(
			"PUT",
			"/admin/providers/ve_bcv/notification-policy".to_string(),
			Some(policy),
			"provider notification policy changed",
		),
		(
			"DELETE",
			"/admin/providers/ve_bcv/notification-policy".to_string(),
			None,
			"provider notification policy cleared",
		),
	];
	for (method, uri, body, message) in changes {
		let (status, _, response) = send(state.clone(), admin_request(method, &uri, &access, body)).await;
		assert_eq!(status, StatusCode::OK, "{method} {uri}: {response}");
		assert_audited(&log.take(), message, &author);
	}

	// The receiver's URL may carry a token, and the signing secret is one.
	let webhook = json!({"name": "erp", "url": "http://example.com/hook?token=receiver-token"});
	let (status, _, response) = send(state.clone(), admin_request("POST", "/admin/webhooks", &access, Some(webhook))).await;
	assert_eq!(status, StatusCode::CREATED, "{response}");
	let logged = log.take();
	assert_audited(&logged, "webhook created", &author);
	assert!(!logged.contains("receiver-token"), "{logged}");
	assert!(!logged.contains(response["secret"].as_str().unwrap()), "{logged}");
	let uri = format!("/admin/webhooks/{}", response["data"]["id"]);
	let (status, _, _) = send(state.clone(), admin_request("DELETE", &uri, &access, None)).await;
	assert_eq!(status, StatusCode::NO_CONTENT);
	assert_audited(&log.take(), "webhook deactivated", &author);

	let form = "--b\r\nContent-Disposition: form-data; name=\"dry_run\"\r\n\r\ntrue\r\n\
		--b\r\nContent-Disposition: form-data; name=\"file\"; filename=\"rates.csv\"\r\n\r\ncurrency,rate\n\r\n--b--\r\n";
	let import = Request::builder()
		.method("POST")
		.uri("/admin/providers/ve_bcv/import")
		.header("authorization", format!("Bearer {access}"))
		.header("content-type", "multipart/form-data; boundary=b")
		.body(Body::from(form))
		.unwrap();
	let (status, _, response) = send(state.clone(), import).await;
	assert_eq!(status, StatusCode::ACCEPTED, "{response}");
	assert_audited(&log.take(), "import started", &author);

	// A rejected change leaves no line; the break-glass token has no author.
	let (status, _, _) = send(state.clone(), admin_put("/admin/plans/gold", json!({}))).await;
	assert_eq!(status, StatusCode::NOT_FOUND);
	assert!(!log.take().contains(" audit: "));
	let (status, _, _) = send(state, admin_put("/admin/plans/free", json!({"daily_quota": 50}))).await;
	assert_eq!(status, StatusCode::OK);
	assert_audited(&log.take(), "plan limits changed", "by=None");
}

fn assert_audited(logged: &str, message: &str, author: &str) {
	let lines: Vec<&str> = logged.lines().filter(|line| line.contains(" audit: ")).collect();
	assert_eq!(lines.len(), 1, "one audit line for `{message}`: {logged}");
	assert!(lines[0].contains(message) && lines[0].contains(author), "{}", lines[0]);
}
