// src/providers/validity.rs
//
// Declarative validity-rule engine per spec 13-domain-rules. Interprets the
// `providers.validity_rule` JSONB column and computes the
// [`ValidityWindow`] (UTC `valid_from` / `valid_until`) for each freshly
// published rate.
//
// The engine supports all five `type` discriminators documented in the spec:
//   * `immediate`              — rate valid from `published_at` onwards.
//                                Argentina BCRA.
//   * `next_business_day`      — publishes today, valid the next business
//                                day. Costa Rica BCR.
//   * `publish_for_window`     — multiple weekly windows with explicit
//                                `publish_at`/`valid_from`/`valid_until`
//                                triples. Venezuela BCV.
//   * `fixed_period`           — rate valid for N days. Bolivia BCB.
//   * `value_date`             — the source states the date the rate
//                                applies from (its "fecha valor");
//                                `published_at` carries that date and the
//                                rate is valid from `valid_from_at` local
//                                time that day. Venezuela BCV.
//   * `intraday`               — multiple publications per business day
//                                with `rolloff` semantics. Dólar Today /
//                                Dólar Paralelo.
//
// Holidays are looked up via the [`HolidaysProvider`] trait. Production
// callers materialise a [`StaticHolidays`] from the DB once per evaluation
// (see `holidays_repo::load_static_for_country`) so the engine itself stays
// sync and trivially testable.
//
// The engine is defensive: invalid JSON shapes parse to `None` (caller can
// fall back to immediate), and an unmatched `publish_for_window`
// `published_at` evaluates to immediate with a warning rather than
// panicking.

use std::collections::{HashMap, HashSet};

use chrono::{DateTime, Datelike, Duration, NaiveDate, NaiveTime, TimeZone, Timelike, Utc, Weekday};
use chrono_tz::Tz;
use serde_json::Value as JsonValue;
use tracing::warn;

use super::ValidityWindow;

const PUBLISH_TIME_TOLERANCE: Duration = Duration::minutes(30);



// =====================================================================
// Holidays abstraction
// =====================================================================

/// Synchronous holiday lookup. Production impls usually materialise an
/// in-memory snapshot of `holidays` for the relevant calendar before
/// calling [`ValidityRule::evaluate`]; that keeps the engine itself sync
/// and lets the DB query happen in one batched roundtrip rather than once
/// per candidate date.
pub trait HolidaysProvider {
	/// Whether `date` is a holiday in `calendar` (the
	/// `validity_rule.holidays_calendar` field — typically an ISO 3166-1
	/// alpha-2 country code).
	fn is_holiday(&self, calendar: &str, date: NaiveDate) -> bool;
}

/// In-memory holiday set keyed by calendar. The canonical
/// [`HolidaysProvider`] implementation used in production after one DB
/// load, and the natural fit for unit tests.
#[derive(Debug, Default, Clone)]
pub struct StaticHolidays {
	holidays: HashMap<String, HashSet<NaiveDate>>,
}

impl StaticHolidays {
	pub fn new() -> Self {
		Self::default()
	}

	/// Bulk register `dates` for `calendar`. Returns `self` for chaining.
	pub fn with(mut self, calendar: impl Into<String>, dates: impl IntoIterator<Item = NaiveDate>) -> Self {
		self.holidays.entry(calendar.into()).or_default().extend(dates);
		self
	}

	pub fn insert(&mut self, calendar: impl Into<String>, date: NaiveDate) {
		self.holidays.entry(calendar.into()).or_default().insert(date);
	}

	pub fn len(&self, calendar: &str) -> usize {
		self.holidays.get(calendar).map_or(0, HashSet::len)
	}
}

impl HolidaysProvider for StaticHolidays {
	fn is_holiday(&self, calendar: &str, date: NaiveDate) -> bool {
		self.holidays.get(calendar).is_some_and(|set| set.contains(&date))
	}
}

/// `&HolidaysProvider` forwards through references — convenient when the
/// caller already holds a long-lived [`StaticHolidays`].
impl<T: HolidaysProvider + ?Sized> HolidaysProvider for &T {
	fn is_holiday(&self, calendar: &str, date: NaiveDate) -> bool {
		(*self).is_holiday(calendar, date)
	}
}



// =====================================================================
// Building blocks shared across rule variants
// =====================================================================

/// What to do when a computed `valid_from` lands on a holiday.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HolidayBehavior {
	/// Push forward until a non-holiday business day. BCV uses this.
	ShiftForward,
	/// Push backward until a non-holiday business day. Rare.
	ShiftBackward,
	/// Leave the date alone — the publication simply doesn't happen on a
	/// holiday and the previous rate's window covers the gap. Intraday
	/// publishers (Dólar Today / Paralelo) use this.
	Skip,
}

impl HolidayBehavior {
	pub fn from_str(value: &str) -> Option<Self> {
		match value {
			"shift_forward"  => Some(Self::ShiftForward),
			"shift_backward" => Some(Self::ShiftBackward),
			"skip"           => Some(Self::Skip),
			_                => None,
		}
	}
}

/// A `(day-of-week, time)` reference inside a `publish_for_window` rule.
/// JSON: `{"dow": "MON", "at": "16:00"}`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DowAt {
	pub dow: Weekday,
	pub at:  NaiveTime,
}

/// `valid_until` is either an explicit `(dow, at)` OR the special
/// `{"next_publish": true}` placeholder meaning "until the next configured
/// publication kicks in".
#[derive(Debug, Clone)]
pub enum ValidUntilSpec {
	DowAt(DowAt),
	NextPublish,
}

#[derive(Debug, Clone)]
pub struct PublishWindow {
	pub publish_at:  DowAt,
	pub valid_from:  DowAt,
	pub valid_until: ValidUntilSpec,
}



// =====================================================================
// The rule enum
// =====================================================================

