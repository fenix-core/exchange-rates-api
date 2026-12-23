// src/config/reader.rs
//
// Typed access to configuration variables with error collection. Every
// module reads its settings through a `Reader`, so parsing rules are the
// same everywhere and one startup reports every bad variable at once:
//
//   * unset or empty   → the default.
//   * set and valid    → the value.
//   * set but invalid  → recorded as an error; the default is returned so
//                        reading can go on, and `finish` fails startup.
//
// The source is abstract: `ProcessEnv` in the binary, `MapSource` in tests
// (no process-wide env mutation, which races between test threads).

use std::collections::HashMap;
use std::fmt;
use std::str::FromStr;
use std::time::Duration;

/// Where variables come from.
pub trait EnvSource {
	fn get(&self, key: &str) -> Option<String>;

	/// Contents of a secret file (`*_FILE` variables).
	fn read_file(&self, path: &str) -> std::io::Result<String> {
		std::fs::read_to_string(path)
	}
}

/// The process environment.
#[derive(Debug, Clone, Copy, Default)]
pub struct ProcessEnv;

impl EnvSource for ProcessEnv {
	fn get(&self, key: &str) -> Option<String> {
		std::env::var(key).ok()
	}
}

/// Fixed variables (tests and tools).
#[derive(Debug, Clone, Default)]
pub struct MapSource {
	vars:  HashMap<String, String>,
	files: HashMap<String, String>,
}

impl MapSource {
	pub fn new(pairs: &[(&str, &str)]) -> Self {
		Self {
			vars:  pairs.iter().map(|(key, value)| ((*key).to_string(), (*value).to_string())).collect(),
			files: HashMap::new(),
		}
	}

	/// Serve `contents` as the file at `path`.
	pub fn with_file(mut self, path: &str, contents: &str) -> Self {
		self.files.insert(path.to_string(), contents.to_string());
		self
	}
}

impl EnvSource for MapSource {
	fn get(&self, key: &str) -> Option<String> {
		self.vars.get(key).cloned()
	}

	fn read_file(&self, path: &str) -> std::io::Result<String> {
		self.files
			.get(path)
			.cloned()
			.ok_or_else(|| std::io::Error::new(std::io::ErrorKind::NotFound, "no such file"))
	}
}

/// One invalid variable.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfigError {
	pub key:     String,
	pub message: String,
}

/// Every invalid variable found while loading.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfigErrors(pub Vec<ConfigError>);

impl fmt::Display for ConfigErrors {
	fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
		writeln!(formatter, "invalid configuration ({} problem(s)):", self.0.len())?;
		for error in &self.0 {
			writeln!(formatter, "  - `{}`: {}", error.key, error.message)?;
		}
		Ok(())
	}
}

impl std::error::Error for ConfigErrors {}

const TRUE_VALUES: &[&str] = &["Y", "YES", "TRUE", "T", "1", "ON"];
const FALSE_VALUES: &[&str] = &["N", "NO", "FALSE", "F", "0", "OFF"];

pub struct Reader<'a> {
	source:   &'a dyn EnvSource,
	errors:   Vec<ConfigError>,
	warnings: Vec<String>,
}

impl<'a> Reader<'a> {
	pub fn new(source: &'a dyn EnvSource) -> Self {
		Self { source, errors: Vec::new(), warnings: Vec::new() }
	}

	/// Trimmed value; `None` when unset or blank.
	pub fn string(&self, key: &str) -> Option<String> {
		self.source.get(key).map(|value| value.trim().to_string()).filter(|value| !value.is_empty())
	}

	/// Record a problem with `key`.
	pub fn error(&mut self, key: &str, message: impl Into<String>) {
		self.errors.push(ConfigError { key: key.to_string(), message: message.into() });
	}

	/// Record something worth logging once the subscriber is up.
	pub fn warn(&mut self, message: impl Into<String>) {
		self.warnings.push(message.into());
	}

