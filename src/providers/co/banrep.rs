// src/providers/co/banrep.rs
//
// Colombia — Tasa Representativa del Mercado (TRM), COP per USD. Certified
// daily by the Superintendencia Financiera and published by the Banco de la
// República; the open-data mirror is the "TRM histórica" dataset on
// datos.gov.co (Socrata, no key required):
//
//   GET https://www.datos.gov.co/resource/32sa-8pi3.json?$limit=10&$order=vigenciadesde DESC
//   [{"valor":"3273.49","unidad":"COP","vigenciadesde":"2026-10-03T00:00:00.000","vigenciahasta":"2026-10-05T00:00:00.000"}, …]
//
// `vigenciadesde` (local midnight, Bogotá) becomes `published_at`: like the
// BCV "fecha valor", it is the date the rate applies from, and the TRM for
// a weekend is published ahead of time. The CSV export of the same dataset
// is the native bulk format `co_banrep` / `v1`.

use std::time::Duration;

use async_trait::async_trait;
use chrono::{DateTime, NaiveDateTime, TimeZone, Utc};
use chrono_tz::Tz;
use reqwest::Client;
use serde::Deserialize;
use serde_json::json;

use crate::providers::{TradeSide, 
	http, latest_rates_unchanged, rate_source_hash, BulkSource, CurrencyCode, ExchangeProvider, FetchContext,
	ProviderError, ProviderKind, ProviderMetadata, RawRate, ScheduleHint,
};

pub const CODE: &str = "co_banrep";
const ENDPOINT: &str = "https://www.datos.gov.co/resource/32sa-8pi3.json";
const TIMEZONE: Tz = chrono_tz::America::Bogota;
const LOOKBACK_ROWS: &str = "10";
const TIMEOUT: Duration = Duration::from_secs(20);

pub struct BanrepProvider {
	client:   Client,
	endpoint: String,
}

impl BanrepProvider {
	pub fn new() -> Self {
		Self::with_endpoint(ENDPOINT)
	}

	/// Point at another server (tests).
	pub fn with_endpoint(endpoint: impl Into<String>) -> Self {
		Self { client: http::build_client(TIMEOUT), endpoint: endpoint.into() }
	}
}

impl Default for BanrepProvider {
	fn default() -> Self {
		Self::new()
	}
}

#[derive(Deserialize)]
struct TrmRow {
	valor:         String,
	unidad:        String,
	vigenciadesde: String,
	#[serde(default)]
	vigenciahasta: Option<String>,
}

fn parse_local(text: &str) -> Result<DateTime<Utc>, ProviderError> {
	let naive = NaiveDateTime::parse_from_str(text, "%Y-%m-%dT%H:%M:%S%.3f")
		.map_err(|error| ProviderError::SchemaChanged(format!("TRM `vigenciadesde` `{text}`: {error}")))?;
	TIMEZONE
		.from_local_datetime(&naive)
		.earliest()
		.map(|local| local.with_timezone(&Utc))
		.ok_or_else(|| ProviderError::Parse(format!("`{text}` does not exist in {TIMEZONE}")))
}

fn parse_response(body: &str) -> Result<Vec<RawRate>, ProviderError> {
	let rows: Vec<TrmRow> = serde_json::from_str(body)
		.map_err(|error| ProviderError::Parse(format!("TRM body is not the expected JSON: {error}")))?;

	let mut rates = Vec::with_capacity(rows.len());
	for row in rows {
		if row.unidad != "COP" {
			return Err(ProviderError::SchemaChanged(format!("TRM `unidad` is `{}`, expected COP", row.unidad)));
		}
		let rate = row
			.valor
			.trim()
			.parse()
			.map_err(|error| ProviderError::Parse(format!("TRM `valor` `{}`: {error}", row.valor)))?;
		let published_at = parse_local(&row.vigenciadesde)?;
		rates.push(RawRate {
			trade_side: TradeSide::Mid,
			currency: "USD".to_string(),
			inverted_rate: None,
			source_hash: rate_source_hash("USD", rate, published_at),
			raw: json!({
				"valor": row.valor,
				"vigenciadesde": row.vigenciadesde,
				"vigenciahasta": row.vigenciahasta,
			}),
			rate,
			published_at,
		});
	}
	Ok(rates)
}

#[async_trait]
impl ExchangeProvider for BanrepProvider {
	fn metadata(&self) -> ProviderMetadata {
		ProviderMetadata {
			code:          CODE.to_string(),
			slug:          "banrep".to_string(),
			display_name:  "Banrep".to_string(),
			name:          "Banco de la República (TRM)".to_string(),
			description:   "Tasa Representativa del Mercado (TRM) certified for Colombia.".to_string(),
			country_code:  "CO".to_string(),
			kind:          ProviderKind::CentralBank,
			base_currency: "COP".to_string(),
			base_url:      Some("https://www.banrep.gov.co/".to_string()),
		}
	}

