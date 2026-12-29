//! One client connection, and what happens to each request on it.
use std::{net::SocketAddr, sync::Arc, time::Duration};

use bytes::Bytes;
use http::{header, HeaderValue as HttpHeaderValue, Method, Request, Response, StatusCode, Version};
use http_body_util::BodyExt;
use hyper::{body::Incoming, service::service_fn};
use hyper_util::rt::{TokioExecutor, TokioIo};
use tokio::io::{AsyncRead, AsyncWrite};

use super::{
    body::{boxed, collect, decode_body, full, Body, BoxError},
    tls, upgrade, Client, Proxy, MAX_BODY, REPLAY_HEADER,
};
use crate::{
    breakpoints::{Decision, EditedMessage, PausedMessage},
    cache::{no_cache_request, no_cache_response},
    certpage::{cert_page_response, is_cert_page_request},
    config::Config,
    flows::{Flow, FlowState, StoredMessage, StoredResponse},
    headers::{self, drop_length_headers, lower_keys, strip_hop_by_hop, HeaderMap, HeaderValue},
    hosts::HostOutcome,
    now_ms,
    rules::{
        engine::{apply_rewrites, find_breakpoint, find_mock},
        types::{FailKind, Message, MockRule, Phase, RequestInfo},
    },
    url::{hostname_of, Url},
};

/// Who is connected, and where their requests go when they don't say.
pub(super) struct Ctx {
    pub client: Client,
    pub scheme: &'static str,
    /// `host:port` from the CONNECT that opened this connection.
    pub target: Option<String>,
}

pub(super) async fn serve_client(proxy: Arc<Proxy>, stream: tokio::net::TcpStream, peer: SocketAddr) {
    let ctx = Ctx { client: Client::from_peer(peer), scheme: "http", target: None };
    serve(proxy, stream, ctx, false).await;
}

/// Serve HTTP on `io` until the client is done with it.
pub(super) async fn serve<I>(proxy: Arc<Proxy>, io: I, ctx: Ctx, h2: bool)
where
    I: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    let ctx = Arc::new(ctx);
    let svc = service_fn(move |req| handle(proxy.clone(), ctx.clone(), req));
    let io = TokioIo::new(io);
    if h2 {
        let _ = hyper::server::conn::http2::Builder::new(TokioExecutor::new()).serve_connection(io, svc).await;
    } else {
        let _ = hyper::server::conn::http1::Builder::new().keep_alive(true).serve_connection(io, svc).with_upgrades().await;
    }
}

fn version_str(v: Version) -> &'static str {
    match v {
        Version::HTTP_09 => "0.9",
        Version::HTTP_10 => "1.0",
        Version::HTTP_2 => "2.0",
        Version::HTTP_3 => "3.0",
        _ => "1.1",
    }
}

fn text(status: StatusCode, msg: &str) -> Response<Body> {
    let mut res = Response::new(full(msg.to_string()));
    *res.status_mut() = status;
    res.headers_mut().insert(header::CONTENT_TYPE, HttpHeaderValue::from_static("text/plain; charset=utf-8"));
    res
}

/// The full URL a request is for: absolute in a proxy request, or from the Host header (or the
/// CONNECT target) inside a tunnel and for requests sent straight to the proxy.
fn request_url<B>(req: &Request<B>, ctx: &Ctx) -> Option<String> {
    let uri = req.uri();
    if uri.scheme().is_some() && uri.authority().is_some() {
        return Url::parse(&uri.to_string()).map(|u| u.to_url_string());
    }
    let authority = uri
        .authority()
        .map(|a| a.to_string())
        .or_else(|| req.headers().get(header::HOST).and_then(|h| h.to_str().ok()).map(str::to_string))
        .or_else(|| ctx.target.clone())?;
    let pq = uri.path_and_query().map(|p| p.as_str()).unwrap_or("/");
    Url::parse(&format!("{}://{}{}", ctx.scheme, authority, pq)).map(|u| u.to_url_string())
}

fn is_upgrade<B>(req: &Request<B>) -> bool {
    req.headers().contains_key(header::UPGRADE)
        && req.headers().get_all(header::CONNECTION).iter().any(|v| v.to_str().is_ok_and(|v| v.to_ascii_lowercase().contains("upgrade")))
}

