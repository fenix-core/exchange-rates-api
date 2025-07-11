// src/main.rs

use actix_cors::Cors;
use actix_web::http::{header, Method};
use actix_web::{web, App, HttpResponse, HttpServer};
use crate::app_state::AppState;
use dotenv::dotenv;
use std::env;
use std::sync::Once;
use log;

mod models;
mod app_state;

// Declare the complete module hierarchy here.
// Rust find src/v1/root.rs, and src/v1/ve/bcv/mod.rs
mod v1 {
	pub mod root; // Rust find src/v1/root.rs
	pub mod ve {
		pub mod bcv; // Rust find src/v1/ve/bcv/mod.rs
		pub mod sources;
	}
}

// mod scrapers {
// 	pub mod ve {
// 		pub mod bcv_scraper;
// 	};
// }
mod scrapers;

// import the configuration functions from their full paths.
use crate::v1::root::root_service_config;
use crate::v1::ve::bcv::bcv_service_config;
use crate::v1::ve::sources::sources_service_config;

// Una variable estática para asegurar que el mensaje de log de CORS se imprima solo una vez.
static CORS_LOG_ONCE: Once = Once::new(); // ¡Nuevo!

// The rest of the `main.rs` code (api_info handler, main function) is the same
// as in the previous answer where the port was parameterized and /v1 was added.
// Just make sure the api_info handler is imported from api::root and not defined here.


fn configure_cors() -> Cors {
	let allowed_origins_str: Option<String> = env::var("ALLOWED_ORIGINS").ok();

	let cors_allow_all: Cors = Cors::default()
		.allow_any_origin()
		.allow_any_method()
		.allow_any_header()
		.max_age(3600)
	;

	match allowed_origins_str {
		Some(origins_value) if !origins_value.is_empty() => {
			// Checks if the wildcard ‘*’ is present
			if origins_value.contains('*') {
				CORS_LOG_ONCE.call_once(|| {
					log::warn!("the `ALLOWED_ORIGINS` contains '*', CORS setup to allow all (wildcard mode).");
				});
				cors_allow_all
			} else {
				// if `ALLOWED_ORIGINS` exists and with value, each
				CORS_LOG_ONCE.call_once(|| {
					log::info!("Setup CORS with allow origins: {}", origins_value);
				});
				let mut cors: Cors = Cors::default();
				for origin in origins_value.split(',') {
					let trimmed_origin: &str = origin.trim();
					if !trimmed_origin.is_empty() {
						CORS_LOG_ONCE.call_once(|| {
							log::info!("Origin allow: {}", trimmed_origin);
						});
						cors = cors.allowed_origin(trimmed_origin);
					}
				}
				cors.allowed_methods(vec![
						Method::GET,
						Method::OPTIONS
					])
					.allowed_headers(vec![
						header::ACCEPT,
						header::AUTHORIZATION,
						header::CONTENT_TYPE
					])
					.max_age(3600)
			}
		},
		_ => {
			// Else `ALLOWED_ORIGINS` not exists or is empty, allow all (develop)
			CORS_LOG_ONCE.call_once(|| {
				log::warn!("The `ALLOWED_ORIGINS` no found or empty. CORS setup to allow all (only DEV).");
			});
			cors_allow_all
		}
	}
} 


// NOTE: THE HANDLER api_info MUST BE IN src/v1/root.rs
// AND THE MAIN FUNCTION SHOULD BE LIKE THIS:

// Main function that starts the server.
#[actix_web::main]
async fn main() -> std::io::Result<()> {
	dotenv().ok(); // Loading environment variables
	env_logger::init_from_env(env_logger::Env::new().default_filter_or("info")); // Configure logger

	let server_port: u16 = match env::var("PORT") {
		Ok(value_str) => {
			match value_str.parse::<u16>() {
				Ok(value_int) => {
					value_int
				},
				Err(_) => {
					log::warn!("The `PORT` environment variable ({}) is not a valid number. It is set to 8081 by default.", value_str);
					8081
				}
			}
		},
		Err(_) => {
			log::info!("The `PORT` environment variable is not defined. It is set to 8081 by default.");
			8081
		}
	};

	let server_ip: &'static str = "0.0.0.0";
	log::info!("Actix Web Server listen on http://{}:{}", server_ip, server_port);
	log::info!("Available paths:");

	// Create the application state instance once
	let app_state: AppState = AppState::new(); // <-- Nuevo: Crea la instancia de AppState

	// log::info!("  ├── GET /v1");
	// log::info!("  ├── GET /v1/ve/");
	// log::info!("  ├── GET /v1/ve/bcv/usd");
	// log::info!("  └── GET /v1/ve/bcv/eur");
	// Use the dynamic method to log available paths
	for route in app_state.get_api_routes_from_sources() { // <-- Nuevo: Usa el método dinámico
		log::info!("  ├── GET {}", route);
	}


	HttpServer::new(move || {
		let cors_middleware: Cors = configure_cors();

		App::new()
			// .wrap(Logger::default())
			.wrap(actix_web::middleware::Logger::default())
			.wrap(cors_middleware)
			.app_data(
				web::Data::new(
					app_state.clone()
				)
			)
			// the root path response ok
			.route("/", web::get()
				.to(|| async {
					HttpResponse::Ok()
						.body("Currency Rates API RESTful")
				})
			)
			.service(
				// Mount the API root service under the prefix `/v1`.
				web::scope("/v1")
					.configure(root_service_config)
					.service(
						// Get sources `/v1/ve``
						web::scope("/ve")
							.configure(sources_service_config)
							.service(
								// Set up the BCV service under the prefix /v1/ve/bcv
								web::scope("/bcv")
									.configure(bcv_service_config) // Handles /v1/ve/bcv/usd, /v1/ve/bcv/eur
							)
					)
			)
	})
	.bind((server_ip, server_port))?
	.run()
	.await
}
