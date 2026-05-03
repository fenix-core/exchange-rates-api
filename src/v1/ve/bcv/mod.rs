// src/v1/ve/bcv/mod.rs

use axum::{extract::Path, Json};
use chrono::Utc;
use tracing::{error, info};

use crate::error::AppError;
use crate::models::{RatesListResponse, RateResponse};
use crate::scrapers::ve::bcv_scraper;

// Root handler for `/v1/ve/bcv` and `/v1/ve/bcv/` — returns every supported rate.
pub async fn get_bcv_rates_handler() -> Result<Json<RatesListResponse>, AppError> {
	info!("Request received for /v1/ve/bcv");

	let rates = bcv_scraper::fetch_bcv_rates()
		.await
		.map_err(|e| {
			error!("Failed to fetch BCV rates: {e}");
			AppError::Upstream(e)
		})?;

	let response = RatesListResponse {
		source: bcv_scraper::SOURCE.to_string(),
		base_url: bcv_scraper::BASE_URL.to_string(),
		timestamp: Utc::now().to_rfc3339(),
		base_currency: bcv_scraper::BASE_CURRENCY.to_string(),
		rates,
	};

	Ok(Json(response))
}

// Generic handler for `/v1/ve/bcv/{currency}`. Supports usd, eur, cny, rub, try
// (case-insensitive). Replaces the five per-currency handlers from the Actix version.
pub async fn get_currency_rate_handler(
	Path(currency): Path<String>,
) -> Result<Json<RateResponse>, AppError> {
	let currency_upper = currency.to_uppercase();
	info!("Request received for /v1/ve/bcv/{}", currency_upper);

	// Whitelist of currencies supported by BCV (mirrors CURRENCY_IDS in the scraper).
	const SUPPORTED: &[&str] = &["USD", "EUR", "CNY", "RUB", "TRY"];
	if !SUPPORTED.contains(&currency_upper.as_str()) {
		return Err(AppError::NotFound(format!(
			"currency `{currency_upper}` not supported by BCV; supported: {SUPPORTED:?}"
		)));
	}

	let rates = bcv_scraper::fetch_bcv_rates()
		.await
		.map_err(|e| {
			error!("Failed to fetch BCV rates: {e}");
			AppError::Upstream(e)
		})?;

	rates
		.into_iter()
		.find(|r| r.currency.as_deref() == Some(currency_upper.as_str()))
		.map(Json)
		.ok_or_else(|| {
			error!("{currency_upper} rate not found after scraping BCV.");
			AppError::NotFound(format!("{currency_upper} rate not found in BCV response"))
		})
}

