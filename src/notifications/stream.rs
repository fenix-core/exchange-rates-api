// src/notifications/stream.rs
//
// Live event stream behind `GET /v1/events` (ADR 0013 stage 2, `sse`
// channel). No broker: the outbox is the log.
//
//   dispatcher ──▶ domain_events (dispatched, streamable)
//                        │  every replica polls by dispatched_at
//                        ▼
//                    EventHub ──broadcast──▶ one task per SSE client
//                                             (filters, replay, keep-alive)
//
// * Live: each replica's poller reads streamable events dispatched since its
//   previous tick (minus a lookback that covers transactions committing
//   late) and broadcasts the ones it has not seen yet.
// * Replay: a reconnecting client sends `Last-Event-ID` (the event uuid);
//   its task first sends what came after that event, within
//   `SSE_REPLAY_HOURS`, then switches to the broadcast.
// * A client too slow for the broadcast buffer is disconnected; it comes
//   back with `Last-Event-ID` and replays instead of silently losing events.
// * On shutdown (`EventHub::close`) every open stream ends and new ones are
//   refused, so the HTTP drain completes; clients resume on another replica.
//
//   SSE_POLL_INTERVAL_S=2            how often each replica polls the outbox
//   SSE_MAX_CONNECTIONS=1000         open streams per replica
//   SSE_MAX_CONNECTIONS_PER_IP=5     open streams per client IP and replica
//   SSE_REPLAY_HOURS=24              how far back `Last-Event-ID` may resume

use std::collections::{HashMap, HashSet};
use std::convert::Infallible;
use std::net::IpAddr;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::response::sse::Event;
use chrono::{DateTime, Utc};
use serde::Serialize;
use sqlx::PgPool;
use tokio::sync::{broadcast, mpsc};
use tokio_stream::wrappers::ReceiverStream;
use tokio_util::sync::CancellationToken;
use tracing::{debug, info, warn};
use uuid::Uuid;

use super::KNOWN_EVENTS;
use crate::repository::events_repo::{self, StreamRow};

/// Rows read per poll / replay query.
const BATCH: i64 = 500;
/// Re-read this far behind the previous tick: an event's `dispatched_at` is
/// its transaction's start, so it may become visible a little later.
const LOOKBACK: Duration = Duration::from_secs(30);
/// Events buffered per replica for slow clients.
const BROADCAST_CAPACITY: usize = 256;
/// Events buffered per client between its task and the response body.
const CLIENT_BUFFER: usize = 64;
/// Reconnection delay suggested to `EventSource` clients.
pub const CLIENT_RETRY: Duration = Duration::from_secs(5);
/// Comment sent on idle streams so proxies keep them open.
pub const KEEP_ALIVE: Duration = Duration::from_secs(15);
/// Most values accepted per filter parameter.
const MAX_FILTER_VALUES: usize = 50;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StreamConfig {
	pub poll_interval:   Duration,
	pub max_connections: usize,
	pub max_per_ip:      usize,
	pub replay_window:   Duration,
}

impl Default for StreamConfig {
	fn default() -> Self {
		Self {
			poll_interval:   Duration::from_secs(2),
			max_connections: 1000,
			max_per_ip:      5,
			replay_window:   Duration::from_secs(24 * 3600),
		}
	}
}

impl StreamConfig {
	pub fn from_env() -> Self {
		let defaults = Self::default();
		let number = |name: &str| -> Option<u64> {
			let raw = std::env::var(name).ok()?;
			let parsed = raw.trim().parse::<u64>().ok().filter(|value| *value > 0);
			if parsed.is_none() {
				warn!(variable = name, value = raw, "Invalid number — using the default.");
			}
			parsed
		};
		Self {
			poll_interval:   number("SSE_POLL_INTERVAL_S").map_or(defaults.poll_interval, Duration::from_secs),
			max_connections: number("SSE_MAX_CONNECTIONS").map_or(defaults.max_connections, |value| value as usize),
			max_per_ip:      number("SSE_MAX_CONNECTIONS_PER_IP").map_or(defaults.max_per_ip, |value| value as usize),
			replay_window:   number("SSE_REPLAY_HOURS").map_or(defaults.replay_window, |hours| Duration::from_secs(hours * 3600)),
		}
	}
}



