// src/services/rate_store.rs
//
// Storage port of the rate read path. `RateQuery` asks the store for the
// catalog entry, stored rates and averaging map of a provider, and hands it
// live-fetched rates to keep — it never sees a connection pool. Two
// implementations, chosen once when `AppState` is built:
//
//   * `PgRateStore` — Postgres (the normal deployment).
//   * `NullRateStore` — no persistence (`APP_MODE=stateless` or DB down in
//     `auto`): nothing is stored, every lookup misses, so the read path falls
//     through to live fetches.

use std::time::Duration;

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use std::collections::BTreeMap;
use sqlx::PgPool;
use tracing::{debug, warn};

use crate::error::AppError;
use crate::models::RatesListResponse;
use crate::providers::calendar::CalendarPolicy;
use crate::providers::{RawRate, TradeSide};
use crate::repository::{currencies_repo, providers_repo};
use crate::services::rate_query::ResolvedProvider;
use crate::services::rate_service::{self, RateSelection};

/// What the catalog knows about a provider.
#[derive(Debug, Clone)]
pub struct CatalogEntry {
	pub code:          String,
	pub base_currency: String,
	pub base_url:      Option<String>,
	/// Publication calendar (ADR 0013).
	pub calendar:      CalendarPolicy,
	/// Currencies currently published (`provider_currencies`). Empty = the
	/// catalog does not restrict them.
	pub currencies:    Vec<String>,
}

// `async_trait` marks the boxed futures `#[must_use]`, which they already are.
#[allow(clippy::double_must_use)]
#[async_trait]
pub trait RateStore: Send + Sync {
	/// `true` when rates are kept between requests, so the rate in force and
	/// the next one can be read back instead of derived from a fetch.
	fn keeps_history(&self) -> bool;

	/// Catalog entry of an active provider.
	async fn catalog_entry(&self, code: &str) -> Result<Option<CatalogEntry>, AppError>;

	/// Every published currency of `resolved` for one side and selection,
	/// with its cache TTL. `None` on any miss (partial coverage included).
	async fn stored_rates(
		&self,
		resolved: &ResolvedProvider,
		side: TradeSide,
		selection: RateSelection,
	) -> Option<(RatesListResponse, Duration)>;

	/// Keep live-fetched rates. Returns how many were new.
	async fn save(&self, provider_code: &str, rates: &[RawRate]) -> Result<u64, String>;

	/// Currency `currency` of `provider_code` counts as in the country
	/// average, when the catalog maps it (Binance `USDT` → `USD`).
	async fn average_currency(&self, provider_code: &str, currency: &str) -> Option<String>;
}

/// No persistence: every lookup misses and nothing is kept.
pub struct NullRateStore;

#[async_trait]
impl RateStore for NullRateStore {
	fn keeps_history(&self) -> bool {
		false
	}

	async fn catalog_entry(&self, _code: &str) -> Result<Option<CatalogEntry>, AppError> {
		Ok(None)
	}

	async fn stored_rates(
		&self,
		_resolved: &ResolvedProvider,
		_side: TradeSide,
		_selection: RateSelection,
	) -> Option<(RatesListResponse, Duration)> {
		None
	}

	async fn save(&self, _provider_code: &str, _rates: &[RawRate]) -> Result<u64, String> {
		Ok(0)
	}

	async fn average_currency(&self, _provider_code: &str, _currency: &str) -> Option<String> {
		None
	}
}

/// Postgres-backed store.
pub struct PgRateStore {
	pool: PgPool,
}

impl PgRateStore {
	pub fn new(pool: PgPool) -> Self {
		Self { pool }
	}
}

#[async_trait]
impl RateStore for PgRateStore {
	fn keeps_history(&self) -> bool {
		true
	}

	async fn catalog_entry(&self, code: &str) -> Result<Option<CatalogEntry>, AppError> {
		let Some(summary) = providers_repo::find_summary_by_code(&self.pool, code).await? else {
			return Ok(None);
		};
		let currencies = currencies_repo::list_codes_for_provider(&self.pool, summary.providers_id).await?;
		Ok(Some(CatalogEntry {
			calendar: CalendarPolicy::from_jsonb(
				summary.calendar_policy.as_ref(),
				summary.timezone.parse().unwrap_or(chrono_tz::UTC),
			),
			code: summary.code,
			base_currency: summary.base_currency,
			base_url: summary.base_url,
			currencies: currencies.into_iter().collect(),
		}))
	}

