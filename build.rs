// build.rs
//
// `sqlx::migrate!("./migrations")` embeds the migration files at compile
// time, but cargo does not watch that directory: adding a new `.sql` would
// leave an incremental build with a stale migration set. This tells cargo
// to rebuild whenever `migrations/` changes (recommended by sqlx).
fn main() {
	println!("cargo:rerun-if-changed=migrations");
}
