//! Matching rules to traffic, and applying rewrite actions. Pure functions, no I/O.
use bytes::Bytes;
use regex::{Regex, RegexBuilder};
use serde_json::{Map, Value};

use super::types::{BreakpointRule, FailKind, Match, Message, MockRule, Phase, RequestInfo, RewriteAction, Rule};
use crate::{
    headers::{HeaderMap, HeaderValue},
    url::{query_pair, Url},
};

/// `**` matches anything, `*` matches anything but `separator`. Case-insensitive, whole string.
pub fn glob_to_regex(glob: &str, separator: char) -> Regex {
    let mut out = String::from("^");
    let mut chars = glob.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '*' && chars.peek() == Some(&'*') {
            chars.next();
            out.push_str(".*");
        } else if c == '*' {
            out.push_str(&format!("[^{}]*", regex::escape(&separator.to_string())));
        } else {
            out.push_str(&regex::escape(&c.to_string()));
        }
    }
    out.push('$');
    RegexBuilder::new(&out).case_insensitive(true).build().expect("escaped glob is a valid regex")
}

fn set(s: &Option<String>) -> Option<&str> {
    s.as_deref().filter(|s| !s.is_empty())
}

pub fn matches(m: &Match, req: &RequestInfo) -> bool {
    let Some(url) = Url::parse(&req.url) else { return false };
    if let Some(method) = set(&m.method) {
        if !method.eq_ignore_ascii_case(&req.method) {
            return false;
        }
    }
    if let Some(host) = set(&m.host) {
        let re = glob_to_regex(host, '/');
        if !re.is_match(&url.host()) && !re.is_match(&url.hostname) {
            return false;
        }
    }
    if let Some(path) = set(&m.path) {
        if let Some(pattern) = path.strip_prefix("re:") {
            // An invalid pattern matches nothing rather than breaking the request.
            match Regex::new(pattern) {
                Ok(re) if re.is_match(&url.path_and_query()) => {}
                _ => return false,
            }
        } else if !glob_to_regex(path, '/').is_match(&url.pathname) {
            return false;
        }
    }
    if let Some(query) = set(&m.query) {
        if !query_matches(query, &url.query_pairs()) {
            return false;
        }
    }
    true
}

/// Every condition in `conditions` holds for `pairs`. See [`Match::query`].
pub fn query_matches(conditions: &str, pairs: &[(String, String)]) -> bool {
    conditions.split(['&', '\n']).map(str::trim).all(|condition| {
        let (negated, condition) = match condition.strip_prefix('!') {
            Some(rest) => (true, rest.trim_start()),
            None => (false, condition),
        };
        if condition.is_empty() {
            return true;
        }
        // Decoded the way the request's own parameters are, so `a%20b`, `a+b` and `a b` agree.
        let (key, value) = query_pair(condition);
        let found = if condition.contains('=') {
            let re = glob_to_regex(&value, '\n');
            pairs.iter().any(|(k, v)| *k == key && re.is_match(v))
        } else {
            pairs.iter().any(|(k, _)| *k == key)
        };
        found != negated
    })
}

pub fn find_mock<'a>(rules: &'a [Rule], req: &RequestInfo) -> Option<&'a MockRule> {
    rules.iter().find_map(|r| match r {
        Rule::Mock(m) if m.enabled && matches(&m.matcher, req) => Some(m),
        _ => None,
    })
}

pub fn find_breakpoint<'a>(rules: &'a [Rule], phase: Phase, req: &RequestInfo) -> Option<&'a BreakpointRule> {
    rules.iter().find_map(|r| match r {
        Rule::Breakpoint(b) if b.enabled && b.phases.contains(&phase) && matches(&b.matcher, req) => Some(b),
        _ => None,
    })
}

// ---------- JSON paths: `data.items[0].name` or `data.items.0.name` ----------

#[derive(Debug, Clone, PartialEq)]
pub enum Key {
    Name(String),
    Index(usize),
}

impl Key {
    fn as_name(&self) -> String {
        match self {
            Key::Name(s) => s.clone(),
            Key::Index(i) => i.to_string(),
        }
    }
}

