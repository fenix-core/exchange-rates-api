// src/main.rs

use std::env;
use std::sync::Arc;
use std::time::Duration;

use axum::http::{HeaderName, HeaderValue, Method};
use dotenv::dotenv;
use tower::ServiceBuilder;
use tower_http::{
	compression::CompressionLayer,
	cors::{Any, CorsLayer},
	request_id::{MakeRequestUuid, PropagateRequestIdLayer, SetRequestIdLayer},
	timeout::TimeoutLayer,
	trace::TraceLayer,
};
use tracing::{info, warn};
use tracing_subscriber::{layer::SubscriberExt, util::SubscriberInitExt, EnvFilter};

use exchange_rate_api::app_state::AppState;
use exchange_rate_api::config::{AllowedOrigins, AppConfig, AppMode, Loaded};
use exchange_rate_api::db::DatabaseConfig;
use exchange_rate_api::providers::ProvidersConfig;
use exchange_rate_api::shutdown::Shutdown;
use exchange_rate_api::{cache, db, providers, routes, scheduler};

const REQUEST_ID_HEADER: &str = "x-request-id";

fn build_cors_layer(origins: &AllowedOrigins) -> CorsLayer {
	match origins {
		AllowedOrigins::Any => {
			warn!("`ALLOWED_ORIGINS` unset or `*` — CORS allows any origin (development only).");
			CorsLayer::new()
				.allow_origin(Any)
				.allow_methods(Any)
				.allow_headers(Any)
				.max_age(Duration::from_secs(3600))
		}
		AllowedOrigins::List(origins) => {
			info!(?origins, "CORS allowed origins.");
			let origins: Vec<HeaderValue> = origins.iter().filter_map(|origin| origin.parse().ok()).collect();
			CorsLayer::new()
				.allow_origin(origins)
				.allow_methods([Method::GET, Method::OPTIONS])
				.allow_headers([
					HeaderName::from_static("accept"),
					HeaderName::from_static("authorization"),
					HeaderName::from_static("content-type"),
				])
				.max_age(Duration::from_secs(3600))
		}
	}
}

fn init_tracing() {
	let env_filter = EnvFilter::try_from_default_env()
		.unwrap_or_else(|_| EnvFilter::new("info,exchange_rate_api=info,tower_http=info"));

	tracing_subscriber::registry()
		.with(env_filter)
		.with(tracing_subscriber::fmt::layer())
		.init();
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
	dotenv().ok();
	init_tracing();

	let args: Vec<String> = env::args().collect();
	let command = args.get(1).map(String::as_str).unwrap_or("serve");

	// Validate everything before touching any dependency: a bad variable
	// stops here with the full list, not as a silent default later.
	let Loaded { config, warnings } = AppConfig::from_env()?;
	for warning in warnings {
		warn!("{warning}");
	}
	for line in config.summary() {
		info!("Config: {line}");
	}

	match command {
		"serve" => run_serve(config).await,
		"migrate" => run_migrate(&config).await,
		other => Err(anyhow::anyhow!(
			"Unknown mode '{}'. Usage: exchange-rate-api [serve|migrate]",
			other
		)),
	}
}

/// One-shot migration runner. Connects with the privileged migration role (DDL),
/// applies pending migrations, exits. Fails if the database is not configured or unreachable.
async fn run_migrate(config: &AppConfig) -> anyhow::Result<()> {
	let migration_url = config
		.database
		.migration_url
		.clone()
		.ok_or_else(|| anyhow::anyhow!("Database not configured — set `DB_MIGRATE_URL`/`DB_URL` or `DB_HOST`+`DB_USER`+`DB_NAME`."))?;

	info!("Running migrations…");
	db::run_migrations(&migration_url).await?;
	info!("Migrations applied.");
	Ok(())
}

