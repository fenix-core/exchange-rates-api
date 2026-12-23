// src/notifications/dispatcher.rs
//
// Background worker that turns outbox events into channel deliveries.
// Each tick:
//
//   1. `fan_out` — claim due `domain_events` (FOR UPDATE SKIP LOCKED),
//      resolve the effective channel policy of each event's provider, and
//      enqueue one `webhook_deliveries` row per matching subscription when
//      the webhook channel applies. Events are marked dispatched in the
//      same transaction — and `streamable` when the policy routes them to
//      `sse`, so every replica's `stream::EventHub` picks them up.
//   2. `deliver_due` — lease due deliveries, POST them signed, record the
//      outcome (success / retry per the spec 11 schedule / dead letter).
//
// Safe with several replicas: both steps rely on row locks / leases, not
// on a single running instance.

use std::collections::hash_map::Entry;
use std::collections::HashMap;
use std::time::Duration;

use chrono::Utc;
use sqlx::PgPool;
use tokio::task::JoinSet;
use tokio_util::sync::CancellationToken;
use tracing::{debug, info, warn};

use super::webhook::{self, Clients, WebhookBody, MAX_ATTEMPTS};
use super::{resolve, NotificationsConfig, PolicyDocument, CHANNEL_SSE, CHANNEL_WEBHOOK};
use crate::repository::webhooks_repo::{self, AttemptResult, ClaimedDelivery};
use crate::repository::{events_repo, notification_policy_repo};

const EVENTS_PER_TICK: i64 = 100;
const DELIVERIES_PER_TICK: i64 = 50;
/// A claimed delivery is hidden from other workers this long.
const DELIVERY_LEASE: Duration = Duration::from_secs(5 * 60);

/// Counters of one tick, for logs and tests.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct TickReport {
	pub events_dispatched:  usize,
	pub deliveries_created: u64,
	pub delivered:          usize,
	pub retrying:           usize,
	pub dead_lettered:      usize,
}

fn record_metrics(report: &TickReport) {
	use crate::metrics::{EVENTS_DISPATCHED, WEBHOOK_DELIVERIES};
	metrics::counter!(EVENTS_DISPATCHED).increment(report.events_dispatched as u64);
	for (result, count) in
		[("delivered", report.delivered), ("retrying", report.retrying), ("dead_lettered", report.dead_lettered)]
	{
		if count > 0 {
			metrics::counter!(WEBHOOK_DELIVERIES, "result" => result).increment(count as u64);
		}
	}
}

/// Run one full tick (fan-out + deliveries).
pub async fn tick(pool: &PgPool, config: &NotificationsConfig, clients: &Clients) -> Result<TickReport, sqlx::Error> {
	let mut report = TickReport::default();
	let (events, deliveries) = fan_out(pool, config).await?;
	report.events_dispatched = events;
	report.deliveries_created = deliveries;
	deliver_due(pool, config, clients, &mut report).await?;
	Ok(report)
}

/// Spawn the worker for the lifetime of the process.
pub async fn run(pool: PgPool, config: NotificationsConfig, shutdown: CancellationToken) {
	let clients = Clients::new(&config);
	let mut ticker = tokio::time::interval(config.poll_interval);
	ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
	info!(
		interval = ?config.poll_interval,
		channels = ?config.available_channels(),
		"Notification dispatcher started."
	);
	loop {
		// A tick already running finishes (its deliveries are recorded);
		// shutdown only stops the next one from starting.
		tokio::select! {
			() = shutdown.cancelled() => break,
			_ = ticker.tick() => {}
		}
		match tick(&pool, &config, &clients).await {
			Ok(report) if report != TickReport::default() => {
				record_metrics(&report);
				info!(?report, "Notifications dispatched.");
			}
			Ok(_) => {}
			Err(error) => warn!(%error, "Notification dispatcher tick failed; retrying next tick."),
		}
	}
	info!("Notification dispatcher stopped.");
}

