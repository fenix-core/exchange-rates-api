// src/providers/ar/bcra.rs
//
// Banco Central de la República Argentina — "Tipo de cambio mayorista de
// referencia" (Comunicación "A" 3500), ARS per USD.
//
// Source: BCRA public statistics API v4 (no key), monetary variable 5:
//   GET https://api.bcra.gob.ar/estadisticas/v4.0/monetarias/5?desde=YYYY-MM-DD&hasta=YYYY-MM-DD
//   {"status":200,"results":[{"idVariable":5,"detalle":[{"fecha":"2026-10-02","valor":1523.0868}, …]}]}
//
// The same series is the official historical file `com3500.xls`, imported
// through the native format `ar_bcra` / `v1` — live and bulk data line up
// (same value, same `published_at` = date at 00:00 Buenos Aires).
//
// Each fetch asks for the last `LOOKBACK_DAYS` so a missed day is back-filled
// on the next run; inserts are idempotent.

use std::time::Duration;

use async_trait::async_trait;
use chrono::{DateTime, Duration as ChronoDuration, NaiveDate, NaiveTime, TimeZone, Utc};
use chrono_tz::Tz;
use reqwest::Client;
use serde::Deserialize;
use serde_json::{json, value::RawValue};

use crate::providers::{TradeSide, 
	http, latest_rates_unchanged, rate_source_hash, BulkSource, CurrencyCode, ExchangeProvider, FetchContext,
	ProviderError, ProviderKind, ProviderMetadata, RawRate, ScheduleHint,
};

pub const CODE: &str = "ar_bcra";
const ENDPOINT: &str = "https://api.bcra.gob.ar/estadisticas/v4.0/monetarias/5";
const VARIABLE_ID: i64 = 5;
const TIMEZONE: Tz = chrono_tz::America::Argentina::Buenos_Aires;
const LOOKBACK_DAYS: i64 = 10;
const TIMEOUT: Duration = Duration::from_secs(20);

pub struct BcraProvider {
	client:   Client,
	endpoint: String,
}

impl BcraProvider {
	pub fn new() -> Self {
		Self::with_endpoint(ENDPOINT)
	}

	/// Point at another server (tests).
	pub fn with_endpoint(endpoint: impl Into<String>) -> Self {
		Self { client: http::build_client(TIMEOUT), endpoint: endpoint.into() }
	}
}

impl Default for BcraProvider {
	fn default() -> Self {
		Self::new()
	}
}

#[derive(Deserialize)]
struct ApiResponse {
	#[serde(default)]
	results: Vec<Variable>,
}

#[derive(Deserialize)]
struct Variable {
	#[serde(rename = "idVariable")]
	id_variable: i64,
	#[serde(default)]
	detalle:     Vec<Point>,
}

#[derive(Deserialize)]
struct Point {
	fecha: String,
	valor: Box<RawValue>,
}

/// Parse the API body into one `RawRate` per published day.
fn parse_response(body: &str) -> Result<Vec<RawRate>, ProviderError> {
	let response: ApiResponse = serde_json::from_str(body)
		.map_err(|error| ProviderError::Parse(format!("BCRA body is not the expected JSON: {error}")))?;
	let variable = response
		.results
		.into_iter()
		.find(|variable| variable.id_variable == VARIABLE_ID)
		.ok_or(ProviderError::NotFound)?;

	let mut rates = Vec::with_capacity(variable.detalle.len());
	for point in variable.detalle {
		let date = NaiveDate::parse_from_str(&point.fecha, "%Y-%m-%d")
			.map_err(|error| ProviderError::SchemaChanged(format!("BCRA `fecha` `{}`: {error}", point.fecha)))?;
		let rate = http::decimal_from_raw(&point.valor)?;
		let published_at = local_midnight(date);
		rates.push(RawRate {
			trade_side: TradeSide::Mid,
			currency: "USD".to_string(),
			inverted_rate: None,
			source_hash: rate_source_hash("USD", rate, published_at),
			raw: json!({ "fecha": point.fecha, "valor": point.valor.get(), "idVariable": VARIABLE_ID }),
			rate,
			published_at,
		});
	}
	Ok(rates)
}

