use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use rust_decimal::Decimal;
use serde::Serialize;
use thiserror::Error;

pub mod ar;
pub mod calendar;
pub mod catalog;
pub mod co;
pub mod holidays;
pub mod http;
#[cfg(test)]
pub(crate) mod mock_http;
pub mod mx;
pub mod resilience;
pub mod validity;
pub mod ve;

/// Currency identifier (ISO 4217 for fiat, free-form for crypto).
pub type CurrencyCode = String;

/// Per-provider settings.
#[derive(Clone)]
pub struct ProvidersConfig {
	/// `PROVIDERS_ENABLED`: codes to register. `None` (unset, empty or `all`)
	/// = every provider in [`catalog::KNOWN_PROVIDERS`] whose settings exist.
	pub enabled:              Option<Vec<String>>,
	/// `BANXICO_TOKEN[_FILE]` (free SIE registration). `None` = the MX
	/// provider is not registered.
	pub banxico_token:        Option<String>,
	/// `BINANCE_P2P_TRANS_AMOUNT`: reference trade size in VES (positive).
	pub binance_trans_amount: String,
}

impl ProvidersConfig {
	pub fn read(reader: &mut crate::config::Reader) -> Self {
		let binance_trans_amount = match reader.string("BINANCE_P2P_TRANS_AMOUNT") {
			None => ve::binance_p2p::DEFAULT_TRANS_AMOUNT.to_string(),
			Some(value) if value.parse::<Decimal>().is_ok_and(|amount| amount > Decimal::ZERO) => value,
			Some(value) => {
				reader.error("BINANCE_P2P_TRANS_AMOUNT", format!("`{value}` must be a positive amount"));
				ve::binance_p2p::DEFAULT_TRANS_AMOUNT.to_string()
			}
		};
		let config = Self {
			enabled: read_enabled(reader),
			banxico_token: reader.secret("BANXICO_TOKEN"),
			binance_trans_amount,
		};
		for (code, setting) in catalog::unmet_requirements(&config) {
			reader.error("PROVIDERS_ENABLED", format!("`{code}` is enabled but `{setting}` is not set"));
		}
		config
	}
}

/// `PROVIDERS_ENABLED`: comma-separated codes, case-insensitive, duplicates
/// collapsed. Unknown codes are errors (a typo must not drop a source).
fn read_enabled(reader: &mut crate::config::Reader) -> Option<Vec<String>> {
	let raw = reader.string("PROVIDERS_ENABLED")?;
	if raw.eq_ignore_ascii_case("all") {
		return None;
	}
	let mut enabled: Vec<String> = Vec::new();
	for code in raw.split(',').map(|code| code.trim().to_ascii_lowercase()).filter(|code| !code.is_empty()) {
		if !catalog::KNOWN_PROVIDERS.contains(&code.as_str()) {
			reader.error(
				"PROVIDERS_ENABLED",
				format!("unknown provider `{code}`; known: {}", catalog::KNOWN_PROVIDERS.join(", ")),
			);
		} else if !enabled.contains(&code) {
			enabled.push(code);
		}
	}
	if enabled.is_empty() {
		reader.error("PROVIDERS_ENABLED", "names no provider (unset it or use `all` for every provider)");
		return None;
	}
	Some(enabled)
}

impl std::fmt::Debug for ProvidersConfig {
	fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		formatter
			.debug_struct("ProvidersConfig")
			.field("enabled", &self.enabled)
			.field("banxico_token", &self.banxico_token.as_ref().map(|_| "<redacted>"))
			.field("binance_trans_amount", &self.binance_trans_amount)
			.finish()
	}
}



// ====================================================================
// Errors
// ====================================================================

