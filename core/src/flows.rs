//! Recorded traffic: an in-memory ring buffer of flows, their summaries and detail views, and
//! HAR export.
use std::sync::Mutex;

use base64::Engine;
use bytes::Bytes;
use indexmap::IndexMap;
use serde::Serialize;
use serde_json::{json, Value};

use crate::{
    apps::ClientApp,
    events::{emit, Bus, Event},
    headers::{self, HeaderMap},
    url::Url,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum FlowState {
    Pending,
    Paused,
    Done,
    Aborted,
    TlsError,
}

#[derive(Clone, Debug, Default)]
pub struct StoredMessage {
    pub headers: HeaderMap,
    /// Decoded body.
    pub body: Bytes,
}

#[derive(Clone, Debug)]
pub struct StoredResponse {
    pub status_code: u16,
    pub status_message: Option<String>,
    pub headers: HeaderMap,
    pub body: Bytes,
}

#[derive(Clone, Debug)]
pub struct Flow {
    pub id: String,
    pub started_at: i64,
    pub ended_at: Option<i64>,
    pub method: String,
    pub url: String,
    pub http_version: Option<String>,
    pub client_ip: Option<String>,
    /// The app that sent it, when known.
    pub app: Option<ClientApp>,
    pub state: FlowState,
    pub error: Option<String>,
    /// What the app sent.
    pub request: StoredMessage,
    /// What went upstream, when a rule or breakpoint changed the request.
    pub request_sent: Option<StoredMessage>,
    /// What the backend answered, when a rule or breakpoint changed the response.
    pub response_original: Option<StoredResponse>,
    /// What the app received.
    pub response: Option<StoredResponse>,
    /// e.g. `mock: Empty stores`, `rewrite: Zero points`, `breakpoint`, `replay`.
    pub tags: Vec<String>,
}

#[derive(Clone, Debug, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct FlowSummary {
    pub id: String,
    pub started_at: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<i64>,
    pub method: String,
    pub url: String,
    pub host: String,
    pub path: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status: Option<u16>,
    pub state: FlowState,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub content_type: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub size: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub app: Option<ClientApp>,
    pub tags: Vec<String>,
}

#[derive(Clone, Debug, Serialize, PartialEq)]
pub struct BodyView {
    /// `utf8` or `base64`.
    pub encoding: &'static str,
    pub text: String,
    pub size: usize,
}

fn text_type(content_type: &str) -> bool {
    let t = content_type.to_ascii_lowercase();
    ["json", "text", "xml", "javascript", "x-www-form-urlencoded", "graphql", "html", "csv", "yaml"].iter().any(|k| t.contains(k))
}

/// The body as text when it looks like text, base64 otherwise.
pub fn body_view(body: &[u8], headers: &HeaderMap) -> BodyView {
    let content_type = headers::get(headers, "content-type").unwrap_or_default();
    let looks_text = text_type(&content_type) || (content_type.is_empty() && !body[..body.len().min(512)].contains(&0));
    if looks_text {
        BodyView { encoding: "utf8", text: String::from_utf8_lossy(body).into_owned(), size: body.len() }
    } else {
        BodyView { encoding: "base64", text: base64::engine::general_purpose::STANDARD.encode(body), size: body.len() }
    }
}

fn message_view(m: &StoredMessage) -> Value {
    json!({ "headers": m.headers, "body": body_view(&m.body, &m.headers) })
}

fn response_view(r: &StoredResponse) -> Value {
    let mut v = json!({ "statusCode": r.status_code, "headers": r.headers, "body": body_view(&r.body, &r.headers) });
    if let Some(m) = &r.status_message {
        v["statusMessage"] = json!(m);
    }
    v
}

pub fn summarize(flow: &Flow) -> FlowSummary {
    let parsed = Url::parse(&flow.url);
    let (host, path) = match &parsed {
        Some(u) => (u.host(), u.path_and_query()),
        // TLS errors carry a bare host.
        None => (flow.url.clone(), String::new()),
    };
    FlowSummary {
        id: flow.id.clone(),
        started_at: flow.started_at,
        duration_ms: flow.ended_at.map(|e| e - flow.started_at),
        method: flow.method.clone(),
        url: flow.url.clone(),
        host,
        path,
        status: flow.response.as_ref().map(|r| r.status_code),
        state: flow.state,
        error: flow.error.clone(),
        content_type: flow.response.as_ref().and_then(|r| headers::get(&r.headers, "content-type")).filter(|t| !t.is_empty()),
        size: flow.response.as_ref().map(|r| r.body.len()),
        app: flow.app.clone(),
        tags: flow.tags.clone(),
    }
}

