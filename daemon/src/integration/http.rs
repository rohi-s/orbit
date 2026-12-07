//! A deliberately small HTTP/1.1 client and server.
//!
//! ## Why not a framework
//!
//! The two HTTP needs in this project are both tiny and both local: GET a handful of
//! fixed endpoints on an ESP8266, and serve a JSON automation API on `127.0.0.1:1799`.
//! `hyper`/`axum` would bring a large dependency tree, and §1.2a already establishes the
//! project's position — a dependency has to earn its place, and one that cannot be built
//! reproducibly or does not fit gets replaced by something that does.
//!
//! ## What this deliberately does NOT do
//!
//! Stated plainly, because the limits are the reason it is safe to hand-roll:
//!
//! * **No TLS.** The client talks to a device on the LAN that has no TLS and no auth at
//!   all; the server binds to loopback only. Adding TLS here would be theatre.
//! * **No chunked request bodies, no keep-alive, no HTTP/2.** One request, one response,
//!   connection closed. The ESP's `ESP8266WebServer` and `curl` both cope fine.
//! * **No routing DSL.** A `match` on `(method, path)` is enough for a dozen routes and is
//!   easier to audit than a macro.
//!
//! Every read is bounded and every socket has a timeout, because the ESP is a
//! single-threaded microcontroller that can and does stop answering mid-request.

use std::time::Duration;

use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};

/// Caps chosen to be absurdly generous for the payloads involved while still bounding
/// memory against a peer that never stops sending.
const MAX_HEADER_BYTES: usize = 16 * 1024;
const MAX_BODY_BYTES: usize = 256 * 1024;
const IO_TIMEOUT: Duration = Duration::from_secs(8);

/// How long a *handler* may take, once the whole request has been read.
///
/// Separate from [`IO_TIMEOUT`], which still bounds the read. The two were one number until
/// `POST /browser/commands` needed to hold a request open for twenty seconds — it is a long poll, so
/// that a per-tab pause reaches the browser in milliseconds instead of waiting out a poll interval, and
/// an eight-second cap turned every one of those into a timed-out connection.
///
/// Reading is still bounded at eight seconds, so this does **not** let a client dribble headers for a
/// minute; it only lets a handler that has been given a complete request think for longer. On a
/// loopback-only server whose clients are the phone bridge, `orbitctl` and one native-messaging helper,
/// the cost of the longer budget is a parked task.
const HANDLER_TIMEOUT: Duration = Duration::from_secs(45);

// ── client ──────────────────────────────────────────────────────────────────

#[derive(Debug)]
pub struct Response {
    pub status: u16,
    pub body: String,
}

/// GET one URL. `host` is `ip:port`, `path` includes the query string.
///
/// Returns `Err` only for transport failures. A `400` from the ESP is a perfectly good
/// answer and comes back as `Ok` with `status: 400` — the ESP validates argument ranges
/// and returns 400 for out-of-range input, and that is information the caller wants
/// rather than an error to be swallowed.
pub async fn get(host: &str, path: &str) -> anyhow::Result<Response> {
    // `Host` matters: the ESP's `guard()` checks it as a DNS-rebinding defence, so a request without one
    // is refused. This is the single most likely reason a hand-written request to this device gets
    // rejected.
    let req = format!(
        "GET {path} HTTP/1.1\r\nHost: {host}\r\nUser-Agent: orbitd\r\n\
         Accept: application/json\r\nConnection: close\r\n\r\n"
    );
    round_trip(host, req, None).await
}

/// POST a JSON body. Same contract as [`get`]: transport failures are `Err`, an HTTP error status is
/// `Ok` carrying that status.
///
/// Added for the LED strip, which unlike the ESP8266 has no GET-with-query way to be set. WLED's legacy
/// `/win&A=128` form would have needed no POST at all, but Orbit Node does not implement it — its routes
/// are `/json/state`, `/json/info`, `/json/eff`, `/json/pal` and `/api/status`, and state changes go by
/// POST to the first of those.
pub async fn post_json(host: &str, path: &str, body: &str) -> anyhow::Result<Response> {
    let req = format!(
        "POST {path} HTTP/1.1\r\nHost: {host}\r\nUser-Agent: orbitd\r\n\
         Content-Type: application/json\r\nContent-Length: {}\r\n\
         Accept: application/json\r\nConnection: close\r\n\r\n",
        body.len()
    );
    round_trip(host, req, Some(body)).await
}

