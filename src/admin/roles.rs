// src/admin/roles.rs
//
// Staff roles and what they grant (Fase 4):
//
//   GET    /admin/roles                    → staff roles with their permissions
//   POST   /admin/roles                    ← {"name", "description"?, "permissions": […]}  → 201
//   PUT    /admin/roles/{code}             ← {"name", "description"?}
//   DELETE /admin/roles/{code}             → 204; 409 while an account holds it
//   PUT    /admin/roles/{code}/permissions ← {"permissions": ["users:read", …]} (replaces)
//   GET    /admin/permissions              → every permission a role can grant
//
// The code comes from the name when the role is created and never changes:
// `X-Staff-Role` and the assignments refer to it. Built-in roles cannot be
// renamed nor deleted, but their permissions can be edited.

use std::collections::BTreeSet;

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::{Extension, Json};
use serde::Deserialize;
use serde_json::{json, Value as JsonValue};
use tracing::info;

use super::access::{evict_permissions, AdminPrincipal};
use super::users::pool;
use crate::app_state::AppState;
use crate::error::AppError;
use crate::repository::rbac_repo::{self, RoleCreation, RoleDeletion, RolePermissionsUpdate, RoleRename};

/// Only edited by someone acting with it, and never without
/// [`SUPER_ADMIN_PERMISSIONS`]: with those it can grant itself the rest back,
/// so no edit leaves the system without someone able to manage roles.
pub const SUPER_ADMIN: &str = "super_admin";
const SUPER_ADMIN_PERMISSIONS: &[&str] = &["users:read", "roles:read", "roles:assign", "roles:permissions"];
const MAX_NAME: usize = 60;
const MAX_DESCRIPTION: usize = 200;