#[derive(Debug, Clone)]
pub enum ValidityRule {
	Immediate {
		timezone: Tz,
	},
	/// `published_at` is the value date (local midnight) announced by the
	/// source; the rate is valid from `valid_from_at` local time on that
	/// date until the next rate becomes valid. The source already skips
	/// weekends and holidays when it picks the value date.
	ValueDate {
		timezone:      Tz,
		valid_from_at: NaiveTime,
	},
	NextBusinessDay {
		timezone:          Tz,
		valid_from_at:     NaiveTime,
		valid_until_at:    Option<NaiveTime>,
		holidays_calendar: Option<String>,
		holiday_behavior:  HolidayBehavior,
	},
	PublishForWindow {
		timezone:          Tz,
		holidays_calendar: Option<String>,
		holiday_behavior:  HolidayBehavior,
		windows:           Vec<PublishWindow>,
	},
	FixedPeriod {
		timezone:    Tz,
		period_days: u32,
	},
	Intraday {
		timezone:          Tz,
		publish_times:     Vec<NaiveTime>,
		business_days:     Vec<Weekday>,
		rolloff:           Rolloff,
		holidays_calendar: Option<String>,
		holiday_behavior:  HolidayBehavior,
	},
}

/// `intraday.rolloff` policy. `NextPublishOrEod` is the default — the last
/// publication of the day stays valid until the next publication on the
/// next business day. `NextPublish` is strict: no rate is considered valid
/// between the last publish of one day and the first of the next.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Rolloff {
	NextPublishOrEod,
	NextPublish,
}



// =====================================================================
// Parser — from `providers.validity_rule` JSONB
// =====================================================================

impl ValidityRule {
	/// Parse a `providers.validity_rule` JSONB. Returns `None` when the
	/// JSON is not an object or the `type` discriminator is missing /
	/// unknown — callers fall back to `ValidityWindow::immediate` in that
	/// case so a misconfigured provider does not block the fetch pipeline.
	pub fn from_jsonb(value: &JsonValue) -> Option<Self> {
		let object   = value.as_object()?;
		let rule_ty  = object.get("type")?.as_str()?;
		let timezone = parse_timezone(object).unwrap_or(Tz::UTC);

		match rule_ty {
			"immediate" => Some(Self::Immediate { timezone }),

			"value_date" => Some(Self::ValueDate {
				timezone,
				valid_from_at: parse_naive_time(object.get("valid_from_at")).unwrap_or_else(midnight),
			}),

			"next_business_day" => Some(Self::NextBusinessDay {
				timezone,
				valid_from_at: parse_naive_time(object.get("valid_from_at"))
					.unwrap_or_else(midnight),
				valid_until_at: parse_naive_time(object.get("valid_until_at")),
				holidays_calendar: parse_calendar(object),
				holiday_behavior: parse_holiday_behavior(object),
			}),

			"publish_for_window" => {
				let raw_windows = object.get("publish_windows")?.as_array()?;
				let mut windows = Vec::with_capacity(raw_windows.len());
				for raw in raw_windows {
					let window_obj  = raw.as_object()?;
					let publish_at  = parse_dow_at(window_obj.get("publish_at")?)?;
					let valid_from  = parse_dow_at(window_obj.get("valid_from")?)?;
					let valid_until = parse_valid_until_spec(window_obj.get("valid_until")?)?;
					windows.push(PublishWindow { publish_at, valid_from, valid_until });
				}
				if windows.is_empty() {
					return None;
				}
				Some(Self::PublishForWindow {
					timezone,
					holidays_calendar: parse_calendar(object),
					holiday_behavior: parse_holiday_behavior(object),
					windows,
				})
			}

			"fixed_period" => {
				let period_days = object
					.get("duration_days")
					.or_else(|| object.get("period_days"))
					.and_then(JsonValue::as_u64)
					.and_then(|raw| u32::try_from(raw).ok())
					.filter(|d| *d > 0)
					.unwrap_or(1);
				Some(Self::FixedPeriod { timezone, period_days })
			}

			"intraday" => {
				let publish_times: Vec<NaiveTime> = object
					.get("publish_times")?
					.as_array()?
					.iter()
					.filter_map(|value| parse_naive_time(Some(value)))
					.collect();
				if publish_times.is_empty() {
					return None;
				}
				let business_days = object
					.get("business_days")
					.and_then(JsonValue::as_array)
					.map(|arr| arr.iter().filter_map(|value| value.as_str().and_then(parse_weekday)).collect::<Vec<_>>())
					.filter(|days| !days.is_empty())
					.unwrap_or_else(default_business_days);
				let rolloff = object
					.get("rolloff")
					.and_then(JsonValue::as_str)
					.and_then(Rolloff::from_str)
					.unwrap_or(Rolloff::NextPublishOrEod);
				Some(Self::Intraday {
					timezone,
					publish_times,
					business_days,
					rolloff,
					holidays_calendar: parse_calendar(object),
					holiday_behavior: parse_holiday_behavior(object),
				})
			}

			other => {
				warn!(target: "validity", rule_type = other, "Unknown validity_rule type — caller falls back to immediate.");
				None
			}
		}
	}
}

impl Rolloff {
	fn from_str(value: &str) -> Option<Self> {
		match value {
			"next_publish_or_eod" => Some(Self::NextPublishOrEod),
			"next_publish"        => Some(Self::NextPublish),
			_                     => None,
		}
	}
}



// =====================================================================
// Evaluator — produce ValidityWindow for a freshly published rate
// =====================================================================

