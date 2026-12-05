//! A tiny read-only HTTP server for the shared UI assets.
//!
//! WebKitGTK cannot load `src/pet.html` from `file://` without tripping over its
//! own Content-Security-Policy (`'self'` never matches an opaque `file:` origin),
//! and media playback from a custom URI scheme is fragile. Serving the exact
//! same files from `http://127.0.0.1:<random port>/` keeps `pet.html`,
//! `pet.css` and `pet.mjs` unmodified: the page and everything it loads share
//! one origin, so `script-src 'self'`, `media-src 'self'` and relative module
//! URLs all behave exactly like they do inside Electron.
//!
//! The listener is bound to loopback only, picks a random port, serves nothing
//! outside the app payload directory, and stops with the process.

use std::io::{BufRead, BufReader, Write};
use std::net::{Ipv4Addr, TcpListener, TcpStream};
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

pub struct Server {
    pub origin: String,
}

/// Map a URL path onto a file inside `root`, refusing anything that escapes it.
pub fn resolve_path(root: &Path, url_path: &str) -> Option<PathBuf> {
    let decoded = percent_decode(url_path)?;
    let relative = decoded.trim_start_matches('/');
    if relative.is_empty() {
        return Some(root.join("src/pet.html"));
    }
    let candidate = Path::new(relative);
    if candidate.components().any(|component| {
        matches!(component, Component::ParentDir | Component::RootDir | Component::Prefix(_))
    }) {
        return None;
    }
    Some(root.join(candidate))
}

fn percent_decode(text: &str) -> Option<String> {
    let bytes = text.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        match bytes[index] {
            b'%' => {
                let hex = text.get(index + 1..index + 3)?;
                out.push(u8::from_str_radix(hex, 16).ok()?);
                index += 3;
            }
            byte => {
                out.push(byte);
                index += 1;
            }
        }
    }
    String::from_utf8(out).ok()
}

pub fn mime_type(path: &Path) -> &'static str {
    match path.extension().and_then(|extension| extension.to_str()).unwrap_or("") {
        "html" => "text/html; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "js" | "mjs" => "text/javascript; charset=utf-8",
        "json" => "application/json; charset=utf-8",
        "webm" => "video/webm",
        "png" => "image/png",
        "svg" => "image/svg+xml",
        "ico" => "image/x-icon",
        "webp" => "image/webp",
        _ => "application/octet-stream",
    }
}

/// Parse a `Range: bytes=start-end` header into an inclusive byte range.
pub fn parse_range(header: &str, length: usize) -> Option<(usize, usize)> {
    let spec = header.trim().strip_prefix("bytes=")?;
    let (start, end) = spec.split_once('-')?;
    if start.is_empty() {
        // Suffix range: the last N bytes.
        let suffix: usize = end.parse().ok()?;
        if suffix == 0 || length == 0 {
            return None;
        }
        let start = length.saturating_sub(suffix);
        return Some((start, length - 1));
    }
    let start: usize = start.parse().ok()?;
    if start >= length {
        return None;
    }
    let end: usize = if end.is_empty() { length - 1 } else { end.parse().ok()? };
    Some((start, end.min(length - 1)))
}

pub fn start(root: PathBuf) -> Option<Server> {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).ok()?;
    let port = listener.local_addr().ok()?.port();
    let root = Arc::new(root);
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(stream) = stream else { continue };
            let root = root.clone();
            std::thread::spawn(move || {
                let _ = handle(stream, &root);
            });
        }
    });
    Some(Server { origin: format!("http://127.0.0.1:{port}") })
}

fn handle(mut stream: TcpStream, root: &Path) -> std::io::Result<()> {
    let mut reader = BufReader::new(stream.try_clone()?);
    let mut request_line = String::new();
    reader.read_line(&mut request_line)?;
    let mut parts = request_line.split_whitespace();
    let method = parts.next().unwrap_or("").to_string();
    let target = parts.next().unwrap_or("/").to_string();

    let mut range: Option<String> = None;
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line)? == 0 {
            break;
        }
        if line == "\r\n" || line.trim().is_empty() {
            break;
        }
        if let Some((name, value)) = line.split_once(':') {
            if name.eq_ignore_ascii_case("range") {
                range = Some(value.trim().to_string());
            }
        }
    }

    if method != "GET" && method != "HEAD" {
        return respond(&mut stream, 405, "Method Not Allowed", "text/plain", b"", None);
    }
    let url_path = target.split(['?', '#']).next().unwrap_or("/");
    let Some(path) = resolve_path(root, url_path) else {
        return respond(&mut stream, 403, "Forbidden", "text/plain", b"forbidden", None);
    };
    let Ok(body) = std::fs::read(&path) else {
        return respond(&mut stream, 404, "Not Found", "text/plain", b"not found", None);
    };

    if let Some(header) = range {
        if let Some((start, end)) = parse_range(&header, body.len()) {
            let slice = &body[start..=end];
            let total = body.len();
            let head = format!(
                "HTTP/1.1 206 Partial Content\r\nContent-Type: {}\r\nContent-Length: {}\r\n\
                 Content-Range: bytes {}-{}/{}\r\nAccept-Ranges: bytes\r\nConnection: close\r\n\r\n",
                mime_type(&path),
                slice.len(),
                start,
                end,
                total
            );
            stream.write_all(head.as_bytes())?;
            if method == "GET" {
                stream.write_all(slice)?;
            }
            return stream.flush();
        }
    }

    let head = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: {}\r\nContent-Length: {}\r\nAccept-Ranges: bytes\r\n\
         Cache-Control: no-store\r\nConnection: close\r\n\r\n",
        mime_type(&path),
        body.len()
    );
    stream.write_all(head.as_bytes())?;
    if method == "GET" {
        stream.write_all(&body)?;
    }
    stream.flush()
}

