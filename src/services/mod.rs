// src/services/mod.rs
//
// Domain services consumed by HTTP handlers and the scheduler. Services
// orchestrate repositories and pure domain logic; they never deal with
// Axum extractors or HTTP status codes.

pub mod rate_query;
pub mod rate_service;
pub mod rate_store;

#[cfg(test)]
mod integration_tests;