async fn handle(proxy: Arc<Proxy>, ctx: Arc<Ctx>, req: Request<Incoming>) -> Result<Response<Body>, BoxError> {
    if req.method() == Method::CONNECT {
        return Ok(tls::connect(proxy, ctx.client.clone(), req));
    }
    let Some(url) = request_url(&req, &ctx) else {
        return Ok(text(StatusCode::BAD_REQUEST, "sim-proxy: this request doesn't say which host it's for."));
    };
    if proxy.is_loop(req.headers()) {
        proxy.log_loop(&hostname_of(&url));
        return Ok(text(
            StatusCode::LOOP_DETECTED,
            "sim-proxy: this request came back to sim-proxy after it was sent on, so it was stopped. Something on this Mac (a VPN, filter or firewall) sends sim-proxy's outgoing traffic back to the system proxy.",
        ));
    }
    if is_upgrade(&req) && !is_cert_page_request(&url, proxy.port()) {
        // WebSockets pass through uninspected, as they did with mockttp.
        return upgrade::pass_through(&proxy, &url, req).await;
    }
    let version = version_str(req.version());
    route(&proxy, &ctx.client, version, url, req.map(|b| b.map_err(BoxError::from).boxed())).await
}

/// What happens to one request: the certificate page, a host passed on untouched, or an
/// intercepted exchange that's recorded and run through the rules. Replays come in here too.
pub async fn route(proxy: &Arc<Proxy>, client: &Client, http_version: &str, url: String, req: Request<Body>) -> Result<Response<Body>, BoxError> {
    // The certificate page for phones: answered here, never recorded, whatever the host settings.
    if is_cert_page_request(&url, proxy.port()) {
        let page = cert_page_response(&url, &proxy.ca.cert_pem, proxy.port());
        let mut res = Response::new(full(page.body));
        for (k, v) in page.headers {
            if let Ok(v) = HttpHeaderValue::from_str(&v) {
                res.headers_mut().insert(k, v);
            }
        }
        return Ok(res);
    }
    let host = hostname_of(&url);
    if !proxy.decide(client, &host).await {
        proxy.hosts.see(&host, HostOutcome::Tunnelled);
        let (mut parts, body) = req.into_parts();
        parts.headers.remove(REPLAY_HEADER);
        return forward(proxy, parts.method, &url, parts.headers, body).await;
    }
    proxy.hosts.see(&host, HostOutcome::Intercepted);
    intercept(proxy, &proxy.config(), client, http_version, url, req).await
}

/// Send a request upstream as is, streaming both ways.
async fn forward(proxy: &Proxy, method: Method, url: &str, mut headers: http::HeaderMap, body: Body) -> Result<Response<Body>, BoxError> {
    strip_hop_by_hop(&mut headers);
    proxy.add_via(&mut headers);
    let mut req = Request::builder().method(method).uri(url).version(Version::HTTP_11).body(body).map_err(boxed)?;
    *req.headers_mut() = headers;
    let res = proxy.client.request(req).await.map_err(boxed)?;
    let (mut parts, body) = res.into_parts();
    strip_hop_by_hop(&mut parts.headers);
    Ok(Response::from_parts(parts, body.map_err(BoxError::from).boxed()))
}

/// Marks the flow aborted if the exchange ends without a response, e.g. the app hung up
/// while it was paused, a rule failed it, or upstream couldn't be reached.
struct FlowGuard {
    proxy: Arc<Proxy>,
    id: String,
    answered: bool,
}

impl Drop for FlowGuard {
    fn drop(&mut self) {
        if self.answered {
            return;
        }
        self.proxy.flows.update(&self.id, |f| {
            if f.state != FlowState::Done {
                f.state = FlowState::Aborted;
                f.error.get_or_insert_with(|| "Connection closed before a response was sent".into());
                f.ended_at = Some(now_ms());
            }
        });
    }
}

impl FlowGuard {
    fn set_error(&self, error: impl Into<String>) {
        let error = error.into();
        self.proxy.flows.update(&self.id, |f| f.error = Some(error));
    }

