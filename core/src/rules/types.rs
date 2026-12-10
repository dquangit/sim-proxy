//! Rules as the UI writes them. The store keeps the JSON exactly as sent; these types are how
//! the proxy reads it. A rule or action it can't read is skipped rather than failing the list.
use bytes::Bytes;
use indexmap::IndexMap;
use serde::{Deserialize, Serialize};

use crate::headers::HeaderMap;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Phase {
    Request,
    Response,
}

/// Which traffic a rule applies to. Every field that is set must match.
/// - `method`: exact, case-insensitive (`GET`).
/// - `host`: glob (`*.example.com`), case-insensitive.
/// - `path`: glob against the pathname (`/api/*/stores`, `**` crosses `/`), or `re:<regex>`
///   against pathname + query.
/// - `query`: conditions on query parameters, joined by `&` or newlines, all of which must hold,
///   in any order, other parameters ignored: `key=value` (value is a glob), `key` (present),
///   `!key` (absent), `!key=value` (no such pair).
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct Match {
    pub method: Option<String>,
    pub host: Option<String>,
    pub path: Option<String>,
    pub query: Option<String>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MockRule {
    pub id: String,
    pub name: String,
    pub enabled: bool,
    #[serde(rename = "match", default)]
    pub matcher: Match,
    pub status: u16,
    #[serde(default)]
    pub headers: IndexMap<String, String>,
    #[serde(default)]
    pub body: String,
    /// Absolute path of a file whose contents replace `body`.
    pub body_file: Option<String>,
    pub delay_ms: Option<f64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum FailKind {
    Reset,
    Close,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum RewriteAction {
    /// The user edited `original` (a captured body) into `edited`. Only what they changed is
    /// applied to the live body; every other field keeps its live value.
    JsonEdit { original: serde_json::Value, edited: serde_json::Value },
    /// Like `JsonEdit`, for headers.
    HeadersEdit {
        #[serde(deserialize_with = "crate::headers::lenient")]
        original: HeaderMap,
        #[serde(deserialize_with = "crate::headers::lenient")]
        edited: HeaderMap,
    },
    SetHeader { name: String, value: String },
    RemoveHeader { name: String },
    SetStatus { status: u16 },
    JsonSet { path: String, value: serde_json::Value },
    JsonDelete { path: String },
    ReplaceText { find: String, replace: String },
    SetBody { body: String },
    Delay { ms: f64 },
    Fail { kind: FailKind },
}

#[derive(Clone, Debug)]
pub struct RewriteRule {
    pub id: String,
    pub name: String,
    pub enabled: bool,
    pub matcher: Match,
    pub phase: Phase,
    pub actions: Vec<RewriteAction>,
}

#[derive(Clone, Debug, Deserialize)]
pub struct BreakpointRule {
    pub id: String,
    pub name: String,
    pub enabled: bool,
    #[serde(rename = "match", default)]
    pub matcher: Match,
    pub phases: Vec<Phase>,
}

#[derive(Clone, Debug)]
pub enum Rule {
    Mock(MockRule),
    Rewrite(RewriteRule),
    Breakpoint(BreakpointRule),
}

impl Rule {
    /// Read one rule from the UI's JSON. Unknown rewrite actions are dropped, not fatal.
    pub fn from_json(v: &serde_json::Value) -> Option<Rule> {
        match v.get("type")?.as_str()? {
            "mock" => serde_json::from_value(v.clone()).ok().map(Rule::Mock),
            "breakpoint" => serde_json::from_value(v.clone()).ok().map(Rule::Breakpoint),
            "rewrite" => {
                #[derive(Deserialize)]
                struct Raw {
                    id: String,
                    name: String,
                    enabled: bool,
                    #[serde(rename = "match", default)]
                    matcher: Match,
                    phase: Phase,
                    #[serde(default)]
                    actions: Vec<serde_json::Value>,
                }
                let raw: Raw = serde_json::from_value(v.clone()).ok()?;
                Some(Rule::Rewrite(RewriteRule {
                    id: raw.id,
                    name: raw.name,
                    enabled: raw.enabled,
                    matcher: raw.matcher,
                    phase: raw.phase,
                    actions: raw.actions.into_iter().filter_map(|a| serde_json::from_value(a).ok()).collect(),
                }))
            }
            _ => None,
        }
    }

    pub fn id(&self) -> &str {
        match self {
            Rule::Mock(r) => &r.id,
            Rule::Rewrite(r) => &r.id,
            Rule::Breakpoint(r) => &r.id,
        }
    }
}

/// The parts of a request or response that rules read and change.
#[derive(Clone, Debug, Default)]
pub struct Message {
    pub method: Option<String>,
    pub url: Option<String>,
    pub status_code: Option<u16>,
    pub headers: HeaderMap,
    /// Decoded body (no content-encoding).
    pub body: Bytes,
}

#[derive(Clone, Debug)]
pub struct RequestInfo {
    pub method: String,
    pub url: String,
}
