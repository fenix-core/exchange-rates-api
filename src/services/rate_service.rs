// src/services/rate_service.rs
//
// Domain service sitting between the HTTP handlers / scheduler and the
// repositories. Owns the logic that used to be duplicated (or stubbed with
// zeros) across `src/v1/ve/bcv/mod.rs` and `src/scheduler/job.rs`:
//
//   * Comparing the latest stored rate against the previous one to fill the
//     `previous_rate` / `amount_difference` / `percent_difference` / `status`
//     fields of the public `RateResponse`.
//   * Picking the cache TTL from the rate's `valid_until` (spec 05-cache:
//     `valid_until - now()` with a 30 s floor).
//   * Persisting `RawRate`s produced by a provider, stamping each row with
//     the validity window computed by the declarative engine
//     (`src/providers/validity.rs`, spec 13-domain-rules).
//
// Pure functions (`compute_change`, `cache_ttl`) are unit-tested here; the
// DB-backed functions are covered by the `#[sqlx::test]` suite in
// `src/services/integration_tests.rs`.

use std::collections::HashMap;
use std::time::Duration;

use chrono::{DateTime, NaiveDate, Utc};
use rust_decimal::Decimal;
use serde::Serialize;
use serde_json::Value as JsonValue;
use sqlx::PgPool;
use tracing::{debug, warn};

use crate::app_state::AppState;
use crate::cache::{Cache, CacheKey};
use crate::models::RateResponse;
use crate::providers::calendar::{CalendarPolicy, SourceDate};
use crate::providers::holidays::HolidayCalendar;
use crate::providers::validity::ValidityRule;
use crate::providers::{RawRate, TradeSide, ValidityWindow};
use crate::repository::rates_repo::{self, RateRow, UpsertOutcome};
use crate::repository::{currencies_repo, events_repo, holidays_repo, providers_repo};

/// Lower bound for any cache TTL — spec 05-cache. Prevents a rate that is
/// about to expire from being cached for a few milliseconds and stampeding
/// the DB right after.
pub const MIN_CACHE_TTL: Duration = Duration::from_secs(30);

/// Upper bound for any cache TTL. A rate valid for days (BCV over a weekend)
/// would otherwise sit in cache for days, hiding admin corrections and fresh
/// scheduler writes that did not go through cache invalidation.
pub const MAX_CACHE_TTL: Duration = Duration::from_secs(3600);

/// TTL used when the rate has no declared expiry (`valid_until IS NULL`,
/// "valid until the next publication").
pub const DEFAULT_CACHE_TTL: Duration = Duration::from_secs(300);

/// Decimal places kept on `percent_difference`. Matches the precision shown
/// in spec 04-rest-api (`"percent": "0.6688"`).
const PERCENT_DECIMALS: u32 = 4;

/// Drop every cached payload of a provider (all sides, current and next).
/// Best-effort.
pub async fn invalidate_cache(cache: &Cache, provider_code: &str) {
	for key in CacheKey::all_rates(provider_code) {
		if let Err(error) = cache.del(&key).await {
			warn!(%key, %error, "Failed to invalidate cached rates.");
		}
	}
}



// =====================================================================
// Change computation
// =====================================================================

/// Movement of the latest rate against the previous one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Direction {
	Up,
	Down,
	Same,
	Unknown,
}

impl Direction {
	/// Legacy single-character wire form used by `RateResponse.status`:
	/// `>` up, `<` down, `=` same, `?` unknown.
	pub fn as_symbol(&self) -> &'static str {
		match self {
			Self::Up => ">",
			Self::Down => "<",
			Self::Same => "=",
			Self::Unknown => "?",
		}
	}
}

/// Difference between the current rate and the previous publication. Every
/// field except `direction` is `None` when there is no previous rate.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RateChange {
	pub previous_rate:      Option<Decimal>,
	pub amount_difference:  Option<Decimal>,
	pub percent_difference: Option<Decimal>,
	pub direction:          Direction,
}

