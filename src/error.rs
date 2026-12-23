// src/error.rs
//
// AppError + IntoResponse for RFC 7807 (problem+json) responses.
// See .ai/specs/01-framework.md "Manejo de errores" for full spec.

use axum::{
	http::StatusCode,
	response::{IntoResponse, Response},
	Json,
};
use serde_json::{json, Value as JsonValue};

const DEFAULT_PROBLEM_BASE_URL: &str = "https://api.dolaraldia.com/errors";
static PROBLEM_BASE_URL: std::sync::OnceLock<String> = std::sync::OnceLock::new();

/// Prefix of every problem `type` URI (`PROBLEM_TYPE_BASE_URL`). Set once at
/// startup; later calls are ignored.
pub fn set_problem_base_url(url: impl Into<String>) {
	let _ = PROBLEM_BASE_URL.set(url.into());
}

fn problem_base_url() -> &'static str {
	PROBLEM_BASE_URL.get().map_or(DEFAULT_PROBLEM_BASE_URL, String::as_str)
}

#[derive(thiserror::Error, Debug)]
pub enum AppError {
	#[error("not found: {0}")]
	NotFound(String),

	#[error("upstream provider failed: {0}")]
	Upstream(String),

	/// 400 with a specific problem `type` slug (e.g. `invalid-query`,
	/// `native-format-header-mismatch`) and optional machine-readable
	/// extension members merged into the body.
	#[error("bad request ({problem_type}): {detail}")]
	BadRequest {
		problem_type: &'static str,
		detail:       String,
		extensions:   Option<JsonValue>,
	},

	#[error("unauthorized")]
	Unauthorized,

	/// Authenticated but not allowed (suspended account, scope, country).
	#[error("forbidden: {0}")]
	Forbidden(String),

	/// The resource already exists (e.g. an email already registered).
	#[error("conflict: {0}")]
	Conflict(String),

	/// Quota or rate limit exceeded; `retry_after` seconds go to the
	/// `Retry-After` header.
	#[error("too many requests: {detail}")]
	TooManyRequests { detail: String, retry_after: u64 },

	#[error("internal error: {0}")]
	Internal(String),
}

impl AppError {
	pub fn bad_request(problem_type: &'static str, detail: impl Into<String>) -> Self {
		Self::BadRequest { problem_type, detail: detail.into(), extensions: None }
	}
}

impl IntoResponse for AppError {
	fn into_response(self) -> Response {
		let mut retry_after_header: Option<u64> = None;
		let (status, type_uri, title, detail, extensions) = match self {
			AppError::NotFound(detail) => (StatusCode::NOT_FOUND, "not-found", "Not Found", detail, None),
			AppError::Upstream(detail) => (
				StatusCode::BAD_GATEWAY,
				"upstream-error",
				"Upstream Provider Error",
				detail,
				None,
			),
			AppError::BadRequest { problem_type, detail, extensions } => {
				(StatusCode::BAD_REQUEST, problem_type, "Bad Request", detail, extensions)
			}
			AppError::Unauthorized => (
				StatusCode::UNAUTHORIZED,
				"unauthorized",
				"Unauthorized",
				"missing or invalid credentials".to_string(),
				None,
			),
			AppError::Forbidden(detail) => (StatusCode::FORBIDDEN, "forbidden", "Forbidden", detail, None),
			AppError::Conflict(detail) => (StatusCode::CONFLICT, "conflict", "Conflict", detail, None),
			AppError::TooManyRequests { detail, retry_after } => {
				retry_after_header = Some(retry_after);
				(StatusCode::TOO_MANY_REQUESTS, "too-many-requests", "Too Many Requests", detail, None)
			}
			AppError::Internal(detail) => {
				// Log the cause, never leak it to the client.
				tracing::error!(%detail, "Internal error");
				(
					StatusCode::INTERNAL_SERVER_ERROR,
					"internal-error",
					"Internal Server Error",
					"unexpected error — see server logs".to_string(),
					None,
				)
			}
		};

		let mut body = json!({
			"type": format!("{}/{type_uri}", problem_base_url()),
			"title": title,
			"status": status.as_u16(),
			"detail": detail,
		});
		if let (Some(JsonValue::Object(members)), Some(object)) = (extensions, body.as_object_mut()) {
			object.extend(members);
		}

		let mut resp = (status, Json(body)).into_response();
		resp.headers_mut().insert(
			"content-type",
			"application/problem+json".parse().unwrap(),
		);
		if let Some(seconds) = retry_after_header {
			resp.headers_mut().insert("retry-after", seconds.into());
		}
		if status == StatusCode::UNAUTHORIZED {
			resp.headers_mut().insert("www-authenticate", "Bearer".parse().unwrap());
		}
		resp
	}
}

impl From<sqlx::Error> for AppError {
	fn from(error: sqlx::Error) -> Self {
		AppError::Internal(format!("database error: {error}"))
	}
}
