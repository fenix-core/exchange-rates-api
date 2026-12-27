// src/auth/tokens.rs
//
// Random secrets and their at-rest form. Refresh tokens and API key
// secrets are high-entropy random strings, so a plain SHA-256 is enough to
// store them (no salt / slow hash needed, unlike passwords) and lets the
// lookup be an indexed equality.

use rand::distr::{Alphanumeric, SampleString};
use rand::RngExt;
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;

/// Lowercase hex SHA-256.
pub fn sha256_hex(value: &str) -> String {
	Sha256::digest(value.as_bytes()).iter().map(|byte| format!("{byte:02x}")).collect()
}

/// Constant-time comparison of two hex digests.
pub fn digest_matches(stored: &str, computed: &str) -> bool {
	stored.as_bytes().ct_eq(computed.as_bytes()).into()
}

/// `length` random `[A-Za-z0-9]` characters (≈ 5.95 bits each).
pub fn random_alphanumeric(length: usize) -> String {
	Alphanumeric.sample_string(&mut rand::rng(), length)
}

/// `length` random characters from `alphabet`.
pub fn random_from(alphabet: &[u8], length: usize) -> String {
	let mut rng = rand::rng();
	(0..length).map(|_| char::from(alphabet[rng.random_range(0..alphabet.len())])).collect()
}

/// Opaque refresh token: 64 alphanumerics ≈ 380 bits.
pub fn new_refresh_token() -> String {
	random_alphanumeric(64)
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn digests_are_hex_and_compare_in_constant_time() {
		let digest = sha256_hex("abc");
		assert_eq!(digest, "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");
		assert!(digest_matches(&digest, &sha256_hex("abc")));
		assert!(!digest_matches(&digest, &sha256_hex("abd")));
	}

	#[test]
	fn random_strings_have_the_requested_shape() {
		let token = new_refresh_token();
		assert_eq!(token.len(), 64);
		assert!(token.chars().all(|character| character.is_ascii_alphanumeric()));
		assert_ne!(token, new_refresh_token());
		assert!(random_from(b"ab", 16).chars().all(|character| character == 'a' || character == 'b'));
	}
}
