// src/repository/mod.rs
//
// Typed sqlx wrappers per domain entity. Every `*_repo.rs` module follows the
// "Repository pattern" convention in `.ai/specs/03-orm.md`: canonical reads
// (`find_by_id`, `find_by_uuid`, `list_active`), plus entity-specific queries.
//
// Reads filter `WHERE is_active AND status = 'active'` by default. Admin
// endpoints that need inactive rows should call the underlying queries
// directly or extend the API surface with an `include_inactive` flag.

pub mod api_keys_repo;
pub mod bulk_format_versions_repo;
pub mod bulk_imports_repo;
pub mod currencies_repo;
pub mod events_repo;
pub mod holidays_repo;
pub mod notification_policy_repo;
pub mod plans_repo;
pub mod providers_repo;
pub mod rate_fetch_attempts_repo;
pub mod rates_repo;
pub mod rbac_repo;
pub mod refresh_tokens_repo;
pub mod users_repo;
pub mod webhooks_repo;