// =====================================================================
// Events and filters
// =====================================================================

/// One event as broadcast to every client task of a replica.
#[derive(Debug)]
pub struct StreamEvent {
	/// Internal id: dedupe between replay and live only, never sent.
	pub seq:        i64,
	pub id:         Uuid,
	pub event_type: String,
	pub provider:   Option<String>,
	pub country:    Option<String>,
	pub currency:   Option<String>,
	/// SSE `data:` — the same body a webhook receives.
	pub data:       String,
}

#[derive(Serialize)]
struct Body<'a> {
	id:         Uuid,
	#[serde(rename = "type")]
	event_type: &'a str,
	created_at: String,
	data:       &'a serde_json::Value,
}

impl From<StreamRow> for StreamEvent {
	fn from(row: StreamRow) -> Self {
		let data = serde_json::to_string(&Body {
			id:         row.uuid,
			event_type: &row.event_type,
			created_at: row.occurs_at.to_rfc3339(),
			data:       &row.payload,
		})
		.unwrap_or_default();
		let currency = row.payload.get("currency").and_then(|value| value.as_str()).map(str::to_string);
		Self {
			seq: row.domain_events_id,
			id: row.uuid,
			event_type: row.event_type,
			provider: row.provider,
			country: row.country,
			currency,
			data,
		}
	}
}

impl StreamEvent {
	fn to_sse(&self) -> Event {
		Event::default().id(self.id.to_string()).event(&self.event_type).data(&self.data)
	}
}

/// What a client asked for. An empty list matches everything; a non-empty
/// one excludes events without that field (e.g. `currency` filters out
/// `provider.fetch_failed`, like webhook subscriptions do).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct EventFilter {
	pub providers:  Vec<String>,
	pub countries:  Vec<String>,
	pub currencies: Vec<String>,
	pub events:     Vec<String>,
}

impl EventFilter {
	/// Parse comma-separated `provider`, `country`, `currency` and `events`
	/// query values. Unknown event names are an error.
	pub fn parse(
		providers:  Option<&str>,
		countries:  Option<&str>,
		currencies: Option<&str>,
		events:     Option<&str>,
	) -> Result<Self, String> {
		let filter = Self {
			providers:  split(providers, "provider", |value| value.to_ascii_lowercase())?,
			countries:  split(countries, "country", |value| value.to_ascii_uppercase())?,
			currencies: split(currencies, "currency", |value| value.to_ascii_uppercase())?,
			events:     split(events, "events", str::to_string)?,
		};
		if let Some(unknown) = filter.events.iter().find(|event| !KNOWN_EVENTS.contains(&event.as_str())) {
			return Err(format!("unknown event `{unknown}`; known: {KNOWN_EVENTS:?}"));
		}
		Ok(filter)
	}

	pub fn matches(&self, event: &StreamEvent) -> bool {
		fn allowed(list: &[String], value: Option<&str>) -> bool {
			list.is_empty() || value.is_some_and(|value| list.iter().any(|entry| entry.eq_ignore_ascii_case(value)))
		}
		allowed(&self.providers, event.provider.as_deref())
			&& allowed(&self.countries, event.country.as_deref())
			&& allowed(&self.currencies, event.currency.as_deref())
			&& allowed(&self.events, Some(&event.event_type))
	}
}

fn split(raw: Option<&str>, name: &str, normalize: impl Fn(&str) -> String) -> Result<Vec<String>, String> {
	let values: Vec<String> = raw
		.unwrap_or_default()
		.split(',')
		.map(str::trim)
		.filter(|value| !value.is_empty())
		.map(normalize)
		.collect();
	if values.len() > MAX_FILTER_VALUES {
		return Err(format!("`{name}` accepts at most {MAX_FILTER_VALUES} values"));
	}
	if let Some(bad) = values.iter().find(|value| value.len() > 64 || !value.chars().all(|c| c.is_ascii_alphanumeric() || "._-".contains(c))) {
		return Err(format!("invalid `{name}` value `{bad}`"));
	}
	Ok(values)
}



