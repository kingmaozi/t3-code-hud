//! Pure-Rust loopback HTTP/1.1 Keep-Alive embedding client and [`EmbedProvider`] trait.
//!
//! Eliminates `spawnSync("curl", ...)` credential/ARG_MAX vulnerabilities while
//! remaining 100% compatible with local `embed-server.py` (`127.0.0.1:8001/v1/embeddings`)
//! and `oMLX` (`127.0.0.1:8000/v1/embeddings`).

use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, TcpStream, ToSocketAddrs};
use std::sync::Mutex;
use std::time::{Duration, Instant};
use t3_core::{T3Error, T3Result};

/// Default local embedding service URL (`embed-server.py`).
pub const DEFAULT_EMBED_URL: &str = "http://127.0.0.1:8001/v1/embeddings";
/// Default HTTP connect timeout (`1.5s`, giving loopback cold-start headroom).
pub const DEFAULT_CONNECT_TIMEOUT: Duration = Duration::from_millis(1_500);
/// Default HTTP single read/write IO timeout (clamped by remaining total deadline).
pub const DEFAULT_IO_TIMEOUT: Duration = Duration::from_secs(10);
/// Default single-request end-to-end total timeout (`10s`, aligned with Node.js 10,000ms).
pub const DEFAULT_TOTAL_TIMEOUT: Duration = Duration::from_secs(10);
/// Default elastic upper bound for multi-text batch embedding requests (`30s`).
pub const DEFAULT_MAX_BATCH_TOTAL_TIMEOUT: Duration = Duration::from_secs(30);
/// Incremental per-extra-text budget added to multi-text batches up to [`DEFAULT_MAX_BATCH_TOTAL_TIMEOUT`].
const BATCH_EXTRA_ITEM_TIMEOUT: Duration = Duration::from_secs(1);
/// Default maximum HTTP response body size (16 MiB).
pub const DEFAULT_MAX_RESPONSE_BYTES: usize = 16 * 1024 * 1024;
/// Maximum HTTP header block size (64 KiB).
const MAX_HEADER_BYTES: usize = 64 * 1024;
/// Maximum chunked trailer block size (8 KiB).
const MAX_TRAILER_BYTES: usize = 8 * 1024;
/// Maximum number of HTTP response headers accepted.
const MAX_HEADERS: usize = 128;

/// Health metadata reported by a local embedding provider.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EmbedHealth {
    /// Active embedding model identifier (e.g., `mlx-community/embeddinggemma-2-8bit`).
    pub model_id: Option<String>,
    /// Native output vector dimension, if reported.
    pub dim: Option<usize>,
}

/// Result of embedding a batch of texts.
#[derive(Debug, Clone, PartialEq)]
pub struct EmbedBatch {
    /// Embedding vectors aligned 1:1 with the input `texts` slice.
    pub vectors: Vec<Vec<f32>>,
    /// Model identifier echoed by the embedding service, if present.
    pub model_id: Option<String>,
}

/// Abstract embedding provider trait enabling 100% in-memory mocking in unit tests.
pub trait EmbedProvider: Send + Sync {
    /// Embeds a batch of texts with optional `input_type` (`"query"` or `"document"`).
    fn embed(&self, texts: &[String], input_type: Option<&str>) -> T3Result<EmbedBatch>;

    /// Probes active embedding model health, returning `None` when unavailable.
    fn health(&self) -> Option<EmbedHealth>;

    /// Returns raw health metadata JSON from the already-running embedding service.
    fn probe_health_raw(&self) -> T3Result<Value> {
        let Some(h) = self.health() else {
            return Err(T3Error::Other("service_unavailable".to_owned()));
        };
        Ok(serde_json::json!({
            "ok": true,
            "modelId": h.model_id,
            "dim": h.dim,
        }))
    }

    /// Requests the already-running embedding service to trim its memory cache (`POST /trim`).
    fn trim_cache(&self) -> T3Result<Value> {
        Err(T3Error::Other("embedding service unavailable".to_owned()))
    }

    /// Requests an in-process model switch on the already-running embedding service
    /// (`POST /admin/switch-model`). Never spawns or restarts processes.
    fn hot_switch_model(&self, _model_id: &str, _use_mirror: bool) -> T3Result<Value> {
        Err(T3Error::Other("embedding service unavailable".to_owned()))
    }
}

/// Offline / disabled embedding provider that gracefully degrades to lexical search.
#[derive(Debug, Default, Clone, Copy)]
pub struct NoopEmbedProvider;

impl EmbedProvider for NoopEmbedProvider {
    fn embed(&self, _texts: &[String], _input_type: Option<&str>) -> T3Result<EmbedBatch> {
        Err(T3Error::Other("embedding provider unavailable".to_owned()))
    }

    fn health(&self) -> Option<EmbedHealth> {
        None
    }
}

/// Parsed and strictly validated loopback HTTP endpoint.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoopbackEndpoint {
    /// Host header value (`127.0.0.1`, `localhost`, or `[::1]`).
    pub host_header: String,
    /// Socket address to connect to (always loopback).
    pub socket_addr: SocketAddr,
    /// Request path for `/v1/embeddings` (or custom path).
    pub embed_path: String,
    /// Derived health probe path (`/health`).
    pub health_path: String,
    /// Derived OpenAI-compatible models list path (`/v1/models`) for oMLX fallback.
    pub models_path: String,
}

/// Parses and validates that `raw_url` is a plain `http://` loopback URL pointing
/// strictly to `127.0.0.1`, `localhost`, or `::1` with no credentials or control chars.
pub fn parse_loopback_url(raw_url: &str) -> T3Result<LoopbackEndpoint> {
    let trimmed = raw_url.trim();
    if trimmed.is_empty()
        || trimmed
            .bytes()
            .any(|b| b <= 0x20 || b == 0x7f || b == b'\r' || b == b'\n')
    {
        return Err(T3Error::Protocol(
            "embedding URL must not be empty or contain whitespace/control chars".to_owned(),
        ));
    }

    let Some(rest) = trimmed.strip_prefix("http://") else {
        return Err(T3Error::Protocol(
            "embedding URL must use plain http:// on loopback".to_owned(),
        ));
    };

    let (authority, path_part) = match rest.find('/') {
        Some(idx) => (&rest[..idx], &rest[idx..]),
        None => (rest, "/v1/embeddings"),
    };

    if authority.is_empty()
        || authority.contains('@')
        || authority.contains('?')
        || authority.contains('#')
    {
        return Err(T3Error::Protocol(
            "embedding URL authority is invalid or contains credentials".to_owned(),
        ));
    }
    if path_part.contains('#') {
        return Err(T3Error::Protocol(
            "embedding URL path must not contain fragment".to_owned(),
        ));
    }

    let (host_raw, port) = if let Some(after_bracket) = authority.strip_prefix('[') {
        let Some(end_bracket) = after_bracket.find(']') else {
            return Err(T3Error::Protocol(
                "unclosed IPv6 bracket in embedding URL".to_owned(),
            ));
        };
        let ipv6_host = &after_bracket[..end_bracket];
        let port_tail = &after_bracket[end_bracket + 1..];
        let port = parse_optional_port(port_tail)?;
        (ipv6_host, port)
    } else if let Some((h, p)) = authority.rsplit_once(':') {
        let port = parse_port(p)?;
        (h, port)
    } else {
        (authority, 80)
    };

    if port == 0 {
        return Err(T3Error::Protocol(
            "embedding URL port must be non-zero".to_owned(),
        ));
    }

    let host_lower = host_raw.to_ascii_lowercase();
    let (socket_addr, host_header) = match host_lower.as_str() {
        "127.0.0.1" => (
            SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), port),
            format!("127.0.0.1:{port}"),
        ),
        "::1" => (
            SocketAddr::new(IpAddr::V6(Ipv6Addr::LOCALHOST), port),
            format!("[::1]:{port}"),
        ),
        "localhost" => {
            let addr = resolve_localhost_loopback(port)?;
            (addr, format!("localhost:{port}"))
        }
        other => {
            return Err(T3Error::Protocol(format!(
                "non-loopback embedding host rejected: {other}"
            )));
        }
    };

    let embed_path = if path_part.is_empty() {
        "/v1/embeddings".to_owned()
    } else {
        path_part.to_owned()
    };

    let health_path = derive_sibling_path(&embed_path, "/health");
    let models_path = derive_sibling_path(&embed_path, "/v1/models");

    Ok(LoopbackEndpoint {
        host_header,
        socket_addr,
        embed_path,
        health_path,
        models_path,
    })
}

