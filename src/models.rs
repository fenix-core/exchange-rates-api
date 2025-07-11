// src/models.rs

use serde::{Serialize, Deserialize};

// App Info response on `/v1` path`
#[derive(Deserialize, Serialize, Debug, Clone)]
pub struct ApiInfoResponse {
	pub version: String,
	pub available_routes: Vec<String>,
	pub timestamp: String,
}


// Currency Rate structure definition response
#[derive(Deserialize, Serialize, Debug, Clone)]
pub struct RateResponse {
	pub source: Option<String>,
	pub currency: Option<String>,
	pub timestamp: Option<String>,
	// TODO: change to rate and rate_old
	pub price: Option<f64>,
	pub price_old: Option<f64>,
	// TODO: Add inverted_rate
	pub percent_difference: Option<f64>,
	pub amount_difference: Option<f64>,
	pub symbol: Option<String>, // `<` down, `=` same, `>` up, `?` unknown. Compared to previous one.
}

// Default implementation to RateResponse struct
impl Default for RateResponse {
	fn default() -> Self {
		Self {
			currency: None,
			percent_difference: None,
			amount_difference: None,
			price: None,
			price_old: None,
			source: None,
			timestamp: None,
			symbol: None,
		}
	}
}

// Implement methods for the builder pattern
impl RateResponse {
	// Note: The methods take `self` by value and return `Self` by value.
	// This allows method chaining.

	pub fn set_currency(mut self, currency: impl Into<String>) -> Self {
		self.currency = Some(currency.into());
		self
	}

	pub fn set_percent_difference(mut self, percent_difference: f64) -> Self {
		self.percent_difference = Some(percent_difference);
		self
	}

	pub fn set_amount_difference(mut self, amount_difference: f64) -> Self {
		self.amount_difference = Some(amount_difference);
		self
	}

	pub fn set_price(mut self, price: f64) -> Self {
		self.price = Some(price);
		self
	}

	pub fn set_price_old(mut self, price_old: f64) -> Self {
		self.price_old = Some(price_old);
		self
	}

	pub fn set_source(mut self, source: impl Into<String>) -> Self {
		self.source = Some(source.into());
		self
	}

	pub fn set_timestamp(mut self, timestamp: impl Into<String>) -> Self {
		self.timestamp = Some(timestamp.into());
		self
	}

	pub fn set_symbol(mut self, symbol: impl Into<String>) -> Self {
		self.symbol = Some(symbol.into());
		self
	}
}

// Rates Available List
#[derive(Serialize, Deserialize, Debug, Clone)]
pub struct RatesListResponse {
	pub source: String,
	pub base_url: String,
	pub timestamp: String,
	pub base_currency: String,
	pub rates: Vec<RateResponse>,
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
