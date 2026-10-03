// src/models.rs

use std::collections::BTreeMap;

use rust_decimal::Decimal;
use serde::{Serialize, Deserialize};

// App Info response on `/v1` path`
#[derive(Deserialize, Serialize, Debug, Clone)]
pub struct ApiInfoResponse {
	pub version: String,
	pub version_date: String,
	pub available_routes: Vec<String>,
	pub timestamp: String,
}


// Currency Rate structure definition response.
//
// All monetary values use `rust_decimal::Decimal` per ADR 0002 (never `f64`
// for money). The `#[serde(with = "...::str_option")]` attribute serializes
// each Decimal as a JSON string ("520.9142") rather than a float — preserving
// every significant digit when consumers parse the response.
#[derive(Deserialize, Serialize, Debug, Clone)]
pub struct RateResponse {
	pub source: Option<String>,
	pub currency: Option<String>,
	pub base_currency: Option<String>,
	pub timestamp: Option<String>,
	#[serde(with = "rust_decimal::serde::str_option")]
	pub rate: Option<Decimal>,
	#[serde(with = "rust_decimal::serde::str_option")]
	pub inverted_rate: Option<Decimal>,
	// difference
	#[serde(with = "rust_decimal::serde::str_option")]
	pub previous_rate: Option<Decimal>,
	#[serde(with = "rust_decimal::serde::str_option")]
	pub percent_difference: Option<Decimal>,
	#[serde(with = "rust_decimal::serde::str_option")]
	pub amount_difference: Option<Decimal>,
	pub status: Option<String>, // `<` down, `=` same, `>` up, `?` unknown. Compared to previous one.
	// Order-book providers (Binance P2P): which side, plus the robust
	// median and the number of ads averaged. Omitted for single-value
	// providers so their payload is unchanged.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub trade_side: Option<String>,
	#[serde(default, skip_serializing_if = "Option::is_none", with = "rust_decimal::serde::str_option")]
	pub median_rate: Option<Decimal>,
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub sample_size: Option<u32>,
	// Validity window of this rate. `valid_until` is open (`null`) until a
	// newer rate is published. `next_valid_from` appears on the rate in force
	// when the source already published the next one (`?next=true` serves it).
	// Real publication instant ("fecha de operación") and the local date
	// the rate applies from ("fecha valor"). For most sources they match;
	// BCV publishes Friday 16:00 a Monday value date. `timestamp` keeps its
	// historical meaning (value date for BCV) for `/v1` compatibility.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub published_at: Option<String>,
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub value_date: Option<String>,
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub valid_from: Option<String>,
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub valid_until: Option<String>,
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub next_valid_from: Option<String>,
	// `?promedio=true` (or `avg` / `average`) on a single-rate route: the
	// country average for this currency.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub average: Option<Box<RateResponse>>,
	// Aggregators (Dólar Promedio): the input rates, for auditability.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub contributing_sources: Option<serde_json::Value>,
}

// Default implementation to RateResponse struct
impl Default for RateResponse {
	fn default() -> Self {
		Self {
			source: None,
			base_currency: None,
			currency: None,
			timestamp: None,
			rate: None,
			inverted_rate: None,
			// difference
			previous_rate: None,
			percent_difference: None,
			amount_difference: None,
			status: None,
			trade_side: None,
			median_rate: None,
			sample_size: None,
			published_at: None,
			value_date: None,
			valid_from: None,
			valid_until: None,
			next_valid_from: None,
			average: None,
			contributing_sources: None,
		}
	}
}

// Implement methods for the builder pattern
impl RateResponse {
	// Note: The methods take `self` by value and return `Self` by value.
	// This allows method chaining.

	pub fn set_source(mut self, source: impl Into<String>) -> Self {
		self.source = Some(source.into());
		self
	}

	pub fn set_base_currency(mut self, base_currency: impl Into<String>) -> Self {
		self.base_currency = Some(base_currency.into());
		self
	}

	pub fn set_currency(mut self, currency: impl Into<String>) -> Self {
		self.currency = Some(currency.into());
		self
	}


	pub fn set_timestamp(mut self, timestamp: impl Into<String>) -> Self {
		self.timestamp = Some(timestamp.into());
		self
	}

	pub fn set_rate(mut self, rate: Decimal) -> Self {
		self.rate = Some(rate);
		self
	}

	pub fn set_inverted_rate(mut self, inverted_rate: Decimal) -> Self {
		self.inverted_rate = Some(inverted_rate);
		self
	}

	pub fn set_previous_rate(mut self, previous_rate: Decimal) -> Self {
		self.previous_rate = Some(previous_rate);
		self
	}

	pub fn set_percent_difference(mut self, percent_difference: Decimal) -> Self {
		self.percent_difference = Some(percent_difference);
		self
	}

	pub fn set_amount_difference(mut self, amount_difference: Decimal) -> Self {
		self.amount_difference = Some(amount_difference);
		self
	}

	pub fn set_status(mut self, status: impl Into<String>) -> Self {
		self.status = Some(status.into());
		self
	}
}

// Rates Available List
//
// `rates` is a map keyed by the quote currency code (e.g. "USD", "EUR") so
// consumers can do `rates["USD"]` directly. `BTreeMap` keeps the JSON output
// in deterministic alphabetical order — friendlier for caching and diffing
// than `HashMap`.
#[derive(Serialize, Deserialize, Debug, Clone)]
pub struct RatesListResponse {
	pub source: String,
	pub base_url: String,
	pub timestamp: String,
	pub base_currency: String,
	pub rates: BTreeMap<String, RateResponse>,
}

// Represents a source of exchange rates.
#[derive(Serialize, Deserialize, Debug, Clone)]
pub struct SourceInfo {
	pub name: String,
	pub description: String,
	pub base_url: String, // Example: where this source's rates can be found
}

// Response for the /v1/ve endpoint, listing available sources.
#[derive(Serialize, Deserialize, Debug, Clone)]
pub struct SourcesListResponse {
	pub timestamp: String,
	pub sources: Vec<SourceInfo>,
}
