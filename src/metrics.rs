// src/metrics.rs
//
// Prometheus metrics. Off unless `METRICS_PORT` is set: then a recorder is
// installed and `GET /metrics` is served on that port only — never on the
// public API port, which the edge proxy routes in full. Keep the port on the
// internal network (no `ports:` mapping in compose).
//
// Without a recorder the `metrics` macros are no-ops, so instrumented code
// costs nothing when metrics are off.
//
// Labels stay low-cardinality: routes use the matched template
// (`/v1/{country}/{provider}`), never the raw path; providers and outcomes
// are bounded sets.

use std::time::Instant;

use axum::extract::{MatchedPath, Request};
use axum::middleware::Next;
use axum::response::Response;
use axum::routing::get;
use axum::Router;
use metrics::{counter, describe_counter, describe_gauge, describe_histogram, histogram, Unit};
use metrics_exporter_prometheus::{Matcher, PrometheusBuilder, PrometheusHandle};
use tracing::{info, warn};

use crate::config::Reader;
use crate::shutdown::Shutdown;

pub const HTTP_REQUESTS: &str = "http_requests_total";
pub const HTTP_DURATION: &str = "http_request_duration_seconds";
pub const CACHE_LOOKUPS: &str = "rates_cache_lookups_total";
pub const PROVIDER_FETCHES: &str = "provider_fetches_total";
pub const PROVIDER_FETCH_DURATION: &str = "provider_fetch_duration_seconds";
/// One upstream call (no retries), scheduled or live.
pub const PROVIDER_CALLS: &str = "provider_calls_total";
pub const PROVIDER_CALL_DURATION: &str = "provider_call_duration_seconds";
/// `1` while a provider's circuit breaker rejects calls.
pub const PROVIDER_CIRCUIT_OPEN: &str = "provider_circuit_open";
/// API-key requests rejected with 429, by the quota that ran out.
pub const QUOTA_EXCEEDED: &str = "quota_exceeded_total";
pub const EVENTS_DISPATCHED: &str = "notification_events_dispatched_total";
pub const WEBHOOK_DELIVERIES: &str = "webhook_deliveries_total";
pub const SSE_CONNECTIONS: &str = "sse_connections";

/// Request latency buckets (seconds): cache hits sit in the low ms, live
/// upstream fetches in seconds.
const HTTP_BUCKETS: &[f64] = &[0.005, 0.01, 0.025, 0.05, 0.1, 0.25, 0.5, 1.0, 2.5, 5.0, 10.0, 30.0];
/// Provider fetches include retries and back-off.
const FETCH_BUCKETS: &[f64] = &[0.25, 0.5, 1.0, 2.5, 5.0, 10.0, 30.0, 60.0, 120.0, 300.0];

/// `METRICS_PORT`: port of the internal `/metrics` listener. Unset = off.
pub fn read_port(reader: &mut Reader) -> Option<u16> {
	reader.string("METRICS_PORT")?;
	Some(reader.positive("METRICS_PORT", 9464))
}

/// Install the global recorder. Returns `None` (metrics stay off) when a
/// recorder is already installed or the bucket setup is rejected.
pub fn install() -> Option<PrometheusHandle> {
	let builder = PrometheusBuilder::new()
		.set_buckets_for_metric(Matcher::Full(HTTP_DURATION.to_string()), HTTP_BUCKETS)
		.and_then(|builder| builder.set_buckets_for_metric(Matcher::Full(PROVIDER_FETCH_DURATION.to_string()), FETCH_BUCKETS))
		.and_then(|builder| builder.set_buckets_for_metric(Matcher::Full(PROVIDER_CALL_DURATION.to_string()), HTTP_BUCKETS));
	let handle = match builder.map(PrometheusBuilder::install_recorder) {
		Ok(Ok(handle)) => handle,
		Ok(Err(error)) => {
			warn!(%error, "Could not install the metrics recorder — metrics off.");
			return None;
		}
		Err(error) => {
			warn!(%error, "Invalid metrics buckets — metrics off.");
			return None;
		}
	};
	describe();
	Some(handle)
}

fn describe() {
	describe_counter!(HTTP_REQUESTS, "HTTP requests by method, route template and status.");
	describe_histogram!(HTTP_DURATION, Unit::Seconds, "HTTP request latency by method, route template and status.");
	describe_counter!(CACHE_LOOKUPS, "Rates cache lookups by result (hit, miss, error).");
	describe_counter!(PROVIDER_FETCHES, "Scheduled provider fetches by provider and outcome.");
	describe_histogram!(PROVIDER_FETCH_DURATION, Unit::Seconds, "Scheduled provider fetch duration, retries included.");
	describe_counter!(
		QUOTA_EXCEEDED,
		"API-key requests rejected by quota (daily, monthly, key_daily, key_monthly)."
	);
	describe_counter!(EVENTS_DISPATCHED, "Outbox events fanned out to notification channels.");
	describe_counter!(WEBHOOK_DELIVERIES, "Webhook delivery attempts by result (delivered, retrying, dead_lettered).");
	describe_gauge!(SSE_CONNECTIONS, "Open event streams (GET /v1/events) on this replica.");
}

