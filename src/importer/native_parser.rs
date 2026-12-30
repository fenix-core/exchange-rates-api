// src/importer/native_parser.rs
//
// Declarative engine for provider-native bulk formats (spec 08-importer,
// "Native bulk formats per provider"). A row of `bulk_format_versions`
// carries a `spec` JSONB describing one official historical file layout;
// this module interprets it and turns the file into `RawRate`s. Supporting
// a new central bank (or a new layout of an existing one) is a new seed
// row, not new Rust.
//
// Pipeline:
//   1. `NativeSpec::from_jsonb` — parse + validate the spec.
//   2. `load_table` — decode the file into sheets of cells. Delimited text
//      (CSV/TSV/PSV/…, UTF-8 or Latin-1) is one sheet; spreadsheets
//      (XLS/XLSX/ODS via `calamine`) keep one sheet per worksheet.
//   3. `validate_headers` — compare `columns[].source_name` against the
//      header row; the dispatcher calls this on the first sheet before
//      accepting the upload (400 `native-format-header-mismatch`).
//   4. `parse_sheets` — row by row, produce `RawRate`s plus per-row errors.
//
// Official files are small (BCV: ~300 KB per quarter), so they are loaded
// in memory. The streaming path in `importer::mod` serves the generic CSV
// format for multi-MB dumps.

use std::collections::HashSet;
use std::io::Cursor;
use std::str::FromStr;

use calamine::{open_workbook_auto_from_rs, Data, DataType, Reader};
use chrono::{DateTime, NaiveDate, NaiveDateTime, NaiveTime, TimeZone, Utc};
use chrono_tz::Tz;
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value as JsonValue};

use crate::providers::{TradeSide, rate_source_hash, RawRate};

use super::{validate_rate, RowError};



// =====================================================================
// Spec (deserialised from `bulk_format_versions.spec`)
// =====================================================================

/// How the file is physically encoded.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Container {
	/// Delimited text (CSV, TSV, PSV, custom delimiter).
	#[default]
	Delimited,
	/// XLS / XLSX / ODS workbook — format auto-detected.
	Spreadsheet,
}

/// Which worksheets of a spreadsheet to read.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SheetSelection {
	#[default]
	All,
	First,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ColumnType {
	Date,
	Decimal,
	String,
	CurrencyCode,
	Ignored,
}

/// What to do with a row whose currency is not published by the provider.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum UnknownCurrencyPolicy {
	/// Count the row as an error (default — surprises should be visible).
	#[default]
	Error,
	/// Skip silently. For files that list more currencies than the
	/// provider publishes through this API (BCV lists ~25).
	Skip,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct ColumnSpec {
	/// 1-based column index.
	pub position:    usize,
	/// Expected header text. Empty = no header expected at this position.
	#[serde(default)]
	pub source_name: String,
	#[serde(rename = "type")]
	pub column_type: ColumnType,
	/// Per-type parse hint: strftime pattern for `date`;
	/// `{"thousands": ".", "decimal": ","}` for `decimal` text cells.
	#[serde(default)]
	pub format:      Option<JsonValue>,
	/// `currency`, `rate`, `inverted_rate`, `published_at`, or the pivoted
	/// form `rate[currency=USD]` (one column per currency).
	#[serde(default)]
	pub maps_to:     Option<String>,
	#[serde(default)]
	pub required:    bool,
	#[serde(default)]
	pub on_unknown:  UnknownCurrencyPolicy,
	/// Free text for humans reading the seed.
	#[serde(default)]
	pub notes:       Option<String>,
}

/// Publication date read from a single metadata cell of each sheet, e.g.
/// BCV's `D5 = "Fecha Valor: 05/10/2026"`.
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct CellDateSpec {
	/// A1-style reference.
	pub cell:   String,
	/// strftime pattern applied to the whole cell text; literal text in
	/// the pattern must match (`"Fecha Valor: %d/%m/%Y"`).
	pub format: String,
}

/// Stop reading a sheet at the first row whose cell at `position` starts
/// with `prefix` (footers such as BCV's `NOTA:`).
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct StopWhen {
	pub position: usize,
	pub prefix:   String,
}

