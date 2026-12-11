//! Re-send a request (from the Composer, or a flow's "Replay") through sim-proxy itself, so
//! rules apply and the result shows up in the flow list tagged `replay`.
use std::{sync::Arc, time::Instant};

use http::{HeaderValue, Method, Request, Version};
use serde::Deserialize;
use serde_json::{json, Value};

use crate::{
    flows::body_view,
    headers::{self, HeaderMap},
    proxy::{decode_body, route, Client, Proxy, MAX_BODY, REPLAY_HEADER},
    url::Url,
};

#[derive(Deserialize)]
pub struct ReplayRequest {
    pub method: String,
    pub url: String,
    #[serde(default, deserialize_with = "headers::lenient")]
    pub headers: HeaderMap,
    #[serde(default)]
    pub body: Option<String>,
}

/// Headers set from the URL and body; passing the old ones on would make the request invalid.
const SKIP: &[&str] = &["host", "content-length", "connection", "keep-alive", "transfer-encoding", "proxy-connection", "upgrade", "accept-encoding"];

pub async fn replay(proxy: &Arc<Proxy>, req: ReplayRequest) -> Result<Value, String> {
    let url = Url::parse(req.url.trim()).ok_or("Enter a full URL, like https://api.example.com/path")?;
    let method = Method::from_bytes(req.method.trim().to_ascii_uppercase().as_bytes()).map_err(|_| format!("{} is not an HTTP method", req.method))?;
    let body = match req.body {
        Some(b) if !b.is_empty() && method != Method::GET && method != Method::HEAD => b,
        _ => String::new(),
    };
    let mut out = Request::builder().method(method).uri(url.to_url_string()).version(Version::HTTP_11).body(crate::proxy::Body::default()).map_err(|e| e.to_string())?;
    let h = out.headers_mut();
    h.insert(REPLAY_HEADER, HeaderValue::from_static("1"));
    h.insert(http::header::HOST, HeaderValue::from_str(&url.host()).map_err(|e| e.to_string())?);
    let kept: HeaderMap = req.headers.into_iter().filter(|(k, _)| !SKIP.contains(&k.as_str())).collect();
    for (k, v) in headers::to_http(&kept) {
        if let Some(k) = k {
            h.append(k, v);
        }
    }
    *out.body_mut() = http_body_util::BodyExt::boxed(http_body_util::BodyExt::map_err(http_body_util::Full::new(bytes::Bytes::from(body)), |never| match never {}));

    let started = Instant::now();
    let res = route(proxy, &Client::local(), "1.1", url.to_url_string(), out).await.map_err(|e| format!("The request failed: {e}"))?;
    let (parts, body) = res.into_parts();
    let raw = crate::proxy::collect_body(body, MAX_BODY).await.map_err(|e| format!("Reading the response failed: {e}"))?;
    let res_headers = headers::from_http(&parts.headers);
    let decoded = decode_body(&res_headers, &raw);
    Ok(json!({
        "statusCode": parts.status.as_u16(),
        "headers": res_headers,
        "body": body_view(&decoded, &res_headers),
        "durationMs": started.elapsed().as_millis() as u64,
    }))
}