pub fn parse_json_path(path: &str) -> Vec<Key> {
    let bracket = Regex::new(r"\[(\d+)\]").unwrap();
    bracket
        .replace_all(path, ".$1")
        .split('.')
        .filter(|raw| !raw.is_empty() && *raw != "$")
        .map(|raw| match raw.parse::<usize>() {
            Ok(i) if raw.chars().all(|c| c.is_ascii_digit()) => Key::Index(i),
            _ => Key::Name(raw.to_string()),
        })
        .collect()
}

/// The child at `key`, made a container (an array if `next` is an index) when it isn't one.
/// `None` where JavaScript would silently do nothing: a name on an array, or a scalar parent.
fn child_or_create<'a>(node: &'a mut Value, key: &Key, next_is_index: bool) -> Option<&'a mut Value> {
    let fresh = || if next_is_index { Value::Array(vec![]) } else { Value::Object(Map::new()) };
    let slot = match (node, key) {
        (Value::Object(map), k) => map.entry(k.as_name()).or_insert(Value::Null),
        (Value::Array(items), Key::Index(i)) => {
            if items.len() <= *i {
                items.resize(*i + 1, Value::Null);
            }
            &mut items[*i]
        }
        _ => return None,
    };
    if !slot.is_object() && !slot.is_array() {
        *slot = fresh();
    }
    Some(slot)
}

pub fn json_set(mut root: Value, path: &str, value: Value) -> Value {
    let keys = parse_json_path(path);
    let Some((last, parents)) = keys.split_last() else { return value };
    let mut node = &mut root;
    for (i, key) in parents.iter().enumerate() {
        let next_is_index = matches!(keys[i + 1], Key::Index(_));
        match child_or_create(node, key, next_is_index) {
            Some(child) => node = child,
            None => return root,
        }
    }
    match (node, last) {
        (Value::Object(map), k) => {
            map.insert(k.as_name(), value);
        }
        (Value::Array(items), Key::Index(i)) => {
            if items.len() <= *i {
                items.resize(*i + 1, Value::Null);
            }
            items[*i] = value;
        }
        _ => {}
    }
    root
}

pub fn json_delete(mut root: Value, path: &str) -> Value {
    let keys = parse_json_path(path);
    let Some((last, parents)) = keys.split_last() else { return root };
    let mut node = &mut root;
    for key in parents {
        let next = match (node, key) {
            (Value::Object(map), k) => map.get_mut(&k.as_name()),
            (Value::Array(items), Key::Index(i)) => items.get_mut(*i),
            _ => None,
        };
        match next {
            Some(n) if !n.is_null() => node = n,
            _ => return root,
        }
    }
    match (node, last) {
        (Value::Array(items), Key::Index(i)) => {
            if *i < items.len() {
                items.remove(*i);
            }
        }
        (Value::Object(map), k) => {
            map.shift_remove(&k.as_name());
        }
        _ => {}
    }
    root
}

// ---------- JSON edits: replay a user's edit of a captured body onto the live body ----------

/// Deep equality, with numbers compared by value (1 equals 1.0) and object keys in any order.
pub fn json_equal(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Number(x), Value::Number(y)) => x == y || x.as_f64() == y.as_f64(),
        (Value::Array(x), Value::Array(y)) => x.len() == y.len() && x.iter().zip(y).all(|(p, q)| json_equal(p, q)),
        (Value::Object(x), Value::Object(y)) => x.len() == y.len() && x.iter().all(|(k, v)| y.get(k).is_some_and(|w| json_equal(v, w))),
        _ => a == b,
    }
}

/// Add `added` into `live`, merging objects key by key; anything else replaces.
fn merge_into(live: Option<&Value>, added: &Value) -> Value {
    match (live, added) {
        (Some(Value::Object(l)), Value::Object(a)) => {
            let mut out = l.clone();
            for (k, v) in a {
                let merged = merge_into(out.get(k), v);
                out.insert(k.clone(), merged);
            }
            Value::Object(out)
        }
        _ => added.clone(),
    }
}

