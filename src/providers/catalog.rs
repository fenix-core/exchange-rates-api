// src/providers/catalog.rs
//
// Every provider this binary implements, keyed by code, and the factory that
// turns `ProvidersConfig` into the `ProviderRegistry`. Adding a source =
// one entry in `KNOWN_PROVIDERS` + one arm in `build`.
//
// `PROVIDERS_ENABLED` picks a subset (comma-separated codes); unset, empty or
// `all` = every provider whose requirements are met. A provider that needs a
// credential (Banxico) is skipped when it is implicit and the credential is
// missing, and is a startup error when it was named explicitly.

use std::sync::Arc;

use tracing::info;

use super::{ar, co, mx, ve, ExchangeProvider, ProviderRegistry, ProvidersConfig};
use crate::services::rate_service::DOLAR_PROMEDIO;

/// Codes of every provider implemented in this binary, in registry order.
pub const KNOWN_PROVIDERS: &[&str] = &[
	ve::bcv::CODE,
	ve::binance_p2p::CODE,
	DOLAR_PROMEDIO,
	ar::bcra::CODE,
	co::banrep::CODE,
	mx::banxico::CODE,
];

/// Why an enabled provider could not be built.
#[derive(Debug, PartialEq, Eq)]
pub enum Unavailable {
	/// A required setting is missing (named in the message).
	MissingSetting(&'static str),
}

/// Build one provider by code. `None` for an unknown code.
fn build(code: &str, config: &ProvidersConfig) -> Option<Result<Arc<dyn ExchangeProvider>, Unavailable>> {
	let provider: Result<Arc<dyn ExchangeProvider>, Unavailable> = match code {
		ve::bcv::CODE => Ok(Arc::new(ve::bcv::BcvProvider::new())),
		ve::binance_p2p::CODE => {
			Ok(Arc::new(ve::binance_p2p::BinanceP2pProvider::with_trans_amount(config.binance_trans_amount.clone())))
		}
		DOLAR_PROMEDIO => Ok(Arc::new(ve::dolar_promedio::DolarPromedioProvider)),
		ar::bcra::CODE => Ok(Arc::new(ar::bcra::BcraProvider::new())),
		co::banrep::CODE => Ok(Arc::new(co::banrep::BanrepProvider::new())),
		mx::banxico::CODE => match config.banxico_token.as_deref() {
			Some(token) => Ok(Arc::new(mx::banxico::BanxicoProvider::new(token))),
			None => Err(Unavailable::MissingSetting("BANXICO_TOKEN")),
		},
		_ => return None,
	};
	Some(provider)
}

/// Requirements of an explicitly enabled provider that are not met, as
/// `(code, missing setting)`. Checked at config load so a named provider
/// never silently disappears.
pub fn unmet_requirements(config: &ProvidersConfig) -> Vec<(String, &'static str)> {
	let Some(enabled) = config.enabled.as_ref() else {
		return Vec::new();
	};
	enabled
		.iter()
		.filter_map(|code| match build(code, config) {
			Some(Err(Unavailable::MissingSetting(setting))) => Some((code.clone(), setting)),
			_ => None,
		})
		.collect()
}

/// Registry of the enabled providers. Implicitly enabled providers whose
/// requirements are missing are skipped with a log line.
pub fn build_registry(config: &ProvidersConfig) -> ProviderRegistry {
	let codes: Vec<&str> = match config.enabled.as_ref() {
		Some(enabled) => enabled.iter().map(String::as_str).collect(),
		None => KNOWN_PROVIDERS.to_vec(),
	};
	let mut providers: Vec<Arc<dyn ExchangeProvider>> = Vec::new();
	for code in codes {
		match build(code, config) {
			Some(Ok(provider)) => providers.push(provider),
			Some(Err(Unavailable::MissingSetting(setting))) => {
				info!(provider = code, "`{setting}` not set — provider disabled.");
			}
			// Rejected at config load; unreachable in a validated config.
			None => info!(provider = code, "Unknown provider code ignored."),
		}
	}
	let registry = ProviderRegistry::from_providers(providers);
	info!("Provider registry initialized with {} provider(s): {:?}", registry.len(), registry.list_codes());
	registry
}

#[cfg(test)]
mod tests {
	use super::*;

	fn config(enabled: Option<&[&str]>, banxico_token: Option<&str>) -> ProvidersConfig {
		ProvidersConfig {
			enabled:              enabled.map(|codes| codes.iter().map(|code| code.to_string()).collect()),
			banxico_token:        banxico_token.map(str::to_string),
			binance_trans_amount: ve::binance_p2p::DEFAULT_TRANS_AMOUNT.to_string(),
		}
	}

	#[test]
	fn every_known_code_builds_and_matches_its_metadata() {
		let config = config(None, Some("token"));
		for code in KNOWN_PROVIDERS {
			let provider = build(code, &config).expect("known").expect("buildable");
			assert_eq!(provider.metadata().code, *code);
		}
		assert!(build("xx_nope", &config).is_none());
	}

	#[test]
	fn implicit_selection_skips_providers_missing_settings() {
		let registry = build_registry(&config(None, None));
		assert_eq!(registry.len(), KNOWN_PROVIDERS.len() - 1);
		assert!(!registry.contains(mx::banxico::CODE));
		assert!(unmet_requirements(&config(None, None)).is_empty());
	}

	#[test]
	fn explicit_selection_builds_only_the_named_providers() {
		let registry = build_registry(&config(Some(&[ve::bcv::CODE, ar::bcra::CODE]), None));
		assert_eq!(registry.list_codes(), vec![ar::bcra::CODE.to_string(), ve::bcv::CODE.to_string()]);
	}

	#[test]
	fn explicitly_enabled_provider_without_its_setting_is_reported() {
		let unmet = unmet_requirements(&config(Some(&[mx::banxico::CODE]), None));
		assert_eq!(unmet, vec![(mx::banxico::CODE.to_string(), "BANXICO_TOKEN")]);
	}

	fn read(pairs: &[(&str, &str)]) -> (ProvidersConfig, Vec<String>) {
		let source = crate::config::MapSource::new(pairs);
		let mut reader = crate::config::Reader::new(&source);
		let config = ProvidersConfig::read(&mut reader);
		let errors = match reader.finish() {
			Ok(_) => Vec::new(),
			Err(errors) => errors.to_string().lines().skip(1).map(str::to_string).collect(),
		};
		(config, errors)
	}

	#[test]
	fn providers_enabled_parsing() {
		assert_eq!(read(&[]).0.enabled, None);
		assert_eq!(read(&[("PROVIDERS_ENABLED", " ALL ")]).0.enabled, None);
		let (config, errors) = read(&[("PROVIDERS_ENABLED", "VE_BCV, ar_bcra,ve_bcv,")]);
		assert!(errors.is_empty(), "{errors:?}");
		assert_eq!(config.enabled, Some(vec!["ve_bcv".to_string(), "ar_bcra".to_string()]));

		let (_, errors) = read(&[("PROVIDERS_ENABLED", "ve_bcv,ve_bvc,mx_banxico")]);
		assert_eq!(errors.len(), 2, "{errors:?}");
		assert!(errors[0].contains("unknown provider `ve_bvc`"), "{errors:?}");
		assert!(errors[1].contains("`mx_banxico` is enabled but `BANXICO_TOKEN` is not set"), "{errors:?}");

		assert!(read(&[("PROVIDERS_ENABLED", "mx_banxico"), ("BANXICO_TOKEN", "token")]).1.is_empty());
	}
}
