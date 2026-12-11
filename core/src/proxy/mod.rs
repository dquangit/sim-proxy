//! The intercepting proxy. One port takes plain HTTP proxy requests, `CONNECT` tunnels (HTTPS,
//! decrypted or passed through per host) and direct requests for the certificate page.
mod body;
mod handler;
mod tls;
mod upgrade;

use std::{
    net::SocketAddr,
    sync::{atomic::AtomicU16, atomic::Ordering, Arc, RwLock},
    time::Duration,
};

pub use body::{collect as collect_body, decode_body, Body, BoxError};
pub use handler::route;
use hyper_rustls::HttpsConnector;
use hyper_util::client::legacy::{connect::HttpConnector, Client as HttpClient};
use tokio::{net::TcpListener, task::JoinHandle};

use crate::{
    apps::{app_allowed, AppOutcome, AppResolver, AppStore, ClientApp},
    breakpoints::BreakpointManager,
    ca::Ca,
    config::{AppsMode, Config},
    events::Bus,
    flows::FlowStore,
    hosts::{is_intercepted, HostStore},
    rules::store::RuleStore,
};

/// Header the composer adds so replays are tagged; stripped before going upstream.
pub const REPLAY_HEADER: &str = "x-sim-proxy-replay";
/// Largest request or response body recorded and offered to rules.
pub const MAX_BODY: usize = 50 * 1024 * 1024;

pub struct Proxy {
    pub ca: Ca,
    pub rules: RuleStore,
    pub flows: FlowStore,
    pub breakpoints: BreakpointManager,
    pub hosts: HostStore,
    pub apps: AppStore,
    resolver: Arc<AppResolver>,
    pub bus: Bus,
    config: RwLock<Config>,
    port: AtomicU16,
    client: HttpClient<HttpsConnector<HttpConnector>, Body>,
    upstream_tls: Arc<rustls::ClientConfig>,
    /// `1.1 sim-proxy-<random>`, added to every request sent upstream. Seeing our own value on
    /// an incoming request means it came back to us: a loop.
    via: http::HeaderValue,
    loops_logged: std::sync::Mutex<std::collections::HashSet<String>>,
}