/// Three-way merge: apply the difference between `original` and `edited` to `live`.
/// - Unchanged parts keep their live values, so the rest of the response stays real.
/// - A changed value is replaced; a removed key is deleted; an added key is merged in.
/// - Arrays edited item by item (same length) are patched by index; an array whose length
///   changed is replaced as a whole.
/// - If the live value's shape differs from the original's, the edited value replaces it.
pub fn apply_json_edit(live: &Value, original: &Value, edited: &Value) -> Value {
    if json_equal(original, edited) {
        return live.clone();
    }
    match (live, original, edited) {
        (Value::Object(l), Value::Object(o), Value::Object(e)) => {
            let mut out = l.clone();
            for k in o.keys() {
                if !e.contains_key(k) {
                    out.shift_remove(k);
                }
            }
            for (k, v) in e {
                let next = match o.get(k) {
                    Some(ov) => apply_json_edit(out.get(k).unwrap_or(&Value::Null), ov, v),
                    None => merge_into(out.get(k), v),
                };
                out.insert(k.clone(), next);
            }
            Value::Object(out)
        }
        (Value::Array(l), Value::Array(o), Value::Array(e)) if o.len() == e.len() => {
            let mut out = l.clone();
            for (i, v) in e.iter().enumerate() {
                if i < out.len() {
                    out[i] = apply_json_edit(&out[i], &o[i], v);
                }
            }
            Value::Array(out)
        }
        _ => edited.clone(),
    }
}

fn header_json(v: &HeaderValue) -> Value {
    serde_json::to_value(v).unwrap_or(Value::Null)
}

/// Apply the header lines that differ between `original` and `edited` to `live` (names are lowercase).
pub fn apply_headers_edit(live: &HeaderMap, original: &HeaderMap, edited: &HeaderMap) -> HeaderMap {
    let mut out = live.clone();
    for name in original.keys() {
        if !edited.contains_key(name) {
            out.shift_remove(name);
        }
    }
    for (name, value) in edited {
        let unchanged = original.get(name).is_some_and(|o| json_equal(&header_json(o), &header_json(value)));
        if !unchanged {
            out.insert(name.clone(), value.clone());
        }
    }
    out
}

// ---------- Rewrites ----------

#[derive(Debug, Clone)]
pub struct RewriteResult {
    pub message: Message,
    /// Rules that matched, by name, for the flow's tags.
    pub applied: Vec<String>,
    pub delay_ms: f64,
    pub fail: Option<FailKind>,
    pub warnings: Vec<String>,
}

/// A JavaScript `String.replace` replacement (`$1`, `$&`, `$<name>`, `$$`) in Rust regex syntax.
pub fn js_replacement(replace: &str) -> String {
    let mut out = String::new();
    let mut chars = replace.chars().peekable();
    while let Some(c) = chars.next() {
        if c != '$' {
            out.push(c);
            continue;
        }
        match chars.peek().copied() {
            Some('$') => {
                chars.next();
                out.push_str("$$");
            }
            Some('&') => {
                chars.next();
                out.push_str("${0}");
            }
            Some(d) if d.is_ascii_digit() => {
                let mut n = String::new();
                while let Some(d) = chars.peek().copied().filter(|d| d.is_ascii_digit() && n.len() < 2) {
                    n.push(d);
                    chars.next();
                }
                out.push_str(&format!("${{{n}}}"));
            }
            Some('<') => {
                let rest: String = chars.clone().collect();
                match rest[1..].find('>') {
                    Some(end) => {
                        let name = &rest[1..1 + end];
                        out.push_str(&format!("${{{name}}}"));
                        for _ in 0..end + 2 {
                            chars.next();
                        }
                    }
                    None => out.push_str("$$"),
                }
            }
            _ => out.push_str("$$"),
        }
    }
    out
}

