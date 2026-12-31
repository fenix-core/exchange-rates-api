// src/importer/integration_tests.rs
//
// `#[sqlx::test]` coverage for the bulk importer: native BCV workbook and
// generic CSV end to end (file → parser → `rates`), idempotent re-imports,
// corrections, dry runs, and the admin HTTP surface (auth, multipart,
// dispatcher errors, polling). Ignored by default — see
// `src/services/integration_tests.rs` for how to run them.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use chrono_tz::Tz;
use rust_decimal::Decimal;
use serde_json::{json, Value as JsonValue};
use sqlx::PgPool;

use super::{prepare_native, run_import, ImportFormat, ImportJob, PrepareError};
use crate::app_state::AppState;
use crate::repository::bulk_imports_repo::{self, NewBulkImport, SYSTEM_USERS_ID};
use crate::repository::providers_repo;
use crate::test_support::*;

const BCV_XLS: &str = "tests/fixtures/bcv/historical/v1/2_1_2d26_smc.xls";
const GENERIC_CSV: &str = "tests/fixtures/generic/ve_bcv_usd_eur.csv";
const ADMIN_TOKEN: &str = "test-admin-token-0123456789abcdef";

async fn bcv_id(pool: &PgPool) -> i64 {
	providers_repo::find_id_by_code(pool, BCV).await.unwrap().unwrap()
}

/// Create the `bulk_imports` row and build the job like the handler does.
async fn job(pool: &PgPool, path: &str, format: ImportFormat, dry_run: bool) -> ImportJob {
	job_for(pool, BCV, path, format, dry_run).await
}

async fn job_for(pool: &PgPool, provider: &str, path: &str, format: ImportFormat, dry_run: bool) -> ImportJob {
	let summary = providers_repo::find_summary_by_code(pool, provider).await.unwrap().unwrap();
	let providers_id = summary.providers_id;
	let native = if format == ImportFormat::Native {
		Some(prepare_native(pool, providers_id, None, path.as_ref()).await.unwrap().0)
	} else {
		None
	};
	let bulk_imports_id = bulk_imports_repo::create(
		pool,
		NewBulkImport {
			providers_id,
			users_id: SYSTEM_USERS_ID,
			filename: path,
			format: format.as_db_value(),
			bulk_format_versions_id: native.as_ref().map(|native| native.bulk_format_versions_id),
			dry_run,
		},
	)
	.await
	.unwrap();
	ImportJob {
		bulk_imports_id,
		providers_id,
		timezone: summary.timezone.parse::<Tz>().unwrap(),
		format,
		delimiter: format.delimiter(None),
		native,
		dry_run,
		path: PathBuf::from(path),
	}
}

/// Rate stored for a pair whose validity starts at `valid_from` (BCV: value
/// date 08:00 Caracas; immediate providers: the publication instant).
async fn stored_rate(pool: &PgPool, currency: &str, valid_from: &str) -> Option<Decimal> {
	stored_rate_for(pool, BCV, currency, valid_from).await
}

async fn stored_rate_for(pool: &PgPool, provider: &str, currency: &str, valid_from: &str) -> Option<Decimal> {
	sqlx::query_scalar(
		"SELECT r.rate FROM rates r
		 JOIN currencies c USING (currencies_id)
		 JOIN providers p USING (providers_id)
		 WHERE p.code = $1 AND c.code = $2 AND r.valid_from = $3::TIMESTAMPTZ",
	)
	.bind(provider)
	.bind(currency)
	.bind(valid_from)
	.fetch_optional(pool)
	.await
	.unwrap()
}