#[derive(Error, Debug)]
pub enum ProviderError {
	#[error("network error: {0}")]
	Network(#[from] reqwest::Error),

	#[error("parse error: {0}")]
	Parse(String),

	#[error("rate not found in source")]
	NotFound,

	#[error("source returned no change since previous fetch")]
	NoChange,

	#[error("source rate-limited us (retry after {retry_after_s}s)")]
	RateLimited { retry_after_s: u64 },

	#[error("source schema changed unexpectedly: {0}")]
	SchemaChanged(String),

	/// The circuit breaker is open: the source failed repeatedly (or
	/// rate-limited us) and is not called until the cooldown ends.
	#[error("source temporarily unavailable (circuit open, retry after {retry_after_s}s)")]
	Unavailable { retry_after_s: u64 },

	/// Required configuration (e.g. an API token) is missing.
	#[error("provider not configured: {0}")]
	NotConfigured(String),
}



// ====================================================================
// Provider metadata + auxiliary types
// ====================================================================

/// Classification of a rate source. Mirrors the `provider_kind` Postgres enum
/// declared in `migrations/.._catalogs_and_providers.sql`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProviderKind {
	CentralBank,
	CommercialBank,
	ExchangeHouse,
	P2P,
	Aggregator,
}

impl ProviderKind {
	/// Wire-form used by the database `provider_kind` enum.
	pub fn as_db_value(&self) -> &'static str {
		match self {
			Self::CentralBank => "central_bank",
			Self::CommercialBank => "commercial_bank",
			Self::ExchangeHouse => "exchange_house",
			Self::P2P => "p2p",
			Self::Aggregator => "aggregator",
		}
	}
}

#[derive(Debug, Clone)]
pub struct ProviderMetadata {
	/// Canonical code, e.g. `"ve_bcv"`. Format: `{country_code_lower}_{short_name}`.
	pub code: String,
	/// Public path segment: `/v1/{country}/{slug}/…` (`bcv`, `bcra`).
	/// Usually the code without the country prefix.
	pub slug: String,
	/// Short display name used as `source` in responses (`BCV`, `BCRA`).
	pub display_name: String,
	pub name: String,
	/// One-line description for the `/v1/{country}` listing.
	pub description: String,
	/// ISO 3166-1 alpha-2 country code (e.g. `"VE"`, `"AR"`). Matches `countries.code`.
	pub country_code: String,
	pub kind: ProviderKind,
	pub base_currency: CurrencyCode,
	pub base_url: Option<String>,
}

#[derive(Debug, Clone)]
pub struct ScheduleHint {
	/// Cron expression compatible with `tokio-cron-scheduler`.
	pub cron: String,
	/// IANA timezone, e.g. `"America/Caracas"`.
	pub timezone: String,
}

#[derive(Debug, Clone)]
pub struct FetchContext {
	pub now: DateTime<Utc>,
	/// Last known `source_hash` per currency, used to short-circuit
	/// unchanged fetches by returning `ProviderError::NoChange`.
	pub previous_hashes: HashMap<CurrencyCode, String>,
	pub timeout: Duration,
	pub user_agent: String,
	/// Also return recent history the source offers (BCV's quarterly
	/// workbook), so the rate in force can be told apart from one published
	/// ahead. Set by the stateless API path, where there is no stored
	/// history; scheduled fetches leave it off.
	pub include_history: bool,
	/// Accept an invalid TLS certificate from the source. Only set while staff
	/// keep a temporary exception for it (`providers.accept_invalid_certs_until`);
	/// ignored by providers without `supports_invalid_certs`.
	pub accept_invalid_certs: bool,
}

impl FetchContext {
	pub fn new(timeout: Duration, user_agent: impl Into<String>) -> Self {
		Self {
			now: Utc::now(),
			previous_hashes: HashMap::new(),
			timeout,
			user_agent: user_agent.into(),
			include_history: false,
			accept_invalid_certs: false,
		}
	}
}

/// Side of the book a rate belongs to. Mirrors the `rates_trade_side`
/// Postgres enum. `Mid` = single value without a side (central banks);
/// order books (Binance P2P) publish `Buy` and `Sell` separately and the two
/// are never averaged together — the spread is data (spec 15 §3).
#[derive(
	Debug, Clone, Copy, PartialEq, Eq, Hash, Default, sqlx::Type, serde::Serialize, serde::Deserialize,
)]
#[sqlx(type_name = "rates_trade_side", rename_all = "snake_case")]
#[serde(rename_all = "snake_case")]
pub enum TradeSide {
	#[default]
	Mid,
	Buy,
	Sell,
}

