// src/v1/holidays.rs
//
// `GET /v1/{country}/holidays?year=YYYY` — the national holiday calendar
// the API itself uses for publication calendars (ADR 0013), so consumers do
// not have to maintain their own copy. `year` defaults to the current year;
// unknown country → 404; a known country with no rows for that year → 200
// with an empty list.

use std::collections::HashMap;
use std::time::Duration;

use axum::extract::{Path, Query, State};
use axum::http::HeaderMap;
use axum::response::Response;
use chrono::{Datelike, Utc};
use serde::Serialize;

use crate::app_state::AppState;
use crate::error::AppError;
use crate::repository::holidays_repo::{self, HolidayRow};
use crate::v1::conditional::json_with_etag;

const MAX_AGE: Duration = Duration::from_secs(3600);

#[derive(Debug, Serialize)]
struct HolidaysMeta {
	country: String,
	year:    i32,
	total:   usize,
}

#[derive(Debug, Serialize)]
struct HolidaysResponse {
	data: Vec<HolidayRow>,
	meta: HolidaysMeta,
}

pub async fn list_holidays_handler(
	State(state): State<AppState>,
	Path(country): Path<String>,
	Query(params): Query<HashMap<String, String>>,
	headers: HeaderMap,
) -> Result<Response, AppError> {
	let pool = state
		.pool
		.as_ref()
		.ok_or_else(|| AppError::Upstream("holidays require persistence, which is not configured".to_string()))?;

	let year = match params.get("year").map(|value| value.trim()).filter(|value| !value.is_empty()) {
		Some(raw) => raw
			.parse::<i32>()
			.ok()
			.filter(|year| (1900..=2200).contains(year))
			.ok_or_else(|| AppError::bad_request("invalid-query", format!("invalid `year` `{raw}`")))?,
		None => Utc::now().year(),
	};

	let country = country.to_uppercase();
	let data = holidays_repo::list_for_country_year(pool, &country, year)
		.await?
		.ok_or_else(|| AppError::NotFound(format!("country `{country}` not found")))?;

	let response = HolidaysResponse { meta: HolidaysMeta { country, year, total: data.len() }, data };
	json_with_etag(&headers, &response, MAX_AGE)
}
