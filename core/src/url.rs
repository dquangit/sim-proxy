//! The few parts of a URL sim-proxy needs, read the way a browser's `URL` reads them: host
//! lowercased, IPv6 brackets kept in `host` but not in `hostname`, default ports dropped.

#[derive(Debug, Clone, PartialEq)]
pub struct Url {
    pub scheme: String,
    /// Without brackets or port.
    pub hostname: String,
    /// Explicit, non-default port.
    pub port: Option<u16>,
    /// Starts with `/`.
    pub pathname: String,
    /// Empty, or starts with `?`.
    pub search: String,
}

impl Url {
    pub fn parse(s: &str) -> Option<Url> {
        let (scheme, rest) = s.split_once("://")?;
        let scheme = scheme.to_ascii_lowercase();
        if scheme.is_empty() || !scheme.chars().all(|c| c.is_ascii_alphanumeric() || "+-.".contains(c)) {
            return None;
        }
        let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
        let (authority, tail) = rest.split_at(end);
        let authority = authority.rsplit_once('@').map(|(_, a)| a).unwrap_or(authority);
        let (hostname, port) = split_host_port(authority)?;
        if hostname.is_empty() {
            return None;
        }
        let tail = tail.split('#').next().unwrap_or("");
        let (path, query) = match tail.find('?') {
            Some(i) => (&tail[..i], &tail[i..]),
            None => (tail, ""),
        };
        let default = match scheme.as_str() {
            "http" | "ws" => Some(80),
            "https" | "wss" => Some(443),
            _ => None,
        };
        Some(Url {
            scheme,
            hostname: hostname.to_ascii_lowercase(),
            port: port.filter(|p| Some(*p) != default),
            pathname: if path.is_empty() { "/".into() } else { path.into() },
            search: if query == "?" { String::new() } else { query.into() },
        })
    }

    /// `hostname[:port]`, IPv6 in brackets.
    pub fn host(&self) -> String {
        let name = if self.hostname.contains(':') { format!("[{}]", self.hostname) } else { self.hostname.clone() };
        match self.port {
            Some(p) => format!("{name}:{p}"),
            None => name,
        }
    }

    /// The port in use, default ports included.
    pub fn effective_port(&self) -> u16 {
        self.port.unwrap_or(if self.scheme == "https" || self.scheme == "wss" { 443 } else { 80 })
    }

    pub fn path_and_query(&self) -> String {
        format!("{}{}", self.pathname, self.search)
    }

    pub fn to_url_string(&self) -> String {
        format!("{}://{}{}{}", self.scheme, self.host(), self.pathname, self.search)
    }

    /// Query parameters, percent-decoded, `+` as space.
    pub fn query_pairs(&self) -> Vec<(String, String)> {
        self.search.trim_start_matches('?').split('&').filter(|p| !p.is_empty()).map(query_pair).collect()
    }
}

/// One `key=value` from a query string, percent-decoded, `+` as space. No `=` gives an empty value.
pub fn query_pair(raw: &str) -> (String, String) {
    let (k, v) = raw.split_once('=').unwrap_or((raw, ""));
    (percent_decode(k), percent_decode(v))
}

/// `host`, `host:port`, `[v6]` or `[v6]:port`.
pub fn split_host_port(authority: &str) -> Option<(String, Option<u16>)> {
    if let Some(rest) = authority.strip_prefix('[') {
        let (h, after) = rest.split_once(']')?;
        let port = match after.strip_prefix(':') {
            Some(p) if !p.is_empty() => Some(p.parse().ok()?),
            _ => None,
        };
        return Some((h.to_string(), port));
    }
    match authority.rsplit_once(':') {
        Some((h, p)) if !h.contains(':') => {
            let port = if p.is_empty() { None } else { Some(p.parse().ok()?) };
            Some((h.to_string(), port))
        }
        _ => Some((authority.to_string(), None)),
    }
}

fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let hex = |b: u8| (b as char).to_digit(16).map(|d| d as u8);
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'+' => out.push(b' '),
            b'%' if i + 2 < bytes.len() && hex(bytes[i + 1]).is_some() && hex(bytes[i + 2]).is_some() => {
                out.push(hex(bytes[i + 1]).unwrap() * 16 + hex(bytes[i + 2]).unwrap());
                i += 2;
            }
            b => out.push(b),
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// The hostname of `url`, or "" if it isn't a URL.
pub fn hostname_of(url: &str) -> String {
    Url::parse(url).map(|u| u.hostname).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_like_a_browser() {
        let u = Url::parse("HTTPS://API.Example.com:443/v1/x?a=1#frag").unwrap();
        assert_eq!(u.host(), "api.example.com");
        assert_eq!(u.pathname, "/v1/x");
        assert_eq!(u.search, "?a=1");
        let u = Url::parse("http://localhost:3000").unwrap();
        assert_eq!((u.host(), u.pathname.as_str()), ("localhost:3000".into(), "/"));
        let u = Url::parse("http://[::1]:8080/a").unwrap();
        assert_eq!((u.hostname.as_str(), u.host()), ("::1", "[::1]:8080".into()));
        assert!(Url::parse("api.example.com").is_none());
        assert_eq!(Url::parse("http://h/?q=a+b&x=%41").unwrap().query_pairs(), vec![("q".into(), "a b".into()), ("x".into(), "A".into())]);
    }
}