/// Compare `current` against `previous`. `percent_difference` is expressed in
/// percent (`1.5` means +1.5 %) and is `None` when `previous` is zero, since
/// a relative change against zero is undefined.
pub fn compute_change(current: Decimal, previous: Option<Decimal>) -> RateChange {
	let Some(previous) = previous else {
		return RateChange {
			previous_rate:      None,
			amount_difference:  None,
			percent_difference: None,
			direction:          Direction::Unknown,
		};
	};

	let amount = current - previous;
	let percent = if previous.is_zero() {
		None
	} else {
		(amount * Decimal::ONE_HUNDRED)
			.checked_div(previous)
			.map(|value| value.round_dp(PERCENT_DECIMALS))
	};
	let direction = match current.cmp(&previous) {
		std::cmp::Ordering::Greater => Direction::Up,
		std::cmp::Ordering::Less => Direction::Down,
		std::cmp::Ordering::Equal => Direction::Same,
	};

	RateChange {
		previous_rate:      Some(previous),
		amount_difference:  Some(amount),
		percent_difference: percent,
		direction,
	}
}

/// Cache TTL for a rate expiring at `valid_until`, clamped to
/// [`MIN_CACHE_TTL`, `MAX_CACHE_TTL`]. Open-ended rates get
/// [`DEFAULT_CACHE_TTL`].
pub fn cache_ttl(valid_until: Option<DateTime<Utc>>, now: DateTime<Utc>) -> Duration {
	let Some(valid_until) = valid_until else {
		return DEFAULT_CACHE_TTL;
	};
	let remaining = (valid_until - now).to_std().unwrap_or(Duration::ZERO);
	remaining.clamp(MIN_CACHE_TTL, MAX_CACHE_TTL)
}



// =====================================================================
// Read path
// =====================================================================

/// Which rate of a pair to serve.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum RateSelection {
	/// The rate in force now (default).
	#[default]
	Current,
	/// The next published rate that is not in force yet (BCV publishes on
	/// Friday 16:00 the rate valid from Monday 08:00).
	Next,
}

/// A selected rate for a `(provider, quote currency)` pair, its change
/// against the rate in force before it, and its validity boundaries.
#[derive(Debug, Clone)]
pub struct CurrentRate {
	pub latest:          RateRow,
	pub change:          RateChange,
	/// End of validity: the stored `valid_until`, else the `valid_from` of
	/// the next published rate (if any).
	pub valid_until:     Option<DateTime<Utc>>,
	/// For [`RateSelection::Current`]: when an already-published next rate
	/// takes effect. Lets clients offer a "next rate" toggle.
	pub next_valid_from: Option<DateTime<Utc>>,
}

impl CurrentRate {
	/// Map onto the public DTO. `source` / `base_currency` / `currency` are
	/// passed in because `RateRow` only carries foreign keys.
	pub fn to_response(
		&self,
		source:        &str,
		base_currency: &str,
		currency:      &str,
		calendar:      &CalendarPolicy,
	) -> RateResponse {
		let mut response = RateResponse::default()
			.set_source(source)
			.set_base_currency(base_currency)
			.set_currency(currency)
			.set_timestamp(self.legacy_timestamp(calendar).to_rfc3339())
			.set_rate(self.latest.rate)
			.set_status(self.change.direction.as_symbol());

		if self.latest.trade_side != TradeSide::Mid {
			response.trade_side = Some(self.latest.trade_side.as_str().to_string());
		}
		if let Some(raw) = &self.latest.raw {
			response.median_rate = raw
				.get("median")
				.and_then(JsonValue::as_str)
				.and_then(|value| value.parse().ok());
			response.sample_size = raw
				.get("sample_size")
				.and_then(JsonValue::as_u64)
				.and_then(|value| u32::try_from(value).ok());
		}
		response.contributing_sources = self.latest.contributing_sources.clone();
		response.published_at = Some(self.latest.published_at.to_rfc3339());
		response.value_date = Some(calendar.local_date(self.latest.valid_from).to_string());
		response.valid_from = Some(self.latest.valid_from.to_rfc3339());
		response.valid_until = self.valid_until.map(|instant| instant.to_rfc3339());
		response.next_valid_from = self.next_valid_from.map(|instant| instant.to_rfc3339());

		if let Some(inverted_rate) = self.latest.inverted_rate {
			response = response.set_inverted_rate(inverted_rate);
		}
		if let Some(previous_rate) = self.change.previous_rate {
			response = response.set_previous_rate(previous_rate);
		}
		if let Some(amount_difference) = self.change.amount_difference {
			response = response.set_amount_difference(amount_difference);
		}
		if let Some(percent_difference) = self.change.percent_difference {
			response = response.set_percent_difference(percent_difference);
		}
		response
	}

