// src/importer/mod.rs
//
// Bulk historical importer (spec 08-importer). Two input families:
//
//   * Generic delimited files (`csv` / `tsv` / `psv` / `txt`) with the
//     fixed `date,currency,rate[,inverted_rate]` schema. Streamed row by row
//     with `csv-async`, so multi-MB dumps never sit in memory.
//   * Provider-native files (`native`) — the official layout a central bank
//     publishes, described declaratively by a `bulk_format_versions` row and
//     interpreted by [`native_parser`].
//
// Both paths share validation (`validate_rate`), persistence
// (`rate_service::persist_rates` in `Upsert` mode, which also stamps the
// validity window) and the `bulk_imports` lifecycle. `run_import` is called
// from a spawned task by `POST /admin/providers/{code}/import` and inline by
// the offline CLI (`src/bin/importer.rs`).

pub mod native_parser;

#[cfg(test)]
mod integration_tests;

use std::collections::HashSet;
use std::path::PathBuf;
use std::str::FromStr;

use chrono::{DateTime, Duration, NaiveDate, NaiveTime, TimeZone, Utc};
use chrono_tz::Tz;
use rust_decimal::Decimal;
use serde::Serialize;
use serde_json::{json, Value as JsonValue};
use sqlx::PgPool;
use tokio_stream::StreamExt;
use tracing::{info, warn};

use crate::providers::{TradeSide, rate_source_hash, RawRate};
use crate::repository::bulk_imports_repo::ImportResult;
use crate::repository::{bulk_format_versions_repo, bulk_imports_repo, currencies_repo};
use crate::services::rate_service::{self, ReplacedRate, WriteMode};

use native_parser::{HeaderMismatch, NativeSpec, ParseContext};

/// Rows persisted per batch; progress is written to `bulk_imports` after
/// each batch so pollers see the job advance.
const BATCH_SIZE: usize = 500;

/// Errors kept in `bulk_imports.error_log`. Beyond this the log is
/// truncated (the counters stay exact).
const MAX_LOGGED_ERRORS: usize = 1000;

/// Replaced values kept in `bulk_imports.change_log`, same rule.
const MAX_LOGGED_CHANGES: usize = 1000;

/// How far in the future a publication date may be. Central banks publish
/// a rate for the next business day (BCV on Friday publishes Monday's
/// "fecha valor"), so a strict "no future dates" rule would reject real
/// data; a week covers long holiday weekends.
const MAX_FUTURE_DAYS: i64 = 7;



// =====================================================================
// Types
// =====================================================================

/// One rejected row (or, with `row_n = 0`, a whole sheet or a rate that could
/// not be saved).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RowError {
	#[serde(skip_serializing_if = "Option::is_none")]
	pub sheet:   Option<String>,
	pub row_n:   usize,
	#[serde(skip_serializing_if = "Option::is_none")]
	pub column:  Option<String>,
	#[serde(skip_serializing_if = "Option::is_none")]
	pub value:   Option<String>,
	pub message: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImportFormat {
	Csv,
	Tsv,
	Psv,
	Txt,
	Native,
}

impl ImportFormat {
	pub fn parse(value: &str) -> Option<Self> {
		match value.trim().to_ascii_lowercase().as_str() {
			"csv" => Some(Self::Csv),
			"tsv" => Some(Self::Tsv),
			"psv" => Some(Self::Psv),
			"txt" => Some(Self::Txt),
			"native" => Some(Self::Native),
			_ => None,
		}
	}

	/// Format implied by a filename extension (spec 08 "Detección").
	/// `native` is never inferred — it must be requested explicitly.
	pub fn from_filename(filename: &str) -> Option<Self> {
		let extension = filename.rsplit_once('.')?.1;
		match Self::parse(extension)? {
			Self::Native => None,
			format => Some(format),
		}
	}

