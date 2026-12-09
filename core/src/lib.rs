//! sim-proxy's core: the intercepting proxy, rules, breakpoints, recorded traffic, the
//! REST/WebSocket API the UI talks to, and the device setup helpers. The desktop app and the
//! `sim-proxy` command both run [`server::start`].

pub mod api;
pub mod breakpoints;
pub mod ca;
pub mod cache;
pub mod certpage;
pub mod cli;
pub mod config;
pub mod devices;
pub mod events;
pub mod flows;
pub mod headers;
pub mod hosts;
pub mod paths;
pub mod proxy;
pub mod replay;
pub mod rules;
pub mod server;
pub mod url;

/// Milliseconds since the Unix epoch, the time format the UI expects.
pub fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}
