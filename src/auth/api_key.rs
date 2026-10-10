// src/auth/api_key.rs
//
// API keys (spec 09 "API Keys"): `xrk_{env}_{prefix}_{secret}`.
//
//   xrk     brand prefix (eXchange Rates Key) — lets secret scanners spot
//           leaked keys.
//   env     `live` | `test`.
//   prefix  8 chars `[a-z2-7]`, stored and shown in the UI; the lookup key.
//   secret  48 alphanumerics (≈ 285 bits); only its SHA-256 is stored and
//           the full key is shown once, at creation.

use super::tokens::{random_alphanumeric, random_from, sha256_hex};

const BRAND: &str = "xrk";
pub const PREFIX_LEN: usize = 8;
const SECRET_LEN: usize = 48;
const PREFIX_ALPHABET: &[u8] = b"abcdefghijklmnopqrstuvwxyz234567";

/// A freshly generated key. `full` goes to the user once; `prefix` and
/// `secret_hash` go to the DB.
#[derive(Debug)]
pub struct GeneratedKey {
	pub full:        String,
	pub prefix:      String,
	pub secret_hash: String,
}

pub fn generate(env: &str) -> GeneratedKey {
	let prefix = random_from(PREFIX_ALPHABET, PREFIX_LEN);
	let secret = random_alphanumeric(SECRET_LEN);
	GeneratedKey { full: format!("{BRAND}_{env}_{prefix}_{secret}"), secret_hash: sha256_hex(&secret), prefix }
}

/// `(prefix, secret)` of a well-formed key, `None` otherwise.
pub fn parse(key: &str) -> Option<(&str, &str)> {
	let mut parts = key.trim().splitn(4, '_');
	let (brand, env, prefix, secret) = (parts.next()?, parts.next()?, parts.next()?, parts.next()?);
	let well_formed = brand == BRAND
		&& matches!(env, "live" | "test")
		&& prefix.len() == PREFIX_LEN
		&& prefix.bytes().all(|byte| PREFIX_ALPHABET.contains(&byte))
		&& secret.len() == SECRET_LEN
		&& secret.bytes().all(|byte| byte.is_ascii_alphanumeric());
	well_formed.then_some((prefix, secret))
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn generated_keys_parse_back_to_their_parts() {
		let key = generate("live");
		assert!(key.full.starts_with("xrk_live_"));
		let (prefix, secret) = parse(&key.full).unwrap();
		assert_eq!(prefix, key.prefix);
		assert_eq!(sha256_hex(secret), key.secret_hash);
	}

	#[test]
	fn malformed_keys_are_rejected() {
		let key = generate("test").full;
		assert!(parse(&key).is_some());
		assert!(parse(&key.replacen("xrk", "abc", 1)).is_none());
		assert!(parse(&key.replacen("test", "prod", 1)).is_none());
		assert!(parse(&key[..key.len() - 1]).is_none());
		assert!(parse("xrk_live_short_secret").is_none());
		assert!(parse("").is_none());
	}
}
