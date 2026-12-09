//! Headers as the UI sees them: lowercase names in arrival order, each a string, or a list
//! when the header came more than once (`set-cookie`).
use indexmap::IndexMap;
use serde::{Deserialize, Deserializer, Serialize};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum HeaderValue {
    One(String),
    Many(Vec<String>),
}

impl HeaderValue {
    pub fn values(&self) -> Vec<&str> {
        match self {
            HeaderValue::One(v) => vec![v.as_str()],
            HeaderValue::Many(vs) => vs.iter().map(String::as_str).collect(),
        }
    }
    /// The value as one string, list items joined with ", ".
    pub fn joined(&self) -> String {
        self.values().join(", ")
    }
}

impl From<&str> for HeaderValue {
    fn from(s: &str) -> Self {
        HeaderValue::One(s.to_string())
    }
}

pub type HeaderMap = IndexMap<String, HeaderValue>;

/// Read a header map from JSON leniently: names lowercased, nulls dropped, numbers and booleans
/// turned into strings, lists kept.
pub fn from_json(value: &serde_json::Value) -> HeaderMap {
    let mut out = HeaderMap::new();
    if let Some(obj) = value.as_object() {
        for (k, v) in obj {
            let scalar = |v: &serde_json::Value| match v {
                serde_json::Value::String(s) => Some(s.clone()),
                serde_json::Value::Number(n) => Some(n.to_string()),
                serde_json::Value::Bool(b) => Some(b.to_string()),
                _ => None,
            };
            let hv = match v {
                serde_json::Value::Array(items) => HeaderValue::Many(items.iter().filter_map(scalar).collect()),
                other => match scalar(other) {
                    Some(s) => HeaderValue::One(s),
                    None => continue,
                },
            };
            out.insert(k.to_ascii_lowercase(), hv);
        }
    }
    out
}

/// `#[serde(deserialize_with = "headers::lenient")]`
pub fn lenient<'de, D: Deserializer<'de>>(d: D) -> Result<HeaderMap, D::Error> {
    Ok(from_json(&serde_json::Value::deserialize(d)?))
}

/// From hyper's headers. Repeated headers become a list for `set-cookie` and are joined with
/// ", " otherwise (`; ` for `cookie`), as Node does.
pub fn from_http(h: &http::HeaderMap) -> HeaderMap {
    let mut out = HeaderMap::new();
    for name in h.keys() {
        let values: Vec<String> = h.get_all(name).iter().map(|v| String::from_utf8_lossy(v.as_bytes()).into_owned()).collect();
        let key = name.as_str().to_string();
        let hv = if values.len() == 1 {
            HeaderValue::One(values.into_iter().next().unwrap())
        } else if key == "set-cookie" {
            HeaderValue::Many(values)
        } else if key == "cookie" {
            HeaderValue::One(values.join("; "))
        } else {
            HeaderValue::One(values.join(", "))
        };
        out.insert(key, hv);
    }
    out
}

/// Into hyper's headers; names or values that aren't valid HTTP are skipped.
pub fn to_http(h: &HeaderMap) -> http::HeaderMap {
    let mut out = http::HeaderMap::new();
    for (name, value) in h {
        let Ok(name) = http::header::HeaderName::from_bytes(name.as_bytes()) else { continue };
        for v in value.values() {
            if let Ok(v) = http::HeaderValue::from_str(v) {
                out.append(name.clone(), v);
            }
        }
    }
    out
}

pub fn get(h: &HeaderMap, name: &str) -> Option<String> {
    h.get(name).map(|v| v.joined())
}

/// A copy with every name lowercased.
pub fn lower_keys(h: &HeaderMap) -> HeaderMap {
    h.iter().map(|(k, v)| (k.to_ascii_lowercase(), v.clone())).collect()
}

/// Headers the proxy recomputes for a new body; a stale value would corrupt the message.
pub fn drop_length_headers(h: &HeaderMap) -> HeaderMap {
    let mut out = h.clone();
    out.shift_remove("content-length");
    out.shift_remove("transfer-encoding");
    out
}

/// Connection-level headers, which never cross a proxy.
pub const HOP_BY_HOP: &[&str] =
    &["connection", "keep-alive", "proxy-connection", "proxy-authenticate", "proxy-authorization", "te", "trailer", "transfer-encoding", "upgrade"];

pub fn strip_hop_by_hop(h: &mut http::HeaderMap) {
    // Headers named in `Connection` are connection-level too.
    let named: Vec<String> = h
        .get_all(http::header::CONNECTION)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(',').map(|s| s.trim().to_ascii_lowercase()).collect::<Vec<_>>())
        .collect();
    for n in HOP_BY_HOP.iter().copied().map(String::from).chain(named) {
        h.remove(n.as_str());
    }
}