	/// Wire form of the `import_format` Postgres enum.
	pub fn as_db_value(&self) -> &'static str {
		match self {
			Self::Csv => "csv",
			Self::Tsv => "tsv",
			Self::Psv => "psv",
			Self::Txt => "txt",
			Self::Native => "native",
		}
	}

	/// Delimiter for the generic formats. `txt` takes `custom` (default `,`).
	pub fn delimiter(&self, custom: Option<u8>) -> u8 {
		match self {
			Self::Csv | Self::Native => b',',
			Self::Tsv => b'\t',
			Self::Psv => b'|',
			Self::Txt => custom.unwrap_or(b','),
		}
	}
}

/// Parse a user-supplied delimiter (`","`, `";"`, `"\t"`, `"tab"`).
pub fn parse_delimiter(value: &str) -> Option<u8> {
	match value {
		"\\t" | "\t" | "tab" => Some(b'\t'),
		other => match other.as_bytes() {
			[byte] if byte.is_ascii() && !byte.is_ascii_alphanumeric() => Some(*byte),
			_ => None,
		},
	}
}

/// A resolved native format version.
#[derive(Debug, Clone)]
pub struct NativeFormat {
	pub bulk_format_versions_id: i64,
	pub version_label:           String,
	pub spec:                    NativeSpec,
}

/// Everything `run_import` needs. The file is read from `path`, which the
/// caller owns (the HTTP handler spools uploads to a temp file and deletes
/// it afterwards).
#[derive(Debug, Clone)]
pub struct ImportJob {
	pub bulk_imports_id: i64,
	pub providers_id:    i64,
	/// Provider country timezone — anchors date-only values of the generic
	/// format at local midnight.
	pub timezone:        Tz,
	pub format:          ImportFormat,
	pub delimiter:       u8,
	pub native:          Option<NativeFormat>,
	pub dry_run:         bool,
	pub path:            PathBuf,
}

#[derive(Debug, Clone, Serialize)]
pub struct ImportSummary {
	pub bulk_imports_id: i64,
	pub progress:        &'static str,
	pub dry_run:         bool,
	pub rows_total:      usize,
	pub rows_ok:         usize,
	pub rows_err:        usize,
	pub rows_skipped:    usize,
	/// Rows inserted or corrected in `rates` (0 on dry runs; identical
	/// re-imports also count 0).
	pub rates_written:   u32,
	/// Effect on `rates`, or the expected one on dry runs. `rates_changed`
	/// are overwritten with another value; `changes` has both values.
	pub rates_new:       u32,
	pub rates_changed:   u32,
	pub rates_unchanged: u32,
	/// Valid rates the database rejected, each one also in `errors`.
	pub rates_failed:    u32,
	pub changes:         Vec<ReplacedRate>,
	pub errors:          Vec<RowError>,
	pub errors_truncated: bool,
}

impl ImportSummary {
	fn new(job: &ImportJob) -> Self {
		Self {
			bulk_imports_id: job.bulk_imports_id,
			progress:        "processing",
			dry_run:         job.dry_run,
			rows_total:      0,
			rows_ok:         0,
			rows_err:        0,
			rows_skipped:    0,
			rates_written:   0,
			rates_new:       0,
			rates_changed:   0,
			rates_unchanged: 0,
			rates_failed:    0,
			changes:         Vec::new(),
			errors:          Vec::new(),
			errors_truncated: false,
		}
	}

	fn push_errors(&mut self, errors: impl IntoIterator<Item = RowError>) {
		for error in errors {
			if self.errors.len() < MAX_LOGGED_ERRORS {
				self.errors.push(error);
			} else {
				self.errors_truncated = true;
			}
		}
	}

	/// Terminal state per the `import_progress` enum contract: `completed`
	/// = nothing failed, `failed` = nothing usable, `partial` otherwise. A
	/// skipped sheet has no failed rows, only its error: without looking at
	/// both, a day would be lost with the job marked as completed. Rows that
	/// parse are not usable either when none of their rates could be saved.
	fn finalise(&mut self, fatal: bool) {
		let has_errors = self.rows_err > 0 || !self.errors.is_empty();
		let none_saved = self.rates_failed > 0 && self.rates_new + self.rates_changed + self.rates_unchanged == 0;
		self.progress = if fatal || none_saved || (self.rows_ok == 0 && has_errors) {
			"failed"
		} else if has_errors {
			"partial"
		} else {
			"completed"
		};
	}

