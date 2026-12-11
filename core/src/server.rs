//! The proxy plus the UI/API server: what both the `sim-proxy` command and the app run.
use std::{fmt, sync::Arc, time::Duration};

use tokio::task::JoinHandle;

use crate::{
    api,
    breakpoints::BreakpointManager,
    ca::Ca,
    config::load_config,
    events,
    flows::FlowStore,
    hosts::HostStore,
    paths::rules_path,
    proxy::{Listener, Proxy},
    rules::store::RuleStore,
};

pub struct ServerOptions {
    /// Proxy port. Devices are pointed at it, so it is never changed silently.
    pub port: u16,
    pub ui_port: u16,
    /// If `ui_port` is taken, listen on any free port instead of failing.
    pub ui_port_fallback: bool,
}

#[derive(Debug)]
pub enum StartError {
    /// The proxy port is taken, usually by another sim-proxy.
    PortInUse(u16),
    Other(String),
}

impl fmt::Display for StartError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            StartError::PortInUse(p) => write!(f, "Port {p} is already in use. Is another sim-proxy running?"),
            StartError::Other(e) => f.write_str(e),
        }
    }
}

impl std::error::Error for StartError {}

pub struct Server {
    pub proxy: Arc<Proxy>,
    pub ui_port: u16,
    pub url: String,
    listener: Listener,
    api: JoinHandle<()>,
}

impl Server {
    /// Resume anything paused, and stop listening.
    pub fn stop(&self) {
        self.proxy.breakpoints.resume_all();
        self.listener.stop();
        self.api.abort();
    }
}

/// The TLS implementation: ring. rustls marks it deprecated because it has no post-quantum key
/// exchange; phones then agree on classic X25519, which is fine for a local debugging proxy, and
/// ring keeps the app much smaller than aws-lc-rs.
#[allow(deprecated)]
pub fn crypto_provider() -> Arc<rustls::crypto::CryptoProvider> {
    Arc::new(rustls::crypto::ring::default_provider())
}

/// Use ring for TLS everywhere. Safe to call more than once.
pub fn init_crypto() {
    let _ = rustls::crypto::CryptoProvider::install_default((*crypto_provider()).clone());
}

pub async fn start(opts: ServerOptions) -> Result<Server, StartError> {
    init_crypto();
    crate::raise_fd_limit();
    let bus = events::bus();
    let ca = Ca::load_or_create().map_err(StartError::Other)?;
    let proxy = Proxy::new(
        ca,
        RuleStore::new(Some(rules_path()), bus.clone()),
        FlowStore::new(5000, bus.clone()),
        BreakpointManager::new(Duration::from_secs(5 * 60), bus.clone()),
        HostStore::new(2000, bus.clone()),
        load_config(),
        bus,
    );
    let listener = proxy.listen(opts.port).await.map_err(|e| match e.kind() {
        std::io::ErrorKind::AddrInUse => StartError::PortInUse(opts.port),
        _ => StartError::Other(format!("Could not listen on port {}: {e}", opts.port)),
    })?;
    let (ui_port, api) = api::start(proxy.clone(), opts.ui_port, opts.ui_port_fallback)
        .await
        .map_err(|e| StartError::Other(format!("Could not start the UI on port {}: {e}", opts.ui_port)))?;
    Ok(Server { proxy, ui_port, url: format!("http://127.0.0.1:{ui_port}"), listener, api })
}
