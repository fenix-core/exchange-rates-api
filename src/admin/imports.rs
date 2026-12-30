// src/admin/imports.rs
//
// Bulk import endpoints (spec 08-importer):
//
//   POST /admin/providers/{code}/import   multipart/form-data
//     file=<binary>                       required
//     format=csv|tsv|psv|txt|native       optional — inferred from the
//                                         extension for the generic formats
//     delimiter=<char>                    only for format=txt
//     format_version=v{N}                 only for format=native (default:
//                                         current version)
//     dry_run=true|false                  validate without writing rates
//
//   GET  /admin/imports                   latest imports, without their errors
//   GET  /admin/imports/{id}              job status for polling
//   GET  /admin/import-formats            providers with a native format
//   GET  /admin/providers/{code}/history-files          files the source lists
//   POST /admin/providers/{code}/history-files/import   {"file", "dry_run"?}
//
// The last one downloads the file from the source instead of receiving it;
// everything after that is the same as an upload.
//
// The upload is spooled to a temp file (bounded memory), validated enough to
// reject obviously wrong files synchronously (unknown provider, bad format,
// native header mismatch → 4xx), then processed by a background task. The
// response is `202 Accepted` with the job id.

use std::collections::HashMap;
use std::path::{Path as FsPath, PathBuf};
use std::sync::Arc;

use axum::extract::{Multipart, Path, State};
use axum::http::StatusCode;
use axum::{Extension, Json};
use chrono_tz::Tz;
use serde::Deserialize;
use serde_json::{json, Value as JsonValue};
use sqlx::PgPool;
use tokio::io::AsyncWriteExt;
use tracing::{info, warn};
use uuid::Uuid;

use super::access::AdminPrincipal;
use super::MAX_UPLOAD_BYTES;
use crate::app_state::AppState;
use crate::error::{AppError, InternalContext};
use crate::importer::{self, ImportFormat, ImportJob, PrepareError};
use crate::providers::{ExchangeProvider, FetchContext, HistoryArchive, ProviderError};
use crate::repository::bulk_format_versions_repo;
use crate::repository::bulk_imports_repo::{self, NewBulkImport, SYSTEM_USERS_ID};
use crate::repository::providers_repo::{self, ProviderSummary};
use crate::scheduler::job::{accept_invalid_certs, build_fetch_context};
use crate::services::rate_service;

/// Rows of `GET /admin/imports`: enough for the whole BCV archive validated
/// and imported.
const MAX_LISTED_IMPORTS: i64 = 100;

/// Temp file removed when dropped — covers every early-return path and the
/// background task finishing.
struct SpooledUpload {
	path: PathBuf,
}

impl SpooledUpload {
	async fn create(directory: &FsPath) -> Result<(Self, tokio::fs::File), AppError> {
		tokio::fs::create_dir_all(directory)
			.await
			.internal("cannot create spool dir")?;
		let path = directory.join(format!("{}.upload", Uuid::new_v4()));
		let file = tokio::fs::File::create(&path)
			.await
			.internal("cannot create spool file")?;
		Ok((Self { path }, file))
	}

	fn path(&self) -> &FsPath {
		&self.path
	}
}

impl Drop for SpooledUpload {
	fn drop(&mut self) {
		if let Err(error) = std::fs::remove_file(&self.path)
			&& error.kind() != std::io::ErrorKind::NotFound
		{
			warn!(path = %self.path.display(), %error, "Failed to remove spooled upload.");
		}
	}
}

#[derive(Default)]
struct ImportForm {
	upload:         Option<(SpooledUpload, String)>,
	format:         Option<String>,
	delimiter:      Option<String>,
	format_version: Option<String>,
	dry_run:        bool,
}

fn invalid(problem_type: &'static str, detail: impl Into<String>) -> AppError {
	AppError::bad_request(problem_type, detail)
}

