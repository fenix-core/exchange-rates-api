// src/providers/calendar.rs
//
// Per-provider publication calendar (ADR 0013, `providers.calendar_policy`
// JSONB). One definition of "when does this source publish" shared by:
//
//   * the scheduler — skip ticks on non-business days (weekends, holidays,
//     specific dates) without calling the source;
//   * the write path — for sources that report the date their rate applies
//     from (BCV "Fecha Valor"), derive the real publication instant: the
//     previous business day at `publish_time`.
//
// Missing or partial policies fall back to permissive defaults (every day is
// a business day, no holidays), so a provider without a policy behaves as
// before.

use std::collections::HashSet;

use chrono::{DateTime, Datelike, NaiveDate, NaiveTime, TimeZone, Utc, Weekday};
use chrono_tz::Tz;
use serde_json::Value as JsonValue;
use tracing::warn;

use super::validity::HolidaysProvider;

/// What date the source reports for each rate.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SourceDate {
	/// The publication date/instant (BCRA, Banxico, Binance).
	#[default]
	Publication,
	/// The date the rate applies from (BCV "Fecha Valor"). The real
	/// publication instant is derived from the calendar.
	ValueDate,
}

#[derive(Debug, Clone)]
pub struct CalendarPolicy {
	pub timezone:             Tz,
	pub business_days:        Vec<Weekday>,
	pub holidays_calendar:    Option<String>,
	pub skip_holidays:        bool,
	pub skip_dates:           HashSet<NaiveDate>,
	pub extra_business_dates: HashSet<NaiveDate>,
	pub publish_time:         NaiveTime,
	pub source_date:          SourceDate,
}

/// Upper bound when walking back to the previous business day — protects
/// against a misconfigured policy with no business days at all.
const MAX_LOOKBACK_DAYS: u32 = 31;

impl CalendarPolicy {
	/// Every day is a business day, no holidays, publication dates as-is.
	pub fn permissive(timezone: Tz) -> Self {
		Self {
			timezone,
			business_days: ALL_DAYS.to_vec(),
			holidays_calendar: None,
			skip_holidays: false,
			skip_dates: HashSet::new(),
			extra_business_dates: HashSet::new(),
			publish_time: NaiveTime::MIN,
			source_date: SourceDate::Publication,
		}
	}

	/// Parse `providers.calendar_policy`. `None` / non-object → permissive
	/// policy in `default_timezone` (the provider country's zone). Invalid
	/// fields are logged and fall back to their default individually.
	pub fn from_jsonb(value: Option<&JsonValue>, default_timezone: Tz) -> Self {
		let mut policy = Self::permissive(default_timezone);
		let Some(object) = value.and_then(JsonValue::as_object) else {
			return policy;
		};

		if let Some(raw) = object.get("timezone").and_then(JsonValue::as_str) {
			match raw.parse::<Tz>() {
				Ok(timezone) => policy.timezone = timezone,
				Err(_) => warn!(timezone = raw, "Invalid calendar_policy.timezone — using the country's."),
			}
		}
		if let Some(days) = object.get("business_days").and_then(JsonValue::as_array) {
			let parsed: Vec<Weekday> = days.iter().filter_map(|day| day.as_str()?.parse::<Weekday>().ok()).collect();
			if parsed.is_empty() {
				warn!("calendar_policy.business_days is empty or invalid — treating every day as business day.");
			} else {
				policy.business_days = parsed;
			}
		}
		policy.holidays_calendar = object
			.get("holidays_calendar")
			.and_then(JsonValue::as_str)
			.filter(|calendar| !calendar.is_empty())
			.map(str::to_string);
		policy.skip_holidays = object.get("skip_holidays").and_then(JsonValue::as_bool).unwrap_or(false);
		policy.skip_dates = parse_dates(object.get("skip_dates"));
		policy.extra_business_dates = parse_dates(object.get("extra_business_dates"));
		if let Some(raw) = object.get("publish_time").and_then(JsonValue::as_str) {
			match NaiveTime::parse_from_str(raw, "%H:%M") {
				Ok(time) => policy.publish_time = time,
				Err(_) => warn!(publish_time = raw, "Invalid calendar_policy.publish_time — using 00:00."),
			}
		}
		policy.source_date = match object.get("source_date").and_then(JsonValue::as_str) {
			Some("value_date") => SourceDate::ValueDate,
			Some("publication") | None => SourceDate::Publication,
			Some(other) => {
				warn!(source_date = other, "Unknown calendar_policy.source_date — using publication.");
				SourceDate::Publication
			}
		};
		policy
	}