/// A redenomination that kept the currency code: rows dated before `before`
/// are quoted in the old unit, worth `divide_by` times less. Venezuela dropped
/// six zeros on 2021-10-01 and `VES` stayed, so no ISO code tells both apart.
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct Redenomination {
	/// First local date quoted in the new unit.
	pub before:    NaiveDate,
	#[serde(with = "rust_decimal::serde::str")]
	pub divide_by: Decimal,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct NativeSpec {
	#[serde(default)]
	pub format_label:      Option<String>,
	#[serde(default)]
	pub format_url:        Option<String>,
	#[serde(default)]
	pub notes:             Option<String>,
	#[serde(default)]
	pub container:         Container,
	/// `utf-8` (default) or `latin1` / `iso-8859-1`. Delimited only.
	#[serde(default = "default_encoding")]
	pub encoding:          String,
	/// Single-character delimiter. Delimited only.
	#[serde(default = "default_delimiter")]
	pub delimiter:         String,
	/// 1-based row holding the column headers.
	pub header_row:        usize,
	/// Rows to skip between the header row and the first data row.
	#[serde(default)]
	pub skip_rows:         usize,
	#[serde(default)]
	pub sheets:            SheetSelection,
	/// IANA timezone used to anchor date-only values. Default UTC.
	#[serde(default)]
	pub timezone:          Option<String>,
	#[serde(default)]
	pub published_at_cell: Option<CellDateSpec>,
	#[serde(default)]
	pub stop_when:         Option<StopWhen>,
	/// Rates are stored in the current unit; the original one stays in `raw`.
	#[serde(default)]
	pub redenominations:   Vec<Redenomination>,
	pub columns:           Vec<ColumnSpec>,
}

fn default_encoding() -> String {
	"utf-8".to_string()
}

fn default_delimiter() -> String {
	",".to_string()
}

/// Where a parsed column value goes.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Target {
	Currency,
	Rate,
	InvertedRate,
	PublishedAt,
	PivotRate(String),
}

fn parse_target(raw: &str) -> Option<Target> {
	match raw.trim() {
		"currency" => Some(Target::Currency),
		"rate" => Some(Target::Rate),
		"inverted_rate" => Some(Target::InvertedRate),
		"published_at" => Some(Target::PublishedAt),
		other => {
			let currency = other.strip_prefix("rate[currency=")?.strip_suffix(']')?.trim();
			(!currency.is_empty()).then(|| Target::PivotRate(currency.to_uppercase()))
		}
	}
}

/// Bytes → text for a delimited file's declared `encoding`.
type Decoder = fn(&[u8]) -> Result<String, String>;

impl NativeSpec {
	/// Parse and validate a spec. Errors are human-readable; they surface to
	/// admins when a seed row is malformed.
	pub fn from_jsonb(value: &JsonValue) -> Result<Self, String> {
		let spec: NativeSpec =
			serde_json::from_value(value.clone()).map_err(|error| format!("invalid spec: {error}"))?;
		spec.validate()?;
		Ok(spec)
	}

	fn validate(&self) -> Result<(), String> {
		if self.header_row == 0 {
			return Err("`header_row` is 1-based and must be >= 1".to_string());
		}
		if self.columns.is_empty() {
			return Err("`columns` must not be empty".to_string());
		}
		if self.container == Container::Delimited {
			self.delimiter_byte()?;
			self.decoder()?;
		}
		if let Some(tz) = &self.timezone {
			tz.parse::<Tz>().map_err(|_| format!("unknown timezone `{tz}`"))?;
		}
		if let Some(cell_spec) = &self.published_at_cell {
			parse_cell_ref(&cell_spec.cell).ok_or_else(|| format!("invalid cell reference `{}`", cell_spec.cell))?;
		}

		if self.redenominations.iter().any(|change| change.divide_by <= Decimal::ZERO) {
			return Err("`redenominations[].divide_by` must be > 0".to_string());
		}

		let mut targets = Vec::new();
		for column in &self.columns {
			if column.position == 0 {
				return Err("column `position` is 1-based and must be >= 1".to_string());
			}
			if let Some(raw) = &column.maps_to {
				let target = parse_target(raw).ok_or_else(|| format!("unknown `maps_to` `{raw}`"))?;
				let expected_type = match target {
					Target::Currency => ColumnType::CurrencyCode,
					Target::PublishedAt => ColumnType::Date,
					Target::Rate | Target::InvertedRate | Target::PivotRate(_) => ColumnType::Decimal,
				};
				if column.column_type != expected_type {
					return Err(format!(
						"column {} maps to `{raw}` but has type {:?}",
						column.position, column.column_type
					));
				}
				targets.push(target);
			}
		}

		let has_pivot = targets.iter().any(|target| matches!(target, Target::PivotRate(_)));
		let has_rate = targets.contains(&Target::Rate);
		let has_currency = targets.contains(&Target::Currency);
		if has_pivot && (has_rate || has_currency) {
			return Err("pivoted `rate[currency=…]` columns cannot be mixed with `rate`/`currency`".to_string());
		}
		let has_pair = has_rate && has_currency;
		if !(has_pivot || has_pair) {
			return Err("spec needs a `currency` + `rate` pair or pivoted `rate[currency=…]` columns".to_string());
		}
		if !targets.contains(&Target::PublishedAt) && self.published_at_cell.is_none() {
			return Err("spec needs a `published_at` column or `published_at_cell`".to_string());
		}
		Ok(())
	}

	fn delimiter_byte(&self) -> Result<u8, String> {
		let delimiter = if self.delimiter == "\\t" { "\t" } else { self.delimiter.as_str() };
		match delimiter.as_bytes() {
			[byte] => Ok(*byte),
			_ => Err(format!("`delimiter` must be one ASCII character, got `{}`", self.delimiter)),
		}
	}

