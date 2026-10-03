// src/app_state.rs

use std::sync::Arc;

use sqlx::PgPool;

use crate::cache::Cache;
use crate::models::SourceInfo;
use crate::providers::ProviderRegistry;

// Application state shared across all Axum handlers and the scheduler job runner.
//
// Holds the dependencies that consumers need to serve requests or fire
// scheduled fetches:
//   * `available_sources` — static catalog of rate sources for the
//     `/v1/{country}` listing endpoint.
//   * `pool` — runtime CRUD Postgres pool (uses the limited `exchange_rates_app`
//     role). `Option` because the binary can run without persistence in legacy
//     stateless mode — handlers must treat `None` as "skip the DB step".
//   * `cache` — unified cache façade (in-process or Redis-compatible).
//   * `admin_token` — shared bearer token guarding `/admin/*` until real
//     auth lands (Fase 4). `None` = admin routes not mounted.
//   * `provider_registry` — code-keyed lookup of `ExchangeProvider` impls.
//     The scheduler job runner resolves provider codes via this; HTTP
//     handlers can also use it once the legacy hand-wired scrapers are
//     fully retired.
//
// `PgPool`, `Cache`, `ProviderRegistry`, and `Arc` are all cheap to clone —
// under the hood they share state via reference counting, so `AppState: Clone`
// is essentially free.
#[derive(Clone)]
pub struct AppState {
	pub available_sources: Arc<Vec<SourceInfo>>,
	pub pool:              Option<PgPool>,
	pub cache:             Cache,
	pub provider_registry: ProviderRegistry,
	pub admin_token:       Option<Arc<str>>,
}

impl AppState {
	// Build the application state from the runtime dependencies wired in `main`.
	pub fn new(pool: Option<PgPool>, cache: Cache, provider_registry: ProviderRegistry) -> Self {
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
			pool,
			cache,
			provider_registry,
			admin_token: None,
		}
	}

	/// Enable the `/admin/*` routes behind `token`.
	pub fn with_admin_token(mut self, token: Option<Arc<str>>) -> Self {
		self.admin_token = token;
		self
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

// Manual `Debug` so the admin token never ends up in logs.
impl std::fmt::Debug for AppState {
	fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		formatter
			.debug_struct("AppState")
			.field("available_sources", &self.available_sources)
			.field("pool", &self.pool)
			.field("cache", &self.cache)
			.field("provider_registry", &self.provider_registry)
			.field("admin_token", &self.admin_token.as_ref().map(|_| "<redacted>"))
			.finish()
	}
}
