// src/config/app.rs
//
// Every setting of the binary in one value. `main` loads it before touching
// any dependency, so a bad variable fails fast with the whole list instead
// of surfacing as a silent default (or a 500) later.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use super::reader::{ConfigErrors, EnvSource, ProcessEnv, Reader};
use crate::auth::rate_limit::RateLimitConfig;
use crate::auth::AuthConfig;
use crate::cache::CacheConfig;
use crate::db::DatabaseConfig;
use crate::notifications::stream::StreamConfig;
use crate::notifications::NotificationsConfig;
use crate::providers::resilience::ResilienceConfig;
use crate::providers::ProvidersConfig;
use crate::scheduler::SchedulerConfig;

const DEFAULT_PORT: u16 = 8181;
const DEFAULT_PROBLEM_BASE_URL: &str = "https://api.dolaraldia.com/errors";

/// How strictly the binary treats its dependencies (`APP_MODE`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AppMode {
	/// Default. Use the database / external cache when configured; if they
	/// are unreachable at startup, log and keep serving (stateless mode,
	/// in-memory cache).
	Auto,
	/// Production. The database is required, and the database and the
	/// external cache (when configured) must be reachable and migrated at
	/// startup — otherwise the process exits instead of serving degraded.
	Persistent,
	/// No database even if one is configured: live fetches bounded by the
	/// cache only.
	Stateless,
}

/// Which workloads this process runs (`APP_ROLE`). Lets the HTTP tier and
/// the background jobs scale (and fail) independently: N `api` replicas +
/// one `worker`, or `all` in a single process.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AppRole {
	/// Default. HTTP API and background jobs in one process.
	All,
	/// HTTP API only: rates, accounts, admin, SSE stream, API key usage
	/// flush. No scheduler and no webhook dispatcher.
	Api,
	/// Background jobs only: scheduled fetches and the webhook dispatcher.
	/// Its HTTP listener serves `/health/*` alone, for orchestrator probes.
	Worker,
}

impl AppRole {
	pub fn as_str(&self) -> &'static str {
		match self {
			Self::All => "all",
			Self::Api => "api",
			Self::Worker => "worker",
		}
	}

	/// Serves the public HTTP API.
	pub fn serves_api(&self) -> bool {
		matches!(self, Self::All | Self::Api)
	}

	/// Runs scheduled fetches and the outbox (webhook) dispatcher.
	pub fn runs_jobs(&self) -> bool {
		matches!(self, Self::All | Self::Worker)
	}
}

impl AppMode {
	pub fn as_str(&self) -> &'static str {
		match self {
			Self::Auto => "auto",
			Self::Persistent => "persistent",
			Self::Stateless => "stateless",
		}
	}
}

/// `ALLOWED_ORIGINS`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AllowedOrigins {
	/// Unset or containing `*`: any origin (development).
	Any,
	List(Vec<String>),
}

#[derive(Debug, Clone)]
pub struct ServerConfig {
	/// `PORT` (default 8181).
	pub port:             u16,
	pub allowed_origins:  AllowedOrigins,
	/// `PROBLEM_TYPE_BASE_URL`: prefix of the RFC 7807 `type` URIs.
	pub problem_base_url: String,
}

/// Values request handlers and jobs need at runtime (`AppState::settings`).
#[derive(Debug, Clone)]
pub struct Settings {
	/// `VERSION` / `VERSION_DATE`, reported by `GET /v1`.
	pub version:          String,
	pub version_date:     String,
	/// `IMPORT_SPOOL_DIR`: where bulk-import uploads wait while a job runs.
	pub import_spool_dir: PathBuf,
	/// `SCHEDULER_LOCK_TTL_S`, mirrored from [`SchedulerConfig::lock_ttl`].
	pub fetch_lock_ttl:   Duration,
}

impl Default for Settings {
	fn default() -> Self {
		Self {
			version:          "0.0.1".to_string(),
			version_date:     "1970-01-01T00:00:00Z".to_string(),
			import_spool_dir: std::env::temp_dir().join("exchange-rates-imports"),
			fetch_lock_ttl:   SchedulerConfig::default().lock_ttl,
		}
	}
}

