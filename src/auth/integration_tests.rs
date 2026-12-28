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
	let (state, _, _, created) = user_with_key(pool, json!({"name": "ve only", "allowed_countries": ["VE"]})).await;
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
	let (status, _, _) = send(state.clone(), with_key("/v1/ve/holidays", key)).await;
	assert_eq!(status, StatusCode::OK);
	let (status, _, _) = send(state, with_key("/v1/ve/holidays", key)).await;
	assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires Postgres (DATABASE_URL)"]
async fn per_ip_limits_for_anonymous_and_credential_routes(pool: PgPool) {
	let limits = super::rate_limit::RateLimitConfig { anonymous_per_minute: 2, auth_per_minute: 1, trusted_proxy_hops: 1 };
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
	assert_eq!(body["data"]["permissions"], json!(["users:read", "users:write"]));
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
	assert_eq!(status, StatusCode::FORBIDDEN, "no self-service escalation (roles:write)");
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
	assert!(!body["data"]["permissions"].as_array().unwrap().contains(&json!("users:write")));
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
	assert_eq!(catalog["data"].as_array().unwrap().len(), 10);
	assert_eq!(catalog["data"][0]["code"], "providers:read");

	assert_eq!(plans().await.0, StatusCode::FORBIDDEN, "now cached");
	assert_eq!(edit("user_manager", &token, json!(["roles:write"])).await.0, StatusCode::FORBIDDEN, "no self-escalation");
	assert_eq!(edit("user_manager", ADMIN_TOKEN, json!([])).await.0, StatusCode::BAD_REQUEST);
	assert_eq!(edit("user_manager", ADMIN_TOKEN, json!(["users:read", "users:fly"])).await.0, StatusCode::BAD_REQUEST);
	assert_eq!(edit("nobody", ADMIN_TOKEN, json!(["users:read"])).await.0, StatusCode::NOT_FOUND);

	let (status, _, body) = edit("user_manager", ADMIN_TOKEN, json!(["users:read", "billing:read"])).await;
	assert_eq!(status, StatusCode::OK, "{body}");
	assert_eq!(plans().await.0, StatusCode::OK, "granted at once: the holders' cache is evicted");
	let (_, _, me) = send(state.clone(), admin_request("GET", "/admin/me", &token, None)).await;
	assert_eq!(me["data"]["permissions"], json!(["billing:read", "users:read"]), "users:write is gone");

	// `super_admin` is edited only by whoever acts with it, and cannot lock itself out.
	let (status, _, body) = edit("user_manager", ADMIN_TOKEN, json!(["users:read", "roles:write"])).await;
	assert_eq!(status, StatusCode::OK, "{body}");
	let safe = json!(["users:read", "roles:write"]);
	assert_eq!(edit("super_admin", &token, safe.clone()).await.0, StatusCode::FORBIDDEN, "roles:write through another role");
	let (sam, sam_token, _) = account(&state, "sam@example.com").await;
	let assign = admin_request("PUT", &format!("/admin/users/{sam}/staff-roles"), ADMIN_TOKEN, Some(json!({"roles": ["super_admin"]})));
	assert_eq!(send(state.clone(), assign).await.0, StatusCode::OK);
	assert_eq!(edit("super_admin", &sam_token, json!(["users:read", "users:write"])).await.0, StatusCode::BAD_REQUEST, "no self-lockout");
	assert_eq!(edit("super_admin", ADMIN_TOKEN, json!(["roles:write"])).await.0, StatusCode::BAD_REQUEST, "nor through the token");
	assert_eq!(edit("super_admin", &sam_token, safe).await.0, StatusCode::OK);
	let everything: Vec<_> = catalog["data"].as_array().unwrap().iter().map(|permission| permission["code"].clone()).collect();
	assert_eq!(edit("super_admin", &sam_token, json!(everything)).await.0, StatusCode::OK, "it can grant itself the rest back");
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
