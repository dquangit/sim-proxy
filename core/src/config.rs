//! Settings saved in `config.json`: which hosts are intercepted, and "Disable cache".
use serde::{Deserialize, Serialize};

use crate::paths::config_path;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum TlsMode {
    /// Intercept HTTPS for every host except `passthrough`.
    #[default]
    All,
    /// Intercept only `interceptOnly`; tunnel everything else untouched.
    Only,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct TlsConfig {
    pub mode: TlsMode,
    pub passthrough: Vec<String>,
    pub intercept_only: Vec<String>,
}

impl Default for TlsConfig {
    fn default() -> Self {
        Self { mode: TlsMode::All, passthrough: DEFAULT_PASSTHROUGH.iter().map(|s| s.to_string()).collect(), intercept_only: vec![] }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
pub struct Config {
    pub tls: TlsConfig,
    /// Strip caching headers both ways so the app always downloads a fresh, full response.
    pub no_cache: bool,
}

/// Apple services pin their certificates. With the Mac system proxy on (needed for the iOS
/// simulator), intercepting them would break iCloud, push and the App Store on the Mac itself.
pub const DEFAULT_PASSTHROUGH: &[&str] =
    &["*.apple.com", "*.icloud.com", "*.mzstatic.com", "*.apple-cloudkit.com", "*.cdn-apple.com", "*.icloud-content.com"];

/// The saved settings; missing fields take their defaults, and an unreadable file gives the defaults.
pub fn load_config() -> Config {
    std::fs::read_to_string(config_path()).ok().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default()
}

pub fn save_config(config: &Config) -> std::io::Result<()> {
    std::fs::write(config_path(), serde_json::to_string_pretty(config).expect("config serializes"))
}
