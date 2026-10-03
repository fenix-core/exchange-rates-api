// src/scheduler/mod.rs
//
// Bootstraps a process-wide job scheduler backed by `tokio-cron-scheduler`
// per spec 07-scheduler, and registers one cron job per active provider
// (`register_provider_jobs`). Each tick calls
// `job::run_fetch_with_retry`, which owns retries, the `rate_fetch_attempts`
// audit, persistence and the `lock:fetch:{providers_id}` distributed lock.
//
// Still pending (checklist): the reload loop that diffs the `providers`
// table against the registered jobs every `SCHEDULER_RELOAD_INTERVAL_S` —
// today a cron change needs a restart.
//
// `build_scheduler()` returns `Option<Scheduler>` so the binary degrades
// gracefully when scheduling is disabled (dev, CI) or the executor fails
// to start — same shape as the cache and the database pool.

pub mod job;

#[cfg(test)]
mod integration_tests;

use std::env;
use std::time::Duration;

use chrono_tz::Tz;
use tokio_cron_scheduler::{Job, JobScheduler, JobSchedulerError};
use tracing::{debug, info, warn};
use uuid::Uuid;

use crate::app_state::AppState;
use crate::repository::providers_repo::{self, ScheduledProvider};

const DEFAULT_RELOAD_INTERVAL_SECS: u64 = 300;

/// Tunables read once at startup from the process environment. Changes
/// after boot require a full restart — the scheduler does not poll for
/// config drift.
#[derive(Debug, Clone)]
pub struct SchedulerConfig {
	/// When `false` the scheduler is not initialised at all — useful for
	/// local dev and CI where scraping upstream providers is undesirable.
	pub enabled:         bool,
	/// How often the future reload loop will poll `providers` for changes
	/// (added / disabled / cron updated). Read here so the eventual wiring
	/// pulls the same value the rest of the system was configured with.
	pub reload_interval: Duration,
}

impl Default for SchedulerConfig {
	fn default() -> Self {
		Self {
			enabled:         true,
			reload_interval: Duration::from_secs(DEFAULT_RELOAD_INTERVAL_SECS),
		}
	}
}

impl SchedulerConfig {
	/// Read configuration from the standard env vars:
	///   * `SCHEDULER_ENABLED` — truthy / falsy flag (`Y` / `YES` / `TRUE`
	///     / `T` / `1` case-insensitive → true; anything else → false).
	///     Default `true`.
	///   * `SCHEDULER_RELOAD_INTERVAL_S` — positive integer seconds;
	///     default [`DEFAULT_RELOAD_INTERVAL_SECS`].
	pub fn from_env() -> Self {
		Self::from_values(
			env::var("SCHEDULER_ENABLED").ok().as_deref(),
			env::var("SCHEDULER_RELOAD_INTERVAL_S").ok().as_deref(),
		)
	}

	/// Pure parser exposed for tests so they don't have to mutate process
	/// env (which races with concurrent test threads).
	pub fn from_values(enabled: Option<&str>, reload_interval_s: Option<&str>) -> Self {
		let enabled = match enabled {
			Some(value) if !value.is_empty() => matches!(
				value.to_ascii_uppercase().as_str(),
				"Y" | "YES" | "TRUE" | "T" | "1"
			),
			_ => true,
		};

		let reload_interval = reload_interval_s
			.and_then(|value| value.parse::<u64>().ok())
			.filter(|secs| *secs > 0)
			.map(Duration::from_secs)
			.unwrap_or_else(|| Duration::from_secs(DEFAULT_RELOAD_INTERVAL_SECS));

		Self { enabled, reload_interval }
	}
}

/// Owns the running [`JobScheduler`] executor and presents the surface
/// this project needs (add jobs, query the reload interval, shut down).
///
/// `JobScheduler` is cheap to clone — its state lives behind an `Arc`.
/// Keeping the wrapper non-`Clone` makes lifetime ownership explicit (a
/// single binding in `main`), mirroring how we hold the DB pool.
pub struct Scheduler {
	inner:  JobScheduler,
	config: SchedulerConfig,
}

// Manual `Debug` — `tokio_cron_scheduler::JobScheduler` does not implement
// `Debug` itself, so derive(Debug) won't compile. Only the public-facing
// config makes it into the formatter output; the inner executor handle is
// summarised with `finish_non_exhaustive`.
impl std::fmt::Debug for Scheduler {
	fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		formatter
			.debug_struct("Scheduler")
			.field("config", &self.config)
			.finish_non_exhaustive()
	}
}

impl Scheduler {
	/// Build a fresh [`JobScheduler`] and start its executor task. The
	/// queue is empty — callers register jobs via [`Self::add_job`].
	pub async fn start(config: SchedulerConfig) -> Result<Self, JobSchedulerError> {
		let inner = JobScheduler::new().await?;
		inner.start().await?;
		Ok(Self { inner, config })
	}

	/// Register a job. Returns the assigned UUID so callers can later
	/// inspect, replace, or remove it.
	pub async fn add_job(&self, job: Job) -> Result<Uuid, JobSchedulerError> {
		self.inner.add(job).await
	}

	/// Reload interval read from env at boot. Surface it so the future
	/// reload-loop task picks the same value (single source of truth).
	pub fn reload_interval(&self) -> Duration {
		self.config.reload_interval
	}

