// src/providers/http.rs
//
// HTTP plumbing shared by the providers that call JSON APIs: one `reqwest`
// client for the whole process (one connection pool and TLS config; each
// request sets its own timeout), a single place that maps upstream status
// codes onto `ProviderError` (so the scheduler's retry policy sees the same
// semantics everywhere), and exact decimal decoding of JSON numbers.

use std::str::FromStr;
use std::sync::OnceLock;
use std::time::Duration;

use reqwest::header::{HeaderMap, RETRY_AFTER};
use reqwest::{Client, StatusCode};
use rust_decimal::Decimal;
use serde_json::value::RawValue;

use super::ProviderError;

/// Browser-like user agent. Several public APIs (and their WAFs) treat the
/// default client UA as a bot.
pub const BROWSER_USER_AGENT: &str =
	"Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/124.0 Safari/537.36";

/// Fallback when a 429 carries no (or an unparseable) `Retry-After`.
const DEFAULT_RETRY_AFTER_S: u64 = 60;

/// Bound on establishing a connection; the whole request is bounded per call
/// with `RequestBuilder::timeout`.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

static SHARED_CLIENT: OnceLock<Client> = OnceLock::new();

/// Process-wide client. Cheap to clone (`Client` is an `Arc`). Callers MUST
/// set `.timeout(..)` on every request.
pub fn shared_client() -> Client {
	SHARED_CLIENT
		.get_or_init(|| {
			Client::builder()
				.user_agent(BROWSER_USER_AGENT)
				.connect_timeout(CONNECT_TIMEOUT)
				.pool_idle_timeout(Duration::from_secs(90))
				.build()
				.expect("reqwest client with static configuration")
		})
		.clone()
}

/// Map a non-success upstream status onto the provider error taxonomy:
///   * `429` → `RateLimited` (honouring `Retry-After` seconds),
///   * `403` → `SchemaChanged` — a WAF block needs a human, not retries,
///   * anything else non-2xx → `SchemaChanged` with the status code.
pub fn check_status(status: StatusCode, headers: &HeaderMap) -> Result<(), ProviderError> {
	if status.is_success() {
		return Ok(());
	}
	if status == StatusCode::TOO_MANY_REQUESTS {
		let retry_after_s = headers
			.get(RETRY_AFTER)
			.and_then(|value| value.to_str().ok())
			.and_then(|value| value.trim().parse::<u64>().ok())
			.unwrap_or(DEFAULT_RETRY_AFTER_S);
		return Err(ProviderError::RateLimited { retry_after_s });
	}
	if status == StatusCode::FORBIDDEN {
		return Err(ProviderError::SchemaChanged("HTTP 403 — upstream blocked the request (WAF?)".to_string()));
	}
	Err(ProviderError::SchemaChanged(format!("upstream returned HTTP {}", status.as_u16())))
}

/// Decode a JSON number or numeric string into `Decimal` from its literal
/// text — never through `f64` (ADR 0002). `1523.08680000000` stays exact.
pub fn decimal_from_raw(raw: &RawValue) -> Result<Decimal, ProviderError> {
	let text = raw.get().trim().trim_matches('"');
	Decimal::from_str(text)
		.or_else(|_| Decimal::from_scientific(text))
		.map_err(|error| ProviderError::Parse(format!("invalid decimal `{text}`: {error}")))
}

#[cfg(test)]
mod tests {
	use super::*;

	fn raw(json: &str) -> Box<RawValue> {
		RawValue::from_string(json.to_string()).unwrap()
	}

	#[test]
	fn decimals_are_exact() {
		assert_eq!(decimal_from_raw(&raw("1523.08680000000")).unwrap().to_string(), "1523.08680000000");
		assert_eq!(decimal_from_raw(&raw("\"3273.49\"")).unwrap().to_string(), "3273.49");
		assert_eq!(decimal_from_raw(&raw("1.5e3")).unwrap(), Decimal::from(1500));
		assert!(decimal_from_raw(&raw("\"N/E\"")).is_err());
	}

	#[test]
	fn status_mapping() {
		let mut headers = HeaderMap::new();
		assert!(check_status(StatusCode::OK, &headers).is_ok());
		assert!(matches!(
			check_status(StatusCode::TOO_MANY_REQUESTS, &headers),
			Err(ProviderError::RateLimited { retry_after_s: DEFAULT_RETRY_AFTER_S })
		));
		headers.insert(RETRY_AFTER, "17".parse().unwrap());
		assert!(matches!(
			check_status(StatusCode::TOO_MANY_REQUESTS, &headers),
			Err(ProviderError::RateLimited { retry_after_s: 17 })
		));
		assert!(matches!(check_status(StatusCode::FORBIDDEN, &headers), Err(ProviderError::SchemaChanged(message)) if message.contains("403")));
		assert!(matches!(check_status(StatusCode::BAD_GATEWAY, &headers), Err(ProviderError::SchemaChanged(message)) if message.contains("502")));
	}
}
