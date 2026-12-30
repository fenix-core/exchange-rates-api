// src/providers/resilience.rs
//
// Decorator applied to every registered provider (`ProviderRegistry::
// with_resilience`). Providers stay pure fetchers; cross-cutting concerns of
// calling an upstream live here, once, for both callers (scheduler and the
// live HTTP read path):
//
//   * Metrics — `provider_calls_total{provider,outcome}` and
//     `provider_call_duration_seconds{provider}` per upstream call, plus the
//     `provider_circuit_open{provider}` gauge.
//   * Circuit breaker — after `threshold` consecutive failures (network,
//     parse, schema change), or at once on a 429, the provider is not called
//     for the cooldown (or `Retry-After`). Calls fail fast with
//     `ProviderError::Unavailable`, so a dead source no longer costs every
//     request a full timeout. When the cooldown ends one probe goes through:
//     success closes the circuit, failure reopens it.
//
// Retries stay where they are: the scheduler's per-provider `retry_policy`.
// The HTTP path never retries — it must not hold a request.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use tracing::{info, warn};

use super::{
	CurrencyCode, ExchangeProvider, HistoryArchive, ProviderDescriptor, RateFetcher, FetchContext, ProviderError, ProviderMetadata, RawRate, ScheduleHint,
	TradeSide, ValidityWindow,
};
use crate::config::Reader;

const DEFAULT_THRESHOLD: u32 = 5;
const DEFAULT_COOLDOWN: Duration = Duration::from_secs(60);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ResilienceConfig {
	/// `PROVIDER_CIRCUIT_THRESHOLD`: consecutive failures that open the
	/// circuit. `0` disables the breaker (metrics stay).
	pub failure_threshold: u32,
	/// `PROVIDER_CIRCUIT_COOLDOWN_S`: how long an open circuit rejects calls.
	pub cooldown:          Duration,
}

impl Default for ResilienceConfig {
	fn default() -> Self {
		Self { failure_threshold: DEFAULT_THRESHOLD, cooldown: DEFAULT_COOLDOWN }
	}
}

impl ResilienceConfig {
	pub fn read(reader: &mut Reader) -> Self {
		Self {
			failure_threshold: reader.parse("PROVIDER_CIRCUIT_THRESHOLD", DEFAULT_THRESHOLD),
			cooldown:          reader.seconds("PROVIDER_CIRCUIT_COOLDOWN_S", DEFAULT_COOLDOWN),
		}
	}
}

/// Whether an error means the upstream is unhealthy (vs. answered).
fn is_failure(error: &ProviderError) -> bool {
	matches!(
		error,
		ProviderError::Network(_)
			| ProviderError::Parse(_)
			| ProviderError::SchemaChanged(_)
			| ProviderError::RateLimited { .. }
	)
}

fn outcome_label(result: &Result<Vec<RawRate>, ProviderError>) -> &'static str {
	match result {
		Ok(_) => "ok",
		Err(ProviderError::NoChange) => "no_change",
		Err(ProviderError::NotFound) => "not_found",
		Err(ProviderError::RateLimited { .. }) => "rate_limited",
		Err(ProviderError::Network(_)) => "network_error",
		Err(ProviderError::Parse(_) | ProviderError::SchemaChanged(_)) => "parse_error",
		Err(_) => "error",
	}
}

#[derive(Debug, Default)]
struct BreakerState {
	consecutive_failures: u32,
	open_until:           Option<Instant>,
	/// The cooldown ended and one probe call is in flight.
	probing:              bool,
}

/// Consecutive-failure circuit breaker. Synchronous critical sections only.
#[derive(Debug)]
pub struct CircuitBreaker {
	config: ResilienceConfig,
	state:  Mutex<BreakerState>,
}

impl CircuitBreaker {
	pub fn new(config: ResilienceConfig) -> Self {
		Self { config, state: Mutex::new(BreakerState::default()) }
	}

	fn enabled(&self) -> bool {
		self.config.failure_threshold > 0
	}

	/// `Some(seconds to wait)` when the call must not go through.
	fn admit(&self, now: Instant) -> Option<u64> {
		if !self.enabled() {
			return None;
		}
		let mut state = self.state.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
		match state.open_until {
			Some(until) if until > now => {
				// Round up: a caller told "retry after N s" must not be early.
				let remaining = until - now;
				Some((remaining.as_secs() + u64::from(remaining.subsec_nanos() > 0)).max(1))
			}
			// Cooldown over: let exactly one probe through.
			Some(_) if state.probing => Some(1),
			Some(_) => {
				state.probing = true;
				None
			}
			None => None,
		}
	}