fn parse_optional_port(tail: &str) -> T3Result<u16> {
    if tail.is_empty() {
        return Ok(80);
    }
    let Some(p) = tail.strip_prefix(':') else {
        return Err(T3Error::Protocol(
            "invalid trailing characters after IPv6 host".to_owned(),
        ));
    };
    parse_port(p)
}

fn parse_port(raw: &str) -> T3Result<u16> {
    if raw.is_empty() || !raw.bytes().all(|b| b.is_ascii_digit()) {
        return Err(T3Error::Protocol(format!("invalid port in URL: {raw}")));
    }
    raw.parse::<u16>()
        .map_err(|_| T3Error::Protocol(format!("port out of range: {raw}")))
}

fn resolve_localhost_loopback(port: u16) -> T3Result<SocketAddr> {
    if let Ok(addrs) = ("localhost", port).to_socket_addrs() {
        let mut ipv6_fallback = None;
        for addr in addrs {
            if addr.ip().is_loopback() {
                if addr.is_ipv4() {
                    return Ok(addr);
                }
                if ipv6_fallback.is_none() {
                    ipv6_fallback = Some(addr);
                }
            }
        }
        if let Some(v6) = ipv6_fallback {
            return Ok(v6);
        }
    }
    Ok(SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), port))
}

fn derive_sibling_path(embed_path: &str, replacement: &str) -> String {
    let trimmed = embed_path.trim_end_matches('/');
    if let Some(prefix) = trimmed.strip_suffix("/v1/embeddings") {
        return format!("{prefix}{replacement}");
    }
    if let Some(prefix) = trimmed.strip_suffix("/embed") {
        return format!("{prefix}{replacement}");
    }
    replacement.to_owned()
}

/// Configuration for [`LoopbackHttpEmbedClient`].
#[derive(Debug, Clone)]
pub struct LoopbackEmbedConfig {
    /// Embedding endpoint URL (must be loopback `127.0.0.1`, `localhost`, or `::1`).
    pub embed_url: String,
    /// Optional explicit health URL override (must also be loopback if provided).
    pub health_url: Option<String>,
    /// Optional model name sent in POST body (useful for oMLX multi-model servers).
    pub model_name: Option<String>,
    /// TCP connect timeout.
    pub connect_timeout: Duration,
    /// Socket read/write timeout.
    pub io_timeout: Duration,
    /// Optional single end-to-end deadline budget covering connect, write, read, and reconnect.
    /// When `None`, defaults to `io_timeout.max(connect_timeout)` (`10s` with defaults) for
    /// single-item requests and scales elastically with batch size up to `30s`.
    pub total_timeout: Option<Duration>,
    /// Maximum allowed HTTP response body bytes.
    pub max_response_bytes: usize,
}

impl Default for LoopbackEmbedConfig {
    fn default() -> Self {
        Self {
            embed_url: DEFAULT_EMBED_URL.to_owned(),
            health_url: None,
            model_name: None,
            connect_timeout: DEFAULT_CONNECT_TIMEOUT,
            io_timeout: DEFAULT_IO_TIMEOUT,
            total_timeout: None,
            max_response_bytes: DEFAULT_MAX_RESPONSE_BYTES,
        }
    }
}

struct PooledStream {
    stream: TcpStream,
}

/// Wrapper enforcing a single shared [`Instant`] deadline across every socket
/// read/write operation so slow-drip servers cannot stretch total latency.
struct DeadlineStream {
    stream: TcpStream,
    deadline: Instant,
    io_timeout: Duration,
}

impl DeadlineStream {
    fn remaining_io(&self) -> io::Result<Duration> {
        let Some(rem) = self.deadline.checked_duration_since(Instant::now()) else {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "HTTP request exceeded total deadline",
            ));
        };
        if rem.is_zero() {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "HTTP request exceeded total deadline",
            ));
        }
        Ok(rem.min(self.io_timeout))
    }

    fn into_inner(self) -> TcpStream {
        self.stream
    }
}

impl Read for DeadlineStream {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let budget = self.remaining_io()?;
        let _ = self
            .stream
            .set_read_timeout(Some(budget.max(Duration::from_millis(1))));
        self.stream.read(buf)
    }
}

impl Write for DeadlineStream {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let budget = self.remaining_io()?;
        let _ = self
            .stream
            .set_write_timeout(Some(budget.max(Duration::from_millis(1))));
        self.stream.write(buf)
    }

    fn flush(&mut self) -> io::Result<()> {
        let budget = self.remaining_io()?;
        let _ = self
            .stream
            .set_write_timeout(Some(budget.max(Duration::from_millis(1))));
        self.stream.flush()
    }
}

fn remaining_deadline(deadline: Instant) -> T3Result<Duration> {
    deadline
        .checked_duration_since(Instant::now())
        .filter(|d| !d.is_zero())
        .ok_or_else(|| {
            T3Error::Io(io::Error::new(
                io::ErrorKind::TimedOut,
                "HTTP request exceeded total deadline",
            ))
        })
}

#[derive(Debug, Clone, Copy)]
struct RequestBudget {
    deadline: Instant,
    io_timeout: Duration,
}

fn switch_budget() -> RequestBudget {
    let timeout = Duration::from_secs(60);
    RequestBudget {
        deadline: Instant::now() + timeout,
        io_timeout: timeout,
    }
}

/// Pure-Rust HTTP/1.1 Keep-Alive client restricted strictly to loopback addresses.
pub struct LoopbackHttpEmbedClient {
    endpoint: LoopbackEndpoint,
    health_endpoint: LoopbackEndpoint,
    model_name: Option<String>,
    connect_timeout: Duration,
    io_timeout: Duration,
    total_timeout: Duration,
    explicit_total_timeout: Option<Duration>,
    max_response_bytes: usize,
    pool: Mutex<Option<PooledStream>>,
}

