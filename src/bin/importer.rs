// src/bin/importer.rs
//
// Offline bulk importer (spec 08-importer "CLI offline"). Same engine as
// `POST /admin/providers/{code}/import`, without the HTTP upload limit —
// meant for large historical dumps run by an operator next to the DB.
//
//   cargo run --bin importer -- \
//       --provider ve_bcv --file ./historico.csv [--format csv] [--delimiter ,]
//
//   cargo run --bin importer -- \
//       --provider ve_bcv --file ./2_1_2d26_smc.xls --format native [--format-version v1]
//
// Add `--dry-run` to validate without writing rates. Connects with the same
// `DB_*` / `DB_URL` variables as the API. Prints the import summary as JSON
// and exits non-zero when the import failed.

use std::path::PathBuf;
use std::process::ExitCode;

use chrono_tz::Tz;
use dotenvy::dotenv;

use exchange_rate_api::config::{ProcessEnv, Reader};
use exchange_rate_api::db;
use exchange_rate_api::importer::{self, ImportFormat, ImportJob};
use exchange_rate_api::repository::bulk_imports_repo::{self, NewBulkImport, SYSTEM_USERS_ID};
use exchange_rate_api::repository::providers_repo;

const USAGE: &str = "Usage: importer --provider <code> --file <path> [--format csv|tsv|psv|txt|native] \
                     [--delimiter <char>] [--format-version v<N>] [--dry-run]";

#[derive(Debug, Default)]
struct Args {
	provider:       String,
	file:           PathBuf,
	format:         Option<String>,
	delimiter:      Option<String>,
	format_version: Option<String>,
	dry_run:        bool,
}

fn parse_args(raw: impl IntoIterator<Item = String>) -> Result<Args, String> {
	let mut args = Args::default();
	let mut provider = None;
	let mut file = None;
	let mut iter = raw.into_iter();
	while let Some(flag) = iter.next() {
		let mut value = |name: &str| iter.next().ok_or_else(|| format!("missing value for {name}"));
		match flag.as_str() {
			"--provider" => provider = Some(value("--provider")?),
			"--file" => file = Some(PathBuf::from(value("--file")?)),
			"--format" => args.format = Some(value("--format")?),
			"--delimiter" => args.delimiter = Some(value("--delimiter")?),
			"--format-version" => args.format_version = Some(value("--format-version")?),
			"--dry-run" => args.dry_run = true,
			"-h" | "--help" => return Err(USAGE.to_string()),
			other => return Err(format!("unknown argument `{other}`\n{USAGE}")),
		}
	}
	args.provider = provider.ok_or_else(|| format!("--provider is required\n{USAGE}"))?;
	args.file = file.ok_or_else(|| format!("--file is required\n{USAGE}"))?;
	Ok(args)
}

#[tokio::main]
async fn main() -> ExitCode {
	dotenv().ok();
	tracing_subscriber::fmt()
		.with_env_filter(
			tracing_subscriber::EnvFilter::try_from_default_env()
				.unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
		)
		.with_writer(std::io::stderr)
		.init();

	match run(std::env::args().skip(1)).await {
		Ok(success) => {
			if success {
				ExitCode::SUCCESS
			} else {
				ExitCode::FAILURE
			}
		}
		Err(message) => {
			eprintln!("{message}");
			ExitCode::from(2)
		}
	}
}

async fn run(raw_args: impl IntoIterator<Item = String>) -> Result<bool, String> {
	let args = parse_args(raw_args)?;

	// Only the database settings: the importer must not fail on API-only
	// variables it never uses.
	let mut reader = Reader::new(&ProcessEnv);
	let database = db::DatabaseConfig::read(&mut reader);
	reader.finish().map_err(|errors| errors.to_string())?;
	let database_url = database
		.url
		.clone()
		.ok_or("database not configured — set `DB_URL` or `DB_HOST`+`DB_USER`+`DB_NAME`")?;
	let pool = db::connect(&database, &database_url)
		.await
		.map_err(|error| format!("cannot connect to the database: {error}"))?;

	let provider = providers_repo::find_summary_by_code(&pool, &args.provider)
		.await
		.map_err(|error| format!("database error: {error}"))?
		.ok_or_else(|| format!("provider `{}` not found", args.provider))?;

	let filename = args
		.file
		.file_name()
		.map(|name| name.to_string_lossy().to_string())
		.ok_or("--file must point to a file")?;
	let format = match &args.format {
		Some(value) => ImportFormat::parse(value).ok_or_else(|| format!("unknown format `{value}`"))?,
		None => ImportFormat::from_filename(&filename)
			.ok_or_else(|| format!("cannot infer the format of `{filename}`; pass --format"))?,
	};
	let custom_delimiter = args
		.delimiter
		.as_deref()
		.map(|value| importer::parse_delimiter(value).ok_or_else(|| format!("invalid delimiter `{value}`")))
		.transpose()?;

	let native = if format == ImportFormat::Native {
		let (native, _) = importer::prepare_native(
				&pool,
				provider.providers_id,
				args.format_version.as_deref(),
				&args.file,
			)
			.await
			.map_err(|error| error.to_string())?;
		Some(native)
	} else {
		None
	};

	let bulk_imports_id = bulk_imports_repo::create(
		&pool,
		NewBulkImport {
			providers_id:            provider.providers_id,
			users_id:                SYSTEM_USERS_ID,
			filename:                &filename,
			format:                  format.as_db_value(),
			bulk_format_versions_id: native.as_ref().map(|native| native.bulk_format_versions_id),
			dry_run:                 args.dry_run,
		},
	)
	.await
	.map_err(|error| format!("cannot create import job: {error}"))?;

	let summary = importer::run_import(
			&pool,
			ImportJob {
				bulk_imports_id,
				providers_id: provider.providers_id,
				timezone: provider.timezone.parse::<Tz>().unwrap_or(Tz::UTC),
				format,
				delimiter: format.delimiter(custom_delimiter),
				native,
				dry_run: args.dry_run,
				path: args.file.clone(),
			},
		)
		.await;

	println!(
		"{}",
		serde_json::to_string_pretty(&summary).map_err(|error| format!("cannot encode summary: {error}"))?
	);
	Ok(summary.progress != "failed")
}

#[cfg(test)]
mod tests {
	use super::*;

	fn args(raw: &[&str]) -> Result<Args, String> {
		parse_args(raw.iter().map(|value| value.to_string()))
	}

	#[test]
	fn parses_all_flags() {
		let parsed = args(&[
			"--provider", "ve_bcv", "--file", "x.xls", "--format", "native", "--format-version", "v1", "--dry-run",
		])
		.unwrap();
		assert_eq!(parsed.provider, "ve_bcv");
		assert_eq!(parsed.file, PathBuf::from("x.xls"));
		assert_eq!(parsed.format.as_deref(), Some("native"));
		assert_eq!(parsed.format_version.as_deref(), Some("v1"));
		assert!(parsed.dry_run);
	}

	#[test]
	fn requires_provider_and_file() {
		assert!(args(&["--file", "x.csv"]).unwrap_err().contains("--provider"));
		assert!(args(&["--provider", "ve_bcv"]).unwrap_err().contains("--file"));
		assert!(args(&["--provider"]).unwrap_err().contains("missing value"));
		assert!(args(&["--bogus"]).unwrap_err().contains("unknown argument"));
	}
}