async fn run_serve(config: AppConfig) -> anyhow::Result<()> {
	let shutdown = Shutdown::new();
	shutdown.listen_for_signals();
	let grace_period = config.shutdown_grace;
	let strict = config.mode == AppMode::Persistent;
	exchange_rate_api::error::set_problem_base_url(config.server.problem_base_url.clone());

	// Before anything records: macros called earlier would be dropped.
	if let Some(port) = config.metrics_port {
		if let Some(handle) = exchange_rate_api::metrics::install() {
			shutdown.spawn(exchange_rate_api::metrics::serve(handle, port, shutdown.clone()));
		}
	}

	let db_pool = connect_database(&config.database, strict).await?;

	let cache_backend = match cache::build_cache(&config.cache).await {
		Ok(backend) => {
			info!("Cache backend ready: {}.", backend.kind());
			backend
		}
		Err(error) if strict => {
			return Err(anyhow::anyhow!("cache unreachable ({error}) and `APP_MODE=persistent`"));
		}
		Err(error) => {
			warn!("Failed to build cache backend: {error} — falling back to the in-process cache.");
			cache::Cache::InMemory(cache::InMemoryCache::with_cleanup_interval(config.cache.memory_cleanup_interval))
		}
	};

	let provider_registry = build_provider_registry(&config.providers);

	let role = config.role;
	info!(role = role.as_str(), "Process role: api={} jobs={}.", role.serves_api(), role.runs_jobs());

	// Scheduler bootstrap (job roles only). The executor runs for the
	// lifetime of the binary; provider fetch jobs are registered once
	// `AppState` exists.
	let job_scheduler = match role.runs_jobs() {
		true => scheduler::build_scheduler(config.scheduler.clone()).await,
		false => None,
	};

	let server_ip = "0.0.0.0";
	let server_port = config.server.port;
	info!("Axum server listen on http://{}:{}", server_ip, server_port);

	let auth = config.auth.clone().filter(|_| db_pool.is_some());
	let notifications = config.notifications.clone();
	// Live event stream (`GET /v1/events`): fed by the dispatcher through
	// the outbox, so it needs the database and notifications on.
	let event_hub = (role.serves_api() && notifications.sse_enabled && db_pool.is_some() && config.notifications_enabled)
		.then(|| exchange_rate_api::notifications::stream::EventHub::new(config.stream));
	let app_state = AppState::new(db_pool, cache_backend, provider_registry)
		.with_admin_token(config.admin_token.clone())
		.with_auth(auth)
		.with_rate_limits(config.rate_limits)
		.with_notifications(notifications.clone())
		.with_event_hub(event_hub.clone())
		.with_shutdown(shutdown.clone())
		.with_settings(config.settings.clone());

	// Outbox dispatcher (ADR 0013 stage 2). Runs on every job replica; row
	// locks and leases keep deliveries exactly-once-per-attempt.
	if let Some(pool) = app_state.pool.clone().filter(|_| config.notifications_enabled && role.runs_jobs()) {
		shutdown.spawn(exchange_rate_api::notifications::dispatcher::run(pool, notifications, shutdown.token()));
	}

	if let (Some(pool), Some(hub)) = (app_state.pool.clone(), event_hub.as_ref()) {
		shutdown.spawn(hub.clone().run_poller(pool, shutdown.token()));
	}

	// API key usage history: batched flush of per-key deltas (recorded by
	// API requests, so only where the API is served).
	if let (Some(pool), Some(_), true) = (app_state.pool.clone(), app_state.auth.as_ref(), role.serves_api()) {
		shutdown.spawn(app_state.usage.clone().run_flusher(pool, shutdown.token()));
	}

	if let Some(scheduler) = job_scheduler.as_ref() {
		let registered = scheduler::register_provider_jobs(scheduler, &app_state).await;
		info!("Scheduler: {} provider fetch job(s) registered.", registered);
		shutdown.spawn(scheduler::run_reload_loop(scheduler.clone(), app_state.clone(), shutdown.token()));
	}

	info!("Available paths:");
	if role.serves_api() {
		info!("  ├── GET /");
	}
	info!("  ├── GET /health/live");
	info!("  ├── GET /health/ready");
	if role.serves_api() {
		for route in app_state.get_api_routes() {
			info!("  ├── GET {}", route);
		}
	}

	let request_id_header = HeaderName::from_static(REQUEST_ID_HEADER);

	let middleware = ServiceBuilder::new()
		.layer(SetRequestIdLayer::new(request_id_header.clone(), MakeRequestUuid))
		.layer(TraceLayer::new_for_http())
		.layer(PropagateRequestIdLayer::new(request_id_header))
		.layer(CompressionLayer::new())
		.layer(TimeoutLayer::new(Duration::from_secs(30)))
		.layer(build_cors_layer(&config.server.allowed_origins));

	let router = match role.serves_api() {
		true => routes::build_router(app_state.clone()),
		false => routes::build_health_router(app_state.clone()),
	};
	let app = router.layer(middleware);

	let listener = tokio::net::TcpListener::bind((server_ip, server_port)).await?;
	// Connect info gives the rate limiter the peer address (see
	// `TRUSTED_PROXY_HOPS` for deployments behind reverse proxies).
	let server_shutdown = shutdown.clone();
	let mut server = tokio::spawn(async move {
		axum::serve(listener, app.into_make_service_with_connect_info::<std::net::SocketAddr>())
			.with_graceful_shutdown(async move { server_shutdown.started().await })
			.await
	});

	// Run until a signal (or the server failing on its own).
	tokio::select! {
		result = &mut server => {
			shutdown.trigger();
			drain_background(&shutdown, &app_state, job_scheduler, grace_period).await;
			return result?.map_err(Into::into);
		}
		() = shutdown.started() => {}
	}

	// Open SSE streams would hold the HTTP drain open forever: end them.
	if let Some(hub) = app_state.events.as_ref() {
		hub.close();
	}
	let deadline = tokio::time::Instant::now() + grace_period;
	match tokio::time::timeout_at(deadline, &mut server).await {
		Ok(result) => result??,
		Err(_) => {
			warn!(?grace_period, "HTTP connections still open at the shutdown deadline — closing them.");
			server.abort();
		}
	}
	info!("HTTP server stopped.");

	drain_background(&shutdown, &app_state, job_scheduler, deadline.saturating_duration_since(tokio::time::Instant::now())).await;
	info!("Shutdown complete.");
	Ok(())
}