impl std::fmt::Debug for LoopbackHttpEmbedClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LoopbackHttpEmbedClient")
            .field("endpoint", &self.endpoint)
            .field("model_name", &self.model_name)
            .field("connect_timeout", &self.connect_timeout)
            .field("io_timeout", &self.io_timeout)
            .field("total_timeout", &self.total_timeout)
            .field("explicit_total_timeout", &self.explicit_total_timeout)
            .finish()
    }
}

struct HttpResponse {
    status: u16,
    body: Vec<u8>,
    keep_alive: bool,
}

impl LoopbackHttpEmbedClient {
    /// Creates a new loopback embedding client for `embed_url` with default timeouts.
    pub fn new(embed_url: impl Into<String>) -> T3Result<Self> {
        Self::with_config(LoopbackEmbedConfig {
            embed_url: embed_url.into(),
            ..LoopbackEmbedConfig::default()
        })
    }

    /// Creates a new loopback embedding client from an explicit [`LoopbackEmbedConfig`].
    pub fn with_config(config: LoopbackEmbedConfig) -> T3Result<Self> {
        let endpoint = parse_loopback_url(&config.embed_url)?;
        let health_endpoint = match &config.health_url {
            Some(url) => parse_loopback_url(url)?,
            None => endpoint.clone(),
        };
        let explicit_total_timeout = config
            .total_timeout
            .map(|d| d.max(Duration::from_millis(1)));
        let total_timeout = explicit_total_timeout.unwrap_or_else(|| {
            config
                .io_timeout
                .max(config.connect_timeout)
                .max(Duration::from_millis(1))
        });
        Ok(Self {
            endpoint,
            health_endpoint,
            model_name: config.model_name,
            connect_timeout: config.connect_timeout,
            io_timeout: config.io_timeout,
            total_timeout,
            explicit_total_timeout,
            max_response_bytes: config.max_response_bytes.max(1024),
            pool: Mutex::new(None),
        })
    }

    /// Returns the parsed loopback endpoint metadata.
    #[must_use]
    pub fn endpoint(&self) -> &LoopbackEndpoint {
        &self.endpoint
    }

    /// Computes the effective end-to-end total timeout for a request of `batch_len` texts.
    #[must_use]
    pub fn effective_total_timeout(&self, batch_len: usize) -> Duration {
        if let Some(explicit) = self.explicit_total_timeout {
            return explicit;
        }
        if batch_len <= 1 {
            return self.total_timeout;
        }
        let extra_items = u32::try_from(batch_len.saturating_sub(1)).unwrap_or(u32::MAX);
        let extra = BATCH_EXTRA_ITEM_TIMEOUT.saturating_mul(extra_items);
        let cap = self.total_timeout.max(DEFAULT_MAX_BATCH_TOTAL_TIMEOUT);
        self.total_timeout.saturating_add(extra).min(cap)
    }

    fn request_budget(&self, batch_len: usize) -> RequestBudget {
        let total_budget = self.effective_total_timeout(batch_len);
        let io_timeout = if batch_len > 1
            && self.explicit_total_timeout.is_none()
            && self.io_timeout >= self.total_timeout
        {
            total_budget
        } else {
            self.io_timeout.min(total_budget)
        };
        RequestBudget {
            deadline: Instant::now() + total_budget,
            io_timeout: io_timeout.max(Duration::from_millis(1)),
        }
    }

    fn connect_fresh(&self, addr: SocketAddr, budget: RequestBudget) -> T3Result<TcpStream> {
        if !addr.ip().is_loopback() {
            return Err(T3Error::Protocol(format!(
                "refusing non-loopback socket target: {addr}"
            )));
        }
        let rem = remaining_deadline(budget.deadline)?;
        let connect_budget = rem.min(self.connect_timeout);
        let stream = TcpStream::connect_timeout(&addr, connect_budget)?;
        let _ = stream.set_nodelay(true);
        let io_rem = remaining_deadline(budget.deadline)?.min(budget.io_timeout);
        stream.set_read_timeout(Some(io_rem))?;
        stream.set_write_timeout(Some(io_rem))?;
        Ok(stream)
    }

    fn send_http(
        &self,
        ep: &LoopbackEndpoint,
        method: &str,
        path: &str,
        body: Option<&[u8]>,
        batch_len: usize,
    ) -> T3Result<HttpResponse> {
        self.send_with_budget(ep, method, path, body, self.request_budget(batch_len))
    }

    fn send_with_budget(
        &self,
        ep: &LoopbackEndpoint,
        method: &str,
        path: &str,
        body: Option<&[u8]>,
        budget: RequestBudget,
    ) -> T3Result<HttpResponse> {
        let can_reuse_pool = ep.socket_addr == self.endpoint.socket_addr;

        // First attempt: reuse pooled keep-alive socket if available (within shared deadline).
        if can_reuse_pool && let Some(pooled) = self.take_pooled() {
            match self.exchange_on_stream(pooled.stream, ep, method, path, body, budget) {
                Ok((resp, returned_stream)) => {
                    if let Some(s) = returned_stream {
                        self.put_pooled(s);
                    }
                    return Ok(resp);
                }
                Err(err) => {
                    // If total deadline is already exhausted, do NOT reconnect.
                    if remaining_deadline(budget.deadline).is_err() {
                        return Err(err);
                    }
                    // Stale keep-alive socket closed by peer; fall through to fresh connect
                    // using ONLY the remaining deadline budget.
                }
            }
        }

        // Fresh connection attempt sharing the exact same total deadline.
        let fresh = self.connect_fresh(ep.socket_addr, budget)?;
        let (resp, returned_stream) =
            self.exchange_on_stream(fresh, ep, method, path, body, budget)?;
        if can_reuse_pool && let Some(s) = returned_stream {
            self.put_pooled(s);
        }
        Ok(resp)
    }

    fn take_pooled(&self) -> Option<PooledStream> {
        self.pool.lock().ok().and_then(|mut guard| guard.take())
    }

    fn put_pooled(&self, stream: TcpStream) {
        if let Ok(mut guard) = self.pool.lock() {
            *guard = Some(PooledStream { stream });
        }
    }

    fn exchange_on_stream(
        &self,
        stream: TcpStream,
        ep: &LoopbackEndpoint,
        method: &str,
        path: &str,
        body: Option<&[u8]>,
        budget: RequestBudget,
    ) -> T3Result<(HttpResponse, Option<TcpStream>)> {
        let mut req_buf = String::with_capacity(256);
        req_buf.push_str(method);
        req_buf.push(' ');
        req_buf.push_str(path);
        req_buf.push_str(" HTTP/1.1\r\nHost: ");
        req_buf.push_str(&ep.host_header);
        req_buf.push_str("\r\nConnection: keep-alive\r\nAccept: application/json\r\n");
        if let Some(payload) = body {
            req_buf.push_str("Content-Type: application/json\r\n");
            req_buf.push_str("Content-Length: ");
            req_buf.push_str(&payload.len().to_string());
            req_buf.push_str("\r\n");
        }
        req_buf.push_str("\r\n");

        let mut dstream = DeadlineStream {
            stream,
            deadline: budget.deadline,
            io_timeout: budget.io_timeout,
        };
        dstream.write_all(req_buf.as_bytes())?;
        if let Some(payload) = body {
            dstream.write_all(payload)?;
        }
        dstream.flush()?;

        let mut reader = BufReader::new(dstream);
        let resp = read_http_response(&mut reader, self.max_response_bytes)?;

        // Only return the connection to the keep-alive pool if no unexpected unread bytes
        // remain buffered and the peer agreed to keep the connection alive.
        let reusable = if resp.keep_alive && reader.buffer().is_empty() {
            Some(reader.into_inner().into_inner())
        } else {
            None
        };

        Ok((resp, reusable))
    }
}

