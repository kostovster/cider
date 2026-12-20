//! TOML config loader and shared server-config struct.
//!
//! Secrets (database URLs, API keys) live in
//! sub-structs whose `Debug` impl redacts the inner string —
//! [`SecretString`] is the canonical wrapper.

use std::fmt;
use std::fs;
use std::path::Path;

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use thiserror::Error;
use zeroize::Zeroize as _;

const DEFAULT_HOST: &str = "127.0.0.1";
const DEFAULT_PORT: u16 = 8080;
// 60s sits under systemd's default 90s `TimeoutStopSec`, so a `systemctl restart` during an import usually lets the in-flight copy finish and exits cleanly rather than being SIGKILLed mid-copy.
const DEFAULT_SHUTDOWN_TIMEOUT_SECS: u64 = 60;
const SECRET_DEBUG_DISPLAY: &str = "SecretString(<redacted>)";
/// The text a redacted secret prints as.
pub const SECRET_DISPLAY: &str = "<redacted>";

/// Errors raised by [`load_toml`].
#[derive(Debug, Error)]
pub enum ConfigError {
    /// Could not read the file from disk.
    #[error("read {path}: {source}")]
    Read {
        /// Path that failed to read.
        path: String,
        /// Underlying I/O error.
        #[source]
        source: std::io::Error,
    },
    /// Could not parse the file as TOML.
    #[error("parse {path}: {source}")]
    Parse {
        /// Path whose contents failed to parse.
        path: String,
        /// Underlying deserialisation error.
        #[source]
        source: toml::de::Error,
    },
}

/// Read a TOML file and parse it into `T`.
pub fn load_toml<T>(path: impl AsRef<Path>) -> Result<T, ConfigError>
where
    T: DeserializeOwned,
{
    let path_str = path.as_ref().display().to_string();
    let raw = fs::read_to_string(path.as_ref()).map_err(|source| ConfigError::Read {
        path: path_str.clone(),
        source,
    })?;
    toml::from_str(&raw).map_err(|source| ConfigError::Parse {
        path: path_str,
        source,
    })
}

/// How the `Secure` attribute on the auth cookies is decided.
///
/// `Auto` infers it from the resolved request scheme (trusted-proxy-aware);
/// `Always` / `Never` bypass inference for exotic fronting setups. Serialised
/// lowercase (`auto` / `always` / `never`) in TOML.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "clap", derive(clap::ValueEnum))]
#[serde(rename_all = "lowercase")]
pub enum CookieSecureMode {
    /// Infer `Secure` from the resolved request scheme (the default).
    #[default]
    Auto,
    /// Always set `Secure`, regardless of the resolved scheme.
    Always,
    /// Never set `Secure`, regardless of the resolved scheme.
    Never,
}

/// Shared HTTP-server config block. Per-service configs flatten this in.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ServerConfig {
    /// Bind host (IPv4 or IPv6 literal, or hostname).
    #[serde(default = "ServerConfig::default_host")]
    pub host: String,
    /// Bind port.
    #[serde(default = "ServerConfig::default_port")]
    pub port: u16,
    /// Bounded wait (seconds) on shutdown, from the signal or restart request:
    /// open connections, then in-flight blocking work, before the rest is
    /// abandoned. Defaults to `DEFAULT_SHUTDOWN_TIMEOUT_SECS` (60s).
    #[serde(default = "ServerConfig::default_shutdown_timeout_secs")]
    pub shutdown_timeout_secs: u64,
    /// Trusted reverse-proxy prefixes (CIDR or bare IP). Forwarded scheme /
    /// client-IP headers are honoured only from a peer inside this set; empty
    /// (the default) trusts no proxy, so forwarded headers are ignored.
    #[serde(default)]
    pub trusted_proxies: Vec<String>,
    /// How the `Secure` attribute on the auth cookies is decided. Defaults to
    /// [`CookieSecureMode::Auto`] (trusted-proxy-aware inference).
    #[serde(default)]
    pub cookie_secure: CookieSecureMode,
}

