// src/providers/holidays.rs
//
// Holiday calendar of one country with annual recurrence (ADR 0013, the
// ERP's `is_recurring` / `recurrence_type` model). A `holidays` row is one
// of:
//
//   * `none`          — a single dated holiday (decrees, one-off closures).
//   * `yearly_fixed`  — same month/day every year from `holiday_date`'s year
//                       (Año Nuevo, 5 de Julio…).
//   * `easter_offset` — Easter Sunday + `easter_offset_days` every year from
//                       `holiday_date`'s year (Carnaval -48/-47, Jueves and
//                       Viernes Santo -3/-2).
//
// Recurring rows end at `recurrence_until` (inclusive) when set. A dated row
// that is not active (`is_active = false` or `status <> 'active'`, e.g.
// `moved`) suppresses whatever recurring occurrence falls on that date, so a
// decree can move one year's holiday without touching the rule.

use std::collections::{BTreeMap, HashMap, HashSet};

use chrono::{Datelike, Days, NaiveDate};

use super::validity::HolidaysProvider;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HolidayRecurrence {
	None,
	YearlyFixed,
	EasterOffset(i16),
}

/// One `holidays` row, as loaded from the DB.
#[derive(Debug, Clone)]
pub struct HolidayEntry {
	pub date:       NaiveDate,
	pub name:       String,
	pub recurrence: HolidayRecurrence,
	pub until:      Option<NaiveDate>,
	pub active:     bool,
}

#[derive(Debug, Clone, Copy)]
enum Rule {
	Fixed { month: u32, day: u32 },
	Easter { offset: i16 },
}

#[derive(Debug, Clone)]
struct RecurringHoliday {
	name:      String,
	rule:      Rule,
	from_year: i32,
	until:     Option<NaiveDate>,
}

impl RecurringHoliday {
	/// The occurrence in `year`, if the rule is in force that year. A 29/02
	/// rule only fires in leap years.
	fn occurrence_in(&self, year: i32) -> Option<NaiveDate> {
		if year < self.from_year {
			return None;
		}
		let date = match self.rule {
			Rule::Fixed { month, day } => NaiveDate::from_ymd_opt(year, month, day)?,
			Rule::Easter { offset } => shift_days(easter_sunday(year)?, i64::from(offset))?,
		};
		self.until.is_none_or(|until| date <= until).then_some(date)
	}
}

/// Calendar of one country, keyed by its code (the `holidays_calendar` of
/// validity rules and calendar policies).
#[derive(Debug, Clone, Default)]
pub struct HolidayCalendar {
	calendar:   String,
	dated:      HashMap<NaiveDate, String>,
	suppressed: HashSet<NaiveDate>,
	recurring:  Vec<RecurringHoliday>,
}

impl HolidayCalendar {
	/// No holidays at all — every date answers `false`.
	pub fn empty() -> Self {
		Self::default()
	}

	pub fn from_entries(calendar: impl Into<String>, entries: impl IntoIterator<Item = HolidayEntry>) -> Self {
		let mut holidays = Self { calendar: calendar.into(), ..Self::default() };
		for entry in entries {
			let rule = match entry.recurrence {
				HolidayRecurrence::None => {
					if entry.active {
						holidays.dated.insert(entry.date, entry.name);
					} else {
						holidays.suppressed.insert(entry.date);
					}
					continue;
				}
				_ if !entry.active => continue,
				HolidayRecurrence::YearlyFixed => Rule::Fixed { month: entry.date.month(), day: entry.date.day() },
				HolidayRecurrence::EasterOffset(offset) => Rule::Easter { offset },
			};
			holidays.recurring.push(RecurringHoliday {
				name: entry.name,
				rule,
				from_year: entry.date.year(),
				until: entry.until,
			});
		}
		// A dated row on the same day as a recurring one wins (its name is
		// the one listed); never suppress a date that is explicitly active.
		holidays.suppressed.retain(|date| !holidays.dated.contains_key(date));
		holidays
	}

	/// Every holiday of `year`, chronological, one entry per date.
	pub fn occurrences(&self, year: i32) -> Vec<(NaiveDate, String)> {
		let mut by_date: BTreeMap<NaiveDate, String> = BTreeMap::new();
		for rule in &self.recurring {
			if let Some(date) = rule.occurrence_in(year).filter(|date| !self.suppressed.contains(date)) {
				by_date.entry(date).or_insert_with(|| rule.name.clone());
			}
		}
		for (date, name) in &self.dated {
			if date.year() == year {
				by_date.insert(*date, name.clone());
			}
		}
		by_date.into_iter().collect()
	}

	fn contains(&self, date: NaiveDate) -> bool {
		if self.dated.contains_key(&date) {
			return true;
		}
		if self.suppressed.contains(&date) {
			return false;
		}
		self.recurring.iter().any(|rule| rule.occurrence_in(date.year()) == Some(date))
	}
}

impl HolidaysProvider for HolidayCalendar {
	fn is_holiday(&self, calendar: &str, date: NaiveDate) -> bool {
		calendar == self.calendar && self.contains(date)
	}
}

fn shift_days(date: NaiveDate, offset: i64) -> Option<NaiveDate> {
	let days = Days::new(offset.unsigned_abs());
	if offset >= 0 {
		date.checked_add_days(days)
	} else {
		date.checked_sub_days(days)
	}
}