	/// `/v1` `timestamp`: for value-date sources the value date at local
	/// midnight (its meaning before ADR 0013, parsed by existing consumers);
	/// otherwise the publication instant.
	pub fn legacy_timestamp(&self, calendar: &CalendarPolicy) -> DateTime<Utc> {
		match calendar.source_date {
			SourceDate::Publication => self.latest.published_at,
			SourceDate::ValueDate => calendar
				.value_date_midnight(calendar.local_date(self.latest.valid_from))
				.unwrap_or(self.latest.published_at),
		}
	}

	/// Cache TTL for this rate — see [`cache_ttl`].
	pub fn cache_ttl(&self, now: DateTime<Utc>) -> Duration {
		cache_ttl(self.latest.valid_until, now)
	}

	/// Time until the served rate stops being the right answer: the next
	/// rate takes effect (`Current`) or this one does (`Next`). Caches must
	/// not outlive it, so no 30 s floor here — only 1 s.
	pub fn time_to_switch(&self, now: DateTime<Utc>, selection: RateSelection) -> Option<Duration> {
		let boundary = match selection {
			RateSelection::Current => self.next_valid_from,
			RateSelection::Next => Some(self.latest.valid_from),
		}?;
		Some((boundary - now).to_std().unwrap_or(Duration::ZERO).max(Duration::from_secs(1)))
	}
}

/// Rate in force now plus the previous one, with the change between them.
/// Returns `None` when the pair has no stored rate yet. See [`rate_at`].
pub async fn current_rate(
	pool:          &PgPool,
	providers_id:  i64,
	currencies_id: i64,
	trade_side:    TradeSide,
) -> Result<Option<CurrentRate>, sqlx::Error> {
	rate_at(pool, providers_id, currencies_id, trade_side, RateSelection::Current, Utc::now()).await
}

/// Select a rate by validity at `now`:
///
/// * `Current` — the rate in force (`valid_from <= now`). When nothing is
///   in force yet (fresh install on a Friday night: only Monday's rate is
///   stored) the earliest published rate is returned instead of nothing;
///   its `valid_from` tells the client it is ahead.
/// * `Next` — the earliest rate published but not yet in force; `None`
///   when there is none.
///
/// The change is computed against the rate in force right before the
/// selected one.
pub async fn rate_at(
	pool:          &PgPool,
	providers_id:  i64,
	currencies_id: i64,
	trade_side:    TradeSide,
	selection:     RateSelection,
	now:           DateTime<Utc>,
) -> Result<Option<CurrentRate>, sqlx::Error> {
	let pending = rates_repo::next_after(pool, providers_id, currencies_id, trade_side, now).await?;
	let (latest, next_valid_from) = match selection {
		RateSelection::Current => {
			match rates_repo::valid_at(pool, providers_id, currencies_id, trade_side, now).await? {
				Some(row) => (row, pending.as_ref().map(|next| next.valid_from)),
				None => match pending {
					Some(row) => {
						let after = rates_repo::next_after(pool, providers_id, currencies_id, trade_side, row.valid_from).await?;
						(row, after.map(|next| next.valid_from))
					}
					None => return Ok(None),
				},
			}
		}
		RateSelection::Next => match pending {
			Some(row) => {
				let after = rates_repo::next_after(pool, providers_id, currencies_id, trade_side, row.valid_from).await?;
				(row, after.map(|next| next.valid_from))
			}
			None => return Ok(None),
		},
	};

	let previous = rates_repo::valid_before(pool, providers_id, currencies_id, trade_side, latest.valid_from).await?;
	let change = compute_change(latest.rate, previous.map(|row| row.rate));
	let valid_until = latest.valid_until.or(next_valid_from);
	// `next_valid_from` is only meaningful to clients for the current rate.
	let next_valid_from = match selection {
		RateSelection::Current => next_valid_from.filter(|instant| *instant > now),
		RateSelection::Next => None,
	};

	Ok(Some(CurrentRate { latest, change, valid_until, next_valid_from }))
}



