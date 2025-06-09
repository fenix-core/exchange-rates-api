use actix_web::{web, HttpResponse, Responder};
use log::info;
use chrono::{DateTime, Utc};
use crate::models::ApiInfoResponse;

// Handler `/api` path`
// #[get("/")] // The route is now just `/` because it will be mounted on `/api`
pub async fn api_info_handler() -> impl Responder {
	info!("Request received for /api");

	let app_version: String = env!("CARGO_PKG_VERSION").to_string();

	// Define available routes
	// It's best to keep this list consistent with how routes are registered
	// in main.rs or generate it more dynamically if the API grows significantly.
	let available_routes: Vec<String> = vec![
		"/api".to_string(),
		"/api/ve/bcv/usd".to_string(),
		"/api/ve/bcv/eur".to_string(),
	];

	let now: DateTime<Utc> = Utc::now();
	let timestamp: String = now.to_rfc3339();

	let response: ApiInfoResponse = ApiInfoResponse {
		version: app_version,
		available_routes,
		timestamp,
	};

	HttpResponse::Ok().json(response)
}

// Function to configure the root API service
pub fn root_service_config(cfg: &mut web::ServiceConfig) {
	// cfg.service(api_info);

	// We use web::resource() to define multiple routes for the same handler
	cfg.service(
		web::resource("/") // Matches /api/
			.route(web::get().to(api_info_handler)) // Binds GET requests to api_info_handler
	)
	.service(
		web::resource("") // Matches /api (the empty string within the scope)
			.route(web::get().to(api_info_handler)) // Binds GET requests to api_info_handler
	);
}
