use actix_web::{web, HttpResponse, Responder};
use log::info;
use crate::models::RateResponse;

const BCV_SOURCE_NAME: &str = "BCV";

// Handler for dollar exchange rate inquiry
// #[get("/usd")] // The path is now just /usd because it will be mounted in /api/ve/bcv
pub async fn get_usd_rate_handler() -> impl Responder {
	info!("Petición recibida para /api/ve/bcv/usd");
	let response: RateResponse = RateResponse::default()
		.set_currency("USD")
		.set_percent_difference(0.62)
		.set_amount_difference(0.61)
		.set_price(98.51)
		.set_price_old(97.9)
		.set_source(BCV_SOURCE_NAME)
		.set_timestamp("2025-06-07T16:07:00Z")
		.set_symbol(">")
	;
	HttpResponse::Ok().json(response)
}

// Handler for euro exchange rate inquiry
// #[get("/eur")] // The route is now only /eur
pub async fn get_eur_rate_handler() -> impl Responder {
	info!("Petición recibida para /api/ve/bcv/eur");
	let response: RateResponse = RateResponse::default()
		.set_currency("EUR")
		.set_source(BCV_SOURCE_NAME)
		.set_timestamp("2025-06-07T16:07:00Z")
	;
	HttpResponse::Ok().json(response)
}

// A function to configure the BCV service
// This will group all BCV-related handlers under a prefix
pub fn bcv_service_config(cfg: &mut web::ServiceConfig) {
	// cfg.service(get_usd_rate_handler)
	// .service(get_eur_rate_handler);

	// Configure USD routes
	cfg.service(
		web::resource("/usd") // Matches /api/ve/bcv/usd/
			.route(web::get().to(get_usd_rate_handler))
	)
	.service(
		web::resource("/usd/") // Explicitly match with trailing slash (if it's not handled by the first one)
			.route(web::get().to(get_usd_rate_handler))
	);

	// Configure EUR routes
	cfg.service(
		web::resource("/eur") // Matches /api/ve/bcv/eur/
			.route(web::get().to(get_eur_rate_handler))
	)
	.service(
		web::resource("/eur/") // Explicitly match with trailing slash (if it's not handled by the first one)
			.route(web::get().to(get_eur_rate_handler))
	);
}
