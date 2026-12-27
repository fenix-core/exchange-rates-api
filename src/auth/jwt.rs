// src/auth/jwt.rs
//
// HS256 access tokens (spec 09 "JWT"). Stateless and short-lived: `sub` is
// the user's external `uuid` (ADR 0006 — internal ids never leave the API);
// the extractor re-reads the user on every request, so a ban takes effect
// immediately rather than at expiry.

use std::time::Duration;

use chrono::Utc;
use jsonwebtoken::{decode, encode, Algorithm, DecodingKey, EncodingKey, Header, Validation};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::error::{AppError, InternalContext};

const ISSUER: &str = "exchange-rates-api";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Claims {
	pub sub:  Uuid,
	pub role: String,
	pub iss:  String,
	pub iat:  i64,
	pub exp:  i64,
	pub jti:  Uuid,
}

pub fn issue_access(user_uuid: Uuid, role: &str, secret: &[u8], ttl: Duration) -> Result<String, AppError> {
	let now = Utc::now().timestamp();
	let claims = Claims {
		sub:  user_uuid,
		role: role.to_string(),
		iss:  ISSUER.to_string(),
		iat:  now,
		exp:  now + i64::try_from(ttl.as_secs()).unwrap_or(i64::MAX / 2),
		jti:  Uuid::new_v4(),
	};
	let key = EncodingKey::from_secret(secret).internal("jwt key")?;
	encode(&Header::new(Algorithm::HS256), &claims, &key)
		.internal("jwt encode")
}

/// Signature, algorithm (HS256 only), issuer and expiry are all checked.
pub fn decode_access(token: &str, secret: &[u8]) -> Result<Claims, AppError> {
	let mut validation = Validation::new(Algorithm::HS256);
	validation.set_issuer(&[ISSUER]);
	validation.leeway = 5;
	let key = DecodingKey::from_secret(secret).internal("jwt key")?;
	decode::<Claims>(token, &key, &validation)
		.map(|data| data.claims)
		.map_err(|_| AppError::Unauthorized)
}

#[cfg(test)]
mod tests {
	use super::*;

	const SECRET: &[u8] = b"0123456789abcdef0123456789abcdef";

	#[test]
	fn round_trip_and_tamper_detection() {
		let user = Uuid::new_v4();
		let token = issue_access(user, "user", SECRET, Duration::from_secs(60)).unwrap();
		let claims = decode_access(&token, SECRET).unwrap();
		assert_eq!(claims.sub, user);
		assert_eq!(claims.role, "user");

		assert!(decode_access(&token, b"another-secret-another-secret-xx").is_err());
		let mut tampered = token.clone();
		tampered.push('x');
		assert!(decode_access(&tampered, SECRET).is_err());
	}

	#[test]
	fn expired_tokens_are_rejected() {
		let now = Utc::now().timestamp();
		let claims = Claims {
			sub:  Uuid::new_v4(),
			role: "user".to_string(),
			iss:  ISSUER.to_string(),
			iat:  now - 120,
			exp:  now - 60,
			jti:  Uuid::new_v4(),
		};
		let token = encode(&Header::new(Algorithm::HS256), &claims, &EncodingKey::from_secret(SECRET).unwrap()).unwrap();
		assert!(decode_access(&token, SECRET).is_err());
	}

	#[test]
	fn other_algorithms_are_rejected() {
		let claims = Claims {
			sub:  Uuid::new_v4(),
			role: "admin".to_string(),
			iss:  ISSUER.to_string(),
			iat:  Utc::now().timestamp(),
			exp:  Utc::now().timestamp() + 60,
			jti:  Uuid::new_v4(),
		};
		let token = encode(&Header::new(Algorithm::HS512), &claims, &EncodingKey::from_secret(SECRET).unwrap()).unwrap();
		assert!(decode_access(&token, SECRET).is_err());
	}
}