    /// Answer the app, and record what it got (`recorded` is the decoded body).
    fn respond(&mut self, status: u16, reason: Option<String>, headers: &HeaderMap, sent: Bytes, recorded: Bytes) -> Response<Body> {
        let code = StatusCode::from_u16(status).unwrap_or(StatusCode::BAD_GATEWAY);
        let reason = reason.or_else(|| code.canonical_reason().map(str::to_string));
        let stored = StoredResponse { status_code: code.as_u16(), status_message: reason.clone(), headers: headers.clone(), body: recorded };
        self.proxy.flows.update(&self.id, |f| {
            f.response = Some(stored);
            f.state = FlowState::Done;
            f.ended_at = Some(now_ms());
        });
        self.answered = true;
        let mut res = Response::new(full(sent));
        *res.status_mut() = code;
        let mut h = headers::to_http(headers);
        strip_hop_by_hop(&mut h);
        *res.headers_mut() = h;
        if let Some(r) = reason.filter(|r| Some(r.as_str()) != code.canonical_reason()) {
            if let Ok(phrase) = hyper::ext::ReasonPhrase::try_from(r.into_bytes()) {
                res.extensions_mut().insert(phrase);
            }
        }
        res
    }
}

fn failed(kind: FailKind) -> BoxError {
    boxed(format!("failed by rule ({})", fail_name(kind)))
}

fn fail_name(kind: FailKind) -> &'static str {
    match kind {
        FailKind::Reset => "reset",
        FailKind::Close => "close",
    }
}

async fn sleep_ms(ms: f64) {
    if ms > 0.0 {
        tokio::time::sleep(Duration::from_millis(ms as u64)).await;
    }
}

async fn mock_body(rule: &MockRule) -> Bytes {
    match &rule.body_file {
        Some(path) if !path.is_empty() => tokio::fs::read(path).await.map(Bytes::from).unwrap_or_else(|e| Bytes::from(format!("sim-proxy: could not read {path}: {e}"))),
        _ => Bytes::from(rule.body.clone()),
    }
}

fn mock_headers(rule: &MockRule, body: &[u8]) -> HeaderMap {
    let mut h: HeaderMap = rule.headers.iter().map(|(k, v)| (k.to_ascii_lowercase(), HeaderValue::One(v.clone()))).collect();
    if !h.contains_key("content-type") {
        let text = String::from_utf8_lossy(body);
        let text = text.trim_start();
        let t = if text.starts_with('{') || text.starts_with('[') { "application/json" } else { "text/plain; charset=utf-8" };
        h.insert("content-type".into(), HeaderValue::from(t));
    }
    h
}

/// A message edited at a breakpoint, falling back to `base` for what wasn't sent.
fn from_edited(m: &EditedMessage, base: &Message) -> Message {
    Message {
        method: m.method.clone().or_else(|| base.method.clone()),
        url: m.url.clone().or_else(|| base.url.clone()),
        status_code: m.status_code.or(base.status_code),
        headers: lower_keys(&m.headers),
        body: m.body_bytes().unwrap_or_else(|| base.body.clone()),
    }
}

/// The body to send with headers `h`, given the one that came: its headers, raw and decoded.
/// An unchanged body goes as it came, as long as `content-encoding` still says how to read it.
/// Anything else goes decoded, without that header.
fn body_to_send(h: &mut HeaderMap, body: &Bytes, came: &HeaderMap, raw: &Bytes, decoded: &Bytes) -> Bytes {
    let still_readable = headers::get(h, "content-encoding") == headers::get(came, "content-encoding") || raw == decoded;
    if still_readable && body == decoded {
        return raw.clone();
    }
    h.shift_remove("content-encoding");
    body.clone()
}

fn paused(m: &Message) -> PausedMessage {
    PausedMessage { method: m.method.clone(), url: m.url.clone(), status_code: m.status_code, headers: m.headers.clone(), body: m.body.clone() }
}

async fn pause(proxy: &Proxy, id: &str, phase: Phase, info: &RequestInfo, m: &Message) -> Decision {
    proxy.flows.update(id, |f| {
        f.state = FlowState::Paused;
        if !f.tags.iter().any(|t| t == "breakpoint") {
            f.tags.push("breakpoint".into());
        }
    });
    let decision = proxy.breakpoints.wait(id, phase, &info.method, &info.url, paused(m)).await;
    proxy.flows.update(id, |f| f.state = FlowState::Pending);
    decision
}

