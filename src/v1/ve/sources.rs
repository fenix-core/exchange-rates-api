use actix_web::{web, HttpResponse, Responder};
use log::info;
use chrono::Utc;

use crate::models::{SourceInfo, SourcesListResponse};

// Handler for the /v1/ve path, listing available exchange rate sources.
// #[get("/")] // Matches /v1/ve/ (when scoped under /v1/ve)
// #[get("")] // Matches /v1/ve (when scoped under /v1/ve)
pub async fn list_sources_handler() -> impl Responder {
	info!("Request received for /v1/ve or /v1/ve/");

	let bcv_source = SourceInfo {
		name: "BCV".to_string(),
		description: "Official exchange rates from the Central Bank of Venezuela.".to_string(),
		base_url: "/v1/ve/bcv".to_string(), // Base path for BCV rates
	};

	let mut sources = Vec::new();
	sources.push(bcv_source);

	// Add other sources here as they are implemented
	// sources.push(SourceInfo {
	//     name: "Dolartoday".to_string(),
	//     description: "Unofficial dollar exchange rate from Dolartoday.".to_string(),
	//     base_url: "/v1/ve/dolartoday".to_string(),
	// });

	let response = SourcesListResponse {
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