// =====================================================================
// Hub
// =====================================================================

/// Per-replica fan-out of streamable events plus the connection limits.
/// Cheap to clone.
#[derive(Clone)]
pub struct EventHub {
	inner: Arc<Inner>,
}

struct Inner {
	config:      StreamConfig,
	sender:      broadcast::Sender<Arc<StreamEvent>>,
	connections: Mutex<Connections>,
	/// Cancelled by [`EventHub::close`]: ends every client stream.
	closing:     CancellationToken,
}

#[derive(Default)]
struct Connections {
	total:  usize,
	per_ip: HashMap<Option<IpAddr>, usize>,
}

/// Why a stream was refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConnectionRefused {
	ReplicaFull,
	TooManyFromIp,
	/// The replica is shutting down.
	Closing,
}

impl std::fmt::Debug for EventHub {
	fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		formatter
			.debug_struct("EventHub")
			.field("config", &self.inner.config)
			.field("open", &self.open_connections())
			.finish()
	}
}

impl EventHub {
	pub fn new(config: StreamConfig) -> Self {
		let (sender, _) = broadcast::channel(BROADCAST_CAPACITY);
		Self {
			inner: Arc::new(Inner { config, sender, connections: Mutex::default(), closing: CancellationToken::new() }),
		}
	}

	pub fn config(&self) -> StreamConfig {
		self.inner.config
	}

	pub fn open_connections(&self) -> usize {
		self.inner.connections.lock().map(|connections| connections.total).unwrap_or_default()
	}

	/// End every open stream and refuse new ones (graceful shutdown).
	pub fn close(&self) {
		self.inner.closing.cancel();
	}

	/// Reserve a stream slot for `ip`; released when the guard drops.
	pub fn connect(&self, ip: Option<IpAddr>) -> Result<ConnectionGuard, ConnectionRefused> {
		if self.inner.closing.is_cancelled() {
			return Err(ConnectionRefused::Closing);
		}
		let mut connections = self.inner.connections.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
		if connections.total >= self.inner.config.max_connections {
			return Err(ConnectionRefused::ReplicaFull);
		}
		let from_ip = connections.per_ip.entry(ip).or_default();
		if *from_ip >= self.inner.config.max_per_ip {
			return Err(ConnectionRefused::TooManyFromIp);
		}
		*from_ip += 1;
		connections.total += 1;
		metrics::gauge!(crate::metrics::SSE_CONNECTIONS).set(connections.total as f64);
		Ok(ConnectionGuard { hub: self.clone(), ip })
	}

	/// Broadcast `rows` to every connected client of this replica.
	pub fn publish(&self, rows: Vec<StreamRow>) {
		for row in rows {
			// `Err` only means nobody is listening right now.
			let _ = self.inner.sender.send(Arc::new(StreamEvent::from(row)));
		}
	}

	/// Poll the outbox until `shutdown` is cancelled.
	pub async fn run_poller(self, pool: PgPool, shutdown: CancellationToken) {
		info!(config = ?self.config(), "Event stream poller started.");
		let mut poller = Poller::default();
		let mut ticker = tokio::time::interval(self.config().poll_interval);
		ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
		loop {
			tokio::select! {
				() = shutdown.cancelled() => break,
				_ = ticker.tick() => {}
			}
			if let Err(error) = poller.poll(&pool, &self).await {
				warn!(%error, "Event stream poll failed; retrying next tick.");
			}
		}
		info!("Event stream poller stopped.");
	}