	fn change_log(&self) -> Option<JsonValue> {
		(!self.changes.is_empty()).then(|| {
			json!({
				"changes": self.changes,
				"truncated": to_u32(self.changes.len()) < self.rates_changed,
			})
		})
	}

	fn error_log(&self) -> Option<JsonValue> {
		(!self.errors.is_empty() || self.rows_skipped > 0).then(|| {
			json!({
				"errors": self.errors,
				"truncated": self.errors_truncated,
				"rows_skipped": self.rows_skipped,
			})
		})
	}
}



// =====================================================================
// Native format resolution (shared by the HTTP dispatcher and the CLI)
// =====================================================================

/// Why a native upload was rejected before a job was created. The HTTP
/// layer maps each variant to a `400 problem+json` type.
#[derive(Debug)]
pub enum PrepareError {
	/// Provider has no current (non-deprecated) format version.
	NoVersion,
	/// Explicit `format_version` does not exist for the provider.
	VersionNotFound(String),
	/// The stored spec is malformed — an operator problem, not the user's.
	InvalidSpec(String),
	/// The file cannot be decoded with the spec's container / encoding.
	Unreadable(String),
	HeaderMismatch(HeaderMismatch),
	Database(sqlx::Error),
}

impl std::fmt::Display for PrepareError {
	fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		match self {
			Self::NoVersion => write!(formatter, "provider has no active native format version"),
			Self::VersionNotFound(label) => write!(formatter, "native format version `{label}` not found for this provider"),
			Self::InvalidSpec(message) => write!(formatter, "stored native format spec is invalid: {message}"),
			Self::Unreadable(message) => write!(formatter, "file does not match the native format container: {message}"),
			Self::HeaderMismatch(mismatch) => write!(formatter, "{mismatch}"),
			Self::Database(error) => write!(formatter, "database error: {error}"),
		}
	}
}

/// Resolve the format version (explicit `version_label`, or the current
/// one), then decode the file and validate the first sheet's headers so the
/// caller can reject a wrong file synchronously. Returns the resolved
/// format and an estimate of the data rows.
pub async fn prepare_native(
	pool:          &PgPool,
	providers_id:  i64,
	version_label: Option<&str>,
	path:          &std::path::Path,
) -> Result<(NativeFormat, usize), PrepareError> {
	let row = match version_label {
		Some(label) => bulk_format_versions_repo::find_by_label(pool, providers_id, label)
			.await
			.map_err(PrepareError::Database)?
			.ok_or_else(|| PrepareError::VersionNotFound(label.to_string()))?,
		None => bulk_format_versions_repo::find_current(pool, providers_id)
			.await
			.map_err(PrepareError::Database)?
			.ok_or(PrepareError::NoVersion)?,
	};
	let spec = NativeSpec::from_jsonb(&row.spec).map_err(PrepareError::InvalidSpec)?;

	let bytes = tokio::fs::read(path)
		.await
		.map_err(|error| PrepareError::Unreadable(format!("cannot read upload: {error}")))?;
	let sheets = native_parser::load_table(&spec, &bytes).map_err(PrepareError::Unreadable)?;
	let first = sheets
		.first()
		.ok_or_else(|| PrepareError::Unreadable("file has no sheets".to_string()))?;
	native_parser::validate_headers(&spec, first).map_err(PrepareError::HeaderMismatch)?;

	let first_data_row = spec.header_row + spec.skip_rows;
	let estimate = sheets
		.iter()
		.map(|sheet| sheet.rows.iter().skip(first_data_row).filter(|row| !row.iter().all(native_parser::Cell::is_empty)).count())
		.sum();

	Ok((
		NativeFormat {
			bulk_format_versions_id: row.bulk_format_versions_id,
			version_label: row.version_label,
			spec,
		},
		estimate,
	))
}

