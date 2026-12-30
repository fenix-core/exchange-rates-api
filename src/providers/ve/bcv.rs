// src/providers/ve/bcv.rs
//
// Banco Central de Venezuela — official reference rates.
//
// Two upstream sources, merged when `FetchContext::include_history` is set
// (stateless API path; scheduled fetches only read the homepage):
//   * the homepage — the latest publication only (its "Fecha Valor", which
//     can be days ahead: Friday 16:00 publishes Monday's rate);
//   * the official quarterly workbook (`2_1_2{a..d}{yy}_smc.xls`, one sheet
//     per operation day) — recent history, so the rate **in force** and the
//     previous one are known even without a database. Parsed with the same
//     declarative spec as the native bulk format `ve_bcv` / `v1`.
//
// Every rate is reported with `published_at` = value date at 00:00 Caracas;
// `validity_window` makes it valid from 08:00 that day (same as the seeded
// `value_date` rule), which the stateless API path relies on.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::str::FromStr;
use std::time::Duration;

use async_trait::async_trait;
use chrono::{DateTime, Datelike, FixedOffset, NaiveDate, NaiveTime, TimeZone, Utc};
use chrono_tz::Tz;
use reqwest::{Certificate, Client, ClientBuilder};
use rust_decimal::Decimal;
use scraper::{Html, Selector};
use serde_json::{json, Value as JsonValue};
use tracing::{error, info, warn};

use crate::importer::native_parser::{load_table, parse_sheets, NativeSpec, ParseContext};
use crate::providers::{
	http, CurrencyCode, HistoryArchive, HistoryFile, ProviderDescriptor, RateFetcher, FetchContext, ProviderError, ProviderKind,
	ProviderMetadata, RawRate, ScheduleHint, TradeSide, ValidityWindow,
};

pub const CODE: &str = "ve_bcv";
const NAME: &str = "Banco Central de Venezuela";
const COUNTRY_CODE: &str = "VE";
const BASE_URL: &str = "https://www.bcv.org.ve/";
/// Directory of the quarterly reference-rate workbooks.
const HISTORY_BASE_URL: &str = "https://www.bcv.org.ve/sites/default/files/EstadisticasGeneral/";
/// Page listing the workbooks, relative to the homepage. Paginated.
const HISTORY_LIST_PATH: &str = "estadisticas/tipo-cambio-de-referencia-smc";
/// Stops the listing if the site ever repeats pages forever (3 pages in 2026).
const MAX_LIST_PAGES: usize = 20;
/// Rates take effect at 08:00 Caracas on their value date.
const VALID_FROM_TIME: NaiveTime = match NaiveTime::from_hms_opt(8, 0, 0) {
	Some(time) => time,
	None => panic!("valid time"),
};
/// Cache TTL for open-ended BCV rates: one homepage + workbook download
/// per quarter hour at most when there is no database.
const CACHE_TTL: Duration = Duration::from_secs(15 * 60);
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

/// Sectigo intermediates that sign BCV's certificate (OV since 2026-11, DV the
/// year before; both expire in 2036). Its server sends an unrelated one, so the
/// chain cannot be built without them.
const INTERMEDIATE_CERTS: [&[u8]; 2] =
	[include_bytes!("certs/sectigo_ov_r36.pem"), include_bytes!("certs/sectigo_dv_r36.pem")];



pub struct BcvProvider {
	client:            Client,
	/// Skips certificate validation; only for `FetchContext::accept_invalid_certs`.
	unverified_client: Client,
	home_url:          String,
	history_base_url:  String,
}

impl BcvProvider {
	pub fn new() -> Self {
		Self::with_endpoints(BASE_URL, HISTORY_BASE_URL)
	}

	/// Point at other servers (tests). `history_base_url` is the directory
	/// holding `2_1_2{q}{yy}_smc.xls`.
	pub fn with_endpoints(home_url: impl Into<String>, history_base_url: impl Into<String>) -> Self {
		Self {
			client:            build_client(),
			unverified_client: build_unverified_client(),
			home_url:          home_url.into(),
			history_base_url:  history_base_url.into(),
		}
	}