	/// Open a client stream: replay after `last_event_id` (if any), then
	/// live events, both through `filter`. Holds `guard` until the client
	/// goes away.
	pub fn open(
		&self,
		pool:          PgPool,
		filter:        EventFilter,
		last_event_id: Option<Uuid>,
		guard:         ConnectionGuard,
	) -> ReceiverStream<Result<Event, Infallible>> {
		let (sender, receiver) = mpsc::channel(CLIENT_BUFFER);
		// Subscribe before replaying so nothing falls between the two.
		let mut live = self.inner.sender.subscribe();
		let replay_window = self.inner.config.replay_window;
		let closing = self.inner.closing.clone();
		tokio::spawn(async move {
			let _guard = guard;
			let hello = Event::default().retry(CLIENT_RETRY).comment("connected");
			if sender.send(Ok(hello)).await.is_err() {
				return;
			}

			let mut replayed: HashSet<i64> = HashSet::new();
			if let Some(uuid) = last_event_id {
				let not_before = Utc::now() - chrono::Duration::from_std(replay_window).unwrap_or_default();
				match events_repo::stream_after(&pool, uuid, not_before, BATCH).await {
					Ok(rows) => {
						for event in rows.into_iter().map(StreamEvent::from) {
							replayed.insert(event.seq);
							if filter.matches(&event) && sender.send(Ok(event.to_sse())).await.is_err() {
								return;
							}
						}
					}
					Err(error) => warn!(%error, "Event stream replay failed; continuing live."),
				}
			}

			loop {
				tokio::select! {
					() = sender.closed() => return,
					// Dropping `sender` ends the response body; the client
					// reconnects (another replica) with `Last-Event-ID`.
					() = closing.cancelled() => return,
					received = live.recv() => match received {
						Ok(event) => {
							if replayed.remove(&event.seq) || !filter.matches(&event) {
								continue;
							}
							if sender.send(Ok(event.to_sse())).await.is_err() {
								return;
							}
						}
						Err(broadcast::error::RecvError::Lagged(missed)) => {
							debug!(missed, "SSE client lagged; closing so it resumes with Last-Event-ID.");
							return;
						}
						Err(broadcast::error::RecvError::Closed) => return,
					},
				}
			}
		});
		ReceiverStream::new(receiver)
	}
}

/// A reserved stream slot.
pub struct ConnectionGuard {
	hub: EventHub,
	ip:  Option<IpAddr>,
}

impl Drop for ConnectionGuard {
	fn drop(&mut self) {
		let mut connections = self.hub.inner.connections.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
		connections.total = connections.total.saturating_sub(1);
		metrics::gauge!(crate::metrics::SSE_CONNECTIONS).set(connections.total as f64);
		if let Some(from_ip) = connections.per_ip.get_mut(&self.ip) {
			*from_ip -= 1;
			if *from_ip == 0 {
				connections.per_ip.remove(&self.ip);
			}
		}
	}
}

/// Cursor of one replica's poller.
#[derive(Default)]
pub struct Poller {
	/// Database time at the start of the previous poll.
	previous: Option<DateTime<Utc>>,
	/// Events already broadcast, with their `dispatched_at`, kept while
	/// they can still show up inside the lookback.
	seen:     HashMap<i64, DateTime<Utc>>,
}

impl Poller {
	/// Broadcast streamable events not seen yet. Returns how many.
	pub async fn poll(&mut self, pool: &PgPool, hub: &EventHub) -> Result<usize, sqlx::Error> {
		let lookback = chrono::Duration::from_std(LOOKBACK).unwrap_or_default();
		if hub.inner.sender.receiver_count() == 0 {
			// Nobody listening: skip the queries; clients that come later
			// replay with `Last-Event-ID`.
			self.previous = None;
			self.seen.clear();
			return Ok(0);
		}
		let now: DateTime<Utc> = sqlx::query_scalar("SELECT now()").fetch_one(pool).await?;
		let mut since = self.previous.unwrap_or(now) - lookback;
		let mut fresh = Vec::new();
		loop {
			let rows = events_repo::stream_since(pool, since, BATCH).await?;
			let full = rows.len() as i64 == BATCH;
			let last = rows.last().map(|row| row.dispatched_at);
			for row in rows {
				if self.seen.insert(row.domain_events_id, row.dispatched_at).is_none() {
					fresh.push(row);
				}
			}
			match last {
				Some(last) if full && last > since => since = last,
				_ => break,
			}
		}
		self.previous = Some(now);
		self.seen.retain(|_, dispatched_at| *dispatched_at >= now - lookback * 2);
		let count = fresh.len();
		hub.publish(fresh);
		Ok(count)
	}
}



