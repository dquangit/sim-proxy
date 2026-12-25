//! The REST and WebSocket API the web UI uses, and the UI itself, on 127.0.0.1 only.
use std::{collections::HashMap, sync::Arc, time::Duration};

use axum::{
    body::Bytes,
    extract::{
        ws::{Message, WebSocket, WebSocketUpgrade},
        DefaultBodyLimit, Path, State,
    },
    http::{header, StatusCode, Uri},
    response::{IntoResponse, Response},
    routing::{get, post},
    Json, Router,
};
use include_dir::{include_dir, Dir};
use indexmap::IndexMap;
use serde_json::{json, Value};
use tokio::{net::TcpListener, sync::broadcast, task::JoinHandle};

use crate::{
    breakpoints::{pending_view, Decision},
    certpage::lan_addresses,
    config::{save_config, AppsConfig, AppsMode, Config, TlsConfig, TlsMode},
    devices::{android, ios},
    events::Event,
    flows::{flow_detail, to_har},
    proxy::Proxy,
    replay::{replay, ReplayRequest},
};

static UI: Dir = include_dir!("$CARGO_MANIFEST_DIR/../ui/dist");

#[derive(Clone)]
struct AppState {
    proxy: Arc<Proxy>,
    /// Messages for every open UI, already serialized.
    ui: broadcast::Sender<Arc<str>>,
    ui_port: u16,
}

type ApiResult = Result<Response, Response>;

fn error(status: StatusCode, msg: impl Into<String>) -> Response {
    (status, Json(json!({ "error": msg.into() }))).into_response()
}

fn bad_request(msg: impl Into<String>) -> Response {
    error(StatusCode::BAD_REQUEST, msg)
}

fn json_body(bytes: &Bytes) -> Result<Value, Response> {
    if bytes.is_empty() {
        return Ok(Value::Null);
    }
    serde_json::from_slice(bytes).map_err(|e| bad_request(format!("Invalid JSON: {e}")))
}

fn ok() -> Response {
    Json(json!({ "ok": true })).into_response()
}

/// Start the API on 127.0.0.1:`port`, or a free port if that one is taken and `fallback` is set.
pub async fn start(proxy: Arc<Proxy>, port: u16, fallback: bool) -> std::io::Result<(u16, JoinHandle<()>)> {
    let listener = match TcpListener::bind(("127.0.0.1", port)).await {
        Ok(l) => l,
        Err(e) if fallback && e.kind() == std::io::ErrorKind::AddrInUse => TcpListener::bind(("127.0.0.1", 0)).await?,
        Err(e) => return Err(e),
    };
    let ui_port = listener.local_addr()?.port();
    let (ui, _) = broadcast::channel(4096);
    tokio::spawn(forward_events(proxy.clone(), ui.clone()));
    let state = AppState { proxy, ui, ui_port };
    let app = router(state);
    let task = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    Ok((ui_port, task))
}

/// Pass events to open UIs. Busy apps open many connections a second, so host counters are
/// sent at most four times a second.
async fn forward_events(proxy: Arc<Proxy>, ui: broadcast::Sender<Arc<str>>) {
    let mut rx = proxy.bus.subscribe();
    let mut batch: HashMap<String, crate::hosts::HostInfo> = HashMap::new();
    let mut order: Vec<String> = vec![];
    let mut app_batch: IndexMap<String, crate::apps::AppInfo> = IndexMap::new();
    let mut flush_at: Option<tokio::time::Instant> = None;
    let send = |event: &Event| {
        let _ = ui.send(Arc::from(serde_json::to_string(event).expect("events serialize")));
    };
    loop {
        let sleep = async {
            match flush_at {
                Some(t) => tokio::time::sleep_until(t).await,
                None => std::future::pending().await,
            }
        };
        tokio::select! {
            event = rx.recv() => match event {
                Ok(Event::HostChanged(info)) => {
                    if !batch.contains_key(&info.host) {
                        order.push(info.host.clone());
                    }
                    batch.insert(info.host.clone(), info);
                    flush_at.get_or_insert_with(|| tokio::time::Instant::now() + Duration::from_millis(250));
                }
                Ok(Event::HostsCleared) => {
                    batch.clear();
                    order.clear();
                    send(&Event::HostsCleared);
                }
                Ok(Event::AppChanged(info)) => {
                    app_batch.insert(info.app.key.clone(), info);
                    flush_at.get_or_insert_with(|| tokio::time::Instant::now() + Duration::from_millis(250));
                }
                Ok(Event::AppsCleared) => {
                    app_batch.clear();
                    send(&Event::AppsCleared);
                }
                Ok(other) => send(&other),
                // Too far behind, and what was missed is gone: start every UI over from now.
                Err(broadcast::error::RecvError::Lagged(_)) => {
                    rx = rx.resubscribe();
                    batch.clear();
                    order.clear();
                    app_batch.clear();
                    flush_at = None;
                    let _ = ui.send(Arc::from(hello(&proxy)));
                }
                Err(broadcast::error::RecvError::Closed) => return,
            },
            _ = sleep => {
                let hosts: Vec<_> = order.drain(..).filter_map(|h| batch.remove(&h)).collect();
                flush_at = None;
                if !hosts.is_empty() {
                    send(&Event::Hosts(hosts));
                }
                if !app_batch.is_empty() {
                    send(&Event::Apps(app_batch.drain(..).map(|(_, a)| a).collect()));
                }
            }
        }
    }
}

