// src/repository/holidays_repo.rs
//
// Materialise the `holidays` rows of one country (dated + recurring) into
// the in-memory [`HolidayCalendar`] the validity engine consumes. One DB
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

use crate::providers::holidays::{HolidayCalendar, HolidayEntry, HolidayRecurrence};

#[derive(sqlx::FromRow)]
struct HolidayRecord {
	holiday_date:       NaiveDate,
	name:               String,
	recurrence_type:    String,
	easter_offset_days: Option<i16>,
	recurrence_until:   Option<NaiveDate>,
	active:             bool,
}

impl HolidayRecord {
	fn into_entry(self) -> HolidayEntry {
		let recurrence = match (self.recurrence_type.as_str(), self.easter_offset_days) {
			("yearly_fixed", _) => HolidayRecurrence::YearlyFixed,
			("easter_offset", Some(offset)) => HolidayRecurrence::EasterOffset(offset),
			_ => HolidayRecurrence::None,
		};
		HolidayEntry {
			date: self.holiday_date,
			name: self.name,
			recurrence,
			until: self.recurrence_until,
			active: self.active,
		}
	}
}

/// Load the holiday calendar of a country — dated rows plus the recurring
/// rules (`src/providers/holidays.rs`) — keyed under `country_code`
/// (matching the `validity_rule.holidays_calendar` field).
///
/// Inactive dated rows (`is_active = false` or `status <> 'active'`) are
/// loaded too: they cancel the recurring occurrence on their date, so
/// admins can opt one year out without deleting the rule.
///
/// Empty result is a valid outcome: the calendar answers
/// `is_holiday(...) = false` for every date, which the engine treats as
/// "no holidays — never shift".
pub async fn load_calendar_for_country(
	pool:         &PgPool,
	country_code: &str,
) -> Result<HolidayCalendar, sqlx::Error> {
	let records: Vec<HolidayRecord> = sqlx::query_as(
		"SELECT h.holiday_date,
		        h.name,
		        h.recurrence_type::TEXT AS recurrence_type,
		        h.easter_offset_days,
		        h.recurrence_until,
		        (h.is_active AND h.status = 'active') AS active
		 FROM holidays h
		 JOIN countries c ON c.countries_id = h.countries_id
		 WHERE c.code = $1
		   AND c.is_active
		   AND c.status = 'active'",
	)
	.bind(country_code)
	.fetch_all(pool)
	.await?;

	Ok(HolidayCalendar::from_entries(country_code, records.into_iter().map(HolidayRecord::into_entry)))
}

/// A holiday as exposed by `GET /v1/{country}/holidays`.
#[derive(Debug, Clone, serde::Serialize)]
pub struct HolidayRow {
	#[serde(rename = "date")]
	pub holiday_date: NaiveDate,
	pub name:         String,
}

/// Holidays of a country in `year` — recurring rules expanded —
/// chronological. `None` when the country is not in the catalog (lets the
/// handler answer 404 instead of an ambiguous empty list).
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

	let calendar = load_calendar_for_country(pool, country_code).await?;
	let rows = calendar
		.occurrences(year)
		.into_iter()
		.map(|(holiday_date, name)| HolidayRow { holiday_date, name })
		.collect();
	Ok(Some(rows))
}