	/// `Y/YES/TRUE/T/1/ON` or `N/NO/FALSE/F/0/OFF`, case-insensitive.
	pub fn flag(&mut self, key: &str, default: bool) -> bool {
		let Some(value) = self.string(key) else {
			return default;
		};
		let upper = value.to_ascii_uppercase();
		if TRUE_VALUES.contains(&upper.as_str()) {
			true
		} else if FALSE_VALUES.contains(&upper.as_str()) {
			false
		} else {
			self.error(key, format!("`{value}` is not a boolean (use Y/N, true/false, 1/0)"));
			default
		}
	}

	/// Any `FromStr` value.
	pub fn parse<T: FromStr>(&mut self, key: &str, default: T) -> T {
		match self.string(key) {
			None => default,
			Some(value) => match value.parse() {
				Ok(parsed) => parsed,
				Err(_) => {
					self.error(key, format!("`{value}` is not a valid {}", short_type_name::<T>()));
					default
				}
			},
		}
	}

	/// A number that must be ≥ 1.
	pub fn positive<T>(&mut self, key: &str, default: T) -> T
	where
		T: FromStr + PartialOrd + From<u8>,
	{
		let Some(raw) = self.string(key) else {
			return default;
		};
		match raw.parse::<T>() {
			Ok(value) if value >= T::from(1) => value,
			_ => {
				self.error(key, format!("`{raw}` must be a whole number ≥ 1"));
				default
			}
		}
	}

	/// Positive whole seconds.
	pub fn seconds(&mut self, key: &str, default: Duration) -> Duration {
		match self.string(key) {
			None => default,
			Some(_) => Duration::from_secs(self.positive(key, default.as_secs().max(1))),
		}
	}

	/// One of `allowed` (case-insensitive), returned in its canonical form.
	pub fn one_of(&mut self, key: &str, allowed: &[&'static str], default: &'static str) -> &'static str {
		let Some(value) = self.string(key) else {
			return default;
		};
		match allowed.iter().find(|option| option.eq_ignore_ascii_case(&value)) {
			Some(option) => option,
			None => {
				self.error(key, format!("`{value}` is not one of {allowed:?}"));
				default
			}
		}
	}

	/// A secret with docker-secrets support: `{key}_FILE` (file contents,
	/// trailing whitespace trimmed) wins over `{key}`. An unreadable file
	/// falls back to `{key}` when that is set, and is an error otherwise —
	/// a missing secret mount must not boot a half-configured service.
	pub fn secret(&mut self, key: &str) -> Option<String> {
		let file_key = format!("{key}_FILE");
		if let Some(path) = self.string(&file_key) {
			match self.source.read_file(&path) {
				Ok(contents) => {
					let contents = contents.trim_end().to_string();
					if !contents.is_empty() {
						return Some(contents);
					}
				}
				Err(error) => {
					if self.string(key).is_none() {
						self.error(&file_key, format!("cannot read `{path}`: {error}"));
						return None;
					}
					self.warn(format!("`{file_key}`: cannot read `{path}` ({error}); using `{key}`."));
				}
			}
		}
		self.string(key)
	}

	/// A secret that, when set, must be at least `min_len` bytes. Too short
	/// is an error rather than "feature off": whoever set it meant to turn
	/// the feature on.
	pub fn secret_min_len(&mut self, key: &str, min_len: usize) -> Option<String> {
		let secret = self.secret(key)?;
		if secret.len() < min_len {
			self.error(key, format!("must be at least {min_len} characters (got {})", secret.len()));
			return None;
		}
		Some(secret)
	}

	/// Warnings gathered while reading (log them after tracing is set up).
	pub fn take_warnings(&mut self) -> Vec<String> {
		std::mem::take(&mut self.warnings)
	}