// =====================================================================
// Write path
// =====================================================================

/// How [`persist_rates`] treats a row that already exists for the same
/// `(provider, currency, published_at)`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WriteMode {
	/// Keep the stored row (`ON CONFLICT DO NOTHING`). Live fetches: the
	/// first observation of a publication wins.
	InsertOnly,
	/// Overwrite when the `source_hash` differs. Bulk imports: lets an admin
	/// correct history by re-importing a fixed file.
	Upsert,
	/// Write nothing; report what `Upsert` would do. A rate repeated in the
	/// file is compared with the stored one each time.
	Preview,
}

/// A stored rate replaced by another value.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ReplacedRate {
	pub currency:   String,
	pub trade_side: TradeSide,
	/// Local date the rate takes effect, the one official files show.
	pub value_date: NaiveDate,
	pub old_rate:   Decimal,
	pub new_rate:   Decimal,
}

/// A rate the database rejected; the cause is in the log.
#[derive(Debug, Clone, PartialEq)]
pub struct FailedRate {
	pub currency:   String,
	/// Local date the rate takes effect, the one official files show.
	pub value_date: NaiveDate,
	pub rate:       Decimal,
}

/// What [`persist_rates`] did, or would do in [`WriteMode::Preview`].
#[derive(Debug, Clone, Default)]
pub struct PersistOutcome {
	/// Rows inserted or updated; 0 in a preview.
	pub written:   u32,
	pub new:       u32,
	/// Includes the rows where only metadata differs.
	pub unchanged: u32,
	pub changes:   Vec<ReplacedRate>,
	/// The rest of the batch is written anyway.
	pub failures:  Vec<FailedRate>,
}

/// Persist every `RawRate` returned by a provider. Idempotent via
/// `rates_repo::insert_rate`'s `ON CONFLICT DO NOTHING`, so re-runs and
/// concurrent replicas are harmless. See [`persist_rates`].
pub async fn persist_raw_rates(
	pool:         &PgPool,
	providers_id: i64,
	rates:        &[RawRate],
) -> Result<u32, sqlx::Error> {
	persist_rates(pool, providers_id, rates, WriteMode::InsertOnly).await.map(|outcome| outcome.written)
}

