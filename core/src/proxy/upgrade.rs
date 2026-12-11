//! WebSocket and other `Upgrade` requests: passed to the server and joined byte for byte, not
//! recorded.
use std::{sync::Arc, time::Duration};

use http::{header, HeaderValue, Request, Response, StatusCode, Version};
use http_body_util::BodyExt;
use hyper::body::Incoming;
use hyper_util::rt::TokioIo;
use rustls::pki_types::ServerName;
use tokio::io::{AsyncRead, AsyncWrite};

use super::{body::boxed, body::Body, body::BoxError, Proxy, REPLAY_HEADER};
use crate::url::Url;

trait Io: AsyncRead + AsyncWrite + Unpin + Send {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send> Io for T {}

pub(super) async fn pass_through(proxy: &Arc<Proxy>, url: &str, mut req: Request<Incoming>) -> Result<Response<Body>, BoxError> {
    let u = Url::parse(url).ok_or_else(|| boxed("bad URL"))?;
    let client_upgrade = hyper::upgrade::on(&mut req);
    let connect = tokio::net::TcpStream::connect((u.hostname.as_str(), u.effective_port()));
    let tcp = tokio::time::timeout(Duration::from_secs(30), connect).await.map_err(|_| boxed("connecting timed out"))?.map_err(boxed)?;
    let io: Box<dyn Io> = if u.scheme == "https" || u.scheme == "wss" {
        let name = ServerName::try_from(u.hostname.clone()).map_err(boxed)?;
        Box::new(tokio_rustls::TlsConnector::from(proxy.upstream_tls.clone()).connect(name, tcp).await.map_err(boxed)?)
    } else {
        Box::new(tcp)
    };
    let (mut sender, conn) = hyper::client::conn::http1::handshake(TokioIo::new(io)).await.map_err(boxed)?;
    tokio::spawn(conn.with_upgrades());

    let (mut parts, body) = req.into_parts();
    parts.uri = u.path_and_query().parse().map_err(boxed)?;
    parts.version = Version::HTTP_11;
    parts.headers.remove(REPLAY_HEADER);
    parts.headers.remove("proxy-connection");
    proxy.add_via(&mut parts.headers);
    if !parts.headers.contains_key(header::HOST) {
        parts.headers.insert(header::HOST, HeaderValue::from_str(&u.host()).map_err(boxed)?);
    }
    let mut res = sender.send_request(Request::from_parts(parts, body)).await.map_err(boxed)?;
    if res.status() == StatusCode::SWITCHING_PROTOCOLS {
        let server_upgrade = hyper::upgrade::on(&mut res);
        tokio::spawn(async move {
            if let (Ok(client), Ok(server)) = tokio::join!(client_upgrade, server_upgrade) {
                let _ = tokio::io::copy_bidirectional(&mut TokioIo::new(client), &mut TokioIo::new(server)).await;
            }
        });
    }
    Ok(res.map(|b| b.map_err(BoxError::from).boxed()))
}