fn apply_action(msg: &mut Message, action: &RewriteAction, phase: Phase, result: &mut RewriteResult) {
    match action {
        RewriteAction::SetHeader { name, value } => {
            msg.headers.insert(name.to_ascii_lowercase(), HeaderValue::One(value.clone()));
        }
        RewriteAction::RemoveHeader { name } => {
            msg.headers.shift_remove(&name.to_ascii_lowercase());
        }
        RewriteAction::HeadersEdit { original, edited } => {
            msg.headers = apply_headers_edit(&msg.headers, original, edited);
        }
        RewriteAction::SetStatus { status } => {
            if phase == Phase::Response {
                msg.status_code = Some(*status);
            } else {
                result.warnings.push("setStatus ignored on a request".into());
            }
        }
        RewriteAction::SetBody { body } => msg.body = Bytes::from(body.clone()),
        RewriteAction::ReplaceText { find, replace } => match Regex::new(find) {
            Ok(re) => {
                let text = String::from_utf8_lossy(&msg.body).into_owned();
                msg.body = Bytes::from(re.replace_all(&text, js_replacement(replace).as_str()).into_owned());
            }
            Err(e) => result.warnings.push(format!("replaceText: invalid pattern: {e}")),
        },
        RewriteAction::JsonEdit { .. } | RewriteAction::JsonSet { .. } | RewriteAction::JsonDelete { .. } => {
            let json: Value = match serde_json::from_slice(&msg.body) {
                Ok(v) => v,
                Err(_) => {
                    let what = match action {
                        RewriteAction::JsonSet { path, .. } => format!("jsonSet {path}"),
                        RewriteAction::JsonDelete { path } => format!("jsonDelete {path}"),
                        _ => "jsonEdit".into(),
                    };
                    result.warnings.push(format!("{what}: body is not JSON"));
                    return;
                }
            };
            let json = match action {
                RewriteAction::JsonEdit { original, edited } => {
                    if json_equal(original, edited) {
                        return;
                    }
                    apply_json_edit(&json, original, edited)
                }
                RewriteAction::JsonSet { path, value } => json_set(json, path, value.clone()),
                RewriteAction::JsonDelete { path } => json_delete(json, path),
                _ => unreachable!(),
            };
            msg.body = Bytes::from(serde_json::to_vec(&json).expect("JSON serializes"));
        }
        RewriteAction::Delay { ms } => result.delay_ms += ms.max(0.0),
        RewriteAction::Fail { kind } => result.fail = Some(*kind),
    }
}