fn read_http_response<R: Read>(
    reader: &mut BufReader<R>,
    max_body_bytes: usize,
) -> T3Result<HttpResponse> {
    let mut status_line = String::new();
    let n = read_line_bounded(reader, &mut status_line, 4096)?;
    if n == 0 {
        return Err(T3Error::Protocol(
            "unexpected EOF reading HTTP status line".to_owned(),
        ));
    }
    let status_trimmed = status_line.trim_end_matches(['\r', '\n']);
    let mut parts = status_trimmed.split_whitespace();
    let version = parts
        .next()
        .ok_or_else(|| T3Error::Protocol("missing HTTP version".to_owned()))?;
    if !version.starts_with("HTTP/1.") {
        return Err(T3Error::Protocol(format!(
            "unsupported HTTP response version: {version}"
        )));
    }
    let status_str = parts
        .next()
        .ok_or_else(|| T3Error::Protocol("missing HTTP status code".to_owned()))?;
    let status: u16 = status_str
        .parse()
        .map_err(|_| T3Error::Protocol(format!("invalid HTTP status code: {status_str}")))?;

    let mut content_length: Option<usize> = None;
    let mut transfer_codings: Vec<String> = Vec::new();
    let mut connection_close = version == "HTTP/1.0";
    let mut connection_keep_alive = false;
    let mut header_bytes = status_line.len();
    let mut header_count = 0usize;

    loop {
        let mut line = String::new();
        let read = read_line_bounded(reader, &mut line, 8192)?;
        if read == 0 {
            return Err(T3Error::Protocol(
                "unexpected EOF inside HTTP headers".to_owned(),
            ));
        }
        header_bytes = header_bytes.saturating_add(read);
        if header_bytes > MAX_HEADER_BYTES {
            return Err(T3Error::Protocol(
                "HTTP headers exceeded 64 KiB limit".to_owned(),
            ));
        }
        let trimmed = line.trim_end_matches(['\r', '\n']);
        if trimmed.is_empty() {
            break;
        }
        if trimmed.starts_with([' ', '\t']) {
            return Err(T3Error::Protocol(
                "obsolete HTTP header line folding (obs-fold) rejected".to_owned(),
            ));
        }
        header_count += 1;
        if header_count > MAX_HEADERS {
            return Err(T3Error::Protocol(
                "too many HTTP response headers".to_owned(),
            ));
        }
        let Some((name, val)) = trimmed.split_once(':') else {
            return Err(T3Error::Protocol(format!(
                "malformed HTTP response header line: {trimmed}"
            )));
        };
        let name_lower = name.trim().to_ascii_lowercase();
        let val_trimmed = val.trim();
        match name_lower.as_str() {
            "content-length" => {
                // RFC 9112 §6.3: reject duplicate, comma-separated, or non-digit Content-Length.
                if content_length.is_some() {
                    return Err(T3Error::Protocol(
                        "duplicate Content-Length header rejected (RFC 9112)".to_owned(),
                    ));
                }
                if val_trimmed.is_empty() || !val_trimmed.bytes().all(|b| b.is_ascii_digit()) {
                    return Err(T3Error::Protocol(format!(
                        "invalid Content-Length: {val_trimmed}"
                    )));
                }
                let parsed = val_trimmed.parse::<usize>().map_err(|_| {
                    T3Error::Protocol(format!("invalid Content-Length: {val_trimmed}"))
                })?;
                content_length = Some(parsed);
            }
            "transfer-encoding" => {
                for tok in val_trimmed.split(',') {
                    let t = tok.trim().to_ascii_lowercase();
                    if !t.is_empty() {
                        transfer_codings.push(t);
                    }
                }
            }
            "connection" => {
                for tok in val_trimmed.split(',') {
                    let t = tok.trim();
                    if t.eq_ignore_ascii_case("close") {
                        connection_close = true;
                    } else if t.eq_ignore_ascii_case("keep-alive") {
                        connection_keep_alive = true;
                    }
                }
            }
            _ => {}
        }
    }

    // RFC 9112 §6.3: reject responses containing both Transfer-Encoding and Content-Length.
    if !transfer_codings.is_empty() && content_length.is_some() {
        return Err(T3Error::Protocol(
            "ambiguous HTTP response with both Transfer-Encoding and Content-Length rejected (RFC 9112)"
                .to_owned(),
        ));
    }

    let is_chunked = if transfer_codings.is_empty() {
        false
    } else if transfer_codings.len() == 1 && transfer_codings[0] == "chunked" {
        true
    } else {
        return Err(T3Error::Protocol(format!(
            "unsupported or ambiguous Transfer-Encoding rejected (RFC 9112): {}",
            transfer_codings.join(", ")
        )));
    };

    let (body, read_to_eof) = if is_chunked {
        (read_chunked_body(reader, max_body_bytes)?, false)
    } else if let Some(len) = content_length {
        if len > max_body_bytes {
            return Err(T3Error::Protocol(format!(
                "HTTP response Content-Length {len} exceeds limit {max_body_bytes}"
            )));
        }
        let mut buf = vec![0u8; len];
        reader.read_exact(&mut buf)?;
        (buf, false)
    } else if status == 204 || status == 304 {
        (Vec::new(), false)
    } else {
        let mut buf = Vec::new();
        let mut limited = reader.take(max_body_bytes.saturating_add(1) as u64);
        limited.read_to_end(&mut buf)?;
        if buf.len() > max_body_bytes {
            return Err(T3Error::Protocol(format!(
                "HTTP response body exceeded limit {max_body_bytes}"
            )));
        }
        (buf, true)
    };

    let keep_alive =
        !read_to_eof && !connection_close && (version == "HTTP/1.1" || connection_keep_alive);

    Ok(HttpResponse {
        status,
        body,
        keep_alive,
    })
}

fn read_chunked_body<R: Read>(
    reader: &mut BufReader<R>,
    max_body_bytes: usize,
) -> T3Result<Vec<u8>> {
    let mut out = Vec::new();
    let mut line = String::new();
    loop {
        line.clear();
        let n = read_line_bounded(reader, &mut line, 1024)?;
        if n == 0 {
            return Err(T3Error::Protocol(
                "unexpected EOF in chunked body".to_owned(),
            ));
        }
        let size_token = line
            .trim_end_matches(['\r', '\n'])
            .split(';')
            .next()
            .unwrap_or_default()
            .trim();
        if size_token.is_empty() || !size_token.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(T3Error::Protocol(format!(
                "invalid chunk size: {size_token}"
            )));
        }
        let chunk_size = usize::from_str_radix(size_token, 16)
            .map_err(|_| T3Error::Protocol(format!("invalid chunk size: {size_token}")))?;

        if chunk_size == 0 {
            // Drain optional trailer headers until blank line with a hard 8 KiB cap.
            let mut trailer_bytes = 0usize;
            loop {
                line.clear();
                let tn = read_line_bounded(reader, &mut line, 4096)?;
                if tn == 0 {
                    return Err(T3Error::Protocol(
                        "unexpected EOF before chunked trailer terminator".to_owned(),
                    ));
                }
                trailer_bytes = trailer_bytes.saturating_add(tn);
                if trailer_bytes > MAX_TRAILER_BYTES {
                    return Err(T3Error::Protocol(format!(
                        "HTTP chunked trailers exceeded {MAX_TRAILER_BYTES} byte limit"
                    )));
                }
                if line.trim_end_matches(['\r', '\n']).is_empty() {
                    break;
                }
            }
            break;
        }

        if out.len().saturating_add(chunk_size) > max_body_bytes {
            return Err(T3Error::Protocol(format!(
                "chunked response exceeded limit {max_body_bytes}"
            )));
        }

        let start = out.len();
        out.resize(start + chunk_size, 0);
        reader.read_exact(&mut out[start..start + chunk_size])?;

        // Consume trailing CRLF after chunk payload.
        let mut crlf = [0u8; 2];
        reader.read_exact(&mut crlf)?;
        if crlf != *b"\r\n" {
            return Err(T3Error::Protocol(
                "missing CRLF delimiter after HTTP chunk".to_owned(),
            ));
        }
    }
    Ok(out)
}