impl ValidityRule {
	/// Compute the [`ValidityWindow`] for a rate published at
	/// `published_at`. Pure synchronous function — the caller is
	/// responsible for materialising a [`HolidaysProvider`] (typically a
	/// [`StaticHolidays`] loaded from `holidays_repo` once per evaluation).
	pub fn evaluate<H: HolidaysProvider>(
		&self,
		published_at: DateTime<Utc>,
		holidays:     &H,
	) -> ValidityWindow {
		match self {
			Self::Immediate { .. } => ValidityWindow::immediate(published_at),

			Self::ValueDate { timezone, valid_from_at } => {
				let value_date = published_at.with_timezone(timezone).date_naive();
				let valid_from = timezone
					.from_local_datetime(&value_date.and_time(*valid_from_at))
					.earliest()
					.map(|local| local.with_timezone(&Utc))
					.unwrap_or(published_at);
				ValidityWindow { valid_from, valid_until: None }
			}

			Self::NextBusinessDay {
				timezone,
				valid_from_at,
				valid_until_at,
				holidays_calendar,
				holiday_behavior: _,
			} => evaluate_next_business_day(
				published_at,
				*timezone,
				*valid_from_at,
				*valid_until_at,
				holidays_calendar.as_deref().unwrap_or_default(),
				holidays,
			),

			Self::PublishForWindow {
				timezone,
				holidays_calendar,
				holiday_behavior,
				windows,
			} => evaluate_publish_for_window(
				published_at,
				*timezone,
				holidays_calendar.as_deref().unwrap_or_default(),
				*holiday_behavior,
				windows,
				holidays,
			),

			Self::FixedPeriod { period_days, .. } => ValidityWindow {
				valid_from:  published_at,
				valid_until: Some(published_at + Duration::days(i64::from(*period_days))),
			},

			Self::Intraday {
				timezone,
				publish_times,
				business_days,
				rolloff,
				holidays_calendar,
				holiday_behavior: _,
			} => evaluate_intraday(
				published_at,
				*timezone,
				publish_times,
				business_days,
				*rolloff,
				holidays_calendar.as_deref().unwrap_or_default(),
				holidays,
			),
		}
	}
}

fn evaluate_next_business_day<H: HolidaysProvider>(
	published_at:   DateTime<Utc>,
	timezone:       Tz,
	valid_from_at:  NaiveTime,
	valid_until_at: Option<NaiveTime>,
	calendar:       &str,
	holidays:       &H,
) -> ValidityWindow {
	let local      = published_at.with_timezone(&timezone);
	let mut date   = local.date_naive() + Duration::days(1);
	while is_weekend(date.weekday()) || (!calendar.is_empty() && holidays.is_holiday(calendar, date)) {
		date += Duration::days(1);
	}
	let valid_from  = local_to_utc(&timezone, date, valid_from_at);
	let valid_until = valid_until_at.map(|time| local_to_utc(&timezone, date, time));
	ValidityWindow { valid_from, valid_until }
}

fn evaluate_publish_for_window<H: HolidaysProvider>(
	published_at:     DateTime<Utc>,
	timezone:         Tz,
	calendar:         &str,
	holiday_behavior: HolidayBehavior,
	windows:          &[PublishWindow],
	holidays:         &H,
) -> ValidityWindow {
	let local        = published_at.with_timezone(&timezone);
	let local_dow    = local.weekday();
	let local_time   = local.time();
	let local_date   = local.date_naive();

	let current_idx = match find_matching_window(windows, local_dow, local_time) {
		Some(idx) => idx,
		None => {
			warn!(
				target = "validity",
				dow    = ?local_dow,
				time   = %local_time,
				"publish_for_window: no window matched `published_at`; falling back to immediate.",
			);
			return ValidityWindow::immediate(published_at);
		}
	};
	let current = &windows[current_idx];

	// valid_from: first occurrence of (current.valid_from.dow, current.valid_from.at) on/after
	// the publication date (could be the same day for early-morning publish, otherwise next week).
	let valid_from_date = next_occurrence_of_weekday(local_date, current.valid_from.dow);
	let valid_from_date = if !calendar.is_empty() {
		apply_holiday_behavior(valid_from_date, holiday_behavior, calendar, holidays)
	} else {
		valid_from_date
	};
	let valid_from = local_to_utc(&timezone, valid_from_date, current.valid_from.at);

	let valid_until = match &current.valid_until {
		ValidUntilSpec::DowAt(dow_at) => {
			let date = next_occurrence_of_weekday_after(valid_from_date, dow_at.dow);
			let date = if !calendar.is_empty() {
				apply_holiday_behavior(date, holiday_behavior, calendar, holidays)
			} else {
				date
			};
			Some(local_to_utc(&timezone, date, dow_at.at))
		}
		ValidUntilSpec::NextPublish => {
			// "Next publish" = the very next publication in cron order. We model windows as a
			// weekly cycle, so the next one is `(current_idx + 1) % windows.len()`.
			let next   = &windows[(current_idx + 1) % windows.len()];
			let date   = next_occurrence_of_weekday_after(valid_from_date, next.valid_from.dow);
			let date   = if !calendar.is_empty() {
				apply_holiday_behavior(date, holiday_behavior, calendar, holidays)
			} else {
				date
			};
			Some(local_to_utc(&timezone, date, next.valid_from.at))
		}
	};

	ValidityWindow { valid_from, valid_until }
}

fn evaluate_intraday<H: HolidaysProvider>(
	published_at:  DateTime<Utc>,
	timezone:      Tz,
	publish_times: &[NaiveTime],
	business_days: &[Weekday],
	rolloff:       Rolloff,
	calendar:      &str,
	holidays:      &H,
) -> ValidityWindow {
	let local          = published_at.with_timezone(&timezone);
	let local_time     = local.time();
	let local_date     = local.date_naive();

	// Times sorted ascending so "next slot today" is the first one strictly greater.
	let mut sorted = publish_times.to_vec();
	sorted.sort();

	let valid_until_dt = if let Some(next_today) = sorted.iter().find(|time| **time > local_time) {
		Some(local_to_utc(&timezone, local_date, *next_today))
	} else if matches!(rolloff, Rolloff::NextPublishOrEod) {
		// Last slot of the day → roll over to the first slot on the next business day,
		// skipping non-business days and (if a calendar is configured) holidays.
		let next_date  = next_business_day(local_date + Duration::days(1), business_days, calendar, holidays);
		let first_slot = sorted.first().copied().unwrap_or_else(midnight);
		Some(local_to_utc(&timezone, next_date, first_slot))
	} else {
		// `rolloff = "next_publish"` (strict) — no valid rate after the last slot.
		None
	};

	ValidityWindow {
		valid_from:  published_at,
		valid_until: valid_until_dt,
	}
}