	/// Whether the source publishes on `date` (local). Precedence:
	/// `extra_business_dates` > `skip_dates` > weekday > holidays.
	pub fn is_business_day<H: HolidaysProvider>(&self, date: NaiveDate, holidays: &H) -> bool {
		if self.extra_business_dates.contains(&date) {
			return true;
		}
		if self.skip_dates.contains(&date) || !self.business_days.contains(&date.weekday()) {
			return false;
		}
		match (&self.holidays_calendar, self.skip_holidays) {
			(Some(calendar), true) => !holidays.is_holiday(calendar, date),
			_ => true,
		}
	}

	/// Local date of `instant` in this calendar's timezone.
	pub fn local_date(&self, instant: DateTime<Utc>) -> NaiveDate {
		instant.with_timezone(&self.timezone).date_naive()
	}

	/// Latest business day strictly before `date`, or `None` when none is
	/// found within [`MAX_LOOKBACK_DAYS`].
	pub fn previous_business_day<H: HolidaysProvider>(&self, date: NaiveDate, holidays: &H) -> Option<NaiveDate> {
		(1..=MAX_LOOKBACK_DAYS)
			.filter_map(|days| date.checked_sub_days(chrono::Days::new(u64::from(days))))
			.find(|candidate| self.is_business_day(*candidate, holidays))
	}

	/// Real publication instant of a rate whose value date is `value_date`:
	/// the previous business day at `publish_time`, local. `None` when no
	/// business day is found.
	pub fn publication_for_value_date<H: HolidaysProvider>(
		&self,
		value_date: NaiveDate,
		holidays: &H,
	) -> Option<DateTime<Utc>> {
		let day = self.previous_business_day(value_date, holidays)?;
		self.timezone
			.from_local_datetime(&day.and_time(self.publish_time))
			.earliest()
			.map(|local| local.with_timezone(&Utc))
	}

	/// Legacy `/v1` `timestamp` for a value-date source: local midnight of
	/// the value date (what the API returned before ADR 0013 and what
	/// consumers such as the optibienestar-360 ERP parse).
	pub fn value_date_midnight(&self, value_date: NaiveDate) -> Option<DateTime<Utc>> {
		self.timezone
			.from_local_datetime(&value_date.and_time(NaiveTime::MIN))
			.earliest()
			.map(|local| local.with_timezone(&Utc))
	}
}

const ALL_DAYS: [Weekday; 7] =
	[Weekday::Mon, Weekday::Tue, Weekday::Wed, Weekday::Thu, Weekday::Fri, Weekday::Sat, Weekday::Sun];

fn parse_dates(value: Option<&JsonValue>) -> HashSet<NaiveDate> {
	value
		.and_then(JsonValue::as_array)
		.map(|dates| {
			dates
				.iter()
				.filter_map(|date| {
					let raw = date.as_str()?;
					NaiveDate::parse_from_str(raw, "%Y-%m-%d")
						.map_err(|_| warn!(date = raw, "Invalid date in calendar_policy — ignored."))
						.ok()
				})
				.collect()
		})
		.unwrap_or_default()
}

#[cfg(test)]
mod tests {
	use serde_json::json;

	use super::*;
	use crate::providers::validity::StaticHolidays;

	fn date(value: &str) -> NaiveDate {
		NaiveDate::parse_from_str(value, "%Y-%m-%d").unwrap()
	}

	fn caracas() -> Tz {
		"America/Caracas".parse().unwrap()
	}