	async fn download(&self, url: &str, ctx: &FetchContext) -> Result<reqwest::Response, ProviderError> {
		let client = if ctx.accept_invalid_certs {
			warn!(url, "BCV: fetching WITHOUT validating its TLS certificate (temporary exception).");
			&self.unverified_client
		} else {
			&self.client
		};
		let response = client
			.get(url)
			.timeout(ctx.timeout)
			.header("User-Agent", ctx.user_agent.as_str())
			.send()
			.await
			// The error itself only says "error sending request"; an invalid
			// certificate is in its cause.
			.inspect_err(|error| warn!(url, cause = root_cause(error), "BCV: request failed."))?;
		// 429 → RateLimited (Retry-After honoured), other non-2xx → SchemaChanged.
		http::check_status(response.status(), response.headers())?;
		Ok(response)
	}

	/// Rates of one quarterly workbook.
	async fn quarter_rates(&self, date: NaiveDate, ctx: &FetchContext) -> Result<Vec<RawRate>, ProviderError> {
		let url = format!("{}{}", self.history_base_url, quarter_file_name(date));
		info!("Fetching BCV history from: {}", url);
		let bytes = self.download(&url, ctx).await?.bytes().await?;
		parse_history(&bytes, ctx.now)
	}

	/// Recent history: the current quarter's workbook, plus the previous
	/// quarter's when the current one has no rate already in force (first
	/// days of a quarter, or the new file not published yet). Best effort:
	/// a workbook that cannot be read is logged and skipped.
	async fn history(&self, ctx: &FetchContext) -> Vec<RawRate> {
		let today = ctx.now.with_timezone(&caracas()).date_naive();
		let mut rates = Vec::new();
		for date in [today, previous_quarter_day(today)] {
			if rates.iter().any(|rate: &RawRate| value_date(rate.published_at) <= today) {
				break;
			}
			match self.quarter_rates(date, ctx).await {
				Ok(quarter) => rates.extend(quarter),
				Err(error) => warn!("BCV: workbook {} unavailable ({error}).", quarter_file_name(date)),
			}
		}
		rates
	}
}

fn caracas() -> Tz {
	SCHEDULE_TIMEZONE.parse().expect("valid IANA zone")
}

/// Local (Caracas) value date of a reported rate.
fn value_date(published_at: DateTime<Utc>) -> NaiveDate {
	published_at.with_timezone(&caracas()).date_naive()
}

/// `2_1_2{a..d}{yy}_smc.xls` — `a` = Jan-Mar … `d` = Oct-Dec.
fn quarter_file_name(date: NaiveDate) -> String {
	let quarter = ['a', 'b', 'c', 'd'][((date.month() - 1) / 3) as usize];
	format!("2_1_2{quarter}{:02}_smc.xls", date.year() % 100)
}

/// Listed workbook for a file name, or `None` when it is not one. The BCV
/// re-uploads some with a suffix (`2_1_2c23_smc_60.xls`).
fn history_file(name: &str) -> Option<HistoryFile> {
	let (quarter_code, suffix) = name.strip_prefix("2_1_2")?.strip_suffix(".xls")?.split_once("_smc")?;
	let [letter @ b'a'..=b'd', tens @ b'0'..=b'9', units @ b'0'..=b'9'] = quarter_code.as_bytes() else { return None };
	if !suffix.is_empty() {
		let digits = suffix.strip_prefix('_')?;
		if digits.is_empty() || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
			return None;
		}
	}
	Some(HistoryFile {
		name:    name.to_string(),
		year:    2000 + i32::from(tens - b'0') * 10 + i32::from(units - b'0'),
		quarter: letter - b'a' + 1,
	})
}

/// Workbooks linked from one listing page.
fn parse_history_list(body: &str) -> Vec<HistoryFile> {
	let selector = Selector::parse("a[href]").expect("valid selector");
	Html::parse_document(body)
		.select(&selector)
		.filter_map(|link| history_file(link.value().attr("href")?.rsplit('/').next()?))
		.collect()
}