// =====================================================================
// Helpers
// =====================================================================

fn parse_timezone(object: &serde_json::Map<String, JsonValue>) -> Option<Tz> {
	object.get("timezone")?.as_str()?.parse::<Tz>().ok()
}

fn parse_naive_time(value: Option<&JsonValue>) -> Option<NaiveTime> {
	let raw = value?.as_str()?;
	NaiveTime::parse_from_str(raw, "%H:%M:%S")
		.or_else(|_| NaiveTime::parse_from_str(raw, "%H:%M"))
		.ok()
}

fn parse_dow_at(value: &JsonValue) -> Option<DowAt> {
	let object = value.as_object()?;
	let dow    = parse_weekday(object.get("dow")?.as_str()?)?;
	let at     = parse_naive_time(object.get("at"))?;
	Some(DowAt { dow, at })
}

fn parse_valid_until_spec(value: &JsonValue) -> Option<ValidUntilSpec> {
	let object = value.as_object()?;
	if object.get("next_publish").and_then(JsonValue::as_bool).unwrap_or(false) {
		return Some(ValidUntilSpec::NextPublish);
	}
	parse_dow_at(value).map(ValidUntilSpec::DowAt)
}

fn parse_weekday(value: &str) -> Option<Weekday> {
	match value.to_uppercase().as_str() {
		"MON" | "MONDAY"    => Some(Weekday::Mon),
		"TUE" | "TUESDAY"   => Some(Weekday::Tue),
		"WED" | "WEDNESDAY" => Some(Weekday::Wed),
		"THU" | "THURSDAY"  => Some(Weekday::Thu),
		"FRI" | "FRIDAY"    => Some(Weekday::Fri),
		"SAT" | "SATURDAY"  => Some(Weekday::Sat),
		"SUN" | "SUNDAY"    => Some(Weekday::Sun),
		_                   => None,
	}
}

fn parse_holiday_behavior(object: &serde_json::Map<String, JsonValue>) -> HolidayBehavior {
	object.get("holiday_behavior")
		.and_then(JsonValue::as_str)
		.and_then(HolidayBehavior::from_str)
		.unwrap_or(HolidayBehavior::ShiftForward)
}

fn parse_calendar(object: &serde_json::Map<String, JsonValue>) -> Option<String> {
	object.get("holidays_calendar").and_then(JsonValue::as_str).map(String::from)
}

fn default_business_days() -> Vec<Weekday> {
	vec![Weekday::Mon, Weekday::Tue, Weekday::Wed, Weekday::Thu, Weekday::Fri]
}

fn midnight() -> NaiveTime {
	NaiveTime::from_hms_opt(0, 0, 0).expect("00:00:00 is always a valid NaiveTime")
}

fn is_weekend(dow: Weekday) -> bool {
	matches!(dow, Weekday::Sat | Weekday::Sun)
}

/// Find the first occurrence of `target` weekday on or after `from`.
fn next_occurrence_of_weekday(from: NaiveDate, target: Weekday) -> NaiveDate {
	let mut date = from;
	for _ in 0..7 {
		if date.weekday() == target {
			return date;
		}
		date += Duration::days(1);
	}
	date
}

/// Find the first occurrence of `target` weekday strictly after `from`.
fn next_occurrence_of_weekday_after(from: NaiveDate, target: Weekday) -> NaiveDate {
	let mut date = from + Duration::days(1);
	for _ in 0..7 {
		if date.weekday() == target {
			return date;
		}
		date += Duration::days(1);
	}
	date
}

fn next_business_day<H: HolidaysProvider>(
	from:          NaiveDate,
	business_days: &[Weekday],
	calendar:      &str,
	holidays:      &H,
) -> NaiveDate {
	let mut date = from;
	// 14 iterations covers any week-long gap with holidays. Defensive cap so
	// a misconfigured `business_days = []` does not spin forever.
	for _ in 0..14 {
		let is_business = business_days.contains(&date.weekday())
			&& (calendar.is_empty() || !holidays.is_holiday(calendar, date));
		if is_business {
			return date;
		}
		date += Duration::days(1);
	}
	date
}

fn apply_holiday_behavior<H: HolidaysProvider>(
	date:     NaiveDate,
	behavior: HolidayBehavior,
	calendar: &str,
	holidays: &H,
) -> NaiveDate {
	if !holidays.is_holiday(calendar, date) && !is_weekend(date.weekday()) {
		return date;
	}
	match behavior {
		HolidayBehavior::ShiftForward => {
			let mut d = date;
			for _ in 0..14 {
				if !is_weekend(d.weekday()) && !holidays.is_holiday(calendar, d) {
					return d;
				}
				d += Duration::days(1);
			}
			d
		}
		HolidayBehavior::ShiftBackward => {
			let mut d = date;
			for _ in 0..14 {
				if !is_weekend(d.weekday()) && !holidays.is_holiday(calendar, d) {
					return d;
				}
				d -= Duration::days(1);
			}
			d
		}
		// `Skip` leaves the date alone — the publication simply did not
		// happen on a holiday, and the previous rate's window covers the gap.
		HolidayBehavior::Skip => date,
	}
}