	/// Record the result of an admitted call. Returns `Some(true)` when the
	/// circuit just opened, `Some(false)` when it just closed.
	fn record(&self, now: Instant, error: Option<&ProviderError>) -> Option<bool> {
		if !self.enabled() {
			return None;
		}
		let mut state = self.state.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
		let was_open = state.open_until.is_some();
		state.probing = false;
		match error.filter(|error| is_failure(error)) {
			None => {
				*state = BreakerState::default();
				was_open.then_some(false)
			}
			Some(error) => {
				state.consecutive_failures += 1;
				let cooldown = match error {
					ProviderError::RateLimited { retry_after_s } => Some(self.config.cooldown.max(Duration::from_secs(*retry_after_s))),
					_ if was_open || state.consecutive_failures >= self.config.failure_threshold => Some(self.config.cooldown),
					_ => None,
				};
				let cooldown = cooldown?;
				state.open_until = Some(now + cooldown);
				Some(true)
			}
		}
	}
}

/// `ExchangeProvider` decorator: metrics + circuit breaker around `fetch`.
pub struct ResilientProvider {
	inner:   Arc<dyn ExchangeProvider>,
	code:    String,
	breaker: CircuitBreaker,
}

impl ResilientProvider {
	pub fn wrap(inner: Arc<dyn ExchangeProvider>, config: ResilienceConfig) -> Arc<dyn ExchangeProvider> {
		let code = inner.metadata().code;
		metrics::gauge!(crate::metrics::PROVIDER_CIRCUIT_OPEN, "provider" => code.clone()).set(0.0);
		Arc::new(Self { inner, code, breaker: CircuitBreaker::new(config) })
	}
}

// `async_trait` marks the boxed futures `#[must_use]`, which they already are.
#[allow(clippy::double_must_use)]
#[async_trait]
impl RateFetcher for ResilientProvider {
	async fn fetch(&self, ctx: &FetchContext) -> Result<Vec<RawRate>, ProviderError> {
		if let Some(retry_after_s) = self.breaker.admit(Instant::now()) {
			metrics::counter!(crate::metrics::PROVIDER_CALLS, "provider" => self.code.clone(), "outcome" => "circuit_open")
				.increment(1);
			return Err(ProviderError::Unavailable { retry_after_s });
		}
		let started = Instant::now();
		let result = self.inner.fetch(ctx).await;
		metrics::counter!(crate::metrics::PROVIDER_CALLS, "provider" => self.code.clone(), "outcome" => outcome_label(&result))
			.increment(1);
		metrics::histogram!(crate::metrics::PROVIDER_CALL_DURATION, "provider" => self.code.clone())
			.record(started.elapsed().as_secs_f64());
		match self.breaker.record(Instant::now(), result.as_ref().err()) {
			Some(true) => {
				metrics::gauge!(crate::metrics::PROVIDER_CIRCUIT_OPEN, "provider" => self.code.clone()).set(1.0);
				warn!(provider = self.code, "Circuit opened — upstream calls paused for the cooldown.");
			}
			Some(false) => {
				metrics::gauge!(crate::metrics::PROVIDER_CIRCUIT_OPEN, "provider" => self.code.clone()).set(0.0);
				info!(provider = self.code, "Circuit closed — upstream answered again.");
			}
			None => {}
		}
		result
	}
}

impl ProviderDescriptor for ResilientProvider {
	fn metadata(&self) -> ProviderMetadata {
		self.inner.metadata()
	}

	fn supported_currencies(&self) -> Vec<CurrencyCode> {
		self.inner.supported_currencies()
	}

	fn schedule_hint(&self) -> ScheduleHint {
		self.inner.schedule_hint()
	}

	fn validity_window(&self, published_at: DateTime<Utc>) -> ValidityWindow {
		self.inner.validity_window(published_at)
	}

	fn allow_live_fetch(&self) -> bool {
		self.inner.allow_live_fetch()
	}

	fn trade_sides(&self) -> Vec<TradeSide> {
		self.inner.trade_sides()
	}

	fn default_trade_side(&self) -> TradeSide {
		self.inner.default_trade_side()
	}

	fn cache_ttl_hint(&self) -> Option<Duration> {
		self.inner.cache_ttl_hint()
	}

	fn supports_invalid_certs(&self) -> bool {
		self.inner.supports_invalid_certs()
	}