fn local_midnight(date: NaiveDate) -> DateTime<Utc> {
	TIMEZONE
		.from_local_datetime(&date.and_time(NaiveTime::MIN))
		.earliest()
		.expect("Buenos Aires has no DST gaps at midnight")
		.with_timezone(&Utc)
}

#[async_trait]
impl ExchangeProvider for BcraProvider {
	fn metadata(&self) -> ProviderMetadata {
		ProviderMetadata {
			code:          CODE.to_string(),
			slug:          "bcra".to_string(),
			display_name:  "BCRA".to_string(),
			name:          "Banco Central de la República Argentina".to_string(),
			description:   "Official wholesale reference rate (Comunicación A 3500) from the Central Bank of Argentina."
				.to_string(),
			country_code:  "AR".to_string(),
			kind:          ProviderKind::CentralBank,
			base_currency: "ARS".to_string(),
			base_url:      Some("https://www.bcra.gob.ar/".to_string()),
		}
	}

	fn supported_currencies(&self) -> Vec<CurrencyCode> {
		vec!["USD".to_string()]
	}

	fn schedule_hint(&self) -> ScheduleHint {
		ScheduleHint { cron: "0 0 18 * * MON-FRI".to_string(), timezone: TIMEZONE.name().to_string() }
	}

	async fn fetch(&self, ctx: &FetchContext) -> Result<Vec<RawRate>, ProviderError> {
		let today = ctx.now.with_timezone(&TIMEZONE).date_naive();
		let since = today - ChronoDuration::days(LOOKBACK_DAYS);
		let response = self
			.client
			.get(&self.endpoint)
			.timeout(ctx.timeout.min(TIMEOUT))
			.query(&[("desde", since.to_string()), ("hasta", today.to_string())])
			.send()
			.await?;
		http::check_status(response.status(), response.headers())?;
		let body = response.text().await?;

		let rates = parse_response(&body)?;
		if rates.is_empty() {
			return Err(ProviderError::NotFound);
		}
		if latest_rates_unchanged(&rates, &ctx.previous_hashes) {
			return Err(ProviderError::NoChange);
		}
		Ok(rates)
	}

	fn parse_bulk(&self, _source: BulkSource) -> Result<Vec<RawRate>, ProviderError> {
		Err(ProviderError::InvalidBulkFormat(
			"use the native importer (`format=native`, version `v1` = com3500.xls)".to_string(),
		))
	}
}

#[cfg(test)]
mod tests {
	use std::collections::HashMap;
	use std::str::FromStr;

	use axum::http::StatusCode;
	use rust_decimal::Decimal;

	use super::*;
	use crate::providers::mock_http;

	/// Captured from the live API on 2026-10-02.
	const LIVE_SAMPLE: &str = r#"{"status":200,"metadata":{"resultset":{"count":3,"offset":0,"limit":1000}},"results":[{"idVariable":5,"detalle":[{"fecha":"2026-10-02","valor":1523.08680000000},{"fecha":"2026-10-01","valor":1523.22540000000},{"fecha":"2026-09-30","valor":1517.52090000000}]}]}"#;

	fn context() -> FetchContext {
		FetchContext::new(Duration::from_secs(5), "test")
	}

	#[test]
	fn parses_live_sample_exactly() {
		let rates = parse_response(LIVE_SAMPLE).unwrap();
		assert_eq!(rates.len(), 3);
		assert_eq!(rates[0].currency, "USD");
		assert_eq!(rates[0].rate, Decimal::from_str("1523.0868").unwrap());
		assert_eq!(rates[0].rate.to_string(), "1523.08680000000", "literal digits preserved");
		assert_eq!(rates[0].published_at.to_rfc3339(), "2026-10-02T03:00:00+00:00");
	}