	fn decoder(&self) -> Result<Decoder, String> {
		match self.encoding.to_ascii_lowercase().as_str() {
			"utf-8" | "utf8" => Ok(decode_utf8),
			"latin1" | "latin-1" | "iso-8859-1" => Ok(decode_latin1),
			other => Err(format!("unsupported `encoding` `{other}` (utf-8, latin1)")),
		}
	}

	/// How many old units make one current unit on a local date (1 = none).
	fn redenomination_factor(&self, date: NaiveDate) -> Decimal {
		self.redenominations.iter().filter(|change| date < change.before).map(|change| change.divide_by).product()
	}

	fn tz(&self) -> Tz {
		self.timezone.as_deref().and_then(|tz| tz.parse().ok()).unwrap_or(Tz::UTC)
	}
}

fn decode_utf8(bytes: &[u8]) -> Result<String, String> {
	let bytes = bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(bytes);
	String::from_utf8(bytes.to_vec()).map_err(|error| format!("file is not valid UTF-8: {error}"))
}

fn decode_latin1(bytes: &[u8]) -> Result<String, String> {
	// ISO-8859-1 maps every byte to the Unicode code point of the same value.
	Ok(bytes.iter().map(|&byte| byte as char).collect())
}



// =====================================================================
// Table model + loaders
// =====================================================================

#[derive(Debug, Clone, PartialEq)]
pub enum Cell {
	Empty,
	Text(String),
	/// Numeric spreadsheet cell. Converted to `Decimal` through Rust's
	/// shortest round-trip representation, which recovers exactly the
	/// digits the spreadsheet displays (the file itself stores IEEE doubles).
	Number(f64),
	DateTime(NaiveDateTime),
}

impl Cell {
	fn text(&self) -> String {
		match self {
			Cell::Empty => String::new(),
			Cell::Text(text) => text.trim().to_string(),
			Cell::Number(number) => number.to_string(),
			Cell::DateTime(datetime) => datetime.to_string(),
		}
	}

	pub fn is_empty(&self) -> bool {
		match self {
			Cell::Empty => true,
			Cell::Text(text) => text.trim().is_empty(),
			_ => false,
		}
	}
}

#[derive(Debug, Clone)]
pub struct Sheet {
	/// Worksheet name; empty for delimited files.
	pub name: String,
	/// Absolute grid: `rows[0][0]` is cell A1.
	pub rows: Vec<Vec<Cell>>,
}

impl Sheet {
	fn cell(&self, row_index: usize, column_index: usize) -> &Cell {
		self.rows
			.get(row_index)
			.and_then(|row| row.get(column_index))
			.unwrap_or(&Cell::Empty)
	}

	fn label(&self) -> Option<String> {
		(!self.name.is_empty()).then(|| self.name.clone())
	}
}

/// Decode the raw file bytes into sheets according to the spec.
pub fn load_table(spec: &NativeSpec, bytes: &[u8]) -> Result<Vec<Sheet>, String> {
	match spec.container {
		Container::Delimited => load_delimited(spec, bytes).map(|sheet| vec![sheet]),
		Container::Spreadsheet => load_spreadsheet(spec, bytes),
	}
}

fn load_delimited(spec: &NativeSpec, bytes: &[u8]) -> Result<Sheet, String> {
	let text = (spec.decoder()?)(bytes)?;
	let mut reader = csv::ReaderBuilder::new()
		.has_headers(false)
		.flexible(true)
		.delimiter(spec.delimiter_byte()?)
		.from_reader(text.as_bytes());

	let mut rows = Vec::new();
	for record in reader.records() {
		let record = record.map_err(|error| format!("malformed delimited file: {error}"))?;
		rows.push(
			record
				.iter()
				.map(|field| if field.trim().is_empty() { Cell::Empty } else { Cell::Text(field.to_string()) })
				.collect(),
		);
	}
	Ok(Sheet { name: String::new(), rows })
}

fn load_spreadsheet(spec: &NativeSpec, bytes: &[u8]) -> Result<Vec<Sheet>, String> {
	let mut workbook = open_workbook_auto_from_rs(Cursor::new(bytes.to_vec()))
		.map_err(|error| format!("not a readable spreadsheet: {error}"))?;

	let mut names = workbook.sheet_names();
	if spec.sheets == SheetSelection::First {
		names.truncate(1);
	}

	let mut sheets = Vec::with_capacity(names.len());
	for name in names {
		let range = workbook
			.worksheet_range(&name)
			.map_err(|error| format!("cannot read sheet `{name}`: {error}"))?;

		// `calamine` ranges start at the first used cell; re-anchor to A1 so
		// spec positions are absolute.
		let (row_offset, column_offset) = range
			.start()
			.map(|(row, column)| (row as usize, column as usize))
			.unwrap_or((0, 0));
		let mut rows: Vec<Vec<Cell>> = vec![Vec::new(); row_offset];
		for source_row in range.rows() {
			let mut row = vec![Cell::Empty; column_offset];
			row.extend(source_row.iter().map(cell_from_data));
			rows.push(row);
		}
		sheets.push(Sheet { name, rows });
	}
	Ok(sheets)
}

