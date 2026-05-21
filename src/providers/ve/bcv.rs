use std::collections::HashMap;
use std::str::FromStr;

use async_trait::async_trait;
use chrono::{DateTime, FixedOffset, NaiveDate, TimeZone, Utc};
use reqwest::{Client, StatusCode};
use rust_decimal::Decimal;
use scraper::{Html, Selector};
use serde_json::json;
use tracing::{error, info, warn};

use crate::providers::{
	BulkSource, CurrencyCode, ExchangeProvider, FetchContext, ProviderError, ProviderKind,
	ProviderMetadata, RawRate, ScheduleHint,
};

const CODE: &str = "ve_bcv";
const NAME: &str = "Banco Central de Venezuela";
const COUNTRY_ISO2: &str = "VE";
const BASE_URL: &str = "https://www.bcv.org.ve/";
const BASE_CURRENCY: &str = "VES";
const SCHEDULE_CRON: &str = "0 16 * * THU,FRI";
const SCHEDULE_TIMEZONE: &str = "America/Caracas";

// Mapping from BCV's HTML element id to the ISO 4217 currency code.
const CURRENCY_IDS: &[(&str, &str)] = &[
	("dolar", "USD"),
	("euro", "EUR"),
	("yuan", "CNY"),
	("lira", "TRY"),
	("rublo", "RUB"),
];

const SPANISH_MONTHS: &[(&str, u32)] = &[
	("Enero", 1), ("Febrero", 2), ("Marzo", 3), ("Abril", 4),
	("Mayo", 5), ("Junio", 6), ("Julio", 7), ("Agosto", 8),
	("Septiembre", 9), ("Octubre", 10), ("Noviembre", 11), ("Diciembre", 12),
];

const VE_UTC_OFFSET_SECS: i32 = -4 * 3600;



pub struct BcvProvider {
	client: Client,
}

impl BcvProvider {
	pub fn new() -> Self {
		Self {
			client: build_client(),
		}
	}
}

impl Default for BcvProvider {
	fn default() -> Self {
		Self::new()
	}
}

fn build_client() -> Client {
	Client::builder()
		.user_agent(
			"Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/100.0.4896.127 Safari/537.36",
		)
		// BCV occasionally serves an invalid intermediate cert chain — accept until proper roots are pinned.
		// TODO: pin the actual CA chain once it stabilizes.
		.danger_accept_invalid_certs(true)
		.build()
		.expect("Failed to build reqwest client for BcvProvider")
}



#[async_trait]
impl ExchangeProvider for BcvProvider {
	fn metadata(&self) -> ProviderMetadata {
		ProviderMetadata {
			code: CODE.to_string(),
			name: NAME.to_string(),
			country_iso2: COUNTRY_ISO2.to_string(),
			kind: ProviderKind::CentralBank,
			base_currency: BASE_CURRENCY.to_string(),
			base_url: Some(BASE_URL.to_string()),
		}
	}

	fn supported_currencies(&self) -> Vec<CurrencyCode> {
		CURRENCY_IDS
			.iter()
			.map(|(_, iso)| iso.to_string())
			.collect()
	}

	fn schedule_hint(&self) -> ScheduleHint {
		ScheduleHint {
			cron: SCHEDULE_CRON.to_string(),
			timezone: SCHEDULE_TIMEZONE.to_string(),
		}
	}

	async fn fetch(&self, ctx: &FetchContext) -> Result<Vec<RawRate>, ProviderError> {
		info!("Fetching BCV rates from: {}", BASE_URL);

		let response = self
			.client
			.get(BASE_URL)
			.timeout(ctx.timeout)
			.header("User-Agent", ctx.user_agent.as_str())
			.send()
			.await?;

		let status = response.status();
		if !status.is_success() {
			return Err(ProviderError::SchemaChanged(format!(
				"BCV returned HTTP {}",
				status.as_u16()
			)));
		}

		// Retry-After surfaces explicitly so the scheduler can honour it.
		if status == StatusCode::TOO_MANY_REQUESTS {
			let retry_after_s = response
				.headers()
				.get(reqwest::header::RETRY_AFTER)
				.and_then(|value| value.to_str().ok())
				.and_then(|value| value.parse::<u64>().ok())
				.unwrap_or(60);
			return Err(ProviderError::RateLimited { retry_after_s });
		}

		let body = response.text().await?;
		let document = Html::parse_document(&body);

		let published_at = extract_published_at(&document).unwrap_or_else(|| {
			warn!("BCV: no date found in document — falling back to ctx.now ({})", ctx.now);
			ctx.now
		});

		let rates = parse_rates(&document, published_at)?;

		if rates.is_empty() {
			return Err(ProviderError::NotFound);
		}

		if rates_unchanged(&rates, &ctx.previous_hashes) {
			return Err(ProviderError::NoChange);
		}

		Ok(rates)
	}