/// Rough row count of a delimited file (newlines minus the header) for the
/// `rows_total_estimated` field. Comments and blank lines are included.
pub async fn estimate_delimited_rows(path: &std::path::Path) -> Option<usize> {
	let bytes = tokio::fs::read(path).await.ok()?;
	let lines = bytecount_newlines(&bytes) + usize::from(!bytes.ends_with(b"\n") && !bytes.is_empty());
	Some(lines.saturating_sub(1))
}

fn bytecount_newlines(bytes: &[u8]) -> usize {
	bytes.iter().filter(|&&byte| byte == b'\n').count()
}



// =====================================================================
// Shared validation
// =====================================================================

/// Row-level rules from spec 08 "Validaciones por fila" that do not need
/// the DB: positive rate (and inverse), publication not too far ahead.
pub fn validate_rate(rate: &RawRate, now: DateTime<Utc>) -> Result<(), String> {
	if rate.rate <= Decimal::ZERO {
		return Err(format!("rate must be > 0 (got {})", rate.rate));
	}
	if rate.inverted_rate.is_some_and(|inverted| inverted <= Decimal::ZERO) {
		return Err("inverted_rate must be > 0 when present".to_string());
	}
	if rate.published_at > now + Duration::days(MAX_FUTURE_DAYS) {
		return Err(format!(
			"publication date {} is more than {MAX_FUTURE_DAYS} days in the future",
			rate.published_at.to_rfc3339()
		));
	}
	Ok(())
}



// =====================================================================
// Orchestration
// =====================================================================

/// Run one import end to end and record its lifecycle in `bulk_imports`.
/// Never panics; DB errors while recording progress are logged.
pub async fn run_import(pool: &PgPool, job: ImportJob) -> ImportSummary {
	let mut summary = ImportSummary::new(&job);

	if let Err(error) = bulk_imports_repo::mark_processing(pool, job.bulk_imports_id, None).await {
		warn!(bulk_imports_id = job.bulk_imports_id, %error, "Failed to mark import as processing.");
	}

	let known_currencies = match currencies_repo::list_codes_for_provider(pool, job.providers_id).await {
		Ok(codes) => codes,
		Err(error) => {
			summary.push_errors([fatal_error(format!("cannot load provider currencies: {error}"))]);
			return close(pool, &job, summary, true).await;
		}
	};

	let result = match &job.native {
		Some(native) => import_native(pool, &job, native, &known_currencies, &mut summary).await,
		None => import_generic(pool, &job, &known_currencies, &mut summary).await,
	};

	let fatal = match result {
		Ok(()) => false,
		Err(message) => {
			summary.push_errors([fatal_error(message)]);
			true
		}
	};
	close(pool, &job, summary, fatal).await
}

fn fatal_error(message: String) -> RowError {
	RowError { sheet: None, row_n: 0, column: None, value: None, message }
}

async fn close(pool: &PgPool, job: &ImportJob, mut summary: ImportSummary, fatal: bool) -> ImportSummary {
	summary.finalise(fatal);
	let result = bulk_imports_repo::finish(
		pool,
		job.bulk_imports_id,
		ImportResult {
			progress:        summary.progress,
			rows_total:      to_i32(summary.rows_total),
			rows_ok:         to_i32(summary.rows_ok),
			rows_err:        to_i32(summary.rows_err),
			rates_new:       to_i32(summary.rates_new as usize),
			rates_changed:   to_i32(summary.rates_changed as usize),
			rates_unchanged: to_i32(summary.rates_unchanged as usize),
			error_log:       summary.error_log(),
			change_log:      summary.change_log(),
		},
	)
	.await;
	if let Err(error) = result {
		warn!(bulk_imports_id = job.bulk_imports_id, %error, "Failed to record import result.");
	}
	info!(
		bulk_imports_id = job.bulk_imports_id,
		progress = summary.progress,
		rows_total = summary.rows_total,
		rows_ok = summary.rows_ok,
		rows_err = summary.rows_err,
		rates_written = summary.rates_written,
		rates_changed = summary.rates_changed,
		rates_failed = summary.rates_failed,
		dry_run = summary.dry_run,
		"Bulk import finished."
	);
	summary
}