fn cell_from_data(data: &Data) -> Cell {
	match data {
		Data::Empty | Data::Error(_) => Cell::Empty,
		Data::String(text) => Cell::Text(text.clone()),
		Data::Float(number) => Cell::Number(*number),
		Data::Int(number) => Cell::Number(*number as f64),
		Data::Bool(flag) => Cell::Text(flag.to_string()),
		Data::DateTime(_) | Data::DateTimeIso(_) => {
			data.as_datetime().map(Cell::DateTime).unwrap_or(Cell::Empty)
		}
		Data::DurationIso(text) => Cell::Text(text.clone()),
	}
}

/// `"D5"` → zero-based `(row 4, column 3)`.
fn parse_cell_ref(reference: &str) -> Option<(usize, usize)> {
	let reference = reference.trim().to_ascii_uppercase();
	let split = reference.find(|character: char| character.is_ascii_digit())?;
	let (letters, digits) = reference.split_at(split);
	if letters.is_empty() || !letters.chars().all(|character| character.is_ascii_uppercase()) {
		return None;
	}
	let column = letters
		.chars()
		.fold(0usize, |acc, character| acc * 26 + (character as usize - 'A' as usize + 1));
	let row: usize = digits.parse().ok()?;
	(row >= 1).then(|| (row - 1, column - 1))
}



// =====================================================================
// Header validation
// =====================================================================

/// Expected-vs-actual header diff, surfaced in the 400 problem+json.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct HeaderMismatch {
	pub sheet:      Option<String>,
	pub missing:    Vec<String>,
	pub unexpected: Vec<String>,
}

impl std::fmt::Display for HeaderMismatch {
	fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		write!(
			formatter,
			"header row does not match the format spec — missing: {:?}, unexpected: {:?}",
			self.missing, self.unexpected
		)?;
		if let Some(sheet) = &self.sheet {
			write!(formatter, " (sheet `{sheet}`)")?;
		}
		Ok(())
	}
}

fn normalise_header(text: &str) -> String {
	text.split_whitespace().collect::<Vec<_>>().join(" ").to_lowercase()
}

/// Compare every declared `source_name` with the header cell at its
/// position (whitespace- and case-insensitive).
pub fn validate_headers(spec: &NativeSpec, sheet: &Sheet) -> Result<(), HeaderMismatch> {
	let header_index = spec.header_row - 1;
	let mut missing = Vec::new();
	let mut unexpected = Vec::new();

	for column in &spec.columns {
		if column.source_name.trim().is_empty() {
			continue;
		}
		let actual = sheet.cell(header_index, column.position - 1).text();
		if normalise_header(&actual) != normalise_header(&column.source_name) {
			missing.push(column.source_name.clone());
			if !actual.is_empty() {
				unexpected.push(actual);
			}
		}
	}

	if missing.is_empty() {
		Ok(())
	} else {
		Err(HeaderMismatch { sheet: sheet.label(), missing, unexpected })
	}
}



// =====================================================================
// Row parsing
// =====================================================================

/// Inputs that come from the DB rather than the spec.
pub struct ParseContext<'a> {
	/// Currency codes the provider publishes (uppercase).
	pub known_currencies: &'a HashSet<String>,
	/// Stamped into each `RawRate.raw` for audit.
	pub version_label:    &'a str,
	/// Reference instant for the "date in the future" check.
	pub now:              DateTime<Utc>,
}

#[derive(Debug, Default)]
pub struct ParseOutput {
	pub rates:      Vec<RawRate>,
	pub errors:     Vec<RowError>,
	/// Non-empty data rows seen (before stop markers), including skipped
	/// and failed rows.
	pub rows_total: usize,
	/// Rows ignored because of `on_unknown = "skip"`.
	pub rows_skipped: usize,
	/// Rows that produced at least one error.
	pub rows_failed:  usize,
}

/// Parse every sheet. Never fails as a whole: problems are reported as
/// `RowError`s (sheet-level problems use `row_n = 0`).
pub fn parse_sheets(spec: &NativeSpec, sheets: &[Sheet], context: &ParseContext<'_>) -> ParseOutput {
	let mut output = ParseOutput::default();
	for sheet in sheets {
		parse_sheet(spec, sheet, context, &mut output);
	}
	output
}

fn sheet_error(sheet: &Sheet, message: String) -> RowError {
	RowError { sheet: sheet.label(), row_n: 0, column: None, value: None, message }
}

