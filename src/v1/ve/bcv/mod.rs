// src/v1/ve/bcv/mod.rs

use actix_web::{web, HttpResponse, Responder};
use chrono::Utc;
use crate::{models::RatesListResponse, scrapers::ve::bcv_scraper};
use log::{error, info};

// Handler for `United States Dollar` exchange rate inquiry
// #[get("/")] // The path is now just /usd because it will be mounted in /v1/ve/bcv
pub async fn get_bcv_rates_handler() -> impl Responder {
	info!("Request receibed for /v1/ve/bcv/usd");
	// HttpResponse::Ok().json(response)
	match bcv_scraper::fetch_bcv_rates().await {
		Ok(rates) => {
			// Take the timestamp from the first rate, or fallback to current UTC
			let timestamp: String = Utc::now().to_rfc3339();
			let response: RatesListResponse = RatesListResponse {
				source: bcv_scraper::SOURCE.to_string(),
				base_url: bcv_scraper::BASE_URL.to_string(),
				timestamp,
				base_currency: bcv_scraper::BASE_CURRENCY.to_string(),
				rates: rates
			};
			// Find rate for USD
			HttpResponse::Ok().json(response)
		},
		Err(e) => {
			error!("Failed to fetch BCV rates: {}", e);
			HttpResponse::InternalServerError().body(format!("Failed to get USD rate: {}", e))
		}
	}
}

// Handler for `United States Dollar` exchange rate inquiry
// #[get("/usd")] // The path is now just /usd because it will be mounted in /v1/ve/bcv
pub async fn get_usd_rate_handler() -> impl Responder {
	info!("Request receibed for /v1/ve/bcv/usd");
	// HttpResponse::Ok().json(response)
	match bcv_scraper::fetch_bcv_rates().await {
		Ok(rates) => {
			// Find rate for USD
			if let Some(usd_rate) = rates.into_iter().find(|rate| rate.currency == Some("USD".to_string())) {
				HttpResponse::Ok().json(usd_rate)
			} else {
				error!("USD rate not found after scraping BCV.");
				HttpResponse::NotFound().body("USD rate not found")
			}
		},
		Err(e) => {
			error!("Failed to fetch BCV rates: {}", e);
			HttpResponse::InternalServerError().body(format!("Failed to get USD rate: {}", e))
		}
	}
}

// Handler for `Euro` exchange rate inquiry
// #[get("/eur")] // The route is now only /eur
pub async fn get_eur_rate_handler() -> impl Responder {
	info!("Request receibed for /v1/ve/bcv/eur");
	match bcv_scraper::fetch_bcv_rates().await {
		Ok(rates) => {
			// Find rate for EUR
			if let Some(eur_rate) = rates.into_iter().find(|rate| rate.currency == Some("EUR".to_string())) {
				HttpResponse::Ok().json(eur_rate)
			} else {
				error!("EUR rate not found after scraping BCV.");
				HttpResponse::NotFound().body("EUR rate not found")
			}
		},
		Err(e) => {
			error!("Failed to fetch BCV rates: {}", e);
			HttpResponse::InternalServerError().body(format!("Failed to get EUR rate: {}", e))
		}
	}
}

// Handler for `Chinese Yuan Renminbi`` exchange rate inquiry
// #[get("/cny")] // The route is now only /cny
pub async fn get_cny_rate_handler() -> impl Responder {
	info!("Request receibed for /v1/ve/bcv/cny");
	match bcv_scraper::fetch_bcv_rates().await {
		Ok(rates) => {
			// Find rate for CNY
			if let Some(cny_rate) = rates.into_iter().find(|rate| rate.currency == Some("CNY".to_string())) {
				HttpResponse::Ok().json(cny_rate)
			} else {
				error!("CNY rate not found after scraping BCV.");
				HttpResponse::NotFound().body("CNY rate not found")
			}
		},
		Err(e) => {
			error!("Failed to fetch BCV rates: {}", e);
			HttpResponse::InternalServerError().body(format!("Failed to get CNY rate: {}", e))
		}
	}
}

// Handler for `Russian Rouble` exchange rate inquiry
// #[get("/rub")] // The route is now only /rub
pub async fn get_rub_rate_handler() -> impl Responder {
	info!("Request receibed for /v1/ve/bcv/rub");
	match bcv_scraper::fetch_bcv_rates().await {
		Ok(rates) => {
			// Find rate for RUB
			if let Some(rub_rate) = rates.into_iter().find(|rate| rate.currency == Some("RUB".to_string())) {
				HttpResponse::Ok().json(rub_rate)
			} else {
				error!("RUB rate not found after scraping BCV.");
				HttpResponse::NotFound().body("RUB rate not found")
			}
		},
		Err(e) => {
			error!("Failed to fetch BCV rates: {}", e);
			HttpResponse::InternalServerError().body(format!("Failed to get RUB rate: {}", e))
		}
	}
}

