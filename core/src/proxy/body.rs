use std::io::Read;

use bytes::{Bytes, BytesMut};
use http_body_util::{combinators::BoxBody, BodyExt, Empty, Full};

use crate::headers::{self, HeaderMap};

pub type BoxError = Box<dyn std::error::Error + Send + Sync>;
pub type Body = BoxBody<Bytes, BoxError>;

/// An error with this message. A plain function, so the error type is fixed: `.into()` in async
/// code leaves a lifetime open that trips the `Send` check.
pub fn boxed(msg: impl std::fmt::Display) -> BoxError {
    Box::new(std::io::Error::other(msg.to_string()))
}

pub fn full(b: impl Into<Bytes>) -> Body {
    Full::new(b.into()).map_err(|never| match never {}).boxed()
}

pub fn empty() -> Body {
    Empty::new().map_err(|never| match never {}).boxed()
}

/// The whole body, or an error past `limit` bytes. Takes our concrete `Body`: a generic version
/// over `http_body` errors trips rustc's `Send` check in the async callers.
pub async fn collect(mut body: Body, limit: usize) -> Result<Bytes, BoxError> {
    let mut buf = BytesMut::new();
    while let Some(frame) = body.frame().await {
        if let Ok(data) = frame?.into_data() {
            if buf.len() + data.len() > limit {
                return Err(boxed(format!("the body is over {} MB", limit / (1024 * 1024))));
            }
            buf.extend_from_slice(&data);
        }
    }
    Ok(buf.freeze())
}

fn decode_one(encoding: &str, data: &[u8]) -> Option<Vec<u8>> {
    let mut out = vec![];
    match encoding {
        "gzip" | "x-gzip" => flate2::read::MultiGzDecoder::new(data).read_to_end(&mut out).ok()?,
        "deflate" => match flate2::read::ZlibDecoder::new(data).read_to_end(&mut out) {
            Ok(n) => n,
            Err(_) => {
                out.clear();
                flate2::read::DeflateDecoder::new(data).read_to_end(&mut out).ok()?
            }
        },
        "br" => brotli_decompressor::Decompressor::new(data, 4096).read_to_end(&mut out).ok()?,
        "zstd" => ruzstd::decoding::StreamingDecoder::new(data).ok()?.read_to_end(&mut out).ok()?,
        "identity" | "" => return Some(data.to_vec()),
        _ => return None,
    };
    Some(out)
}

/// The body with its `content-encoding` undone, or as it came if it can't be decoded.
pub fn decode_body(h: &HeaderMap, raw: &Bytes) -> Bytes {
    let Some(encodings) = headers::get(h, "content-encoding") else { return raw.clone() };
    let mut data = raw.to_vec();
    // Listed in the order they were applied, so undo them from the last.
    for enc in encodings.split(',').map(|e| e.trim().to_ascii_lowercase()).rev() {
        match decode_one(&enc, &data) {
            Some(d) => data = d,
            None => return raw.clone(),
        }
    }
    Bytes::from(data)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn decodes_gzip_and_leaves_unknown_encodings() {
        let mut gz = flate2::write::GzEncoder::new(vec![], flate2::Compression::default());
        gz.write_all(b"hello").unwrap();
        let raw = Bytes::from(gz.finish().unwrap());
        let h = crate::headers::from_json(&serde_json::json!({ "content-encoding": "gzip" }));
        assert_eq!(&decode_body(&h, &raw)[..], b"hello");
        let h = crate::headers::from_json(&serde_json::json!({ "content-encoding": "mystery" }));
        assert_eq!(decode_body(&h, &raw), raw);
    }
}
