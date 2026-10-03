// src/providers/mx/banxico.rs
//
// Banco de México — "Tipo de cambio FIX" (series SF43718), MXN per USD.
//
// Source: Banxico SIE REST API. Requires a free token (registration at
// https://www.banxico.org.mx/SieAPIRest/service/v1/token) sent in the
// `Bmx-Token` header — permanent free tier, compatible with ADR 0007.
//
//   GET https://www.banxico.org.mx/SieAPIRest/service/v1/series/SF43718/datos/{desde}/{hasta}
//   {"bmx":{"series":[{"idSerie":"SF43718","titulo":"…","datos":[{"fecha":"02/10/2026","dato":"18.3605"}]}]}}
//
// `dato` is `"N/E"` on days without a determination; those are skipped.
// The provider is only registered when `BANXICO_TOKEN` is set (see
// `BanxicoProvider::from_env`), so a deployment without a token simply
// does not schedule it.

use std::time::Duration;

use async_trait::async_trait;
use chrono::{Duration as ChronoDuration, NaiveDate, NaiveTime, TimeZone, Utc};
use chrono_tz::Tz;
use reqwest::Client;
use serde::Deserialize;
use serde_json::json;

use crate::providers::{TradeSide, 
	http, latest_rates_unchanged, rate_source_hash, BulkSource, CurrencyCode, ExchangeProvider, FetchContext,
	ProviderError, ProviderKind, ProviderMetadata, RawRate, ScheduleHint,
};

const CODE: &str = "mx_banxico";
const SERIES: &str = "SF43718";
const BASE_ENDPOINT: &str = "https://www.banxico.org.mx/SieAPIRest/service/v1/series";
const TOKEN_ENV: &str = "BANXICO_TOKEN";
const TIMEZONE: Tz = chrono_tz::America::Mexico_City;
const LOOKBACK_DAYS: i64 = 10;
const TIMEOUT: Duration = Duration::from_secs(20);
/// Banxico marks days without a FIX determination with this literal.
const NOT_AVAILABLE: &str = "N/E";

pub struct BanxicoProvider {
	client:        Client,
	base_endpoint: String,
	token:         String,
}

impl BanxicoProvider {
	pub fn new(token: impl Into<String>) -> Self {
		Self::with_endpoint(BASE_ENDPOINT, token)
	}

	/// `Some` when `BANXICO_TOKEN` is set and non-empty.
	pub fn from_env() -> Option<Self> {
		let token = std::env::var(TOKEN_ENV).ok()?.trim().to_string();
		(!token.is_empty()).then(|| Self::new(token))
	}

	/// Point at another server (tests). `base_endpoint` is the `…/series` prefix.
	pub fn with_endpoint(base_endpoint: impl Into<String>, token: impl Into<String>) -> Self {
		Self { client: http::build_client(TIMEOUT), base_endpoint: base_endpoint.into(), token: token.into() }
	}
}

#[derive(Deserialize)]
struct ApiResponse {
	bmx: Bmx,
}

#[derive(Deserialize)]
struct Bmx {
	#[serde(default)]
	series: Vec<Series>,
}

#[derive(Deserialize)]
struct Series {
	#[serde(rename = "idSerie")]
	id_serie: String,
	#[serde(default)]
	datos:    Vec<Observation>,
}

#[derive(Deserialize)]
struct Observation {
	fecha: String,
	dato:  String,
}

fn parse_response(body: &str) -> Result<Vec<RawRate>, ProviderError> {
	let response: ApiResponse = serde_json::from_str(body)
		.map_err(|error| ProviderError::Parse(format!("Banxico body is not the expected JSON: {error}")))?;
	let series = response
		.bmx
		.series
		.into_iter()
		.find(|series| series.id_serie == SERIES)
		.ok_or(ProviderError::NotFound)?;

	let mut rates = Vec::with_capacity(series.datos.len());
	for observation in series.datos {
		if observation.dato.trim() == NOT_AVAILABLE {
			continue;
		}
		let date = NaiveDate::parse_from_str(&observation.fecha, "%d/%m/%Y")
			.map_err(|error| ProviderError::SchemaChanged(format!("Banxico `fecha` `{}`: {error}", observation.fecha)))?;
		// Banxico formats large values with thousands separators.
		let rate = observation
			.dato
			.replace(',', "")
			.trim()
			.parse()
			.map_err(|error| ProviderError::Parse(format!("Banxico `dato` `{}`: {error}", observation.dato)))?;
		let published_at = TIMEZONE
			.from_local_datetime(&date.and_time(NaiveTime::MIN))
			.earliest()
			.ok_or_else(|| ProviderError::Parse(format!("{date} midnight does not exist in {TIMEZONE}")))?
			.with_timezone(&Utc);
		rates.push(RawRate {
			trade_side: TradeSide::Mid,
			currency: "USD".to_string(),
			inverted_rate: None,
			source_hash: rate_source_hash("USD", rate, published_at),
			raw: json!({ "idSerie": SERIES, "fecha": observation.fecha, "dato": observation.dato }),
			rate,
			published_at,
		});
	}
	Ok(rates)
}

