// src/shutdown.rs
//
// Process lifecycle: graceful shutdown on SIGTERM / SIGINT.
//
// The container runs the binary as PID 1, which the kernel shields from
// signals that have no handler: without this module `docker stop` (and
// `docker-rollout` retiring the old replica) waited out the stop timeout
// and SIGKILLed the process, losing in-memory usage deltas and cutting
// event streams mid-write.
//
// Sequence once a signal arrives:
//
//   1. `Shutdown::token` is cancelled.
//   2. Axum stops accepting connections and drains in-flight requests;
//      open SSE streams end (their tasks watch the token) so the drain
//      can complete — clients reconnect elsewhere with `Last-Event-ID`.
//   3. Background loops (dispatcher, SSE poller, scheduler reload, usage
//      flusher) finish their current tick and return.
//   4. `main` flushes the remaining API key usage and stops the scheduler.
//
// Every wait is bounded by `SHUTDOWN_GRACE_PERIOD_S` (default 8 s), which
// must stay below the orchestrator's stop timeout (Docker: 10 s default,
// `stop_grace_period` in compose).

use std::env;
use std::future::Future;
use std::time::Duration;

use tokio_util::sync::CancellationToken;
use tokio_util::task::TaskTracker;
use tracing::{info, warn};

const DEFAULT_GRACE_PERIOD: Duration = Duration::from_secs(8);

/// Cancellation signal plus the background tasks that must finish before
/// the process exits. Cheap to clone.
#[derive(Debug, Clone, Default)]
pub struct Shutdown {
	token:   CancellationToken,
	tracker: TaskTracker,
}

impl Shutdown {
	pub fn new() -> Self {
		Self::default()
	}

	/// Token cancelled when shutdown starts.
	pub fn token(&self) -> CancellationToken {
		self.token.clone()
	}

	pub fn is_shutting_down(&self) -> bool {
		self.token.is_cancelled()
	}

	/// Start shutting down (idempotent).
	pub fn trigger(&self) {
		self.token.cancel();
	}

	/// Resolves once shutdown has started.
	pub async fn started(&self) {
		self.token.cancelled().await;
	}

	/// Spawn a background task that shutdown waits for.
	pub fn spawn<F>(&self, task: F) -> tokio::task::JoinHandle<()>
	where
		F: Future<Output = ()> + Send + 'static,
	{
		self.tracker.spawn(task)
	}

	/// Cancel the token when the process receives SIGTERM or SIGINT.
	pub fn listen_for_signals(&self) {
		let token = self.token.clone();
		tokio::spawn(async move {
			let signal = wait_for_signal().await;
			info!(signal, "Shutdown signal received — draining.");
			token.cancel();
		});
	}

	/// Wait up to `timeout` for the tracked tasks. Returns `false` when some
	/// were still running at the deadline.
	pub async fn wait_for_tasks(&self, timeout: Duration) -> bool {
		self.tracker.close();
		match tokio::time::timeout(timeout, self.tracker.wait()).await {
			Ok(()) => true,
			Err(_) => {
				warn!(pending = self.tracker.len(), "Background tasks still running at the shutdown deadline.");
				false
			}
		}
	}
}

async fn wait_for_signal() -> &'static str {
	#[cfg(unix)]
	{
		use tokio::signal::unix::{signal, SignalKind};
		match signal(SignalKind::terminate()) {
			Ok(mut terminate) => tokio::select! {
				_ = terminate.recv() => "SIGTERM",
				_ = tokio::signal::ctrl_c() => "SIGINT",
			},
			Err(error) => {
				warn!(%error, "Could not install the SIGTERM handler; only Ctrl-C triggers shutdown.");
				let _ = tokio::signal::ctrl_c().await;
				"SIGINT"
			}
		}
	}
	#[cfg(not(unix))]
	{
		let _ = tokio::signal::ctrl_c().await;
		"SIGINT"
	}
}

/// `SHUTDOWN_GRACE_PERIOD_S`: how long the drain may take, in seconds.
pub fn grace_period_from_env() -> Duration {
	grace_period_from_value(env::var("SHUTDOWN_GRACE_PERIOD_S").ok().as_deref())
}

pub fn grace_period_from_value(value: Option<&str>) -> Duration {
	value
		.and_then(|value| value.trim().parse::<u64>().ok())
		.filter(|seconds| *seconds > 0)
		.map_or(DEFAULT_GRACE_PERIOD, Duration::from_secs)
}

#[cfg(test)]
mod tests {
	use std::sync::atomic::{AtomicBool, Ordering};
	use std::sync::Arc;

	use super::*;

	#[test]
	fn grace_period_parsing() {
		assert_eq!(grace_period_from_value(None), DEFAULT_GRACE_PERIOD);
		assert_eq!(grace_period_from_value(Some("")), DEFAULT_GRACE_PERIOD);
		assert_eq!(grace_period_from_value(Some("0")), DEFAULT_GRACE_PERIOD);
		assert_eq!(grace_period_from_value(Some("abc")), DEFAULT_GRACE_PERIOD);
		assert_eq!(grace_period_from_value(Some(" 20 ")), Duration::from_secs(20));
	}

	#[tokio::test]
	async fn tracked_tasks_finish_after_trigger() {
		let shutdown = Shutdown::new();
		let finished = Arc::new(AtomicBool::new(false));
		let token = shutdown.token();
		let flag = finished.clone();
		shutdown.spawn(async move {
			token.cancelled().await;
			flag.store(true, Ordering::SeqCst);
		});

		assert!(!shutdown.is_shutting_down());
		shutdown.trigger();
		assert!(shutdown.wait_for_tasks(Duration::from_secs(1)).await);
		assert!(finished.load(Ordering::SeqCst));
	}

	#[tokio::test]
	async fn waiting_is_bounded() {
		let shutdown = Shutdown::new();
		shutdown.spawn(std::future::pending());
		shutdown.trigger();
		assert!(!shutdown.wait_for_tasks(Duration::from_millis(20)).await);
	}
}
