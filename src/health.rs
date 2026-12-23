// src/health.rs
//
// Probes for orchestrators, load balancers and monitoring. Outside `/v1`:
// no API key, no rate limit, no quota.
//
//   GET /health/live   200 while the process serves HTTP. No dependency is
//                      touched, so a database outage never makes it fail
//                      (restarting the API would not fix the database).
//   GET /health/ready  200 when this replica can do its job: database and
//                      cache answer within `CHECK_TIMEOUT`, and it is not
//                      shutting down. 503 otherwise, with each check's state.
//
// Use `live` for restart decisions and container healthchecks that gate
// traffic on every replica at once (a shared dependency failing would take
// all replicas out together); use `ready` for deploy gates and monitoring.
// Failure causes are logged, never returned: the endpoints are public.

use std::time::{Duration, Instant};

use axum::extract::State;
use axum::http::{header, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde::Serialize;
use tracing::warn;

use crate::app_state::AppState;

/// Longest a single dependency check may take.
pub const CHECK_TIMEOUT: Duration = Duration::from_secs(2);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CheckStatus {
	Ok,
	Error,
	Timeout,
	/// Not configured (e.g. stateless mode without a database).
	Disabled,
}

impl CheckStatus {
	fn is_healthy(self) -> bool {
		matches!(self, Self::Ok | Self::Disabled)
	}
}

#[derive(Debug, Clone, Serialize)]
pub struct Check {
	pub status:     CheckStatus,
	#[serde(skip_serializing_if = "Option::is_none")]
	pub latency_ms: Option<u64>,
	#[serde(skip_serializing_if = "Option::is_none")]
	pub backend:    Option<&'static str>,
}

#[derive(Debug, Clone, Serialize)]
pub struct Checks {
	pub database: Check,
	pub cache:    Check,
	pub draining: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct Readiness {
	pub status: &'static str,
	pub checks: Checks,
}

impl Readiness {
	pub fn is_ready(&self) -> bool {
		!self.checks.draining && self.checks.database.status.is_healthy() && self.checks.cache.status.is_healthy()
	}
}

pub async fn live_handler() -> Response {
	no_store((StatusCode::OK, Json(serde_json::json!({ "status": "ok" }))).into_response())
}

pub async fn ready_handler(State(state): State<AppState>) -> Response {
	let readiness = readiness(&state).await;
	let status = if readiness.is_ready() { StatusCode::OK } else { StatusCode::SERVICE_UNAVAILABLE };
	no_store((status, Json(readiness)).into_response())
}

/// Run every check concurrently.
pub async fn readiness(state: &AppState) -> Readiness {
	let database = async {
		match state.pool.as_ref() {
			None => Check { status: CheckStatus::Disabled, latency_ms: None, backend: None },
			Some(pool) => {
				timed("database", async { sqlx::query("SELECT 1").execute(pool).await.map(|_| ()) }).await
			}
		}
	};
	let cache = async {
		let mut check = timed("cache", state.cache.ping()).await;
		check.backend = Some(state.cache.kind());
		check
	};
	let (database, cache) = tokio::join!(database, cache);
	let draining = state.shutdown.is_shutting_down();

	let mut readiness = Readiness { status: "", checks: Checks { database, cache, draining } };
	readiness.status = if readiness.is_ready() { "ready" } else { "not_ready" };
	readiness
}

async fn timed<E: std::fmt::Display>(name: &'static str, probe: impl std::future::Future<Output = Result<(), E>>) -> Check {
	let started = Instant::now();
	let status = match tokio::time::timeout(CHECK_TIMEOUT, probe).await {
		Ok(Ok(())) => CheckStatus::Ok,
		Ok(Err(error)) => {
			warn!(check = name, %error, "Readiness check failed.");
			CheckStatus::Error
		}
		Err(_) => {
			warn!(check = name, timeout = ?CHECK_TIMEOUT, "Readiness check timed out.");
			CheckStatus::Timeout
		}
	};
	Check { status, latency_ms: Some(started.elapsed().as_millis() as u64), backend: None }
}

fn no_store(mut response: Response) -> Response {
	response.headers_mut().insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
	response
}

#[cfg(test)]
mod tests {
	use axum::http::StatusCode;
	use sqlx::postgres::PgPoolOptions;
	use sqlx::PgPool;

	use crate::app_state::AppState;
	use crate::cache::{Cache, InMemoryCache};
	use crate::providers::ProviderRegistry;
	use crate::test_support::get_json;

	fn state(pool: Option<PgPool>) -> AppState {
		AppState::new(pool, Cache::InMemory(InMemoryCache::new()), ProviderRegistry::from_providers(vec![]))
	}

	#[tokio::test]
	async fn live_answers_without_dependencies() {
		let (status, body) = get_json(state(None), "/health/live").await;
		assert_eq!(status, StatusCode::OK);
		assert_eq!(body["status"], "ok");
	}

	#[tokio::test]
	async fn ready_without_a_database_reports_it_disabled() {
		let (status, body) = get_json(state(None), "/health/ready").await;
		assert_eq!(status, StatusCode::OK, "{body}");
		assert_eq!(body["status"], "ready");
		assert_eq!(body["checks"]["database"]["status"], "disabled");
		assert_eq!(body["checks"]["cache"]["status"], "ok");
		assert_eq!(body["checks"]["cache"]["backend"], "in-memory");
		assert_eq!(body["checks"]["draining"], false);
	}

	#[tokio::test]
	async fn ready_fails_while_draining() {
		let state = state(None);
		state.shutdown.trigger();
		let (status, body) = get_json(state, "/health/ready").await;
		assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
		assert_eq!(body["status"], "not_ready");
		assert_eq!(body["checks"]["draining"], true);
	}

	#[tokio::test]
	async fn ready_fails_when_the_database_is_unreachable() {
		// Nothing listens on port 1: the probe errors (or times out) fast.
		let pool = PgPoolOptions::new()
			.acquire_timeout(std::time::Duration::from_millis(500))
			.connect_lazy("postgres://nobody:nothing@127.0.0.1:1/none")
			.unwrap();
		let (status, body) = get_json(state(Some(pool)), "/health/ready").await;
		assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{body}");
		assert_ne!(body["checks"]["database"]["status"], "ok");
		assert!(body["checks"]["database"].get("error").is_none(), "causes are never exposed");
	}

	#[sqlx::test(migrations = "./migrations")]
	#[ignore = "requires Postgres (DATABASE_URL)"]
	async fn ready_with_a_reachable_database(pool: PgPool) {
		let (status, body) = get_json(state(Some(pool)), "/health/ready").await;
		assert_eq!(status, StatusCode::OK, "{body}");
		assert_eq!(body["checks"]["database"]["status"], "ok");
		assert!(body["checks"]["database"]["latency_ms"].is_u64());
	}
}
