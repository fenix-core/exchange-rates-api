// src/error.rs
//
// AppError + IntoResponse for RFC 7807 (problem+json) responses.
// See .ai/specs/01-framework.md "Manejo de errores" for full spec.

use axum::{
	http::StatusCode,
	response::{IntoResponse, Response},
	Json,
};
use serde_json::json;

#[derive(thiserror::Error, Debug)]
pub enum AppError {
	#[error("not found: {0}")]
	NotFound(String),

	#[error("upstream provider failed: {0}")]
	Upstream(String),
}

impl IntoResponse for AppError {
	fn into_response(self) -> Response {
		let (status, type_uri, title, detail) = match &self {
			AppError::NotFound(d) => (
				StatusCode::NOT_FOUND,
				"not-found",
				"Not Found",
				d.clone(),
			),
			AppError::Upstream(d) => (
				StatusCode::BAD_GATEWAY,
				"upstream-error",
				"Upstream Provider Error",
				d.clone(),
			),
		};

		let body = Json(json!({
			"type": format!("https://api.dolaraldia.com/errors/{type_uri}"),
			"title": title,
			"status": status.as_u16(),
			"detail": detail,
		}));

		let mut resp = (status, body).into_response();
		resp.headers_mut().insert(
			"content-type",
			"application/problem+json".parse().unwrap(),
		);
		resp
	}
}