impl TradeSide {
	pub fn as_str(&self) -> &'static str {
		match self {
			Self::Mid => "mid",
			Self::Buy => "buy",
			Self::Sell => "sell",
		}
	}

	pub fn parse(value: &str) -> Option<Self> {
		match value.trim().to_ascii_lowercase().as_str() {
			"mid" => Some(Self::Mid),
			"buy" => Some(Self::Buy),
			"sell" => Some(Self::Sell),
			_ => None,
		}
	}
}

/// Key of `FetchContext::previous_hashes`: the currency code for `Mid`
/// (unchanged for every single-value provider), `{currency}:{side}` otherwise.
pub fn source_hash_key(currency: &str, side: TradeSide) -> String {
	match side {
		TradeSide::Mid => currency.to_string(),
		side => format!("{currency}:{}", side.as_str()),
	}
}

/// Single rate row produced by a provider — domain shape, decoupled from the
/// REST DTOs in `crate::models`. Decimal precision per ADR 0002.
#[derive(Debug, Clone)]
pub struct RawRate {
	pub currency: CurrencyCode,
	pub trade_side: TradeSide,
	pub rate: Decimal,
	pub inverted_rate: Option<Decimal>,
	pub published_at: DateTime<Utc>,
	/// Stable hash of the source payload — used to detect "no change" cheaply.
	pub source_hash: String,
	/// Original payload (HTML snippet, raw JSON, CSV row) for auditing.
	pub raw: serde_json::Value,
}

/// Canonical `source_hash` for a single-value rate: `{currency}|{rate}|{published_at}`.
/// Shared by the BCV scrape path and the bulk importer so a re-imported row
/// that matches a scraped one hashes identically (and the upsert is a no-op).
pub fn rate_source_hash(currency: &str, rate: Decimal, published_at: DateTime<Utc>) -> String {
	format!("{currency}|{rate}|{}", published_at.to_rfc3339())
}

/// `true` when, for every currency, the newest fetched rate hashes the same
/// as the newest stored one — the provider should answer `NoChange`.
/// Providers that return a window of recent publications (BCRA, Banrep,
/// Banxico) compare only the latest per currency. First run (no stored
/// hashes) is always a change.
pub fn latest_rates_unchanged(rates: &[RawRate], previous_hashes: &HashMap<CurrencyCode, String>) -> bool {
	if rates.is_empty() || previous_hashes.is_empty() {
		return false;
	}
	let mut latest: HashMap<String, &RawRate> = HashMap::new();
	for rate in rates {
		latest
			.entry(source_hash_key(&rate.currency, rate.trade_side))
			.and_modify(|current| {
				if rate.published_at > current.published_at {
					*current = rate;
				}
			})
			.or_insert(rate);
	}
	latest
		.iter()
		.all(|(key, rate)| previous_hashes.get(key) == Some(&rate.source_hash))
}

#[derive(Debug, Clone)]
pub struct ValidityWindow {
	pub valid_from: DateTime<Utc>,
	/// `None` means "valid until the next publication" — common when a source
	/// has no explicit expiry and the next fetch determines the boundary.
	pub valid_until: Option<DateTime<Utc>>,
}

impl ValidityWindow {
	/// Default window: rate is valid from `published_at` onwards until the next
	/// publication. Used by providers that have no declared `validity_rule`.
	pub fn immediate(published_at: DateTime<Utc>) -> Self {
		Self {
			valid_from: published_at,
			valid_until: None,
		}
	}
}



// ====================================================================
// Trait
// ====================================================================