	#[test]
	fn rejects_unexpected_payloads() {
		assert!(matches!(parse_response("<html>blocked</html>"), Err(ProviderError::Parse(_))));
		assert!(matches!(parse_response(r#"{"results":[{"idVariable":4,"detalle":[]}]}"#), Err(ProviderError::NotFound)));
		assert!(matches!(
			parse_response(r#"{"results":[{"idVariable":5,"detalle":[{"fecha":"02/10/2026","valor":1}]}]}"#),
			Err(ProviderError::SchemaChanged(_))
		));
	}

	#[tokio::test]
	async fn fetch_queries_the_lookback_window() {
		let (url, recorded) = mock_http::serve(StatusCode::OK, LIVE_SAMPLE, vec![]).await;
		let provider = BcraProvider::with_endpoint(format!("{url}/estadisticas/v4.0/monetarias/5"));
		let mut ctx = context();
		ctx.now = DateTime::parse_from_rfc3339("2026-10-02T20:00:00Z").unwrap().with_timezone(&Utc);

		let rates = provider.fetch(&ctx).await.unwrap();
		assert_eq!(rates.len(), 3);
		let request = recorded.lock().unwrap().clone().unwrap();
		assert_eq!(request.path_and_query, "/estadisticas/v4.0/monetarias/5?desde=2026-09-22&hasta=2026-10-02");
		assert!(request.headers["user-agent"].to_str().unwrap().starts_with("Mozilla/5.0"));
	}

	#[tokio::test]
	async fn fetch_reports_no_change_when_latest_hash_is_stored() {
		let (url, _) = mock_http::serve(StatusCode::OK, LIVE_SAMPLE, vec![]).await;
		let provider = BcraProvider::with_endpoint(url);
		let latest = &parse_response(LIVE_SAMPLE).unwrap()[0];
		let mut ctx = context();
		ctx.previous_hashes = HashMap::from([("USD".to_string(), latest.source_hash.clone())]);
		assert!(matches!(provider.fetch(&ctx).await, Err(ProviderError::NoChange)));
	}

	#[tokio::test]
	async fn fetch_maps_rate_limit_and_waf_block() {
		let (url, _) = mock_http::serve(StatusCode::TOO_MANY_REQUESTS, "", vec![("retry-after", "30")]).await;
		assert!(matches!(
			BcraProvider::with_endpoint(url).fetch(&context()).await,
			Err(ProviderError::RateLimited { retry_after_s: 30 })
		));

		let (url, _) = mock_http::serve(StatusCode::FORBIDDEN, "denied", vec![]).await;
		assert!(matches!(BcraProvider::with_endpoint(url).fetch(&context()).await, Err(ProviderError::SchemaChanged(_))));
	}

	#[tokio::test]
	async fn fetch_with_empty_window_is_not_found() {
		let (url, _) = mock_http::serve(StatusCode::OK, r#"{"results":[{"idVariable":5,"detalle":[]}]}"#, vec![]).await;
		assert!(matches!(BcraProvider::with_endpoint(url).fetch(&context()).await, Err(ProviderError::NotFound)));
	}

	/// Real upstream call; opt-in with `LIVE_PROVIDER_TESTS=1` so CI never
	/// depends on third-party availability.
	#[tokio::test]
	async fn live_fetch() {
		if std::env::var("LIVE_PROVIDER_TESTS").as_deref() != Ok("1") {
			return;
		}
		let rates = BcraProvider::new().fetch(&FetchContext::new(Duration::from_secs(20), "test")).await.unwrap();
		assert!(!rates.is_empty());
		assert!(rates.iter().all(|rate| rate.rate > rust_decimal::Decimal::ZERO));
		println!("BCRA live: {:?}", rates.iter().map(|rate| (rate.published_at.to_rfc3339(), rate.rate.to_string())).collect::<Vec<_>>());
	}
}