async fn read_form(mut multipart: Multipart, spool_dir: &FsPath) -> Result<ImportForm, AppError> {
	let mut form = ImportForm::default();
	while let Some(mut field) = multipart
		.next_field()
		.await
		.map_err(|error| invalid("invalid-multipart", error.to_string()))?
	{
		let name = field.name().unwrap_or_default().to_string();
		match name.as_str() {
			"file" => {
				let filename = field.file_name().unwrap_or("upload").to_string();
				let (spool, mut file) = SpooledUpload::create(spool_dir).await?;
				while let Some(chunk) = field
					.chunk()
					.await
					.map_err(|error| invalid("invalid-multipart", error.to_string()))?
				{
					file.write_all(&chunk)
						.await
						.internal("cannot write spool file")?;
				}
				file.flush()
					.await
					.internal("cannot flush spool file")?;
				form.upload = Some((spool, filename));
			}
			"format" | "delimiter" | "format_version" | "dry_run" => {
				let value = field
					.text()
					.await
					.map_err(|error| invalid("invalid-multipart", error.to_string()))?
					.trim()
					.to_string();
				match name.as_str() {
					"format" => form.format = Some(value),
					"delimiter" => form.delimiter = Some(value),
					"format_version" => form.format_version = Some(value),
					_ => {
						form.dry_run = match value.to_ascii_lowercase().as_str() {
							"true" | "1" | "yes" => true,
							"false" | "0" | "no" | "" => false,
							_ => return Err(invalid("invalid-field", format!("`dry_run` must be true/false, got `{value}`"))),
						}
					}
				}
			}
			_ => {}
		}
	}
	Ok(form)
}

fn pool(state: &AppState) -> Result<&PgPool, AppError> {
	state
		.pool
		.as_ref()
		.ok_or_else(|| AppError::internal("bulk import requires persistence, which is not configured"))
}

async fn find_provider(state: &AppState, code: &str) -> Result<ProviderSummary, AppError> {
	providers_repo::find_summary_by_code(pool(state)?, code)
		.await?
		.ok_or_else(|| AppError::NotFound(format!("provider `{code}` not found")))
}

pub async fn start_import_handler(
	State(state): State<AppState>,
	Extension(principal): Extension<AdminPrincipal>,
	Path(code): Path<String>,
	multipart: Multipart,
) -> Result<(StatusCode, Json<JsonValue>), AppError> {
	let provider = find_provider(&state, &code).await?;

	let form = read_form(multipart, &state.settings.import_spool_dir).await?;
	let (upload, filename) = form
		.upload
		.ok_or_else(|| invalid("missing-file", "multipart field `file` is required"))?;

	let format = match form.format.as_deref().filter(|value| !value.is_empty()) {
		Some(value) => ImportFormat::parse(value)
			.ok_or_else(|| invalid("invalid-format", format!("unknown format `{value}` (csv, tsv, psv, txt, native)")))?,
		None => ImportFormat::from_filename(&filename).ok_or_else(|| {
			invalid("invalid-format", format!("cannot infer the format of `{filename}`; pass `format`"))
		})?,
	};

	let custom_delimiter = match form.delimiter.as_deref().filter(|value| !value.is_empty()) {
		Some(_) if format != ImportFormat::Txt => {
			return Err(invalid("invalid-field", "`delimiter` only applies to format=txt"));
		}
		Some(value) => Some(
			importer::parse_delimiter(value)
				.ok_or_else(|| invalid("invalid-field", format!("invalid delimiter `{value}`")))?,
		),
		None => None,
	};
	if form.format_version.is_some() && format != ImportFormat::Native {
		return Err(invalid("invalid-field", "`format_version` only applies to format=native"));
	}

	let request = ImportRequest {
		upload,
		filename,
		format,
		delimiter: format.delimiter(custom_delimiter),
		format_version: form.format_version,
		dry_run: form.dry_run,
	};
	start_import(&state, &principal, provider, request).await
}

/// A file already on disk, ready to be checked and imported.
struct ImportRequest {
	upload:         SpooledUpload,
	filename:       String,
	format:         ImportFormat,
	delimiter:      u8,
	format_version: Option<String>,
	dry_run:        bool,
}