/// A rate source, as seen by the HTTP layer and the scheduler. Split by role
/// (interface segregation):
///
///   * [`ProviderDescriptor`] — static facts (no I/O): identity, currencies,
///     schedule, validity rules, book sides, cache and routing hints.
///   * [`RateFetcher`] — the one I/O operation: fetch fresh rates.
///
/// Implement both for a new source, then:
///
///   1. Put it in `src/providers/{country}/{name}.rs`.
///   2. Register it at bootstrap (`main.rs`).
///   3. Seed a row in the `providers` table with the same `code`.
///
/// Providers are pure — they MUST NOT persist, cache, or decide when to fetch.
/// Those concerns live in the service layer. Bulk historical files are
/// parsed by the spec-driven native importer (spec 08), not by providers.
pub trait ExchangeProvider: ProviderDescriptor + RateFetcher {}

impl<T: ProviderDescriptor + RateFetcher + ?Sized> ExchangeProvider for T {}

/// Static description of a provider. Every method is cheap and side-effect free.
pub trait ProviderDescriptor: Send + Sync {
	/// Static metadata (no I/O).
	fn metadata(&self) -> ProviderMetadata;

	/// Currencies this provider can return rates for.
	fn supported_currencies(&self) -> Vec<CurrencyCode>;

	/// Default cron + timezone. Can be overridden per-provider in the DB row.
	fn schedule_hint(&self) -> ScheduleHint;

	/// Compute the validity window of a freshly-published rate. Default is
	/// `immediate(published_at)`; providers with declared rules (e.g. BCV's
	/// Thu/Fri publishing schedule) should override.
	fn validity_window(&self, published_at: DateTime<Utc>) -> ValidityWindow {
		ValidityWindow::immediate(published_at)
	}

	/// Whether an HTTP request that misses cache and DB may call the
	/// upstream directly. Sources with tight rate limits (Binance P2P)
	/// return `false` so only the scheduler ever touches them.
	fn allow_live_fetch(&self) -> bool {
		true
	}

	/// Book sides this provider publishes. Single-value sources: `[Mid]`.
	fn trade_sides(&self) -> Vec<TradeSide> {
		vec![TradeSide::Mid]
	}

	/// Side served when a request does not pass `?trade_side=`.
	fn default_trade_side(&self) -> TradeSide {
		self.trade_sides().first().copied().unwrap_or_default()
	}

	/// Cache TTL for open-ended rates, when the generic default (5 min) does
	/// not match the provider's publication cadence.
	fn cache_ttl_hint(&self) -> Option<Duration> {
		None
	}

	/// Whether staff may temporarily accept this source's invalid TLS
	/// certificates (`FetchContext::accept_invalid_certs`).
	fn supports_invalid_certs(&self) -> bool {
		false
	}

	/// The source's own archive of historical files, when it publishes one.
	fn history_archive(&self) -> Option<&dyn HistoryArchive> {
		None
	}

	/// Extra public route segments that resolve to this provider
	/// (`/v1/ve/average` → Dólar Promedio, same as `/v1/ve/promedio`).
	fn route_aliases(&self) -> Vec<String> {
		Vec::new()
	}

	/// Currency a pair of this provider counts as in the country average
	/// (Binance's `USDT` is the parallel-dollar reference → `USD`). Used to
	/// compute the average live when there is no persistence.
	fn average_currency(&self, currency: &str) -> String {
		currency.to_string()
	}
}

/// One historical file listed by a source.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct HistoryFile {
	pub name:    String,
	pub year:    i32,
	pub quarter: u8,
}

/// Official historical files a source publishes, in the provider's native bulk
/// format. Read on request by the bulk importer, never by the scheduler.
#[allow(clippy::double_must_use)]
#[async_trait]
pub trait HistoryArchive: Send + Sync {
	/// Files the source lists now, newest first.
	async fn list_files(&self, ctx: &FetchContext) -> Result<Vec<HistoryFile>, ProviderError>;

	/// Content of one listed file, at most `max_bytes`. `name` comes from the
	/// client: anything that is not a file name of this archive must be
	/// [`ProviderError::NotFound`], without calling the source.
	async fn download_file(&self, name: &str, max_bytes: usize, ctx: &FetchContext) -> Result<Vec<u8>, ProviderError>;
}

