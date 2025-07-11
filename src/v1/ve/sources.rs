// src/v1/ve/sources.rs

use actix_web::{web, HttpResponse, Responder};
use log::info;
use chrono::Utc;

use crate::models::{SourceInfo, SourcesListResponse};

// Handler for the /v1/ve path, listing available exchange rate sources.
// #[get("/")] // Matches /v1/ve/ (when scoped under /v1/ve)
// #[get("")] // Matches /v1/ve (when scoped under /v1/ve)
pub async fn list_sources_handler() -> impl Responder {
	info!("Request received for /v1/ve or /v1/ve/");
	let mut sources: Vec<SourceInfo> = Vec::new();

	let bcv_source: SourceInfo = SourceInfo {
		name: "BCV".to_string(),
		description: "Official exchange rates from the Central Bank of Venezuela.".to_string(),
		base_url: "/v1/ve/bcv".to_string(), // Base path for BCV rates
	};
	sources.push(bcv_source);

	// Add other sources here as they are implemented
	// let dollar_today_source: SourceInfo = SourceInfo {
	// 	name: "BCV".to_string(),
	// 	description: "Official exchange rates from the Central Bank of Venezuela.".to_string(),
	// 	base_url: "/v1/ve/bcv".to_string(), // Base path for BCV rates
	// };
	// sources.push(dollar_today_source);

	let response: SourcesListResponse = SourcesListResponse {
		sources,
		timestamp: Utc::now().to_rfc3339(),
	};

	HttpResponse::Ok().json(response)
}


// Function to configure the sources service.
pub fn sources_service_config(cfg: &mut web::ServiceConfig) {
	cfg.service(
		web::resource("/")
			.route(web::get().to(list_sources_handler))
	)
	.service(
		web::resource("")
			.route(web::get().to(list_sources_handler))
	);
}
