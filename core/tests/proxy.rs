//! The proxy end to end: a local backend, sim-proxy in front of it, and real HTTP(S) clients.
use std::{
    convert::Infallible,
    io::Write,
    sync::{Arc, Mutex, OnceLock},
    time::Duration,
};

use bytes::Bytes;
use http_body_util::{BodyExt, Full};
use hyper::{body::Incoming, service::service_fn, Request, Response};
use hyper_util::rt::{TokioExecutor, TokioIo};
use serde_json::{json, Value};
use sim_proxy_core::{
    apps::AppKind,
    breakpoints::{BreakpointManager, Decision, EditedMessage},
    ca::Ca,
    certpage::lan_addresses,
    config::{AppsConfig, AppsMode, Config, TlsConfig, TlsMode},
    events,
    flows::{Flow, FlowState, FlowStore},
    headers,
    hosts::HostStore,
    proxy::{Listener, Proxy},
    replay::{replay, ReplayRequest},
    rules::store::RuleStore,
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

#[derive(Clone, Debug)]
struct Seen {
    method: String,
    url: String,
    headers: http::HeaderMap,
    body: String,
}

struct Fixture {
    proxy: Arc<Proxy>,
    _listener: Listener,
    upstream: String,
    upstream_https: String,
    seen: Arc<Mutex<Vec<Seen>>>,
    ca_pem: String,
    client: reqwest::Client,
}

/// One CA for every test, made once: tests run in parallel and must not race to create it.
fn ca() -> Ca {
    static PEMS: OnceLock<(String, String, std::path::PathBuf)> = OnceLock::new();
    let (cert, key, path) = PEMS.get_or_init(|| {
        let dir = std::env::temp_dir().join(format!("sim-proxy-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::env::set_var("SIM_PROXY_HOME", &dir);
        let ca = Ca::load_or_create().unwrap();
        (ca.cert_pem.clone(), std::fs::read_to_string(dir.join("ca.key")).unwrap(), ca.cert_path.clone())
    });
    Ca::from_pem(cert, key, path.clone()).unwrap()
}

async fn backend(req: Request<Incoming>, seen: Arc<Mutex<Vec<Seen>>>) -> Result<Response<Full<Bytes>>, Infallible> {
    let (parts, body) = req.into_parts();
    let body = String::from_utf8_lossy(&body.collect().await.unwrap().to_bytes()).into_owned();
    let path = parts.uri.path().to_string();
    seen.lock().unwrap().push(Seen { method: parts.method.to_string(), url: parts.uri.to_string(), headers: parts.headers.clone(), body: body.clone() });
    let res = Response::builder();
    Ok(match path.as_str() {
        "/cached" => res
            .header("content-type", "application/json")
            .header("etag", "\"v1\"")
            .header("last-modified", "Mon, 01 Dec 2026 00:00:00 GMT")
            .header("cache-control", "max-age=3600")
            .body(Full::new(Bytes::from(r#"{"cached":true}"#))),
        "/gzip" => {
            let mut gz = flate2::write::GzEncoder::new(vec![], flate2::Compression::default());
            gz.write_all(br#"{"points":120,"name":"Ann"}"#).unwrap();
            res.header("content-type", "application/json").header("content-encoding", "gzip").body(Full::new(Bytes::from(gz.finish().unwrap())))
        }
        _ => res.header("content-type", "application/json").body(Full::new(Bytes::from(json!({ "points": 120, "name": "Ann", "echo": body }).to_string()))),
    }
    .unwrap())
}

/// A plain HTTP backend, and an HTTPS one with a certificate from the sim-proxy CA.
async fn start_backends(ca: &Ca, seen: Arc<Mutex<Vec<Seen>>>) -> (String, String) {
    let plain = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let secure = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let urls = (format!("http://127.0.0.1:{}", plain.local_addr().unwrap().port()), format!("https://127.0.0.1:{}", secure.local_addr().unwrap().port()));
    let s = seen.clone();
    tokio::spawn(async move {
        loop {
            let (stream, _) = plain.accept().await.unwrap();
            let s = s.clone();
            tokio::spawn(async move {
                let svc = service_fn(move |req| backend(req, s.clone()));
                let _ = hyper::server::conn::http1::Builder::new().serve_connection(TokioIo::new(stream), svc).with_upgrades().await;
            });
        }
    });
    let tls = tokio_rustls::TlsAcceptor::from(ca.server_config("127.0.0.1").unwrap());
    tokio::spawn(async move {
        loop {
            let (stream, _) = secure.accept().await.unwrap();
            let (s, tls) = (seen.clone(), tls.clone());
            tokio::spawn(async move {
                let Ok(stream) = tls.accept(stream).await else { return };
                let svc = service_fn(move |req| backend(req, s.clone()));
                let _ = hyper_util::server::conn::auto::Builder::new(TokioExecutor::new()).serve_connection(TokioIo::new(stream), svc).await;
            });
        }
    });
    urls
}

fn client_for(proxy_port: u16, ca_pem: Option<&str>) -> reqwest::Client {
    let mut b = reqwest::Client::builder().no_proxy().proxy(reqwest::Proxy::all(format!("http://127.0.0.1:{proxy_port}")).unwrap()).timeout(Duration::from_secs(20));
    if let Some(pem) = ca_pem {
        b = b.tls_built_in_root_certs(false).add_root_certificate(reqwest::Certificate::from_pem(pem.as_bytes()).unwrap());
    }
    b.build().unwrap()
}

async fn fixture() -> Fixture {
    sim_proxy_core::server::init_crypto();
    let ca = ca();
    let ca_pem = ca.cert_pem.clone();
    let seen = Arc::new(Mutex::new(vec![]));
    let (upstream, upstream_https) = start_backends(&ca, seen.clone()).await;
    let bus = events::bus();
    let ca_root = rustls::pki_types::pem::PemObject::from_pem_slice(ca_pem.as_bytes()).map(|d: rustls::pki_types::CertificateDer| d.into_owned()).unwrap();
    let proxy = Proxy::with_roots(
        ca,
        RuleStore::new(None, bus.clone()),
        FlowStore::new(5000, bus.clone()),
        BreakpointManager::new(Duration::from_secs(10), bus.clone()),
        HostStore::new(2000, bus.clone()),
        Config::default(),
        bus,
        &[ca_root],
    );
    let listener = proxy.listen(0).await.unwrap();
    let client = client_for(listener.port, Some(&ca_pem));
    Fixture { proxy, _listener: listener, upstream, upstream_https, seen, ca_pem, client }
}

impl Fixture {
    fn rules(&self, rules: Value) {
        self.proxy.rules.replace(rules.as_array().unwrap().clone()).unwrap();
    }
    fn seen(&self) -> Vec<Seen> {
        self.seen.lock().unwrap().clone()
    }
    async fn get(&self, path: &str) -> reqwest::Response {
        self.client.get(format!("{}{path}", self.upstream)).send().await.unwrap()
    }
    async fn done_flow(&self) -> Flow {
        wait_for(|| self.proxy.flows.all().into_iter().find(|f| f.state == FlowState::Done)).await
    }
    async fn paused(&self) -> sim_proxy_core::breakpoints::PendingBreakpoint {
        wait_for(|| self.proxy.breakpoints.list().into_iter().next()).await
    }
}

async fn wait_for<T>(mut f: impl FnMut() -> Option<T>) -> T {
    for _ in 0..300 {
        if let Some(v) = f() {
            return v;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("timed out");
}

fn rule(extra: Value) -> Value {
    let mut r = json!({ "id": "r", "name": "rule", "enabled": true, "match": {} });
    r.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
    r
}

#[tokio::test]
async fn passes_traffic_through_and_records_the_flow() {
    let fx = fixture().await;
    let res = fx.get("/profile").await;
    assert_eq!(res.status(), 200);
    assert_eq!(res.json::<Value>().await.unwrap()["points"], 120);
    let flow = fx.done_flow().await;
    assert_eq!(flow.url, format!("{}/profile", fx.upstream));
    assert_eq!(flow.response.as_ref().unwrap().status_code, 200);
    assert!(flow.request_sent.is_none() && flow.response_original.is_none());
    assert_eq!(flow.http_version.as_deref(), Some("1.1"));
}

#[tokio::test]
async fn answers_from_a_mock_rule_without_calling_the_backend() {
    let fx = fixture().await;
    fx.rules(json!([rule(json!({ "name": "Empty", "type": "mock", "match": { "path": "/stores" }, "status": 404, "headers": {}, "body": "{\"error\":\"none\"}" }))]));
    let res = fx.get("/stores").await;
    assert_eq!(res.status(), 404);
    assert_eq!(res.headers()["content-type"], "application/json");
    assert_eq!(res.json::<Value>().await.unwrap(), json!({ "error": "none" }));
    assert!(fx.seen().is_empty());
    assert!(fx.done_flow().await.tags.contains(&"mock: Empty".to_string()));
}

#[tokio::test]
async fn intercepts_https_with_the_ca_over_http2() {
    let fx = fixture().await;
    fx.rules(json!([rule(json!({ "name": "tls", "type": "mock", "match": { "host": "api.example.test" }, "status": 200, "headers": {}, "body": "secure" }))]));
    let res = fx.client.get("https://api.example.test/hello").send().await.unwrap();
    assert_eq!(res.version(), http::Version::HTTP_2);
    assert_eq!(res.text().await.unwrap(), "secure");
    assert_eq!(fx.done_flow().await.http_version.as_deref(), Some("2.0"));
}

#[tokio::test]
async fn intercepts_https_to_a_real_https_backend() {
    let fx = fixture().await;
    let res = fx.client.get(format!("{}/profile", fx.upstream_https)).send().await.unwrap();
    assert_eq!(res.json::<Value>().await.unwrap()["name"], "Ann");
    let flow = fx.done_flow().await;
    assert!(flow.url.starts_with("https://127.0.0.1:"));
    assert_eq!(fx.seen().len(), 1);
}

#[tokio::test]
async fn rewrites_a_gzipped_json_response_and_keeps_the_original() {
    let fx = fixture().await;
    fx.rules(json!([rule(json!({ "name": "Zero points", "type": "rewrite", "phase": "response", "actions": [
        { "type": "jsonSet", "path": "points", "value": 0 }, { "type": "setStatus", "status": 503 }
    ] }))]));
    let res = fx.get("/gzip").await;
    assert_eq!(res.status(), 503);
    assert_eq!(res.json::<Value>().await.unwrap(), json!({ "points": 0, "name": "Ann" }));
    let flow = fx.done_flow().await;
    assert_eq!(flow.response_original.as_ref().unwrap().status_code, 200);
    assert_eq!(serde_json::from_slice::<Value>(&flow.response.as_ref().unwrap().body).unwrap(), json!({ "points": 0, "name": "Ann" }));
    assert!(flow.tags.contains(&"rewrite: Zero points".to_string()));
}

#[tokio::test]
async fn records_a_gzipped_response_decoded_and_passes_it_on_as_sent() {
    let fx = fixture().await;
    let res = fx.client.get(format!("{}/gzip", fx.upstream)).header("accept-encoding", "gzip").send().await.unwrap();
    assert_eq!(res.json::<Value>().await.unwrap()["name"], "Ann");
    let flow = fx.done_flow().await;
    assert_eq!(&flow.response.as_ref().unwrap().body[..], br#"{"points":120,"name":"Ann"}"#);
    assert_eq!(headers::get(&flow.response.unwrap().headers, "content-encoding").as_deref(), Some("gzip"));
}

#[tokio::test]
async fn rewrites_a_request_before_it_goes_upstream() {
    let fx = fixture().await;
    fx.rules(json!([rule(json!({ "name": "auth", "type": "rewrite", "phase": "request", "actions": [
        { "type": "setHeader", "name": "Authorization", "value": "Bearer expired" }, { "type": "setBody", "body": "changed" }
    ] }))]));
    fx.client.post(format!("{}/echo", fx.upstream)).body("original").send().await.unwrap().text().await.unwrap();
    let seen = fx.seen();
    assert_eq!(seen[0].headers["authorization"], "Bearer expired");
    assert_eq!(seen[0].body, "changed");
    let flow = fx.done_flow().await;
    assert_eq!(&flow.request.body[..], b"original");
    assert_eq!(&flow.request_sent.unwrap().body[..], b"changed");
}

#[tokio::test]
async fn pauses_a_request_at_a_breakpoint_and_sends_the_edited_version() {
    let fx = Arc::new(fixture().await);
    fx.rules(json!([rule(json!({ "name": "bp", "type": "breakpoint", "phases": ["request"] }))]));
    let f = fx.clone();
    let pending = tokio::spawn(async move { f.client.post(format!("{}/echo", f.upstream)).body("hello").send().await.unwrap().json::<Value>().await.unwrap() });
    let bp = fx.paused().await;
    assert_eq!(&bp.message.body[..], b"hello");
    assert_eq!(fx.proxy.flows.get(&bp.flow_id).unwrap().state, FlowState::Paused);
    let mut h = bp.message.headers.clone();
    h.insert("x-edited".into(), "yes".into());
    let edited = EditedMessage { url: Some(format!("{}/edited", fx.upstream)), headers: h, body: Some("edited body".into()), ..Default::default() };
    assert!(fx.proxy.breakpoints.decide(&bp.id, Decision::Resume { message: Some(edited) }));
    assert_eq!(pending.await.unwrap()["echo"], "edited body");
    let seen = fx.seen();
    assert_eq!(seen[0].url, "/edited");
    assert_eq!(seen[0].headers["x-edited"], "yes");
}

#[tokio::test]
async fn pauses_a_response_at_a_breakpoint_and_returns_the_edited_one() {
    let fx = Arc::new(fixture().await);
    fx.rules(json!([rule(json!({ "name": "bp", "type": "breakpoint", "phases": ["response"] }))]));
    let f = fx.clone();
    let pending = tokio::spawn(async move { f.get("/profile").await });
    let bp = fx.paused().await;
    let h = headers::from_json(&json!({ "content-type": "text/plain" }));
    fx.proxy.breakpoints.decide(&bp.id, Decision::Resume { message: Some(EditedMessage { status_code: Some(401), headers: h, body: Some("nope".into()), ..Default::default() }) });
    let res = pending.await.unwrap();
    assert_eq!(res.status(), 401);
    assert_eq!(res.text().await.unwrap(), "nope");
}

#[tokio::test]
async fn keeps_the_original_body_when_only_the_headers_were_edited_at_a_breakpoint() {
    let fx = Arc::new(fixture().await);
    fx.rules(json!([rule(json!({ "name": "bp", "type": "breakpoint", "phases": ["response"] }))]));
    let f = fx.clone();
    let pending = tokio::spawn(async move { f.get("/gzip").await });
    let bp = fx.paused().await;
    let mut headers = bp.message.headers.clone();
    headers.insert("x-edited".into(), "yes".into());
    fx.proxy.breakpoints.decide(&bp.id, Decision::Resume { message: Some(EditedMessage { headers, ..Default::default() }) });
    let res = pending.await.unwrap();
    assert_eq!(res.headers()["x-edited"], "yes");
    assert_eq!(res.text().await.unwrap(), r#"{"points":120,"name":"Ann"}"#);
}

#[tokio::test]
async fn decodes_the_body_when_its_encoding_header_was_removed_at_a_breakpoint() {
    let fx = Arc::new(fixture().await);
    fx.rules(json!([rule(json!({ "name": "bp", "type": "breakpoint", "phases": ["request", "response"] }))]));
    let mut gz = flate2::write::GzEncoder::new(vec![], flate2::Compression::default());
    gz.write_all(b"hello").unwrap();
    let body = gz.finish().unwrap();
    let f = fx.clone();
    let pending = tokio::spawn(async move { f.client.post(format!("{}/gzip", f.upstream)).header("content-encoding", "gzip").body(body).send().await.unwrap() });
    for _ in ["request", "response"] {
        let bp = fx.paused().await;
        let mut headers = bp.message.headers.clone();
        assert!(headers.shift_remove("content-encoding").is_some());
        fx.proxy.breakpoints.decide(&bp.id, Decision::Resume { message: Some(EditedMessage { headers, ..Default::default() }) });
    }
    let res = pending.await.unwrap();
    assert!(!res.headers().contains_key("content-encoding"));
    assert_eq!(res.text().await.unwrap(), r#"{"points":120,"name":"Ann"}"#);
    let seen = fx.seen();
    assert!(!seen[0].headers.contains_key("content-encoding"));
    assert_eq!(seen[0].body, "hello");
}

/// The UI hears about changes from a task that can fall behind; what it missed must still arrive.
#[tokio::test]
async fn starts_the_ui_over_after_a_burst_it_could_not_follow() {
    let fx = fixture().await;
    let (port, _task) = sim_proxy_core::api::start(fx.proxy.clone(), 0, false).await.unwrap();
    let mut ws = tokio::net::TcpStream::connect(("127.0.0.1", port)).await.unwrap();
    ws.write_all(
        b"GET /ws HTTP/1.1\r\nHost: 127.0.0.1\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: MDAwMDAwMDAwMDAwMDAwMA==\r\nSec-WebSocket-Version: 13\r\n\r\n",
    )
    .await
    .unwrap();
    let mut heard = String::new();
    async fn hear(ws: &mut tokio::net::TcpStream, heard: &mut String, what: &str) {
        let mut buf = [0; 4096];
        while !heard.contains(what) {
            let n = tokio::time::timeout(Duration::from_secs(5), ws.read(&mut buf)).await.unwrap_or_else(|_| panic!("never heard {what}")).unwrap();
            assert_ne!(n, 0, "closed before {what}");
            heard.push_str(&String::from_utf8_lossy(&buf[..n]));
        }
    }
    hear(&mut ws, &mut heard, r#""noCache":false"#).await;

    // Nothing else runs until the next await, so the change is pushed out before anyone reads it.
    let config = Config { no_cache: true, ..Config::default() };
    fx.proxy.set_config(config.clone());
    events::emit(&fx.proxy.bus, events::Event::Config(config));
    for _ in 0..5000 {
        events::emit(&fx.proxy.bus, events::Event::FlowsCleared);
    }
    heard.clear();
    hear(&mut ws, &mut heard, r#""noCache":true"#).await;
    assert!(heard.contains(r#""type":"hello""#));
}

#[tokio::test]
async fn replies_from_a_request_breakpoint_without_calling_upstream() {
    let fx = Arc::new(fixture().await);
    fx.rules(json!([rule(json!({ "name": "bp", "type": "breakpoint", "phases": ["request"] }))]));
    let f = fx.clone();
    let pending = tokio::spawn(async move { f.get("/profile").await });
    let bp = fx.paused().await;
    fx.proxy.breakpoints.decide(&bp.id, Decision::Reply { message: EditedMessage { status_code: Some(500), body: Some("boom".into()), ..Default::default() } });
    let res = pending.await.unwrap();
    assert_eq!(res.status(), 500);
    assert_eq!(res.text().await.unwrap(), "boom");
    assert!(fx.seen().is_empty());
}

#[tokio::test]
async fn aborts_at_a_breakpoint_by_closing_the_connection() {
    let fx = Arc::new(fixture().await);
    fx.rules(json!([rule(json!({ "name": "bp", "type": "breakpoint", "phases": ["request"] }))]));
    let f = fx.clone();
    let pending = tokio::spawn(async move { f.client.get(format!("{}/profile", f.upstream)).send().await });
    let bp = fx.paused().await;
    fx.proxy.breakpoints.decide(&bp.id, Decision::Abort);
    assert!(pending.await.unwrap().is_err());
    assert!(fx.seen().is_empty());
    let flow = wait_for(|| fx.proxy.flows.all().into_iter().find(|f| f.state == FlowState::Aborted)).await;
    assert_eq!(flow.error.as_deref(), Some("Aborted at breakpoint"));
}

#[tokio::test]
async fn fails_a_request_with_a_rewrite_rule() {
    let fx = fixture().await;
    fx.rules(json!([rule(json!({ "name": "down", "type": "rewrite", "phase": "request", "actions": [{ "type": "fail", "kind": "reset" }] }))]));
    assert!(fx.client.get(format!("{}/profile", fx.upstream)).send().await.is_err());
    let flow = wait_for(|| fx.proxy.flows.all().into_iter().find(|f| f.state == FlowState::Aborted)).await;
    assert_eq!(flow.error.as_deref(), Some("Failed by rule (reset)"));
}

fn only(hosts: &[&str]) -> Config {
    Config { tls: TlsConfig { mode: TlsMode::Only, passthrough: vec![], intercept_only: hosts.iter().map(|h| h.to_string()).collect() }, ..Config::default() }
}

#[tokio::test]
async fn in_only_mode_passes_other_hosts_on_untouched_and_unrecorded() {
    let fx = fixture().await;
    fx.rules(json!([rule(json!({ "name": "never", "type": "mock", "status": 418, "headers": {}, "body": "mocked" }))]));
    fx.proxy.set_config(only(&["*.example.test"]));
    let res = fx.client.get(format!("{}/profile", fx.upstream)).header("x-sim-proxy-replay", "1").send().await.unwrap();
    assert_eq!(res.status(), 200);
    assert!(!fx.seen()[0].headers.contains_key("x-sim-proxy-replay"));
    assert!(fx.proxy.flows.all().is_empty());
    let hosts = fx.proxy.hosts.list();
    assert_eq!((hosts[0].host.as_str(), hosts[0].tunnelled, hosts[0].intercepted), ("127.0.0.1", 1, 0));

    // HTTPS to a host that isn't intercepted is tunnelled: the client sees the backend's own certificate.
    let res = fx.client.get(format!("{}/profile", fx.upstream_https)).send().await.unwrap();
    assert_eq!(res.status(), 200);
    assert!(fx.proxy.flows.all().is_empty());
    assert_eq!(fx.proxy.hosts.list()[0].tunnelled, 2);

    fx.proxy.set_config(only(&["127.0.0.1"]));
    assert_eq!(fx.get("/profile").await.status(), 418);
    fx.done_flow().await;
    assert_eq!(fx.proxy.hosts.list()[0].intercepted, 1);
}

#[tokio::test]
async fn disables_caching_both_ways_when_no_cache_is_on() {
    let fx = fixture().await;
    fx.proxy.set_config(Config { no_cache: true, ..Config::default() });
    let res = fx
        .client
        .get(format!("{}/cached", fx.upstream))
        .header("if-none-match", "\"v1\"")
        .header("if-modified-since", "Mon, 01 Dec 2026 00:00:00 GMT")
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 200);
    let seen = fx.seen();
    assert!(!seen[0].headers.contains_key("if-none-match") && !seen[0].headers.contains_key("if-modified-since"));
    assert_eq!(seen[0].headers["cache-control"], "no-cache");
    assert!(!res.headers().contains_key("etag") && !res.headers().contains_key("last-modified"));
    assert!(res.headers()["cache-control"].to_str().unwrap().contains("no-store"));
    assert_eq!(res.json::<Value>().await.unwrap(), json!({ "cached": true }));
    assert_eq!(headers::get(&fx.done_flow().await.response_original.unwrap().headers, "etag").as_deref(), Some("\"v1\""));

    fx.proxy.set_config(Config::default());
    fx.seen.lock().unwrap().clear();
    let plain = fx.client.get(format!("{}/cached", fx.upstream)).header("if-none-match", "\"v1\"").send().await.unwrap();
    assert_eq!(fx.seen()[0].headers["if-none-match"], "\"v1\"");
    assert_eq!(plain.headers()["etag"], "\"v1\"");
}

#[tokio::test]
async fn replays_a_request_through_the_proxy_and_tags_it() {
    let fx = fixture().await;
    let req = ReplayRequest {
        method: "post".into(),
        url: format!("{}/echo", fx.upstream),
        headers: headers::from_json(&json!({ "content-type": "text/plain", "host": "stale" })),
        body: Some("again".into()),
    };
    let res = replay(&fx.proxy, req).await.unwrap();
    assert_eq!(res["statusCode"], 200);
    assert_eq!(serde_json::from_str::<Value>(res["body"]["text"].as_str().unwrap()).unwrap()["echo"], "again");
    assert_eq!(fx.seen()[0].method, "POST");
    assert!(!fx.seen()[0].headers.contains_key("x-sim-proxy-replay"));
    assert!(fx.done_flow().await.tags.contains(&"replay".to_string()));
}

#[tokio::test]
async fn records_a_tls_error_when_the_device_does_not_trust_the_ca() {
    let fx = fixture().await;
    let untrusting = client_for(fx.proxy.port(), None);
    assert!(untrusting.get("https://api.example.test/").send().await.is_err());
    let flow = wait_for(|| fx.proxy.flows.all().into_iter().find(|f| f.state == FlowState::TlsError)).await;
    assert_eq!((flow.method.as_str(), flow.url.as_str()), ("TLS", "api.example.test"));
    assert!(flow.error.unwrap().contains("rejected the sim-proxy certificate"));
    assert_eq!(fx.proxy.hosts.list()[0].tls_errors, 1);
}

#[tokio::test]
async fn passes_websockets_through() {
    let fx = fixture().await;
    // A backend that switches protocols and then echoes bytes.
    let ws = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let ws_port = ws.local_addr().unwrap().port();
    tokio::spawn(async move {
        let (mut s, _) = ws.accept().await.unwrap();
        let mut buf = vec![0u8; 4096];
        let mut head = vec![];
        while !head.ends_with(b"\r\n\r\n") {
            let n = s.read(&mut buf).await.unwrap();
            head.extend_from_slice(&buf[..n]);
        }
        s.write_all(b"HTTP/1.1 101 Switching Protocols\r\nConnection: Upgrade\r\nUpgrade: websocket\r\n\r\n").await.unwrap();
        loop {
            let n = s.read(&mut buf).await.unwrap();
            if n == 0 {
                return;
            }
            s.write_all(&buf[..n]).await.unwrap();
        }
    });
    let mut c = tokio::net::TcpStream::connect(("127.0.0.1", fx.proxy.port())).await.unwrap();
    c.write_all(format!("GET http://127.0.0.1:{ws_port}/socket HTTP/1.1\r\nHost: 127.0.0.1:{ws_port}\r\nConnection: Upgrade\r\nUpgrade: websocket\r\n\r\n").as_bytes())
        .await
        .unwrap();
    let mut buf = vec![0u8; 4096];
    let n = c.read(&mut buf).await.unwrap();
    assert!(String::from_utf8_lossy(&buf[..n]).starts_with("HTTP/1.1 101"));
    c.write_all(b"ping").await.unwrap();
    let n = c.read(&mut buf).await.unwrap();
    assert_eq!(&buf[..n], b"ping");
}

// ---------- the certificate page, for phones on the same Wi-Fi ----------

async fn direct(fx: &Fixture, host: &str, path: &str) -> reqwest::Response {
    reqwest::Client::builder().no_proxy().build().unwrap().get(format!("http://{host}:{}{path}", fx.proxy.port())).send().await.unwrap()
}

#[tokio::test]
async fn answers_a_request_sent_straight_to_the_proxy_port_with_the_install_page() {
    let fx = fixture().await;
    let page = direct(&fx, "127.0.0.1", "/").await;
    assert_eq!(page.status(), 200);
    assert!(page.headers()["content-type"].to_str().unwrap().contains("text/html"));
    let html = page.text().await.unwrap();
    assert!(html.contains("href=\"/ca.pem\"") && html.contains("href=\"/ca.crt\"") && html.contains("Certificate Trust Settings"));
    for file in ["ca.pem", "ca.crt"] {
        let res = direct(&fx, "127.0.0.1", &format!("/{file}")).await;
        assert_eq!(res.headers()["content-type"], "application/x-x509-ca-cert");
        assert_eq!(res.headers()["content-disposition"], format!("attachment; filename=\"sim-proxy-{file}\""));
        assert_eq!(res.text().await.unwrap(), fx.ca_pem);
    }
    assert!(fx.proxy.flows.all().is_empty() && fx.seen().is_empty());
}

#[tokio::test]
async fn answers_on_the_macs_wifi_address_and_names_it() {
    let fx = fixture().await;
    let Some(lan) = lan_addresses().into_iter().next() else { return };
    assert!(direct(&fx, &lan, "/").await.text().await.unwrap().contains(&lan));
    assert_eq!(direct(&fx, &lan, "/ca.pem").await.text().await.unwrap(), fx.ca_pem);
}

#[tokio::test]
async fn serves_sim_proxy_cert_through_the_proxy_whichever_hosts_are_intercepted() {
    let fx = fixture().await;
    for config in [Config::default(), only(&["*.example.test"])] {
        fx.proxy.set_config(config);
        let page = fx.client.get("http://sim-proxy.cert/").send().await.unwrap();
        assert_eq!(page.status(), 200);
        assert!(page.text().await.unwrap().contains("href=\"/ca.pem\""));
        assert_eq!(fx.client.get("http://sim-proxy.cert/ca.pem").send().await.unwrap().text().await.unwrap(), fx.ca_pem);
    }
    assert!(fx.proxy.flows.all().is_empty());
    assert!(fx.proxy.hosts.list().iter().all(|h| h.host != "sim-proxy.cert"));
}

#[tokio::test]
async fn never_serves_the_private_key() {
    let fx = fixture().await;
    for path in ["/ca.key", "/../ca.key", "/ca.pem?key=1"] {
        assert!(!direct(&fx, "127.0.0.1", path).await.text().await.unwrap().contains("PRIVATE KEY"));
    }
}

/// Stands in for whatever on the Mac sends port-80 traffic back to the system proxy: every
/// connection to the returned port is piped into the proxy. Counts the connections.
async fn redirect_to(proxy_port: u16) -> (u16, Arc<std::sync::atomic::AtomicUsize>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let count = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let c = count.clone();
    tokio::spawn(async move {
        while let Ok((mut inbound, _)) = listener.accept().await {
            c.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            tokio::spawn(async move {
                if let Ok(mut outbound) = tokio::net::TcpStream::connect(("127.0.0.1", proxy_port)).await {
                    let _ = tokio::io::copy_bidirectional(&mut inbound, &mut outbound).await;
                }
            });
        }
    });
    (port, count)
}

#[tokio::test]
async fn stops_a_request_that_comes_back_to_the_proxy() {
    let fx = fixture().await;
    let (port, connections) = redirect_to(fx.proxy.port()).await;
    let url = format!("http://127.0.0.1:{port}/loop");
    for config in [Config::default(), only(&["*.example.test"])] {
        fx.proxy.set_config(config);
        let started = std::time::Instant::now();
        let res = fx.client.get(&url).timeout(Duration::from_secs(5)).send().await.unwrap();
        assert_eq!(res.status(), 508);
        assert!(res.text().await.unwrap().contains("came back to sim-proxy"));
        assert!(started.elapsed() < Duration::from_secs(3));
    }
    assert!(connections.load(std::sync::atomic::Ordering::SeqCst) <= 2, "one pass per request, not a loop");
}

#[tokio::test]
async fn marks_forwarded_requests_with_its_own_via() {
    let fx = fixture().await;
    fx.get("/profile").await;
    fx.proxy.set_config(only(&["*.example.test"]));
    fx.get("/profile").await;
    let seen = fx.seen();
    assert_eq!(seen.len(), 2);
    for s in seen {
        let via: Vec<_> = s.headers.get_all("via").iter().map(|v| v.to_str().unwrap().to_string()).collect();
        assert_eq!(via.len(), 1, "{via:?}");
        assert!(via[0].starts_with("1.1 sim-proxy-"), "{via:?}");
    }
}

#[tokio::test]
async fn passes_on_a_request_that_went_through_another_sim_proxy() {
    let fx = fixture().await;
    let res = fx.client.get(format!("{}/profile", fx.upstream)).header("via", "1.1 sim-proxy-someone-else").send().await.unwrap();
    assert_eq!(res.status(), 200);
    assert_eq!(fx.seen()[0].headers.get_all("via").iter().count(), 2);
}

#[tokio::test]
async fn refuses_a_tunnel_to_itself() {
    let fx = fixture().await;
    let port = fx.proxy.port();
    let mut s = tokio::net::TcpStream::connect(("127.0.0.1", port)).await.unwrap();
    s.write_all(format!("CONNECT 127.0.0.1:{port} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n\r\n").as_bytes()).await.unwrap();
    let mut buf = [0u8; 64];
    let n = tokio::time::timeout(Duration::from_secs(3), s.read(&mut buf)).await.unwrap().unwrap();
    assert!(String::from_utf8_lossy(&buf[..n]).starts_with("HTTP/1.1 508"), "{}", String::from_utf8_lossy(&buf[..n]));
}

fn only_apps(apps: &[&str]) -> Config {
    Config { apps: AppsConfig { mode: AppsMode::Only, only: apps.iter().map(|a| a.to_string()).collect(), ..AppsConfig::default() }, ..Config::default() }
}

#[tokio::test]
async fn intercepts_only_the_chosen_apps() {
    let fx = fixture().await;
    // Every app: intercepted, and the flow says which app sent it (this test process).
    assert_eq!(fx.get("/profile").await.status(), 200);
    let app = fx.done_flow().await.app.expect("the flow names its app");
    assert_eq!(app.kind, AppKind::Mac);
    let seen = wait_for(|| fx.proxy.apps.list().into_iter().find(|a| a.app.key == app.key)).await;
    assert_eq!(seen.intercepted, 1);

    // Only another app: this one's HTTPS is tunnelled (the client sees the backend's own
    // certificate) and plain HTTP is passed on, neither recorded.
    fx.proxy.flows.clear();
    fx.proxy.set_config(only_apps(&["simulator:*"]));
    let res = fx.client.get(format!("{}/profile", fx.upstream_https)).send().await.unwrap();
    assert_eq!(res.status(), 200);
    assert_eq!(fx.get("/profile").await.status(), 200);
    assert!(fx.proxy.flows.all().is_empty());
    let seen = fx.proxy.apps.list().into_iter().find(|a| a.app.key == app.key).unwrap();
    assert_eq!((seen.intercepted, seen.tunnelled), (1, 2));

    // Listing this app intercepts it again.
    fx.proxy.set_config(only_apps(&[app.key.as_str()]));
    assert_eq!(fx.get("/profile").await.status(), 200);
    assert_eq!(fx.done_flow().await.app.unwrap().key, app.key);

    // Every app except this one: passed on again.
    fx.proxy.flows.clear();
    fx.proxy.set_config(Config { apps: AppsConfig { except: vec![app.key.clone()], ..AppsConfig::default() }, ..Config::default() });
    assert_eq!(fx.get("/profile").await.status(), 200);
    assert!(fx.proxy.flows.all().is_empty());
}

#[tokio::test]
async fn replays_are_not_filtered_by_app() {
    let fx = fixture().await;
    fx.proxy.set_config(only_apps(&["simulator:nothing-here"]));
    let req = ReplayRequest { method: "GET".into(), url: format!("{}/profile", fx.upstream), headers: Default::default(), body: None };
    replay(&fx.proxy, req).await.unwrap();
    let flow = fx.done_flow().await;
    assert!(flow.app.is_none());
}
