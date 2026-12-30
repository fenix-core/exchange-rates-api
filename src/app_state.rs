// src/app_state.rs

use std::sync::Arc;

use sqlx::PgPool;

use crate::services::rate_store::{NullRateStore, PgRateStore, RateStore};
use crate::auth::rate_limit::RateLimitConfig;
use crate::auth::usage::UsageRecorder;
use crate::auth::AuthConfig;
use crate::cache::Cache;
use crate::config::Settings;
use crate::notifications::stream::EventHub;
use crate::notifications::NotificationsConfig;
use crate::providers::ProviderRegistry;
use crate::shutdown::Shutdown;

// Application state shared across all Axum handlers and the scheduler job runner.
//
// Holds the dependencies that consumers need to serve requests or fire
// scheduled fetches:
//   * `pool` — runtime CRUD Postgres pool (uses the limited `exchange_rates_app`
//     role). `Option` because the binary can run without persistence in legacy
//     stateless mode — handlers must treat `None` as "skip the DB step".
//   * `cache` — unified cache façade (in-process or Redis-compatible).
//   * `provider_registry` — code-keyed lookup of `ExchangeProvider` impls.
//     Drives the scheduler jobs, the `/v1/{country}/{provider}` routes and
//     the `/v1` route catalog.
//   * `admin_token` — shared bearer token guarding `/admin/*` until real
//     auth lands (Fase 4). `None` = admin routes not mounted.
//   * `auth` — JWT / API key settings (Fase 4). `None` = `/auth/*` and
//     `/me/*` not mounted.
//   * `rate_limits` — per-IP limits (anonymous `/v1`, `/auth/*`) and per-account sign-ins.
//   * `usage` — in-memory per-key usage deltas, flushed to `usage_counters`.
//   * `events` — this replica's SSE fan-out (`GET /v1/events`). `None` =
//     stream not mounted.
//   * `shutdown` — process lifecycle; `GET /health/ready` answers 503 once
//     shutdown has started.
//   * `settings` — runtime values from the startup configuration (version,
//     import spool directory, fetch lock TTL).
//
// `PgPool`, `Cache`, `ProviderRegistry`, and `Arc` are all cheap to clone —
// under the hood they share state via reference counting, so `AppState: Clone`
// is essentially free.
#[derive(Clone)]
pub struct AppState {
	pub pool:              Option<PgPool>,
	/// Storage of the rate read path: Postgres, or the null store without
	/// persistence. Decided here once so the read path never branches on
	/// `pool`.
	pub rate_store:        Arc<dyn RateStore>,
	pub cache:             Cache,
	pub provider_registry: ProviderRegistry,
	pub admin_token:       Option<Arc<str>>,
	pub notifications:     NotificationsConfig,
	pub auth:              Option<AuthConfig>,
	pub rate_limits:       RateLimitConfig,
	pub usage:             UsageRecorder,
	pub events:            Option<EventHub>,
	pub shutdown:          Shutdown,
	pub settings:          Arc<Settings>,
}

impl AppState {
	// Build the application state from the runtime dependencies wired in `main`.
	pub fn new(pool: Option<PgPool>, cache: Cache, provider_registry: ProviderRegistry) -> Self {
		let rate_store: Arc<dyn RateStore> = match pool.clone() {
			Some(pool) => Arc::new(PgRateStore::new(pool)),
			None => Arc::new(NullRateStore),
		};
		AppState {
			pool,
			rate_store,
			cache,
			provider_registry,
			admin_token: None,
			notifications: NotificationsConfig::default(),
			auth: None,
			rate_limits: RateLimitConfig::default(),
			usage: UsageRecorder::default(),
			events: None,
			shutdown: Shutdown::new(),
			settings: Arc::new(Settings::default()),
		}
	}

	/// Enable the `/admin/*` routes behind `token`.
	pub fn with_admin_token(mut self, token: Option<Arc<str>>) -> Self {
		self.admin_token = token;
		self
	}

	/// Enable `/auth/*` and `/me/*` with these settings.
	pub fn with_auth(mut self, auth: Option<AuthConfig>) -> Self {
		self.auth = auth;
		self
	}

	/// Per-IP rate limits.
	pub fn with_rate_limits(mut self, rate_limits: RateLimitConfig) -> Self {
		self.rate_limits = rate_limits;
		self
	}

	/// Notification channel settings (ADR 0013 stage 2).
	pub fn with_notifications(mut self, notifications: NotificationsConfig) -> Self {
		self.notifications = notifications;
		self
	}

	/// Enable `GET /v1/events` through this hub.
	pub fn with_event_hub(mut self, events: Option<EventHub>) -> Self {
		self.events = events;
		self
	}

	/// Share the process lifecycle (readiness reports draining).
	pub fn with_shutdown(mut self, shutdown: Shutdown) -> Self {
		self.shutdown = shutdown;
		self
	}

	/// Runtime values from the startup configuration.
	pub fn with_settings(mut self, settings: Settings) -> Self {
		self.settings = Arc::new(settings);
		self
	}

	/// Public routes served by this binary: the fixed entry points plus, per
	/// registered provider, its listing and one route per quote currency.
	pub fn get_api_routes(&self) -> Vec<String> {
		let mut routes: Vec<String> = vec!["/".to_string(), "/v1".to_string()];
		if self.events.is_some() && self.pool.is_some() {
			routes.push("/v1/events".to_string());
		}
		let mut countries: Vec<String> = Vec::new();

		for metadata in self.provider_registry.list_metadata() {
			let country = metadata.country_code.to_lowercase();
			if !countries.contains(&country) {
				routes.push(format!("/v1/{country}"));
				countries.push(country.clone());
			}
			let base = format!("/v1/{country}/{}", metadata.slug);
			routes.push(base.clone());
			if let Some(provider) = self.provider_registry.get(&metadata.code) {
				for currency in provider.supported_currencies() {
					routes.push(format!("{base}/{}", currency.to_lowercase()));
				}
			}
		}
		routes
	}
}

// Manual `Debug` so the admin token never ends up in logs.
impl std::fmt::Debug for AppState {
	fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		formatter
			.debug_struct("AppState")
			.field("pool", &self.pool)
			.field("cache", &self.cache)
			.field("provider_registry", &self.provider_registry)
			.field("admin_token", &self.admin_token.as_ref().map(|_| "<redacted>"))
			.field("notifications", &self.notifications)
			.field("auth", &self.auth)
			.field("rate_limits", &self.rate_limits)
			.field("events", &self.events)
			.field("shutdown", &self.shutdown)
			.field("settings", &self.settings)
			.finish()
	}
}