/// A day in the quarter before `date`'s.
fn previous_quarter_day(date: NaiveDate) -> NaiveDate {
	let first_month = (date.month() - 1) / 3 * 3 + 1;
	NaiveDate::from_ymd_opt(date.year(), first_month, 1)
		.and_then(|first| first.pred_opt())
		.unwrap_or(date)
}

/// Declarative spec of the quarterly workbook — identical to the seeded
/// native bulk format `ve_bcv` / `v2`
/// (`migrations/20270102000000_seed_bcv_bulk_format_v2.sql`; a test keeps
/// them in sync).
fn history_spec() -> JsonValue {
	json!({
		"format_label": "BCV — Tipo de Cambio de Referencia SMC (XLS trimestral, una hoja por día)",
		"format_url": "https://www.bcv.org.ve/estadisticas/tipo-cambio-de-referencia-smc",
		"notes": "published_at = Fecha Valor (D5) a las 00:00 America/Caracas. Tasa = Venta (ASK) Bs./M.E., en la unidad vigente desde 2021-10-01.",
		"container": "spreadsheet",
		"sheets": "all",
		"header_row": 9,
		"skip_rows": 1,
		"timezone": "America/Caracas",
		"published_at_cell": {"cell": "D5", "format": "Fecha Valor: %d/%m/%Y"},
		"stop_when": {"position": 2, "prefix": "NOTA"},
		"redenominations": [{"before": "2021-10-01", "divide_by": "1000000"}],
		"columns": [
			{"position": 2, "source_name": "",             "type": "currency_code", "maps_to": "currency", "required": true, "on_unknown": "skip"},
			{"position": 3, "source_name": "Moneda/País",  "type": "string"},
			{"position": 4, "source_name": "Compra (BID)", "type": "ignored", "notes": "M.E./US$"},
			{"position": 5, "source_name": "Venta (ASK)",  "type": "ignored", "notes": "M.E./US$"},
			{"position": 6, "source_name": "Compra (BID)", "type": "ignored", "notes": "Bs./M.E."},
			{"position": 7, "source_name": "Venta (ASK)",  "type": "decimal", "maps_to": "rate", "required": true, "notes": "Bs./M.E. — tasa oficial publicada"}
		]
	})
}

/// Parse a quarterly workbook into rates of the supported currencies.
fn parse_history(bytes: &[u8], now: DateTime<Utc>) -> Result<Vec<RawRate>, ProviderError> {
	let spec = NativeSpec::from_jsonb(&history_spec()).map_err(ProviderError::SchemaChanged)?;
	let sheets = load_table(&spec, bytes).map_err(ProviderError::Parse)?;
	let known: HashSet<String> = CURRENCY_IDS.iter().map(|(_, iso)| iso.to_string()).collect();
	let output = parse_sheets(&spec, &sheets, &ParseContext { known_currencies: &known, version_label: "v2", now });
	if !output.errors.is_empty() {
		warn!(errors = output.errors.len(), "BCV: some workbook rows could not be parsed.");
	}
	Ok(output
		.rates
		.into_iter()
		.map(|mut rate| {
			// Same hash format as the homepage so stored rows deduplicate.
			rate.source_hash = format!("{}|{}|{}", rate.currency, rate.rate, rate.published_at.to_rfc3339());
			rate.inverted_rate = (!rate.rate.is_zero()).then(|| Decimal::ONE.checked_div(rate.rate)).flatten();
			rate
		})
		.collect())
}

impl Default for BcvProvider {
	fn default() -> Self {
		Self::new()
	}
}

fn client_builder() -> ClientBuilder {
	Client::builder().user_agent(
		"Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/100.0.4896.127 Safari/537.36",
	)
}

/// Validates the certificate against the system roots plus the intermediates
/// BCV does not send.
fn build_client() -> Client {
	let intermediates = INTERMEDIATE_CERTS.map(|pem| Certificate::from_pem(pem).expect("bundled certificate is valid PEM"));
	client_builder()
		.tls_certs_merge(intermediates)
		.build()
		.expect("Failed to build reqwest client for BcvProvider")
}

fn build_unverified_client() -> Client {
	client_builder()
		.tls_danger_accept_invalid_certs(true)
		.build()
		.expect("Failed to build reqwest client for BcvProvider")
}