impl ServerConfig {
    fn default_host() -> String {
        DEFAULT_HOST.to_owned()
    }

    const fn default_port() -> u16 {
        DEFAULT_PORT
    }

    const fn default_shutdown_timeout_secs() -> u64 {
        DEFAULT_SHUTDOWN_TIMEOUT_SECS
    }

    /// `<host>:<port>` formatted bind address.
    #[must_use]
    pub fn bind_address(&self) -> String {
        format!("{}:{}", self.host, self.port)
    }

    #[must_use]
    pub const fn shutdown_timeout(&self) -> std::time::Duration {
        std::time::Duration::from_secs(self.shutdown_timeout_secs)
    }
}

impl Default for ServerConfig {
    fn default() -> Self {
        Self {
            host: Self::default_host(),
            port: Self::default_port(),
            shutdown_timeout_secs: Self::default_shutdown_timeout_secs(),
            trusted_proxies: Vec::new(),
            cookie_secure: CookieSecureMode::Auto,
        }
    }
}

/// Wrapper for secret strings: every credential, token, or connection string.
///
/// `Debug` and `Display` redact the inner value; it serialises as a plain
/// string. Zeroized on drop.
#[derive(Clone, Serialize, Deserialize)]
#[serde(transparent)]
pub struct SecretString(String);

impl SecretString {
    pub fn new(s: impl Into<String>) -> Self {
        Self(s.into())
    }

    /// Reveal the inner secret. Use sparingly; never log the result.
    #[must_use]
    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl Drop for SecretString {
    fn drop(&mut self) {
        self.0.zeroize();
    }
}

impl fmt::Debug for SecretString {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(SECRET_DEBUG_DISPLAY)
    }
}

impl fmt::Display for SecretString {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(SECRET_DISPLAY)
    }
}

impl PartialEq for SecretString {
    fn eq(&self, other: &Self) -> bool {
        // Constant-time comparison would be nicer but `subtle` is an
        // extra dep; secrets reaching this comparison are
        // operator-side, not under attacker control.
        self.0 == other.0
    }
}

impl Eq for SecretString {}

impl From<String> for SecretString {
    fn from(s: String) -> Self {
        Self(s)
    }
}

#[cfg(test)]
mod test {
    #![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
    use std::io::Write;

    use super::{ConfigError, CookieSecureMode, SecretString, ServerConfig, load_toml};
    use serde::Deserialize;
    use tempfile::NamedTempFile;

    #[derive(Debug, Deserialize)]
    struct AppConfig {
        #[serde(flatten)]
        server: ServerConfig,
        api_key: SecretString,
    }

    #[test]
    fn server_config_defaults() {
        let c = ServerConfig::default();
        assert_eq!("127.0.0.1", c.host);
        assert_eq!(8080, c.port);
        assert_eq!("127.0.0.1:8080", c.bind_address());
        assert_eq!(
            60, c.shutdown_timeout_secs,
            "default is 60s, under systemd 90s"
        );
        assert_eq!(std::time::Duration::from_mins(1), c.shutdown_timeout());
        assert!(
            c.trusted_proxies.is_empty(),
            "no trusted proxies by default"
        );
        assert_eq!(
            CookieSecureMode::Auto,
            c.cookie_secure,
            "cookie_secure defaults to auto (inference)"
        );
    }

    #[test]
    fn trust_keys_default_when_omitted() {
        let mut omitted = NamedTempFile::new().expect("temp");
        writeln!(omitted, "port = 8080").expect("write");
        let cfg: ServerConfig = load_toml(omitted.path()).expect("parse");
        assert!(
            cfg.trusted_proxies.is_empty(),
            "an absent trusted_proxies key defaults to empty",
        );
        assert_eq!(
            CookieSecureMode::Auto,
            cfg.cookie_secure,
            "an absent cookie_secure key defaults to auto",
        );
    }