fn local_to_utc(timezone: &Tz, date: NaiveDate, time: NaiveTime) -> DateTime<Utc> {
	let naive_dt = date.and_time(time);
	// DST handling:
	//   - Single  → use it.
	//   - Ambiguous (fall back) → earliest (the "first" instant the wall
	//     clock shows the value).
	//   - None (spring-forward gap) → no real local time; interpret the
	//     naive datetime as UTC. Venezuela has no DST so this branch is
	//     defensive only; matches `chrono-tz` documented `LocalResult::None`
	//     handling.
	timezone
		.from_local_datetime(&naive_dt)
		.earliest()
		.map(|dt| dt.with_timezone(&Utc))
		.unwrap_or_else(|| Utc.from_utc_datetime(&naive_dt))
}

fn find_matching_window(
	windows:        &[PublishWindow],
	published_dow:  Weekday,
	published_time: NaiveTime,
) -> Option<usize> {
	windows.iter().position(|window| {
		window.publish_at.dow == published_dow
			&& time_within_tolerance(window.publish_at.at, published_time, PUBLISH_TIME_TOLERANCE)
	})
}

fn time_within_tolerance(left: NaiveTime, right: NaiveTime, tolerance: Duration) -> bool {
	let left_secs  = i64::from(left.num_seconds_from_midnight());
	let right_secs = i64::from(right.num_seconds_from_midnight());
	(left_secs - right_secs).abs() <= tolerance.num_seconds()
}



// =====================================================================
// Tests
// =====================================================================

#[cfg(test)]
mod value_date_tests {
	use super::*;
	use serde_json::json;

	fn utc(rfc3339: &str) -> DateTime<Utc> {
		DateTime::parse_from_rfc3339(rfc3339).unwrap().with_timezone(&Utc)
	}

	fn bcv_rule() -> ValidityRule {
		ValidityRule::from_jsonb(&json!({
			"type": "value_date",
			"timezone": "America/Caracas",
			"valid_from_at": "08:00"
		}))
		.unwrap()
	}

	#[test]
	fn monday_value_date_is_valid_from_monday_8am_caracas() {
		// Published Friday 02/10 16:00, page says "Fecha Valor: 05/10/2026"
		// → stored at 05/10 00:00 Caracas (04:00Z).
		let window = bcv_rule().evaluate(utc("2026-10-05T04:00:00Z"), &StaticHolidays::new());
		assert_eq!(window.valid_from, utc("2026-10-05T12:00:00Z"));
		assert!(window.valid_until.is_none());
	}

	#[test]
	fn midweek_value_date() {
		// Tuesday 16:00 publication → valid Wednesday 08:00.
		let window = bcv_rule().evaluate(utc("2026-10-07T04:00:00Z"), &StaticHolidays::new());
		assert_eq!(window.valid_from, utc("2026-10-07T12:00:00Z"));
	}

	#[test]
	fn missing_time_defaults_to_midnight() {
		let rule = ValidityRule::from_jsonb(&json!({"type": "value_date", "timezone": "America/Caracas"})).unwrap();
		let window = rule.evaluate(utc("2026-10-05T04:00:00Z"), &StaticHolidays::new());
		assert_eq!(window.valid_from, utc("2026-10-05T04:00:00Z"));
	}
}

#[cfg(test)]
mod tests {
	use super::*;
	use chrono::NaiveDate;

	const CARACAS: Tz = chrono_tz::America::Caracas;

	fn at_utc(date: (i32, u32, u32), time: (u32, u32, u32)) -> DateTime<Utc> {
		Utc.with_ymd_and_hms(date.0, date.1, date.2, time.0, time.1, time.2).unwrap()
	}

	fn ymd(year: i32, month: u32, day: u32) -> NaiveDate {
		NaiveDate::from_ymd_opt(year, month, day).expect("valid date")
	}

	fn bcv_rule_jsonb() -> JsonValue {
		serde_json::json!({
			"type": "publish_for_window",
			"timezone": "America/Caracas",
			"holidays_calendar": "VE",
			"holiday_behavior": "shift_forward",
			"publish_windows": [
				{"publish_at": {"dow": "MON", "at": "16:00"}, "valid_from": {"dow": "TUE", "at": "08:00"}, "valid_until": {"next_publish": true}},
				{"publish_at": {"dow": "TUE", "at": "16:00"}, "valid_from": {"dow": "WED", "at": "08:00"}, "valid_until": {"next_publish": true}},
				{"publish_at": {"dow": "WED", "at": "16:00"}, "valid_from": {"dow": "THU", "at": "08:00"}, "valid_until": {"next_publish": true}},
				{"publish_at": {"dow": "THU", "at": "16:00"}, "valid_from": {"dow": "FRI", "at": "08:00"}, "valid_until": {"next_publish": true}},
				{"publish_at": {"dow": "FRI", "at": "16:00"}, "valid_from": {"dow": "MON", "at": "08:00"}, "valid_until": {"next_publish": true}}
			]
		})
	}



	// ---------------- Parsing ----------------

	#[test]
	fn parse_immediate() {
		let value = serde_json::json!({ "type": "immediate", "timezone": "America/Argentina/Buenos_Aires" });
		match ValidityRule::from_jsonb(&value).unwrap() {
			ValidityRule::Immediate { timezone } => assert_eq!(timezone, chrono_tz::America::Argentina::Buenos_Aires),
			other => panic!("expected Immediate, got {:?}", other),
		}
	}

	#[test]
	fn parse_next_business_day() {
		let value = serde_json::json!({
			"type": "next_business_day",
			"timezone": "America/Costa_Rica",
			"valid_from_at": "00:00",
			"valid_until_at": "23:59:59",
			"holidays_calendar": "CR"
		});
		match ValidityRule::from_jsonb(&value).unwrap() {
			ValidityRule::NextBusinessDay { valid_from_at, valid_until_at, holidays_calendar, holiday_behavior, .. } => {
				assert_eq!(valid_from_at,  NaiveTime::from_hms_opt(0, 0, 0).unwrap());
				assert_eq!(valid_until_at, Some(NaiveTime::from_hms_opt(23, 59, 59).unwrap()));
				assert_eq!(holidays_calendar.as_deref(), Some("CR"));
				assert_eq!(holiday_behavior, HolidayBehavior::ShiftForward);
			}
			other => panic!("expected NextBusinessDay, got {:?}", other),
		}
	}