/// TLS settings for talking to real servers: the Mac's trusted certificates, plus any extra
/// roots (tests use these for their own local HTTPS servers).
fn upstream_tls(extra_roots: &[rustls::pki_types::CertificateDer<'static>]) -> rustls::ClientConfig {
    let mut roots = rustls::RootCertStore::empty();
    for cert in rustls_native_certs::load_native_certs().certs {
        let _ = roots.add(cert);
    }
    for cert in extra_roots {
        let _ = roots.add(cert.clone());
    }
    rustls::ClientConfig::builder_with_provider(crate::server::crypto_provider())
        .with_safe_default_protocol_versions()
        .expect("ring supports the default TLS versions")
        .with_root_certificates(roots)
        .with_no_client_auth()
}

impl Proxy {
    pub fn new(ca: Ca, rules: RuleStore, flows: FlowStore, breakpoints: BreakpointManager, hosts: HostStore, config: Config, bus: Bus) -> Arc<Proxy> {
        Self::with_roots(ca, rules, flows, breakpoints, hosts, config, bus, &[])
    }

    #[allow(clippy::too_many_arguments)]
    pub fn with_roots(
        ca: Ca,
        rules: RuleStore,
        flows: FlowStore,
        breakpoints: BreakpointManager,
        hosts: HostStore,
        config: Config,
        bus: Bus,
        extra_roots: &[rustls::pki_types::CertificateDer<'static>],
    ) -> Arc<Proxy> {
        let tls = upstream_tls(extra_roots);
        let mut http = HttpConnector::new();
        http.enforce_http(false);
        http.set_nodelay(true);
        http.set_connect_timeout(Some(Duration::from_secs(30)));
        let https = hyper_rustls::HttpsConnectorBuilder::new()
            .with_tls_config(tls.clone())
            .https_or_http()
            .enable_http1()
            .enable_http2()
            .wrap_connector(http);
        let client = HttpClient::builder(hyper_util::rt::TokioExecutor::new()).pool_idle_timeout(Duration::from_secs(30)).build(https);
        let mut ws_tls = tls;
        ws_tls.alpn_protocols = vec![b"http/1.1".to_vec()];
        Arc::new(Proxy {
            ca,
            rules,
            flows,
            breakpoints,
            hosts,
            apps: AppStore::new(500, bus.clone()),
            resolver: Arc::default(),
            bus,
            config: RwLock::new(config),
            port: AtomicU16::new(0),
            client,
            upstream_tls: Arc::new(ws_tls),
            via: http::HeaderValue::from_str(&format!("1.1 sim-proxy-{}", &uuid::Uuid::new_v4().simple().to_string()[..8])).expect("ASCII"),
            loops_logged: Default::default(),
        })
    }

    pub fn config(&self) -> Config {
        self.config.read().unwrap().clone()
    }

    /// Takes effect for the next request or connection; nothing restarts.
    pub fn set_config(&self, config: Config) {
        *self.config.write().unwrap() = config;
    }

    /// Whether to decrypt and record `host` for this client: the host must be intercepted, and
    /// so must the client's app when only some apps are. Every decision counts toward the app.
    pub(crate) async fn decide(self: &Arc<Self>, client: &Client, host: &str) -> bool {
        let config = self.config();
        let host_ok = is_intercepted(&config.tls, host);
        if client.peer.is_none() {
            return host_ok;
        }
        let outcome = |yes: bool| if yes { AppOutcome::Intercepted } else { AppOutcome::Tunnelled };
        if config.apps.mode == AppsMode::All && config.apps.except.is_empty() {
            // Don't hold the connection up: look the app up on the side, for the Apps list.
            let (me, client) = (self.clone(), client.clone());
            tokio::spawn(async move {
                if let Some(app) = client.app(&me).await {
                    me.apps.see(&app, outcome(host_ok));
                }
            });
            return host_ok;
        }
        let app = client.app(self).await;
        let yes = host_ok && app_allowed(&config.apps, app.as_ref());
        if let Some(app) = &app {
            self.apps.see(app, outcome(yes));
        }
        yes
    }

    /// Mark a request we're about to send upstream as having been through this proxy.
    pub(crate) fn add_via(&self, headers: &mut http::HeaderMap) {
        headers.append(http::header::VIA, self.via.clone());
    }

    /// The request already went through this proxy once, so passing it on again would loop.
    pub(crate) fn is_loop(&self, headers: &http::HeaderMap) -> bool {
        let ours = self.via.to_str().unwrap_or_default();
        headers.get_all(http::header::VIA).iter().filter_map(|v| v.to_str().ok()).any(|v| v.split(',').any(|hop| hop.trim() == ours))
    }

    /// Say once per host that requests are looping back, and why that usually happens.
    pub(crate) fn log_loop(&self, host: &str) {
        if self.loops_logged.lock().unwrap().insert(host.to_string()) {
            eprintln!(
                "[sim-proxy] a request for {host} came back to sim-proxy, so it was stopped. Something on this Mac (a VPN, filter or firewall) is sending sim-proxy's own outgoing traffic back to the system proxy."
            );
        }
    }

    pub fn port(&self) -> u16 {
        self.port.load(Ordering::Relaxed)
    }

    /// Listen on every interface (so phones on the same Wi-Fi can connect) on `port`, or any
    /// free port for 0.
    pub async fn listen(self: &Arc<Self>, port: u16) -> std::io::Result<Listener> {
        let listener = bind_all_interfaces(port)?;
        let port = listener.local_addr()?.port();
        self.port.store(port, Ordering::Relaxed);
        let me = self.clone();
        let task = tokio::spawn(async move {
            loop {
                let (stream, peer) = match listener.accept().await {
                    Ok(c) => c,
                    Err(_) => {
                        // Out of file descriptors and the like: back off instead of spinning.
                        tokio::time::sleep(Duration::from_millis(50)).await;
                        continue;
                    }
                };
                let _ = stream.set_nodelay(true);
                let me = me.clone();
                tokio::spawn(async move { handler::serve_client(me, stream, peer).await });
            }
        });
        Ok(Listener { port, task })
    }
}

/// Who a connection came from. The app is looked up once per connection, when first needed.
#[derive(Clone)]
pub struct Client {
    pub ip: String,
    peer: Option<SocketAddr>,
    app: Arc<tokio::sync::OnceCell<ClientApp>>,
}

impl Client {
    pub fn from_peer(peer: SocketAddr) -> Self {
        Client { ip: peer.ip().to_canonical().to_string(), peer: Some(peer), app: Arc::default() }
    }

    /// sim-proxy itself, for replays: no app to look up.
    pub fn local() -> Self {
        Client { ip: "127.0.0.1".into(), peer: None, app: Arc::default() }
    }

    pub async fn app(&self, proxy: &Proxy) -> Option<ClientApp> {
        let peer = self.peer?;
        Some(self.app.get_or_init(|| proxy.resolver.identify(peer, proxy.port())).await.clone())
    }
}

pub struct Listener {
    pub port: u16,
    task: JoinHandle<()>,
}

impl Listener {
    /// Stop taking new connections.
    pub fn stop(&self) {
        self.task.abort();
    }
}

impl Drop for Listener {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// IPv6 and IPv4 on one socket, falling back to IPv4 alone.
fn bind_all_interfaces(port: u16) -> std::io::Result<TcpListener> {
    use socket2::{Domain, Protocol, Socket, Type};
    let make = |domain: Domain, addr: SocketAddr| -> std::io::Result<TcpListener> {
        let socket = Socket::new(domain, Type::STREAM, Some(Protocol::TCP))?;
        if domain == Domain::IPV6 {
            socket.set_only_v6(false)?;
        }
        socket.set_reuse_address(true)?;
        socket.bind(&addr.into())?;
        socket.listen(1024)?;
        socket.set_nonblocking(true)?;
        TcpListener::from_std(socket.into())
    };
    match make(Domain::IPV6, SocketAddr::from(([0u16; 8], port))) {
        Ok(l) => Ok(l),
        Err(e) if e.kind() == std::io::ErrorKind::AddrInUse => Err(e),
        Err(_) => make(Domain::IPV4, SocketAddr::from(([0, 0, 0, 0], port))),
    }
}