	/// Not behind the breaker: a broken archive says nothing about live rates.
	fn history_archive(&self) -> Option<&dyn HistoryArchive> {
		self.inner.history_archive()
	}

	fn route_aliases(&self) -> Vec<String> {
		self.inner.route_aliases()
	}

	fn average_currency(&self, currency: &str) -> String {
		self.inner.average_currency(currency)
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	fn breaker(threshold: u32) -> CircuitBreaker {
		CircuitBreaker::new(ResilienceConfig { failure_threshold: threshold, cooldown: Duration::from_secs(60) })
	}

	fn failure() -> ProviderError {
		ProviderError::Parse("boom".into())
	}

	#[test]
	fn opens_after_threshold_and_probes_after_cooldown() {
		let breaker = breaker(3);
		let start = Instant::now();
		for _ in 0..2 {
			assert_eq!(breaker.admit(start), None);
			assert_eq!(breaker.record(start, Some(&failure())), None);
		}
		assert_eq!(breaker.admit(start), None);
		assert_eq!(breaker.record(start, Some(&failure())), Some(true), "third failure opens");
		assert_eq!(breaker.admit(start + Duration::from_secs(10)), Some(50));

		let later = start + Duration::from_secs(61);
		assert_eq!(breaker.admit(later), None, "one probe after the cooldown");
		assert_eq!(breaker.admit(later), Some(1), "only one probe at a time");
		assert_eq!(breaker.record(later, Some(&failure())), Some(true), "failed probe reopens");
		assert!(breaker.admit(later).is_some());

		let much_later = later + Duration::from_secs(61);
		assert_eq!(breaker.admit(much_later), None);
		assert_eq!(breaker.record(much_later, None), Some(false), "successful probe closes");
		assert_eq!(breaker.admit(much_later), None);
	}

	#[test]
	fn success_or_answered_errors_reset_the_count() {
		let breaker = breaker(2);
		let now = Instant::now();
		breaker.record(now, Some(&failure()));
		breaker.record(now, Some(&ProviderError::NoChange));
		assert_eq!(breaker.record(now, Some(&failure())), None, "count restarted");
		assert_eq!(breaker.admit(now), None);
	}

	#[test]
	fn rate_limit_opens_at_once_for_retry_after() {
		let breaker = breaker(5);
		let now = Instant::now();
		assert_eq!(breaker.record(now, Some(&ProviderError::RateLimited { retry_after_s: 300 })), Some(true));
		assert_eq!(breaker.admit(now), Some(300));
	}

	#[test]
	fn zero_threshold_disables_the_breaker() {
		let breaker = breaker(0);
		let now = Instant::now();
		for _ in 0..10 {
			assert_eq!(breaker.record(now, Some(&failure())), None);
		}
		assert_eq!(breaker.admit(now), None);
	}

	#[test]
	fn config_reads_and_validates() {
		let source = crate::config::MapSource::new(&[("PROVIDER_CIRCUIT_THRESHOLD", "0"), ("PROVIDER_CIRCUIT_COOLDOWN_S", "30")]);
		let mut reader = Reader::new(&source);
		let config = ResilienceConfig::read(&mut reader);
		assert!(reader.finish().is_ok());
		assert_eq!(config, ResilienceConfig { failure_threshold: 0, cooldown: Duration::from_secs(30) });

		let source = crate::config::MapSource::new(&[("PROVIDER_CIRCUIT_THRESHOLD", "many")]);
		let mut reader = Reader::new(&source);
		ResilienceConfig::read(&mut reader);
		assert!(reader.finish().is_err());
	}

	#[tokio::test]
	async fn decorator_fails_fast_once_the_circuit_opens() {
		let scripted = crate::test_support::ScriptedProvider::new("ve_bcv", vec![
			Err(failure()),
			Err(failure()),
			Ok(Vec::new()),
		]);
		let provider =
			ResilientProvider::wrap(scripted, ResilienceConfig { failure_threshold: 2, cooldown: Duration::from_secs(60) });
		let ctx = FetchContext::new(Duration::from_secs(1), "test");
		assert!(matches!(provider.fetch(&ctx).await, Err(ProviderError::Parse(_))));
		assert!(matches!(provider.fetch(&ctx).await, Err(ProviderError::Parse(_))));
		// The scripted success is never consumed: the call is rejected first.
		assert!(matches!(provider.fetch(&ctx).await, Err(ProviderError::Unavailable { retry_after_s: 60 })));
		assert_eq!(provider.metadata().code, "ve_bcv", "metadata passes through");
	}
}