fn parse_sheet(spec: &NativeSpec, sheet: &Sheet, context: &ParseContext<'_>, output: &mut ParseOutput) {
	if let Err(mismatch) = validate_headers(spec, sheet) {
		output.errors.push(sheet_error(sheet, mismatch.to_string()));
		return;
	}

	let timezone = spec.tz();
	let sheet_published_at = match &spec.published_at_cell {
		Some(cell_spec) => {
			let (row, column) = parse_cell_ref(&cell_spec.cell).expect("validated in from_jsonb");
			let cell = sheet.cell(row, column);
			match parse_date_cell(cell, Some(&cell_spec.format), timezone) {
				Ok(published_at) => Some(published_at),
				Err(message) => {
					output.errors.push(sheet_error(
						sheet,
						format!("publication date cell {}: {message}", cell_spec.cell),
					));
					return;
				}
			}
		}
		None => None,
	};

	let first_data_row = spec.header_row + spec.skip_rows;
	for (row_index, row) in sheet.rows.iter().enumerate().skip(first_data_row) {
		if let Some(stop) = &spec.stop_when {
			let marker = sheet.cell(row_index, stop.position.saturating_sub(1)).text();
			if !stop.prefix.is_empty() && marker.starts_with(&stop.prefix) {
				break;
			}
		}
		if row.iter().all(Cell::is_empty) {
			continue;
		}
		output.rows_total += 1;

		match parse_row(spec, sheet, row_index, sheet_published_at, timezone, context) {
			RowOutcome::Rates(rates) => output.rates.extend(rates),
			RowOutcome::Skipped => output.rows_skipped += 1,
			RowOutcome::Failed(errors) => {
				output.rows_failed += 1;
				output.errors.extend(errors);
			}
		}
	}
}

enum RowOutcome {
	Rates(Vec<RawRate>),
	Skipped,
	Failed(Vec<RowError>),
}

fn parse_row(
	spec:               &NativeSpec,
	sheet:              &Sheet,
	row_index:          usize,
	sheet_published_at: Option<DateTime<Utc>>,
	timezone:           Tz,
	context:            &ParseContext<'_>,
) -> RowOutcome {
	let row_n = row_index + 1;
	let mut errors = Vec::new();
	let mut currency: Option<String> = None;
	let mut rate: Option<Decimal> = None;
	let mut inverted_rate: Option<Decimal> = None;
	let mut published_at = sheet_published_at;
	let mut pivot: Vec<(String, Decimal)> = Vec::new();

	let error_at = |column: &ColumnSpec, value: String, message: String| RowError {
		sheet: sheet.label(),
		row_n,
		column: Some(column_label(column)),
		value: (!value.is_empty()).then_some(value),
		message,
	};

	for column in &spec.columns {
		let cell = sheet.cell(row_index, column.position - 1);
		let target = column.maps_to.as_deref().and_then(parse_target);

		if cell.is_empty() {
			if column.required {
				errors.push(error_at(column, String::new(), "required value is empty".to_string()));
			}
			continue;
		}

		match column.column_type {
			ColumnType::Ignored | ColumnType::String => {}

			ColumnType::CurrencyCode => {
				let code = cell.text().to_uppercase();
				if !context.known_currencies.contains(&code) {
					match column.on_unknown {
						UnknownCurrencyPolicy::Skip => return RowOutcome::Skipped,
						UnknownCurrencyPolicy::Error => {
							errors.push(error_at(column, code, "currency not published by this provider".to_string()));
							continue;
						}
					}
				}
				currency = Some(code);
			}

			ColumnType::Date => {
				let format = column.format.as_ref().and_then(JsonValue::as_str);
				match parse_date_cell(cell, format, timezone) {
					Ok(value) => {
						if target == Some(Target::PublishedAt) {
							published_at = Some(value);
						}
					}
					Err(message) => errors.push(error_at(column, cell.text(), message)),
				}
			}

			ColumnType::Decimal => match parse_decimal_cell(cell, column.format.as_ref()) {
				Ok(value) => match target {
					Some(Target::Rate) => rate = Some(value),
					Some(Target::InvertedRate) => inverted_rate = Some(value),
					Some(Target::PivotRate(code)) => pivot.push((code, value)),
					_ => {}
				},
				Err(message) => errors.push(error_at(column, cell.text(), message)),
			},
		}
	}

	if !errors.is_empty() {
		return RowOutcome::Failed(errors);
	}

	let row_error = |message: &str| RowError {
		sheet: sheet.label(),
		row_n,
		column: None,
		value: None,
		message: message.to_string(),
	};

	let Some(published_at) = published_at else {
		return RowOutcome::Failed(vec![row_error("no publication date for this row")]);
	};

	let factor = spec.redenomination_factor(published_at.with_timezone(&timezone).date_naive());
	let raw = |currency: &str, original_rate: Decimal| {
		let mut raw = json!({
			"source": "native_import",
			"format_version": context.version_label,
			"sheet": sheet.label(),
			"row": row_n,
			"currency": currency,
		});
		if factor != Decimal::ONE {
			raw["original_rate"] = json!(original_rate.to_string());
			raw["redenomination_factor"] = json!(factor.to_string());
		}
		raw
	};

	let mut rates = Vec::new();
	if pivot.is_empty() {
		let (Some(currency), Some(rate)) = (currency, rate) else {
			return RowOutcome::Failed(vec![row_error("row has no currency/rate value")]);
		};
		let raw = raw(&currency, rate);
		let rate = rate / factor;
		rates.push(RawRate {
			trade_side: TradeSide::Mid,
			raw,
			source_hash: rate_source_hash(&currency, rate, published_at),
			currency,
			rate,
			inverted_rate: inverted_rate.map(|inverted| inverted * factor),
			published_at,
		});
	} else {
		for (code, rate) in pivot {
			if !context.known_currencies.contains(&code) {
				continue;
			}
			let raw = raw(&code, rate);
			let rate = rate / factor;
			rates.push(RawRate {
				trade_side: TradeSide::Mid,
				raw,
				source_hash: rate_source_hash(&code, rate, published_at),
				currency: code,
				rate,
				inverted_rate: None,
				published_at,
			});
		}
	}
	let invalid: Vec<RowError> = rates
		.iter()
		.filter_map(|rate| validate_rate(rate, context.now).err())
		.map(|message| row_error(&message))
		.collect();
	if invalid.is_empty() {
		RowOutcome::Rates(rates)
	} else {
		RowOutcome::Failed(invalid)
	}
}