/// Persist `rates` for a provider.
///
/// Each row gets the validity window computed from the provider's
/// `validity_rule` (falling back to `immediate` when the rule is missing or
/// malformed). Currencies not seeded in the catalog are skipped with a
/// warning so one bad row never blocks the batch.
pub async fn persist_rates(
	pool:         &PgPool,
	providers_id: i64,
	rates:        &[RawRate],
	mode:         WriteMode,
) -> Result<PersistOutcome, sqlx::Error> {
	let Some(base_currencies_id) =
		providers_repo::find_base_currencies_id_by_id(pool, providers_id).await?
	else {
		warn!(providers_id, "Provider row not found — skipping persist.");
		return Ok(PersistOutcome::default());
	};

	let validity = load_validity(pool, providers_id).await;
	let mut currency_ids: HashMap<String, Option<i64>> = HashMap::new();

	// Newest first: only the newest publication of a pair emits events
	// (`events_repo::record_rate_events`), so a back-filled window (BCRA's
	// 10 days) notifies once, not once per day.
	let mut ordered: Vec<&RawRate> = rates.iter().collect();
	ordered.sort_by_key(|rate| std::cmp::Reverse(rate.published_at));

	let mut outcome = PersistOutcome::default();
	for raw in ordered {
		let currencies_id = match currency_ids.get(&raw.currency) {
			Some(cached) => *cached,
			None => {
				let resolved = currencies_repo::find_id_by_code(pool, &raw.currency).await?;
				currency_ids.insert(raw.currency.clone(), resolved);
				resolved
			}
		};
		let Some(currencies_id) = currencies_id else {
			warn!(
				providers_id,
				currency = raw.currency,
				"Quote currency not seeded in the catalog — skipping this rate."
			);
			continue;
		};

		let window = validity.window_for(raw.published_at);
		let published_at = validity.publication_instant(raw.published_at);
		let mut insert = rates_repo::InsertRate::new(
				providers_id,
				currencies_id,
				base_currencies_id,
				raw.rate,
				published_at,
			)
			.with_trade_side(raw.trade_side)
			.with_valid_window(window.valid_from, window.valid_until)
			.with_source_hash(raw.source_hash.clone());

		// Compute `1 / rate` when the provider did not. A zero rate keeps the
		// column NULL ("unknown") rather than failing the division.
		if let Some(inverted) = raw.inverted_rate.or_else(|| invert(raw.rate)) {
			insert = insert.with_inverted_rate(inverted);
		}
		if raw.raw != JsonValue::Null {
			insert = insert.with_raw(raw.raw.clone());
		}

		let stored = match mode {
			WriteMode::InsertOnly => insert_with_events(pool, insert)
				.await
				.map(|inserted| if inserted.is_some() { UpsertOutcome::New } else { UpsertOutcome::Unchanged }),
			WriteMode::Upsert => rates_repo::upsert_rate(pool, insert).await,
			WriteMode::Preview => rates_repo::preview_upsert(pool, &insert).await,
		};
		if mode != WriteMode::Preview && matches!(&stored, Ok(result) if *result != UpsertOutcome::Unchanged) {
			outcome.written += 1;
		}
		match stored {
			Ok(UpsertOutcome::New) => outcome.new += 1,
			Ok(UpsertOutcome::Changed { old_rate, new_rate }) => outcome.changes.push(ReplacedRate {
				currency:   raw.currency.clone(),
				trade_side: raw.trade_side,
				value_date: validity.calendar.local_date(window.valid_from),
				old_rate:   old_rate.normalize(),
				new_rate:   new_rate.normalize(),
			}),
			Ok(UpsertOutcome::Refreshed | UpsertOutcome::Unchanged) => {
				outcome.unchanged += 1;
				debug!(providers_id, currency = raw.currency, "Rate already persisted with the same value.");
			}
			Err(error) => {
				warn!(
					providers_id,
					currency = raw.currency,
					%error,
					"Failed to insert rate — skipping this row."
				);
				outcome.failures.push(FailedRate {
					currency:   raw.currency.clone(),
					value_date: validity.calendar.local_date(window.valid_from),
					rate:       raw.rate,
				});
			}
		}
	}

	Ok(outcome)
}

// =====================================================================
// Aggregators
// =====================================================================

/// `ve_dolar_promedio`: arithmetic mean, per currency, of the rates in force
/// of every provider of its country that counts toward the average
/// (`providers.affects_average`, default true; aggregators never count).
/// A pair contributes to `provider_currencies.average_currencies_id`
/// (Binance's USDT → USD). Spec 15 §5 + average-membership migration.
pub const DOLAR_PROMEDIO: &str = "ve_dolar_promedio";

/// An average needs at least two sources — never published from one side.
const MIN_AVERAGE_INPUTS: usize = 2;