/// Innermost message of an error chain.
fn root_cause(error: &dyn std::error::Error) -> String {
	let mut cause = error;
	while let Some(source) = cause.source() {
		cause = source;
	}
	cause.to_string()
}



impl ProviderDescriptor for BcvProvider {
	fn metadata(&self) -> ProviderMetadata {
		ProviderMetadata {
			code: CODE.to_string(),
			slug: "bcv".to_string(),
			display_name: "BCV".to_string(),
			name: NAME.to_string(),
			description: "Official exchange rates from the Central Bank of Venezuela.".to_string(),
			country_code: COUNTRY_CODE.to_string(),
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

	/// Valid from 08:00 Caracas on the value date carried in `published_at`
	/// (mirrors the seeded `value_date` rule; used when there is no DB).
	fn validity_window(&self, published_at: DateTime<Utc>) -> ValidityWindow {
		let valid_from = caracas()
			.from_local_datetime(&value_date(published_at).and_time(VALID_FROM_TIME))
			.earliest()
			.map(|local| local.with_timezone(&Utc))
			.unwrap_or(published_at);
		ValidityWindow { valid_from, valid_until: None }
	}

	fn cache_ttl_hint(&self) -> Option<Duration> {
		Some(CACHE_TTL)
	}

	fn supports_invalid_certs(&self) -> bool {
		true
	}

	fn history_archive(&self) -> Option<&dyn HistoryArchive> {
		Some(self)
	}
}

#[async_trait]
impl HistoryArchive for BcvProvider {
	/// The names cannot be guessed: for some quarters the regular one is an
	/// incomplete file and the full one has a suffix.
	async fn list_files(&self, ctx: &FetchContext) -> Result<Vec<HistoryFile>, ProviderError> {
		let mut files: Vec<HistoryFile> = Vec::new();
		for page in 0..MAX_LIST_PAGES {
			let url = format!("{}{HISTORY_LIST_PATH}?page={page}", self.home_url);
			let body = self.download(&url, ctx).await?.text().await?;
			let known = files.len();
			for file in parse_history_list(&body) {
				if !files.contains(&file) {
					files.push(file);
				}
			}
			if files.len() == known {
				break;
			}
		}
		if files.is_empty() {
			return Err(ProviderError::SchemaChanged("no workbooks in the history listing".to_string()));
		}
		files.sort_by_key(|file| std::cmp::Reverse((file.year, file.quarter)));
		Ok(files)
	}

	async fn download_file(&self, name: &str, max_bytes: usize, ctx: &FetchContext) -> Result<Vec<u8>, ProviderError> {
		let file = history_file(name).ok_or(ProviderError::NotFound)?;
		let mut response = self.download(&format!("{}{}", self.history_base_url, file.name), ctx).await?;
		let mut bytes = Vec::new();
		while let Some(chunk) = response.chunk().await? {
			if bytes.len() + chunk.len() > max_bytes {
				return Err(ProviderError::Parse(format!("workbook larger than {max_bytes} bytes")));
			}
			bytes.extend_from_slice(&chunk);
		}
		Ok(bytes)
	}
}

#[async_trait]
impl RateFetcher for BcvProvider {
	async fn fetch(&self, ctx: &FetchContext) -> Result<Vec<RawRate>, ProviderError> {
		info!("Fetching BCV rates from: {}", self.home_url);
		let body = self.download(&self.home_url, ctx).await?.text().await?;
		// `Html` is not `Send`: parse in its own scope, before any `.await`.
		let rates = {
			let document = Html::parse_document(&body);
			let published_at = extract_published_at(&document).unwrap_or_else(|| {
				warn!("BCV: no date found in document — falling back to ctx.now ({})", ctx.now);
				ctx.now
			});
			parse_rates(&document, published_at)?
		};

		if rates.is_empty() {
			return Err(ProviderError::NotFound);
		}

		if rates_unchanged(&rates, &ctx.previous_hashes) {
			return Err(ProviderError::NoChange);
		}

		if !ctx.include_history {
			return Ok(rates);
		}

		// Add recent history so the rate in force (and the previous one) are
		// known even when the homepage already shows the next value date.
		// The homepage wins for a value date present in both.
		let history = self.history(ctx).await;
		let mut merged: BTreeMap<(String, DateTime<Utc>), RawRate> = BTreeMap::new();
		for rate in history.into_iter().chain(rates) {
			merged.insert((rate.currency.clone(), rate.published_at), rate);
		}
		Ok(merged.into_values().collect())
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
			trade_side: TradeSide::Mid,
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
	use crate::providers::mock_http;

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
		assert_eq!(provider.metadata().country_code, "VE");
		assert!(matches!(provider.metadata().kind, ProviderKind::CentralBank));
	}

	#[test]
	fn supported_currencies_returns_known_iso_codes() {
		let provider = BcvProvider::new();
		let mut codes = provider.supported_currencies();
		codes.sort();
		assert_eq!(codes, vec!["CNY", "EUR", "RUB", "TRY", "USD"]);
	}

	const WORKBOOK: &str = "tests/fixtures/bcv/historical/v1/2_1_2d26_smc.xls";

	fn utc(rfc3339: &str) -> DateTime<Utc> {
		DateTime::parse_from_rfc3339(rfc3339).unwrap().with_timezone(&Utc)
	}

	fn find<'a>(rates: &'a [RawRate], currency: &str, published_at: &str) -> Option<&'a RawRate> {
		rates.iter().find(|rate| rate.currency == currency && rate.published_at == utc(published_at))
	}

