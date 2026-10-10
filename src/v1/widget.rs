// src/v1/widget.rs
//
// `GET /v1/public/widget/{country}/{provider}` — compact, CDN-friendly view
// of a provider's rates in force, for embeds on third-party sites (spec 04,
// Fase 2). Same read path as `/v1/{country}/{provider}` (cache → DB → live),
// smaller payload, longer cache:
//
//   Cache-Control: public, max-age=300, stale-while-revalidate=600
//
// with `max-age` cut at the next validity switch (ADR 0013) and `ETag` /
// `304` like every public endpoint.
//
// Query:
//   * `currencies=usd,eur` — subset to show (default: all; unknown → 400).
//   * `trade_side=buy|sell` — order-book providers, as on the rates route.
//   * `format=json|html`   — `html` is a self-contained card meant for
//                            `<iframe src="…/v1/public/widget/ve/bcv?format=html">`.
//   * `theme=auto|light|dark`, `lang=es|en` — HTML only.

use std::collections::HashMap;
use std::time::Duration;

use axum::extract::{Path, Query, State};
use axum::http::HeaderMap;
use axum::response::Response;
use chrono::Utc;
use rust_decimal::Decimal;
use serde::Serialize;

use crate::app_state::AppState;
use crate::error::AppError;
use crate::models::RateResponse;
use crate::services::rate_service::RateSelection;
use crate::v1::conditional::{bytes_with_etag, max_age_until_boundary};
use crate::v1::rates::{load_rates, resolve_provider};

/// Spec 04 "Caching HTTP": widget responses live longer than raw rates.
const WIDGET_MAX_AGE: Duration = Duration::from_secs(300);
const WIDGET_STALE_WHILE_REVALIDATE: Duration = Duration::from_secs(600);
/// Decimals shown on the HTML card (the JSON keeps full precision).
const DISPLAY_DECIMALS: u32 = 4;

#[derive(Debug, Serialize)]
struct WidgetRate {
	currency:       String,
	#[serde(with = "rust_decimal::serde::str_option")]
	rate:           Option<Decimal>,
	#[serde(with = "rust_decimal::serde::str_option")]
	change_percent: Option<Decimal>,
	direction:      &'static str,
	#[serde(skip_serializing_if = "Option::is_none")]
	trade_side:     Option<String>,
	#[serde(skip_serializing_if = "Option::is_none")]
	published_at:   Option<String>,
	#[serde(skip_serializing_if = "Option::is_none")]
	valid_from:     Option<String>,
	#[serde(skip_serializing_if = "Option::is_none")]
	next_valid_from: Option<String>,
}