	async fn stored_rates(
		&self,
		resolved: &ResolvedProvider,
		side: TradeSide,
		selection: RateSelection,
	) -> Option<(RatesListResponse, Duration)> {
		db_read(&self.pool, resolved, side, selection).await
	}

	async fn save(&self, provider_code: &str, rates: &[RawRate]) -> Result<u64, String> {
		let providers_id = providers_repo::find_id_by_code(&self.pool, provider_code)
			.await
			.map_err(|error| format!("provider lookup failed: {error}"))?
			.ok_or_else(|| format!("provider `{provider_code}` not in the catalog"))?;
		let inserted = rate_service::persist_raw_rates(&self.pool, providers_id, rates)
			.await
			.map_err(|error| format!("persist failed: {error}"))?;
		Ok(u64::from(inserted))
	}

	async fn average_currency(&self, provider_code: &str, currency: &str) -> Option<String> {
		let providers_id = providers_repo::find_id_by_code(&self.pool, provider_code).await.ok()??;
		providers_repo::average_currency_map(&self.pool, providers_id).await.ok()?.get(currency).cloned()
	}
}

/// Every published currency must have a stored rate; partial coverage is a
/// miss so consumers never get an incomplete payload. The TTL is the
/// shortest across currencies.
async fn db_read(
	pool:      &PgPool,
	resolved:  &ResolvedProvider,
	side:      TradeSide,
	selection: RateSelection,
) -> Option<(RatesListResponse, Duration)> {
	let providers_id = match providers_repo::find_id_by_code(pool, &resolved.code).await {
		Ok(Some(id)) => id,
		Ok(None) => return None,
		Err(error) => {
			warn!(provider = resolved.code, %error, "DB error resolving provider.");
			return None;
		}
	};
	if resolved.currencies.is_empty() {
		return None;
	}

	let now = Utc::now();
	let mut rates = BTreeMap::new();
	let mut latest: Option<DateTime<Utc>> = None;
	let mut ttl = rate_service::MAX_CACHE_TTL;

	for currency in &resolved.currencies {
		let currencies_id = match currencies_repo::find_id_by_code(pool, currency).await {
			Ok(Some(id)) => id,
			Ok(None) => return None,
			Err(error) => {
				warn!(provider = resolved.code, currency, %error, "DB error resolving currency.");
				return None;
			}
		};
		let current = match rate_service::rate_at(pool, providers_id, currencies_id, side, selection, now).await {
			Ok(Some(current)) => current,
			Ok(None) => {
				debug!(provider = resolved.code, currency, "No stored rate; DB read is a miss.");
				return None;
			}
			Err(error) => {
				warn!(provider = resolved.code, currency, %error, "DB error reading current rate.");
				return None;
			}
		};
		let stamp = current.legacy_timestamp(&resolved.calendar);
		latest = Some(latest.map_or(stamp, |prev| prev.max(stamp)));
		let rate_ttl = match current.latest.valid_until {
			Some(_) => current.cache_ttl(now),
			None => resolved.open_ended_ttl,
		};
		ttl = ttl.min(rate_ttl);
		// Never cache past the moment the answer changes (next rate takes
		// effect) — the 30 s floor of `cache_ttl` does not apply here.
		if let Some(switch) = current.time_to_switch(now, selection) {
			ttl = ttl.min(switch);
		}
		rates.insert(
			currency.clone(),
			current.to_response(&resolved.display_name, &resolved.base_currency, currency, &resolved.calendar),
		);
	}

	let response = RatesListResponse {
		source:        resolved.display_name.clone(),
		base_url:      resolved.base_url.clone(),
		timestamp:     latest.unwrap_or(now).to_rfc3339(),
		base_currency: resolved.base_currency.clone(),
		rates,
	};
	Some((response, ttl))
}