	#[test]
	fn quarter_file_names_follow_the_bcv_pattern() {
		let date = |year, month, day| NaiveDate::from_ymd_opt(year, month, day).unwrap();
		assert_eq!(quarter_file_name(date(2026, 10, 4)), "2_1_2d26_smc.xls");
		assert_eq!(quarter_file_name(date(2026, 1, 1)), "2_1_2a26_smc.xls");
		assert_eq!(quarter_file_name(date(2026, 6, 30)), "2_1_2b26_smc.xls");
		assert_eq!(quarter_file_name(date(2026, 7, 1)), "2_1_2c26_smc.xls");
		assert_eq!(previous_quarter_day(date(2026, 10, 4)), date(2026, 9, 30));
		assert_eq!(previous_quarter_day(date(2026, 1, 2)), date(2025, 12, 31));
	}

	#[test]
	fn history_spec_matches_the_seeded_native_format() {
		let migration = std::fs::read_to_string("migrations/20270102000000_seed_bcv_bulk_format_v2.sql").unwrap();
		let start = migration.find("'{").unwrap() + 1;
		let end = migration.find("}'::jsonb").unwrap() + 1;
		let seeded: JsonValue = serde_json::from_str(&migration[start..end]).unwrap();
		assert_eq!(seeded, history_spec());
	}

	#[test]
	fn only_workbook_names_are_accepted() {
		let file = |name: &str| history_file(name).map(|file| (file.year, file.quarter));
		assert_eq!(file("2_1_2d26_smc.xls"), Some((2026, 4)));
		assert_eq!(file("2_1_2a21_smc_58.xls"), Some((2021, 1)));
		for name in [
			"", "2_1_2e26_smc.xls", "2_1_2d26_smc.xlsx", "2_1_2d26_smc_.xls", "2_1_2d26_smc_5a.xls", "2_1_2d26_smc/../x.xls",
			"../2_1_2d26_smc.xls", "2_1_2d26_smc.xls?x=.xls", "https://evil.example/2_1_2d26_smc.xls", "2_1_2ñ6_smc.xls",
		] {
			assert_eq!(file(name), None, "{name}");
		}
	}