#[derive(Clone)]
pub struct AppConfig {
	pub mode:                  AppMode,
	pub role:                  AppRole,
	pub server:                ServerConfig,
	pub database:              DatabaseConfig,
	pub cache:                 CacheConfig,
	pub scheduler:             SchedulerConfig,
	/// `None` = accounts / API keys off (`JWT_SECRET` unset).
	pub auth:                  Option<AuthConfig>,
	/// `None` = no break-glass admin token.
	pub admin_token:           Option<Arc<str>>,
	pub rate_limits:           RateLimitConfig,
	/// `NOTIFICATIONS_ENABLED` (default on): run the outbox dispatcher.
	pub notifications_enabled: bool,
	pub notifications:         NotificationsConfig,
	pub stream:                StreamConfig,
	pub providers:             ProvidersConfig,
	/// `PROVIDER_CIRCUIT_*`: circuit breaker around every provider.
	pub provider_resilience:   ResilienceConfig,
	/// `SHUTDOWN_GRACE_PERIOD_S`.
	pub shutdown_grace:        Duration,
	/// `METRICS_PORT`; `None` = metrics off.
	pub metrics_port:          Option<u16>,
	pub settings:              Settings,
}

// Manual so the admin token never reaches logs; the other secrets are
// redacted by their own structs' `Debug`.
impl std::fmt::Debug for AppConfig {
	fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		formatter
			.debug_struct("AppConfig")
			.field("mode", &self.mode)
			.field("role", &self.role)
			.field("server", &self.server)
			.field("database", &self.database)
			.field("cache", &self.cache)
			.field("scheduler", &self.scheduler)
			.field("auth", &self.auth)
			.field("admin_token", &self.admin_token.as_ref().map(|_| "<redacted>"))
			.field("rate_limits", &self.rate_limits)
			.field("notifications_enabled", &self.notifications_enabled)
			.field("notifications", &self.notifications)
			.field("stream", &self.stream)
			.field("providers", &self.providers)
			.field("provider_resilience", &self.provider_resilience)
			.field("shutdown_grace", &self.shutdown_grace)
			.field("metrics_port", &self.metrics_port)
			.field("settings", &self.settings)
			.finish()
	}
}

/// A loaded configuration plus the warnings to log once tracing is up.
#[derive(Debug)]
pub struct Loaded {
	pub config:   AppConfig,
	pub warnings: Vec<String>,
}

impl AppConfig {
	/// Load from the process environment.
	pub fn from_env() -> Result<Loaded, ConfigErrors> {
		Self::load(&ProcessEnv)
	}

	pub fn load(source: &dyn EnvSource) -> Result<Loaded, ConfigErrors> {
		let mut reader = Reader::new(source);
		let role = match reader.one_of("APP_ROLE", &["all", "api", "worker"], "all") {
			"api" => AppRole::Api,
			"worker" => AppRole::Worker,
			_ => AppRole::All,
		};
		let mode = match reader.one_of("APP_MODE", &["auto", "persistent", "stateless"], "auto") {
			"persistent" => AppMode::Persistent,
			"stateless" => AppMode::Stateless,
			_ => AppMode::Auto,
		};

		let server = ServerConfig {
			port:             reader.positive("PORT", DEFAULT_PORT),
			allowed_origins:  read_origins(&mut reader),
			problem_base_url: read_problem_base_url(&mut reader),
		};
		let mut database = DatabaseConfig::read(&mut reader);
		let cache = CacheConfig::read(&mut reader);
		let scheduler = SchedulerConfig::read(&mut reader);
		let auth = AuthConfig::read(&mut reader);
		let admin_token = crate::admin::read_admin_token(&mut reader);
		let rate_limits = RateLimitConfig::read(&mut reader);
		let notifications_enabled = reader.flag("NOTIFICATIONS_ENABLED", true);
		let notifications = NotificationsConfig::read(&mut reader);
		let stream = StreamConfig::read(&mut reader);
		let providers = ProvidersConfig::read(&mut reader);
		let provider_resilience = ResilienceConfig::read(&mut reader);
		let shutdown_grace = crate::shutdown::read_grace_period(&mut reader);
		let metrics_port = crate::metrics::read_port(&mut reader);
		let defaults = Settings::default();
		let settings = Settings {
			version:          reader.string("VERSION").unwrap_or(defaults.version),
			version_date:     reader.string("VERSION_DATE").unwrap_or(defaults.version_date),
			import_spool_dir: reader.string("IMPORT_SPOOL_DIR").map_or(defaults.import_spool_dir, PathBuf::from),
			fetch_lock_ttl:   scheduler.lock_ttl,
		};

		// Rules that span several variables.
		match mode {
			AppMode::Persistent if database.url.is_none() => {
				reader.error("APP_MODE", "`persistent` needs a database: set `DB_URL` or `DB_HOST` + `DB_USER` + `DB_NAME`");
			}
			AppMode::Stateless if database.url.is_some() => {
				reader.warn("`APP_MODE=stateless`: the configured database is ignored.");
				database.url = None;
				database.migration_url = None;
			}
			_ => {}
		}
		if role == AppRole::Worker && database.url.is_none() {
			reader.error("APP_ROLE", "`worker` runs the scheduler and the webhook dispatcher, which need a database");
		}
		if role == AppRole::Worker && !scheduler.enabled && !notifications_enabled {
			reader.warn("`APP_ROLE=worker` with `SCHEDULER_ENABLED=N` and `NOTIFICATIONS_ENABLED=N` has nothing to run.");
		}
		if database.url.is_none() && auth.is_some() {
			reader.warn("`JWT_SECRET` is set but there is no database — accounts and API keys are off.");
		}
		if server.port == metrics_port.unwrap_or(0) {
			reader.error("METRICS_PORT", "must differ from `PORT` (metrics are never served on the public port)");
		}

		let config = Self {
			mode,
			role,
			server,
			database,
			cache,
			scheduler,
			auth,
			admin_token,
			rate_limits,
			notifications_enabled,
			notifications,
			stream,
			providers,
			provider_resilience,
			shutdown_grace,
			metrics_port,
			settings,
		};
		reader.finish().map(|warnings| Loaded { config, warnings })
	}