/// Recompute aggregates after `provider_code` persisted new rates (or its
/// average membership changed), and drop their cached payloads.
/// Best-effort: failures are logged, never propagated to the caller.
pub async fn refresh_aggregates(state: &AppState, provider_code: &str) {
	if provider_code == DOLAR_PROMEDIO {
		return;
	}
	let Some(pool) = state.pool.as_ref() else {
		return;
	};
	match compute_dolar_promedio(pool, Utc::now()).await {
		Ok(Some(rates_id)) => {
			debug!(rates_id, trigger = provider_code, "Dólar Promedio recomputed.");
			invalidate_cache(&state.cache, DOLAR_PROMEDIO).await;
		}
		Ok(None) => debug!(trigger = provider_code, "Dólar Promedio unchanged or inputs missing."),
		Err(error) => warn!(trigger = provider_code, %error, "Failed to recompute Dólar Promedio."),
	}
}

/// Recompute the average of every currency `ve_dolar_promedio` publishes,
/// from the rates in force at `now`. Returns the last new `rates_id`, or
/// `None` when nothing changed (same input rows as the stored average) or
/// fewer than [`MIN_AVERAGE_INPUTS`] sources have a rate.
///
/// Each source contributes its `mid` rate, or `buy` for order books (the
/// reference side, spec 15 §3). `published_at` = `now`, the moment the
/// average is computed: it only runs when its inputs changed (source hash),
/// and dating it after the newest input would collide with the previous
/// average whenever the composition changes but the newest input does not.
pub async fn compute_dolar_promedio(pool: &PgPool, now: DateTime<Utc>) -> Result<Option<i64>, sqlx::Error> {
	let Some(target_id) = providers_repo::find_id_by_code(pool, DOLAR_PROMEDIO).await? else {
		return Ok(None);
	};
	let Some(base_id) = providers_repo::find_base_currencies_id_by_id(pool, target_id).await? else {
		return Ok(None);
	};

	let mut last_inserted = None;
	for currency in currencies_repo::list_codes_for_provider(pool, target_id).await? {
		let Some(currencies_id) = currencies_repo::find_id_by_code(pool, &currency).await? else {
			continue;
		};
		if let Some(rates_id) = compute_average_for(pool, target_id, base_id, currencies_id, now).await? {
			last_inserted = Some(rates_id);
		}
	}
	Ok(last_inserted)
}

async fn compute_average_for(
	pool:          &PgPool,
	target_id:     i64,
	base_id:       i64,
	currencies_id: i64,
	now:           DateTime<Utc>,
) -> Result<Option<i64>, sqlx::Error> {
	let mut inputs = Vec::new();
	for input in providers_repo::list_average_inputs(pool, target_id, currencies_id).await? {
		// The rate in force, not one published ahead (BCV's Monday rate is
		// out on Friday): the average must reflect what applies now.
		for side in [TradeSide::Mid, TradeSide::Buy] {
			if let Some(row) = rates_repo::valid_at(pool, input.providers_id, input.currencies_id, side, now).await? {
				inputs.push((input.code.clone(), side, row));
				break;
			}
		}
	}
	if inputs.len() < MIN_AVERAGE_INPUTS {
		return Ok(None);
	}

	let source_hash = inputs
		.iter()
		.map(|(_, _, row)| row.rates_id.to_string())
		.collect::<Vec<_>>()
		.join("|");
	let previous_hash: Option<String> = sqlx::query_scalar(
		"SELECT source_hash FROM rates
		 WHERE providers_id = $1 AND currencies_id = $2 AND is_active AND status = 'active'
		 ORDER BY published_at DESC LIMIT 1",
	)
	.bind(target_id)
	.bind(currencies_id)
	.fetch_optional(pool)
	.await?
	.flatten();
	if previous_hash.as_deref() == Some(source_hash.as_str()) {
		return Ok(None);
	}

	let sum: Decimal = inputs.iter().map(|(_, _, row)| row.rate).sum();
	let rate = sum / Decimal::from(inputs.len() as u32);
	let published_at = now;
	let contributing_sources = serde_json::json!({
		"formula": "arithmetic_mean",
		"sources": inputs.iter().map(|(code, side, row)| serde_json::json!({
			"provider_code": code,
			"rates_id": row.rates_id,
			"rate": row.rate.to_string(),
			"trade_side": side.as_str(),
			"published_at": row.published_at,
		})).collect::<Vec<_>>(),
	});

	let mut insert = rates_repo::InsertRate::new(target_id, currencies_id, base_id, rate, published_at)
		.with_source_hash(source_hash)
		.with_contributing_sources(contributing_sources);
	if let Some(inverted) = invert(rate) {
		insert = insert.with_inverted_rate(inverted);
	}
	insert_with_events(pool, insert).await
}