/// Check the file, record the job and run it in the background.
async fn start_import(
	state:     &AppState,
	principal: &AdminPrincipal,
	provider:  ProviderSummary,
	request:   ImportRequest,
) -> Result<(StatusCode, Json<JsonValue>), AppError> {
	let ImportRequest { upload, filename, format, delimiter, format_version, dry_run } = request;
	let pool = pool(state)?;

	let (native, rows_estimate) = if format == ImportFormat::Native {
		let (native, estimate) =
			importer::prepare_native(pool, provider.providers_id, format_version.as_deref(), upload.path())
				.await
				.map_err(prepare_error)?;
		(Some(native), Some(estimate))
	} else {
		(None, importer::estimate_delimited_rows(upload.path()).await)
	};

	let bulk_imports_id = bulk_imports_repo::create(
		pool,
		NewBulkImport {
			providers_id:            provider.providers_id,
			users_id:                SYSTEM_USERS_ID,
			filename:                &filename,
			format:                  format.as_db_value(),
			bulk_format_versions_id: native.as_ref().map(|native| native.bulk_format_versions_id),
			dry_run,
		},
	)
	.await?;

	info!(
		target: "audit", import = bulk_imports_id, provider = provider.code, filename, format = format.as_db_value(),
		dry_run, by = ?principal.users_id(), "import started"
	);

	let format_version = native.as_ref().map(|native| native.version_label.clone());
	let job = ImportJob {
		bulk_imports_id,
		providers_id: provider.providers_id,
		timezone: provider.timezone.parse::<Tz>().unwrap_or(Tz::UTC),
		format,
		delimiter,
		native,
		dry_run,
		path: upload.path().to_path_buf(),
	};
	let (task_state, task_pool, provider_code) = (state.clone(), pool.clone(), provider.code.clone());
	tokio::spawn(async move {
		// `upload` moves in so the temp file lives until the job is done.
		let _upload = upload;
		let summary = importer::run_import(&task_pool, job).await;
		// The file may correct the rate in force, not only old ones.
		if summary.rates_written > 0 {
			rate_service::invalidate_cache(&task_state.cache, &provider_code).await;
			rate_service::refresh_aggregates(&task_state, &provider_code).await;
		}
	});

	Ok((
		StatusCode::ACCEPTED,
		Json(json!({
			"data": {
				"import_id": bulk_imports_id,
				"status": "processing",
				"provider": provider.code,
				"format": format.as_db_value(),
				"format_version": format_version,
				"dry_run": dry_run,
				"rows_total_estimated": rows_estimate,
			},
			"meta": { "poll_url": format!("/admin/imports/{bulk_imports_id}") },
		})),
	))
}

/// Providers whose official files can be imported (`format=native`).
pub async fn list_import_formats(State(state): State<AppState>) -> Result<Json<JsonValue>, AppError> {
	let providers = bulk_format_versions_repo::list_importable(pool(&state)?).await?;
	let data: Vec<JsonValue> = providers
		.into_iter()
		.map(|provider| {
			let archive = state.provider_registry.get(&provider.code).is_some_and(|found| found.history_archive().is_some());
			json!({
				"provider": provider.code,
				"name": provider.name,
				"format_version": provider.version_label,
				"format_label": provider.format_label,
				"format_url": provider.format_url,
				"has_history_files": archive,
			})
		})
		.collect();
	Ok(Json(json!({ "data": data })))
}

/// The provider and the context to read its archive with.
async fn archive_source(state: &AppState, code: &str) -> Result<(Arc<dyn ExchangeProvider>, FetchContext), AppError> {
	let provider = state
		.provider_registry
		.get(code)
		.filter(|provider| provider.history_archive().is_some())
		.ok_or_else(|| AppError::NotFound(format!("provider `{code}` has no history files")))?;
	let ctx = FetchContext {
		accept_invalid_certs: accept_invalid_certs(state.pool.as_ref(), provider.as_ref(), code).await,
		..build_fetch_context(HashMap::new())
	};
	Ok((provider, ctx))
}

fn archive(provider: &dyn ExchangeProvider) -> Result<&dyn HistoryArchive, AppError> {
	provider.history_archive().ok_or_else(|| AppError::internal("provider lost its history archive"))
}