	#[test]
	fn parse_publish_for_window_full_bcv() {
		match ValidityRule::from_jsonb(&bcv_rule_jsonb()).unwrap() {
			ValidityRule::PublishForWindow { windows, holiday_behavior, holidays_calendar, .. } => {
				assert_eq!(windows.len(), 5);
				assert_eq!(holiday_behavior, HolidayBehavior::ShiftForward);
				assert_eq!(holidays_calendar.as_deref(), Some("VE"));
				let mon = &windows[0];
				assert_eq!(mon.publish_at.dow, Weekday::Mon);
				assert_eq!(mon.valid_from.dow, Weekday::Tue);
				assert!(matches!(mon.valid_until, ValidUntilSpec::NextPublish));
			}
			other => panic!("expected PublishForWindow, got {:?}", other),
		}
	}

	#[test]
	fn parse_fixed_period_with_duration_days() {
		let value = serde_json::json!({ "type": "fixed_period", "timezone": "America/La_Paz", "duration_days": 30 });
		match ValidityRule::from_jsonb(&value).unwrap() {
			ValidityRule::FixedPeriod { period_days, .. } => assert_eq!(period_days, 30),
			other => panic!("expected FixedPeriod, got {:?}", other),
		}
	}

	#[test]
	fn parse_intraday() {
		let value = serde_json::json!({
			"type": "intraday",
			"timezone": "America/Caracas",
			"publish_times": ["09:00", "17:00"],
			"business_days": ["MON", "TUE", "WED", "THU", "FRI"],
			"rolloff": "next_publish_or_eod",
			"holidays_calendar": "VE",
			"holiday_behavior": "skip"
		});
		match ValidityRule::from_jsonb(&value).unwrap() {
			ValidityRule::Intraday { publish_times, business_days, rolloff, holiday_behavior, .. } => {
				assert_eq!(publish_times.len(), 2);
				assert_eq!(business_days.len(), 5);
				assert_eq!(rolloff, Rolloff::NextPublishOrEod);
				assert_eq!(holiday_behavior, HolidayBehavior::Skip);
			}
			other => panic!("expected Intraday, got {:?}", other),
		}
	}

	#[test]
	fn parse_unknown_type_returns_none() {
		let value = serde_json::json!({ "type": "made_up", "timezone": "UTC" });
		assert!(ValidityRule::from_jsonb(&value).is_none());
	}

	#[test]
	fn parse_non_object_returns_none() {
		assert!(ValidityRule::from_jsonb(&serde_json::json!("oops")).is_none());
		assert!(ValidityRule::from_jsonb(&serde_json::json!(null)).is_none());
		assert!(ValidityRule::from_jsonb(&serde_json::json!([1, 2])).is_none());
	}



	// ---------------- Evaluation ----------------

	#[test]
	fn evaluate_immediate_returns_no_valid_until() {
		let rule     = ValidityRule::Immediate { timezone: Tz::UTC };
		let holidays = StaticHolidays::new();
		let window   = rule.evaluate(at_utc((2026, 6, 5), (10, 0, 0)), &holidays);
		assert_eq!(window.valid_from, at_utc((2026, 6, 5), (10, 0, 0)));
		assert!(window.valid_until.is_none());
	}

	#[test]
	fn evaluate_fixed_period_offsets_by_days() {
		let rule     = ValidityRule::FixedPeriod { timezone: Tz::UTC, period_days: 30 };
		let holidays = StaticHolidays::new();
		let window   = rule.evaluate(at_utc((2026, 6, 5), (10, 0, 0)), &holidays);
		assert_eq!(window.valid_from,  at_utc((2026, 6, 5),  (10, 0, 0)));
		assert_eq!(window.valid_until, Some(at_utc((2026, 7, 5), (10, 0, 0))));
	}

	#[test]
	fn evaluate_next_business_day_skips_weekend() {
		// Costa Rica BCR publishes Friday 16:00 local; next business day is Monday.
		let rule = ValidityRule::NextBusinessDay {
			timezone:          chrono_tz::America::Costa_Rica,
			valid_from_at:     NaiveTime::from_hms_opt(0, 0, 0).unwrap(),
			valid_until_at:    Some(NaiveTime::from_hms_opt(23, 59, 59).unwrap()),
			holidays_calendar: Some("CR".into()),
			holiday_behavior:  HolidayBehavior::ShiftForward,
		};
		// 2026-06-05 22:00Z = 16:00 Costa Rica (UTC-6). Next business day = Monday 2026-06-08.
		let published_at = at_utc((2026, 6, 5), (22, 0, 0));
		let window       = rule.evaluate(published_at, &StaticHolidays::new());
		let local_tz     = chrono_tz::America::Costa_Rica;
		let expected_from = local_tz.with_ymd_and_hms(2026, 6, 8,  0,  0,  0).unwrap().with_timezone(&Utc);
		let expected_to   = local_tz.with_ymd_and_hms(2026, 6, 8, 23, 59, 59).unwrap().with_timezone(&Utc);
		assert_eq!(window.valid_from,  expected_from);
		assert_eq!(window.valid_until, Some(expected_to));
	}