fn column_label(column: &ColumnSpec) -> String {
	if column.source_name.trim().is_empty() {
		format!("#{}", column.position)
	} else {
		format!("#{} {}", column.position, column.source_name)
	}
}

/// Parse a date (or datetime) cell. Date-only values are anchored at
/// midnight in `timezone`.
fn parse_date_cell(cell: &Cell, format: Option<&str>, timezone: Tz) -> Result<DateTime<Utc>, String> {
	let naive = match cell {
		Cell::DateTime(datetime) => *datetime,
		Cell::Empty => return Err("empty date".to_string()),
		Cell::Number(_) => {
			return Err("numeric cell where a date was expected (format the column as date or text)".to_string())
		}
		Cell::Text(text) => {
			let text = text.trim();
			let format = format.unwrap_or("%Y-%m-%d");
			NaiveDateTime::parse_from_str(text, format)
				.or_else(|_| {
					NaiveDate::parse_from_str(text, format).map(|date| date.and_time(NaiveTime::MIN))
				})
				.map_err(|error| format!("date does not match `{format}`: {error}"))?
		}
	};

	timezone
		.from_local_datetime(&naive)
		.earliest()
		.map(|local| local.with_timezone(&Utc))
		.ok_or_else(|| format!("`{naive}` does not exist in {timezone}"))
}

/// Parse a decimal cell. Text cells honour `{"thousands": ".", "decimal": ","}`.
fn parse_decimal_cell(cell: &Cell, format: Option<&JsonValue>) -> Result<Decimal, String> {
	match cell {
		Cell::Number(number) => {
			if !number.is_finite() {
				return Err("non-finite number".to_string());
			}
			Decimal::from_str(&number.to_string()).map_err(|error| format!("invalid decimal: {error}"))
		}
		Cell::Text(text) => {
			let thousands = format.and_then(|f| f.get("thousands")).and_then(JsonValue::as_str).unwrap_or("");
			let decimal = format.and_then(|f| f.get("decimal")).and_then(JsonValue::as_str).unwrap_or(".");
			let mut normalised = text.trim().to_string();
			if !thousands.is_empty() {
				normalised = normalised.replace(thousands, "");
			}
			if decimal != "." {
				normalised = normalised.replace(decimal, ".");
			}
			Decimal::from_str(&normalised).map_err(|error| format!("invalid decimal: {error}"))
		}
		Cell::DateTime(_) => Err("date cell where a number was expected".to_string()),
		Cell::Empty => Err("empty value".to_string()),
	}
}



#[cfg(test)]
mod tests {
	use super::*;

	fn dec(value: &str) -> Decimal {
		Decimal::from_str(value).unwrap()
	}

	fn currencies(codes: &[&str]) -> HashSet<String> {
		codes.iter().map(|code| code.to_string()).collect()
	}

	/// BCV-shaped spec (same as the v1 seed): one sheet per day, rows per
	/// currency, publication date in D5, rate in the `Venta (ASK) Bs./M.E.`
	/// column.
	fn bcv_spec() -> NativeSpec {
		NativeSpec::from_jsonb(&json!({
			"container": "spreadsheet",
			"header_row": 9,
			"skip_rows": 1,
			"timezone": "America/Caracas",
			"published_at_cell": {"cell": "D5", "format": "Fecha Valor: %d/%m/%Y"},
			"stop_when": {"position": 2, "prefix": "NOTA"},
			"columns": [
				{"position": 2, "type": "currency_code", "maps_to": "currency", "required": true, "on_unknown": "skip"},
				{"position": 3, "source_name": "Moneda/País", "type": "string"},
				{"position": 4, "source_name": "Compra (BID)", "type": "ignored"},
				{"position": 5, "source_name": "Venta (ASK)", "type": "ignored"},
				{"position": 6, "source_name": "Compra (BID)", "type": "ignored"},
				{"position": 7, "source_name": "Venta (ASK)", "type": "decimal", "maps_to": "rate", "required": true}
			]
		}))
		.unwrap()
	}