	/// One line per area for the startup log. Never contains secrets.
	pub fn summary(&self) -> Vec<String> {
		let on_off = |value: bool| if value { "on" } else { "off" };
		vec![
			format!(
				"mode={} role={} port={} metrics_port={:?}",
				self.mode.as_str(),
				self.role.as_str(),
				self.server.port,
				self.metrics_port
			),
			format!(
				"database={} migrations_on_start={} pool_max={}",
				if self.database.url.is_some() { "configured" } else { "none" },
				self.database.run_migrations,
				self.database.max_connections
			),
			format!("cache={}", if self.cache.external_url.is_some() { "external" } else { "in-memory" }),
			format!(
				"scheduler={} reload={:?} lock_ttl={:?}",
				on_off(self.scheduler.enabled),
				self.scheduler.reload_interval,
				self.scheduler.lock_ttl
			),
			format!(
				"accounts={} admin_token={} rate_limits(anon={}/min auth={}/min login={}/15min proxy_hops={})",
				on_off(self.auth.is_some()),
				on_off(self.admin_token.is_some()),
				self.rate_limits.anonymous_per_minute,
				self.rate_limits.auth_per_minute,
				self.rate_limits.login_per_account,
				self.rate_limits.trusted_proxy_hops
			),
			format!(
				"notifications={} webhooks={} sse={}",
				on_off(self.notifications_enabled),
				on_off(self.notifications.signing_key.is_some()),
				on_off(self.notifications.sse_enabled)
			),
			format!(
				"providers={} banxico={} shutdown_grace={:?}",
				self.providers.enabled.as_ref().map_or_else(|| "all".to_string(), |codes| codes.join(",")),
				on_off(self.providers.banxico_token.is_some()),
				self.shutdown_grace
			),
		]
	}
}

fn read_origins(reader: &mut Reader) -> AllowedOrigins {
	let Some(raw) = reader.string("ALLOWED_ORIGINS") else {
		return AllowedOrigins::Any;
	};
	if raw.contains('*') {
		return AllowedOrigins::Any;
	}
	let mut origins = Vec::new();
	for origin in raw.split(',').map(str::trim).filter(|origin| !origin.is_empty()) {
		if origin.parse::<axum::http::HeaderValue>().is_ok() && origin.contains("://") {
			origins.push(origin.to_string());
		} else {
			reader.error("ALLOWED_ORIGINS", format!("`{origin}` is not an origin like `https://example.com`"));
		}
	}
	AllowedOrigins::List(origins)
}

fn read_problem_base_url(reader: &mut Reader) -> String {
	match reader.string("PROBLEM_TYPE_BASE_URL") {
		None => DEFAULT_PROBLEM_BASE_URL.to_string(),
		Some(url) if url.starts_with("https://") || url.starts_with("http://") => url.trim_end_matches('/').to_string(),
		Some(url) => {
			reader.error("PROBLEM_TYPE_BASE_URL", format!("`{url}` must be an http(s) URL"));
			DEFAULT_PROBLEM_BASE_URL.to_string()
		}
	}
}

#[cfg(test)]
mod tests {
	use super::*;
	use crate::config::MapSource;

	fn load(pairs: &[(&str, &str)]) -> Result<Loaded, ConfigErrors> {
		AppConfig::load(&MapSource::new(pairs))
	}

