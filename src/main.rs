// src/main.rs

use std::env;
use std::sync::Arc;
use std::time::Duration;

use axum::{
	http::{HeaderName, HeaderValue, Method},
	routing::get,
	Router,
};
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

use crate::app_state::AppState;

mod app_state;
// BCV handler now exercises `Cache::get` / `set_ex`, but the other surface
// methods (`del`, `incr`, `incr_with_expire`, `set_nx`, `expire`, `set`) are
// consumed by future tasks (quota counters, distributed lock, webhooks).
// Remove this attribute when at least one of those lands.
#[allow(dead_code)]
mod cache;
mod db;
mod error;
mod models;
// Provider trait/types not yet consumed — concrete implementations land in the next phase tasks.
// Remove this attribute once at least one provider impl + the scheduler/service layer wire in.
#[allow(dead_code)]
mod providers;
// BCV handler consumes `rates_repo::{insert_rate, latest_rate}` plus
// `providers_repo` and `currencies_repo`. `rates_repo::{previous_rate,
// history_range}` and the `InsertRate` builder setters that are not used yet
// land with the `src/services/rate_service.rs` and history endpoint tasks.
// Remove this attribute once those callers exist.
#[allow(dead_code)]
mod repository;
// Scheduler bootstrap (spec 07). The executor starts running at boot but no
// jobs are registered yet — the `src/scheduler/job.rs` task wires the
// provider fetch loop. `Scheduler::{add_job, shutdown, reload_interval}` are
// the surface those follow-ups consume. Remove this attribute once they do.
#[allow(dead_code)]
mod scheduler;

mod v1 {
	pub mod root;
	pub mod ve {
		pub mod bcv;
		pub mod sources;
	}
}

mod scrapers;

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

	let provider_registry = providers::ProviderRegistry::from_providers(vec![
		Arc::new(providers::ve::bcv::BcvProvider::new()),
	]);
	info!(
		"Provider registry initialized with {} registered provider(s): {:?}",
		provider_registry.len(),
		provider_registry.list_codes()
	);

	// Scheduler bootstrap. The executor runs for the lifetime of the binary;
	// the binding keeps it alive while `axum::serve` blocks below. Future
	// tasks (`src/scheduler/job.rs`, reload loop, Redis lock) register jobs
	// via `_scheduler.add_job(...)` once they exist.
	let _scheduler = scheduler::build_scheduler().await;

	let server_port: u16 = env::var("PORT")
		.ok()
		.and_then(|s| s.parse::<u16>().ok())
		.unwrap_or_else(|| {
			info!("`PORT` not defined or invalid — defaulting to 8081.");
			8081
		});

	let server_ip = "0.0.0.0";
	info!("Axum server listen on http://{}:{}", server_ip, server_port);

	let app_state = AppState::new(db_pool, cache_backend, provider_registry);

	info!("Available paths:");
	info!("  ├── GET /");
	for route in app_state.get_api_routes_from_sources() {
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

	let app = Router::new()
		.route("/", get(|| async { "Currency Rates API RESTful" }))
		.route("/v1", get(v1::root::api_info_handler))
		.route("/v1/", get(v1::root::api_info_handler))
		.route("/v1/ve", get(v1::ve::sources::list_sources_handler))
		.route("/v1/ve/", get(v1::ve::sources::list_sources_handler))
		.route("/v1/ve/bcv", get(v1::ve::bcv::get_bcv_rates_handler))
		.route("/v1/ve/bcv/", get(v1::ve::bcv::get_bcv_rates_handler))
		.route(
			"/v1/ve/bcv/{currency}",
			get(v1::ve::bcv::get_currency_rate_handler),
		)
		.with_state(app_state)
		.layer(middleware);

	let listener = tokio::net::TcpListener::bind((server_ip, server_port)).await?;
	axum::serve(listener, app).await?;

	Ok(())
}