	/// Stop the executor and cancel any in-flight jobs.
	pub async fn shutdown(mut self) -> Result<(), JobSchedulerError> {
		self.inner.shutdown().await
	}
}

/// Bootstrap the scheduler from the process environment. Returns `None`
/// when the scheduler is disabled by config or when the underlying runtime
/// fails to come up — in either case the binary keeps running without
/// scheduled jobs, matching how the cache and DB degrade gracefully.
pub async fn build_scheduler() -> Option<Scheduler> {
	let config = SchedulerConfig::from_env();

	if !config.enabled {
		info!("Scheduler disabled (`SCHEDULER_ENABLED` not truthy) — no scheduled jobs will run.");
		return None;
	}

	match Scheduler::start(config).await {
		Ok(scheduler) => {
			info!(
				"Scheduler ready (reload interval = {:?}).",
				scheduler.reload_interval()
			);
			Some(scheduler)
		}
		Err(error) => {
			warn!(
				"Failed to start scheduler: {} — running without scheduled jobs.",
				error
			);
			None
		}
	}
}

/// Register one cron job per active provider that has a `schedule_cron` in
/// the catalog AND an implementation in `state.provider_registry`. Returns
/// the number of jobs registered. Providers that fail to register (bad cron
/// or timezone) are logged and skipped — one misconfigured row must not
/// leave every other provider unscheduled.
pub async fn register_provider_jobs(scheduler: &Scheduler, state: &AppState) -> usize {
	let Some(pool) = state.pool.as_ref() else {
		info!("No DB pool — provider fetch jobs not registered.");
		return 0;
	};

	let scheduled = match providers_repo::list_scheduled(pool).await {
		Ok(rows) => rows,
		Err(error) => {
			warn!(%error, "Failed to list scheduled providers — no fetch jobs registered.");
			return 0;
		}
	};

	let mut registered = 0;
	for provider in scheduled {
		if !state.provider_registry.contains(&provider.code) {
			debug!(provider = provider.code, "Provider has a cron but no implementation in this binary — skipped.");
			continue;
		}
		match build_provider_job(&provider, state.clone()) {
			Ok(job) => match scheduler.add_job(job).await {
				Ok(_) => {
					info!(
						provider = provider.code,
						cron = provider.schedule_cron,
						timezone = provider.timezone,
						"Registered provider fetch job."
					);
					registered += 1;
				}
				Err(error) => warn!(provider = provider.code, %error, "Failed to add provider fetch job."),
			},
			Err(reason) => warn!(provider = provider.code, reason, "Invalid provider schedule — job skipped."),
		}
	}
	registered
}

/// Build the cron job for one provider. The schedule is evaluated in the
/// provider country's timezone.
///
/// `tokio-cron-scheduler` 0.10 freezes the timezone's UTC offset when the
/// job is created, so a DST transition shifts the fire time by one hour
/// until the next restart. The countries in the roadmap (VE, AR, CO, MX)
/// do not observe DST.
fn build_provider_job(provider: &ScheduledProvider, state: AppState) -> Result<Job, String> {
	let timezone: Tz = provider
		.timezone
		.parse()
		.map_err(|_| format!("unknown timezone `{}`", provider.timezone))?;
	let code = provider.code.clone();

	Job::new_async_tz(provider.schedule_cron.as_str(), timezone, move |_job_id, _scheduler| {
		let state = state.clone();
		let code = code.clone();
		Box::pin(async move {
			let outcome = job::run_fetch_with_retry(&state, &code).await;
			debug!(provider = code, ?outcome, "Scheduled fetch finished.");
		})
	})
	.map_err(|error| format!("invalid cron `{}`: {error}", provider.schedule_cron))
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn config_defaults_when_nothing_set() {
		let config = SchedulerConfig::from_values(None, None);
		assert!(config.enabled, "enabled must default to true");
		assert_eq!(
			config.reload_interval,
			Duration::from_secs(DEFAULT_RELOAD_INTERVAL_SECS)
		);
	}

	#[test]
	fn config_disabled_with_falsy_strings() {
		for falsy in &["N", "no", "FALSE", "0", "anything"] {
			let config = SchedulerConfig::from_values(Some(falsy), None);
			assert!(
				!config.enabled,
				"expected `{}` to parse as enabled=false",
				falsy
			);
		}
	}

	#[test]
	fn config_enabled_with_truthy_strings_case_insensitive() {
		for truthy in &["Y", "y", "YES", "yes", "TRUE", "true", "T", "t", "1"] {
			let config = SchedulerConfig::from_values(Some(truthy), None);
			assert!(
				config.enabled,
				"expected `{}` to parse as enabled=true",
				truthy
			);
		}
	}

	#[test]
	fn reload_interval_parses_positive_integer() {
		let config = SchedulerConfig::from_values(None, Some("120"));
		assert_eq!(config.reload_interval, Duration::from_secs(120));
	}

	#[test]
	fn reload_interval_falls_back_on_invalid_or_non_positive() {
		// `0` rejected — a zero-interval reload loop would busy-spin.
		// Non-numeric / fractional / empty all fall back to the default.
		for invalid in &["", "0", "-5", "abc", "12.5"] {
			let config = SchedulerConfig::from_values(None, Some(invalid));
			assert_eq!(
				config.reload_interval,
				Duration::from_secs(DEFAULT_RELOAD_INTERVAL_SECS),
				"expected `{}` to fall back to the default",
				invalid
			);
		}
	}
}