/// Apply every enabled rewrite rule for `phase` that matches `req`, in order.
pub fn apply_rewrites(rules: &[Rule], phase: Phase, req: &RequestInfo, message: &Message) -> RewriteResult {
    let mut result = RewriteResult { message: message.clone(), applied: vec![], delay_ms: 0.0, fail: None, warnings: vec![] };
    let mut msg = message.clone();
    for rule in rules {
        let Rule::Rewrite(rule) = rule else { continue };
        if !rule.enabled || rule.phase != phase || !matches(&rule.matcher, req) {
            continue;
        }
        for action in &rule.actions {
            apply_action(&mut msg, action, phase, &mut result);
        }
        result.applied.push(rule.name.clone());
    }
    result.message = msg;
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn req(url: &str, method: &str) -> RequestInfo {
        RequestInfo { method: method.into(), url: url.into() }
    }
    fn get(url: &str) -> RequestInfo {
        req(url, "GET")
    }
    fn msg(body: &str) -> Message {
        Message { headers: [("content-type".to_string(), HeaderValue::from("application/json"))].into_iter().collect(), body: Bytes::from(body.to_string()), ..Default::default() }
    }
    fn rules(v: Value) -> Vec<Rule> {
        v.as_array().unwrap().iter().map(|r| Rule::from_json(r).expect("rule parses")).collect()
    }
    fn rewrite(actions: Value, phase: &str, m: Value) -> Vec<Rule> {
        rules(json!([{ "id": "r", "name": "rw", "enabled": true, "type": "rewrite", "phase": phase, "match": m, "actions": actions }]))
    }
    fn body_json(m: &Message) -> Value {
        serde_json::from_slice(&m.body).unwrap()
    }
    fn mt(v: Value) -> Match {
        serde_json::from_value(v).unwrap()
    }

    #[test]
    fn glob_star_stops_at_slash_double_star_crosses() {
        assert!(glob_to_regex("/api/*/stores", '/').is_match("/api/v1/stores"));
        assert!(!glob_to_regex("/api/*/stores", '/').is_match("/api/v1/x/stores"));
        assert!(glob_to_regex("/api/**", '/').is_match("/api/v1/x/stores"));
        assert!(!glob_to_regex("/a.b", '/').is_match("/axb"));
    }

    #[test]
    fn matches_method_host_and_path() {
        let m = mt(json!({ "method": "post", "host": "*.example.com", "path": "/v1/*" }));
        assert!(matches(&m, &req("https://api.example.com/v1/login", "POST")));
        assert!(!matches(&m, &req("https://api.example.com/v1/login", "GET")));
        assert!(!matches(&m, &req("https://example.org/v1/login", "POST")));
        assert!(matches(&mt(json!({ "host": "localhost" })), &get("http://localhost:3000/")));
        assert!(matches(&mt(json!({ "host": "localhost:3000" })), &get("http://localhost:3000/")));
        assert!(matches(&mt(json!({ "path": "/items" })), &get("https://h/items?page=2")));
        assert!(matches(&mt(json!({ "path": "re:page=2$" })), &get("https://h/items?page=2")));
        assert!(!matches(&mt(json!({ "path": "re:page=3$" })), &get("https://h/items?page=2")));
        assert!(matches(&mt(json!({})), &get("https://anything/")));
        assert!(matches(&mt(json!({ "method": "", "host": "" })), &get("https://anything/")));
    }

    #[test]
    fn matches_query_conditions_in_any_order() {
        let url = "https://h/stores/1/carts/2/rewards?page=1&onlyTotalApplicableCount=true&name=a%20b";
        let q = |query: &str| mt(json!({ "path": "/stores/*/carts/*/rewards", "query": query }));
        assert!(matches(&q("onlyTotalApplicableCount=true"), &get(url)));
        assert!(matches(&q("page=1 & onlyTotalApplicableCount=true"), &get(url)));
        assert!(matches(&q("onlyTotalApplicableCount=true\npage=1"), &get(url)));
        assert!(!matches(&q("onlyTotalApplicableCount=false"), &get(url)));
        assert!(!matches(&q("onlyTotalApplicableCount=true&page=2"), &get(url)));
        assert!(!matches(&q("onlyTotalApplicableCount=true"), &get("https://h/stores/1/carts/2/rewards")));
        // Presence, absence, globbed and decoded values.
        assert!(matches(&q("page"), &get(url)));
        assert!(!matches(&q("missing"), &get(url)));
        assert!(matches(&q("!missing"), &get(url)));
        assert!(!matches(&q("!page"), &get(url)));
        assert!(matches(&q("!page=2"), &get(url)));
        assert!(!matches(&q("!page=1"), &get(url)));
        assert!(!matches(&q("onlyTotal*=true"), &get(url)), "keys are exact");
        assert!(matches(&q("onlyTotalApplicableCount=t*"), &get(url)));
        assert!(matches(&q("name=a b"), &get(url)));
        assert!(matches(&q("name=a+b"), &get(url)));
        assert!(matches(&q("name=a%20b"), &get(url)));
        // `key=` means present and empty.
        assert!(matches(&q("empty="), &get("https://h/stores/1/carts/2/rewards?empty=")));
        assert!(!matches(&q("empty="), &get("https://h/stores/1/carts/2/rewards?empty=x")));
        // Blank conditions match anything.
        assert!(matches(&q(" & \n"), &get(url)));
    }

    #[test]
    fn finds_the_first_enabled_mock_and_breakpoints_by_phase() {
        let list = rules(json!([
            { "id": "1", "name": "off", "enabled": false, "type": "mock", "match": {}, "status": 500, "headers": {}, "body": "" },
            { "id": "2", "name": "stores", "enabled": true, "type": "mock", "match": { "path": "/stores" }, "status": 200, "headers": {}, "body": "[]" },
            { "id": "3", "name": "bp", "enabled": true, "type": "breakpoint", "match": { "host": "h" }, "phases": ["response"] }
        ]));
        assert_eq!(find_mock(&list, &get("https://h/stores")).map(|m| m.id.as_str()), Some("2"));
        assert!(find_mock(&list, &get("https://h/other")).is_none());
        assert_eq!(find_breakpoint(&list, Phase::Response, &get("https://h/x")).map(|b| b.id.as_str()), Some("3"));
        assert!(find_breakpoint(&list, Phase::Request, &get("https://h/x")).is_none());
    }

    #[test]
    fn json_paths_set_and_delete() {
        assert_eq!(json_set(json!({}), "a.b[1].c", json!(5)), json!({ "a": { "b": [null, { "c": 5 }] } }));
        assert_eq!(json_set(json!({ "a": 1 }), "a", json!(2)), json!({ "a": 2 }));
        assert_eq!(json_set(json!({ "a": [1] }), "a.x", json!(2)), json!({ "a": [1] }));
        assert_eq!(json_delete(json!({ "a": { "b": 1, "c": 2 } }), "a.b"), json!({ "a": { "c": 2 } }));
        assert_eq!(json_delete(json!({ "a": [1, 2, 3] }), "a.1"), json!({ "a": [1, 3] }));
        assert_eq!(json_delete(json!({ "a": 1 }), "x.y.z"), json!({ "a": 1 }));
    }

    #[test]
    fn applies_json_header_and_status_actions_in_order() {
        let list = rewrite(
            json!([
                { "type": "jsonSet", "path": "data.points", "value": 0 },
                { "type": "jsonDelete", "path": "data.name" },
                { "type": "setHeader", "name": "X-Mocked", "value": "1" },
                { "type": "removeHeader", "name": "Content-Type" },
                { "type": "setStatus", "status": 503 }
            ]),
            "response",
            json!({}),
        );
        let mut input = msg(r#"{"data":{"points":120,"name":"A"}}"#);
        input.status_code = Some(200);
        let r = apply_rewrites(&list, Phase::Response, &get("https://h/"), &input);
        assert_eq!(body_json(&r.message), json!({ "data": { "points": 0 } }));
        assert_eq!(r.message.headers, [("x-mocked".to_string(), HeaderValue::from("1"))].into_iter().collect::<HeaderMap>());
        assert_eq!(r.message.status_code, Some(503));
        assert_eq!(r.applied, ["rw"]);
        // The input is left alone.
        assert_eq!(input.headers.len(), 1);
    }

    #[test]
    fn only_runs_matching_rules_of_the_phase() {
        let mut list = rewrite(json!([{ "type": "setBody", "body": "req" }]), "request", json!({}));
        list.extend(rewrite(json!([{ "type": "setBody", "body": "x" }]), "response", json!({ "path": "/other" })));
        let r = apply_rewrites(&list, Phase::Response, &get("https://h/"), &msg("orig"));
        assert_eq!(&r.message.body[..], b"orig");
        assert!(r.applied.is_empty());
    }

    #[test]
    fn collects_delay_and_failure_and_warns_on_non_json() {
        let list = rewrite(
            json!([{ "type": "delay", "ms": 100 }, { "type": "delay", "ms": 50 }, { "type": "jsonSet", "path": "a", "value": 1 }, { "type": "fail", "kind": "reset" }]),
            "response",
            json!({}),
        );
        let r = apply_rewrites(&list, Phase::Response, &get("https://h/"), &msg("<html>"));
        assert_eq!(r.delay_ms, 150.0);
        assert_eq!(r.fail, Some(FailKind::Reset));
        assert_eq!(r.warnings.len(), 1);
        assert_eq!(&r.message.body[..], b"<html>");
    }

    #[test]
    fn replaces_text_with_javascript_replacement_syntax() {
        let list = rewrite(json!([{ "type": "replaceText", "find": "Store (\\d)", "replace": "Shop $1" }]), "response", json!({}));
        assert_eq!(&apply_rewrites(&list, Phase::Response, &get("https://h/"), &msg("Store 1, Store 2")).message.body[..], b"Shop 1, Shop 2");
        assert_eq!(js_replacement("[$&] $1a $$ $<n>"), "[${0}] ${1}a $$ ${n}");
    }

    fn original() -> Value {
        json!({ "user": { "firstName": "Alex", "tier": "gold" }, "balance": 50, "promo": "X", "items": [{ "id": 1, "qty": 1 }, { "id": 2, "qty": 1 }] })
    }

    #[test]
    fn json_edit_applies_only_edited_fields() {
        let mut edited = original();
        edited["user"]["firstName"] = json!("Alex [R]");
        edited["items"][1]["qty"] = json!(9);
        let live = json!({ "user": { "firstName": "Alex", "tier": "platinum" }, "balance": 75, "promo": "Y", "items": [{ "id": 1, "qty": 3 }, { "id": 2, "qty": 4 }], "extra": true });
        assert_eq!(
            apply_json_edit(&live, &original(), &edited),
            json!({ "user": { "firstName": "Alex [R]", "tier": "platinum" }, "balance": 75, "promo": "Y", "items": [{ "id": 1, "qty": 3 }, { "id": 2, "qty": 9 }], "extra": true })
        );
    }

    #[test]
    fn json_edit_deletes_merges_and_replaces_resized_arrays() {
        let mut edited = original();
        edited.as_object_mut().unwrap().shift_remove("promo");
        edited["user"]["nickname"] = json!("Q");
        edited["items"] = json!([]);
        let mut live = original();
        live["user"] = json!({ "firstName": "Live", "tier": "gold" });
        assert_eq!(apply_json_edit(&live, &original(), &edited), json!({ "user": { "firstName": "Live", "tier": "gold", "nickname": "Q" }, "balance": 50, "items": [] }));
    }

    #[test]
    fn json_edit_with_empty_original_merges() {
        let live = json!({ "user": { "firstName": "A", "tier": "gold" }, "balance": 1 });
        assert_eq!(apply_json_edit(&live, &json!({}), &json!({ "user": { "firstName": "B" } })), json!({ "user": { "firstName": "B", "tier": "gold" }, "balance": 1 }));
    }

    #[test]
    fn json_edit_uses_edited_value_when_shapes_differ_and_ignores_no_ops() {
        assert_eq!(apply_json_edit(&json!({ "user": null }), &json!({ "user": { "a": 1 } }), &json!({ "user": { "a": 2 } })), json!({ "user": { "a": 2 } }));
        assert_eq!(apply_json_edit(&json!({ "a": 1 }), &original(), &original()), json!({ "a": 1 }));
        assert!(json_equal(&json!({ "a": 1, "b": [1.0] }), &json!({ "b": [1], "a": 1 })));
    }

    #[test]
    fn json_edit_runs_as_a_rewrite_action() {
        let list = rewrite(json!([{ "type": "jsonEdit", "original": { "a": 1, "b": 2 }, "edited": { "a": 5, "b": 2 } }]), "response", json!({}));
        let out = apply_rewrites(&list, Phase::Response, &get("https://x.test/"), &msg(r#"{"a":1,"b":3}"#));
        assert_eq!(body_json(&out.message), json!({ "a": 5, "b": 3 }));
        assert_eq!(out.applied, ["rw"]);
    }

    #[test]
    fn headers_edit_applies_changed_added_and_deleted_lines() {
        let h = |v: Value| crate::headers::from_json(&v);
        let original = h(json!({ "cache-control": "max-age=60", "etag": "\"v1\"", "x-region": "eu", "set-cookie": ["a=1", "b=2"] }));
        let edited = h(json!({ "cache-control": "no-store", "x-region": "eu", "set-cookie": ["a=1", "b=2"], "x-debug": "1" }));
        let live = h(json!({ "cache-control": "max-age=30", "etag": "\"v7\"", "x-region": "us", "set-cookie": ["c=3"], "date": "today" }));
        assert_eq!(apply_headers_edit(&live, &original, &edited), h(json!({ "cache-control": "no-store", "x-region": "us", "set-cookie": ["c=3"], "date": "today", "x-debug": "1" })));

        let list = rewrite(json!([{ "type": "headersEdit", "original": { "authorization": "Bearer old" }, "edited": { "authorization": "Bearer expired" } }]), "request", json!({}));
        let mut input = msg("");
        input.headers = h(json!({ "authorization": "Bearer live", "accept": "*/*" }));
        assert_eq!(apply_rewrites(&list, Phase::Request, &get("https://x.test/"), &input).message.headers, h(json!({ "authorization": "Bearer expired", "accept": "*/*" })));
    }

    #[test]
    fn skips_unknown_actions_and_rules() {
        let list = rewrite(json!([{ "type": "teleport" }, { "type": "setBody", "body": "ok" }]), "response", json!({}));
        assert_eq!(&apply_rewrites(&list, Phase::Response, &get("https://h/"), &msg("x")).message.body[..], b"ok");
        assert!(Rule::from_json(&json!({ "type": "mystery" })).is_none());
    }
}
