// src/scheduler/mod.rs
//
// Bootstraps a process-wide job scheduler backed by `tokio-cron-scheduler`
// per spec 07-scheduler. This module just stands the scheduler up — the
// executor is running but no provider jobs are registered yet. Subsequent
// tasks plug in:
//
//   * `src/scheduler/job.rs` — generic wrapper around `provider.fetch()`
//     with retry policy + `rate_fetch_attempts` audit rows.
//   * Reload loop that diffs the `providers` table against the currently
//     registered jobs every `SCHEDULER_RELOAD_INTERVAL_S`.
//   * Redis-backed `SET NX EX` lock (`lock:fetch:{provider_id}` per spec
//     05-cache) so only one replica fires each tick.
//
// `build_scheduler()` returns `Option<Scheduler>` so the binary degrades
// gracefully when scheduling is disabled (dev, CI) or the executor fails
// to start — same shape as the cache and the database pool.

pub mod job;

use std::env;
use std::time::Duration;

use tokio_cron_scheduler::{Job, JobScheduler, JobSchedulerError};
use tracing::{info, warn};
use uuid::Uuid;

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