    #[test]
    fn trusted_proxies_parse_from_toml() {
        let mut f = NamedTempFile::new().expect("temp");
        writeln!(f, "trusted_proxies = [\"10.0.0.0/8\", \"192.168.0.0/16\"]").expect("write");
        let cfg: ServerConfig = load_toml(f.path()).expect("parse");
        assert_eq!(
            vec!["10.0.0.0/8".to_owned(), "192.168.0.0/16".to_owned()],
            cfg.trusted_proxies,
        );
    }

    #[test]
    fn cookie_secure_parses_always_lowercase() {
        let mut f = NamedTempFile::new().expect("temp");
        writeln!(f, "cookie_secure = \"always\"").expect("write");
        let cfg: ServerConfig = load_toml(f.path()).expect("parse");
        assert_eq!(CookieSecureMode::Always, cfg.cookie_secure);
    }

    #[test]
    fn cookie_secure_parses_never_lowercase() {
        let mut f = NamedTempFile::new().expect("temp");
        writeln!(f, "cookie_secure = \"never\"").expect("write");
        let cfg: ServerConfig = load_toml(f.path()).expect("parse");
        assert_eq!(CookieSecureMode::Never, cfg.cookie_secure);
    }

    #[test]
    fn cookie_secure_rejects_an_unknown_value() {
        let mut f = NamedTempFile::new().expect("temp");
        writeln!(f, "cookie_secure = \"sometimes\"").expect("write");
        let result: Result<ServerConfig, ConfigError> = load_toml(f.path());
        assert!(
            matches!(result, Err(ConfigError::Parse { .. })),
            "an out-of-enum cookie_secure value must be a parse error, not a silent default",
        );
    }

    #[test]
    fn shutdown_timeout_defaults_when_omitted_and_parses_when_set() {
        let mut omitted = NamedTempFile::new().expect("temp");
        writeln!(omitted, "port = 8080").expect("write");
        let defaulted: ServerConfig = load_toml(omitted.path()).expect("parse");
        assert_eq!(
            60, defaulted.shutdown_timeout_secs,
            "an absent key keeps the 60s default",
        );

        let mut set = NamedTempFile::new().expect("temp");
        writeln!(set, "shutdown_timeout_secs = 30").expect("write");
        let overridden: ServerConfig = load_toml(set.path()).expect("parse");
        assert_eq!(
            30, overridden.shutdown_timeout_secs,
            "an explicit value wins"
        );
        assert_eq!(
            std::time::Duration::from_secs(30),
            overridden.shutdown_timeout(),
        );
    }

    #[test]
    fn load_toml_parses_typed_struct() {
        let mut f = NamedTempFile::new().expect("temp");
        writeln!(f, "host = \"0.0.0.0\"\nport = 9090\napi_key = \"sk_test\"").expect("write");
        let cfg: AppConfig = load_toml(f.path()).expect("parse");
        assert_eq!("0.0.0.0", cfg.server.host);
        assert_eq!(9090, cfg.server.port);
        assert_eq!("sk_test", cfg.api_key.expose());
    }

    #[test]
    fn load_toml_missing_file_returns_read_error() {
        let result: Result<ServerConfig, ConfigError> = load_toml("/nonexistent/path/cfg.toml");
        assert!(matches!(result, Err(ConfigError::Read { .. })));
    }

    #[test]
    fn load_toml_malformed_returns_parse_error() {
        let mut f = NamedTempFile::new().expect("temp");
        writeln!(f, "this is not [valid toml = oops").expect("write");
        let result: Result<ServerConfig, ConfigError> = load_toml(f.path());
        assert!(matches!(result, Err(ConfigError::Parse { .. })));
    }

    #[test]
    fn secret_string_debug_redacts() {
        let s = SecretString::new("super-secret-token");
        assert_eq!("SecretString(<redacted>)", format!("{s:?}"));
    }

    #[test]
    fn secret_string_display_redacts() {
        let s = SecretString::new("super-secret-token");
        assert_eq!("<redacted>", format!("{s}"));
    }

    #[test]
    fn secret_string_expose_returns_inner() {
        let s = SecretString::new("super-secret-token");
        assert_eq!("super-secret-token", s.expose());
    }
}