fn hello(proxy: &Proxy) -> String {
    json!({
        "type": "hello",
        "data": {
            "flows": proxy.flows.list(),
            "rules": proxy.rules.all_json(),
            "breakpoints": proxy.breakpoints.list().iter().map(pending_view).collect::<Vec<_>>(),
            "hosts": proxy.hosts.list(),
            "apps": proxy.apps.list(),
            "config": proxy.config(),
        }
    })
    .to_string()
}

async fn ws(State(s): State<AppState>, upgrade: WebSocketUpgrade) -> Response {
    upgrade.on_upgrade(move |socket| live(s, socket))
}

async fn live(s: AppState, mut socket: WebSocket) {
    let mut rx = s.ui.subscribe();
    if socket.send(Message::Text(hello(&s.proxy).into())).await.is_err() {
        return;
    }
    loop {
        tokio::select! {
            msg = rx.recv() => {
                let text = match msg {
                    Ok(m) => m.to_string(),
                    // Too far behind to catch up message by message: start it over, without
                    // replaying the older messages still queued.
                    Err(broadcast::error::RecvError::Lagged(_)) => {
                        rx = rx.resubscribe();
                        hello(&s.proxy)
                    }
                    Err(broadcast::error::RecvError::Closed) => return,
                };
                if socket.send(Message::Text(text.into())).await.is_err() {
                    return;
                }
            }
            incoming = socket.recv() => match incoming {
                Some(Ok(Message::Close(_))) | None | Some(Err(_)) => return,
                _ => {}
            }
        }
    }
}