/// Gregorian Easter Sunday (anonymous Gregorian algorithm — Meeus/Jones/
/// Butcher).
pub fn easter_sunday(year: i32) -> Option<NaiveDate> {
	let a = year % 19;
	let b = year / 100;
	let c = year % 100;
	let d = b / 4;
	let e = b % 4;
	let f = (b + 8) / 25;
	let g = (b - f + 1) / 3;
	let h = (19 * a + b - d - g + 15) % 30;
	let i = c / 4;
	let k = c % 4;
	let l = (32 + 2 * e + 2 * i - h - k) % 7;
	let m = (a + 11 * h + 22 * l) / 451;
	let month = (h + l - 7 * m + 114) / 31;
	let day = (h + l - 7 * m + 114) % 31 + 1;
	NaiveDate::from_ymd_opt(year, u32::try_from(month).ok()?, u32::try_from(day).ok()?)
}



#[cfg(test)]
mod tests {
	use super::*;

	fn date(raw: &str) -> NaiveDate {
		raw.parse().unwrap()
	}

	fn entry(raw: &str, name: &str, recurrence: HolidayRecurrence) -> HolidayEntry {
		HolidayEntry { date: date(raw), name: name.to_string(), recurrence, until: None, active: true }
	}

	fn ve() -> HolidayCalendar {
		HolidayCalendar::from_entries("VE", [
			entry("2025-01-01", "Año Nuevo", HolidayRecurrence::YearlyFixed),
			entry("2025-07-05", "Día de la Independencia", HolidayRecurrence::YearlyFixed),
			entry("2025-03-03", "Lunes de Carnaval", HolidayRecurrence::EasterOffset(-48)),
			entry("2025-04-18", "Viernes Santo", HolidayRecurrence::EasterOffset(-2)),
		])
	}

	#[test]
	fn easter_matches_known_dates() {
		for (year, expected) in [
			(2000, "2000-04-23"),
			(2019, "2019-04-21"),
			(2025, "2025-04-20"),
			(2026, "2026-04-05"),
			(2027, "2027-03-28"),
			(2038, "2038-04-25"),
		] {
			assert_eq!(easter_sunday(year), Some(date(expected)), "{year}");
		}
	}

	#[test]
	fn fixed_and_easter_rules_repeat_every_year_from_their_start() {
		let holidays = ve();
		assert!(holidays.is_holiday("VE", date("2031-07-05")));
		assert!(holidays.is_holiday("VE", date("2026-02-16")), "Carnaval 2026");
		assert!(holidays.is_holiday("VE", date("2027-03-26")), "Viernes Santo 2027");
		assert!(!holidays.is_holiday("VE", date("2024-07-05")), "before the rule starts");
		assert!(!holidays.is_holiday("AR", date("2031-07-05")), "other calendar");
		assert!(!holidays.is_holiday("VE", date("2026-03-03")), "easter rules move");
	}

	#[test]
	fn until_bounds_the_recurrence() {
		let mut ended = entry("2025-06-01", "Temporal", HolidayRecurrence::YearlyFixed);
		ended.until = Some(date("2026-12-31"));
		let holidays = HolidayCalendar::from_entries("VE", [ended]);
		assert!(holidays.is_holiday("VE", date("2026-06-01")));
		assert!(!holidays.is_holiday("VE", date("2027-06-01")));
	}

	#[test]
	fn inactive_dated_rows_suppress_one_occurrence_and_dated_rows_add_others() {
		let mut moved = entry("2026-07-05", "Día de la Independencia", HolidayRecurrence::None);
		moved.active = false;
		let decree = entry("2026-07-06", "Día de la Independencia (trasladado)", HolidayRecurrence::None);
		let holidays = HolidayCalendar::from_entries("VE", ve_entries_plus([moved, decree]));
		assert!(!holidays.is_holiday("VE", date("2026-07-05")));
		assert!(holidays.is_holiday("VE", date("2026-07-06")));
		assert!(holidays.is_holiday("VE", date("2027-07-05")), "only that year");
	}

	fn ve_entries_plus(extra: impl IntoIterator<Item = HolidayEntry>) -> Vec<HolidayEntry> {
		let mut entries = vec![
			entry("2025-01-01", "Año Nuevo", HolidayRecurrence::YearlyFixed),
			entry("2025-07-05", "Día de la Independencia", HolidayRecurrence::YearlyFixed),
		];
		entries.extend(extra);
		entries
	}

	#[test]
	fn occurrences_are_chronological_with_names() {
		let occurrences = ve().occurrences(2026);
		let dates: Vec<String> = occurrences.iter().map(|(date, _)| date.to_string()).collect();
		assert_eq!(dates, ["2026-01-01", "2026-02-16", "2026-04-03", "2026-07-05"]);
		assert_eq!(occurrences[1].1, "Lunes de Carnaval");
		assert!(ve().occurrences(2024).is_empty());
	}

	#[test]
	fn leap_day_rules_only_fire_in_leap_years() {
		let holidays = HolidayCalendar::from_entries("XX", [entry("2024-02-29", "Bisiesto", HolidayRecurrence::YearlyFixed)]);
		assert!(holidays.occurrences(2025).is_empty());
		assert!(holidays.is_holiday("XX", date("2028-02-29")));
	}
}
