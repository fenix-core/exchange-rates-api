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
use exchange_rate_api::shutdown::{self, Shutdown};
use exchange_rate_api::{admin, cache, db, providers, routes, scheduler};

const REQUEST_ID_HEADER: &str = "x-request-id";

fn build_cors_layer() -> CorsLayer {
	let allowed_origins_str = env::var("ALLOWED_ORIGINS").ok();

	match allowed_origins_str {
		Some(value) if !value.is_empty() => {
			if value.contains('*') {
				warn!("`ALLOWED_ORIGINS` contains '*' — CORS allow-all (wildcard mode).");
				CorsLayer::new()
					.allow_origin(Any)
					.allow_methods(Any)
					.allow_headers(Any)
					.max_age(Duration::from_secs(3600))
			} else {
				info!("Setup CORS with allow origins: {}", value);
				let origins: Vec<HeaderValue> = value
					.split(',')
					.map(str::trim)
					.filter(|s| !s.is_empty())
					.filter_map(|s| {
						info!("Origin allow: {}", s);
						s.parse::<HeaderValue>().ok()
					})
					.collect();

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
		_ => {
			warn!("`ALLOWED_ORIGINS` not found or empty — CORS allow-all (DEV only).");
			CorsLayer::new()
				.allow_origin(Any)
				.allow_methods(Any)
				.allow_headers(Any)
				.max_age(Duration::from_secs(3600))
		}
	}
}

/// `NOTIFICATIONS_ENABLED` (default on): Y/YES/TRUE/T/1 → true.
fn notifications_enabled() -> bool {
	match env::var("NOTIFICATIONS_ENABLED") {
		Ok(value) if !value.is_empty() => matches!(value.to_ascii_uppercase().as_str(), "Y" | "YES" | "TRUE" | "T" | "1"),
		_ => true,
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
	let mode = args.get(1).map(String::as_str).unwrap_or("serve");

	match mode {
		"serve" => run_serve().await,
		"migrate" => run_migrate().await,
		other => Err(anyhow::anyhow!(
			"Unknown mode '{}'. Usage: exchange-rate-api [serve|migrate]",
			other
		)),
	}
}

/// One-shot migration runner. Connects with the privileged migration role (DDL),
/// applies pending migrations, exits. Fails if the database is not configured or unreachable.
async fn run_migrate() -> anyhow::Result<()> {
	let migration_url = db::resolve_migration_url()
		.ok_or_else(|| anyhow::anyhow!("Database not configured — set `DB_MIGRATE_URL`/`DB_URL` or `DB_HOST`+`DB_USER`+`DB_NAME`."))?;

	info!("Running migrations…");
	db::run_migrations(&migration_url).await?;
	info!("Migrations applied.");
	Ok(())
}

async fn run_serve() -> anyhow::Result<()> {
	let shutdown = Shutdown::new();
	shutdown.listen_for_signals();
	let grace_period = shutdown::grace_period_from_env();

	// Before anything records: macros called earlier would be dropped.
	match exchange_rate_api::metrics::port_from_env() {
		Some(port) => {
			if let Some(handle) = exchange_rate_api::metrics::install() {
				shutdown.spawn(exchange_rate_api::metrics::serve(handle, port, shutdown.clone()));
			}
		}
		None => info!("`METRICS_PORT` not set — Prometheus metrics off."),
	}

	let db_pool: Option<sqlx::PgPool> = match db::resolve_database_url() {
		Some(database_url) => match db::connect(&database_url).await {
			Ok(pool) => {
				info!("PostgreSQL pool established (runtime CRUD role).");
				if db::should_run_migrations() {
					// Migrations run with the privileged migration role; fallback to the
					// runtime URL when no separate migration creds are configured.
					let migration_url = db::resolve_migration_url().unwrap_or_else(|| database_url.clone());
					match db::run_migrations(&migration_url).await {
						Ok(_) => info!("Database migrations applied."),
						Err(error) => warn!("Failed to run migrations: {}", error),
					}
				} else {
					info!("Skipping startup migrations (`DB_MIGRATE` disabled). Run `exchange-rate-api migrate` to apply on demand.");
				}
				Some(pool)
			}
			Err(error) => {
				warn!("Failed to connect to PostgreSQL: {} — running without persistence.", error);
				None
			}
		},
		None => {
			info!("No database configuration found (`DB_URL` or `DB_*` vars) — running without persistence.");
			None
		}
	};

	let cache_backend = match cache::build_cache().await {
		Ok(backend) => {
			info!("Cache backend ready: {}.", backend.kind());
			backend
		}
		Err(error) => {
			warn!(
				"Failed to build cache backend: {} — falling back to in-process in-memory cache.",
				error
			);
			cache::Cache::InMemory(cache::InMemoryCache::new())
		}
	};

	let mut provider_list: Vec<Arc<dyn providers::ExchangeProvider>> = vec![
		Arc::new(providers::ve::bcv::BcvProvider::new()),
		Arc::new(providers::ve::binance_p2p::BinanceP2pProvider::new()),
		Arc::new(providers::ve::dolar_promedio::DolarPromedioProvider),
		Arc::new(providers::ar::bcra::BcraProvider::new()),
		Arc::new(providers::co::banrep::BanrepProvider::new()),
	];
	match providers::mx::banxico::BanxicoProvider::from_env() {
		Some(banxico) => provider_list.push(Arc::new(banxico)),
		None => info!("`BANXICO_TOKEN` not set — Banxico (MX) provider disabled."),
	}
	let provider_registry = providers::ProviderRegistry::from_providers(provider_list);
	info!(
		"Provider registry initialized with {} registered provider(s): {:?}",
		provider_registry.len(),
		provider_registry.list_codes()
	);

	// Scheduler bootstrap. The executor runs for the lifetime of the binary;
	// the binding keeps it alive while `axum::serve` blocks below. Provider
	// fetch jobs are registered once `AppState` exists.
	let job_scheduler = scheduler::build_scheduler().await;

	let server_port: u16 = env::var("PORT")
		.ok()
		.and_then(|s| s.parse::<u16>().ok())
		.unwrap_or_else(|| {
			info!("`PORT` not defined or invalid — defaulting to 8081.");
			8081
		});

	let server_ip = "0.0.0.0";
	info!("Axum server listen on http://{}:{}", server_ip, server_port);

	let admin_token = admin::admin_token_from_env();
	if admin_token.is_some() {
		info!("Admin break-glass token enabled (`ADMIN_API_TOKEN` set).");
	}
	let auth = exchange_rate_api::auth::AuthConfig::from_env();
	match (&auth, &db_pool) {
		(Some(_), Some(_)) => info!("Auth API enabled (`JWT_SECRET` set): /auth/*, /me/*."),
		(Some(_), None) => warn!("`JWT_SECRET` is set but there is no database — auth API disabled."),
		_ => {}
	}
	let rate_limits = exchange_rate_api::auth::rate_limit::RateLimitConfig::from_env();
	info!(
		anonymous_per_minute = rate_limits.anonymous_per_minute,
		auth_per_minute = rate_limits.auth_per_minute,
		trusted_proxy_hops = rate_limits.trusted_proxy_hops,
		"Per-IP rate limits (0 = off)."
	);
	let notifications = exchange_rate_api::notifications::NotificationsConfig::from_env();
	// Live event stream (`GET /v1/events`): fed by the dispatcher through
	// the outbox, so it needs the database and notifications on.
	let event_hub = (notifications.sse_enabled && db_pool.is_some() && notifications_enabled())
		.then(|| exchange_rate_api::notifications::stream::EventHub::new(
			exchange_rate_api::notifications::stream::StreamConfig::from_env(),
		));
	let app_state = AppState::new(db_pool, cache_backend, provider_registry)
		.with_admin_token(admin_token)
		.with_auth(auth)
		.with_rate_limits(rate_limits)
		.with_notifications(notifications.clone())
		.with_event_hub(event_hub.clone())
		.with_shutdown(shutdown.clone());

	// Outbox dispatcher (ADR 0013 stage 2). Runs on every replica; row
	// locks and leases keep deliveries exactly-once-per-attempt.
	if let Some(pool) = app_state.pool.clone() {
		if notifications_enabled() {
			shutdown.spawn(exchange_rate_api::notifications::dispatcher::run(pool, notifications, shutdown.token()));
		} else {
			info!("Notifications disabled (`NOTIFICATIONS_ENABLED` not truthy).");
		}
	}

	if let (Some(pool), Some(hub)) = (app_state.pool.clone(), event_hub.as_ref()) {
		shutdown.spawn(hub.clone().run_poller(pool, shutdown.token()));
		info!("Event stream enabled: GET /v1/events.");
	}

	// API key usage history: batched flush of per-key deltas.
	if let (Some(pool), Some(_)) = (app_state.pool.clone(), app_state.auth.as_ref()) {
		shutdown.spawn(app_state.usage.clone().run_flusher(pool, shutdown.token()));
	}

	if let Some(scheduler) = job_scheduler.as_ref() {
		let registered = scheduler::register_provider_jobs(scheduler, &app_state).await;
		info!("Scheduler: {} provider fetch job(s) registered.", registered);
		shutdown.spawn(scheduler::run_reload_loop(scheduler.clone(), app_state.clone(), shutdown.token()));
	}

	info!("Available paths:");
	info!("  ├── GET /");
	info!("  ├── GET /health/live");
	info!("  ├── GET /health/ready");
	for route in app_state.get_api_routes() {
		info!("  ├── GET {}", route);
	}

	let request_id_header = HeaderName::from_static(REQUEST_ID_HEADER);

	let middleware = ServiceBuilder::new()
		.layer(SetRequestIdLayer::new(request_id_header.clone(), MakeRequestUuid))
		.layer(TraceLayer::new_for_http())
		.layer(PropagateRequestIdLayer::new(request_id_header))
		.layer(CompressionLayer::new())
		.layer(TimeoutLayer::new(Duration::from_secs(30)))
		.layer(build_cors_layer());

	let app = routes::build_router(app_state.clone()).layer(middleware);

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