async fn intercept(proxy: &Arc<Proxy>, config: &Config, client: &Client, http_version: &str, url: String, req: Request<Body>) -> Result<Response<Body>, BoxError> {
    let flows = &proxy.flows;
    let id = uuid::Uuid::new_v4().to_string();
    let (parts, body) = req.into_parts();
    let raw = collect(body, MAX_BODY).await?;
    let is_replay = parts.headers.contains_key(REPLAY_HEADER);
    let mut req_headers = headers::from_http(&parts.headers);
    req_headers.shift_remove(REPLAY_HEADER);
    let decoded = decode_body(&req_headers, &raw);
    let method = parts.method.to_string();

    flows.add(Flow {
        id: id.clone(),
        started_at: now_ms(),
        ended_at: None,
        method: method.clone(),
        url: url.clone(),
        http_version: Some(http_version.into()),
        client_ip: Some(client.ip.clone()),
        app: client.app(proxy).await,
        state: FlowState::Pending,
        error: None,
        request: StoredMessage { headers: req_headers.clone(), body: decoded.clone() },
        request_sent: None,
        response_original: None,
        response: None,
        tags: if is_replay { vec!["replay".into()] } else { vec![] },
    });
    let mut guard = FlowGuard { proxy: proxy.clone(), id: id.clone(), answered: false };
    let info = RequestInfo { method: method.clone(), url: url.clone() };
    let rules = proxy.rules.rules();

    // ---------- request ----------
    if let Some(mock) = find_mock(&rules, &info) {
        flows.tag(&id, &format!("mock: {}", mock.name));
        sleep_ms(mock.delay_ms.unwrap_or(0.0)).await;
        let body = mock_body(mock).await;
        let mut h = mock_headers(mock, &body);
        if config.no_cache {
            h = no_cache_response(&h).0;
            for (k, v) in &mock.headers {
                h.insert(k.to_ascii_lowercase(), HeaderValue::One(v.clone()));
            }
        }
        return Ok(guard.respond(mock.status, None, &h, body.clone(), body));
    }

    // "Disable cache" runs first, so a rewrite rule can still set its own caching headers.
    let (nc_headers, nc_changed) = if config.no_cache { no_cache_request(&req_headers) } else { (req_headers.clone(), false) };
    let input = Message { method: Some(method.clone()), url: Some(url.clone()), status_code: None, headers: nc_headers, body: decoded.clone() };
    let rw = apply_rewrites(&rules, Phase::Request, &info, &input);
    for name in &rw.applied {
        flows.tag(&id, &format!("rewrite: {name}"));
    }
    sleep_ms(rw.delay_ms).await;
    if let Some(kind) = rw.fail {
        guard.set_error(format!("Failed by rule ({})", fail_name(kind)));
        return Err(failed(kind));
    }
    let mut out = rw.message;
    let mut changed = is_replay || nc_changed || !rw.applied.is_empty();

    if find_breakpoint(&rules, Phase::Request, &info).is_some() {
        match pause(proxy, &id, Phase::Request, &info, &out).await {
            Decision::Abort => {
                guard.set_error("Aborted at breakpoint");
                return Err(boxed("aborted at breakpoint"));
            }
            Decision::Reply { message } => {
                flows.tag(&id, "replied at breakpoint");
                let body = message.body_bytes().unwrap_or_default();
                let h = drop_length_headers(&lower_keys(&message.headers));
                return Ok(guard.respond(message.status_code.unwrap_or(200), None, &h, body.clone(), body));
            }
            Decision::Resume { message: Some(m) } => {
                out = from_edited(&m, &out);
                changed = true;
            }
            Decision::Resume { message: None } => {}
        }
    }

    let target = out.url.clone().unwrap_or_else(|| url.clone());
    let send_method = out.method.clone().unwrap_or_else(|| method.clone());
    let (send_headers, send_body) = if changed {
        let mut h = drop_length_headers(&out.headers);
        let body = body_to_send(&mut h, &out.body, &req_headers, &raw, &decoded);
        // Keep the Host header in step when a breakpoint edit points the request elsewhere.
        if target != url {
            if let (Some(before), Some(after)) = (Url::parse(&url), Url::parse(&target)) {
                if before.host() != after.host() && headers::get(&h, "host").as_deref() == Some(before.host().as_str()) {
                    h.insert("host".into(), HeaderValue::One(after.host()));
                }
            }
        }
        let sent = StoredMessage { headers: h.clone(), body: out.body.clone() };
        flows.update(&id, |f| f.request_sent = Some(sent));
        (h, body)
    } else {
        (req_headers.clone(), raw.clone())
    };

    let method = match Method::from_bytes(send_method.as_bytes()) {
        Ok(m) => m,
        Err(e) => {
            guard.set_error(format!("Invalid method: {e}"));
            return Err(boxed(e));
        }
    };
    let mut upstream_req = match Request::builder().method(method).uri(target.as_str()).version(Version::HTTP_11).body(full(send_body)) {
        Ok(r) => r,
        Err(e) => {
            guard.set_error(format!("Invalid request: {e}"));
            return Err(boxed(e));
        }
    };
    let mut h = headers::to_http(&send_headers);
    strip_hop_by_hop(&mut h);
    proxy.add_via(&mut h);
    *upstream_req.headers_mut() = h;
    let res = match proxy.client.request(upstream_req).await {
        Ok(r) => r,
        Err(e) => {
            guard.set_error(upstream_error(&e));
            return Err(boxed(e));
        }
    };

    // ---------- response ----------
    let (parts, body) = res.into_parts();
    let raw_res = match collect(body.map_err(boxed).boxed(), MAX_BODY).await {
        Ok(b) => b,
        Err(e) => {
            guard.set_error(format!("Reading the response failed: {e}"));
            return Err(e);
        }
    };
    let status = parts.status.as_u16();
    let reason = parts.extensions.get::<hyper::ext::ReasonPhrase>().map(|r| String::from_utf8_lossy(r.as_bytes()).into_owned());
    let res_headers = headers::from_http(&parts.headers);
    let decoded_res = decode_body(&res_headers, &raw_res);
    let original = StoredResponse {
        status_code: status,
        status_message: reason.clone().or_else(|| parts.status.canonical_reason().map(str::to_string)),
        headers: res_headers.clone(),
        body: decoded_res.clone(),
    };

    let (nc_headers, nc_changed) = if config.no_cache { no_cache_response(&res_headers) } else { (res_headers.clone(), false) };
    let input = Message { status_code: Some(status), headers: nc_headers, body: decoded_res.clone(), ..Default::default() };
    let rw = apply_rewrites(&rules, Phase::Response, &info, &input);
    for name in &rw.applied {
        flows.tag(&id, &format!("rewrite: {name}"));
    }
    sleep_ms(rw.delay_ms).await;
    if let Some(kind) = rw.fail {
        let error = format!("Failed by rule ({})", fail_name(kind));
        flows.update(&id, |f| {
            f.response_original = Some(original);
            f.error = Some(error);
        });
        return Err(failed(kind));
    }
    let mut out = rw.message;
    let mut changed = nc_changed || !rw.applied.is_empty();

    if find_breakpoint(&rules, Phase::Response, &info).is_some() {
        match pause(proxy, &id, Phase::Response, &info, &out).await {
            Decision::Abort => {
                flows.update(&id, |f| {
                    f.response_original = Some(original);
                    f.error = Some("Aborted at breakpoint".into());
                });
                return Err(boxed("aborted at breakpoint"));
            }
            Decision::Resume { message: Some(m) } => {
                out = from_edited(&m, &out);
                changed = true;
            }
            // "Reply" only applies to requests; at a response it resumes unchanged.
            _ => {}
        }
    }

    if !changed {
        return Ok(guard.respond(status, reason, &res_headers, raw_res, decoded_res));
    }
    let out_status = out.status_code.unwrap_or(status);
    let mut h = drop_length_headers(&out.headers);
    let sent = body_to_send(&mut h, &out.body, &res_headers, &raw_res, &decoded_res);
    flows.update(&id, |f| f.response_original = Some(original));
    Ok(guard.respond(out_status, if out_status == status { reason } else { None }, &h, sent, out.body))
}

/// A readable reason the backend couldn't be reached.
fn upstream_error(e: &hyper_util::client::legacy::Error) -> String {
    let mut msg = e.to_string();
    let mut source = std::error::Error::source(e);
    while let Some(s) = source {
        msg = format!("{msg}: {s}");
        source = s.source();
    }
    format!("Upstream request failed: {msg}")
}