// Handler for `Turkish Lira` exchange rate inquiry
// #[get("/try")] // The route is now only /try
pub async fn get_try_rate_handler() -> impl Responder {
	info!("Request receibed for /v1/ve/bcv/try");
	match bcv_scraper::fetch_bcv_rates().await { // Llama a la función del scraper
		Ok(rates) => {
			// Find rate for TRY
			if let Some(try_rate) = rates.into_iter().find(|rate| rate.currency == Some("TRY".to_string())) {
				HttpResponse::Ok().json(try_rate)
			} else {
				error!("TRY rate not found after scraping BCV.");
				HttpResponse::NotFound().body("TRY rate not found")
			}
		},
		Err(e) => {
			error!("Failed to fetch BCV rates: {}", e);
			HttpResponse::InternalServerError().body(format!("Failed to get TRY rate: {}", e))
		}
	}
}

// A function to configure the BCV service
// This will group all BCV-related handlers under a prefix
pub fn bcv_service_config(cfg: &mut web::ServiceConfig) {
	// cfg.service(get_usd_rate_handler)
	// .service(get_eur_rate_handler);

	// Configure BCV root routes
	cfg.service(
		web::resource("") // Matches /v1/ve/bcv/usd/
			.route(web::get().to(get_bcv_rates_handler))
	)
	.service(
		web::resource("/") // Explicitly match with trailing slash (if it's not handled by the first one)
			.route(web::get().to(get_bcv_rates_handler))
	);

	// Configure USD routes
	cfg.service(
		web::resource("/usd") // Matches /v1/ve/bcv/usd/
			.route(web::get().to(get_usd_rate_handler))
	)
	.service(
		web::resource("/usd/") // Explicitly match with trailing slash (if it's not handled by the first one)
			.route(web::get().to(get_usd_rate_handler))
	)
	.service(
		web::resource("/USD")
			.route(web::get().to(get_usd_rate_handler))
	)
	.service(
		web::resource("/USD/")
			.route(web::get().to(get_usd_rate_handler))
	);

	// Configure EUR routes
	cfg.service(
		web::resource("/eur") // Matches /v1/ve/bcv/eur/
			.route(web::get().to(get_eur_rate_handler))
	)
	.service(
		web::resource("/eur/") // Explicitly match with trailing slash (if it's not handled by the first one)
			.route(web::get().to(get_eur_rate_handler))
	)
	.service(
		web::resource("/EUR")
			.route(web::get().to(get_eur_rate_handler))
	)
	.service(
		web::resource("/EUR/")
			.route(web::get().to(get_eur_rate_handler))
	);

	// Configure CNY routes
	cfg.service(
		web::resource("/cny") // Matches /v1/ve/bcv/cny/
			.route(web::get().to(get_cny_rate_handler))
	)
	.service(
		web::resource("/cny/") // Explicitly match with trailing slash (if it's not handled by the first one)
			.route(web::get().to(get_cny_rate_handler))
	)
	.service(
		web::resource("/CNY")
			.route(web::get().to(get_cny_rate_handler))
	)
	.service(
		web::resource("/CNY/")
			.route(web::get().to(get_cny_rate_handler))
	);

	// Configure RUB routes
	cfg.service(
		web::resource("/rub") // Matches /v1/ve/bcv/rub/
			.route(web::get().to(get_rub_rate_handler))
	)
	.service(
		web::resource("/rub/") // Explicitly match with trailing slash (if it's not handled by the first one)
			.route(web::get().to(get_rub_rate_handler))
	)
	.service(
		web::resource("/RUB")
			.route(web::get().to(get_rub_rate_handler))
	)
	.service(
		web::resource("/RUB/")
			.route(web::get().to(get_rub_rate_handler))
	);

	// Configure TRY routes
	cfg.service(
		web::resource("/try") // Matches /v1/ve/bcv/try/
			.route(web::get().to(get_try_rate_handler))
	)
	.service(
		web::resource("/try/") // Explicitly match with trailing slash (if it's not handled by the first one)
			.route(web::get().to(get_try_rate_handler))
	)
	.service(
		web::resource("/TRY")
			.route(web::get().to(get_try_rate_handler))
	)
	.service(
		web::resource("/TRY/")
			.route(web::get().to(get_try_rate_handler))
	);
}