pub async fn list_history_files(
	State(state): State<AppState>,
	Path(code): Path<String>,
) -> Result<Json<JsonValue>, AppError> {
	let (provider, ctx) = archive_source(&state, &code).await?;
	let files = archive(provider.as_ref())?
		.list_files(&ctx)
		.await
		.map_err(|error| AppError::Upstream(format!("cannot list the history files of `{code}`: {error}")))?;
	Ok(Json(json!({ "data": files })))
}

#[derive(Debug, Deserialize)]
pub struct HistoryFileImport {
	file:    String,
	#[serde(default)]
	dry_run: bool,
}

/// Download one of the source's own files and import it.
pub async fn import_history_file(
	State(state): State<AppState>,
	Extension(principal): Extension<AdminPrincipal>,
	Path(code): Path<String>,
	Json(body): Json<HistoryFileImport>,
) -> Result<(StatusCode, Json<JsonValue>), AppError> {
	let provider = find_provider(&state, &code).await?;
	let (source, ctx) = archive_source(&state, &code).await?;
	let bytes = archive(source.as_ref())?
		.download_file(&body.file, MAX_UPLOAD_BYTES, &ctx)
		.await
		.map_err(|error| match error {
			ProviderError::NotFound => AppError::NotFound(format!("`{}` is not a history file of `{code}`", body.file)),
			other => AppError::Upstream(format!("cannot download `{}`: {other}", body.file)),
		})?;

	let (upload, mut file) = SpooledUpload::create(&state.settings.import_spool_dir).await?;
	file.write_all(&bytes).await.internal("cannot write spool file")?;
	file.flush().await.internal("cannot flush spool file")?;

	let request = ImportRequest {
		upload,
		filename: body.file,
		format: ImportFormat::Native,
		delimiter: ImportFormat::Native.delimiter(None),
		format_version: None,
		dry_run: body.dry_run,
	};
	start_import(&state, &principal, provider, request).await
}

pub async fn list_imports(State(state): State<AppState>) -> Result<Json<JsonValue>, AppError> {
	let imports = bulk_imports_repo::list_recent(pool(&state)?, MAX_LISTED_IMPORTS).await?;
	Ok(Json(json!({ "data": imports })))
}

fn prepare_error(error: PrepareError) -> AppError {
	match error {
		PrepareError::NoVersion => invalid("native-format-no-version", error.to_string()),
		PrepareError::VersionNotFound(_) => invalid("native-format-version-not-found", error.to_string()),
		PrepareError::Unreadable(_) => invalid("native-format-unreadable", error.to_string()),
		PrepareError::HeaderMismatch(ref mismatch) => AppError::BadRequest {
			problem_type: "native-format-header-mismatch",
			detail:       error.to_string(),
			extensions:   Some(json!({ "missing": mismatch.missing, "unexpected": mismatch.unexpected })),
		},
		PrepareError::InvalidSpec(_) => AppError::internal(format!("prepare bulk import: {error}")),
		PrepareError::Database(source) => AppError::internal_from("prepare bulk import", source),
	}
}

pub async fn get_import_handler(
	State(state): State<AppState>,
	Path(id): Path<String>,
) -> Result<Json<JsonValue>, AppError> {
	let pool = pool(&state)?;
	let not_found = || AppError::NotFound(format!("import `{id}` not found"));
	let bulk_imports_id: i64 = id.parse().map_err(|_| not_found())?;

	let row = bulk_imports_repo::find_by_id(pool, bulk_imports_id).await?.ok_or_else(not_found)?;
	Ok(Json(json!({
		"data": {
			"id": row.bulk_imports_id,
			"uuid": row.uuid,
			"providers_id": row.providers_id,
			"filename": row.filename,
			"format": row.format,
			"bulk_format_versions_id": row.bulk_format_versions_id,
			"dry_run": row.dry_run,
			"status": row.progress,
			"rows_total": row.rows_total,
			"rows_ok": row.rows_ok,
			"rows_err": row.rows_err,
			"rates_new": row.rates_new,
			"rates_changed": row.rates_changed,
			"rates_unchanged": row.rates_unchanged,
			"error_log": row.error_log,
			"change_log": row.change_log,
			"started_at": row.started_at,
			"ended_at": row.ended_at,
			"created_at": row.created_at,
		}
	})))
}
