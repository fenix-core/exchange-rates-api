// src/auth/access.rs
//
// Access policy of `/v1/*` (roadmap Fase 4): the public API stays open —
// the web and mobile clients consume it without credentials — and an API
// key is how a heavy or commercial consumer identifies itself:
//
//   * With `X-Api-Key`: the key must be valid (401), allowed for the
//     route's country / provider (403) and within its quotas (429). The
//     response carries `X-RateLimit-Limit|Remaining|Reset` when a limit
//     applies, and the request is recorded in `usage_counters`.
//   * Without it: per-IP rate limit (`RATE_LIMIT_ANON_PER_MIN`).
//
// When accounts are not configured (`JWT_SECRET` / DB missing) no key can
// exist, so the header is ignored and the request is treated as anonymous.

use axum::extract::{Request, State};
use axum::http::HeaderValue;
use axum::middleware::Next;
use axum::response::Response;
use chrono::Utc;

use super::extract::{authenticate_api_key, ApiKeyContext, API_KEY_HEADER};
use super::quota;
use super::rate_limit::{self, client_ip};
use crate::app_state::AppState;
use crate::error::AppError;

pub async fn v1_access(State(state): State<AppState>, request: Request, next: Next) -> Result<Response, AppError> {
	let raw_key = request.headers().get(API_KEY_HEADER).and_then(|value| value.to_str().ok()).map(str::to_string);
	let accounts_enabled = state.auth.is_some() && state.pool.is_some();

	let Some(raw_key) = raw_key.filter(|_| accounts_enabled) else {
		let ip = client_ip(&request, state.rate_limits.trusted_proxy_hops);
		rate_limit::check(&state.cache, "v1", ip, state.rate_limits.anonymous_per_minute).await?;
		return Ok(next.run(request).await);
	};

	let context = authenticate_api_key(&state, &raw_key).await?;
	let mut request = request;
	if is_event_stream(request.uri().path()) {
		// The stream spans providers: the handler narrows it to the key's
		// allowance instead of refusing the route.
		request.extensions_mut().insert(KeyScope {
			allowed_providers: context.allowed_providers.clone(),
			allowed_countries: context.allowed_countries.clone(),
		});
	} else {
		enforce_route_scope(&state, &context, request.uri().path())?;
	}
	let now = Utc::now();
	let status = quota::consume(&state.cache, &context, now).await?;
	state.usage.record(context.api_keys_id, now);

	let mut response = next.run(request).await;
	if let Some(status) = status {
		let headers = response.headers_mut();
		headers.insert("x-ratelimit-limit", HeaderValue::from(status.limit));
		headers.insert("x-ratelimit-remaining", HeaderValue::from(status.remaining.max(0)));
		headers.insert("x-ratelimit-reset", HeaderValue::from(status.reset_secs));
	}
	Ok(response)
}

/// Provider / country restrictions of the API key behind a `/v1/events`
/// request (request extension; absent for anonymous clients).
#[derive(Debug, Clone, Default)]
pub struct KeyScope {
	pub allowed_providers: Option<Vec<String>>,
	pub allowed_countries: Option<Vec<String>>,
}

fn is_event_stream(path: &str) -> bool {
	matches!(path.trim_end_matches('/'), "/v1/events")
}

/// Country / provider restrictions of the key, read from the route:
/// `/v1/{country}/{provider}/…` or `/v1/public/widget/{country}/{provider}`.
fn enforce_route_scope(state: &AppState, context: &ApiKeyContext, path: &str) -> Result<(), AppError> {
	let segments: Vec<&str> = path.trim_start_matches("/v1").split('/').filter(|segment| !segment.is_empty()).collect();
	let (country, slug) = match segments.as_slice() {
		["public", "widget", country, slug, ..] => (*country, Some(*slug)),
		[country, "holidays", ..] => (*country, None),
		[country, slug, ..] => (*country, Some(*slug)),
		[country] => (*country, None),
		[] => return Ok(()),
	};
	context.ensure_country_allowed(country)?;
	if let Some(slug) = slug {
		let code = state
			.provider_registry
			.find_by_route(country, slug)
			.map(|provider| provider.metadata().code)
			.unwrap_or_else(|| format!("{}_{}", country.to_lowercase(), slug.to_lowercase()));
		context.ensure_provider_allowed(&code)?;
	}
	Ok(())
}
