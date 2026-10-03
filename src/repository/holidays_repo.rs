// src/repository/holidays_repo.rs
//
// Materialise the active rows of `holidays` for one country into the
// in-memory [`StaticHolidays`] map the validity engine consumes. One DB
// roundtrip per evaluation keeps the engine itself synchronous (and
// trivially testable) while still letting an admin edit the table without
// a redeploy.
//
// References:
//   * `.ai/specs/02-database.md` — holidays schema (section 6).
//   * `.ai/specs/13-domain-rules.md` — `validity_rule.holidays_calendar`
//     contract; our `country_code` argument matches that value.
//   * `migrations/20260605020000_seed_ve_holidays.sql` — what the engine
//     reads back at evaluation time for the BCV `shift_forward` rule.

use chrono::NaiveDate;
use sqlx::PgPool;

use crate::providers::validity::StaticHolidays;

/// Load every active holiday for a country into a [`StaticHolidays`]
/// snapshot keyed under `country_code` (matching the
/// `validity_rule.holidays_calendar` field).
///
/// "Active" = `is_active = true AND status = 'active'`. Soft-disabled
/// dates are excluded so admins can opt a year out without deleting the
/// row.
///
/// Empty result is a valid outcome: the returned `StaticHolidays`
/// answers `is_holiday(...) = false` for every date, which the engine
/// treats as "no holidays — never shift". This mirrors what
/// `apply_holiday_behavior` already does when the calendar string is
/// empty.
pub async fn load_static_for_country(
	pool:         &PgPool,
	country_code: &str,
) -> Result<StaticHolidays, sqlx::Error> {
	let rows: Vec<(NaiveDate,)> = sqlx::query_as(
		"SELECT h.holiday_date
		 FROM holidays h
		 JOIN countries c ON c.countries_id = h.countries_id
		 WHERE c.code = $1
		   AND c.is_active
		   AND c.status = 'active'
		   AND h.is_active
		   AND h.status = 'active'",
	)
	.bind(country_code)
	.fetch_all(pool)
	.await?;

	let dates = rows.into_iter().map(|(date,)| date);
	Ok(StaticHolidays::new().with(country_code.to_string(), dates))
}

/// A holiday as exposed by `GET /v1/{country}/holidays`.
#[derive(Debug, Clone, sqlx::FromRow, serde::Serialize)]
pub struct HolidayRow {
	#[serde(rename = "date")]
	pub holiday_date: NaiveDate,
	pub name:         String,
}

/// Active holidays of a country in `year`, chronological. `None` when the
/// country is not in the catalog (lets the handler answer 404 instead of an
/// ambiguous empty list).
pub async fn list_for_country_year(
	pool:         &PgPool,
	country_code: &str,
	year:         i32,
) -> Result<Option<Vec<HolidayRow>>, sqlx::Error> {
	let country_exists: bool = sqlx::query_scalar(
		"SELECT EXISTS (SELECT 1 FROM countries WHERE code = $1 AND is_active AND status = 'active')",
	)
	.bind(country_code)
	.fetch_one(pool)
	.await?;
	if !country_exists {
		return Ok(None);
	}

	let rows = sqlx::query_as::<_, HolidayRow>(
		"SELECT h.holiday_date, h.name
		 FROM holidays h
		 JOIN countries c ON c.countries_id = h.countries_id
		 WHERE c.code = $1
		   AND EXTRACT(YEAR FROM h.holiday_date) = $2
		   AND h.is_active
		   AND h.status = 'active'
		 ORDER BY h.holiday_date",
	)
	.bind(country_code)
	.bind(year)
	.fetch_all(pool)
	.await?;
	Ok(Some(rows))
}
