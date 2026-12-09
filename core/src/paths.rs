//! Where sim-proxy keeps its CA, rules, settings and saved Mac proxy settings.
use std::path::PathBuf;

/// `$SIM_PROXY_HOME`, or `~/.sim-proxy`. Created if missing.
pub fn home_dir() -> PathBuf {
    let dir = match std::env::var_os("SIM_PROXY_HOME") {
        Some(d) if !d.is_empty() => PathBuf::from(d),
        _ => user_home().join(".sim-proxy"),
    };
    let _ = std::fs::create_dir_all(&dir);
    dir
}

pub fn user_home() -> PathBuf {
    std::env::var_os("HOME").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("."))
}

pub fn ca_key_path() -> PathBuf {
    home_dir().join("ca.key")
}
pub fn ca_cert_path() -> PathBuf {
    home_dir().join("ca.pem")
}
pub fn rules_path() -> PathBuf {
    home_dir().join("rules.json")
}
pub fn config_path() -> PathBuf {
    home_dir().join("config.json")
}
pub fn proxy_backup_path() -> PathBuf {
    home_dir().join("system-proxy-backup.json")
}