	#[test]
	fn evaluate_next_business_day_skips_holiday_too() {
		let rule = ValidityRule::NextBusinessDay {
			timezone:          chrono_tz::America::Costa_Rica,
			valid_from_at:     NaiveTime::from_hms_opt(0, 0, 0).unwrap(),
			valid_until_at:    None,
			holidays_calendar: Some("CR".into()),
			holiday_behavior:  HolidayBehavior::ShiftForward,
		};
		// Thursday 2026-06-04 22:00Z = 16:00 CR. Friday 2026-06-05 declared a holiday →
		// next business day must be Monday 2026-06-08.
		let holidays     = StaticHolidays::new().with("CR", [ymd(2026, 6, 5)]);
		let published_at = at_utc((2026, 6, 4), (22, 0, 0));
		let window       = rule.evaluate(published_at, &holidays);
		let local_tz     = chrono_tz::America::Costa_Rica;
		let expected_from = local_tz.with_ymd_and_hms(2026, 6, 8, 0, 0, 0).unwrap().with_timezone(&Utc);
		assert_eq!(window.valid_from, expected_from);
		assert!(window.valid_until.is_none());
	}

	// BCV — the canonical `publish_for_window` test.
	//
	// Publication on Thursday 2026-06-04 16:00 Caracas (UTC-4) = Thursday 2026-06-04 20:00 UTC.
	// Window: publish_at THU 16:00 → valid_from FRI 08:00 → valid_until = next_publish.
	// Next window (FRI publish) has valid_from MON 08:00 → that is the upcoming Monday
	// 2026-06-08 08:00 Caracas.
	#[test]
	fn evaluate_bcv_thursday_publish_runs_friday_to_monday() {
		let rule      = ValidityRule::from_jsonb(&bcv_rule_jsonb()).unwrap();
		let holidays  = StaticHolidays::new();
		let published = at_utc((2026, 6, 4), (20, 0, 0));
		let window    = rule.evaluate(published, &holidays);

		let expected_from  = CARACAS.with_ymd_and_hms(2026, 6, 5,  8, 0, 0).unwrap().with_timezone(&Utc);
		let expected_until = CARACAS.with_ymd_and_hms(2026, 6, 8,  8, 0, 0).unwrap().with_timezone(&Utc);
		assert_eq!(window.valid_from,  expected_from);
		assert_eq!(window.valid_until, Some(expected_until));
	}

	// BCV Friday publish → valid Monday 08:00 to Tuesday 08:00 (next publish on Monday
	// becomes effective Tuesday 08:00).
	#[test]
	fn evaluate_bcv_friday_publish_runs_monday_to_tuesday() {
		let rule      = ValidityRule::from_jsonb(&bcv_rule_jsonb()).unwrap();
		let holidays  = StaticHolidays::new();
		// Friday 2026-06-05 16:00 Caracas = 20:00 UTC.
		let published = at_utc((2026, 6, 5), (20, 0, 0));
		let window    = rule.evaluate(published, &holidays);

		let expected_from  = CARACAS.with_ymd_and_hms(2026, 6, 8, 8, 0, 0).unwrap().with_timezone(&Utc);
		let expected_until = CARACAS.with_ymd_and_hms(2026, 6, 9, 8, 0, 0).unwrap().with_timezone(&Utc);
		assert_eq!(window.valid_from,  expected_from);
		assert_eq!(window.valid_until, Some(expected_until));
	}

	// BCV `shift_forward` interaction: Friday 2026-06-05 publishes for Monday 2026-06-08
	// at 08:00, but if Monday is a Venezuelan holiday the engine shifts `valid_from`
	// to Tuesday 2026-06-09 at 08:00.
	#[test]
	fn evaluate_bcv_friday_publish_shifts_when_monday_is_holiday() {
		let rule      = ValidityRule::from_jsonb(&bcv_rule_jsonb()).unwrap();
		let holidays  = StaticHolidays::new().with("VE", [ymd(2026, 6, 8)]);
		let published = at_utc((2026, 6, 5), (20, 0, 0));
		let window    = rule.evaluate(published, &holidays);

		let expected_from = CARACAS.with_ymd_and_hms(2026, 6, 9, 8, 0, 0).unwrap().with_timezone(&Utc);
		assert_eq!(window.valid_from, expected_from);
	}

	#[test]
	fn evaluate_bcv_unmatched_publication_falls_back_to_immediate() {
		// Saturday publication does not match any window — engine falls back to immediate.
		let rule      = ValidityRule::from_jsonb(&bcv_rule_jsonb()).unwrap();
		let holidays  = StaticHolidays::new();
		let published = at_utc((2026, 6, 6), (20, 0, 0));  // Saturday 16:00 Caracas
		let window    = rule.evaluate(published, &holidays);

		assert_eq!(window.valid_from, published);
		assert!(window.valid_until.is_none());
	}

	#[test]
	fn evaluate_publish_window_matches_with_30_min_tolerance() {
		let rule = ValidityRule::from_jsonb(&bcv_rule_jsonb()).unwrap();
		// 16:25 Caracas — still inside the 30-minute tolerance band around 16:00.
		let published = CARACAS.with_ymd_and_hms(2026, 6, 4, 16, 25, 0).unwrap().with_timezone(&Utc);
		let window    = rule.evaluate(published, &StaticHolidays::new());
		// Expected = same as the 16:00 case.
		let expected_from = CARACAS.with_ymd_and_hms(2026, 6, 5, 8, 0, 0).unwrap().with_timezone(&Utc);
		assert_eq!(window.valid_from, expected_from);
	}

	// Intraday — Dólar Today / Paralelo pattern.