fn to_i32(value: usize) -> i32 {
	i32::try_from(value).unwrap_or(i32::MAX)
}

fn to_u32(value: usize) -> u32 {
	u32::try_from(value).unwrap_or(u32::MAX)
}

/// Persist one batch (or, on dry runs, compare it with what is stored) and
/// publish progress.
async fn flush(pool: &PgPool, job: &ImportJob, batch: &mut Vec<RawRate>, summary: &mut ImportSummary) -> Result<(), String> {
	if !batch.is_empty() {
		let mode = if job.dry_run { WriteMode::Preview } else { WriteMode::Upsert };
		let mut outcome = rate_service::persist_rates(pool, job.providers_id, batch, mode)
			.await
			.map_err(|error| format!("database error persisting rates: {error}"))?;
		summary.rates_written += outcome.written;
		summary.rates_new += outcome.new;
		summary.rates_changed += to_u32(outcome.changes.len());
		summary.rates_unchanged += outcome.unchanged;
		summary.rates_failed += to_u32(outcome.failures.len());
		summary.push_errors(outcome.failures.into_iter().map(|failure| RowError {
			sheet:   None,
			row_n:   0,
			column:  None,
			value:   Some(failure.rate.normalize().to_string()),
			message: format!("the database rejected the {} rate of {}", failure.currency, failure.value_date),
		}));
		outcome.changes.truncate(MAX_LOGGED_CHANGES - summary.changes.len());
		summary.changes.append(&mut outcome.changes);
	}
	batch.clear();
	if let Err(error) =
		bulk_imports_repo::update_progress(pool, job.bulk_imports_id, to_i32(summary.rows_ok), to_i32(summary.rows_err)).await
	{
		warn!(bulk_imports_id = job.bulk_imports_id, %error, "Failed to update import progress.");
	}
	Ok(())
}



// =====================================================================
// Native path
// =====================================================================

async fn import_native(
	pool:             &PgPool,
	job:              &ImportJob,
	native:           &NativeFormat,
	known_currencies: &HashSet<String>,
	summary:          &mut ImportSummary,
) -> Result<(), String> {
	let bytes = tokio::fs::read(&job.path)
		.await
		.map_err(|error| format!("cannot read upload: {error}"))?;
	let sheets = native_parser::load_table(&native.spec, &bytes)?;

	let context = ParseContext {
		known_currencies,
		version_label: &native.version_label,
		now: Utc::now(),
	};
	let output = native_parser::parse_sheets(&native.spec, &sheets, &context);

	summary.rows_total = output.rows_total;
	summary.rows_skipped = output.rows_skipped;
	summary.rows_err = output.rows_failed;
	summary.rows_ok = output.rows_total - output.rows_failed - output.rows_skipped;
	summary.push_errors(output.errors);

	for chunk in output.rates.chunks(BATCH_SIZE) {
		flush(pool, job, &mut chunk.to_vec(), summary).await?;
	}
	if output.rates.is_empty() {
		flush(pool, job, &mut Vec::new(), summary).await?;
	}
	Ok(())
}



// =====================================================================
// Generic path (streaming)
// =====================================================================

/// Column indexes of the generic schema, resolved from the header row.
struct GenericColumns {
	date:          usize,
	currency:      usize,
	rate:          usize,
	inverted_rate: Option<usize>,
}

impl GenericColumns {
	fn from_headers(headers: &csv_async::StringRecord) -> Result<Self, String> {
		let find = |name: &str| headers.iter().position(|header| header.trim().eq_ignore_ascii_case(name));
		let missing: Vec<&str> = ["date", "currency", "rate"].into_iter().filter(|name| find(name).is_none()).collect();
		if !missing.is_empty() {
			return Err(format!(
				"header row is missing required column(s) {missing:?}; expected `date,currency,rate[,inverted_rate]`"
			));
		}
		Ok(Self {
			date:          find("date").unwrap(),
			currency:      find("currency").unwrap(),
			rate:          find("rate").unwrap(),
			inverted_rate: find("inverted_rate"),
		})
	}
}

