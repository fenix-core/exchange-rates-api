// src/v1/conditional.rs
//
// Conditional GET for public JSON responses (ADR 0013, stage 1): every
// response carries a weak `ETag` over its body and `Cache-Control: public,
// max-age=N`; a request whose `If-None-Match` matches gets `304 Not
// Modified` with no body. This is the baseline "notification" channel for
// clients that can only poll — PHP plugins on shared hosting, on-premise
// ERPs — making each poll nearly free.
//
// `max-age` is capped by the next validity switch the body announces
// (`next_valid_from` of the rate in force, `valid_from` of a next rate), so
// a cache never serves a rate after it stops being the right answer.

use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::time::Duration;

use axum::http::header::{CACHE_CONTROL, CONTENT_TYPE, ETAG, IF_NONE_MATCH};
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use chrono::{DateTime, Utc};
use serde::Serialize;
use serde_json::Value as JsonValue;

use crate::error::AppError;

/// Default `max-age` for rate endpoints (spec 04 "Caching HTTP").
pub const RATES_MAX_AGE: Duration = Duration::from_secs(60);

/// Serialize `body` and answer `200` with `ETag` + `Cache-Control`, or `304`
/// when `If-None-Match` already names this `ETag`.
pub fn json_with_etag<T: Serialize>(request_headers: &HeaderMap, body: &T, max_age: Duration) -> Result<Response, AppError> {
	let bytes = serde_json::to_vec(body).map_err(|error| AppError::Internal(format!("encode response: {error}")))?;
	let cache_control = format!("public, max-age={}", max_age.as_secs());
	Ok(bytes_with_etag(request_headers, bytes, "application/json", &cache_control))
}

/// Same contract as [`json_with_etag`] for an already-encoded body with its
/// own `Content-Type` and `Cache-Control` (the widget's HTML and its
/// `stale-while-revalidate` policy).
pub fn bytes_with_etag(
	request_headers: &HeaderMap,
	bytes:           Vec<u8>,
	content_type:    &'static str,
	cache_control:   &str,
) -> Response {
	let etag = weak_etag(&bytes);
	let mut response = if if_none_match_hits(request_headers, &etag) {
		StatusCode::NOT_MODIFIED.into_response()
	} else {
		let mut response = (StatusCode::OK, bytes).into_response();
		response.headers_mut().insert(CONTENT_TYPE, HeaderValue::from_static(content_type));
		response
	};
	let headers = response.headers_mut();
	headers.insert(ETAG, HeaderValue::from_str(&etag).expect("hex etag is a valid header"));
	headers.insert(CACHE_CONTROL, HeaderValue::from_str(cache_control).expect("ascii header"));
	response
}

/// `max-age` for a rate payload: [`RATES_MAX_AGE`], shortened to the
/// earliest validity boundary found in it (`next_valid_from`, or a
/// `valid_from` still in the future). Works on a single rate or a list.
pub fn max_age_for_rates(body: &JsonValue, now: DateTime<Utc>) -> Duration {
	max_age_until_boundary(body, now, RATES_MAX_AGE)
}

/// `default_max_age` shortened to the earliest validity boundary ahead in
/// `body` (see [`max_age_for_rates`]).
pub fn max_age_until_boundary(body: &JsonValue, now: DateTime<Utc>, default_max_age: Duration) -> Duration {
	let mut boundaries = Vec::new();
	collect_boundaries(body, &mut boundaries);
	boundaries
		.into_iter()
		.filter(|instant| *instant > now)
		.filter_map(|instant| (instant - now).to_std().ok())
		.fold(default_max_age, Duration::min)
}

fn collect_boundaries(value: &JsonValue, out: &mut Vec<DateTime<Utc>>) {
	match value {
		JsonValue::Object(object) => {
			for key in ["next_valid_from", "valid_from"] {
				if let Some(instant) = object
					.get(key)
					.and_then(JsonValue::as_str)
					.and_then(|text| DateTime::parse_from_rfc3339(text).ok())
				{
					out.push(instant.with_timezone(&Utc));
				}
			}
			object.values().for_each(|child| collect_boundaries(child, out));
		}
		JsonValue::Array(items) => items.iter().for_each(|child| collect_boundaries(child, out)),
		_ => {}
	}
}

fn weak_etag(bytes: &[u8]) -> String {
	// SipHash with fixed keys: stable for a given binary, so every replica
	// computes the same ETag for the same body.
	let mut hasher = DefaultHasher::new();
	bytes.hash(&mut hasher);
	format!("W/\"{:016x}\"", hasher.finish())
}

fn if_none_match_hits(headers: &HeaderMap, etag: &str) -> bool {
	headers
		.get_all(IF_NONE_MATCH)
		.iter()
		.filter_map(|value| value.to_str().ok())
		.flat_map(|value| value.split(','))
		.map(str::trim)
		.any(|candidate| candidate == "*" || candidate == etag || weak_compare(candidate, etag))
}

/// RFC 7232 weak comparison: `W/"x"` matches `"x"`.
fn weak_compare(candidate: &str, etag: &str) -> bool {
	candidate.trim_start_matches("W/") == etag.trim_start_matches("W/")
}

#[cfg(test)]
mod tests {
	use serde_json::json;

	use super::*;

	fn at(rfc3339: &str) -> DateTime<Utc> {
		DateTime::parse_from_rfc3339(rfc3339).unwrap().with_timezone(&Utc)
	}

	#[test]
	fn second_request_with_the_etag_is_not_modified() {
		let body = json!({"rate": "1"});
		let first = json_with_etag(&HeaderMap::new(), &body, RATES_MAX_AGE).unwrap();
		assert_eq!(first.status(), StatusCode::OK);
		let etag = first.headers()[ETAG].clone();
		assert_eq!(first.headers()[CACHE_CONTROL], "public, max-age=60");

		let mut headers = HeaderMap::new();
		headers.insert(IF_NONE_MATCH, etag.clone());
		let second = json_with_etag(&headers, &body, RATES_MAX_AGE).unwrap();
		assert_eq!(second.status(), StatusCode::NOT_MODIFIED);
		assert_eq!(second.headers()[ETAG], etag);

		let changed = json_with_etag(&headers, &json!({"rate": "2"}), RATES_MAX_AGE).unwrap();
		assert_eq!(changed.status(), StatusCode::OK, "new body → new ETag");
	}

	#[test]
	fn if_none_match_lists_star_and_weak_comparison() {
		let etag = weak_etag(b"x");
		let mut headers = HeaderMap::new();
		headers.insert(IF_NONE_MATCH, HeaderValue::from_str(&format!("\"nope\", {}", etag.trim_start_matches("W/"))).unwrap());
		assert!(if_none_match_hits(&headers, &etag));
		headers.insert(IF_NONE_MATCH, HeaderValue::from_static("*"));
		assert!(if_none_match_hits(&headers, &etag));
	}

	#[test]
	fn max_age_stops_at_the_next_validity_switch() {
		let now = at("2026-10-05T11:59:30Z");
		let current = json!({"valid_from": "2026-10-02T12:00:00+00:00", "next_valid_from": "2026-10-05T12:00:00+00:00"});
		assert_eq!(max_age_for_rates(&current, now), Duration::from_secs(30));

		let list = json!({"rates": {"USD": {"valid_from": "2026-10-01T12:00:00+00:00"}}});
		assert_eq!(max_age_for_rates(&list, now), RATES_MAX_AGE, "no boundary ahead");
	}
}
