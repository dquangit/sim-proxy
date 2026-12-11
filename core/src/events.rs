//! Everything the UI hears about live, as `{ "type": ..., "data": ... }` messages.
use serde::Serialize;

use crate::{apps::AppInfo, breakpoints::PendingView, config::Config, flows::FlowSummary, hosts::HostInfo};

#[derive(Clone, Debug, Serialize)]
#[serde(tag = "type", content = "data", rename_all = "kebab-case")]
pub enum Event {
    Flow(FlowSummary),
    FlowsRemoved { ids: Vec<String> },
    FlowsCleared,
    /// One host's counters changed. The API batches these into `hosts` messages.
    #[serde(skip)]
    HostChanged(HostInfo),
    Hosts(Vec<HostInfo>),
    HostsCleared,
    /// One app's counters changed. Batched like hosts, into `apps` messages.
    #[serde(skip)]
    AppChanged(AppInfo),
    Apps(Vec<AppInfo>),
    AppsCleared,
    Config(Config),
    Rules(Vec<serde_json::Value>),
    BreakpointAdded(PendingView),
    BreakpointRemoved { id: String },
}

pub type Bus = tokio::sync::broadcast::Sender<Event>;

pub fn bus() -> Bus {
    tokio::sync::broadcast::channel(4096).0
}

/// Send to whoever is listening; nobody listening is fine.
pub fn emit(bus: &Bus, event: Event) {
    let _ = bus.send(event);
}
