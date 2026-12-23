// src/v1/events.rs
//
// `GET /v1/events` — Server-Sent Events stream of rate events (ADR 0013
// stage 2, `sse` channel), for browsers (`EventSource`) and any client that
// prefers a held connection over polling.
//
// Query (all optional, comma-separated, empty = everything):
//   * `provider=ve_bcv,ar_bcra`  provider codes
//   * `country=ve`               country codes
//   * `currency=usd,eur`         quote currencies (drops currency-less events)
//   * `events=rate.published`    rate.published | rate.effective | provider.fetch_failed
//   * `last_event_id=<uuid>`     resume point when the header can't be set
//
// Each message: `id:` = event uuid, `event:` = event type, `data:` = the
// same JSON body a webhook receives. Reconnecting with `Last-Event-ID`
// replays what was missed (up to `SSE_REPLAY_HOURS`). Idle streams get a
// keep-alive comment every 15 s.
//
// An API key restricted to some providers / countries only sees those
// events (asking for others is 403). Open streams are capped per client IP
// and per replica (429). Behind nginx the response carries
// `X-Accel-Buffering: no` so events are not held in the proxy buffer.

use axum::extract::{Query, Request, State};
use axum::http::{header, HeaderValue};
use axum::response::sse::{KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use serde::Deserialize;
use uuid::Uuid;

use crate::app_state::AppState;
use crate::auth::access::KeyScope;
use crate::auth::rate_limit::client_ip;
use crate::error::AppError;
use crate::notifications::stream::{ConnectionRefused, EventFilter, KEEP_ALIVE};

#[derive(Debug, Default, Deserialize)]
pub struct EventsQuery {
	provider:      Option<String>,
	country:       Option<String>,
	currency:      Option<String>,
	events:        Option<String>,
	last_event_id: Option<String>,
}

pub async fn stream_events_handler(State(state): State<AppState>, request: Request) -> Result<Response, AppError> {
	let (Some(hub), Some(pool)) = (state.events.clone(), state.pool.clone()) else {
		return Err(AppError::NotFound("event stream not available".to_string()));
	};
	let Query(query) = Query::<EventsQuery>::try_from_uri(request.uri())
		.map_err(|error| AppError::bad_request("invalid-query", error.body_text()))?;

	let mut filter = EventFilter::parse(
		query.provider.as_deref(),
		query.country.as_deref(),
		query.currency.as_deref(),
		query.events.as_deref(),
	)
	.map_err(|detail| AppError::bad_request("invalid-query", detail))?;
	if let Some(scope) = request.extensions().get::<KeyScope>() {
		narrow(&mut filter.providers, scope.allowed_providers.as_deref(), "provider")?;
		narrow(&mut filter.countries, scope.allowed_countries.as_deref(), "country")?;
	}

	let last_event_id = request
		.headers()
		.get("last-event-id")
		.and_then(|value| value.to_str().ok())
		.map(str::to_string)
		.or(query.last_event_id)
		.filter(|value| !value.trim().is_empty())
		.map(|value| Uuid::parse_str(value.trim()))
		.transpose()
		.map_err(|_| AppError::bad_request("invalid-query", "`Last-Event-ID` must be an event id (uuid)"))?;

	let ip = client_ip(&request, state.rate_limits.trusted_proxy_hops);
	let guard = hub.connect(ip).map_err(|refused| AppError::TooManyRequests {
		detail:      match refused {
			ConnectionRefused::TooManyFromIp => {
				format!("at most {} open event streams per client", hub.config().max_per_ip)
			}
			ConnectionRefused::ReplicaFull => "event stream capacity reached; retry shortly".to_string(),
			ConnectionRefused::Closing => "this replica is shutting down; retry shortly".to_string(),
		},
		retry_after: match refused {
			ConnectionRefused::Closing => 1,
			_ => 30,
		},
	})?;

	let stream = hub.open(pool, filter, last_event_id, guard);
	let mut response = Sse::new(stream).keep_alive(KeepAlive::new().interval(KEEP_ALIVE)).into_response();
	response.headers_mut().insert("x-accel-buffering", HeaderValue::from_static("no"));
	response.headers_mut().insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache, no-transform"));
	Ok(response)
}

/// Restrict `requested` to what an API key allows: nothing requested →
/// everything allowed; anything outside the allowance → 403.
fn narrow(requested: &mut Vec<String>, allowed: Option<&[String]>, name: &str) -> Result<(), AppError> {
	let Some(allowed) = allowed else {
		return Ok(());
	};
	if requested.is_empty() {
		*requested = allowed.to_vec();
		return Ok(());
	}
	match requested.iter().find(|value| !allowed.iter().any(|entry| entry.eq_ignore_ascii_case(value))) {
		Some(denied) => Err(AppError::Forbidden(format!("API key not allowed for {name} `{denied}`"))),
		None => Ok(()),
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn narrowing_follows_the_key_allowance() {
		let allowed = vec!["ve_bcv".to_string()];
		let mut requested = vec![];
		narrow(&mut requested, Some(&allowed), "provider").unwrap();
		assert_eq!(requested, allowed, "empty request → only what the key allows");

		let mut requested = vec!["VE_BCV".to_string()];
		narrow(&mut requested, Some(&allowed), "provider").unwrap();

		let mut requested = vec!["ar_bcra".to_string()];
		assert!(matches!(narrow(&mut requested, Some(&allowed), "provider"), Err(AppError::Forbidden(_))));

		let mut requested = vec!["ar_bcra".to_string()];
		narrow(&mut requested, None, "provider").unwrap();
		assert_eq!(requested, vec!["ar_bcra"], "unrestricted key");
	}
}
