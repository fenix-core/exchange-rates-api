// src/auth/password.rs
//
// argon2id password hashing (spec 09 "Hash de password"). Default params
// (m=19 MiB, t=2, p=1) are OWASP-compliant. Hashing costs tens of ms of
// CPU, so callers go through the async wrappers, which run it on the
// blocking pool instead of a runtime worker.

use std::sync::OnceLock;

use argon2::password_hash::rand_core::OsRng;
use argon2::password_hash::{PasswordHash, PasswordHasher, PasswordVerifier, SaltString};
use argon2::Argon2;

use crate::error::AppError;

pub const MIN_PASSWORD_LEN: usize = 10;
/// Upper bound so a huge body cannot turn hashing into a CPU sink.
pub const MAX_PASSWORD_LEN: usize = 128;

/// Length-only policy (NIST SP 800-63B: no composition rules).
pub fn validate(password: &str) -> Result<(), AppError> {
	let length = password.chars().count();
	if !(MIN_PASSWORD_LEN..=MAX_PASSWORD_LEN).contains(&length) {
		return Err(AppError::bad_request(
			"invalid-password",
			format!("password must be {MIN_PASSWORD_LEN}-{MAX_PASSWORD_LEN} characters"),
		));
	}
	Ok(())
}

pub fn hash(password: &str) -> Result<String, AppError> {
	let salt = SaltString::generate(&mut OsRng);
	Argon2::default()
		.hash_password(password.as_bytes(), &salt)
		.map(|hash| hash.to_string())
		.map_err(|error| AppError::Internal(format!("argon2 hash: {error}")))
}

/// `false` for a wrong password or an unparsable stored hash.
pub fn verify(password: &str, stored_hash: &str) -> bool {
	PasswordHash::new(stored_hash)
		.is_ok_and(|parsed| Argon2::default().verify_password(password.as_bytes(), &parsed).is_ok())
}

pub async fn hash_async(password: String) -> Result<String, AppError> {
	tokio::task::spawn_blocking(move || hash(&password))
		.await
		.map_err(|error| AppError::Internal(format!("argon2 task: {error}")))?
}

/// Verify against `stored_hash`, or against a dummy hash when the account
/// does not exist — both paths cost the same, so response time does not
/// reveal which emails are registered.
pub async fn verify_async(password: String, stored_hash: Option<String>) -> Result<bool, AppError> {
	tokio::task::spawn_blocking(move || match stored_hash {
		Some(stored) => verify(&password, &stored),
		None => {
			verify(&password, dummy_hash());
			false
		}
	})
	.await
	.map_err(|error| AppError::Internal(format!("argon2 task: {error}")))
}

fn dummy_hash() -> &'static str {
	static DUMMY: OnceLock<String> = OnceLock::new();
	DUMMY.get_or_init(|| hash("dummy-password-for-timing").unwrap_or_default())
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn hash_round_trips_and_rejects_wrong_password() {
		let stored = hash("correct horse battery").unwrap();
		assert!(stored.starts_with("$argon2id$"));
		assert!(verify("correct horse battery", &stored));
		assert!(!verify("wrong horse battery", &stored));
		assert!(!verify("anything", "not-a-hash"));
	}

	#[test]
	fn policy_is_length_only() {
		assert!(validate("short").is_err());
		assert!(validate("ten chars!").is_ok());
		assert!(validate(&"x".repeat(MAX_PASSWORD_LEN + 1)).is_err());
	}
}