	fn bcv() -> CalendarPolicy {
		CalendarPolicy::from_jsonb(
			Some(&json!({
				"timezone": "America/Caracas",
				"business_days": ["MON", "TUE", "WED", "THU", "FRI"],
				"holidays_calendar": "VE",
				"skip_holidays": true,
				"skip_dates": ["2026-12-31"],
				"extra_business_dates": ["2026-10-17"],
				"publish_time": "16:00",
				"source_date": "value_date"
			})),
			Tz::UTC,
		)
	}

	fn ve_holidays() -> StaticHolidays {
		// 12/10 Resistencia Indígena (Monday in 2026).
		StaticHolidays::new().with("VE", [date("2026-10-12")])
	}

	#[test]
	fn missing_policy_is_permissive() {
		let policy = CalendarPolicy::from_jsonb(None, caracas());
		assert_eq!(policy.timezone, caracas());
		assert!(policy.is_business_day(date("2026-10-04"), &ve_holidays()), "Sunday allowed");
		assert_eq!(policy.source_date, SourceDate::Publication);
	}

	#[test]
	fn weekends_holidays_and_specific_dates_are_skipped() {
		let policy = bcv();
		let holidays = ve_holidays();
		assert!(policy.is_business_day(date("2026-10-02"), &holidays), "Friday");
		assert!(!policy.is_business_day(date("2026-10-03"), &holidays), "Saturday");
		assert!(!policy.is_business_day(date("2026-10-12"), &holidays), "holiday");
		assert!(!policy.is_business_day(date("2026-12-31"), &holidays), "skip_dates");
		assert!(policy.is_business_day(date("2026-10-17"), &holidays), "extra_business_dates wins over weekend");
	}

	#[test]
	fn holidays_only_count_when_skip_holidays_is_on() {
		let mut policy = bcv();
		policy.skip_holidays = false;
		assert!(policy.is_business_day(date("2026-10-12"), &ve_holidays()));
	}

	#[test]
	fn publication_is_previous_business_day_at_publish_time() {
		let policy = bcv();
		let holidays = ve_holidays();
		// Value date Monday 05/10 → published Friday 02/10 16:00 Caracas.
		assert_eq!(
			policy.publication_for_value_date(date("2026-10-05"), &holidays).unwrap().to_rfc3339(),
			"2026-10-02T20:00:00+00:00"
		);
		// Value date Wednesday 07/10 → Tuesday 06/10 16:00.
		assert_eq!(
			policy.publication_for_value_date(date("2026-10-07"), &holidays).unwrap().to_rfc3339(),
			"2026-10-06T20:00:00+00:00"
		);
		// Value date Tuesday 13/10 after the Monday 12/10 holiday → Friday 09/10.
		assert_eq!(
			policy.publication_for_value_date(date("2026-10-13"), &holidays).unwrap().to_rfc3339(),
			"2026-10-09T20:00:00+00:00"
		);
	}

	#[test]
	fn value_date_midnight_keeps_the_legacy_timestamp() {
		assert_eq!(bcv().value_date_midnight(date("2026-10-05")).unwrap().to_rfc3339(), "2026-10-05T04:00:00+00:00");
	}

	#[test]
	fn invalid_fields_fall_back_individually() {
		let policy = CalendarPolicy::from_jsonb(
			Some(&json!({"timezone": "Mars/Base", "business_days": [], "publish_time": "4pm", "source_date": "x"})),
			caracas(),
		);
		assert_eq!(policy.timezone, caracas());
		assert_eq!(policy.business_days.len(), 7);
		assert_eq!(policy.publish_time, NaiveTime::MIN);
		assert_eq!(policy.source_date, SourceDate::Publication);
	}

	#[test]
	fn no_business_day_at_all_is_bounded() {
		let policy = CalendarPolicy::from_jsonb(Some(&json!({"skip_dates": []})), caracas());
		let mut closed = policy.clone();
		closed.business_days = vec![];
		assert!(closed.previous_business_day(date("2026-10-05"), &StaticHolidays::new()).is_none());
	}
}
