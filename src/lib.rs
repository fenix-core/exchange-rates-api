// src/lib.rs
//
// Library crate shared by the two binaries:
//   * `src/main.rs`         — the HTTP API (`serve`) + `migrate` mode.
//   * `src/bin/importer.rs` — offline bulk importer (spec 08-importer).
//
// Everything domain-level lives here; the binaries only wire configuration,
// tracing and process lifecycle.

pub mod admin;
pub mod app_state;
pub mod auth;
pub mod cache;
pub mod config;
pub mod db;
pub mod error;
pub mod health;
pub mod importer;
pub mod metrics;
pub mod models;
pub mod notifications;
pub mod providers;
pub mod repository;
pub mod routes;
pub mod scheduler;
pub mod services;
pub mod shutdown;
pub mod v1;

#[cfg(test)]
mod test_support;
