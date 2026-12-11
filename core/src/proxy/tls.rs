//! CONNECT tunnels: HTTPS is decrypted with a certificate from the sim-proxy CA, or passed
//! through untouched, by host. Anything that isn't TLS is served as plain HTTP.
use std::{
    io,
    pin::Pin,
    sync::Arc,
    task::{Context, Poll},
    time::Duration,
};

use bytes::{Buf, Bytes, BytesMut};
use http::{Request, Response, StatusCode};
use hyper::{body::Incoming, upgrade::Upgraded};
use hyper_util::rt::TokioIo;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, ReadBuf};

use super::{
    body::{empty, Body},
    handler::{serve, Ctx},
    Client, Proxy,
};
use crate::{
    flows::{Flow, FlowState, StoredMessage},
    hosts::HostOutcome,
    now_ms,
    url::split_host_port,
};

const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(30);

/// Answer the CONNECT, then handle the tunnel once the client starts using it.
pub(super) fn connect(proxy: Arc<Proxy>, client: Client, req: Request<Incoming>) -> Response<Body> {
    let Some((host, port)) = req.uri().authority().and_then(|a| split_host_port(a.as_str())) else {
        let mut res = Response::new(empty());
        *res.status_mut() = StatusCode::BAD_REQUEST;
        return res;
    };
    let port = port.unwrap_or(443);
    if port == proxy.port() && crate::certpage::own_names().contains(&host.to_ascii_lowercase()) {
        // A tunnel to ourselves would only lead back here.
        proxy.log_loop(&host);
        let mut res = Response::new(empty());
        *res.status_mut() = StatusCode::LOOP_DETECTED;
        return res;
    }
    tokio::spawn(async move {
        if let Ok(upgraded) = hyper::upgrade::on(req).await {
            tunnel(proxy, client, host, port, TokioIo::new(upgraded)).await;
        }
    });
    Response::new(empty())
}

async fn tunnel(proxy: Arc<Proxy>, client: Client, host: String, port: u16, mut stream: TokioIo<Upgraded>) {
    let mut buf = BytesMut::with_capacity(4096);
    if !matches!(stream.read_buf(&mut buf).await, Ok(n) if n > 0) {
        return;
    }
    if buf[0] != 0x16 {
        // Not TLS: plain HTTP through the tunnel (e.g. ws:// on port 80).
        let ctx = Ctx { client, scheme: "http", target: Some(authority(&host, port)) };
        serve(proxy, Prefixed::new(buf.freeze(), stream), ctx, false).await;
        return;
    }
    // Read the whole ClientHello record, to learn the server name before deciding.
    let read_hello = async {
        while buf.len() < 5 || buf.len() < 5 + u16::from_be_bytes([buf[3], buf[4]]) as usize {
            if buf.len() > 20_000 || !matches!(stream.read_buf(&mut buf).await, Ok(n) if n > 0) {
                return false;
            }
        }
        true
    };
    if !matches!(tokio::time::timeout(HANDSHAKE_TIMEOUT, read_hello).await, Ok(true)) {
        return;
    }
    let name = server_name(&buf).unwrap_or_else(|| host.clone());
    if !proxy.decide(&client, &name).await {
        proxy.hosts.see(&name, HostOutcome::Tunnelled);
        pass_through(&host, port, buf.freeze(), stream).await;
        return;
    }
    let config = match proxy.ca.server_config(&name) {
        Ok(c) => c,
        Err(e) => return tls_error(&proxy, &client, &name, format!("Could not make a certificate for {name}: {e}")).await,
    };
    let accept = tokio_rustls::TlsAcceptor::from(config).accept(Prefixed::new(buf.freeze(), stream));
    match tokio::time::timeout(HANDSHAKE_TIMEOUT, accept).await {
        Err(_) => tls_error(&proxy, &client, &name, message("handshake-timeout")).await,
        Ok(Err(e)) => tls_error(&proxy, &client, &name, message(classify(&e))).await,
        Ok(Ok(tls)) => {
            let h2 = tls.get_ref().1.alpn_protocol() == Some(b"h2");
            let ctx = Ctx { client, scheme: "https", target: Some(authority(&name, port)) };
            serve(proxy, tls, ctx, h2).await;
        }
    }
}

fn authority(host: &str, port: u16) -> String {
    if host.contains(':') {
        format!("[{host}]:{port}")
    } else {
        format!("{host}:{port}")
    }
}

/// Connect to the real server and copy bytes both ways, starting with what was already read.
async fn pass_through(host: &str, port: u16, already_read: Bytes, mut client: TokioIo<Upgraded>) {
    let connect = tokio::net::TcpStream::connect((host, port));
    let Ok(Ok(mut server)) = tokio::time::timeout(Duration::from_secs(30), connect).await else { return };
    let _ = server.set_nodelay(true);
    if server.write_all(&already_read).await.is_err() {
        return;
    }
    let _ = tokio::io::copy_bidirectional(&mut client, &mut server).await;
}

