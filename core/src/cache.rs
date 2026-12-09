//! "Disable cache": make every intercepted exchange a fresh, full download.
//! - Requests lose their conditional headers, so the server can't answer 304 Not Modified, and
//!   ask caches along the way not to answer from storage.
//! - Responses lose their validators and expiry and say "don't store", so the app's HTTP cache
//!   (URLCache, OkHttp's cache) keeps nothing to reuse next time.
use crate::headers::{HeaderMap, HeaderValue};

const REQUEST_REMOVE: &[&str] = &["if-none-match", "if-modified-since"];
const REQUEST_SET: &[(&str, &str)] = &[("cache-control", "no-cache"), ("pragma", "no-cache")];
const RESPONSE_REMOVE: &[&str] = &["etag", "last-modified", "expires", "age"];
const RESPONSE_SET: &[(&str, &str)] = &[("cache-control", "no-store, no-cache, must-revalidate, max-age=0"), ("pragma", "no-cache")];

fn rewrite(headers: &HeaderMap, remove: &[&str], set: &[(&str, &str)]) -> (HeaderMap, bool) {
    let mut out = headers.clone();
    let mut changed = false;
    for name in remove {
        changed |= out.shift_remove(*name).is_some();
    }
    for (name, value) in set {
        let v = HeaderValue::from(*value);
        if out.get(*name) != Some(&v) {
            out.insert(name.to_string(), v);
            changed = true;
        }
    }
    (out, changed)
}

pub fn no_cache_request(headers: &HeaderMap) -> (HeaderMap, bool) {
    rewrite(headers, REQUEST_REMOVE, REQUEST_SET)
}

pub fn no_cache_response(headers: &HeaderMap) -> (HeaderMap, bool) {
    rewrite(headers, RESPONSE_REMOVE, RESPONSE_SET)
}