async fn import_generic(
	pool:             &PgPool,
	job:              &ImportJob,
	known_currencies: &HashSet<String>,
	summary:          &mut ImportSummary,
) -> Result<(), String> {
	let file = tokio::fs::File::open(&job.path)
		.await
		.map_err(|error| format!("cannot open upload: {error}"))?;
	let mut reader = csv_async::AsyncReaderBuilder::new()
		.delimiter(job.delimiter)
		.has_headers(true)
		.comment(Some(b'#'))
		.flexible(true)
		.trim(csv_async::Trim::All)
		.create_reader(file);

	let headers = reader
		.headers()
		.await
		.map_err(|error| format!("cannot read header row: {error}"))?
		.clone();
	let columns = GenericColumns::from_headers(&headers)?;

	let now = Utc::now();
	let mut batch: Vec<RawRate> = Vec::with_capacity(BATCH_SIZE);
	let mut records = reader.records();
	while let Some(record) = records.next().await {
		let record = match record {
			Ok(record) => record,
			Err(error) => {
				summary.rows_total += 1;
				summary.rows_err += 1;
				summary.push_errors([RowError {
					sheet: None,
					row_n: error.position().map_or(0, |position| position.line() as usize),
					column: None,
					value: None,
					message: format!("malformed record: {error}"),
				}]);
				continue;
			}
		};
		if record.iter().all(|field| field.is_empty()) {
			continue;
		}
		summary.rows_total += 1;
		let row_n = record.position().map_or(0, |position| position.line() as usize);

		match parse_generic_row(&record, &columns, row_n, job.timezone, known_currencies, now) {
			Ok(rate) => {
				summary.rows_ok += 1;
				batch.push(rate);
				if batch.len() >= BATCH_SIZE {
					flush(pool, job, &mut batch, summary).await?;
				}
			}
			Err(error) => {
				summary.rows_err += 1;
				summary.push_errors([error]);
			}
		}
	}
	flush(pool, job, &mut batch, summary).await
}

fn parse_generic_row(
	record:           &csv_async::StringRecord,
	columns:          &GenericColumns,
	row_n:            usize,
	timezone:         Tz,
	known_currencies: &HashSet<String>,
	now:              DateTime<Utc>,
) -> Result<RawRate, RowError> {
	let field = |index: usize| record.get(index).unwrap_or("").trim();
	let error = |column: &str, value: &str, message: String| RowError {
		sheet: None,
		row_n,
		column: Some(column.to_string()),
		value: (!value.is_empty()).then(|| value.to_string()),
		message,
	};

	let date_text = field(columns.date);
	let published_at = parse_generic_date(date_text, timezone)
		.ok_or_else(|| error("date", date_text, "invalid date (expected YYYY-MM-DD or RFC 3339)".to_string()))?;

	let currency = field(columns.currency).to_uppercase();
	if !known_currencies.contains(&currency) {
		return Err(error("currency", &currency, "currency not published by this provider".to_string()));
	}

	let rate_text = field(columns.rate);
	let rate = Decimal::from_str(rate_text).map_err(|_| error("rate", rate_text, "invalid decimal".to_string()))?;

	let inverted_rate = match columns.inverted_rate.map(field).filter(|text| !text.is_empty()) {
		Some(text) => Some(
			Decimal::from_str(text).map_err(|_| error("inverted_rate", text, "invalid decimal".to_string()))?,
		),
		None => None,
	};

	let raw_rate = RawRate {
		trade_side: TradeSide::Mid,
		source_hash: rate_source_hash(&currency, rate, published_at),
		raw: json!({ "source": "generic_import", "row": row_n }),
		currency,
		rate,
		inverted_rate,
		published_at,
	};
	validate_rate(&raw_rate, now).map_err(|message| RowError {
		sheet: None,
		row_n,
		column: None,
		value: None,
		message,
	})?;
	Ok(raw_rate)
}