pub fn flow_detail(flow: &Flow) -> Value {
    let mut v = serde_json::to_value(summarize(flow)).expect("summary serializes");
    let o = v.as_object_mut().unwrap();
    if let Some(h) = &flow.http_version {
        o.insert("httpVersion".into(), json!(h));
    }
    if let Some(ip) = &flow.client_ip {
        o.insert("clientIp".into(), json!(ip));
    }
    o.insert("request".into(), message_view(&flow.request));
    if let Some(m) = &flow.request_sent {
        o.insert("requestSent".into(), message_view(m));
    }
    if let Some(r) = &flow.response {
        o.insert("response".into(), response_view(r));
    }
    if let Some(r) = &flow.response_original {
        o.insert("responseOriginal".into(), response_view(r));
    }
    v
}

/// In-memory ring buffer of flows. Announces `flow`, `flows-removed` and `flows-cleared`.
pub struct FlowStore {
    flows: Mutex<IndexMap<String, Flow>>,
    limit: usize,
    bus: Bus,
}

impl FlowStore {
    pub fn new(limit: usize, bus: Bus) -> Self {
        Self { flows: Mutex::new(IndexMap::new()), limit, bus }
    }

    pub fn add(&self, flow: Flow) {
        let summary = summarize(&flow);
        {
            let mut flows = self.flows.lock().unwrap();
            flows.insert(flow.id.clone(), flow);
            if flows.len() > self.limit {
                flows.shift_remove_index(0);
            }
        }
        emit(&self.bus, Event::Flow(summary));
    }

    pub fn get(&self, id: &str) -> Option<Flow> {
        self.flows.lock().unwrap().get(id).cloned()
    }

    /// Apply `change` to a flow and announce it. Unknown ids are ignored.
    pub fn update(&self, id: &str, change: impl FnOnce(&mut Flow)) {
        let summary = {
            let mut flows = self.flows.lock().unwrap();
            let Some(flow) = flows.get_mut(id) else { return };
            change(flow);
            summarize(flow)
        };
        emit(&self.bus, Event::Flow(summary));
    }

    pub fn tag(&self, id: &str, tag: &str) {
        self.update(id, |f| {
            if !f.tags.iter().any(|t| t == tag) {
                f.tags.push(tag.to_string());
            }
        });
    }

    /// Delete these flows; unknown ids are skipped. Returns the ids actually removed.
    pub fn remove(&self, ids: &[String]) -> Vec<String> {
        let removed: Vec<String> = {
            let mut flows = self.flows.lock().unwrap();
            ids.iter().filter(|id| flows.shift_remove(id.as_str()).is_some()).cloned().collect()
        };
        if !removed.is_empty() {
            emit(&self.bus, Event::FlowsRemoved { ids: removed.clone() });
        }
        removed
    }

    pub fn list(&self) -> Vec<FlowSummary> {
        self.flows.lock().unwrap().values().map(summarize).collect()
    }

    pub fn all(&self) -> Vec<Flow> {
        self.flows.lock().unwrap().values().cloned().collect()
    }

    pub fn clear(&self) {
        self.flows.lock().unwrap().clear();
        emit(&self.bus, Event::FlowsCleared);
    }
}

fn iso(ms: i64) -> String {
    chrono::DateTime::from_timestamp_millis(ms).unwrap_or_default().to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}

fn har_headers(h: &HeaderMap) -> Vec<Value> {
    h.iter().flat_map(|(name, v)| v.values().into_iter().map(move |value| json!({ "name": name, "value": value }))).collect()
}