/// Fetches fresh rates from the source.
// `async_trait` marks the boxed futures `#[must_use]`, which they already are.
#[allow(clippy::double_must_use)]
#[async_trait]
pub trait RateFetcher: Send + Sync {
	/// Fetch fresh rates from the source. The scheduler wraps this with the
	/// configured retry policy and distributed lock.
	///
	/// Implementations SHOULD return [`ProviderError::NoChange`] when the
	/// `source_hash` matches one in `ctx.previous_hashes` — this lets the
	/// scheduler skip re-persisting unchanged data.
	async fn fetch(&self, ctx: &FetchContext) -> Result<Vec<RawRate>, ProviderError>;
}



// ====================================================================
// Registry
// ====================================================================

/// Process-wide lookup of provider implementations by code.
///
/// Cheap to clone — both the outer map and individual providers live behind
/// `Arc`, so cloning bumps refcounts only.
#[derive(Clone)]
pub struct ProviderRegistry {
	inner: Arc<HashMap<String, Arc<dyn ExchangeProvider>>>,
}

impl ProviderRegistry {
	/// Build an empty registry. Used at bootstrap before any provider is
	/// registered, or in tests.
	pub fn empty() -> Self {
		Self {
			inner: Arc::new(HashMap::new()),
		}
	}

	/// Build a registry from a list of provider implementations. Each provider
	/// is keyed by its own `metadata().code`. Later providers with the same
	/// code overwrite earlier ones.
	pub fn from_providers(providers: Vec<Arc<dyn ExchangeProvider>>) -> Self {
		let mut map: HashMap<String, Arc<dyn ExchangeProvider>> = HashMap::new();
		for provider in providers {
			let code = provider.metadata().code;
			map.insert(code, provider);
		}
		Self {
			inner: Arc::new(map),
		}
	}

	/// Wrap every provider in [`resilience::ResilientProvider`] (metrics +
	/// circuit breaker). Applied once at bootstrap; tests use the bare
	/// registry.
	pub fn with_resilience(self, config: resilience::ResilienceConfig) -> Self {
		let map = self
			.inner
			.iter()
			.map(|(code, provider)| (code.clone(), resilience::ResilientProvider::wrap(provider.clone(), config)))
			.collect();
		Self { inner: Arc::new(map) }
	}

	pub fn get(&self, code: &str) -> Option<Arc<dyn ExchangeProvider>> {
		self.inner.get(code).cloned()
	}

	/// Resolve the public route pair `/v1/{country}/{slug}` (case-insensitive).
	pub fn find_by_route(&self, country: &str, slug: &str) -> Option<Arc<dyn ExchangeProvider>> {
		self.inner
			.values()
			.find(|provider| {
				let metadata = provider.metadata();
				metadata.country_code.eq_ignore_ascii_case(country)
					&& (metadata.slug.eq_ignore_ascii_case(slug)
						|| provider.route_aliases().iter().any(|alias| alias.eq_ignore_ascii_case(slug)))
			})
			.cloned()
	}

	/// Metadata of every registered provider, sorted by code.
	pub fn list_metadata(&self) -> Vec<ProviderMetadata> {
		let mut metadata: Vec<ProviderMetadata> = self.inner.values().map(|provider| provider.metadata()).collect();
		metadata.sort_by(|left, right| left.code.cmp(&right.code));
		metadata
	}

	pub fn contains(&self, code: &str) -> bool {
		self.inner.contains_key(code)
	}

	pub fn list_codes(&self) -> Vec<String> {
		let mut codes: Vec<String> = self.inner.keys().cloned().collect();
		codes.sort();
		codes
	}

	pub fn len(&self) -> usize {
		self.inner.len()
	}

	pub fn is_empty(&self) -> bool {
		self.inner.is_empty()
	}
}

impl std::fmt::Debug for ProviderRegistry {
	fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		formatter
			.debug_struct("ProviderRegistry")
			.field("codes", &self.list_codes())
			.finish()
	}
}

impl Default for ProviderRegistry {
	fn default() -> Self {
		Self::empty()
	}
}