/// Insert a live rate and, in the same transaction, its outbox events
/// (`rate.published` / `rate.effective`, ADR 0013 stage 2). Bulk imports use
/// `upsert_rate` directly and never notify: they are history, not news.
async fn insert_with_events(pool: &PgPool, insert: rates_repo::InsertRate) -> Result<Option<i64>, sqlx::Error> {
	let mut tx = pool.begin().await?;
	let inserted = rates_repo::insert_rate(&mut *tx, insert).await?;
	if let Some(rates_id) = inserted {
		events_repo::record_rate_events(&mut *tx, rates_id).await?;
	}
	tx.commit().await?;
	Ok(inserted)
}

fn invert(rate: Decimal) -> Option<Decimal> {
	if rate.is_zero() {
		None
	} else {
		Decimal::ONE.checked_div(rate)
	}
}

/// Validity rule + holiday snapshot for one provider, loaded once per batch.
struct ProviderValidity {
	rule:     Option<ValidityRule>,
	calendar: CalendarPolicy,
	holidays: HolidayCalendar,
}

impl ProviderValidity {
	fn fallback() -> Self {
		Self { rule: None, calendar: CalendarPolicy::permissive(chrono_tz::UTC), holidays: HolidayCalendar::empty() }
	}

	/// `reported` is the date the source gave (for value-date sources, the
	/// value date at local midnight) — the validity rule interprets it.
	fn window_for(&self, reported: DateTime<Utc>) -> ValidityWindow {
		match &self.rule {
			Some(rule) => rule.evaluate(reported, &self.holidays),
			None => ValidityWindow::immediate(reported),
		}
	}

	/// Real publication instant to store as `published_at` (ADR 0013): the
	/// reported date itself, or — for `source_date = value_date` — the
	/// previous business day at `publish_time` (BCV: value date Monday →
	/// published Friday 16:00). Falls back to the reported date when the
	/// calendar has no business day to offer.
	fn publication_instant(&self, reported: DateTime<Utc>) -> DateTime<Utc> {
		match self.calendar.source_date {
			SourceDate::Publication => reported,
			SourceDate::ValueDate => self
				.calendar
				.publication_for_value_date(self.calendar.local_date(reported), &self.holidays)
				.unwrap_or(reported),
		}
	}
}

/// Best-effort load of the validity inputs. Any DB error degrades to the
/// `immediate` rule — a missing window must never block persisting a rate.
async fn load_validity(pool: &PgPool, providers_id: i64) -> ProviderValidity {
	let context = match providers_repo::find_validity_context_by_id(pool, providers_id).await {
		Ok(Some(context)) => context,
		Ok(None) => return ProviderValidity::fallback(),
		Err(error) => {
			warn!(providers_id, %error, "DB error reading `validity_rule` — using immediate validity.");
			return ProviderValidity::fallback();
		}
	};

	let rule = context.validity_rule.as_ref().and_then(ValidityRule::from_jsonb);
	let calendar = CalendarPolicy::from_jsonb(
		context.calendar_policy.as_ref(),
		context.timezone.parse().unwrap_or(chrono_tz::UTC),
	);
	let holidays = match holidays_repo::load_calendar_for_country(pool, &context.country_code).await {
		Ok(holidays) => holidays,
		Err(error) => {
			warn!(
				providers_id,
				country = context.country_code,
				%error,
				"DB error loading holidays — evaluating validity without them."
			);
			HolidayCalendar::empty()
		}
	};

	ProviderValidity { rule, calendar, holidays }
}



