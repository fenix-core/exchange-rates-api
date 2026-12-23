// src/auth/usage.rs
//
// Per-key usage history (`usage_counters`, spec 02 §11). Counting every
// request in Postgres would put a write on the hot path, so each replica
// accumulates deltas in memory and flushes them in one batched UPSERT
// (`count = count + delta`) every `USAGE_FLUSH_INTERVAL`. Deltas are
// additive, so replicas never overwrite each other. A graceful shutdown
// flushes what is left (see `src/shutdown.rs`); a crash loses at most one
// interval of history (quotas are enforced by the cache counters, not
// by this table).

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use chrono::{DateTime, Utc};
use sqlx::PgPool;
use tokio_util::sync::CancellationToken;
use tracing::warn;

use super::quota::{day_bucket, month_bucket};
use crate::repository::api_keys_repo;

pub const USAGE_FLUSH_INTERVAL: Duration = Duration::from_secs(30);

#[derive(Debug, Clone, Default)]
pub struct UsageRecorder {
	pending: Arc<Mutex<HashMap<(i64, String), i64>>>,
}

impl UsageRecorder {
	pub fn record(&self, api_keys_id: i64, now: DateTime<Utc>) {
		let Ok(mut pending) = self.pending.lock() else {
			return;
		};
		for bucket in [day_bucket(now), month_bucket(now)] {
			*pending.entry((api_keys_id, bucket)).or_insert(0) += 1;
		}
	}

	/// Write the accumulated deltas. On failure they are put back for the
	/// next flush.
	pub async fn flush(&self, pool: &PgPool) -> Result<usize, sqlx::Error> {
		let drained: Vec<(i64, String, i64)> = match self.pending.lock() {
			Ok(mut pending) => pending.drain().map(|((id, bucket), count)| (id, bucket, count)).collect(),
			Err(_) => return Ok(0),
		};
		if let Err(error) = api_keys_repo::record_usage(pool, &drained).await {
			if let Ok(mut pending) = self.pending.lock() {
				for (id, bucket, count) in drained {
					*pending.entry((id, bucket)).or_insert(0) += count;
				}
			}
			return Err(error);
		}
		Ok(drained.len())
	}

	/// Flush every `USAGE_FLUSH_INTERVAL` until `shutdown` is cancelled.
	/// The last flush is the caller's job, once HTTP traffic has drained
	/// (requests still in flight keep recording usage until then).
	pub async fn run_flusher(self, pool: PgPool, shutdown: CancellationToken) {
		let mut ticker = tokio::time::interval(USAGE_FLUSH_INTERVAL);
		ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
		loop {
			tokio::select! {
				() = shutdown.cancelled() => return,
				_ = ticker.tick() => {}
			}
			if let Err(error) = self.flush(&pool).await {
				warn!(%error, "Could not flush API key usage — retrying next interval.");
			}
		}
	}
}