/// HTTP Archive 1.2 export, for sharing a session or opening it in other tools.
pub fn to_har(flows: &[Flow]) -> Value {
    let entries: Vec<Value> = flows
        .iter()
        .filter(|f| f.state != FlowState::TlsError)
        .map(|f| {
            let url = Url::parse(&f.url);
            let req = f.request_sent.as_ref().unwrap_or(&f.request);
            let req_body = body_view(&req.body, &req.headers);
            let res_body = f.response.as_ref().map(|r| body_view(&r.body, &r.headers));
            let time = f.ended_at.map(|e| e - f.started_at).unwrap_or(-1);
            let version = format!("HTTP/{}", f.http_version.as_deref().unwrap_or("1.1"));
            let mut request = json!({
                "method": f.method,
                "url": f.url,
                "httpVersion": version,
                "headers": har_headers(&req.headers),
                "queryString": url.map(|u| u.query_pairs()).unwrap_or_default().into_iter().map(|(name, value)| json!({ "name": name, "value": value })).collect::<Vec<_>>(),
                "cookies": [],
                "headersSize": -1,
                "bodySize": req.body.len(),
            });
            if !req.body.is_empty() {
                let mut post = json!({ "mimeType": headers::get(&req.headers, "content-type").unwrap_or_default(), "text": req_body.text });
                if req_body.encoding == "base64" {
                    post["encoding"] = json!("base64");
                }
                request["postData"] = post;
            }
            let mut content = json!({
                "size": res_body.as_ref().map(|b| b.size).unwrap_or(0),
                "mimeType": f.response.as_ref().and_then(|r| headers::get(&r.headers, "content-type")).unwrap_or_default(),
                "text": res_body.as_ref().map(|b| b.text.clone()).unwrap_or_default(),
            });
            if res_body.as_ref().is_some_and(|b| b.encoding == "base64") {
                content["encoding"] = json!("base64");
            }
            json!({
                "startedDateTime": iso(f.started_at),
                "time": time,
                "request": request,
                "response": {
                    "status": f.response.as_ref().map(|r| r.status_code).unwrap_or(0),
                    "statusText": f.response.as_ref().and_then(|r| r.status_message.clone()).or_else(|| f.error.clone()).unwrap_or_default(),
                    "httpVersion": version,
                    "headers": f.response.as_ref().map(|r| har_headers(&r.headers)).unwrap_or_default(),
                    "cookies": [],
                    "content": content,
                    "redirectURL": "",
                    "headersSize": -1,
                    "bodySize": res_body.as_ref().map(|b| b.size as i64).unwrap_or(-1),
                },
                "cache": {},
                "timings": { "send": 0, "wait": time, "receive": 0 },
                "comment": f.tags.join(", "),
            })
        })
        .collect();
    json!({ "log": { "version": "1.2", "creator": { "name": "sim-proxy", "version": env!("CARGO_PKG_VERSION") }, "entries": entries } })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::events::bus;

    fn flow(id: &str) -> Flow {
        Flow {
            id: id.into(),
            started_at: 1,
            ended_at: None,
            method: "GET".into(),
            url: format!("https://h/{id}"),
            http_version: None,
            client_ip: None,
            app: None,
            state: FlowState::Pending,
            error: None,
            request: StoredMessage::default(),
            request_sent: None,
            response_original: None,
            response: None,
            tags: vec![],
        }
    }

    #[test]
    fn removes_flows_and_announces_only_real_removals() {
        let b = bus();
        let mut rx = b.subscribe();
        let store = FlowStore::new(10, b);
        for id in ["a", "b", "c"] {
            store.add(flow(id));
        }
        while rx.try_recv().is_ok() {}
        assert_eq!(store.remove(&["a".into(), "c".into(), "zzz".into()]), ["a", "c"]);
        assert_eq!(store.list().iter().map(|f| f.id.as_str()).collect::<Vec<_>>(), ["b"]);
        assert!(matches!(rx.try_recv(), Ok(Event::FlowsRemoved { ids }) if ids == ["a", "c"]));
        assert!(store.remove(&["nope".into()]).is_empty());
        assert!(rx.try_recv().is_err());
        // Updates to a removed flow are ignored.
        store.update("a", |f| f.state = FlowState::Done);
        assert!(store.get("a").is_none());
    }

    #[test]
    fn keeps_only_the_newest_flows() {
        let store = FlowStore::new(2, bus());
        for id in ["a", "b", "c"] {
            store.add(flow(id));
        }
        assert_eq!(store.list().iter().map(|f| f.id.as_str()).collect::<Vec<_>>(), ["b", "c"]);
    }

    #[test]
    fn summarizes_tls_errors_with_a_bare_host() {
        let mut f = flow("x");
        f.url = "api.example.com".into();
        let s = summarize(&f);
        assert_eq!((s.host.as_str(), s.path.as_str()), ("api.example.com", ""));
    }

    #[test]
    fn shows_binary_bodies_as_base64() {
        let h = crate::headers::from_json(&json!({ "content-type": "image/png" }));
        assert_eq!(body_view(&[0, 1, 2], &h).encoding, "base64");
        assert_eq!(body_view(b"hi", &HeaderMap::new()).encoding, "utf8");
        assert_eq!(body_view(&[104, 0], &HeaderMap::new()).encoding, "base64");
    }
}