fn respond(
    stream: &mut TcpStream,
    status: u16,
    reason: &str,
    content_type: &str,
    body: &[u8],
    _extra: Option<()>,
) -> std::io::Result<()> {
    let head = format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\n\
         Connection: close\r\n\r\n",
        body.len()
    );
    stream.write_all(head.as_bytes())?;
    stream.write_all(body)?;
    stream.flush()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mime_types_cover_the_shared_ui() {
        assert_eq!(mime_type(Path::new("a/pet.html")), "text/html; charset=utf-8");
        assert_eq!(mime_type(Path::new("a/pet.mjs")), "text/javascript; charset=utf-8");
        assert_eq!(mime_type(Path::new("a/pet.webm")), "video/webm");
        assert_eq!(mime_type(Path::new("a/logo.svg")), "image/svg+xml");
        assert_eq!(mime_type(Path::new("a/unknown.bin")), "application/octet-stream");
    }

    #[test]
    fn percent_decoding_handles_chinese_animation_names() {
        let root = Path::new("/repo");
        let resolved = resolve_path(root, "/assets/webm/%E6%94%BE%E7%83%9F%E8%8A%B1.webm").unwrap();
        assert_eq!(resolved, PathBuf::from("/repo/assets/webm/放烟花.webm"));
    }

    #[test]
    fn traversal_and_malformed_requests_are_refused() {
        let root = Path::new("/repo");
        assert!(resolve_path(root, "/../etc/passwd").is_none());
        assert!(resolve_path(root, "/assets/../../etc/passwd").is_none());
        assert!(resolve_path(root, "/%2e%2e/etc/passwd").is_none());
        assert!(resolve_path(root, "/%zz").is_none());
        assert_eq!(resolve_path(root, "/").unwrap(), PathBuf::from("/repo/src/pet.html"));
    }

    #[test]
    fn ranges_are_parsed_like_gstreamer_expects() {
        assert_eq!(parse_range("bytes=0-99", 1000), Some((0, 99)));
        assert_eq!(parse_range("bytes=900-", 1000), Some((900, 999)));
        assert_eq!(parse_range("bytes=-100", 1000), Some((900, 999)));
        assert_eq!(parse_range("bytes=990-2000", 1000), Some((990, 999)));
        assert_eq!(parse_range("bytes=1000-", 1000), None);
        assert_eq!(parse_range("items=0-1", 1000), None);
        assert_eq!(parse_range("bytes=abc-def", 1000), None);
    }

    #[test]
    fn server_answers_real_requests() {
        let directory = std::env::temp_dir().join(format!("dafeiyu-serve-{}", std::process::id()));
        std::fs::create_dir_all(directory.join("src")).unwrap();
        std::fs::write(directory.join("src/pet.html"), b"<h1>hi</h1>").unwrap();
        let server = start(directory.clone()).unwrap();
        assert!(server.origin.starts_with("http://127.0.0.1:"));

        let address = server.origin.trim_start_matches("http://").to_string();
        let mut stream = std::net::TcpStream::connect(&address).unwrap();
        stream.write_all(b"GET /src/pet.html HTTP/1.1\r\nHost: x\r\n\r\n").unwrap();
        let mut response = String::new();
        std::io::Read::read_to_string(&mut stream, &mut response).unwrap();
        assert!(response.starts_with("HTTP/1.1 200 OK"), "{response}");
        assert!(response.contains("text/html"));
        assert!(response.ends_with("<h1>hi</h1>"));

        let mut stream = std::net::TcpStream::connect(&address).unwrap();
        stream.write_all(b"GET /src/missing.html HTTP/1.1\r\nHost: x\r\n\r\n").unwrap();
        let mut response = String::new();
        std::io::Read::read_to_string(&mut stream, &mut response).unwrap();
        assert!(response.starts_with("HTTP/1.1 404"), "{response}");

        std::fs::remove_dir_all(&directory).ok();
    }
}