// =====================================================================
// Engine end to end
// =====================================================================

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires Postgres (DATABASE_URL)"]
async fn native_bcv_workbook_imports_and_reimport_is_idempotent(pool: PgPool) {
	let first = run_import(&pool, job(&pool, BCV_XLS, ImportFormat::Native, false).await).await;
	assert_eq!(first.progress, "completed", "{:?}", first.errors);
	assert_eq!(first.rates_written, 10, "5 currencies × 2 sheets");
	assert!(first.rows_skipped > 0);
	assert_eq!(first.rows_err, 0);

	assert_eq!(stored_rate(&pool, "USD", "2026-10-05T12:00:00Z").await, Some(dec("871.3689")));
	assert_eq!(stored_rate(&pool, "USD", "2026-10-02T12:00:00Z").await, Some(dec("866.5612")));
	// ADR 0013: "Fecha Valor 05/10" was published Friday 02/10 16:00 Caracas.
	let published: chrono::DateTime<chrono::Utc> = sqlx::query_scalar(
		"SELECT r.published_at FROM rates r JOIN currencies c USING (currencies_id)
		 WHERE c.code = 'USD' AND r.valid_from = '2026-10-05T12:00:00Z'",
	)
	.fetch_one(&pool)
	.await
	.unwrap();
	assert_eq!(published.to_rfc3339(), "2026-10-02T20:00:00+00:00");

	let row = bulk_imports_repo::find_by_id(&pool, first.bulk_imports_id).await.unwrap().unwrap();
	assert_eq!(row.progress, "completed");
	assert_eq!(row.format, "native");
	assert!(row.bulk_format_versions_id.is_some());
	assert!(row.ended_at.is_some());

	let again = run_import(&pool, job(&pool, BCV_XLS, ImportFormat::Native, false).await).await;
	assert_eq!(again.progress, "completed");
	assert_eq!(again.rates_written, 0, "identical rows are not rewritten");
	assert_eq!((again.rates_new, again.rates_changed, again.rates_unchanged), (0, 0, 10));
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires Postgres (DATABASE_URL)"]
async fn generic_csv_reports_row_errors_as_partial(pool: PgPool) {
	let summary = run_import(&pool, job(&pool, GENERIC_CSV, ImportFormat::Csv, false).await).await;
	assert_eq!(summary.progress, "partial");
	assert_eq!(summary.rows_total, 7);
	assert_eq!(summary.rows_ok, 3);
	assert_eq!(summary.rows_err, 4);
	assert_eq!(summary.rates_written, 3);

	let messages: Vec<&str> = summary.errors.iter().map(|error| error.message.as_str()).collect();
	assert!(messages[0].contains("not published"), "JPY is not a BCV currency");
	assert!(messages[1].contains("invalid decimal"));
	assert!(messages[2].contains("> 0"));
	assert!(messages[3].contains("future"));

	// BCV reports value dates: each row is valid from 08:00 Caracas that day.
	assert_eq!(stored_rate(&pool, "USD", "2026-09-28T12:00:00Z").await, Some(dec("850.1200")));
	assert_eq!(stored_rate(&pool, "USD", "2026-09-29T12:00:00Z").await, Some(dec("852.3300")));

	let row = bulk_imports_repo::find_by_id(&pool, summary.bulk_imports_id).await.unwrap().unwrap();
	assert_eq!(row.rows_ok, 3);
	assert_eq!(row.rows_err, 4);
	assert_eq!(row.error_log.unwrap()["errors"].as_array().unwrap().len(), 4);
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires Postgres (DATABASE_URL)"]
async fn reimport_with_different_value_corrects_history(pool: PgPool) {
	run_import(&pool, job(&pool, GENERIC_CSV, ImportFormat::Csv, false).await).await;

	let corrected = std::env::temp_dir().join(format!("corrected-{}.csv", uuid::Uuid::new_v4()));
	std::fs::write(&corrected, "date,currency,rate\n2026-09-25,USD,848.10\n2026-09-28,USD,850.9900\n2026-09-28,EUR,960.44\n").unwrap();
	let expected = json!([{
		"currency": "USD", "trade_side": "mid", "value_date": "2026-09-28", "old_rate": "850.12", "new_rate": "850.99",
	}]);
	// The dry run announces exactly what the import then does. EUR (960.4400)
	// is rewritten because its hash differs, but it is the same rate.
	for (dry_run, written) in [(true, 0), (false, 3)] {
		let job = job(&pool, corrected.to_str().unwrap(), ImportFormat::Csv, dry_run).await;
		let id = job.bulk_imports_id;
		let summary = run_import(&pool, job).await;
		assert_eq!(summary.progress, "completed");
		assert_eq!(summary.rates_written, written);
		assert_eq!((summary.rates_new, summary.rates_changed, summary.rates_unchanged), (1, 1, 1));
		let row = bulk_imports_repo::find_by_id(&pool, id).await.unwrap().unwrap();
		assert_eq!((row.rates_new, row.rates_changed, row.rates_unchanged), (Some(1), Some(1), Some(1)));
		assert_eq!(row.change_log.unwrap(), json!({"changes": expected, "truncated": false}));
	}
	std::fs::remove_file(&corrected).unwrap();
	assert_eq!(stored_rate(&pool, "USD", "2026-09-28T12:00:00Z").await, Some(dec("850.9900")));
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires Postgres (DATABASE_URL)"]
async fn dry_run_validates_without_writing(pool: PgPool) {
	let summary = run_import(&pool, job(&pool, BCV_XLS, ImportFormat::Native, true).await).await;
	assert_eq!(summary.progress, "completed");
	assert!(summary.dry_run);
	assert!(summary.rows_ok > 0);
	assert_eq!((summary.rates_written, summary.rates_new), (0, 10));
	let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM rates").fetch_one(&pool).await.unwrap();
	assert_eq!(count, 0);
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires Postgres (DATABASE_URL)"]
async fn a_skipped_sheet_is_never_reported_as_completed(pool: PgPool) {
	let mut unreadable = job(&pool, BCV_XLS, ImportFormat::Native, true).await;
	let cell = unreadable.native.as_mut().unwrap().spec.published_at_cell.as_mut().unwrap();
	cell.cell = "A1".to_string();
	let summary = run_import(&pool, unreadable).await;
	assert_eq!((summary.rows_err, summary.errors.len()), (0, 2), "sheet errors, no row errors");
	assert_eq!(summary.progress, "failed");
}

/// Make the database reject the rates that match `condition`.
async fn reject_rates(pool: &PgPool, condition: &str) {
	sqlx::raw_sql(sqlx::AssertSqlSafe(format!(
		"CREATE FUNCTION app.reject_rate() RETURNS TRIGGER LANGUAGE plpgsql AS $$
		 BEGIN RAISE EXCEPTION 'rejected by the test'; END $$;
		 CREATE TRIGGER reject_rate BEFORE INSERT ON app.rates
		 FOR EACH ROW WHEN ({condition}) EXECUTE FUNCTION app.reject_rate();"
	)))
	.execute(pool)
	.await
	.unwrap();
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires Postgres (DATABASE_URL)"]
async fn an_import_that_saves_nothing_fails(pool: PgPool) {
	reject_rates(&pool, "TRUE").await;
	let summary = run_import(&pool, job(&pool, BCV_XLS, ImportFormat::Native, false).await).await;
	assert_eq!(summary.progress, "failed");
	assert_eq!((summary.rates_written, summary.rates_failed), (0, 10));
	assert_eq!(summary.errors.len(), 10);

	let row = bulk_imports_repo::find_by_id(&pool, summary.bulk_imports_id).await.unwrap().unwrap();
	assert_eq!(row.progress, "failed");
	let log = row.error_log.unwrap().to_string();
	assert!(log.contains("the database rejected the USD rate of 2026-10-05"), "{log}");
	assert!(!log.contains("rejected by the test"), "the cause stays in the server log");
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires Postgres (DATABASE_URL)"]
async fn an_import_that_loses_some_rates_is_partial(pool: PgPool) {
	reject_rates(&pool, "NEW.rate = 871.3689").await;
	let summary = run_import(&pool, job(&pool, BCV_XLS, ImportFormat::Native, false).await).await;
	assert_eq!(summary.progress, "partial");
	assert_eq!((summary.rates_written, summary.rates_failed), (9, 1));
	assert_eq!(stored_rate(&pool, "USD", "2026-10-02T12:00:00Z").await, Some(dec("866.5612")));
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires Postgres (DATABASE_URL)"]
async fn generic_file_without_required_headers_fails(pool: PgPool) {
	let path = std::env::temp_dir().join(format!("bad-{}.csv", uuid::Uuid::new_v4()));
	std::fs::write(&path, "fecha,moneda,tasa\n2026-09-28,USD,1\n").unwrap();
	let summary = run_import(&pool, job(&pool, path.to_str().unwrap(), ImportFormat::Csv, false).await).await;
	std::fs::remove_file(&path).unwrap();

	assert_eq!(summary.progress, "failed");
	assert!(summary.errors[0].message.contains("missing required column"));
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires Postgres (DATABASE_URL)"]
async fn prepare_native_resolves_versions(pool: PgPool) {
	let providers_id = bcv_id(&pool).await;

	let (native, estimate) = prepare_native(&pool, providers_id, Some("v1"), BCV_XLS.as_ref()).await.unwrap();
	assert_eq!(native.version_label, "v1");
	assert!(estimate > 10);
	let (current, _) = prepare_native(&pool, providers_id, None, BCV_XLS.as_ref()).await.unwrap();
	assert_eq!(current.version_label, "v2", "v1 is deprecated");

	assert!(matches!(
		prepare_native(&pool, providers_id, Some("v9"), BCV_XLS.as_ref()).await,
		Err(PrepareError::VersionNotFound(label)) if label == "v9"
	));
	assert!(matches!(
		prepare_native(&pool, providers_id, None, GENERIC_CSV.as_ref()).await,
		Err(PrepareError::Unreadable(_))
	));

	sqlx::query("UPDATE bulk_format_versions SET deprecated_date = DATE '2026-12-31'")
		.execute(&pool)
		.await
		.unwrap();
	assert!(matches!(
		prepare_native(&pool, providers_id, None, BCV_XLS.as_ref()).await,
		Err(PrepareError::NoVersion)
	));
	// A deprecated version stays usable when requested explicitly.
	assert!(prepare_native(&pool, providers_id, Some("v1"), BCV_XLS.as_ref()).await.is_ok());
}



// =====================================================================
// Admin HTTP surface
// =====================================================================

fn admin_state(pool: PgPool) -> AppState {
	state_with(pool, vec![]).with_admin_token(Some(Arc::from(ADMIN_TOKEN)))
}

const BOUNDARY: &str = "----exchange-rates-test-boundary";

/// Minimal multipart/form-data encoder: text fields + one optional file.
fn multipart(fields: &[(&str, &str)], file: Option<(&str, Vec<u8>)>) -> Vec<u8> {
	let mut body = Vec::new();
	for (name, value) in fields {
		body.extend_from_slice(
			format!("--{BOUNDARY}\r\nContent-Disposition: form-data; name=\"{name}\"\r\n\r\n{value}\r\n").as_bytes(),
		);
	}
	if let Some((filename, bytes)) = file {
		body.extend_from_slice(
			format!(
				"--{BOUNDARY}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"{filename}\"\r\n\
				 Content-Type: application/octet-stream\r\n\r\n"
			)
			.as_bytes(),
		);
		body.extend_from_slice(&bytes);
		body.extend_from_slice(b"\r\n");
	}
	body.extend_from_slice(format!("--{BOUNDARY}--\r\n").as_bytes());
	body
}

fn import_request(provider: &str, token: Option<&str>, body: Vec<u8>) -> Request<Body> {
	let mut builder = Request::builder()
		.method("POST")
		.uri(format!("/admin/providers/{provider}/import"))
		.header("content-type", format!("multipart/form-data; boundary={BOUNDARY}"));
	if let Some(token) = token {
		builder = builder.header("authorization", format!("Bearer {token}"));
	}
	builder.body(Body::from(body)).unwrap()
}

fn get_request(uri: &str, token: Option<&str>) -> Request<Body> {
	let mut builder = Request::builder().uri(uri);
	if let Some(token) = token {
		builder = builder.header("authorization", format!("Bearer {token}"));
	}
	builder.body(Body::empty()).unwrap()
}

fn bcv_xls() -> Vec<u8> {
	std::fs::read(BCV_XLS).unwrap()
}

fn problem_type(body: &JsonValue) -> &str {
	body["type"].as_str().unwrap().rsplit('/').next().unwrap()
}

/// Poll `GET /admin/imports/{id}` until the background job finishes.
async fn wait_for_import(state: &AppState, import_id: i64) -> JsonValue {
	for _ in 0..100 {
		let (status, _, body) = send(state.clone(), get_request(&format!("/admin/imports/{import_id}"), Some(ADMIN_TOKEN))).await;
		assert_eq!(status, StatusCode::OK);
		if body["data"]["status"] != "pending" && body["data"]["status"] != "processing" {
			return body;
		}
		tokio::time::sleep(Duration::from_millis(50)).await;
	}
	panic!("import {import_id} did not finish");
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires Postgres (DATABASE_URL)"]
async fn admin_routes_are_absent_without_token_and_reject_bad_tokens(pool: PgPool) {
	let (status, _, _) = send(state_with(pool.clone(), vec![]), get_request("/admin/imports/1", None)).await;
	assert_eq!(status, StatusCode::NOT_FOUND, "no token configured → no admin surface");

	let state = admin_state(pool);
	let (status, headers, body) = send(state.clone(), get_request("/admin/imports/1", None)).await;
	assert_eq!(status, StatusCode::UNAUTHORIZED);
	assert_eq!(headers["www-authenticate"], "Bearer");
	assert_eq!(problem_type(&body), "unauthorized");

	let (status, _, _) = send(state, get_request("/admin/imports/1", Some("wrong-token-wrong-token-wrong-tok"))).await;
	assert_eq!(status, StatusCode::UNAUTHORIZED);
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires Postgres (DATABASE_URL)"]
async fn admin_native_import_runs_in_background(pool: PgPool) {
	let state = admin_state(pool.clone());
	let body = multipart(&[("format", "native")], Some(("2_1_2d26_smc.xls", bcv_xls())));
	let (status, _, response) = send(state.clone(), import_request(BCV, Some(ADMIN_TOKEN), body)).await;
	assert_eq!(status, StatusCode::ACCEPTED, "{response}");
	assert_eq!(response["data"]["format"], "native");
	assert_eq!(response["data"]["format_version"], "v2");
	let import_id = response["data"]["import_id"].as_i64().unwrap();
	assert_eq!(response["meta"]["poll_url"], format!("/admin/imports/{import_id}"));

	let finished = wait_for_import(&state, import_id).await;
	assert_eq!(finished["data"]["status"], "completed", "{finished}");
	assert_eq!(finished["data"]["rows_err"], 0);
	assert_eq!(stored_rate(&pool, "EUR", "2026-10-05T12:00:00Z").await, Some(dec("981.17880877")));

}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires Postgres (DATABASE_URL)"]
async fn admin_generic_import_infers_format_from_extension(pool: PgPool) {
	let state = admin_state(pool);
	let csv = std::fs::read(GENERIC_CSV).unwrap();
	let body = multipart(&[("dry_run", "true")], Some(("history.csv", csv)));
	let (status, _, response) = send(state.clone(), import_request(BCV, Some(ADMIN_TOKEN), body)).await;
	assert_eq!(status, StatusCode::ACCEPTED, "{response}");
	assert_eq!(response["data"]["format"], "csv");
	assert_eq!(response["data"]["dry_run"], true);
	assert_eq!(response["data"]["rows_total_estimated"], 8, "lines minus header, comment included");

	let finished = wait_for_import(&state, response["data"]["import_id"].as_i64().unwrap()).await;
	assert_eq!(finished["data"]["status"], "partial");
	assert_eq!(finished["data"]["dry_run"], true);
}

/// Admin state whose BCV provider reads a mock site listing one workbook.
async fn archive_state(pool: PgPool) -> AppState {
	use crate::providers::mock_http::{serve_routes, Route};
	let ok = |path, body: Vec<u8>| Route { path, status: StatusCode::OK, body };
	let (url, _) = serve_routes(vec![
		ok("/estadisticas/tipo-cambio-de-referencia-smc", br#"<a href="/files/2_1_2d26_smc.xls">x</a>"#.to_vec()),
		ok("/files/2_1_2d26_smc.xls", bcv_xls()),
		ok("/files/2_1_2c26_smc.xls", b"not a workbook".to_vec()),
	])
	.await;
	let bcv = crate::providers::ve::bcv::BcvProvider::with_endpoints(format!("{url}/"), format!("{url}/files/"));
	// Wrapped as in production: the wrapper must expose the archive too.
	let registry = crate::providers::ProviderRegistry::from_providers(vec![Arc::new(bcv)]).with_resilience(Default::default());
	let cache = crate::cache::Cache::InMemory(crate::cache::InMemoryCache::new());
	AppState::new(Some(pool), cache, registry).with_admin_token(Some(Arc::from(ADMIN_TOKEN)))
}

fn history_import_request(provider: &str, body: JsonValue) -> Request<Body> {
	Request::builder()
		.method("POST")
		.uri(format!("/admin/providers/{provider}/history-files/import"))
		.header("content-type", "application/json")
		.header("authorization", format!("Bearer {ADMIN_TOKEN}"))
		.body(Body::from(body.to_string()))
		.unwrap()
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires Postgres (DATABASE_URL)"]
async fn admin_imports_a_file_from_the_source_archive(pool: PgPool) {
	use crate::cache::CacheKey;
	let state = archive_state(pool.clone()).await;
	let get = |uri: &str| send(state.clone(), get_request(uri, Some(ADMIN_TOKEN)));

	let (_, _, formats) = get("/admin/import-formats").await;
	let formats = formats["data"].as_array().unwrap();
	let bcv = formats.iter().find(|format| format["provider"] == BCV).unwrap();
	assert_eq!((&bcv["format_version"], &bcv["has_history_files"]), (&json!("v2"), &json!(true)));
	assert!(formats.iter().any(|format| format["provider"] == "ar_bcra" && format["has_history_files"] == false));

	let (status, _, files) = get("/admin/providers/ve_bcv/history-files").await;
	assert_eq!(status, StatusCode::OK, "{files}");
	assert_eq!(files["data"], json!([{"name": "2_1_2d26_smc.xls", "year": 2026, "quarter": 4}]));

	let cached = CacheKey::all_rates(BCV);
	for key in &cached {
		state.cache.set_ex(key, "stale", Duration::from_secs(60)).await.unwrap();
	}
	for (dry_run, stored) in [(true, 0_i64), (false, 10)] {
		let request = history_import_request(BCV, json!({"file": "2_1_2d26_smc.xls", "dry_run": dry_run}));
		let (status, _, response) = send(state.clone(), request).await;
		assert_eq!(status, StatusCode::ACCEPTED, "{response}");
		let finished = wait_for_import(&state, response["data"]["import_id"].as_i64().unwrap()).await;
		assert_eq!(finished["data"]["status"], "completed", "{finished}");
		let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM rates").fetch_one(&pool).await.unwrap();
		assert_eq!(count, stored, "dry_run = {dry_run}");
		if dry_run {
			assert!(state.cache.get(cached.first().unwrap()).await.unwrap().is_some(), "nothing changed");
		}
	}
	// The cache is dropped right after the job is marked as finished.
	for _ in 0..100 {
		if state.cache.get(cached.first().unwrap()).await.unwrap().is_none() {
			break;
		}
		tokio::time::sleep(Duration::from_millis(20)).await;
	}
	assert!(state.cache.get(cached.first().unwrap()).await.unwrap().is_none(), "stale rates dropped");

	let (_, _, list) = get("/admin/imports").await;
	let list = list["data"].as_array().unwrap();
	assert_eq!(list.len(), 2);
	assert_eq!((&list[0]["dry_run"], &list[0]["provider"], &list[0]["status"]), (&json!(false), &json!(BCV), &json!("completed")));
	assert!(list[0].get("error_log").is_none());
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires Postgres (DATABASE_URL)"]
async fn admin_archive_import_rejects_bad_requests(pool: PgPool) {
	let state = archive_state(pool).await;
	for (provider, file, status, slug) in [
		(BCV, "../secret.xls", StatusCode::NOT_FOUND, "not-found"),
		("ar_bcra", "2_1_2d26_smc.xls", StatusCode::NOT_FOUND, "not-found"),
		(BCV, "2_1_2a26_smc.xls", StatusCode::BAD_GATEWAY, "upstream-error"),
		(BCV, "2_1_2c26_smc.xls", StatusCode::BAD_REQUEST, "native-format-unreadable"),
	] {
		let (actual, _, response) = send(state.clone(), history_import_request(provider, json!({"file": file}))).await;
		assert_eq!(actual, status, "{file}: {response}");
		assert_eq!(problem_type(&response), slug, "{file}");
	}
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires Postgres (DATABASE_URL)"]
async fn admin_dispatcher_rejects_bad_uploads(pool: PgPool) {
	let state = admin_state(pool.clone());
	let expect = |status: StatusCode, response: &JsonValue, slug: &str, expected: StatusCode| {
		assert_eq!(status, expected, "{response}");
		assert_eq!(problem_type(response), slug, "{response}");
	};

	let (status, _, response) =
		send(state.clone(), import_request("xx_nope", Some(ADMIN_TOKEN), multipart(&[], Some(("a.csv", vec![]))))).await;
	expect(status, &response, "not-found", StatusCode::NOT_FOUND);

	let (status, _, response) = send(state.clone(), import_request(BCV, Some(ADMIN_TOKEN), multipart(&[("format", "csv")], None))).await;
	expect(status, &response, "missing-file", StatusCode::BAD_REQUEST);

	let (status, _, response) =
		send(state.clone(), import_request(BCV, Some(ADMIN_TOKEN), multipart(&[], Some(("dump.xls", bcv_xls()))))).await;
	expect(status, &response, "invalid-format", StatusCode::BAD_REQUEST);

	let (status, _, response) = send(
		state.clone(),
		import_request(BCV, Some(ADMIN_TOKEN), multipart(&[("format", "csv"), ("delimiter", ";")], Some(("a.csv", vec![])))),
	)
	.await;
	expect(status, &response, "invalid-field", StatusCode::BAD_REQUEST);

	let (status, _, response) = send(
		state.clone(),
		import_request(BCV, Some(ADMIN_TOKEN), multipart(&[("format", "native"), ("format_version", "v9")], Some(("x.xls", bcv_xls())))),
	)
	.await;
	expect(status, &response, "native-format-version-not-found", StatusCode::BAD_REQUEST);

	// v3 expects a different header text → the BCV file no longer matches.
	let providers_id = bcv_id(&pool).await;
	let v1_spec: JsonValue = sqlx::query_scalar("SELECT spec FROM bulk_format_versions WHERE version_label = 'v1' AND providers_id = $1")
		.bind(providers_id)
		.fetch_one(&pool)
		.await
		.unwrap();
	let mut v3_spec = v1_spec.clone();
	v3_spec["columns"][1]["source_name"] = json!("Moneda");
	sqlx::query(
		"INSERT INTO bulk_format_versions (providers_id, version_label, introduced_date, spec)
		 VALUES ($1, 'v3', DATE '2027-01-01', $2)",
	)
	.bind(providers_id)
	.bind(&v3_spec)
	.execute(&pool)
	.await
	.unwrap();
	let (status, _, response) = send(
		state.clone(),
		import_request(BCV, Some(ADMIN_TOKEN), multipart(&[("format", "native"), ("format_version", "v3")], Some(("x.xls", bcv_xls())))),
	)
	.await;
	expect(status, &response, "native-format-header-mismatch", StatusCode::BAD_REQUEST);
	assert_eq!(response["missing"], json!(["Moneda"]));
	assert_eq!(response["unexpected"], json!(["Moneda/País"]));

	sqlx::query("UPDATE bulk_format_versions SET deprecated_date = introduced_date")
		.execute(&pool)
		.await
		.unwrap();
	let (status, _, response) = send(
		state.clone(),
		import_request(BCV, Some(ADMIN_TOKEN), multipart(&[("format", "native")], Some(("x.xls", bcv_xls())))),
	)
	.await;
	expect(status, &response, "native-format-no-version", StatusCode::BAD_REQUEST);

	let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM bulk_imports").fetch_one(&pool).await.unwrap();
	assert_eq!(count, 0, "rejected uploads never create a job");

	let (status, _, response) = send(state, get_request("/admin/imports/abc", Some(ADMIN_TOKEN))).await;
	expect(status, &response, "not-found", StatusCode::NOT_FOUND);
}



// =====================================================================
// Other providers' native formats (Task 1.3)
// =====================================================================

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires Postgres (DATABASE_URL)"]
async fn bcra_com3500_imports_and_lines_up_with_the_live_provider(pool: PgPool) {
	let path = "tests/fixtures/ar/bcra/historical/v1/com3500.xls";
	let summary = run_import(&pool, job_for(&pool, "ar_bcra", path, ImportFormat::Native, false).await).await;
	assert_eq!(summary.progress, "completed", "{:?}", summary.errors);
	assert_eq!(summary.rates_written, 15);
	assert_eq!(stored_rate_for(&pool, "ar_bcra", "USD", "2026-10-02T03:00:00Z").await, Some(dec("1523.0868")));

	// A live fetch of the same days is a no-op: same series, same
	// `published_at`, same hash.
	let live = r#"{"results":[{"idVariable":5,"detalle":[{"fecha":"2026-10-02","valor":1523.08680000000}]}]}"#;
	let (url, _) = crate::providers::mock_http::serve(StatusCode::OK, live, vec![]).await;
	let provider = crate::providers::ar::bcra::BcraProvider::with_endpoint(url);
	let fetched = crate::providers::RateFetcher::fetch(&provider, &crate::scheduler::job::build_fetch_context(Default::default()))
		.await
		.unwrap();
	let providers_id = providers_repo::find_id_by_code(&pool, "ar_bcra").await.unwrap().unwrap();
	assert_eq!(crate::services::rate_service::persist_raw_rates(&pool, providers_id, &fetched).await.unwrap(), 0);
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires Postgres (DATABASE_URL)"]
async fn banrep_trm_csv_export_imports(pool: PgPool) {
	let path = "tests/fixtures/co/banrep/historical/v1/trm.csv";
	let summary = run_import(&pool, job_for(&pool, "co_banrep", path, ImportFormat::Native, false).await).await;
	assert_eq!(summary.progress, "completed", "{:?}", summary.errors);
	assert_eq!(summary.rates_written, 12);
	// Weekend TRM, valid from Saturday midnight Bogotá.
	assert_eq!(stored_rate_for(&pool, "co_banrep", "USD", "2026-10-03T05:00:00Z").await, Some(dec("3273.49")));
}