fn router(state: AppState) -> Router {
    Router::new()
        .route("/ws", get(ws))
        // ---------- flows ----------
        .route("/api/flows", get(|State(s): State<AppState>| async move { Json(s.proxy.flows.list()) }).delete(|State(s): State<AppState>| async move {
            s.proxy.flows.clear();
            ok()
        }))
        .route("/api/flows/{id}", get(|State(s): State<AppState>, Path(id): Path<String>| async move {
            match s.proxy.flows.get(&id) {
                Some(f) => Json(flow_detail(&f)).into_response(),
                None => error(StatusCode::NOT_FOUND, "Flow not found (it may have been cleared)"),
            }
        }))
        // A separate route: a DELETE /api/flows that lost its body would clear everything.
        .route("/api/flows/delete", post(|State(s): State<AppState>, body: Bytes| async move {
            let v = json_body(&body)?;
            let ids: Option<Vec<String>> = v.get("ids").and_then(|ids| ids.as_array()).and_then(|ids| ids.iter().map(|i| i.as_str().map(String::from)).collect());
            let ids = ids.ok_or_else(|| bad_request("Expected { ids: string[] }"))?;
            ApiResult::Ok(Json(json!({ "removed": s.proxy.flows.remove(&ids).len() })).into_response())
        }))
        .route("/api/export.har", get(|State(s): State<AppState>| async move {
            let stamp = chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true).replace([':', '.'], "-");
            let disposition = format!("attachment; filename=\"sim-proxy-{stamp}.har\"");
            ([(header::CONTENT_DISPOSITION, disposition)], Json(to_har(&s.proxy.flows.all()))).into_response()
        }))
        // ---------- hosts ----------
        .route("/api/hosts", get(|State(s): State<AppState>| async move { Json(s.proxy.hosts.list()) }).delete(|State(s): State<AppState>| async move {
            s.proxy.hosts.clear();
            ok()
        }))
        // ---------- rules ----------
        .route("/api/apps", get(|State(s): State<AppState>| async move { Json(s.proxy.apps.list()) }).delete(|State(s): State<AppState>| async move {
            s.proxy.apps.clear();
            ok()
        }))
        .route("/api/rules", get(|State(s): State<AppState>| async move { Json(s.proxy.rules.all_json()) }).put(|State(s): State<AppState>, body: Bytes| async move {
            let Value::Array(rules) = json_body(&body)? else { return Err(bad_request("Expected an array of rules")) };
            s.proxy.rules.replace(rules).map_err(|e| bad_request(format!("Could not save the rules: {e}")))?;
            ApiResult::Ok(Json(s.proxy.rules.all_json()).into_response())
        }))
        // ---------- breakpoints ----------
        .route("/api/breakpoints", get(|State(s): State<AppState>| async move { Json(s.proxy.breakpoints.list().iter().map(pending_view).collect::<Vec<_>>()) }))
        .route("/api/breakpoints/resume-all", post(|State(s): State<AppState>| async move {
            s.proxy.breakpoints.resume_all();
            ok()
        }))
        .route("/api/breakpoints/{id}", post(|State(s): State<AppState>, Path(id): Path<String>, body: Bytes| async move {
            let decision: Decision = serde_json::from_value(json_body(&body)?).map_err(|e| bad_request(format!("Invalid decision: {e}")))?;
            if s.proxy.breakpoints.decide(&id, decision) {
                Ok(ok())
            } else {
                Err(error(StatusCode::NOT_FOUND, "This breakpoint is no longer paused"))
            }
        }))
        // Sent while someone edits a pause, so it doesn't time out under them.
        .route("/api/breakpoints/{id}/touch", post(|State(s): State<AppState>, Path(id): Path<String>| async move {
            if s.proxy.breakpoints.touch(&id) {
                ok()
            } else {
                error(StatusCode::NOT_FOUND, "This breakpoint is no longer paused")
            }
        }))
        // ---------- replay ----------
        .route("/api/replay", post(|State(s): State<AppState>, body: Bytes| async move {
            let req: ReplayRequest = serde_json::from_value(json_body(&body)?).map_err(|e| bad_request(format!("Invalid request: {e}")))?;
            replay(&s.proxy, req).await.map(|v| Json(v).into_response()).map_err(bad_request)
        }))
        // ---------- setup ----------
        .route("/api/ca.pem", get(|State(s): State<AppState>| async move {
            (
                [(header::CONTENT_TYPE, "application/x-pem-file"), (header::CONTENT_DISPOSITION, "attachment; filename=\"sim-proxy-ca.pem\"")],
                s.proxy.ca.cert_pem.clone(),
            )
        }))
        .route("/api/status", get(|State(s): State<AppState>| async move {
            Json(json!({
                "proxyPort": s.proxy.port(),
                "uiPort": s.ui_port,
                "caPath": s.proxy.ca.cert_path.to_string_lossy(),
                "lanAddresses": lan_addresses(),
                "config": s.proxy.config(),
            }))
        }))
        .route("/api/config", get(|State(s): State<AppState>| async move { Json(s.proxy.config()) }).put(put_config))
        .route("/api/devices", get(devices))
        .route("/api/devices/ios/{udid}/install-ca", post(|State(s): State<AppState>, Path(udid): Path<String>| async move {
            let cert = s.proxy.ca.cert_path.to_string_lossy().into_owned();
            commands(ios::install_ca_on_simulator(&udid, &cert).await.map(|c| vec![c]))
        }))
        .route("/api/system-proxy", post(|State(s): State<AppState>, body: Bytes| async move {
            let on = enabled(&body)?;
            ApiResult::Ok(commands(if on { ios::enable_system_proxy(s.proxy.port()).await } else { ios::restore_system_proxy().await }))
        }))
        .route("/api/devices/android/{serial}/proxy", post(|State(s): State<AppState>, Path(serial): Path<String>, body: Bytes| async move {
            let on = enabled(&body)?;
            let port = s.proxy.port();
            ApiResult::Ok(commands(if on { android::set_android_proxy(&serial, port).await } else { android::clear_android_proxy(&serial, port).await }))
        }))
        .route("/api/devices/android/{serial}/push-ca", post(|State(s): State<AppState>, Path(serial): Path<String>| async move {
            let cert = s.proxy.ca.cert_path.to_string_lossy().into_owned();
            commands(android::push_ca_to_android(&serial, &cert).await)
        }))
        .fallback(static_file)
        .layer(DefaultBodyLimit::max(crate::proxy::MAX_BODY))
        .with_state(state)
}

fn enabled(body: &Bytes) -> Result<bool, Response> {
    Ok(json_body(body)?.get("enabled").and_then(Value::as_bool).unwrap_or(false))
}