	#[test]
	fn an_empty_environment_is_a_valid_dev_setup() {
		let loaded = load(&[]).unwrap();
		let config = loaded.config;
		assert_eq!(config.mode, AppMode::Auto);
		assert_eq!(config.server.port, 8181);
		assert_eq!(config.server.allowed_origins, AllowedOrigins::Any);
		assert!(config.database.url.is_none() && config.auth.is_none() && config.metrics_port.is_none());
		assert!(config.notifications_enabled && config.notifications.sse_enabled);
		assert_eq!(config.server.problem_base_url, DEFAULT_PROBLEM_BASE_URL);
	}

	#[test]
	fn all_problems_are_reported_together() {
		let errors = load(&[
			("PORT", "eighty"),
			("SCHEDULER_ENABLED", "sometimes"),
			("JWT_SECRET", "short"),
			("RATE_LIMIT_ANON_PER_MIN", "-1"),
			("SSE_MAX_CONNECTIONS", "0"),
			("APP_MODE", "prod"),
		])
		.unwrap_err();
		let mut keys: Vec<&str> = errors.0.iter().map(|error| error.key.as_str()).collect();
		keys.sort_unstable();
		assert_eq!(
			keys,
			["APP_MODE", "JWT_SECRET", "PORT", "RATE_LIMIT_ANON_PER_MIN", "SCHEDULER_ENABLED", "SSE_MAX_CONNECTIONS"]
		);
	}

	#[test]
	fn persistent_mode_requires_a_database() {
		let errors = load(&[("APP_MODE", "persistent")]).unwrap_err();
		assert_eq!(errors.0[0].key, "APP_MODE");
		let loaded = load(&[("APP_MODE", "persistent"), ("DB_URL", "postgres://u:p@h/db")]).unwrap();
		assert_eq!(loaded.config.mode, AppMode::Persistent);
	}

	#[test]
	fn roles() {
		assert_eq!(load(&[]).unwrap().config.role, AppRole::All);
		let api = load(&[("APP_ROLE", "API")]).unwrap().config.role;
		assert!(api.serves_api() && !api.runs_jobs());
		let errors = load(&[("APP_ROLE", "worker")]).unwrap_err();
		assert_eq!(errors.0[0].key, "APP_ROLE", "worker needs a database");
		let worker = load(&[("APP_ROLE", "worker"), ("DB_URL", "postgres://u:p@h/db")]).unwrap().config.role;
		assert!(!worker.serves_api() && worker.runs_jobs());
		assert_eq!(load(&[("APP_ROLE", "cron")]).unwrap_err().0[0].key, "APP_ROLE");
	}

	#[test]
	fn stateless_mode_drops_the_database() {
		let loaded = load(&[("APP_MODE", "stateless"), ("DB_URL", "postgres://u:p@h/db")]).unwrap();
		assert!(loaded.config.database.url.is_none() && loaded.config.database.migration_url.is_none());
		assert!(loaded.warnings.iter().any(|warning| warning.contains("ignored")));
	}

	#[test]
	fn origins_are_validated() {
		let loaded = load(&[("ALLOWED_ORIGINS", "https://a.com, https://b.com")]).unwrap();
		assert_eq!(
			loaded.config.server.allowed_origins,
			AllowedOrigins::List(vec!["https://a.com".to_string(), "https://b.com".to_string()])
		);
		assert_eq!(load(&[("ALLOWED_ORIGINS", "*")]).unwrap().config.server.allowed_origins, AllowedOrigins::Any);
		assert!(load(&[("ALLOWED_ORIGINS", "https://a.com,not an origin")]).is_err());
	}

	#[test]
	fn metrics_never_share_the_public_port() {
		let errors = load(&[("PORT", "9000"), ("METRICS_PORT", "9000")]).unwrap_err();
		assert_eq!(errors.0[0].key, "METRICS_PORT");
	}

	#[test]
	fn secrets_never_reach_the_summary_or_debug() {
		let loaded = load(&[
			("DB_URL", "postgres://u:db-pass-123@h/db"),
			("JWT_SECRET", "jwt-secret-jwt-secret-jwt-secret-xx"),
			("ADMIN_API_TOKEN", "admin-token-admin-token-admin-token"),
			("WEBHOOK_SIGNING_KEY", "signing-key-signing-key-signing-key"),
			("BANXICO_TOKEN", "banxico-token-value"),
		])
		.unwrap();
		let rendered = format!("{:?}\n{}", loaded.config, loaded.config.summary().join("\n"));
		for secret in ["db-pass-123", "jwt-secret", "admin-token", "signing-key", "banxico-token"] {
			assert!(!rendered.contains(secret), "`{secret}` leaked:\n{rendered}");
		}
	}
}
