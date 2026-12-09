//! The ordered rule list, saved as `rules.json` and announced on every change.
use std::{path::PathBuf, sync::Arc, sync::RwLock};

use super::types::Rule;
use crate::events::{emit, Bus, Event};

pub struct RuleStore {
    /// Exactly what the UI sent, so it gets back what it saved.
    raw: RwLock<Vec<serde_json::Value>>,
    parsed: RwLock<Arc<Vec<Rule>>>,
    file: Option<PathBuf>,
    bus: Bus,
}

impl RuleStore {
    pub fn new(file: Option<PathBuf>, bus: Bus) -> Self {
        let raw: Vec<serde_json::Value> = file
            .as_ref()
            .and_then(|f| std::fs::read_to_string(f).ok())
            .and_then(|s| match serde_json::from_str(&s) {
                Ok(v) => Some(v),
                Err(e) => {
                    eprintln!("[sim-proxy] could not read the rules file, starting with no rules: {e}");
                    None
                }
            })
            .unwrap_or_default();
        let parsed = Arc::new(raw.iter().filter_map(Rule::from_json).collect());
        Self { raw: RwLock::new(raw), parsed: RwLock::new(parsed), file, bus }
    }

    pub fn all_json(&self) -> Vec<serde_json::Value> {
        self.raw.read().unwrap().clone()
    }

    /// The rules the proxy applies.
    pub fn rules(&self) -> Arc<Vec<Rule>> {
        self.parsed.read().unwrap().clone()
    }

    pub fn replace(&self, rules: Vec<serde_json::Value>) -> std::io::Result<()> {
        if let Some(file) = &self.file {
            let tmp = file.with_extension("json.tmp");
            std::fs::write(&tmp, serde_json::to_string_pretty(&rules).expect("rules serialize"))?;
            std::fs::rename(&tmp, file)?;
        }
        *self.parsed.write().unwrap() = Arc::new(rules.iter().filter_map(Rule::from_json).collect());
        *self.raw.write().unwrap() = rules.clone();
        emit(&self.bus, Event::Rules(rules));
        Ok(())
    }
}