/// A device command's result: the commands run, or a 400 with what went wrong.
fn commands(result: Result<Vec<String>, String>) -> Response {
    match result {
        Ok(c) => Json(json!({ "commands": c })).into_response(),
        Err(e) => bad_request(e),
    }
}

async fn put_config(State(s): State<AppState>, body: Bytes) -> ApiResult {
    let v = json_body(&body)?;
    let invalid = || bad_request(r#"Expected { tls: { mode: "all" | "only", passthrough: string[], interceptOnly: string[] } }"#);
    let tls = v.get("tls").ok_or_else(invalid)?;
    let mode = match tls.get("mode").and_then(Value::as_str) {
        Some("all") => TlsMode::All,
        Some("only") => TlsMode::Only,
        _ => return Err(invalid()),
    };
    let list = |key: &str| -> Option<Vec<String>> {
        let mut out: Vec<String> = vec![];
        for h in tls.get(key)?.as_array()? {
            let h = h.as_str()?.trim().to_ascii_lowercase();
            if !h.is_empty() && !out.contains(&h) {
                out.push(h);
            }
        }
        Some(out)
    };
    let (Some(passthrough), Some(intercept_only)) = (list("passthrough"), list("interceptOnly")) else { return Err(invalid()) };
    // Optional, so a UI that doesn't know about apps leaves the setting alone.
    let apps = match v.get("apps") {
        None => s.proxy.config().apps,
        Some(a) => {
            let invalid = || bad_request(r#"Expected apps: { mode: "all" | "only", except: string[], only: string[] }"#);
            let mode = match a.get("mode").and_then(Value::as_str) {
                Some("all") => AppsMode::All,
                Some("only") => AppsMode::Only,
                _ => return Err(invalid()),
            };
            let list = |key: &str| -> Result<Vec<String>, Response> {
                let mut out: Vec<String> = vec![];
                for k in a.get(key).and_then(Value::as_array).ok_or_else(invalid)? {
                    let k = k.as_str().ok_or_else(invalid)?.trim().to_string();
                    if !k.is_empty() && !out.iter().any(|o| o.eq_ignore_ascii_case(&k)) {
                        out.push(k);
                    }
                }
                Ok(out)
            };
            AppsConfig { mode, except: list("except")?, only: list("only")? }
        }
    };
    let config = Config { tls: TlsConfig { mode, passthrough, intercept_only }, apps, no_cache: v.get("noCache") == Some(&Value::Bool(true)) };
    save_config(&config).map_err(|e| bad_request(format!("Could not save the settings: {e}")))?;
    s.proxy.set_config(config.clone());
    crate::events::emit(&s.proxy.bus, Event::Config(config.clone()));
    Ok(Json(config).into_response())
}

async fn devices(State(s): State<AppState>) -> Response {
    let port = s.proxy.port();
    let (simulators, devices, system) = tokio::join!(ios::list_booted_simulators(), android::list_android_devices(), ios::system_proxy_status(port));
    let mut list = vec![];
    for d in devices {
        let proxy = if d.state == "device" { android::android_proxy(&d.serial).await } else { None };
        let mut v = serde_json::to_value(&d).unwrap();
        if let Some(p) = proxy {
            v["proxy"] = json!(p);
        }
        list.push(v);
    }
    let system = match system {
        Ok(s) => serde_json::to_value(s).unwrap(),
        Err(e) => json!({ "error": e }),
    };
    Json(json!({ "simulators": simulators.unwrap_or_default(), "android": list, "systemProxy": system })).into_response()
}

fn content_type(path: &str) -> &'static str {
    match path.rsplit('.').next().unwrap_or("") {
        "html" => "text/html; charset=utf-8",
        "js" | "mjs" => "text/javascript; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "ico" => "image/x-icon",
        "json" => "application/json",
        "woff2" => "font/woff2",
        "map" => "application/json",
        _ => "application/octet-stream",
    }
}

async fn static_file(uri: Uri) -> Response {
    let path = uri.path().trim_start_matches('/');
    let path = if path.is_empty() { "index.html" } else { path };
    match UI.get_file(path) {
        Some(f) => ([(header::CONTENT_TYPE, content_type(path))], f.contents()).into_response(),
        None if path == "index.html" => (
            [(header::CONTENT_TYPE, "text/html; charset=utf-8")],
            "<p>UI not built. Run <code>npm --prefix ui run build</code>, then build sim-proxy again.</p>",
        )
            .into_response(),
        None => error(StatusCode::NOT_FOUND, format!("Route GET:/{path} not found")),
    }
}