#[cfg(test)]
mod tests {
	use std::str::FromStr;

	use super::*;

	fn dec(value: &str) -> Decimal {
		Decimal::from_str(value).unwrap()
	}

	fn at(rfc3339: &str) -> DateTime<Utc> {
		DateTime::parse_from_rfc3339(rfc3339).unwrap().with_timezone(&Utc)
	}

	#[test]
	fn compute_change_without_previous_is_unknown() {
		let change = compute_change(dec("36.42"), None);
		assert_eq!(change.direction, Direction::Unknown);
		assert_eq!(change.direction.as_symbol(), "?");
		assert!(change.previous_rate.is_none());
		assert!(change.amount_difference.is_none());
		assert!(change.percent_difference.is_none());
	}

	#[test]
	fn compute_change_up_matches_spec_example() {
		// Spec 04-rest-api: 36.1830 → 36.4250 = +0.2420 / +0.6688 %.
		let change = compute_change(dec("36.4250"), Some(dec("36.1830")));
		assert_eq!(change.direction, Direction::Up);
		assert_eq!(change.direction.as_symbol(), ">");
		assert_eq!(change.previous_rate, Some(dec("36.1830")));
		assert_eq!(change.amount_difference, Some(dec("0.2420")));
		assert_eq!(change.percent_difference, Some(dec("0.6688")));
	}

	#[test]
	fn compute_change_down_is_negative() {
		let change = compute_change(dec("90"), Some(dec("100")));
		assert_eq!(change.direction, Direction::Down);
		assert_eq!(change.direction.as_symbol(), "<");
		assert_eq!(change.amount_difference, Some(dec("-10")));
		assert_eq!(change.percent_difference, Some(dec("-10")));
	}

	#[test]
	fn compute_change_same_is_zero() {
		let change = compute_change(dec("100.00"), Some(dec("100")));
		assert_eq!(change.direction, Direction::Same);
		assert_eq!(change.direction.as_symbol(), "=");
		assert!(change.amount_difference.unwrap().is_zero());
		assert!(change.percent_difference.unwrap().is_zero());
	}

	#[test]
	fn compute_change_against_zero_has_no_percent() {
		let change = compute_change(dec("5"), Some(Decimal::ZERO));
		assert_eq!(change.direction, Direction::Up);
		assert_eq!(change.amount_difference, Some(dec("5")));
		assert!(change.percent_difference.is_none());
	}

	#[test]
	fn cache_ttl_defaults_when_open_ended() {
		assert_eq!(cache_ttl(None, Utc::now()), DEFAULT_CACHE_TTL);
	}

	#[test]
	fn cache_ttl_uses_remaining_validity() {
		let now = at("2026-05-02T12:00:00Z");
		let valid_until = at("2026-05-02T12:10:00Z");
		assert_eq!(cache_ttl(Some(valid_until), now), Duration::from_secs(600));
	}

	#[test]
	fn cache_ttl_has_floor_for_expiring_or_expired_rates() {
		let now = at("2026-05-02T12:00:00Z");
		assert_eq!(cache_ttl(Some(at("2026-05-02T12:00:05Z")), now), MIN_CACHE_TTL);
		assert_eq!(cache_ttl(Some(at("2026-05-01T12:00:00Z")), now), MIN_CACHE_TTL);
	}

	#[test]
	fn cache_ttl_has_ceiling_for_long_windows() {
		let now = at("2026-05-02T12:00:00Z");
		assert_eq!(cache_ttl(Some(at("2026-05-05T08:00:00Z")), now), MAX_CACHE_TTL);
	}
}