/// Why a client hung up during the TLS handshake, in mockttp's words.
fn classify(e: &io::Error) -> &'static str {
    if let Some(tls) = e.get_ref().and_then(|i| i.downcast_ref::<rustls::Error>()) {
        use rustls::AlertDescription as A;
        return match tls {
            rustls::Error::AlertReceived(
                A::BadCertificate | A::UnknownCA | A::CertificateUnknown | A::UnsupportedCertificate | A::CertificateExpired | A::CertificateRevoked | A::AccessDenied,
            ) => "cert-rejected",
            rustls::Error::AlertReceived(A::HandshakeFailure | A::ProtocolVersion | A::InsufficientSecurity) | rustls::Error::PeerIncompatible(_) => {
                "no-shared-cipher"
            }
            _ => "unknown",
        };
    }
    match e.kind() {
        io::ErrorKind::ConnectionReset => "reset",
        io::ErrorKind::UnexpectedEof | io::ErrorKind::BrokenPipe => "closed",
        io::ErrorKind::TimedOut => "handshake-timeout",
        _ => "unknown",
    }
}

fn message(cause: &str) -> String {
    match cause {
        "cert-rejected" => "The client rejected the sim-proxy certificate: install the CA on this device, or the app pins its certificates".into(),
        // Apple's TLS stack drops the connection instead of saying why, so say the likely reason.
        "reset" | "closed" => format!(
            "TLS handshake failed ({cause}). The device most likely doesn't trust the sim-proxy CA (on iPhone, also turn on full trust in Certificate Trust Settings), or the app pins its certificates"
        ),
        other => format!("TLS handshake failed ({other})"),
    }
}

async fn tls_error(proxy: &Proxy, client: &Client, host: &str, error: String) {
    proxy.hosts.see(host, HostOutcome::TlsError);
    let app = client.app(proxy).await;
    let now = now_ms();
    proxy.flows.add(Flow {
        id: uuid::Uuid::new_v4().to_string(),
        started_at: now,
        ended_at: None,
        method: "TLS".into(),
        url: host.into(),
        http_version: None,
        client_ip: Some(client.ip.clone()),
        app,
        state: FlowState::TlsError,
        error: Some(error),
        request: StoredMessage::default(),
        request_sent: None,
        response_original: None,
        response: None,
        tags: vec![],
    });
}

/// The server name (SNI) in a TLS ClientHello record, if it has one.
pub fn server_name(record: &[u8]) -> Option<String> {
    struct Cursor<'a>(&'a [u8]);
    impl<'a> Cursor<'a> {
        fn take(&mut self, n: usize) -> Option<&'a [u8]> {
            if self.0.len() < n {
                return None;
            }
            let (head, rest) = self.0.split_at(n);
            self.0 = rest;
            Some(head)
        }
        fn u8(&mut self) -> Option<usize> {
            self.take(1).map(|b| b[0] as usize)
        }
        fn u16(&mut self) -> Option<usize> {
            self.take(2).map(|b| u16::from_be_bytes([b[0], b[1]]) as usize)
        }
    }
    let mut c = Cursor(record);
    if c.u8()? != 0x16 {
        return None;
    }
    c.take(2)?; // record version
    let len = c.u16()?;
    let mut hs = Cursor(c.take(len.min(c.0.len()))?);
    if hs.u8()? != 0x01 {
        return None; // not a ClientHello
    }
    hs.take(3)?; // handshake length
    hs.take(2 + 32)?; // version, random
    let n = hs.u8()?;
    hs.take(n)?; // session id
    let n = hs.u16()?;
    hs.take(n)?; // cipher suites
    let n = hs.u8()?;
    hs.take(n)?; // compression methods
    let n = hs.u16()?;
    let mut ext = Cursor(hs.take(n)?);
    while !ext.0.is_empty() {
        let kind = ext.u16()?;
        let n = ext.u16()?;
        let data = ext.take(n)?;
        if kind == 0 {
            let mut list = Cursor(data);
            list.u16()?;
            while !list.0.is_empty() {
                let name_type = list.u8()?;
                let n = list.u16()?;
                let name = list.take(n)?;
                if name_type == 0 {
                    return std::str::from_utf8(name).ok().map(|s| s.to_ascii_lowercase());
                }
            }
        }
    }
    None
}

/// A stream that first gives back bytes already read from it.
pub(super) struct Prefixed<S> {
    prefix: Bytes,
    inner: S,
}

impl<S> Prefixed<S> {
    pub fn new(prefix: Bytes, inner: S) -> Self {
        Self { prefix, inner }
    }
}

impl<S: AsyncRead + Unpin> AsyncRead for Prefixed<S> {
    fn poll_read(mut self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &mut ReadBuf<'_>) -> Poll<io::Result<()>> {
        if !self.prefix.is_empty() {
            let n = self.prefix.len().min(buf.remaining());
            buf.put_slice(&self.prefix[..n]);
            self.prefix.advance(n);
            return Poll::Ready(Ok(()));
        }
        Pin::new(&mut self.inner).poll_read(cx, buf)
    }
}

impl<S: AsyncWrite + Unpin> AsyncWrite for Prefixed<S> {
    fn poll_write(mut self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &[u8]) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.inner).poll_write(cx, buf)
    }
    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_flush(cx)
    }
    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_shutdown(cx)
    }
    fn poll_write_vectored(mut self: Pin<&mut Self>, cx: &mut Context<'_>, bufs: &[io::IoSlice<'_>]) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.inner).poll_write_vectored(cx, bufs)
    }
    fn is_write_vectored(&self) -> bool {
        self.inner.is_write_vectored()
    }
}