#[async_trait]
impl ExchangeProvider for BanxicoProvider {
	fn metadata(&self) -> ProviderMetadata {
		ProviderMetadata {
			code:          CODE.to_string(),
			slug:          "banxico".to_string(),
			display_name:  "Banxico".to_string(),
			name:          "Banco de México".to_string(),
			description:   "Official FIX exchange rate determined by the Bank of Mexico.".to_string(),
			country_code:  "MX".to_string(),
			kind:          ProviderKind::CentralBank,
			base_currency: "MXN".to_string(),
			base_url:      Some("https://www.banxico.org.mx/".to_string()),
		}
	}

	fn supported_currencies(&self) -> Vec<CurrencyCode> {
		vec!["USD".to_string()]
	}

	fn schedule_hint(&self) -> ScheduleHint {
		ScheduleHint { cron: "0 30 12 * * MON-FRI".to_string(), timezone: TIMEZONE.name().to_string() }
	}

	async fn fetch(&self, ctx: &FetchContext) -> Result<Vec<RawRate>, ProviderError> {
		if self.token.is_empty() {
			return Err(ProviderError::NotConfigured(format!("{TOKEN_ENV} is empty")));
		}
		let today = ctx.now.with_timezone(&TIMEZONE).date_naive();
		let since = today - ChronoDuration::days(LOOKBACK_DAYS);
		let url = format!("{}/{SERIES}/datos/{since}/{today}", self.base_endpoint);

		let response = self
			.client
			.get(url)
			.timeout(ctx.timeout.min(TIMEOUT))
			.header("Bmx-Token", &self.token)
			.header("Accept", "application/json")
			.send()
			.await?;
		// SIE answers 400/401 for a bad token — an operator problem, not a
		// transient one.
		if matches!(response.status().as_u16(), 400 | 401) {
			return Err(ProviderError::NotConfigured(format!(
				"Banxico rejected the token (HTTP {})",
				response.status().as_u16()
			)));
		}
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
			"no native bulk format yet for Banxico — use the generic CSV importer".to_string(),
		))
	}
}

#[cfg(test)]
mod tests {
	use std::str::FromStr;

	use axum::http::StatusCode;
	use chrono::DateTime;
	use rust_decimal::Decimal;

	use super::*;
	use crate::providers::mock_http;

	/// Shape from the Banxico SIE API documentation. NOT captured live —
	/// live calls need a token this environment does not have.
	const DOCUMENTED_SAMPLE: &str = r#"{"bmx":{"series":[{"idSerie":"SF43718","titulo":"Tipo de cambio Pesos por dólar E.U.A. Tipo de cambio para solventar obligaciones denominadas en moneda extranjera Fecha de determinación (FIX)","datos":[{"fecha":"01/10/2026","dato":"18.4012"},{"fecha":"02/10/2026","dato":"18.3605"},{"fecha":"03/10/2026","dato":"N/E"}]}]}}"#;

	fn context() -> FetchContext {
		let mut ctx = FetchContext::new(Duration::from_secs(5), "test");
		ctx.now = DateTime::parse_from_rfc3339("2026-10-02T20:00:00Z").unwrap().with_timezone(&Utc);
		ctx
	}

	#[test]
	fn parses_documented_shape_and_skips_not_available() {
		let rates = parse_response(DOCUMENTED_SAMPLE).unwrap();
		assert_eq!(rates.len(), 2);
		assert_eq!(rates[1].rate, Decimal::from_str("18.3605").unwrap());
		// Midnight Mexico City (UTC-6, no DST since 2022).
		assert_eq!(rates[1].published_at.to_rfc3339(), "2026-10-02T06:00:00+00:00");
	}

	#[test]
	fn rejects_unexpected_payloads() {
		assert!(matches!(parse_response("<html/>"), Err(ProviderError::Parse(_))));
		assert!(matches!(parse_response(r#"{"bmx":{"series":[]}}"#), Err(ProviderError::NotFound)));
	}

	#[tokio::test]
	async fn fetch_sends_token_and_date_range() {
		let (url, recorded) = mock_http::serve(StatusCode::OK, DOCUMENTED_SAMPLE, vec![]).await;
		let provider = BanxicoProvider::with_endpoint(format!("{url}/series"), "secret-token");
		assert_eq!(provider.fetch(&context()).await.unwrap().len(), 2);

		let request = recorded.lock().unwrap().clone().unwrap();
		assert_eq!(request.path_and_query, "/series/SF43718/datos/2026-09-22/2026-10-02");
		assert_eq!(request.headers["bmx-token"], "secret-token");
	}

	#[tokio::test]
	async fn rejected_or_missing_token_is_not_configured() {
		let (url, _) = mock_http::serve(StatusCode::BAD_REQUEST, r#"{"error":{"mensaje":"Token inválido"}}"#, vec![]).await;
		assert!(matches!(
			BanxicoProvider::with_endpoint(url.clone(), "bad").fetch(&context()).await,
			Err(ProviderError::NotConfigured(_))
		));
		assert!(matches!(
			BanxicoProvider::with_endpoint(url, "").fetch(&context()).await,
			Err(ProviderError::NotConfigured(_))
		));
	}

	/// Real upstream call; opt-in with `LIVE_PROVIDER_TESTS=1` plus a
	/// `BANXICO_TOKEN`.
	#[tokio::test]
	async fn live_fetch() {
		let (Ok("1"), Some(provider)) = (std::env::var("LIVE_PROVIDER_TESTS").as_deref(), BanxicoProvider::from_env()) else {
			return;
		};
		let rates = provider.fetch(&FetchContext::new(Duration::from_secs(20), "test")).await.unwrap();
		assert!(!rates.is_empty());
	}
}
