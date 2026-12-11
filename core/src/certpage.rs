//! The page a phone opens to install the sim-proxy CA over Wi-Fi: `http://<Mac address>:8080`
//! before its proxy is set, or `http://sim-proxy.cert` after. Only the public certificate is served.
use std::collections::HashSet;

use bytes::Bytes;

use crate::url::Url;

/// A made-up host the proxy answers itself, like Charles's chls.pro/ssl or mitmproxy's mitm.it.
pub const CERT_HOST: &str = "sim-proxy.cert";

/// The Mac's IPv4 addresses on its networks, for the page and the Setup tab.
pub fn lan_addresses() -> Vec<String> {
    if_addrs::get_if_addrs()
        .unwrap_or_default()
        .into_iter()
        .filter(|i| !i.is_loopback() && i.ip().is_ipv4())
        .map(|i| i.ip().to_string())
        .collect()
}

pub fn hostname() -> String {
    let mut buf = [0u8; 256];
    // SAFETY: gethostname writes at most `buf.len()` bytes into `buf`.
    let ok = unsafe { libc::gethostname(buf.as_mut_ptr() as *mut libc::c_char, buf.len()) } == 0;
    if !ok {
        return String::new();
    }
    let end = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
    String::from_utf8_lossy(&buf[..end]).to_ascii_lowercase()
}

/// Every name this Mac answers to, so a request sent straight to the proxy port can be recognised.
/// Every name this Mac answers to: loopback, its hostname and its addresses.
pub(crate) fn own_names() -> HashSet<String> {
    let host = hostname();
    let mut names: HashSet<String> = ["localhost", "127.0.0.1", "::1"].iter().map(|s| s.to_string()).collect();
    names.insert(format!("{}.local", host.trim_end_matches(".local")));
    names.insert(host);
    for i in if_addrs::get_if_addrs().unwrap_or_default() {
        names.insert(i.ip().to_string().to_ascii_lowercase());
    }
    names
}

/// Whether `url` is for sim-proxy's own page: the made-up host through the proxy, or this Mac
/// on the proxy port (a request sent there directly, which would otherwise loop back to itself).
pub fn is_cert_page_request(url: &str, proxy_port: u16) -> bool {
    let Some(u) = Url::parse(url) else { return false };
    if u.hostname == CERT_HOST {
        return true;
    }
    u.effective_port() == proxy_port && own_names().contains(&u.hostname)
}

fn escape_html(s: &str) -> String {
    s.chars()
        .map(|c| match c {
            '&' | '<' | '>' | '"' | '\'' => format!("&#{};", c as u32),
            c => c.to_string(),
        })
        .collect()
}

fn page(proxy_host: &str, proxy_port: u16, via_proxy: bool) -> String {
    let proxy_step = if via_proxy {
        r#"<p class="ok">This device is already going through sim-proxy.</p>"#.to_string()
    } else {
        format!(
            r#"<p>After installing, set this Wi-Fi network's proxy to <b>Manual</b>: server <code>{}</code>, port <code>{proxy_port}</code>.</p>"#,
            escape_html(proxy_host)
        )
    };
    PAGE.replace("{proxy_step}", &proxy_step)
}

const PAGE: &str = r#"<!doctype html>
<html lang="en"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width, initial-scale=1">
<title>sim-proxy certificate</title>
<style>
  body { font: 16px/1.5 -apple-system, system-ui, sans-serif; margin: 0 auto; max-width: 560px; padding: 20px; color: #1f2328; background: #fff; }
  h1 { font-size: 22px; margin: 0 0 8px; }
  h2 { font-size: 17px; margin: 24px 0 8px; }
  a.button { display: block; text-align: center; padding: 12px; border-radius: 10px; background: #2563eb; color: #fff; text-decoration: none; font-weight: 600; }
  code { background: #eef0f3; padding: 1px 5px; border-radius: 4px; }
  ol { padding-left: 22px; } li { margin: 4px 0; }
  .muted { color: #6b7280; font-size: 14px; } .ok { color: #16a34a; }
  @media (prefers-color-scheme: dark) { body { color: #e6e8eb; background: #17191d; } code { background: #2a2e35; } .muted { color: #9099a6; } }
</style></head><body>
<h1>sim-proxy certificate</h1>
<p>Install this on a device you test with, so sim-proxy can show its HTTPS traffic. Remove it when you're done.</p>
{proxy_step}
<h2>iPhone or iPad</h2>
<a class="button" href="/ca.pem">Download for iPhone or iPad</a>
<ol>
  <li>Tap <b>Allow</b>, then <b>Close</b>.</li>
  <li>Settings → General → VPN &amp; Device Management → <b>sim-proxy CA</b> → Install.</li>
  <li>Settings → General → About → Certificate Trust Settings → turn on <b>sim-proxy CA</b>. Without this, HTTPS fails.</li>
</ol>
<h2>Android</h2>
<a class="button" href="/ca.crt">Download for Android</a>
<ol>
  <li>Settings → Security → Encryption &amp; credentials → Install a certificate → <b>CA certificate</b>, then pick <code>sim-proxy-ca.crt</code> from Downloads. The menu names vary by phone; search Settings for "certificate".</li>
  <li>Native apps trust it only in debug builds with a network security config; Flutter apps need the sim-proxy hook. See sim-proxy's Setup tab.</li>
</ol>
<p class="muted">Served by sim-proxy on this Mac. This page only offers the public certificate.</p>
</body></html>"#;

pub struct CertResponse {
    pub status: u16,
    pub headers: Vec<(&'static str, String)>,
    pub body: Bytes,
}

/// The response for a cert-page request: the page, or the certificate for `/ca.pem` and `/ca.crt`.
pub fn cert_page_response(url: &str, ca_cert: &str, proxy_port: u16) -> CertResponse {
    let u = Url::parse(url).expect("checked by is_cert_page_request");
    let no_store = ("cache-control", "no-store".to_string());
    let file = match u.pathname.as_str() {
        "/ca.pem" => Some("sim-proxy-ca.pem"),
        "/ca.crt" => Some("sim-proxy-ca.crt"),
        _ => None,
    };
    if let Some(file) = file {
        return CertResponse {
            status: 200,
            headers: vec![
                no_store,
                ("content-type", "application/x-x509-ca-cert".into()),
                ("content-disposition", format!("attachment; filename=\"{file}\"")),
            ],
            body: Bytes::from(ca_cert.to_string()),
        };
    }
    let via_proxy = u.hostname == CERT_HOST;
    // Opened by address: that address is the one to type into the proxy setting.
    let proxy_host = if via_proxy { lan_addresses().into_iter().next().unwrap_or_else(|| "this Mac".into()) } else { u.hostname.clone() };
    CertResponse {
        status: 200,
        headers: vec![no_store, ("content-type", "text/html; charset=utf-8".into())],
        body: Bytes::from(page(&proxy_host, proxy_port, via_proxy)),
    }
}