fn read_line_bounded<R: BufRead>(
    reader: &mut R,
    out: &mut String,
    max_bytes: usize,
) -> T3Result<usize> {
    let mut bytes = Vec::new();
    loop {
        let available = reader.fill_buf()?;
        if available.is_empty() {
            break;
        }
        if let Some(pos) = available.iter().position(|&b| b == b'\n') {
            let take = pos + 1;
            if bytes.len().saturating_add(take) > max_bytes {
                return Err(T3Error::Protocol(
                    "HTTP line exceeded byte limit".to_owned(),
                ));
            }
            bytes.extend_from_slice(&available[..take]);
            reader.consume(take);
            break;
        }
        let len = available.len();
        if bytes.len().saturating_add(len) > max_bytes {
            return Err(T3Error::Protocol(
                "HTTP line exceeded byte limit".to_owned(),
            ));
        }
        bytes.extend_from_slice(available);
        reader.consume(len);
    }
    let count = bytes.len();
    let s = String::from_utf8(bytes)
        .map_err(|_| T3Error::Protocol("non-UTF8 bytes in HTTP header".to_owned()))?;
    out.push_str(&s);
    Ok(count)
}

/// The wire fingerprint is stored as the existing (model_id, dim) pair.
fn model_identity(val: &Value) -> T3Result<EmbedHealth> {
    let text = |key: &str| {
        val.get(key)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
    };
    let canonical = text("modelId").or_else(|| text("model_id"));
    let fingerprint = text("modelFingerprint")
        .and_then(|s| s.rsplit_once("::dim="))
        .and_then(|(id, d)| Some((id.trim(), d.parse::<usize>().ok()?)))
        .filter(|(id, dim)| !id.is_empty() && *dim > 0);
    let reported_dim = ["dim", "dimension", "native_dim"].iter().find_map(|k| {
        val.get(k)?
            .as_u64()
            .and_then(|n| usize::try_from(n).ok())
            .filter(|d| *d > 0)
    });
    if let Some((id, dim)) = fingerprint
        && (canonical.is_some_and(|m| m != id) || reported_dim.is_some_and(|d| d != dim))
    {
        return Err(T3Error::Protocol(
            "inconsistent embedding model fingerprint".into(),
        ));
    }
    let model_id = canonical
        .or_else(|| fingerprint.map(|(id, _)| id))
        .or_else(|| text("model"))
        .or_else(|| text("servedName"))
        .map(str::to_owned);
    let dim = reported_dim.or_else(|| fingerprint.map(|(_, d)| d));
    Ok(EmbedHealth { model_id, dim })
}

fn is_health_explicitly_unhealthy(val: &Value) -> bool {
    if val.get("ok").and_then(Value::as_bool) == Some(false) {
        return true;
    }
    matches!(
        val.get("status").and_then(Value::as_str).map(str::trim),
        Some(s)
            if s.eq_ignore_ascii_case("degraded")
                || s.eq_ignore_ascii_case("unhealthy")
                || s.eq_ignore_ascii_case("error")
                || s.eq_ignore_ascii_case("down")
    )
}

fn parse_health_json(val: &Value) -> Option<EmbedHealth> {
    if is_health_explicitly_unhealthy(val) {
        return None;
    }
    let EmbedHealth { model_id, dim } = model_identity(val).ok()?;
    if model_id.is_none() && dim.is_none() {
        return None;
    }
    Some(EmbedHealth { model_id, dim })
}

