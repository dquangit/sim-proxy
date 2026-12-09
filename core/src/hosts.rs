//! Which hosts are intercepted, and every host the proxy has seen.
use std::sync::Mutex;

use indexmap::IndexMap;
use serde::Serialize;

use crate::{
    config::{TlsConfig, TlsMode},
    events::{emit, Bus, Event},
    now_ms,
};

/// `*` matches any run of characters, dots included, so `*.example.com` covers
/// `a.b.example.com` but not `example.com` itself. Case-insensitive.
pub fn host_pattern_matches(pattern: &str, host: &str) -> bool {
    let p = pattern.trim().to_ascii_lowercase();
    if p.is_empty() {
        return false;
    }
    let source = p.split('*').map(regex::escape).collect::<Vec<_>>().join(".*");
    regex::Regex::new(&format!("^{source}$")).map(|re| re.is_match(&host.to_ascii_lowercase())).unwrap_or(false)
}

/// The first pattern in `patterns` that covers `host`, if any.
pub fn covering_pattern<'a>(patterns: &'a [String], host: &str) -> Option<&'a String> {
    patterns.iter().find(|p| host_pattern_matches(p, host))
}

/// Whether sim-proxy should decrypt, record and apply rules to traffic for `host`.
pub fn is_intercepted(tls: &TlsConfig, host: &str) -> bool {
    match tls.mode {
        TlsMode::Only => covering_pattern(&tls.intercept_only, host).is_some(),
        TlsMode::All => covering_pattern(&tls.passthrough, host).is_none(),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HostOutcome {
    Intercepted,
    Tunnelled,
    TlsError,
}

#[derive(Clone, Debug, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct HostInfo {
    pub host: String,
    pub first_seen: i64,
    pub last_seen: i64,
    pub intercepted: u64,
    pub tunnelled: u64,
    pub tls_errors: u64,
}

/// Every host seen, most recently seen last, so the UI can offer to change which are intercepted.
pub struct HostStore {
    hosts: Mutex<IndexMap<String, HostInfo>>,
    limit: usize,
    bus: Bus,
}

impl HostStore {
    pub fn new(limit: usize, bus: Bus) -> Self {
        Self { hosts: Mutex::new(IndexMap::new()), limit, bus }
    }

    pub fn see(&self, raw_host: &str, outcome: HostOutcome) {
        let host = raw_host.trim().to_ascii_lowercase();
        let host = host.trim_start_matches('[').trim_end_matches(']').to_string();
        if host.is_empty() {
            return;
        }
        let now = now_ms();
        let info = {
            let mut hosts = self.hosts.lock().unwrap();
            let mut info = hosts.shift_remove(&host).unwrap_or(HostInfo {
                host: host.clone(),
                first_seen: now,
                last_seen: now,
                intercepted: 0,
                tunnelled: 0,
                tls_errors: 0,
            });
            info.last_seen = now;
            match outcome {
                HostOutcome::Intercepted => info.intercepted += 1,
                HostOutcome::Tunnelled => info.tunnelled += 1,
                HostOutcome::TlsError => info.tls_errors += 1,
            }
            hosts.insert(host, info.clone());
            if hosts.len() > self.limit {
                hosts.shift_remove_index(0);
            }
            info
        };
        emit(&self.bus, Event::HostChanged(info));
    }

    pub fn list(&self) -> Vec<HostInfo> {
        self.hosts.lock().unwrap().values().cloned().collect()
    }

    pub fn clear(&self) {
        self.hosts.lock().unwrap().clear();
        emit(&self.bus, Event::HostsCleared);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::events::bus;

    fn tls(mode: TlsMode) -> TlsConfig {
        TlsConfig { mode, passthrough: vec!["*.apple.com".into()], intercept_only: vec!["*.example.test".into(), "api.example.com".into()] }
    }

    #[test]
    fn matches_exact_hosts_case_insensitively() {
        assert!(host_pattern_matches("api.example.com", "API.example.com"));
        assert!(!host_pattern_matches("api.example.com", "api.example.co"));
    }

    #[test]
    fn star_spans_dots_but_not_the_bare_domain() {
        assert!(host_pattern_matches("*.example.com", "a.b.example.com"));
        assert!(!host_pattern_matches("*.example.com", "example.com"));
        assert!(!host_pattern_matches("*.example.com", "evilexample.com"));
    }

    #[test]
    fn treats_regex_characters_literally() {
        assert!(host_pattern_matches("a+b.com", "a+b.com"));
        assert!(!host_pattern_matches("a.com", "abcom"));
    }

    #[test]
    fn intercepts_by_mode() {
        assert!(is_intercepted(&tls(TlsMode::All), "api.example.test"));
        assert!(!is_intercepted(&tls(TlsMode::All), "gs.apple.com"));
        assert!(is_intercepted(&tls(TlsMode::Only), "app-my.example.test"));
        assert!(is_intercepted(&tls(TlsMode::Only), "api.example.com"));
        assert!(!is_intercepted(&tls(TlsMode::Only), "firebase.googleapis.com"));
        let t = tls(TlsMode::Only);
        assert_eq!(covering_pattern(&t.intercept_only, "x.example.test").map(String::as_str), Some("*.example.test"));
        assert_eq!(covering_pattern(&t.intercept_only, "example.test"), None);
    }

    #[test]
    fn counts_outcomes_and_drops_the_least_recently_seen() {
        let store = HostStore::new(2, bus());
        store.see("A.example.com", HostOutcome::Intercepted);
        store.see("a.example.com", HostOutcome::Tunnelled);
        store.see("b.example.com", HostOutcome::TlsError);
        store.see("a.example.com", HostOutcome::Intercepted);
        store.see("c.example.com", HostOutcome::Tunnelled);
        let list = store.list();
        let mut names: Vec<_> = list.iter().map(|h| h.host.as_str()).collect();
        names.sort();
        assert_eq!(names, ["a.example.com", "c.example.com"]);
        let a = list.iter().find(|h| h.host == "a.example.com").unwrap();
        assert_eq!((a.intercepted, a.tunnelled, a.tls_errors), (2, 1, 0));
    }
}