	fn supported_currencies(&self) -> Vec<CurrencyCode> {
		vec!["USD".to_string()]
	}

	fn schedule_hint(&self) -> ScheduleHint {
		ScheduleHint { cron: "0 30 18 * * MON-FRI".to_string(), timezone: TIMEZONE.name().to_string() }
	}

	async fn fetch(&self, ctx: &FetchContext) -> Result<Vec<RawRate>, ProviderError> {
		let response = self
			.client
			.get(&self.endpoint)
			.timeout(ctx.timeout.min(TIMEOUT))
			.query(&[("$limit", LOOKBACK_ROWS), ("$order", "vigenciadesde DESC")])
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
			"use the native importer (`format=native`, version `v1` = datos.gov.co CSV export)".to_string(),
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

	/// Captured from datos.gov.co on 2026-10-02.
	const LIVE_SAMPLE: &str = r#"[{"valor":"3273.49","unidad":"COP","vigenciadesde":"2026-10-03T00:00:00.000","vigenciahasta":"2026-10-05T00:00:00.000"}
,{"valor":"3307.73","unidad":"COP","vigenciadesde":"2026-10-02T00:00:00.000","vigenciahasta":"2026-10-02T00:00:00.000"}
,{"valor":"3312.84","unidad":"COP","vigenciadesde":"2026-10-01T00:00:00.000","vigenciahasta":"2026-10-01T00:00:00.000"}]"#;

	fn context() -> FetchContext {
		FetchContext::new(Duration::from_secs(5), "test")
	}

	#[test]
	fn parses_live_sample() {
		let rates = parse_response(LIVE_SAMPLE).unwrap();
		assert_eq!(rates.len(), 3);
		assert_eq!(rates[0].rate, Decimal::from_str("3273.49").unwrap());
		// Weekend TRM valid from Saturday, midnight Bogotá (UTC-5).
		assert_eq!(rates[0].published_at.to_rfc3339(), "2026-10-03T05:00:00+00:00");
		assert_eq!(rates[0].raw["vigenciahasta"], "2026-10-05T00:00:00.000");
	}

	#[test]
	fn rejects_unexpected_payloads() {
		assert!(matches!(parse_response("{\"error\":true}"), Err(ProviderError::Parse(_))));
		assert!(matches!(
			parse_response(r#"[{"valor":"1","unidad":"USD","vigenciadesde":"2026-10-03T00:00:00.000"}]"#),
			Err(ProviderError::SchemaChanged(_))
		));
		assert!(matches!(
			parse_response(r#"[{"valor":"x","unidad":"COP","vigenciadesde":"2026-10-03T00:00:00.000"}]"#),
			Err(ProviderError::Parse(_))
		));
	}

	#[tokio::test]
	async fn fetch_orders_by_validity_and_detects_no_change() {
		let (url, recorded) = mock_http::serve(StatusCode::OK, LIVE_SAMPLE, vec![]).await;
		let provider = BanrepProvider::with_endpoint(format!("{url}/resource/32sa-8pi3.json"));
		assert_eq!(provider.fetch(&context()).await.unwrap().len(), 3);
		let request = recorded.lock().unwrap().clone().unwrap();
		assert_eq!(
			request.path_and_query,
			"/resource/32sa-8pi3.json?%24limit=10&%24order=vigenciadesde+DESC"
		);

		let latest = &parse_response(LIVE_SAMPLE).unwrap()[0];
		let mut ctx = context();
		ctx.previous_hashes = HashMap::from([("USD".to_string(), latest.source_hash.clone())]);
		assert!(matches!(provider.fetch(&ctx).await, Err(ProviderError::NoChange)));
	}

	#[tokio::test]
	async fn fetch_maps_errors() {
		let (url, _) = mock_http::serve(StatusCode::OK, "[]", vec![]).await;
		assert!(matches!(BanrepProvider::with_endpoint(url).fetch(&context()).await, Err(ProviderError::NotFound)));

		let (url, _) = mock_http::serve(StatusCode::TOO_MANY_REQUESTS, "", vec![]).await;
		assert!(matches!(
			BanrepProvider::with_endpoint(url).fetch(&context()).await,
			Err(ProviderError::RateLimited { .. })
		));
	}

	/// Real upstream call; opt-in with `LIVE_PROVIDER_TESTS=1` so CI never
	/// depends on third-party availability.
	#[tokio::test]
	async fn live_fetch() {
		if std::env::var("LIVE_PROVIDER_TESTS").as_deref() != Ok("1") {
			return;
		}
		let rates = BanrepProvider::new().fetch(&FetchContext::new(Duration::from_secs(20), "test")).await.unwrap();
		assert!(!rates.is_empty());
		assert!(rates.iter().all(|rate| rate.rate > rust_decimal::Decimal::ZERO));
		println!("TRM live: {:?}", rates.iter().map(|rate| (rate.published_at.to_rfc3339(), rate.rate.to_string())).collect::<Vec<_>>());
	}
}