/// `YYYY-MM-DD` (local midnight in `timezone`) or a full RFC 3339 instant.
fn parse_generic_date(text: &str, timezone: Tz) -> Option<DateTime<Utc>> {
	if let Ok(datetime) = DateTime::parse_from_rfc3339(text) {
		return Some(datetime.with_timezone(&Utc));
	}
	let date = NaiveDate::parse_from_str(text, "%Y-%m-%d").ok()?;
	timezone
		.from_local_datetime(&date.and_time(NaiveTime::MIN))
		.earliest()
		.map(|local| local.with_timezone(&Utc))
}



#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn format_detection_from_filename() {
		assert_eq!(ImportFormat::from_filename("history.CSV"), Some(ImportFormat::Csv));
		assert_eq!(ImportFormat::from_filename("a.b.tsv"), Some(ImportFormat::Tsv));
		assert_eq!(ImportFormat::from_filename("dump.psv"), Some(ImportFormat::Psv));
		assert_eq!(ImportFormat::from_filename("notes.txt"), Some(ImportFormat::Txt));
		assert_eq!(ImportFormat::from_filename("bcv.xls"), None);
		assert_eq!(ImportFormat::from_filename("x.native"), None, "native is never inferred");
		assert_eq!(ImportFormat::from_filename("noext"), None);
	}

	#[test]
	fn delimiters() {
		assert_eq!(ImportFormat::Tsv.delimiter(None), b'\t');
		assert_eq!(ImportFormat::Psv.delimiter(Some(b';')), b'|', "custom delimiter only applies to txt");
		assert_eq!(ImportFormat::Txt.delimiter(Some(b';')), b';');
		assert_eq!(parse_delimiter(";"), Some(b';'));
		assert_eq!(parse_delimiter("tab"), Some(b'\t'));
		assert_eq!(parse_delimiter("ab"), None);
		assert_eq!(parse_delimiter("a"), None);
	}

	#[test]
	fn generic_dates_anchor_at_local_midnight() {
		let caracas: Tz = "America/Caracas".parse().unwrap();
		assert_eq!(
			parse_generic_date("2026-09-28", caracas).unwrap().to_rfc3339(),
			"2026-09-28T04:00:00+00:00"
		);
		assert_eq!(
			parse_generic_date("2026-09-29T20:00:00Z", caracas).unwrap().to_rfc3339(),
			"2026-09-29T20:00:00+00:00"
		);
		assert!(parse_generic_date("28/09/2026", caracas).is_none());
	}

	#[test]
	fn validate_rate_rules() {
		let now = Utc::now();
		let base = RawRate {
			trade_side: TradeSide::Mid,
			currency: "USD".to_string(),
			rate: Decimal::ONE,
			inverted_rate: None,
			published_at: now,
			source_hash: String::new(),
			raw: JsonValue::Null,
		};
		assert!(validate_rate(&base, now).is_ok());
		assert!(validate_rate(&RawRate { rate: Decimal::ZERO, ..base.clone() }, now).is_err());
		assert!(validate_rate(&RawRate { inverted_rate: Some(-Decimal::ONE), ..base.clone() }, now).is_err());
		assert!(validate_rate(&RawRate { published_at: now + Duration::days(3), ..base.clone() }, now).is_ok());
		assert!(validate_rate(&RawRate { published_at: now + Duration::days(8), ..base }, now).is_err());
	}

	#[test]
	fn summary_progress_follows_enum_contract() {
		let job = ImportJob {
			bulk_imports_id: 1,
			providers_id: 1,
			timezone: Tz::UTC,
			format: ImportFormat::Csv,
			delimiter: b',',
			native: None,
			dry_run: false,
			path: PathBuf::new(),
		};
		let mut summary = ImportSummary::new(&job);
		summary.rows_ok = 3;
		summary.finalise(false);
		assert_eq!(summary.progress, "completed");

		summary.rows_err = 1;
		summary.finalise(false);
		assert_eq!(summary.progress, "partial");

		summary.rows_ok = 0;
		summary.finalise(false);
		assert_eq!(summary.progress, "failed");

		summary.rows_ok = 3;
		summary.rows_err = 0;
		summary.finalise(true);
		assert_eq!(summary.progress, "failed", "fatal errors always fail the job");
	}
}
