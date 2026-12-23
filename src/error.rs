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

	/// Status 500: `context` says what was being done and `source` keeps
	/// the original error, so the log carries the whole cause chain.
	/// Neither reaches the client.
	#[error("internal error: {context}")]
	Internal {
		context: String,
		#[source]
		source:  Option<BoxError>,
	},
}

pub type BoxError = Box<dyn std::error::Error + Send + Sync + 'static>;

impl AppError {
	/// 500 without an underlying error (an invariant or missing setting).
	pub fn internal(context: impl Into<String>) -> Self {
		Self::Internal { context: context.into(), source: None }
	}

	/// 500 caused by `source`, kept for the log.
	pub fn internal_from(context: impl Into<String>, source: impl Into<BoxError>) -> Self {
		Self::Internal { context: context.into(), source: Some(source.into()) }
	}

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
			AppError::Internal { context, source } => {
				// Log the whole cause chain, never leak it to the client.
				let causes = cause_chain(source.as_deref());
				tracing::error!(%context, %causes, "Internal error");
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
		AppError::internal_from("database error", error)
	}
}

/// `source: cause: cause…`, or empty without a source.
fn cause_chain(source: Option<&(dyn std::error::Error + Send + Sync + 'static)>) -> String {
	let mut causes = Vec::new();
	let mut current: Option<&(dyn std::error::Error + 'static)> = source.map(|error| error as _);
	while let Some(error) = current {
		causes.push(error.to_string());
		current = error.source();
	}
	causes.join(": ")
}

/// `result.internal("what was being done")` → `AppError::Internal` keeping
/// the error as its source.
pub trait InternalContext<T> {
	fn internal(self, context: &str) -> Result<T, AppError>;
}

impl<T, E> InternalContext<T> for Result<T, E>
where
	E: Into<BoxError>,
{
	fn internal(self, context: &str) -> Result<T, AppError> {
		self.map_err(|error| AppError::internal_from(context, error))
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	#[derive(Debug, thiserror::Error)]
	#[error("outer")]
	struct Outer(#[source] std::io::Error);

	#[test]
	fn internal_keeps_the_cause_chain() {
		let result: Result<(), Outer> = Err(Outer(std::io::Error::other("disk full")));
		let error = result.internal("write spool file").unwrap_err();
		assert_eq!(error.to_string(), "internal error: write spool file");
		let AppError::Internal { source, .. } = &error else { panic!("not internal") };
		assert_eq!(cause_chain(source.as_deref()), "outer: disk full");
		assert!(std::error::Error::source(&error).is_some());
	}

	#[tokio::test]
	async fn internal_response_hides_the_cause() {
		let response = AppError::internal_from("database error", std::io::Error::other("password=secret")).into_response();
		assert_eq!(response.status(), StatusCode::INTERNAL_SERVER_ERROR);
		let body = axum::body::to_bytes(response.into_body(), usize::MAX).await.unwrap();
		let text = String::from_utf8(body.to_vec()).unwrap();
		assert!(!text.contains("secret") && !text.contains("database"), "{text}");
	}
}