	fn csv_spec(extra: JsonValue) -> NativeSpec {
		let mut spec = json!({
			"header_row": 2,
			"timezone": "America/Argentina/Buenos_Aires",
			"columns": [
				{"position": 1, "source_name": "Fecha", "type": "date", "format": "%d/%m/%Y", "maps_to": "published_at", "required": true},
				{"position": 2, "source_name": "Dólar", "type": "decimal", "format": {"thousands": ".", "decimal": ","}, "maps_to": "rate[currency=USD]"},
				{"position": 3, "source_name": "Euro", "type": "decimal", "format": {"thousands": ".", "decimal": ","}, "maps_to": "rate[currency=EUR]"}
			]
		});
		for (key, value) in extra.as_object().unwrap() {
			spec[key] = value.clone();
		}
		NativeSpec::from_jsonb(&spec).unwrap()
	}

	#[test]
	fn cell_refs_are_zero_based() {
		assert_eq!(parse_cell_ref("A1"), Some((0, 0)));
		assert_eq!(parse_cell_ref("d5"), Some((4, 3)));
		assert_eq!(parse_cell_ref("AA10"), Some((9, 26)));
		assert_eq!(parse_cell_ref("5D"), None);
		assert_eq!(parse_cell_ref("D0"), None);
	}

	#[test]
	fn spec_validation_rejects_incomplete_mappings() {
		let no_rate = json!({"header_row": 1, "columns": [
			{"position": 1, "type": "date", "maps_to": "published_at"},
			{"position": 2, "type": "currency_code", "maps_to": "currency"}
		]});
		assert!(NativeSpec::from_jsonb(&no_rate).unwrap_err().contains("currency` + `rate"));

		let no_date = json!({"header_row": 1, "columns": [
			{"position": 1, "type": "decimal", "maps_to": "rate[currency=USD]"}
		]});
		assert!(NativeSpec::from_jsonb(&no_date).unwrap_err().contains("published_at"));

		let wrong_type = json!({"header_row": 1, "columns": [
			{"position": 1, "type": "string", "maps_to": "published_at"}
		]});
		assert!(NativeSpec::from_jsonb(&wrong_type).unwrap_err().contains("type"));

		let bad_delimiter = json!({"header_row": 1, "delimiter": ";;", "columns": [
			{"position": 1, "type": "date", "maps_to": "published_at"},
			{"position": 2, "type": "decimal", "maps_to": "rate[currency=USD]"}
		]});
		assert!(NativeSpec::from_jsonb(&bad_delimiter).unwrap_err().contains("delimiter"));
	}

	#[test]
	fn pivoted_latin1_csv_with_preamble() {
		let spec = csv_spec(json!({"encoding": "latin1", "delimiter": ";"}));
		// "Dólar" in Latin-1 is 0xF3; first row is a title preamble.
		let mut bytes = b"Cotizaciones historicas;;\nFecha;D".to_vec();
		bytes.push(0xF3);
		bytes.extend_from_slice(b"lar;Euro\n02/01/2025;1.032,50;1.070,25\n\n03/01/2025;1.033,00;\n");

		let sheets = load_table(&spec, &bytes).unwrap();
		validate_headers(&spec, &sheets[0]).unwrap();
		let known = currencies(&["USD", "EUR"]);
		let output = parse_sheets(&spec, &sheets, &ParseContext { known_currencies: &known, version_label: "v1", now: Utc::now() });

		assert!(output.errors.is_empty(), "{:?}", output.errors);
		assert_eq!(output.rows_total, 2, "blank line skipped");
		let values: Vec<(String, Decimal)> =
			output.rates.iter().map(|rate| (rate.currency.clone(), rate.rate)).collect();
		assert_eq!(
			values,
			vec![
				("USD".to_string(), dec("1032.50")),
				("EUR".to_string(), dec("1070.25")),
				("USD".to_string(), dec("1033.00")),
			]
		);
		// Midnight Buenos Aires (UTC-3).
		assert_eq!(output.rates[0].published_at.to_rfc3339(), "2025-01-02T03:00:00+00:00");
	}

	#[test]
	fn header_mismatch_reports_missing_and_unexpected() {
		let spec = csv_spec(json!({}));
		let sheets = load_table(&spec, b"title\nFecha,Dolar Oficial,Euro\n").unwrap();
		let mismatch = validate_headers(&spec, &sheets[0]).unwrap_err();
		assert_eq!(mismatch.missing, vec!["Dólar".to_string()]);
		assert_eq!(mismatch.unexpected, vec!["Dolar Oficial".to_string()]);
	}