/// One request, one response, connection closed — the reading half, shared by [`get`] and [`post_json`].
///
/// Factored out rather than duplicated: the header parsing below has three bounds and a
/// no-Content-Length fallback in it, and two copies of that drifting apart is a worse outcome than one
/// function with a method argument.
async fn round_trip(host: &str, head: String, body_out: Option<&str>) -> anyhow::Result<Response> {
    let fut = async {
        let mut stream = TcpStream::connect(host).await?;
        stream.write_all(head.as_bytes()).await?;
        if let Some(b) = body_out {
            stream.write_all(b.as_bytes()).await?;
        }
        stream.flush().await?;

        let mut reader = BufReader::new(stream);
        let mut status_line = String::new();
        reader.read_line(&mut status_line).await?;
        let status: u16 = status_line
            .split_whitespace()
            .nth(1)
            .and_then(|s| s.parse().ok())
            .ok_or_else(|| anyhow::anyhow!("malformed status line: {status_line:?}"))?;

        // Headers. We only care about Content-Length; everything else is discarded.
        let mut content_length: Option<usize> = None;
        let mut header_bytes = 0usize;
        loop {
            let mut line = String::new();
            let n = reader.read_line(&mut line).await?;
            header_bytes += n;
            if n == 0 || line == "\r\n" || line == "\n" {
                break;
            }
            if header_bytes > MAX_HEADER_BYTES {
                anyhow::bail!("response headers exceeded {MAX_HEADER_BYTES} bytes");
            }
            if let Some(v) = line.strip_prefix("Content-Length:").or_else(|| line.strip_prefix("content-length:")) {
                content_length = v.trim().parse().ok();
            }
        }

        // With `Connection: close` and no Content-Length, read to EOF. The ESP sends a
        // Content-Length for the JSON endpoints, but the web UI does not.
        let mut body = Vec::new();
        match content_length {
            Some(len) => {
                let len = len.min(MAX_BODY_BYTES);
                body.resize(len, 0);
                reader.read_exact(&mut body).await?;
            }
            None => {
                reader.take(MAX_BODY_BYTES as u64).read_to_end(&mut body).await?;
            }
        }
        Ok::<Response, anyhow::Error>(Response {
            status,
            body: String::from_utf8_lossy(&body).into_owned(),
        })
    };

    match tokio::time::timeout(IO_TIMEOUT, fut).await {
        Ok(r) => r,
        Err(_) => anyhow::bail!("timed out after {}s talking to {host}", IO_TIMEOUT.as_secs()),
    }
}

// ── server ──────────────────────────────────────────────────────────────────

pub struct Request {
    pub method: String,
    pub path: String,
    /// Query parameters, already split. Values are *not* percent-decoded beyond `+` →
    /// space and `%XX`, which is all this API needs.
    pub query: std::collections::HashMap<String, String>,
    pub body: String,
    /// `X-Orbit-Token`, if the client sent one.
    ///
    /// Captured because binding to loopback is **not** sufficient protection for an API
    /// that can drive mains relays. Any page in the user's browser can issue
    /// `fetch("http://127.0.0.1:1799/esp/relay?relay=1", {method:"POST"})`, and loopback
    /// does nothing to stop it. A required custom header defeats that twice over: a
    /// cross-origin request carrying one triggers a CORS preflight, which this server never
    /// approves, and even a same-origin page cannot guess the token's value.
    pub token: Option<String>,
}

pub struct Reply {
    pub status: u16,
    pub content_type: &'static str,
    pub body: String,
}

impl Reply {
    pub fn json(status: u16, body: impl Into<String>) -> Self {
        Self { status, content_type: "application/json", body: body.into() }
    }
    pub fn ok_json(body: impl Into<String>) -> Self {
        Self::json(200, body)
    }
    /// An error the caller can act on. Always JSON with a `error` key, so a client never
    /// has to parse prose to find out what went wrong (§3.2).
    pub fn err(status: u16, reason: impl std::fmt::Display) -> Self {
        Self::json(
            status,
            serde_json::json!({"error": reason.to_string()}).to_string(),
        )
    }
    pub fn text(status: u16, body: impl Into<String>) -> Self {
        Self { status, content_type: "text/plain; charset=utf-8", body: body.into() }
    }
    /// A page for a browser, rather than an answer for a program.
    ///
    /// The only content type here a human reads directly, and it is safe for one reason that is worth
    /// stating where the constructor lives: [`serve`] **refuses to bind a non-loopback address**, so a
    /// page served from here reaches nothing but this machine. That is what makes it acceptable for the
    /// page to carry the API token — see `automation::barycentre`.
    pub fn html(body: impl Into<String>) -> Self {
        Self { status: 200, content_type: "text/html; charset=utf-8", body: body.into() }
    }
}

