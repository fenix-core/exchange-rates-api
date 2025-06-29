// src/app_state.rs

use std::sync::Arc;
use crate::models::SourceInfo;

// Application state structure to hold shared data.
//
// `Arc` (Atomic Reference Count) is used for thread-safe sharing of data
// across multiple worker threads.
#[derive(Debug, Clone)]
pub struct AppState {
	pub available_sources: Arc<Vec<SourceInfo>>,
	// Add other shared resources here, e.g., database connection pools, Redis clients.
}

impl AppState {
	// Creates a new instance of `AppState` with initial data.
	pub fn new() -> Self {
		let mut sources: Vec<SourceInfo> = Vec::new();

		// Dynamically add sources here. In a real app, this might come from a config file, DB, etc.
		let bcv_source: SourceInfo = SourceInfo {
			name: "BCV".to_string(),
			description: "Official exchange rates from the Central Bank of Venezuela.".to_string(),
			base_url: "/v1/ve/bcv".to_string(), // Base path for BCV rates
		};
		sources.push(bcv_source);

		// Example for a future source:
		// let dollar_today_source: SourceInfo = SourceInfo {
		// 	name: "BCV".to_string(),
		// 	description: "Official exchange rates from the Central Bank of Venezuela.".to_string(),
		// 	base_url: "/v1/ve/bcv".to_string(), // Base path for BCV rates
		// };
		// sources.push(dollar_today_source);

		AppState {
			available_sources: Arc::new(sources),
		}
	}

	// Generates a list of available API routes based on the configured sources.
	pub fn get_api_routes_from_sources(&self) -> Vec<String> {
		let mut routes: Vec<String> = vec![
			"/".to_string(), // Root path
			"/v1".to_string(), // API v1 root
			"/v1/ve".to_string(), // List sources path
		];

		for source in self.available_sources.iter() {
			// For each source, add its specific currency endpoints
			routes.push(format!("{}/usd", source.base_url));
			routes.push(format!("{}/eur", source.base_url));
			routes.push(format!("{}/cny", source.base_url));
			routes.push(format!("{}/rub", source.base_url));
			routes.push(format!("{}/try", source.base_url));
			// Add other specific routes for this source if applicable
		}
		routes
	}

}
