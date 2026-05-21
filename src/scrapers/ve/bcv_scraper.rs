// src/scrapers/ve/bcv_scraper.rs

use std::collections::{BTreeMap, HashMap};
use std::str::FromStr;

use reqwest::{self, Client, Response, StatusCode};
use rust_decimal::Decimal;
use scraper::{Html, Selector};
use chrono::{DateTime, FixedOffset, NaiveDate, Utc, TimeZone};
use tracing::{info, error};

use crate::models::RateResponse; // Assuming RateResponse is in src/models.rs

pub const SOURCE: &str = "BCV";
pub const BASE_URL: &str = "https://www.bcv.org.ve/";
pub const BASE_CURRENCY: &str = "VES";
pub const CURRENCY_IDS: [&str; 5] = ["dolar", "euro", "yuan", "lira", "rublo"];

// Fetches and parses the exchange rates from the BCV website.
//
// Returns a map keyed by the quote currency code (USD, EUR, CNY, RUB, TRY) so
// callers can look up a single rate in O(log n) instead of scanning a Vec.
pub async fn fetch_bcv_rates() -> Result<BTreeMap<String, RateResponse>, String> {
	info!("Fetching BCV rates from: {}", BASE_URL);

	let client: Client = reqwest::Client::builder()
		.user_agent("Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/100.0.4896.127 Safari/537.36")
		// TODO: Add certs files (This note is good, keep it for production)
		.danger_accept_invalid_certs(true)
		.build()
		.map_err(|e| format!("Failed to create HTTP client: {}", e))?
	;

	let response: Response = client.get(BASE_URL)
		.send()
		.await
		.map_err(|e| format!("Failed to send request to BCV: {}", e))?
	;

	let status: StatusCode = response.status();
	if !status.is_success() {
		return Err(format!("BCV request failed with status: {}", status));
	}

	let body: String = response.text()
		.await
		.map_err(|e| format!("Failed to read response body: {}", e))?
	;

	let document: Html = Html::parse_document(&body);

	// Selectors
	let currency_row_selector: Selector = Selector::parse(r#"div.views-row.views-row-1 div[id]"#).unwrap();
	let currency_name_selector: Selector = Selector::parse("span").unwrap();
	let currency_value_selector: Selector = Selector::parse("div.centrado strong").unwrap();
	let date_selector: Selector = Selector::parse("span.date-display-single").unwrap();


	// Rates vector needs to be declared here.
	let mut extracted_timestamp: Option<String> = None;

	// --- Date Extraction Logic ---
	// Make sure this is the ONLY block for date extraction.
	// If you have a duplicate block above this, please remove it.
	if let Some(date_element) = document.select(&date_selector).next() {
		let date_text: String = date_element.text().collect::<String>().trim().to_string();

		// 1. Try to parse from 'content' attribute first (most reliable)
		if let Some(content_attr) = date_element.value().attr("content") {
			// content_attr is "2025-06-20T00:00:00-04:00"
			// We parse it as an RFC3339 string and then convert it to a standard RFC3339 string (UTC preferred).
			match DateTime::parse_from_rfc3339(content_attr) {
				Ok(datetime_with_offset) => {
					extracted_timestamp = Some(datetime_with_offset.with_timezone(&Utc).to_rfc3339());
					info!("Extracted and parsed timestamp from 'content' attribute: {}", extracted_timestamp.as_ref().unwrap());
				},
				Err(e) => {
					error!("Failed to parse date from 'content' attribute '{}': {}. Attempting to parse from text content.", content_attr, e);
				}
			}
		} else {
			info!("'content' attribute not found on date element. Attempting to parse from text content: {}", date_text);
		}

		// 2. If extracted_timestamp is still None (meaning content attribute failed or didn't exist),
		//    try to parse from the text content of the span.
		if extracted_timestamp.is_none() {
			// Example date_text: "Viernes, 20 Junio  2025"
			// We want to parse "20 Junio 2025"
			let parts: Vec<&str> = date_text.split(|c: char| !c.is_alphanumeric()).filter(|&s| !s.is_empty()).collect();
			// Expected parts: ["Viernes", "20", "Junio", "2025"] or ["20", "Junio", "2025"] if no weekday

			// Simplified parsing by trying to find the day, month, year.
			// This is still fragile but better than a fixed split for the *whole* string.
			if parts.len() >= 3 {
				let mut day_str = "";
				let mut month_str = "";
				let mut year_str = "";

				// Heuristic: Last part is usually year, second to last is month, before that is day
				if let Some(y) = parts.last() {
					year_str = y;
					if let Some(m) = parts.get(parts.len() - 2) {
						month_str = m;
						if let Some(d) = parts.get(parts.len() - 3) {
							day_str = d;
						}
					}
				}

				// If day_str is not a number, it might be the weekday, so shift
				if day_str.parse::<u32>().is_err() && parts.len() >= 4 {
					day_str = parts[parts.len() - 3];
					month_str = parts[parts.len() - 2];
					year_str = parts[parts.len() - 1];
				}

				let month_map: HashMap<&str, u32> = [
					("Enero", 1), ("Febrero", 2), ("Marzo", 3), ("Abril", 4),
					("Mayo", 5), ("Junio", 6), ("Julio", 7), ("Agosto", 8),
					("Septiembre", 9), ("Octubre", 10), ("Noviembre", 11), ("Diciembre", 12),
				].iter().cloned().collect();

				if let (Ok(day), Some(&month_num), Ok(year)) = (
					day_str.parse::<u32>(),
					month_map.get(month_str),
					year_str.parse::<i32>(),
				) {
					if let Some(naive_date) = NaiveDate::from_ymd_opt(year, month_num, day) {
						// Assuming 00:00:00 UTC-4 as the time.
						let fixed_offset = FixedOffset::west_opt(4 * 3600).unwrap_or_else(|| {
							error!("Failed to create fixed offset for UTC-4. Using UTC.");
							// handling its Option<FixedOffset> result.
							// FixedOffset::west_opt(0).unwrap() // Fallback to UTC if offset creation fails
							FixedOffset::east_opt(0).unwrap()
						});
						if let Some(datetime) = naive_date.and_hms_opt(0, 0, 0) {
							extracted_timestamp = Some(
								fixed_offset.from_local_datetime(&datetime)
									.single()
									.unwrap_or_else(|| {
										error!("Ambiguous or invalid datetime for offset. Using current UTC time as fallback for specific date.");
										Utc::now().fixed_offset() // Fallback if `single()` fails
									})
									.to_rfc3339()
							);
							info!("Parsed timestamp from text content: {}", extracted_timestamp.as_ref().unwrap());
						} else {
							error!("Failed to create datetime from NaiveDate. Falling back to current UTC.");
						}
					} else {
						error!("Failed to create NaiveDate from parts: {} {} {}. Falling back to current UTC.", day, month_str, year);
					}
				} else {
					error!("Failed to parse day/month/year from parts: {:?}. Falling back to current UTC.", parts);
				}
			} else {
				error!("Insufficient parts to parse date from text: '{}'. Falling back to current UTC.", date_text);
			}
		}
	} else {
		error!("Could not find date element on BCV page. Falling back to current UTC time.");
	}

	// Final fallback if no date was extracted successfully
	if extracted_timestamp.is_none() {
		extracted_timestamp = Some(Utc::now().to_rfc3339());
		error!("No date extracted, using current UTC time as fallback.");
	}



	// Iterate through each currency row (euro, yuan, lira, rublo, dolar).
	// Keyed by quote currency so callers can look up a single rate cheaply.
	let mut rates: BTreeMap<String, RateResponse> = BTreeMap::new();
	for element in document.select(&currency_row_selector) {
		let id: Option<&str> = element.value().id();
		let currency_code_opt: Option<String> = element.select(&currency_name_selector)
			.next()
			.map(|e| e.text().collect::<String>().trim().to_uppercase())
		;

		let currency_value_opt: Option<Decimal> = element.select(&currency_value_selector)
			.next()
			.and_then(|e| {
				let text: String = e.text().collect::<String>();
				// Spanish format: dot = thousands separator, comma = decimal separator.
				// Normalize to a parseable "1234.56" before handing to Decimal::from_str.
				let normalized = text.replace('.', "").replace(',', ".");
				Decimal::from_str(normalized.trim()).ok()
			});

		if let (Some(id_str), Some(currency_code), Some(rate)) = (id, currency_code_opt, currency_value_opt) {
			// Filter only the relevant IDs as defined in CURRENCY_IDS constant
			if CURRENCY_IDS.contains(&id_str) {
				info!("Found {} ({}): {}", id_str, currency_code, rate);

				// value of base currency to this currency — guard against div-by-zero.
				let inverted_rate: Decimal = Decimal::ONE
					.checked_div(rate)
					.unwrap_or(Decimal::ZERO);

				let rate_response: RateResponse = RateResponse::default()
					.set_source(SOURCE.to_string())
					.set_base_currency(BASE_CURRENCY.to_string())
					.set_currency(currency_code.clone())
					.set_timestamp(extracted_timestamp.clone().unwrap()) // It's guaranteed to be Some now
					.set_rate(rate)
					.set_inverted_rate(inverted_rate)
					//
					.set_previous_rate(Decimal::ZERO)
					.set_amount_difference(Decimal::ZERO)
					.set_percent_difference(Decimal::ZERO)
					.set_status(String::default())
				;
				rates.insert(currency_code, rate_response);
			}
		}
	}

	if rates.is_empty() {
		// Updated error message to reflect the actual filtered IDs
		Err(format!("No rates found for IDs {:?}. Check selectors or page structure.", CURRENCY_IDS))
	} else {
		Ok(rates)
	}
}
