//! Negotiate large text payloads; PNG and PDF are already compressed.
use crate::cache::Bytes;
use flate2::{write::GzEncoder, Compression};
use std::{
    hash::{DefaultHasher, Hash, Hasher},
    io::Write,
};
use tiny_http::{Header, Method, Request, Response, StatusCode};

fn accepts_gzip(value: &str) -> bool {
    let mut wildcard = false;
    for item in value.split(',') {
        let mut parts = item.split(';').map(str::trim);
        let name = parts.next().unwrap_or("");
        let enabled = parts.all(|p| match p.split_once('=') {
            Some((k, v)) if k.trim().eq_ignore_ascii_case("q") => {
                v.trim().parse::<f32>().is_ok_and(|q| q > 0. && q <= 1.)
            }
            _ => true,
        });
        if name.eq_ignore_ascii_case("gzip") {
            return enabled;
        }
        if name == "*" {
            wildcard = enabled;
        }
    }
    wildcard
}

fn gzip(data: &[u8]) -> Option<Vec<u8>> {
    let mut out = GzEncoder::new(Vec::new(), Compression::fast());
    out.write_all(data).ok()?;
    out.finish().ok().filter(|z| z.len() < data.len())
}

fn matches_tag(header: &str, etag: &str) -> bool {
    let etag = etag.strip_prefix("W/").unwrap_or(etag);
    header
        .split(',')
        .map(str::trim)
        .any(|s| s == "*" || s.strip_prefix("W/").unwrap_or(s) == etag)
}

pub fn respond(req: Request, mut status: u16, bytes: Bytes, mime: &'static str) {
    let path = req.url().split('?').next().unwrap_or("");
    let mut headers = vec![Header::from_bytes("Content-Type", mime).unwrap()];
    let header = |name: &'static str| {
        req.headers()
            .iter()
            .find(|h| h.field.equiv(name))
            .map(|h| h.value.as_str())
            .unwrap_or("")
    };
    let compressible = bytes.len() >= 4096
        && !matches!(
            mime,
            "image/png" | "image/jpeg" | "application/pdf" | "font/woff2"
        );
    if compressible {
        headers.push(Header::from_bytes("Vary", "Accept-Encoding").unwrap());
    }
    if status == 200 && req.method() == &Method::Get {
        let mut hash = DefaultHasher::new();
        bytes.hash(&mut hash);
        // The same source can be served in gzip and identity representations.
        // Validate before compression, including for the larger terrain grids.
        let weak = if compressible { "W/" } else { "" };
        let tag = format!(r#"{weak}"{:016x}-{}""#, hash.finish(), bytes.len());
        if matches_tag(header("If-None-Match"), &tag) {
            status = 304;
        }
        headers.push(Header::from_bytes("ETag", tag).unwrap());
        let policy = if path.starts_with("/vendor/") || path.ends_with(".svg") {
            "private, max-age=3600"
        } else {
            "private, no-cache"
        };
        headers.push(Header::from_bytes("Cache-Control", policy).unwrap());
    }
    if status == 200 {
        let file = match path {
            "/api/export.csv" => Some("salt-lake.csv"),
            "/api/export.geojson" => Some("salt-lake.geojson"),
            _ => None,
        };
        if let Some(name) = file {
            headers.push(
                Header::from_bytes(
                    "Content-Disposition",
                    format!("attachment; filename=\"{name}\""),
                )
                .unwrap(),
            );
        }
    }
    let compressed = if status != 304 && compressible {
        accepts_gzip(header("Accept-Encoding"))
            .then(|| gzip(&bytes))
            .flatten()
    } else {
        None
    };
    if compressed.is_some() {
        headers.push(Header::from_bytes("Content-Encoding", "gzip").unwrap());
    }
    let payload = if status == 304 {
        &[][..]
    } else {
        compressed.as_deref().unwrap_or(&bytes)
    };
    let response = Response::new(
        StatusCode(status),
        headers,
        payload,
        Some(payload.len()),
        None,
    );
    let _ = req.respond(response);
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn negotiation_honors_exclusions() {
        for yes in ["br, GZIP", "gzip;q=0.5", "deflate, *;q=0.1"] {
            assert!(accepts_gzip(yes));
        }
        for no in [
            "",
            "xgzip",
            "gzip;q=0",
            "*;q=1, gzip;q=0.0",
            "gzip; q=bogus",
            "br",
        ] {
            assert!(!accepts_gzip(no));
        }
        assert!(matches_tag(r#""a", W/"b""#, r#""b""#));
        assert!(matches_tag(r#""a", "b""#, r#"W/"b""#));
        assert!(matches_tag(r#"W/"a""#, r#"W/"a""#));
        assert!(!matches_tag(r#""a", "b1""#, r#""b""#));
    }
}