#[cfg(test)]
mod tests {
	use serde_json::json;

	use super::*;

	fn event(provider: &str, country: &str, currency: Option<&str>, event_type: &str) -> StreamEvent {
		StreamEvent::from(StreamRow {
			domain_events_id: 1,
			uuid:             Uuid::nil(),
			event_type:       event_type.to_string(),
			provider:         Some(provider.to_string()),
			country:          Some(country.to_string()),
			payload:          currency.map_or_else(|| json!({"provider": provider}), |currency| json!({"currency": currency})),
			occurs_at:        Utc::now(),
			dispatched_at:    Utc::now(),
		})
	}

	#[test]
	fn filters_normalize_and_match() {
		let filter = EventFilter::parse(Some("VE_BCV, ar_bcra"), Some("ve"), Some("usd"), Some("rate.published")).unwrap();
		assert_eq!(filter.providers, vec!["ve_bcv", "ar_bcra"]);
		assert_eq!(filter.countries, vec!["VE"]);
		assert!(filter.matches(&event("ve_bcv", "VE", Some("USD"), "rate.published")));
		assert!(!filter.matches(&event("ve_bcv", "VE", Some("EUR"), "rate.published")));
		assert!(!filter.matches(&event("ve_bcv", "VE", Some("USD"), "rate.effective")));
		assert!(!filter.matches(&event("co_banrep", "CO", Some("USD"), "rate.published")));
		assert!(!filter.matches(&event("ve_bcv", "VE", None, "rate.published")), "currency filter drops currency-less events");
		assert!(EventFilter::default().matches(&event("ve_bcv", "VE", None, "provider.fetch_failed")));
	}

	#[test]
	fn filters_reject_bad_input() {
		assert!(EventFilter::parse(None, None, None, Some("rate.updated")).unwrap_err().contains("rate.updated"));
		assert!(EventFilter::parse(Some("ve bcv"), None, None, None).is_err());
		let many = vec!["usd"; MAX_FILTER_VALUES + 1].join(",");
		assert!(EventFilter::parse(None, None, Some(&many), None).is_err());
	}

	#[test]
	fn the_body_matches_the_webhook_shape() {
		let sent = event("ve_bcv", "VE", Some("USD"), "rate.published");
		let body: serde_json::Value = serde_json::from_str(&sent.data).unwrap();
		assert_eq!(body["type"], "rate.published");
		assert_eq!(body["data"]["currency"], "USD");
		assert!(body["id"].is_string() && body["created_at"].is_string());
	}

	#[test]
	fn connections_are_capped_per_ip_and_replica() {
		let hub = EventHub::new(StreamConfig { max_connections: 3, max_per_ip: 2, ..StreamConfig::default() });
		let ip: Option<IpAddr> = Some("203.0.113.7".parse().unwrap());
		let first = hub.connect(ip).unwrap();
		let _second = hub.connect(ip).unwrap();
		assert_eq!(hub.connect(ip).err(), Some(ConnectionRefused::TooManyFromIp));
		let _other = hub.connect(Some("198.51.100.1".parse().unwrap())).unwrap();
		assert_eq!(hub.connect(None).err(), Some(ConnectionRefused::ReplicaFull));
		drop(first);
		assert_eq!(hub.open_connections(), 2);
		assert!(hub.connect(ip).is_ok(), "slot released on drop");
	}

	#[test]
	fn a_closed_hub_refuses_streams() {
		let hub = EventHub::new(StreamConfig::default());
		assert!(hub.connect(None).is_ok());
		hub.close();
		assert_eq!(hub.connect(None).err(), Some(ConnectionRefused::Closing));
	}
}