fn percent_decode(s: &str) -> String {
    let bytes = s.replace('+', " ").into_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            let hex = std::str::from_utf8(&bytes[i + 1..i + 3]).unwrap_or("");
            match u8::from_str_radix(hex, 16) {
                Ok(b) => {
                    out.push(b);
                    i += 3;
                    continue;
                }
                Err(_) => {}
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

pub type Handler = std::sync::Arc<
    dyn Fn(Request) -> std::pin::Pin<Box<dyn std::future::Future<Output = Reply> + Send>>
        + Send
        + Sync,
>;

/// Serve on `addr` until the task is dropped.
///
/// **Binds where the caller says, and the caller must say loopback.** The automation API
/// has no authentication — it is protected by not being reachable — so the one thing this
/// function does enforce is a warning if it is ever handed a non-loopback address, because
/// that would silently expose relay control to the whole LAN.
pub async fn serve(addr: std::net::SocketAddr, handler: Handler) -> anyhow::Result<()> {
    if !addr.ip().is_loopback() {
        tracing::error!(
            %addr,
            "automation API asked to bind a non-loopback address. It has NO authentication; \
             anything on the network could then drive relays. Refusing."
        );
        anyhow::bail!("refusing to bind the unauthenticated automation API to {addr}");
    }
    let listener = TcpListener::bind(addr).await?;
    tracing::info!(%addr, "automation API listening");
    loop {
        let (stream, peer) = match listener.accept().await {
            Ok(x) => x,
            Err(e) => {
                tracing::warn!("accept failed: {e}");
                continue;
            }
        };
        let handler = handler.clone();
        tokio::spawn(async move {
            if let Err(e) = handle_conn(stream, handler).await {
                tracing::debug!(%peer, "http connection ended: {e}");
            }
        });
    }
}

async fn handle_conn(stream: TcpStream, handler: Handler) -> anyhow::Result<()> {
    let (read_half, mut write_half) = stream.into_split();
    // Reading the request is bounded at `IO_TIMEOUT`; running the handler and writing the reply gets
    // `HANDLER_TIMEOUT`. Two budgets rather than one, so a long-poll route can hold a *complete*
    // request open without also giving a stalled client a minute to send its headers.
    let read = async {
        let mut reader = BufReader::new(read_half);

        let mut line = String::new();
        reader.read_line(&mut line).await?;
        let mut parts = line.split_whitespace();
        let method = parts.next().unwrap_or("").to_string();
        let target = parts.next().unwrap_or("/").to_string();

        let mut content_length = 0usize;
        let mut header_bytes = 0usize;
        let mut token: Option<String> = None;
        loop {
            let mut h = String::new();
            let n = reader.read_line(&mut h).await?;
            header_bytes += n;
            if n == 0 || h == "\r\n" || h == "\n" {
                break;
            }
            if header_bytes > MAX_HEADER_BYTES {
                anyhow::bail!("request headers too large");
            }
            let lower = h.to_ascii_lowercase();
            if let Some(v) = lower.strip_prefix("content-length:") {
                content_length = v.trim().parse().unwrap_or(0);
            }
            if lower.starts_with("x-orbit-token:") {
                // Split on the original line, not the lowercased copy — the token is
                // case-sensitive hex and lowercasing it would break every comparison.
                token = h.split_once(':').map(|(_, v)| v.trim().to_string());
            }
        }

        let mut body = vec![0u8; content_length.min(MAX_BODY_BYTES)];
        if !body.is_empty() {
            reader.read_exact(&mut body).await?;
        }

        let (path, qs) = match target.split_once('?') {
            Some((p, q)) => (p.to_string(), q.to_string()),
            None => (target.clone(), String::new()),
        };
        let query = qs
            .split('&')
            .filter(|s| !s.is_empty())
            .map(|kv| match kv.split_once('=') {
                Some((k, v)) => (percent_decode(k), percent_decode(v)),
                None => (percent_decode(kv), String::new()),
            })
            .collect();

        Ok::<Request, anyhow::Error>(Request {
            method,
            path,
            query,
            body: String::from_utf8_lossy(&body).into_owned(),
            token,
        })
    };
    let request = match tokio::time::timeout(IO_TIMEOUT, read).await {
        Ok(r) => r?,
        Err(_) => anyhow::bail!("request read timed out"),
    };

    let serve = async {
        let reply = handler(request).await;

        let reason = match reply.status {
            200 => "OK",
            201 => "Created",
            400 => "Bad Request",
            404 => "Not Found",
            405 => "Method Not Allowed",
            409 => "Conflict",
            500 => "Internal Server Error",
            503 => "Service Unavailable",
            _ => "Status",
        };
        // Note the absence of any Access-Control-* header. That is the point: with no CORS
        // approval a browser cannot read a response cross-origin, and a preflighted request
        // (which is what a custom token header forces) is never approved at all.
        let head = format!(
            "HTTP/1.1 {} {}\r\nContent-Type: {}\r\nContent-Length: {}\r\n\
             Cache-Control: no-store\r\nConnection: close\r\n\r\n",
            reply.status,
            reason,
            reply.content_type,
            reply.body.as_bytes().len()
        );
        write_half.write_all(head.as_bytes()).await?;
        write_half.write_all(reply.body.as_bytes()).await?;
        write_half.flush().await?;
        Ok::<(), anyhow::Error>(())
    };
    match tokio::time::timeout(HANDLER_TIMEOUT, serve).await {
        Ok(r) => r,
        Err(_) => anyhow::bail!("handler timed out"),
    }
}
