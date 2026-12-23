// src/config/mod.rs
//
// Typed configuration, read once at startup and validated as a whole.
//
//   * `reader` — the parsing rules (`Reader`) and the variable sources
//     (`ProcessEnv`, `MapSource` for tests).
//   * `app`    — `AppConfig`: every setting of the binary, grouped by area.
//     Each area's struct lives in its own module (`DatabaseConfig` in
//     `db`, `AuthConfig` in `auth`, …) and knows how to read itself.
//
// A set-but-invalid variable stops the binary with the full list of
// problems; unset or empty variables take their documented defaults.

mod app;
mod reader;

pub use app::{AllowedOrigins, AppConfig, AppMode, AppRole, Loaded, ServerConfig, Settings};
pub use reader::{ConfigError, ConfigErrors, EnvSource, MapSource, ProcessEnv, Reader};