	#[test]
	fn evaluate_intraday_09_runs_until_17_same_day() {
		let rule = ValidityRule::Intraday {
			timezone:          CARACAS,
			publish_times:     vec![
				NaiveTime::from_hms_opt(9,  0, 0).unwrap(),
				NaiveTime::from_hms_opt(17, 0, 0).unwrap(),
			],
			business_days:     default_business_days(),
			rolloff:           Rolloff::NextPublishOrEod,
			holidays_calendar: Some("VE".into()),
			holiday_behavior:  HolidayBehavior::Skip,
		};
		// Monday 2026-06-08 09:00 Caracas.
		let published = CARACAS.with_ymd_and_hms(2026, 6, 8, 9, 0, 0).unwrap().with_timezone(&Utc);
		let window    = rule.evaluate(published, &StaticHolidays::new());

		let expected_until = CARACAS.with_ymd_and_hms(2026, 6, 8, 17, 0, 0).unwrap().with_timezone(&Utc);
		assert_eq!(window.valid_from,  published);
		assert_eq!(window.valid_until, Some(expected_until));
	}

	#[test]
	fn evaluate_intraday_last_slot_rolls_to_next_business_day() {
		let rule = ValidityRule::Intraday {
			timezone:          CARACAS,
			publish_times:     vec![
				NaiveTime::from_hms_opt(9,  0, 0).unwrap(),
				NaiveTime::from_hms_opt(17, 0, 0).unwrap(),
			],
			business_days:     default_business_days(),
			rolloff:           Rolloff::NextPublishOrEod,
			holidays_calendar: Some("VE".into()),
			holiday_behavior:  HolidayBehavior::Skip,
		};
		// Friday 2026-06-05 17:00 Caracas → next slot is Monday 2026-06-08 09:00.
		let published = CARACAS.with_ymd_and_hms(2026, 6, 5, 17, 0, 0).unwrap().with_timezone(&Utc);
		let window    = rule.evaluate(published, &StaticHolidays::new());

		let expected_until = CARACAS.with_ymd_and_hms(2026, 6, 8, 9, 0, 0).unwrap().with_timezone(&Utc);
		assert_eq!(window.valid_until, Some(expected_until));
	}

	#[test]
	fn evaluate_intraday_strict_rolloff_clears_valid_until() {
		let rule = ValidityRule::Intraday {
			timezone:          CARACAS,
			publish_times:     vec![
				NaiveTime::from_hms_opt(9,  0, 0).unwrap(),
				NaiveTime::from_hms_opt(17, 0, 0).unwrap(),
			],
			business_days:     default_business_days(),
			rolloff:           Rolloff::NextPublish,
			holidays_calendar: Some("VE".into()),
			holiday_behavior:  HolidayBehavior::Skip,
		};
		let published = CARACAS.with_ymd_and_hms(2026, 6, 5, 17, 0, 0).unwrap().with_timezone(&Utc);
		let window    = rule.evaluate(published, &StaticHolidays::new());
		assert!(window.valid_until.is_none(), "strict rolloff must clear `valid_until` past the last slot");
	}

	#[test]
	fn evaluate_intraday_last_slot_skips_holiday_next_day() {
		let rule = ValidityRule::Intraday {
			timezone:          CARACAS,
			publish_times:     vec![
				NaiveTime::from_hms_opt(9,  0, 0).unwrap(),
				NaiveTime::from_hms_opt(17, 0, 0).unwrap(),
			],
			business_days:     default_business_days(),
			rolloff:           Rolloff::NextPublishOrEod,
			holidays_calendar: Some("VE".into()),
			holiday_behavior:  HolidayBehavior::Skip,
		};
		// Thursday 2026-06-04 17:00 → Friday 2026-06-05 is a holiday → roll to Monday 2026-06-08 09:00.
		let holidays  = StaticHolidays::new().with("VE", [ymd(2026, 6, 5)]);
		let published = CARACAS.with_ymd_and_hms(2026, 6, 4, 17, 0, 0).unwrap().with_timezone(&Utc);
		let window    = rule.evaluate(published, &holidays);

		let expected_until = CARACAS.with_ymd_and_hms(2026, 6, 8, 9, 0, 0).unwrap().with_timezone(&Utc);
		assert_eq!(window.valid_until, Some(expected_until));
	}



	// ---------------- HolidayBehavior helpers ----------------

	#[test]
	fn shift_forward_skips_consecutive_holidays() {
		let holidays = StaticHolidays::new().with("VE", [ymd(2026, 6, 8), ymd(2026, 6, 9)]);
		let shifted  = apply_holiday_behavior(ymd(2026, 6, 8), HolidayBehavior::ShiftForward, "VE", &holidays);
		assert_eq!(shifted, ymd(2026, 6, 10));
	}

	#[test]
	fn shift_backward_skips_consecutive_holidays() {
		let holidays = StaticHolidays::new().with("VE", [ymd(2026, 6, 8), ymd(2026, 6, 5)]);
		// Monday 2026-06-08 is a holiday; backward → Friday 2026-06-05 is also a holiday;
		// keep going → Thursday 2026-06-04.
		let shifted = apply_holiday_behavior(ymd(2026, 6, 8), HolidayBehavior::ShiftBackward, "VE", &holidays);
		assert_eq!(shifted, ymd(2026, 6, 4));
	}

	#[test]
	fn skip_behavior_keeps_date_unchanged() {
		let holidays = StaticHolidays::new().with("VE", [ymd(2026, 6, 8)]);
		let shifted  = apply_holiday_behavior(ymd(2026, 6, 8), HolidayBehavior::Skip, "VE", &holidays);
		assert_eq!(shifted, ymd(2026, 6, 8));
	}

	#[test]
	fn static_holidays_lookup_by_calendar() {
		let holidays = StaticHolidays::new()
			.with("VE", [ymd(2026, 6, 8)])
			.with("CR", [ymd(2026, 6, 9)]);
		assert!( holidays.is_holiday("VE", ymd(2026, 6, 8)));
		assert!(!holidays.is_holiday("VE", ymd(2026, 6, 9)));
		assert!( holidays.is_holiday("CR", ymd(2026, 6, 9)));
		assert!(!holidays.is_holiday("UNKNOWN", ymd(2026, 6, 8)));
	}
}