/// Runtime pool, plus startup migrations when `DB_MIGRATE` is on. In
/// `persistent` mode a failure aborts; otherwise the binary serves without
/// persistence (or on the current schema).
async fn connect_database(config: &DatabaseConfig, strict: bool) -> anyhow::Result<Option<sqlx::PgPool>> {
	let Some(database_url) = config.url.as_deref() else {
		info!("No database configured — running without persistence.");
		return Ok(None);
	};
	let pool = match db::connect(config, database_url).await {
		Ok(pool) => pool,
		Err(error) if strict => return Err(anyhow::anyhow!("database unreachable ({error}) and `APP_MODE=persistent`")),
		Err(error) => {
			warn!("Failed to connect to PostgreSQL: {error} — running without persistence.");
			return Ok(None);
		}
	};
	info!("PostgreSQL pool established (runtime CRUD role).");

	if !config.run_migrations {
		info!("Skipping startup migrations (`DB_MIGRATE` off). Run `exchange-rate-api migrate` to apply them.");
		return Ok(Some(pool));
	}
	// Migrations use the privileged role; `migration_url` falls back to the
	// runtime URL when no separate credentials are configured.
	let migration_url = config.migration_url.as_deref().unwrap_or(database_url);
	match db::run_migrations(migration_url).await {
		Ok(()) => info!("Database migrations applied."),
		Err(error) if strict => return Err(anyhow::anyhow!("migrations failed ({error}) and `APP_MODE=persistent`")),
		Err(error) => warn!("Failed to run migrations: {error}"),
	}
	Ok(Some(pool))
}

/// Every provider this binary can serve; Banxico only with its token.
fn build_provider_registry(config: &ProvidersConfig) -> providers::ProviderRegistry {
	let mut provider_list: Vec<Arc<dyn providers::ExchangeProvider>> = vec![
		Arc::new(providers::ve::bcv::BcvProvider::new()),
		Arc::new(providers::ve::binance_p2p::BinanceP2pProvider::with_trans_amount(config.binance_trans_amount.clone())),
		Arc::new(providers::ve::dolar_promedio::DolarPromedioProvider),
		Arc::new(providers::ar::bcra::BcraProvider::new()),
		Arc::new(providers::co::banrep::BanrepProvider::new()),
	];
	match config.banxico_token.as_deref() {
		Some(token) => provider_list.push(Arc::new(providers::mx::banxico::BanxicoProvider::new(token))),
		None => info!("`BANXICO_TOKEN` not set — Banxico (MX) provider disabled."),
	}
	let registry = providers::ProviderRegistry::from_providers(provider_list);
	info!("Provider registry initialized with {} provider(s): {:?}", registry.len(), registry.list_codes());
	registry
}

/// Stop the cron executor, wait for the background loops, then write the
/// API key usage left in memory (after the HTTP drain, so no request
/// records usage afterwards).
async fn drain_background(
	shutdown: &Shutdown,
	app_state: &AppState,
	job_scheduler: Option<scheduler::Scheduler>,
	remaining: Duration,
) {
	// First, so no fetch starts while the rest drains.
	if let Some(job_scheduler) = job_scheduler {
		if let Err(error) = job_scheduler.shutdown().await {
			warn!(%error, "Scheduler did not shut down cleanly.");
		}
	}

	shutdown.wait_for_tasks(remaining).await;

	if let (Some(pool), Some(_)) = (app_state.pool.as_ref(), app_state.auth.as_ref()) {
		// Bounded on its own: losing these counts is what shutdown is for.
		match tokio::time::timeout(Duration::from_secs(3), app_state.usage.flush(pool)).await {
			Ok(Ok(written)) => info!(written, "API key usage flushed."),
			Ok(Err(error)) => warn!(%error, "Final API key usage flush failed."),
			Err(_) => warn!("Final API key usage flush timed out."),
		}
	}
}