/// Serve `GET /metrics` on `port` until shutdown.
pub async fn serve(handle: PrometheusHandle, port: u16, shutdown: Shutdown) {
	let router = Router::new().route("/metrics", get(move || std::future::ready(handle.render())));
	let listener = match tokio::net::TcpListener::bind(("0.0.0.0", port)).await {
		Ok(listener) => listener,
		Err(error) => {
			warn!(port, %error, "Could not bind the metrics listener — metrics not served.");
			return;
		}
	};
	info!(port, "Metrics served on GET /metrics (internal port).");
	let stop = shutdown.clone();
	if let Err(error) = axum::serve(listener, router).with_graceful_shutdown(async move { stop.started().await }).await {
		warn!(%error, "Metrics listener stopped with an error.");
	}
}

/// Middleware: count and time every request by its route template.
/// Unmatched paths (404s) share one `route` label so scanners cannot blow
/// up the series count.
pub async fn track_http(request: Request, next: Next) -> Response {
	let started = Instant::now();
	let method = request.method().as_str().to_owned();
	let route = request
		.extensions()
		.get::<MatchedPath>()
		.map_or_else(|| "unmatched".to_owned(), |path| path.as_str().to_owned());

	let response = next.run(request).await;

	let status = response.status().as_u16().to_string();
	let labels = [("method", method), ("route", route), ("status", status)];
	counter!(HTTP_REQUESTS, &labels).increment(1);
	histogram!(HTTP_DURATION, &labels).record(started.elapsed().as_secs_f64());
	response
}

#[cfg(test)]
mod tests {
	use std::sync::OnceLock;

	use super::*;
	use crate::app_state::AppState;
	use crate::cache::{Cache, InMemoryCache};
	use crate::providers::ProviderRegistry;
	use crate::test_support::get_json;

	/// The recorder is process-global: install it once for every test.
	fn handle() -> &'static PrometheusHandle {
		static HANDLE: OnceLock<PrometheusHandle> = OnceLock::new();
		HANDLE.get_or_init(|| install().expect("no other recorder in the test binary"))
	}

	#[tokio::test]
	async fn requests_are_labelled_by_route_template() {
		let handle = handle();
		let state = AppState::new(None, Cache::InMemory(InMemoryCache::new()), ProviderRegistry::from_providers(vec![]));
		get_json(state.clone(), "/health/live").await;
		// Matches `/v1/{country}/{provider}`; the provider does not exist.
		get_json(state.clone(), "/v1/zz/metrics-probe").await;

		let rendered = handle.render();
		assert!(rendered.contains(r#"http_requests_total{method="GET",route="/health/live",status="200"}"#), "{rendered}");
		assert!(rendered.contains(r#"route="/v1/{country}/{provider}",status="404""#), "{rendered}");
		assert!(!rendered.contains("metrics-probe"), "raw paths never become labels");
		assert!(rendered.contains("http_request_duration_seconds_bucket"), "latency histogram, not summary");
	}

	#[tokio::test]
	async fn quota_rejections_are_counted_by_quota() {
		let handle = handle();
		let cache = Cache::InMemory(InMemoryCache::new());
		// `key_monthly` is not exceeded by any other test in this process.
		let context: crate::auth::extract::ApiKeyContext = serde_json::from_value(serde_json::json!({
			"api_keys_id": 7, "users_id": 3, "prefix": "abcdefgh", "scopes": ["read"],
			"allowed_providers": null, "allowed_countries": null, "expires_at": null,
			"user_daily_quota": null, "user_monthly_quota": null, "trial_ends_at": null,
			"key_daily_quota": null, "key_monthly_quota": 1, "key_hash": "x"
		}))
		.unwrap();
		let now = chrono::Utc::now();
		let series = r#"quota_exceeded_total{quota="key_monthly"}"#;

		assert!(crate::auth::quota::consume(&cache, &context, now).await.is_ok());
		assert!(!handle.render().contains(series), "allowed requests are not counted");
		assert!(crate::auth::quota::consume(&cache, &context, now).await.is_err());
		let rendered = handle.render();
		assert!(rendered.contains(&format!("{series} 1")), "{rendered}");
	}

	#[test]
	fn port_parsing() {
		use crate::config::MapSource;
		let read = |pairs: &[(&str, &str)]| {
			let source = MapSource::new(pairs);
			let mut reader = Reader::new(&source);
			let port = read_port(&mut reader);
			reader.finish().map(|_| port)
		};
		assert_eq!(read(&[]).unwrap(), None);
		assert_eq!(read(&[("METRICS_PORT", "")]).unwrap(), None);
		assert_eq!(read(&[("METRICS_PORT", " 9464 ")]).unwrap(), Some(9464));
		for invalid in ["0", "abc", "70000"] {
			assert!(read(&[("METRICS_PORT", invalid)]).is_err(), "`{invalid}`");
		}
	}
}