	#[test]
	fn invalid_cells_become_row_errors() {
		let spec = csv_spec(json!({}));
		let sheets = load_table(&spec, b"t\nFecha,D\xC3\xB3lar,Euro\n2025-01-02,\"1.032,50\",\n02/01/2025,abc,\n").unwrap();
		let known = currencies(&["USD", "EUR"]);
		let output = parse_sheets(&spec, &sheets, &ParseContext { known_currencies: &known, version_label: "v1", now: Utc::now() });

		assert_eq!(output.rows_total, 2);
		assert!(output.rates.is_empty());
		assert_eq!(output.errors.len(), 2);
		assert_eq!(output.errors[0].row_n, 3);
		assert!(output.errors[0].message.contains("date does not match"));
		assert_eq!(output.errors[1].column.as_deref(), Some("#2 Dólar"));
		assert_eq!(output.errors[1].value.as_deref(), Some("abc"));
	}

	#[test]
	fn rates_before_a_redenomination_are_stored_in_the_current_unit() {
		let change = json!({"redenominations": [{"before": "2025-01-03", "divide_by": "1000000"}]});
		let spec = csv_spec(change);
		let bytes = "t\nFecha,Dólar,Euro\n02/01/2025,\"4.138.617,5603\",\n03/01/2025,\"4,18178183\",\n";
		let sheets = load_table(&spec, bytes.as_bytes()).unwrap();
		let known = currencies(&["USD"]);
		let output = parse_sheets(&spec, &sheets, &ParseContext { known_currencies: &known, version_label: "v2", now: Utc::now() });

		assert!(output.errors.is_empty(), "{:?}", output.errors);
		let [old, new] = output.rates.as_slice() else { panic!("two rates") };
		assert_eq!(old.rate, dec("4.1386175603"));
		assert_eq!(old.raw["original_rate"], "4138617.5603");
		assert_eq!(old.raw["redenomination_factor"], "1000000");
		assert!(old.source_hash.contains("4.1386175603"), "{}", old.source_hash);
		assert_eq!(new.rate, dec("4.18178183"));
		assert!(new.raw.get("original_rate").is_none());

		let zero = json!({"header_row": 1, "redenominations": [{"before": "2021-10-01", "divide_by": "0"}], "columns": [
			{"position": 1, "type": "date", "maps_to": "published_at"},
			{"position": 2, "type": "decimal", "maps_to": "rate[currency=USD]"}
		]});
		assert!(NativeSpec::from_jsonb(&zero).unwrap_err().contains("divide_by"));
	}

	#[test]
	fn bcv_fixture_workbook() {
		let bytes = std::fs::read("tests/fixtures/bcv/historical/v1/2_1_2d26_smc.xls").unwrap();
		let spec = bcv_spec();
		let sheets = load_table(&spec, &bytes).unwrap();
		assert_eq!(sheets.len(), 2);
		validate_headers(&spec, &sheets[0]).unwrap();

		let known = currencies(&["USD", "EUR", "CNY", "RUB", "TRY"]);
		let output = parse_sheets(&spec, &sheets, &ParseContext { known_currencies: &known, version_label: "v1", now: Utc::now() });
		assert!(output.errors.is_empty(), "{:?}", output.errors);
		assert_eq!(output.rates.len(), 10, "5 currencies × 2 sheets");
		assert!(output.rows_skipped > 0, "currencies outside the provider are skipped");

		let usd_monday = output
			.rates
			.iter()
			.find(|rate| rate.currency == "USD" && rate.published_at.to_rfc3339() == "2026-10-05T04:00:00+00:00")
			.expect("USD for fecha valor 05/10/2026");
		// Same figure the BCV homepage showed for that fecha valor.
		assert_eq!(usd_monday.rate, dec("871.3689"));

		let eur = output.rates.iter().find(|rate| rate.currency == "EUR" && rate.published_at == usd_monday.published_at).unwrap();
		assert_eq!(eur.rate, dec("981.17880877"));
	}

	#[test]
	fn missing_publication_cell_is_a_sheet_error() {
		let mut spec = bcv_spec();
		spec.published_at_cell = Some(CellDateSpec { cell: "A1".to_string(), format: "Fecha Valor: %d/%m/%Y".to_string() });
		let bytes = std::fs::read("tests/fixtures/bcv/historical/v1/2_1_2d26_smc.xls").unwrap();
		let sheets = load_table(&spec, &bytes).unwrap();
		let known = currencies(&["USD"]);
		let output = parse_sheets(&spec, &sheets, &ParseContext { known_currencies: &known, version_label: "v1", now: Utc::now() });
		assert!(output.rates.is_empty());
		assert_eq!(output.errors.len(), 2);
		assert_eq!(output.errors[0].row_n, 0);
		assert_eq!(output.errors[0].sheet.as_deref(), Some("02102026"));
	}
}