	fn parse_bulk(&self, _source: BulkSource) -> Result<Vec<RawRate>, ProviderError> {
		Err(ProviderError::InvalidBulkFormat(
			"BCV does not publish a bulk historical file; use fetch() per publication".to_string(),
		))
	}
}



// ====================================================================
// HTML parsing helpers
// ====================================================================

fn parse_rates(
	document: &Html,
	published_at: DateTime<Utc>,
) -> Result<Vec<RawRate>, ProviderError> {
	let row_selector = Selector::parse(r#"div.views-row.views-row-1 div[id]"#)
		.map_err(|e| ProviderError::Parse(format!("invalid row selector: {e}")))?;
	let value_selector = Selector::parse("div.centrado strong")
		.map_err(|e| ProviderError::Parse(format!("invalid value selector: {e}")))?;

	let id_to_iso: HashMap<&str, &str> = CURRENCY_IDS.iter().copied().collect();

	let mut rates: Vec<RawRate> = Vec::with_capacity(CURRENCY_IDS.len());

	for element in document.select(&row_selector) {
		let Some(id) = element.value().id() else { continue };
		let Some(currency) = id_to_iso.get(id).copied() else { continue };

		let Some(value_node) = element.select(&value_selector).next() else {
			warn!("BCV row `{}` missing value node", id);
			continue;
		};

		let raw_text: String = value_node.text().collect::<String>().trim().to_string();
		let rate = parse_decimal_es(&raw_text).map_err(|err| {
			ProviderError::Parse(format!(
				"could not parse rate for {currency} (raw `{raw_text}`): {err}"
			))
		})?;

		let inverted_rate = if rate.is_zero() {
			None
		} else {
			Decimal::ONE.checked_div(rate)
		};

		let source_hash = format!("{currency}|{rate}|{}", published_at.to_rfc3339());

		rates.push(RawRate {
			currency: currency.to_string(),
			rate,
			inverted_rate,
			published_at,
			source_hash,
			raw: json!({
				"id": id,
				"rate_text": raw_text,
				"currency": currency,
			}),
		});
	}

	Ok(rates)
}

/// Parse a Spanish-formatted number (`"604,15628916"` or `"1.234,56"`) into a `Decimal`.
fn parse_decimal_es(text: &str) -> Result<Decimal, rust_decimal::Error> {
	let normalized = text.replace('.', "").replace(',', ".");
	Decimal::from_str(normalized.trim())
}

fn rates_unchanged(rates: &[RawRate], previous_hashes: &HashMap<CurrencyCode, String>) -> bool {
	if rates.is_empty() || previous_hashes.is_empty() {
		return false;
	}
	rates
		.iter()
		.all(|rate| previous_hashes.get(&rate.currency) == Some(&rate.source_hash))
}



// ====================================================================
// Date extraction (ported from the legacy scraper).
// ====================================================================

fn extract_published_at(document: &Html) -> Option<DateTime<Utc>> {
	let date_selector = Selector::parse("span.date-display-single").ok()?;
	let date_element = document.select(&date_selector).next()?;

	// 1) Preferred: the `content` attribute usually carries an RFC 3339 timestamp.
	if let Some(content_attr) = date_element.value().attr("content") {
		match DateTime::parse_from_rfc3339(content_attr) {
			Ok(datetime) => {
				let utc = datetime.with_timezone(&Utc);
				info!("BCV: parsed publication timestamp from `content` attribute: {}", utc);
				return Some(utc);
			}
			Err(err) => {
				error!(
					"BCV: failed to parse `content` attribute `{content_attr}` as RFC 3339: {err}. Falling back to text parsing."
				);
			}
		}
	}

	// 2) Fallback: parse the Spanish-language text body, e.g. "Viernes, 20 Junio 2025".
	let date_text: String = date_element.text().collect::<String>().trim().to_string();
	let parts: Vec<&str> = date_text
		.split(|character: char| !character.is_alphanumeric())
		.filter(|segment| !segment.is_empty())
		.collect();

	if parts.len() < 3 {
		error!("BCV: not enough segments to parse date from text `{}`", date_text);
		return None;
	}

	// Heuristic: last 3 segments are usually day, month name, year — with an optional
	// weekday in front (e.g. "Viernes"). Shift left when the assumed `day` is non-numeric.
	let mut day_segment = parts[parts.len() - 3];
	let mut month_segment = parts[parts.len() - 2];
	let mut year_segment = parts[parts.len() - 1];

	if day_segment.parse::<u32>().is_err() && parts.len() >= 4 {
		day_segment = parts[parts.len() - 3];
		month_segment = parts[parts.len() - 2];
		year_segment = parts[parts.len() - 1];
	}

	let day = day_segment.parse::<u32>().ok()?;
	let month = SPANISH_MONTHS
		.iter()
		.find(|(name, _)| name.eq_ignore_ascii_case(month_segment))
		.map(|(_, number)| *number)?;
	let year = year_segment.parse::<i32>().ok()?;

	let naive_date = NaiveDate::from_ymd_opt(year, month, day)?;
	let naive_datetime = naive_date.and_hms_opt(0, 0, 0)?;
	let fixed_offset = FixedOffset::east_opt(VE_UTC_OFFSET_SECS)?;
	let local = fixed_offset.from_local_datetime(&naive_datetime).single()?;
	Some(local.with_timezone(&Utc))
}



// ====================================================================
// Tests
// ====================================================================

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn parse_decimal_es_handles_comma_decimal() {
		assert_eq!(
			parse_decimal_es("604,15628916").unwrap(),
			Decimal::from_str("604.15628916").unwrap()
		);
	}

	#[test]
	fn parse_decimal_es_handles_thousands_separator() {
		assert_eq!(
			parse_decimal_es("1.234,56").unwrap(),
			Decimal::from_str("1234.56").unwrap()
		);
	}

	#[test]
	fn metadata_uses_ve_bcv_code() {
		let provider = BcvProvider::new();
		assert_eq!(provider.metadata().code, "ve_bcv");
		assert_eq!(provider.metadata().base_currency, "VES");
		assert_eq!(provider.metadata().country_iso2, "VE");
		assert!(matches!(provider.metadata().kind, ProviderKind::CentralBank));
	}

	#[test]
	fn supported_currencies_returns_known_iso_codes() {
		let provider = BcvProvider::new();
		let mut codes = provider.supported_currencies();
		codes.sort();
		assert_eq!(codes, vec!["CNY", "EUR", "RUB", "TRY", "USD"]);
	}

	#[test]
	fn rates_unchanged_treats_first_run_as_change() {
		let rate = sample_rate("USD", "100.0");
		let previous: HashMap<CurrencyCode, String> = HashMap::new();
		assert!(!rates_unchanged(&[rate], &previous));
	}

	#[test]
	fn rates_unchanged_detects_no_change_on_full_match() {
		let rate = sample_rate("USD", "100.0");
		let mut previous = HashMap::new();
		previous.insert("USD".to_string(), rate.source_hash.clone());
		assert!(rates_unchanged(&[rate], &previous));
	}

	#[test]
	fn rates_unchanged_detects_change_on_partial_match() {
		let usd = sample_rate("USD", "100.0");
		let eur = sample_rate("EUR", "110.0");
		let mut previous = HashMap::new();
		previous.insert("USD".to_string(), usd.source_hash.clone());
		// EUR is new — overall result is "changed".
		assert!(!rates_unchanged(&[usd, eur], &previous));
	}

	fn sample_rate(currency: &str, decimal: &str) -> RawRate {
		let rate = Decimal::from_str(decimal).unwrap();
		let published_at = Utc::now();
		let source_hash = format!("{currency}|{rate}|{}", published_at.to_rfc3339());
		RawRate {
			currency: currency.to_string(),
			rate,
			inverted_rate: Decimal::ONE.checked_div(rate),
			published_at,
			source_hash,
			raw: json!({}),
		}
	}
}
