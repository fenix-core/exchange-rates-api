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
	state.cache.del(&format!("auth:key:{}", created["prefix"].as_str().unwrap())).await.unwrap();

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