	#[tokio::test]
	async fn lists_every_page_and_downloads_by_name() {
		use axum::http::StatusCode;
		let page = |path, names: &[&str]| mock_http::Route {
			path,
			status: StatusCode::OK,
			body: names
				.iter()
				.map(|name| format!(r#"<a href="https://www.bcv.org.ve/sites/default/files/EstadisticasGeneral/{name}">x</a>"#))
				.collect::<String>()
				.into_bytes(),
		};
		let (provider, requested) = provider_with(vec![
			page("/estadisticas/tipo-cambio-de-referencia-smc?page=0", &["2_1_2d23_smc.xls", "2_1_2c23_smc_60.xls", "otro.pdf"]),
			page("/estadisticas/tipo-cambio-de-referencia-smc?page=1", &["2_1_2b23_smc.xls"]),
			page("/estadisticas/tipo-cambio-de-referencia-smc?page=2", &[]),
			mock_http::Route { path: "/files/2_1_2c23_smc_60.xls", status: StatusCode::OK, body: vec![7; 10] },
		])
		.await;
		let ctx = context("2026-10-04T16:00:00Z", false);

		let names: Vec<String> = provider.list_files(&ctx).await.unwrap().into_iter().map(|file| file.name).collect();
		assert_eq!(names, ["2_1_2d23_smc.xls", "2_1_2c23_smc_60.xls", "2_1_2b23_smc.xls"]);

		assert_eq!(provider.download_file("2_1_2c23_smc_60.xls", 10, &ctx).await.unwrap(), vec![7; 10]);
		assert!(matches!(provider.download_file("2_1_2c23_smc_60.xls", 9, &ctx).await, Err(ProviderError::Parse(_))));
		let calls = requested.lock().unwrap().len();
		assert!(matches!(provider.download_file("../secret.xls", 10, &ctx).await, Err(ProviderError::NotFound)));
		assert_eq!(requested.lock().unwrap().len(), calls, "invalid names never reach the source");
	}

	#[test]
	fn workbook_yields_every_supported_currency_per_value_date() {
		let rates = parse_history(&std::fs::read(WORKBOOK).unwrap(), Utc::now()).unwrap();
		assert_eq!(rates.len(), 10, "5 currencies × 2 sheets");
		let friday = find(&rates, "USD", "2026-10-02T04:00:00Z").expect("fecha valor 02/10/2026");
		let monday = find(&rates, "USD", "2026-10-05T04:00:00Z").expect("fecha valor 05/10/2026");
		assert_eq!(friday.rate, Decimal::from_str("866.5612").unwrap());
		assert_eq!(monday.rate, Decimal::from_str("871.3689").unwrap());
		assert_eq!(monday.source_hash, format!("USD|871.3689|{}", monday.published_at.to_rfc3339()));
		assert!(monday.inverted_rate.is_some());
	}

	#[test]
	fn validity_starts_at_eight_caracas_on_the_value_date() {
		let window = BcvProvider::new().validity_window(utc("2026-10-05T04:00:00Z"));
		assert_eq!(window.valid_from, utc("2026-10-05T12:00:00Z"));
		assert_eq!(window.valid_until, None);
	}

	fn homepage(value_date: &str, usd: &str) -> Vec<u8> {
		let row = |id: &str, value: &str| format!(r#"<div id="{id}"><div class="centrado"><strong> {value} </strong></div></div>"#);
		format!(
			r#"<html><body><span class="date-display-single" content="{value_date}T00:00:00-04:00">x</span>
			<div class="views-row views-row-1">{}{}{}{}{}</div></body></html>"#,
			row("dolar", usd),
			row("euro", "981,17880877"),
			row("yuan", "122,41"),
			row("lira", "20,94"),
			row("rublo", "10,69"),
		)
		.into_bytes()
	}

	async fn provider_with(routes: Vec<mock_http::Route>) -> (BcvProvider, std::sync::Arc<std::sync::Mutex<Vec<String>>>) {
		let (url, requested) = mock_http::serve_routes(routes).await;
		(BcvProvider::with_endpoints(format!("{url}/"), format!("{url}/files/")), requested)
	}

	fn context(now: &str, include_history: bool) -> FetchContext {
		FetchContext { now: utc(now), include_history, ..FetchContext::new(Duration::from_secs(5), "test") }
	}

	#[tokio::test]
	async fn fetch_merges_the_workbook_when_history_is_requested() {
		use axum::http::StatusCode;
		let (provider, requested) = provider_with(vec![
			mock_http::Route { path: "/", status: StatusCode::OK, body: homepage("2026-10-05", "871,36890000") },
			mock_http::Route { path: "/files/2_1_2d26_smc.xls", status: StatusCode::OK, body: std::fs::read(WORKBOOK).unwrap() },
		])
		.await;

		// Sunday: the homepage already shows Monday's rate.
		let rates = provider.fetch(&context("2026-10-04T16:00:00Z", true)).await.unwrap();
		assert_eq!(rates.len(), 10, "Friday from the workbook + Monday (homepage wins)");
		assert_eq!(find(&rates, "USD", "2026-10-02T04:00:00Z").unwrap().rate, Decimal::from_str("866.5612").unwrap());
		let monday = find(&rates, "USD", "2026-10-05T04:00:00Z").unwrap();
		assert_eq!(monday.raw["id"], "dolar", "homepage row kept for its value date");
		assert_eq!(requested.lock().unwrap().as_slice(), ["/", "/files/2_1_2d26_smc.xls"], "rate in force found: no previous quarter");

		// Scheduled fetches only read the homepage.
		let (provider, requested) = provider_with(vec![
			mock_http::Route { path: "/", status: StatusCode::OK, body: homepage("2026-10-05", "871,36890000") },
		])
		.await;
		let rates = provider.fetch(&context("2026-10-04T16:00:00Z", false)).await.unwrap();
		assert_eq!(rates.len(), 5);
		assert_eq!(requested.lock().unwrap().as_slice(), ["/"]);
	}

	#[tokio::test]
	async fn missing_workbooks_fall_back_to_the_homepage() {
		use axum::http::StatusCode;
		let (provider, requested) = provider_with(vec![
			mock_http::Route { path: "/", status: StatusCode::OK, body: homepage("2026-10-05", "871,36890000") },
		])
		.await;
		let rates = provider.fetch(&context("2026-10-04T16:00:00Z", true)).await.unwrap();
		assert_eq!(rates.len(), 5);
		assert_eq!(
			requested.lock().unwrap().as_slice(),
			["/", "/files/2_1_2d26_smc.xls", "/files/2_1_2c26_smc.xls"],
			"no rate in force in this quarter's (missing) file → previous quarter tried"
		);
	}

	#[tokio::test]
	async fn invalid_certificate_is_rejected_unless_accepted() {
		let url = mock_http::serve_self_signed(homepage("2026-10-05", "871,36890000")).await;
		let provider = BcvProvider::with_endpoints(format!("{url}/"), format!("{url}/files/"));
		let strict = context("2026-10-04T16:00:00Z", false);

		let Err(ProviderError::Network(error)) = provider.fetch(&strict).await else { panic!("must reject the certificate") };
		assert!(root_cause(&error).contains("certificate"), "{}", root_cause(&error));

		let accepted = FetchContext { accept_invalid_certs: true, ..strict.clone() };
		assert_eq!(provider.fetch(&accepted).await.unwrap().len(), 5);
		assert!(provider.fetch(&strict).await.is_err(), "validated again on the next fetch");
	}

	/// Real upstream call, certificate validated; opt-in with
	/// `LIVE_PROVIDER_TESTS=1` so CI never depends on third-party availability.
	#[tokio::test]
	async fn live_fetch() {
		if std::env::var("LIVE_PROVIDER_TESTS").as_deref() != Ok("1") {
			return;
		}
		let provider = BcvProvider::new();
		let ctx = FetchContext::new(Duration::from_secs(40), "test");
		let homepage = provider.fetch(&ctx).await.unwrap();
		assert_eq!(homepage.len(), 5);
		let history = provider.history(&ctx).await;
		assert!(!history.is_empty(), "workbook downloaded and parsed");
		println!("BCV live: {:?}", homepage.iter().map(|rate| (&rate.currency, rate.published_at.to_rfc3339(), rate.rate.to_string())).collect::<Vec<_>>());
		println!("BCV live workbook: {} rates", history.len());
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
			trade_side: TradeSide::Mid,
			currency: currency.to_string(),
			rate,
			inverted_rate: Decimal::ONE.checked_div(rate),
			published_at,
			source_hash,
			raw: json!({}),
		}
	}
}
