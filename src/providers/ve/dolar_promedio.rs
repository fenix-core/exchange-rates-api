// src/providers/ve/dolar_promedio.rs
//
// Dólar Promedio — (BCV USD + Binance P2P USDT buy) / 2 (spec 15 §5).
//
// Not fetched from anywhere: `rate_service::refresh_aggregates` computes it
// in-process whenever one of its inputs persists new rates, writing
// `contributing_sources` with both input `rates_id`s. This registry entry
// only exists so the public routes (`/v1/ve/promedio/usd`) resolve; it is
// never scheduled (no `schedule_cron`) and never fetched live.

use async_trait::async_trait;

use crate::providers::{
	BulkSource, CurrencyCode, ExchangeProvider, FetchContext, ProviderError, ProviderKind, ProviderMetadata,
	RawRate, ScheduleHint,
};
use crate::services::rate_service::DOLAR_PROMEDIO;

pub struct DolarPromedioProvider;

#[async_trait]
impl ExchangeProvider for DolarPromedioProvider {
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

	async fn fetch(&self, _ctx: &FetchContext) -> Result<Vec<RawRate>, ProviderError> {
		Err(ProviderError::NotConfigured(
			"Dólar Promedio is computed from ve_bcv + ve_binance_p2p, not fetched".to_string(),
		))
	}

	fn parse_bulk(&self, _source: BulkSource) -> Result<Vec<RawRate>, ProviderError> {
		Err(ProviderError::InvalidBulkFormat("aggregates are derived, not imported".to_string()))
	}

	fn allow_live_fetch(&self) -> bool {
		false
	}
}