#[derive(Debug, Deserialize)]
pub struct RoleTexts {
	name:        String,
	description: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct NewRole {
	#[serde(flatten)]
	texts:       RoleTexts,
	permissions: Vec<String>,
}

#[derive(Debug, Deserialize)]
pub struct RolePermissions {
	permissions: Vec<String>,
}

impl RoleTexts {
	/// Trimmed name and description; an empty description is none.
	fn validated(&self) -> Result<(&str, Option<&str>), AppError> {
		let name = self.name.trim();
		if name.is_empty() || name.chars().count() > MAX_NAME {
			return Err(AppError::bad_request("invalid-name", format!("`name` must have 1 to {MAX_NAME} characters")));
		}
		let description = self.description.as_deref().map(str::trim).filter(|text| !text.is_empty());
		if description.is_some_and(|text| text.chars().count() > MAX_DESCRIPTION) {
			return Err(AppError::bad_request(
				"invalid-description",
				format!("`description` must have at most {MAX_DESCRIPTION} characters"),
			));
		}
		Ok((name, description))
	}
}

/// `Atención al cliente` → `atencion_al_cliente`. Plain ASCII, because it
/// travels in URLs and in the `X-Staff-Role` header.
fn code_from(name: &str) -> String {
	let mut code = String::new();
	for character in name.chars().flat_map(char::to_lowercase) {
		let plain = match character {
			'á' | 'à' | 'â' | 'ä' | 'ã' => 'a',
			'é' | 'è' | 'ê' | 'ë' => 'e',
			'í' | 'ì' | 'î' | 'ï' => 'i',
			'ó' | 'ò' | 'ô' | 'ö' | 'õ' => 'o',
			'ú' | 'ù' | 'û' | 'ü' => 'u',
			'ñ' => 'n',
			'ç' => 'c',
			other => other,
		};
		if plain.is_ascii_alphanumeric() {
			code.push(plain);
		} else if !code.is_empty() && !code.ends_with('_') {
			code.push('_');
		}
	}
	let code = code.trim_end_matches('_');
	if code.is_empty() { "role".to_string() } else { code.to_string() }
}

fn requested_permissions(codes: &[String]) -> Result<BTreeSet<String>, AppError> {
	let permissions: BTreeSet<String> = codes.iter().map(|code| code.trim().to_string()).filter(|code| !code.is_empty()).collect();
	if permissions.is_empty() {
		return Err(AppError::bad_request("invalid-permissions", "a role needs at least one permission"));
	}
	Ok(permissions)
}

/// Except `super_admin`, nobody gives a role a permission their active role
/// lacks, unless the role already had it (`current`): otherwise managing roles
/// would be a way to get all of them.
fn ensure_can_grant(principal: &AdminPrincipal, permissions: &BTreeSet<String>, current: &[String]) -> Result<(), AppError> {
	if principal.acts_as(SUPER_ADMIN) {
		return Ok(());
	}
	let beyond: Vec<&String> =
		permissions.iter().filter(|permission| !current.contains(permission) && !principal.has(permission)).collect();
	if !beyond.is_empty() {
		return Err(AppError::Forbidden(format!("cannot grant permissions you do not have: {beyond:?}")));
	}
	Ok(())
}

fn unknown_permissions(codes: &[String]) -> AppError {
	AppError::bad_request("invalid-permissions", format!("unknown permissions: {codes:?}"))
}

fn unknown_role(code: &str) -> AppError {
	AppError::NotFound(format!("role `{code}` not found"))
}

fn built_in(code: &str) -> AppError {
	AppError::Forbidden(format!("`{code}` is a built-in role: only its permissions can change"))
}

fn name_taken(name: &str) -> AppError {
	AppError::Conflict(format!("there is already a role named `{name}`"))
}

pub async fn create_role(
	State(state): State<AppState>,
	Extension(principal): Extension<AdminPrincipal>,
	Json(body): Json<NewRole>,
) -> Result<(StatusCode, Json<JsonValue>), AppError> {
	let (name, description) = body.texts.validated()?;
	let permissions = requested_permissions(&body.permissions)?;
	ensure_can_grant(&principal, &permissions, &[])?;
	let permissions: Vec<String> = permissions.into_iter().collect();
	match rbac_repo::create_role(pool(&state)?, &code_from(name), name, description, &permissions).await? {
		RoleCreation::NameTaken => Err(name_taken(name)),
		RoleCreation::UnknownPermissions(unknown) => Err(unknown_permissions(&unknown)),
		RoleCreation::Created(role) => {
			info!(target: "audit", role = %role.code, name, permissions = ?role.permissions, by = ?principal.users_id(), "role created");
			Ok((StatusCode::CREATED, Json(json!({ "data": role }))))
		}
	}
}

pub async fn put_role(
	State(state): State<AppState>,
	Extension(principal): Extension<AdminPrincipal>,
	Path(code): Path<String>,
	Json(body): Json<RoleTexts>,
) -> Result<Json<JsonValue>, AppError> {
	let (name, description) = body.validated()?;
	match rbac_repo::rename_role(pool(&state)?, &code, name, description).await? {
		RoleRename::UnknownRole => Err(unknown_role(&code)),
		RoleRename::BuiltIn => Err(built_in(&code)),
		RoleRename::NameTaken => Err(name_taken(name)),
		RoleRename::Saved(holders) => {
			for users_id in holders {
				evict_permissions(&state.cache, users_id).await;
			}
			info!(target: "audit", role = %code, name, description, by = ?principal.users_id(), "role renamed");
			Ok(Json(json!({ "data": { "code": code, "name": name, "description": description } })))
		}
	}
}

pub async fn delete_role(
	State(state): State<AppState>,
	Extension(principal): Extension<AdminPrincipal>,
	Path(code): Path<String>,
) -> Result<StatusCode, AppError> {
	match rbac_repo::delete_role(pool(&state)?, &code).await? {
		RoleDeletion::UnknownRole => Err(unknown_role(&code)),
		RoleDeletion::BuiltIn => Err(built_in(&code)),
		RoleDeletion::InUse(count) => Err(AppError::Conflict(format!("{count} accounts hold role `{code}`"))),
		RoleDeletion::Deleted => {
			info!(target: "audit", role = %code, by = ?principal.users_id(), "role deleted");
			Ok(StatusCode::NO_CONTENT)
		}
	}
}

pub async fn list_roles(State(state): State<AppState>) -> Result<Json<JsonValue>, AppError> {
	Ok(Json(json!({ "data": rbac_repo::list_roles(pool(&state)?).await? })))
}

pub async fn list_permissions(State(state): State<AppState>) -> Result<Json<JsonValue>, AppError> {
	Ok(Json(json!({ "data": rbac_repo::list_permissions(pool(&state)?).await? })))
}

pub async fn put_role_permissions(
	State(state): State<AppState>,
	Extension(principal): Extension<AdminPrincipal>,
	Path(code): Path<String>,
	Json(body): Json<RolePermissions>,
) -> Result<Json<JsonValue>, AppError> {
	if code == SUPER_ADMIN && !principal.acts_as(SUPER_ADMIN) {
		return Err(AppError::Forbidden(format!("only `{SUPER_ADMIN}` can change its own permissions")));
	}
	let permissions = requested_permissions(&body.permissions)?;
	if code == SUPER_ADMIN && !SUPER_ADMIN_PERMISSIONS.iter().all(|required| permissions.contains(*required)) {
		return Err(AppError::bad_request(
			"invalid-permissions",
			format!("`{SUPER_ADMIN}` must keep {SUPER_ADMIN_PERMISSIONS:?}"),
		));
	}
	if !principal.acts_as(SUPER_ADMIN) {
		let roles = rbac_repo::list_roles(pool(&state)?).await?;
		let current = roles.iter().find(|role| role.code == code).map_or(&[][..], |role| &role.permissions);
		ensure_can_grant(&principal, &permissions, current)?;
	}
	let permissions: Vec<String> = permissions.into_iter().collect();
	match rbac_repo::set_role_permissions(pool(&state)?, &code, &permissions).await? {
		RolePermissionsUpdate::UnknownRole => Err(AppError::NotFound(format!("role `{code}` not found"))),
		RolePermissionsUpdate::UnknownPermissions(unknown) => {
			Err(unknown_permissions(&unknown))
		}
		RolePermissionsUpdate::Saved(holders) => {
			for users_id in holders {
				evict_permissions(&state.cache, users_id).await;
			}
			info!(target: "audit", role = %code, permissions = ?permissions, by = ?principal.users_id(), "role permissions changed");
			Ok(Json(json!({ "data": { "code": code, "permissions": permissions } })))
		}
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn codes_are_plain_ascii() {
		assert_eq!(code_from("Atención al cliente"), "atencion_al_cliente");
		assert_eq!(code_from("  Año 2 — (Ventas) "), "ano_2_ventas");
		assert_eq!(code_from("财务"), "role");
	}
}