fn parse_models_json(val: &Value) -> Option<EmbedHealth> {
    let data = val.get("data")?.as_array()?;
    let first = data.first()?.as_object()?;
    let model_id = first
        .get("id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)?;
    Some(EmbedHealth {
        model_id: Some(model_id),
        dim: None,
    })
}

impl EmbedProvider for LoopbackHttpEmbedClient {
    fn embed(&self, texts: &[String], input_type: Option<&str>) -> T3Result<EmbedBatch> {
        if texts.is_empty() {
            return Ok(EmbedBatch {
                vectors: Vec::new(),
                model_id: self.model_name.clone(),
            });
        }

        let mut payload = serde_json::Map::new();
        payload.insert(
            "input".to_owned(),
            Value::Array(texts.iter().cloned().map(Value::String).collect()),
        );
        if let Some(it) = input_type
            && !it.is_empty()
        {
            payload.insert("input_type".to_owned(), Value::String(it.to_owned()));
        }
        if let Some(model) = &self.model_name
            && !model.is_empty()
        {
            payload.insert("model".to_owned(), Value::String(model.clone()));
        }

        let body_bytes = serde_json::to_vec(&Value::Object(payload))
            .map_err(|e| T3Error::Protocol(format!("failed to encode embed request: {e}")))?;

        let resp = self.send_http(
            &self.endpoint,
            "POST",
            &self.endpoint.embed_path,
            Some(&body_bytes),
            texts.len(),
        )?;
        if !(200..300).contains(&resp.status) {
            return Err(T3Error::Protocol(format!(
                "embedding server returned HTTP {}",
                resp.status
            )));
        }

        let json: Value = serde_json::from_slice(&resp.body)
            .map_err(|e| T3Error::Protocol(format!("invalid embedding JSON response: {e}")))?;
        let identity = model_identity(&json)?;

        let data = json.get("data").and_then(Value::as_array).ok_or_else(|| {
            T3Error::Protocol("embedding response missing 'data' array".to_owned())
        })?;
        if data.len() != texts.len() {
            return Err(T3Error::Protocol(format!(
                "embedding count mismatch: expected {}, got {}",
                texts.len(),
                data.len()
            )));
        }

        let mut slots: Vec<Option<Vec<f32>>> = vec![None; texts.len()];
        let mut expected_dim: Option<usize> = None;

        for entry in data {
            let idx = entry
                .get("index")
                .and_then(Value::as_u64)
                .and_then(|v| usize::try_from(v).ok())
                .ok_or_else(|| {
                    T3Error::Protocol(
                        "embedding item missing valid non-negative integer 'index'".to_owned(),
                    )
                })?;
            if idx >= texts.len() {
                return Err(T3Error::Protocol(format!(
                    "embedding index {idx} out of bounds for batch size {}",
                    texts.len()
                )));
            }
            if slots[idx].is_some() {
                return Err(T3Error::Protocol(format!(
                    "duplicate embedding index {idx} in response"
                )));
            }

            let emb_arr = entry
                .get("embedding")
                .and_then(Value::as_array)
                .ok_or_else(|| {
                    T3Error::Protocol("embedding item missing 'embedding' array".to_owned())
                })?;
            if emb_arr.is_empty() {
                return Err(T3Error::Protocol(
                    "empty embedding vector in response".to_owned(),
                ));
            }
            if let Some(dim) = expected_dim {
                if emb_arr.len() != dim {
                    return Err(T3Error::Protocol(format!(
                        "inconsistent embedding dimensions in batch: expected {dim}, got {}",
                        emb_arr.len()
                    )));
                }
            } else {
                expected_dim = Some(emb_arr.len());
            }

            let mut vec = Vec::with_capacity(emb_arr.len());
            for num in emb_arr {
                let raw_f64 = num.as_f64().ok_or_else(|| {
                    T3Error::Protocol("non-numeric element in embedding vector".to_owned())
                })?;
                let f = raw_f64 as f32;
                if !raw_f64.is_finite() || !f.is_finite() {
                    return Err(T3Error::Protocol(
                        "non-finite value in embedding vector".to_owned(),
                    ));
                }
                vec.push(f);
            }
            slots[idx] = Some(vec);
        }

        let mut vectors = Vec::with_capacity(texts.len());
        for (i, slot) in slots.into_iter().enumerate() {
            let Some(v) = slot else {
                return Err(T3Error::Protocol(format!(
                    "missing embedding index {i} in response"
                )));
            };
            vectors.push(v);
        }

        if identity.dim.is_some_and(|dim| Some(dim) != expected_dim) {
            return Err(T3Error::Protocol(
                "embedding dimension disagrees with model fingerprint".into(),
            ));
        }
        Ok(EmbedBatch {
            vectors,
            model_id: identity.model_id,
        })
    }

    fn health(&self) -> Option<EmbedHealth> {
        let health_path = if self.health_endpoint.embed_path != self.endpoint.embed_path {
            self.health_endpoint.embed_path.as_str()
        } else {
            self.health_endpoint.health_path.as_str()
        };

        if let Ok(resp) = self.send_http(&self.health_endpoint, "GET", health_path, None, 1)
            && (200..300).contains(&resp.status)
            && let Ok(val) = serde_json::from_slice::<Value>(&resp.body)
        {
            if is_health_explicitly_unhealthy(&val) {
                return None;
            }
            if let Some(parsed) = parse_health_json(&val) {
                return Some(parsed);
            }
        }

        // Fallback for OpenAI/oMLX servers (`127.0.0.1:8000`) that expose `/v1/models`
        // without a custom `/health` JSON body.
        if let Ok(resp) = self.send_http(&self.endpoint, "GET", &self.endpoint.models_path, None, 1)
            && (200..300).contains(&resp.status)
            && let Ok(val) = serde_json::from_slice::<Value>(&resp.body)
            && let Some(parsed) = parse_models_json(&val)
        {
            return Some(parsed);
        }

        None
    }

    fn probe_health_raw(&self) -> T3Result<Value> {
        let health_path = if self.health_endpoint.embed_path != self.endpoint.embed_path {
            self.health_endpoint.embed_path.as_str()
        } else {
            self.health_endpoint.health_path.as_str()
        };

        if let Ok(resp) = self.send_http(&self.health_endpoint, "GET", health_path, None, 1)
            && (200..300).contains(&resp.status)
            && let Ok(val) = serde_json::from_slice::<Value>(&resp.body)
            && val.is_object()
        {
            return Ok(val);
        }

        if let Ok(resp) = self.send_http(&self.endpoint, "GET", &self.endpoint.models_path, None, 1)
            && (200..300).contains(&resp.status)
            && let Ok(val) = serde_json::from_slice::<Value>(&resp.body)
            && let Some(parsed) = parse_models_json(&val)
        {
            return Ok(serde_json::json!({
                "ok": true,
                "modelId": parsed.model_id,
                "dim": parsed.dim,
            }));
        }

        Err(T3Error::Other("service_unavailable".to_owned()))
    }

    fn trim_cache(&self) -> T3Result<Value> {
        let trim_path = derive_sibling_path(&self.endpoint.embed_path, "/trim");
        let resp = self.send_http(&self.endpoint, "POST", &trim_path, Some(b"{}"), 1)?;
        if !(200..300).contains(&resp.status) {
            return Err(T3Error::Protocol(format!(
                "embedding trim endpoint returned HTTP {}",
                resp.status
            )));
        }
        serde_json::from_slice::<Value>(&resp.body)
            .map_err(|e| T3Error::Protocol(format!("invalid trim JSON response: {e}")))
    }

    fn hot_switch_model(&self, model_id: &str, use_mirror: bool) -> T3Result<Value> {
        let switch_path = derive_sibling_path(&self.endpoint.embed_path, "/admin/switch-model");
        let body = serde_json::to_vec(&serde_json::json!({
            "modelId": model_id,
            // The MLX server echoes servedName as the vector model. Keep it
            // identical to the health ID so freshly indexed vectors stay current.
            "servedName": model_id,
            "useMirror": use_mirror,
        }))
        .map_err(|e| T3Error::Protocol(format!("failed to encode switch request: {e}")))?;
        let resp = self.send_with_budget(
            &self.endpoint,
            "POST",
            &switch_path,
            Some(&body),
            switch_budget(),
        )?;
        if !(200..300).contains(&resp.status) {
            return Err(T3Error::Protocol(format!(
                "embedding switch endpoint returned HTTP {}",
                resp.status
            )));
        }
        serde_json::from_slice::<Value>(&resp.body)
            .map_err(|e| T3Error::Protocol(format!("invalid switch JSON response: {e}")))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::thread;

    #[test]
    fn fingerprint_beats_alias_and_inconsistent_pairs_are_rejected() -> T3Result<()> {
        let fields = serde_json::json!({"model":"short","servedName":"short","modelFingerprint":"org/model::dim=768"});
        assert_eq!(
            model_identity(&fields)?,
            EmbedHealth {
                model_id: Some("org/model".to_owned()),
                dim: Some(768)
            }
        );
        for mismatch in [
            serde_json::json!({"modelId":"other/model","modelFingerprint":"org/model::dim=768"}),
            serde_json::json!({"modelId":"org/model","modelFingerprint":"org/model::dim=768","dim":512}),
        ] {
            assert!(model_identity(&mismatch).is_err());
        }
        Ok(())
    }

    #[test]
    fn strict_loopback_validation_allows_only_loopback_and_blocks_ssrf() {
        assert!(parse_loopback_url("http://127.0.0.1:8001/v1/embeddings").is_ok());
        assert!(parse_loopback_url("http://localhost:8000/v1/embeddings").is_ok());
        assert!(parse_loopback_url("http://[::1]:8001/v1/embeddings").is_ok());

        for bad in [
            "",
            "https://127.0.0.1:8001/v1/embeddings",
            "http://example.com:8001/v1/embeddings",
            "http://0.0.0.0:8001/v1/embeddings",
            "http://169.254.169.254/latest/meta-data",
            "http://192.168.1.5:8001/v1/embeddings",
            "http://user:pass@127.0.0.1:8001/v1/embeddings",
            "http://127.0.0.1:0/v1/embeddings",
            "http://127.0.0.1:8001/v1/embeddings\r\nX-Inject: 1",
        ] {
            assert!(
                parse_loopback_url(bad).is_err(),
                "expected rejection for URL: {bad}"
            );
        }
    }

    #[test]
    fn loopback_http_client_reuses_keep_alive_and_decodes_chunked_and_content_length() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let accepted_connections = Arc::new(AtomicUsize::new(0));
        let conn_counter = Arc::clone(&accepted_connections);

        let server = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            conn_counter.fetch_add(1, Ordering::SeqCst);
            let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));

            // Handle 3 pipelined/sequential requests on the SAME TCP connection.
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            for req_idx in 0..3 {
                let mut req_line = String::new();
                if reader.read_line(&mut req_line).unwrap() == 0 {
                    break;
                }
                let mut cl = 0usize;
                loop {
                    let mut h = String::new();
                    reader.read_line(&mut h).unwrap();
                    if h == "\r\n" || h == "\n" || h.is_empty() {
                        break;
                    }
                    if let Some((k, v)) = h.split_once(':')
                        && k.trim().eq_ignore_ascii_case("content-length")
                    {
                        cl = v.trim().parse().unwrap_or(0);
                    }
                }
                if cl > 0 {
                    let mut body = vec![0u8; cl];
                    reader.read_exact(&mut body).unwrap();
                }

                if req_line.starts_with("GET /health ") {
                    let json = r#"{"ok":true,"modelId":"test-embed-v1","dim":4}"#;
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: keep-alive\r\n\r\n{}",
                        json.len(),
                        json
                    );
                    stream.write_all(resp.as_bytes()).unwrap();
                } else if req_idx == 1 {
                    // Chunked response!
                    let json = r#"{"object":"list","model":"test-embed-v1","data":[{"index":0,"embedding":[1.0,0.0,0.0,0.0]},{"index":1,"embedding":[0.0,1.0,0.0,0.0]}]}"#;
                    let mid = json.len() / 2;
                    let c1 = &json[..mid];
                    let c2 = &json[mid..];
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nTransfer-Encoding: chunked\r\nConnection: keep-alive\r\n\r\n{:x}\r\n{}\r\n{:x}\r\n{}\r\n0\r\n\r\n",
                        c1.len(),
                        c1,
                        c2.len(),
                        c2
                    );
                    stream.write_all(resp.as_bytes()).unwrap();
                } else {
                    // Content-Length response on same keep-alive socket!
                    let json = r#"{"object":"list","model":"test-embed-v1","data":[{"index":0,"embedding":[0.0,0.0,1.0,0.0]}]}"#;
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: keep-alive\r\n\r\n{}",
                        json.len(),
                        json
                    );
                    stream.write_all(resp.as_bytes()).unwrap();
                }
                stream.flush().unwrap();
            }
        });

        let client =
            LoopbackHttpEmbedClient::new(format!("http://127.0.0.1:{}/v1/embeddings", addr.port()))
                .unwrap();

        let health = client.health().unwrap();
        assert_eq!(health.model_id.as_deref(), Some("test-embed-v1"));
        assert_eq!(health.dim, Some(4));

        let batch1 = client
            .embed(&["hello".to_owned(), "world".to_owned()], Some("document"))
            .unwrap();
        assert_eq!(batch1.vectors.len(), 2);
        assert_eq!(batch1.vectors[0], vec![1.0, 0.0, 0.0, 0.0]);
        assert_eq!(batch1.vectors[1], vec![0.0, 1.0, 0.0, 0.0]);

        let batch2 = client.embed(&["query".to_owned()], Some("query")).unwrap();
        assert_eq!(batch2.vectors, vec![vec![0.0, 0.0, 1.0, 0.0]]);

        server.join().unwrap();
        // All 3 requests reused a single TCP connection via HTTP/1.1 Keep-Alive!
        assert_eq!(accepted_connections.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn health_falls_back_to_v1_models_for_omlx_compatibility() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();

        let server = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            for _ in 0..2 {
                let mut req_line = String::new();
                if reader.read_line(&mut req_line).unwrap() == 0 {
                    break;
                }
                loop {
                    let mut h = String::new();
                    reader.read_line(&mut h).unwrap();
                    if h == "\r\n" || h == "\n" || h.is_empty() {
                        break;
                    }
                }
                if req_line.starts_with("GET /health ") {
                    let body = r#"{"status":"ok"}"#;
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: keep-alive\r\n\r\n{}",
                        body.len(),
                        body
                    );
                    stream.write_all(resp.as_bytes()).unwrap();
                } else if req_line.starts_with("GET /v1/models ") {
                    let body = r#"{"object":"list","data":[{"id":"qwen3-embedding-0.6b-4bit"}]}"#;
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        body.len(),
                        body
                    );
                    stream.write_all(resp.as_bytes()).unwrap();
                }
                stream.flush().unwrap();
            }
        });

        let client =
            LoopbackHttpEmbedClient::new(format!("http://127.0.0.1:{}/v1/embeddings", addr.port()))
                .unwrap();
        let health = client.health().unwrap();
        assert_eq!(
            health.model_id.as_deref(),
            Some("qwen3-embedding-0.6b-4bit")
        );
        server.join().unwrap();
    }

    fn serve_single_raw_response(raw_response: String) -> (SocketAddr, thread::JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let handle = thread::spawn(move || {
            if let Ok((mut stream, _)) = listener.accept() {
                let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
                let mut buf = [0u8; 4096];
                let _ = stream.read(&mut buf);
                let _ = stream.write_all(raw_response.as_bytes());
                let _ = stream.flush();
            }
        });
        (addr, handle)
    }

    #[test]
    fn rejects_duplicate_missing_oob_and_mismatched_dim_embedding_indices() {
        let cases = [
            // Duplicate index 0 (missing index 1)
            r#"{"model":"m1","data":[{"index":0,"embedding":[1.0,0.0]},{"index":0,"embedding":[0.0,1.0]}]}"#,
            // Missing index field
            r#"{"model":"m1","data":[{"embedding":[1.0,0.0]},{"index":1,"embedding":[0.0,1.0]}]}"#,
            // Out-of-bounds index 2
            r#"{"model":"m1","data":[{"index":0,"embedding":[1.0,0.0]},{"index":2,"embedding":[0.0,1.0]}]}"#,
            // Dimension mismatch (2 vs 3)
            r#"{"model":"m1","data":[{"index":0,"embedding":[1.0,0.0]},{"index":1,"embedding":[0.0,1.0,0.0]}]}"#,
            // Empty vector
            r#"{"model":"m1","data":[{"index":0,"embedding":[]},{"index":1,"embedding":[]}]}"#,
        ];

        for body in cases {
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            let (addr, handle) = serve_single_raw_response(resp);
            let client = LoopbackHttpEmbedClient::new(format!(
                "http://127.0.0.1:{}/v1/embeddings",
                addr.port()
            ))
            .unwrap();
            let err = client
                .embed(&["a".to_owned(), "b".to_owned()], Some("document"))
                .unwrap_err();
            assert!(
                matches!(err, T3Error::Protocol(_)),
                "expected protocol error for {body}, got {err:?}"
            );
            handle.join().unwrap();
        }
    }

    #[test]
    fn rejects_rfc9112_ambiguous_headers_and_oversized_chunked_trailers() {
        let body = r#"{"model":"m1","data":[{"index":0,"embedding":[1.0,0.0]}]}"#;
        let big_trailer = format!("X-Pad: {}\r\n", "a".repeat(3000)).repeat(4);

        let raw_cases = [
            // Both Transfer-Encoding: chunked and Content-Length
            format!(
                "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{:x}\r\n{}\r\n0\r\n\r\n",
                body.len(),
                body.len(),
                body
            ),
            // Duplicate / conflicting Content-Length
            format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body.len() + 5,
                body
            ),
            // Duplicate identical Content-Length
            format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body.len(),
                body
            ),
            // Chunked trailers exceeding 8 KiB
            format!(
                "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n{:x}\r\n{}\r\n0\r\n{}\r\n",
                body.len(),
                body,
                big_trailer
            ),
        ];

        for raw in raw_cases {
            let (addr, handle) = serve_single_raw_response(raw);
            let client = LoopbackHttpEmbedClient::new(format!(
                "http://127.0.0.1:{}/v1/embeddings",
                addr.port()
            ))
            .unwrap();
            let err = client
                .embed(&["hello".to_owned()], Some("query"))
                .unwrap_err();
            assert!(
                matches!(err, T3Error::Protocol(_)),
                "expected RFC 9112 protocol rejection, got {err:?}"
            );
            handle.join().unwrap();
        }
    }

    #[test]
    fn enforces_single_total_deadline_against_slow_drip_server() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();

        let server = thread::spawn(move || {
            if let Ok((mut stream, _)) = listener.accept() {
                let mut buf = [0u8; 4096];
                let _ = stream.read(&mut buf);
                let _ = stream.write_all(
                    b"HTTP/1.1 200 OK\r\nContent-Length: 500\r\nConnection: close\r\n\r\n",
                );
                let _ = stream.flush();
                // Trickle 1 byte every 35ms (faster than io_timeout=500ms, but exceeds total_timeout=120ms).
                for _ in 0..30 {
                    thread::sleep(Duration::from_millis(35));
                    if stream.write_all(b" ").is_err() {
                        break;
                    }
                    let _ = stream.flush();
                }
            }
        });

        let client = LoopbackHttpEmbedClient::with_config(LoopbackEmbedConfig {
            embed_url: format!("http://127.0.0.1:{}/v1/embeddings", addr.port()),
            connect_timeout: Duration::from_millis(500),
            io_timeout: Duration::from_millis(500),
            total_timeout: Some(Duration::from_millis(120)),
            ..LoopbackEmbedConfig::default()
        })
        .unwrap();

        let t0 = Instant::now();
        let err = client
            .embed(&["slow".to_owned()], Some("query"))
            .unwrap_err();
        let elapsed = t0.elapsed();

        assert!(
            matches!(err, T3Error::Io(_)),
            "expected timeout Io error, got {err:?}"
        );
        assert!(
            elapsed < Duration::from_millis(450),
            "slow-drip request took {elapsed:?}, exceeding total_timeout=120ms budget"
        );
        server.join().unwrap();
    }

    #[test]
    fn hot_switch_has_separate_sixty_second_deadline() {
        let before = Instant::now();
        let budget = switch_budget();
        assert_eq!(budget.io_timeout, Duration::from_secs(60));
        assert!(budget.deadline >= before + Duration::from_secs(60));
        assert!(budget.deadline <= Instant::now() + Duration::from_secs(60));
    }

    #[test]
    fn default_timeouts_scale_for_batches_and_respect_explicit_override() {
        let default_client = LoopbackHttpEmbedClient::new(DEFAULT_EMBED_URL).unwrap();
        assert_eq!(default_client.connect_timeout, Duration::from_millis(1_500));
        assert_eq!(
            default_client.effective_total_timeout(1),
            Duration::from_secs(10)
        );
        assert_eq!(
            default_client.effective_total_timeout(16),
            Duration::from_secs(25)
        );
        assert_eq!(
            default_client.effective_total_timeout(64),
            Duration::from_secs(30)
        );
        // Single read/write IO budget tracks the scaled batch budget while remaining bounded.
        assert_eq!(
            default_client.request_budget(1).io_timeout,
            Duration::from_secs(10)
        );
        assert_eq!(
            default_client.request_budget(64).io_timeout,
            Duration::from_secs(30)
        );

        // Explicit total_timeout override MUST remain strictly enforced even for large batches.
        let custom_client = LoopbackHttpEmbedClient::with_config(LoopbackEmbedConfig {
            embed_url: DEFAULT_EMBED_URL.to_owned(),
            total_timeout: Some(Duration::from_millis(250)),
            ..LoopbackEmbedConfig::default()
        })
        .unwrap();
        assert_eq!(
            custom_client.effective_total_timeout(1),
            Duration::from_millis(250)
        );
        assert_eq!(
            custom_client.effective_total_timeout(64),
            Duration::from_millis(250)
        );
        assert_eq!(
            custom_client.request_budget(64).io_timeout,
            Duration::from_millis(250)
        );
    }

    #[test]
    fn degraded_health_returns_none_without_falling_back_to_models() {
        for degraded in [
            serde_json::json!({
                "ok": false,
                "status": "degraded",
                "modelId": "org/old-model",
                "modelFingerprint": null,
                "dim": null
            }),
            serde_json::json!({
                "status": "degraded",
                "modelId": "org/old-model"
            }),
            serde_json::json!({
                "ok": false,
                "modelId": "org/old-model",
                "dim": 768
            }),
        ] {
            assert!(
                parse_health_json(&degraded).is_none(),
                "expected degraded health to parse as None: {degraded}"
            );
        }

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let models_hits = Arc::new(AtomicUsize::new(0));
        let models_hits_server = Arc::clone(&models_hits);

        let server = thread::spawn(move || {
            let _ = listener.set_nonblocking(false);
            if let Ok((mut stream, _)) = listener.accept() {
                let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut req_line = String::new();
                if reader.read_line(&mut req_line).unwrap_or(0) > 0 {
                    loop {
                        let mut h = String::new();
                        if reader.read_line(&mut h).unwrap_or(0) == 0 || h == "\r\n" || h == "\n" {
                            break;
                        }
                    }
                    if req_line.starts_with("GET /v1/models ") {
                        models_hits_server.fetch_add(1, Ordering::SeqCst);
                        let body = r#"{"object":"list","data":[{"id":"org/old-model"}]}"#;
                        let resp = format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                            body.len(),
                            body
                        );
                        let _ = stream.write_all(resp.as_bytes());
                    } else {
                        let body = r#"{"ok":false,"status":"degraded","modelId":"org/old-model","modelFingerprint":null,"dim":null}"#;
                        let resp = format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                            body.len(),
                            body
                        );
                        let _ = stream.write_all(resp.as_bytes());
                    }
                }
            }
        });

        let client =
            LoopbackHttpEmbedClient::new(format!("http://127.0.0.1:{}/v1/embeddings", addr.port()))
                .unwrap();
        assert!(client.health().is_none());
        server.join().unwrap();
        assert_eq!(models_hits.load(Ordering::SeqCst), 0);
    }
}
