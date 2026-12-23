// src/providers/ve/dolar_promedio.rs
//
// Dólar Promedio — per currency, the mean of the rates in force of every VE
// provider flagged `affects_average` (today BCV USD + Binance P2P USDT buy,
// spec 15 §5). Served at `/v1/ve/promedio` and its alias `/v1/ve/average`.
//
// Not fetched from anywhere: `rate_service::refresh_aggregates` computes it
// in-process whenever one of its inputs persists new rates, writing
// `contributing_sources` with both input `rates_id`s. This registry entry
// only exists so the public routes (`/v1/ve/promedio/usd`) resolve; it is
// never scheduled (no `schedule_cron`) and never fetched live.

use async_trait::async_trait;

use crate::providers::{
	CurrencyCode, ProviderDescriptor, RateFetcher, FetchContext, ProviderError, ProviderKind, ProviderMetadata,
	RawRate, ScheduleHint,
};
use crate::services::rate_service::DOLAR_PROMEDIO;

pub struct DolarPromedioProvider;

impl ProviderDescriptor for DolarPromedioProvider {
	fn metadata(&self) -> ProviderMetadata {
		ProviderMetadata {
			code:          DOLAR_PROMEDIO.to_string(),
			slug:          "promedio".to_string(),
			display_name:  "Dólar Promedio".to_string(),
			name:          "Dólar Promedio (BCV + Binance P2P)".to_string(),
			description:   "Simple average of the official BCV dollar and the Binance P2P USDT buy price.".to_string(),
			country_code:  "VE".to_string(),
			kind:          ProviderKind::Aggregator,
			base_currency: "VES".to_string(),
			base_url:      None,
		}
	}

	fn supported_currencies(&self) -> Vec<CurrencyCode> {
		vec!["USD".to_string()]
	}

	fn schedule_hint(&self) -> ScheduleHint {
		// Event-driven, not scheduled; kept for trait completeness.
		ScheduleHint { cron: String::new(), timezone: "America/Caracas".to_string() }
	}

	fn allow_live_fetch(&self) -> bool {
		false
	}

	fn route_aliases(&self) -> Vec<String> {
		vec!["average".to_string()]
	}
}

#[async_trait]
impl RateFetcher for DolarPromedioProvider {
	async fn fetch(&self, _ctx: &FetchContext) -> Result<Vec<RawRate>, ProviderError> {
		Err(ProviderError::NotConfigured(
			"Dólar Promedio is computed from ve_bcv + ve_binance_p2p, not fetched".to_string(),
		))
	}
}
