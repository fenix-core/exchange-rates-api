// src/repository/plans_repo.rs
//
// Subscription plans (spec 02 §8). Fase 4 only has `free`; quotas and
// trial length are editable by admins without a redeploy.

use rust_decimal::Decimal;
use serde::Serialize;
use sqlx::{AssertSqlSafe, FromRow, PgPool};

#[derive(Debug, Clone, FromRow, Serialize)]
pub struct PlanRow {
	pub code:          String,
	pub name:          String,
	pub daily_quota:   Option<i32>,
	pub monthly_quota: Option<i32>,
	pub trial_days:    i32,
	pub is_default:    bool,
	#[serde(with = "rust_decimal::serde::str_option")]
	pub price_usd:     Option<Decimal>,
	pub status:        String,
}

const PLAN_COLUMNS: &str = "code, name, daily_quota, monthly_quota, trial_days, is_default, price_usd, status::TEXT AS status";

pub async fn list(pool: &PgPool) -> Result<Vec<PlanRow>, sqlx::Error> {
	sqlx::query_as::<_, PlanRow>(AssertSqlSafe(format!("SELECT {PLAN_COLUMNS} FROM plans ORDER BY plans_id")))
		.fetch_all(pool)
		.await
}

/// Replace a plan's quotas and trial length. `None` when unknown.
pub async fn set_limits(
	pool:          &PgPool,
	code:          &str,
	daily_quota:   Option<i32>,
	monthly_quota: Option<i32>,
	trial_days:    i32,
) -> Result<Option<PlanRow>, sqlx::Error> {
	sqlx::query_as::<_, PlanRow>(AssertSqlSafe(format!(
		"UPDATE plans SET daily_quota = $2, monthly_quota = $3, trial_days = $4
		 WHERE code = $1
		 RETURNING {PLAN_COLUMNS}"
	)))
	.bind(code)
	.bind(daily_quota)
	.bind(monthly_quota)
	.bind(trial_days)
	.fetch_optional(pool)
	.await
}