	/// `Err` with every problem found, if any.
	pub fn finish(self) -> Result<Vec<String>, ConfigErrors> {
		if self.errors.is_empty() {
			Ok(self.warnings)
		} else {
			Err(ConfigErrors(self.errors))
		}
	}
}

fn short_type_name<T>() -> &'static str {
	let full = std::any::type_name::<T>();
	full.rsplit("::").next().unwrap_or(full)
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn unset_and_blank_values_use_the_default() {
		let source = MapSource::new(&[("BLANK", "   ")]);
		let mut reader = Reader::new(&source);
		assert!(reader.flag("MISSING", true));
		assert!(!reader.flag("BLANK", false));
		assert_eq!(reader.positive::<u32>("BLANK", 7), 7);
		assert_eq!(reader.seconds("MISSING", Duration::from_secs(5)), Duration::from_secs(5));
		assert!(reader.finish().is_ok());
	}

	#[test]
	fn valid_values_are_parsed() {
		let source = MapSource::new(&[
			("FLAG_ON", "yes"),
			("FLAG_OFF", "off"),
			("COUNT", " 12 "),
			("SECS", "30"),
			("MODE", "PERSISTENT"),
		]);
		let mut reader = Reader::new(&source);
		assert!(reader.flag("FLAG_ON", false));
		assert!(!reader.flag("FLAG_OFF", true));
		assert_eq!(reader.positive::<u32>("COUNT", 1), 12);
		assert_eq!(reader.seconds("SECS", Duration::from_secs(1)), Duration::from_secs(30));
		assert_eq!(reader.one_of("MODE", &["auto", "persistent"], "auto"), "persistent");
		assert!(reader.finish().is_ok());
	}

	#[test]
	fn every_invalid_value_is_reported() {
		let source = MapSource::new(&[("FLAG", "maybe"), ("COUNT", "0"), ("PORT", "http"), ("MODE", "other")]);
		let mut reader = Reader::new(&source);
		assert!(reader.flag("FLAG", true), "default returned so reading goes on");
		reader.positive::<u32>("COUNT", 1);
		reader.parse::<u16>("PORT", 8181);
		reader.one_of("MODE", &["auto"], "auto");
		let errors = reader.finish().unwrap_err();
		let keys: Vec<&str> = errors.0.iter().map(|error| error.key.as_str()).collect();
		assert_eq!(keys, ["FLAG", "COUNT", "PORT", "MODE"]);
		let rendered = errors.to_string();
		assert!(rendered.contains("4 problem(s)") && rendered.contains("`PORT`"), "{rendered}");
	}

	#[test]
	fn secrets_prefer_the_file_and_check_length() {
		let source = MapSource::new(&[("DB_PASSWORD_FILE", "/run/secrets/db"), ("DB_PASSWORD", "plain"), ("SHORT", "abc")])
			.with_file("/run/secrets/db", "from-file\n");
		let mut reader = Reader::new(&source);
		assert_eq!(reader.secret("DB_PASSWORD").as_deref(), Some("from-file"));
		assert_eq!(reader.secret_min_len("SHORT", 32), None);
		assert_eq!(reader.secret_min_len("MISSING", 32), None);
		let errors = reader.finish().unwrap_err();
		assert_eq!(errors.0.len(), 1);
		assert_eq!(errors.0[0].key, "SHORT");
		assert!(!errors.to_string().contains("abc"), "secret values never appear in errors");
	}

	#[test]
	fn unreadable_secret_files_fall_back_or_fail() {
		let source = MapSource::new(&[("A_FILE", "/missing"), ("A", "fallback"), ("B_FILE", "/missing")]);
		let mut reader = Reader::new(&source);
		assert_eq!(reader.secret("A").as_deref(), Some("fallback"));
		assert_eq!(reader.secret("B"), None);
		let errors = reader.finish().unwrap_err();
		assert_eq!(errors.0.len(), 1);
		assert_eq!(errors.0[0].key, "B_FILE");
	}
}