/// Step 1. Returns (events dispatched, webhook deliveries created).
pub async fn fan_out(pool: &PgPool, config: &NotificationsConfig) -> Result<(usize, u64), sqlx::Error> {
	let mut tx = pool.begin().await?;
	let events = events_repo::claim_due(&mut *tx, EVENTS_PER_TICK).await?;
	if events.is_empty() {
		tx.rollback().await?;
		return Ok((0, 0));
	}

	let global = PolicyDocument::from_jsonb(notification_policy_repo::global(&mut *tx).await?.as_ref());
	let available = config.available_channels();
	let mut providers: HashMap<i64, (String, PolicyDocument)> = HashMap::new();
	let mut created = 0;
	let mut streamable: Vec<i64> = Vec::new();

	for event in &events {
		let (provider_code, override_doc) = match event.providers_id {
			Some(providers_id) => {
				if let Entry::Vacant(slot) = providers.entry(providers_id) {
					let (code, policy) = notification_policy_repo::provider_override_by_id(&mut *tx, providers_id)
						.await?
						.unwrap_or_default();
					slot.insert((code, PolicyDocument::from_jsonb(policy.as_ref())));
				}
				let (code, doc) = &providers[&providers_id];
				(Some(code.as_str()), doc.clone())
			}
			None => (None, PolicyDocument::default()),
		};

		let effective = resolve(&global, &override_doc, &available);
		if effective.delivers(CHANNEL_SSE, &event.event_type) {
			streamable.push(event.domain_events_id);
		}
		if effective.delivers(CHANNEL_WEBHOOK, &event.event_type) {
			let currency = event.payload.get("currency").and_then(|value| value.as_str());
			created += webhooks_repo::enqueue_for_event(
				&mut *tx,
				event.domain_events_id,
				&event.event_type,
				provider_code,
				currency,
			)
			.await?;
		} else {
			debug!(event = event.event_type, provider = provider_code, ?effective, "Event not routed to webhooks by policy.");
		}
	}

	let ids: Vec<i64> = events.iter().map(|event| event.domain_events_id).collect();
	events_repo::mark_dispatched(&mut *tx, &ids, &streamable).await?;
	tx.commit().await?;
	Ok((events.len(), created))
}

/// Step 2. Sends due deliveries concurrently and records each outcome.
pub async fn deliver_due(
	pool:   &PgPool,
	config: &NotificationsConfig,
	clients: &Clients,
	report: &mut TickReport,
) -> Result<(), sqlx::Error> {
	let Some(signing_key) = config.signing_key.clone() else {
		return Ok(());
	};
	let claimed = webhooks_repo::claim_due(pool, DELIVERIES_PER_TICK, DELIVERY_LEASE).await?;

	let mut tasks = JoinSet::new();
	for delivery in claimed {
		let (pool, clients, signing_key) = (pool.clone(), clients.clone(), signing_key.clone());
		tasks.spawn(async move { deliver_one(&pool, &clients, &signing_key, delivery).await });
	}
	while let Some(joined) = tasks.join_next().await {
		match joined {
			Ok(Ok(AttemptResult::Success)) => report.delivered += 1,
			Ok(Ok(AttemptResult::Retry { .. })) => report.retrying += 1,
			Ok(Ok(AttemptResult::DeadLetter)) => report.dead_lettered += 1,
			Ok(Err(error)) => warn!(%error, "Failed to record a webhook delivery outcome."),
			Err(error) => warn!(%error, "Webhook delivery task panicked."),
		}
	}
	Ok(())
}

async fn deliver_one(
	pool:        &PgPool,
	clients:     &Clients,
	signing_key: &str,
	delivery:    ClaimedDelivery,
) -> Result<AttemptResult, sqlx::Error> {
	let attempt = delivery.attempts + 1;

	if !delivery.subscription_active {
		let result = AttemptResult::DeadLetter;
		webhooks_repo::record_attempt(
			pool,
			delivery.webhook_deliveries_id,
			delivery.attempts,
			&result,
			None,
			None,
			Some("subscription disabled"),
		)
		.await?;
		return Ok(result);
	}

	let body = WebhookBody {
		id:         delivery.event_uuid,
		event_type: &delivery.event_type,
		created_at: delivery.occurs_at.to_rfc3339(),
		data:       &delivery.payload,
	};
	let bytes = serde_json::to_vec(&body).unwrap_or_default();
	let secret = webhook::subscription_secret(signing_key, delivery.subscription_uuid);
	let outcome = match clients.refusal(delivery.user_owned, &delivery.url) {
		Some(reason) => webhook::refused(reason),
		None => {
			webhook::send(
				clients.for_owner(delivery.user_owned),
				&delivery.url,
				&secret,
				delivery.event_uuid,
				&delivery.event_type,
				attempt,
				&bytes,
				Utc::now().timestamp(),
			)
			.await
		}
	};

	let result = if outcome.success {
		AttemptResult::Success
	} else {
		match webhook::next_delay(attempt, outcome.retry_after) {
			Some(after) if attempt < MAX_ATTEMPTS => AttemptResult::Retry { after },
			_ => AttemptResult::DeadLetter,
		}
	};
	if !outcome.success {
		warn!(
			delivery = delivery.webhook_deliveries_id,
			attempt,
			url = delivery.url,
			error = outcome.error.as_deref().unwrap_or("unknown"),
			?result,
			"Webhook delivery failed."
		);
	}
	webhooks_repo::record_attempt(
		pool,
		delivery.webhook_deliveries_id,
		attempt,
		&result,
		outcome.status.map(i32::from),
		outcome.body.as_deref(),
		outcome.error.as_deref(),
	)
	.await?;
	Ok(result)
}