#[derive(Debug, Serialize)]
struct WidgetResponse {
	source:        String,
	name:          String,
	country:       String,
	base_currency: String,
	source_url:    String,
	rates:         Vec<WidgetRate>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Format {
	Json,
	Html,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Theme {
	Auto,
	Light,
	Dark,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Lang {
	Es,
	En,
}

pub async fn get_widget_handler(
	State(state): State<AppState>,
	Path((country, provider)): Path<(String, String)>,
	Query(params): Query<HashMap<String, String>>,
	headers: HeaderMap,
) -> Result<Response, AppError> {
	let format = parse_choice(&params, "format", Format::Json, &[("json", Format::Json), ("html", Format::Html)])?;
	let theme = parse_choice(&params, "theme", Theme::Auto, &[
		("auto", Theme::Auto),
		("light", Theme::Light),
		("dark", Theme::Dark),
	])?;
	let lang = parse_choice(&params, "lang", Lang::Es, &[("es", Lang::Es), ("en", Lang::En)])?;

	let resolved = resolve_provider(&state, &country, &provider).await?;
	let side = resolved.side_from_params(&params)?;
	let wanted = requested_currencies(&params, &resolved.currencies)?;

	let mut list = load_rates(&state, &resolved, side, RateSelection::Current).await?;
	let rates = wanted
		.iter()
		.filter_map(|currency| list.rates.remove(currency).map(|rate| widget_rate(currency, rate)))
		.collect();
	let widget = WidgetResponse {
		source: resolved.code,
		name: resolved.display_name,
		country: country.to_uppercase(),
		base_currency: resolved.base_currency,
		source_url: resolved.base_url,
		rates,
	};

	let value = serde_json::to_value(&widget).map_err(|error| AppError::Internal(format!("encode widget: {error}")))?;
	let max_age = max_age_until_boundary(&value, Utc::now(), WIDGET_MAX_AGE);
	let cache_control = format!(
		"public, max-age={}, stale-while-revalidate={}",
		max_age.as_secs(),
		WIDGET_STALE_WHILE_REVALIDATE.as_secs()
	);
	let (bytes, content_type) = match format {
		Format::Json => (
			serde_json::to_vec(&value).map_err(|error| AppError::Internal(format!("encode widget: {error}")))?,
			"application/json",
		),
		Format::Html => (render_html(&widget, theme, lang).into_bytes(), "text/html; charset=utf-8"),
	};
	Ok(bytes_with_etag(&headers, bytes, content_type, &cache_control))
}

fn parse_choice<T: Copy>(
	params:  &HashMap<String, String>,
	key:     &str,
	default: T,
	options: &[(&str, T)],
) -> Result<T, AppError> {
	let Some(raw) = params.get(key).map(|value| value.trim().to_ascii_lowercase()).filter(|value| !value.is_empty()) else {
		return Ok(default);
	};
	options.iter().find(|(name, _)| *name == raw).map(|(_, value)| *value).ok_or_else(|| {
		let allowed: Vec<&str> = options.iter().map(|(name, _)| *name).collect();
		AppError::bad_request("invalid-query", format!("invalid `{key}` `{raw}`; allowed: {allowed:?}"))
	})
}

/// `?currencies=usd,eur` → uppercase codes in the requested order; all the
/// provider's currencies when absent. Unknown codes → 400.
fn requested_currencies(params: &HashMap<String, String>, supported: &[String]) -> Result<Vec<String>, AppError> {
	let Some(raw) = params.get("currencies").map(|value| value.trim()).filter(|value| !value.is_empty()) else {
		return Ok(supported.to_vec());
	};
	let mut wanted: Vec<String> = Vec::new();
	for currency in raw.split(',').map(|code| code.trim().to_uppercase()).filter(|code| !code.is_empty()) {
		if !supported.contains(&currency) {
			return Err(AppError::bad_request(
				"invalid-query",
				format!("currency `{currency}` not supported; supported: {supported:?}"),
			));
		}
		if !wanted.contains(&currency) {
			wanted.push(currency);
		}
	}
	Ok(wanted)
}

fn widget_rate(currency: &str, rate: RateResponse) -> WidgetRate {
	WidgetRate {
		currency:        currency.to_string(),
		rate:            rate.rate,
		change_percent:  rate.percent_difference,
		direction:       direction(rate.status.as_deref()),
		trade_side:      rate.trade_side,
		published_at:    rate.published_at,
		valid_from:      rate.valid_from,
		next_valid_from: rate.next_valid_from,
	}
}

/// `RateResponse.status` (`<` `=` `>` `?`) → spec 04 `direction`.
fn direction(status: Option<&str>) -> &'static str {
	match status {
		Some(">") => "up",
		Some("<") => "down",
		Some("=") => "same",
		_ => "unknown",
	}
}

fn render_html(widget: &WidgetResponse, theme: Theme, lang: Lang) -> String {
	let (title_label, source_label, empty_label, valid_label) = match lang {
		Lang::Es => ("Tasas de cambio", "Fuente", "Sin tasas disponibles", "Vigente desde"),
		Lang::En => ("Exchange rates", "Source", "No rates available", "Valid from"),
	};
	let (color_scheme, theme_attribute) = match theme {
		Theme::Auto => ("light dark", ""),
		Theme::Light => ("light", " data-theme=\"light\""),
		Theme::Dark => ("dark", " data-theme=\"dark\""),
	};

	let mut rows = String::new();
	for rate in &widget.rates {
		let value = rate.rate.map(|value| value.round_dp(DISPLAY_DECIMALS).to_string()).unwrap_or_else(|| "—".to_string());
		let (arrow, class) = match rate.direction {
			"up" => ("▲", "up"),
			"down" => ("▼", "down"),
			"same" => ("=", "same"),
			_ => ("", "same"),
		};
		let change = rate
			.change_percent
			.map(|percent| format!("{arrow} {}%", percent.round_dp(2)))
			.unwrap_or_default();
		let side = rate.trade_side.as_deref().map(|side| format!(" <small>{}</small>", escape(side))).unwrap_or_default();
		let valid = rate
			.valid_from
			.as_deref()
			.map(|valid_from| format!("<div class=\"valid\">{valid_label}: <time>{}</time></div>", escape(valid_from)))
			.unwrap_or_default();
		rows.push_str(&format!(
			"<li><div class=\"pair\">{currency}/{base}{side}</div><div class=\"rate\">{value}</div><div class=\"change {class}\">{change}</div>{valid}</li>",
			currency = escape(&rate.currency),
			base = escape(&widget.base_currency),
			value = escape(&value),
			change = escape(&change),
		));
	}
	if rows.is_empty() {
		rows = format!("<li class=\"empty\">{empty_label}</li>");
	}

	let source = if widget.source_url.is_empty() {
		escape(&widget.name)
	} else {
		format!(
			"<a href=\"{url}\" target=\"_blank\" rel=\"noopener noreferrer\">{name}</a>",
			url = escape(&widget.source_url),
			name = escape(&widget.name)
		)
	};

	format!(
		"<!doctype html><html{theme_attribute} lang=\"{lang}\"><head><meta charset=\"utf-8\">\
<meta name=\"viewport\" content=\"width=device-width,initial-scale=1\">\
<title>{title} — {name}</title><style>\
:root{{color-scheme:{color_scheme};--fg:#111;--muted:#666;--bg:#fff;--line:#e5e5e5;--up:#0a7d32;--down:#b3261e}}\
@media (prefers-color-scheme:dark){{:root:not([data-theme=light]){{--fg:#eee;--muted:#aaa;--bg:#161616;--line:#333;--up:#4cc27a;--down:#ff8a80}}}}\
:root[data-theme=dark]{{--fg:#eee;--muted:#aaa;--bg:#161616;--line:#333;--up:#4cc27a;--down:#ff8a80}}\
body{{margin:0;font:14px/1.4 system-ui,sans-serif;color:var(--fg);background:var(--bg)}}\
main{{padding:12px 16px}}h1{{font-size:14px;margin:0 0 8px;color:var(--muted);font-weight:600}}\
ul{{list-style:none;margin:0;padding:0}}li{{display:grid;grid-template-columns:1fr auto;gap:2px 12px;padding:8px 0;border-bottom:1px solid var(--line)}}\
.pair{{font-weight:600}}.rate{{font-variant-numeric:tabular-nums;font-weight:700;text-align:right}}\
.change{{grid-column:2;text-align:right;font-size:12px}}.up{{color:var(--up)}}.down{{color:var(--down)}}.same{{color:var(--muted)}}\
.valid{{grid-column:1;grid-row:2;font-size:12px;color:var(--muted)}}footer{{margin-top:8px;font-size:12px;color:var(--muted)}}\
a{{color:inherit}}</style></head><body><main><h1>{title} · {country}</h1><ul>{rows}</ul>\
<footer>{source_label}: {source}</footer></main></body></html>",
		lang = match lang {
			Lang::Es => "es",
			Lang::En => "en",
		},
		title = title_label,
		name = escape(&widget.name),
		country = escape(&widget.country),
	)
}

/// Minimal HTML escaping for text and attribute values.
fn escape(text: &str) -> String {
	let mut escaped = String::with_capacity(text.len());
	for character in text.chars() {
		match character {
			'&' => escaped.push_str("&amp;"),
			'<' => escaped.push_str("&lt;"),
			'>' => escaped.push_str("&gt;"),
			'"' => escaped.push_str("&quot;"),
			'\'' => escaped.push_str("&#39;"),
			other => escaped.push(other),
		}
	}
	escaped
}



#[cfg(test)]
mod tests {
	use std::str::FromStr;

	use super::*;

	fn widget() -> WidgetResponse {
		WidgetResponse {
			source:        "ve_bcv".to_string(),
			name:          "BCV <script>".to_string(),
			country:       "VE".to_string(),
			base_currency: "VES".to_string(),
			source_url:    "https://www.bcv.org.ve/".to_string(),
			rates:         vec![WidgetRate {
				currency:        "USD".to_string(),
				rate:            Some(Decimal::from_str("871.368912").unwrap()),
				change_percent:  Some(Decimal::from_str("0.4567").unwrap()),
				direction:       "up",
				trade_side:      None,
				published_at:    None,
				valid_from:      Some("2026-10-05T12:00:00+00:00".to_string()),
				next_valid_from: None,
			}],
		}
	}

	#[test]
	fn currencies_filter_keeps_order_and_rejects_unknown() {
		let supported = vec!["EUR".to_string(), "USD".to_string()];
		let mut params = HashMap::new();
		assert_eq!(requested_currencies(&params, &supported).unwrap(), supported);
		params.insert("currencies".to_string(), "usd, eur,usd".to_string());
		assert_eq!(requested_currencies(&params, &supported).unwrap(), ["USD", "EUR"]);
		params.insert("currencies".to_string(), "usd,jpy".to_string());
		assert!(requested_currencies(&params, &supported).is_err());
	}

	#[test]
	fn html_card_rounds_escapes_and_honours_theme() {
		let html = render_html(&widget(), Theme::Dark, Lang::En);
		assert!(html.starts_with("<!doctype html><html data-theme=\"dark\" lang=\"en\">"), "{html}");
		assert!(html.contains("<div class=\"rate\">871.3689</div>"));
		assert!(html.contains("▲ 0.46%"));
		assert!(html.contains("BCV &lt;script&gt;") && !html.contains("<script>"));
		assert!(html.contains("Valid from"));
	}

	#[test]
	fn invalid_choice_is_a_bad_request() {
		let params = HashMap::from([("format".to_string(), "xml".to_string())]);
		assert!(parse_choice(&params, "format", Format::Json, &[("json", Format::Json)]).is_err());
		assert_eq!(direction(Some("<")), "down");
		assert_eq!(direction(None), "unknown");
	}
}
