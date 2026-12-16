//! HTTP transport abstraction with a secret-safe `curl --config -` stdin
//! production backend and an in-memory mock transport for unit testing.

use std::collections::VecDeque;
use std::io::{Read, Write};
use std::process::{Child, Command, Stdio};
use std::sync::Mutex;
use std::time::Duration;

use serde::de::DeserializeOwned;
use t3_core::{T3Error, T3Result};

/// HTTP request method.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HttpMethod {
    /// HTTP GET.
    Get,
    /// HTTP POST.
    Post,
}

impl HttpMethod {
    /// Returns the uppercase HTTP verb string.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Get => "GET",
            Self::Post => "POST",
        }
    }
}

/// Outbound HTTP request descriptor passed to [`HttpTransport`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HttpRequest {
    /// Full request URL (must be HTTPS for production curl transport).
    pub url: String,
    /// HTTP method.
    pub method: HttpMethod,
    /// Request headers as `(name, value)` pairs.
    pub headers: Vec<(String, String)>,
    /// Optional request body bytes.
    pub body: Option<Vec<u8>>,
    /// Total request timeout.
    pub timeout: Duration,
    /// Maximum allowed response body size in bytes.
    pub max_bytes: usize,
    /// Whether HTTP redirects may be followed by the transport.
    pub allow_redirects: bool,
}

impl HttpRequest {
    /// Creates a GET request with safe defaults (`allow_redirects = false`).
    #[must_use]
    pub fn get(url: impl Into<String>, timeout: Duration, max_bytes: usize) -> Self {
        Self {
            url: url.into(),
            method: HttpMethod::Get,
            headers: Vec::new(),
            body: None,
            timeout,
            max_bytes,
            allow_redirects: false,
        }
    }

    /// Creates a POST request with JSON body and safe defaults (`allow_redirects = false`).
    #[must_use]
    pub fn post_json(
        url: impl Into<String>,
        body: Vec<u8>,
        timeout: Duration,
        max_bytes: usize,
    ) -> Self {
        Self {
            url: url.into(),
            method: HttpMethod::Post,
            headers: vec![("Content-Type".to_owned(), "application/json".to_owned())],
            body: Some(body),
            timeout,
            max_bytes,
            allow_redirects: false,
        }
    }

    /// Appends a request header.
    #[must_use]
    pub fn with_header(mut self, name: impl Into<String>, value: impl Into<String>) -> Self {
        self.headers.push((name.into(), value.into()));
        self
    }
}

/// Raw HTTP response returned by [`HttpTransport`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HttpResponse {
    /// HTTP status code (e.g. `200`, `302`, `404`).
    pub status: u16,
    /// Response headers as `(name, value)` pairs.
    pub headers: Vec<(String, String)>,
    /// Response body bytes.
    pub body: Vec<u8>,
}

impl HttpResponse {
    /// Returns `true` for HTTP 2xx status codes.
    #[must_use]
    pub const fn is_success(&self) -> bool {
        self.status >= 200 && self.status < 300
    }

    /// Looks up the first response header matching `name` (ASCII case-insensitive).
    #[must_use]
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }

    /// Decodes the response body strictly as UTF-8 text.
    pub fn text(&self) -> T3Result<String> {
        String::from_utf8(self.body.clone())
            .map_err(|_| T3Error::Protocol("HTTP response body is not valid UTF-8".to_owned()))
    }

    /// Parses the response body as JSON.
    pub fn json<T: DeserializeOwned>(&self) -> T3Result<T> {
        serde_json::from_slice(&self.body)
            .map_err(|err| T3Error::Protocol(format!("invalid JSON HTTP response: {err}")))
    }
}

/// Pluggable HTTP transport trait used across Devin, OpenCode Go, and Hot Updater.
pub trait HttpTransport: Send + Sync {
    /// Executes an HTTP request and returns its raw response.
    fn request(&self, req: &HttpRequest) -> T3Result<HttpResponse>;
}

/// Parsed URL components with strict validation (no embedded credentials by default).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedUrl {
    /// Lowercased scheme (`http` or `https`).
    pub scheme: String,
    /// Lowercased hostname (without port).
    pub host: String,
    /// Explicit port if present.
    pub port: Option<u16>,
    /// Whether userinfo (`user:pass@`) was present in the authority.
    pub has_userinfo: bool,
    /// Path and optional query string starting with `/`.
    pub path_and_query: String,
}

impl ParsedUrl {
    /// Parses an absolute `http://` or `https://` URL.
    pub fn parse(raw: &str) -> T3Result<Self> {
        let trimmed = raw.trim();
        if trimmed.is_empty() || trimmed.bytes().any(|b| b <= 0x1F || b == 0x7F) {
            return Err(T3Error::Protocol(
                "invalid URL: control characters".to_owned(),
            ));
        }
        let Some((scheme_raw, rest)) = trimmed.split_once("://") else {
            return Err(T3Error::Protocol("invalid URL: missing scheme".to_owned()));
        };
        let scheme = scheme_raw.to_ascii_lowercase();
        if scheme != "https" && scheme != "http" {
            return Err(T3Error::Protocol(format!(
                "unsupported URL scheme: {scheme}"
            )));
        }

        // Strip fragment first.
        let before_frag = rest.split('#').next().unwrap_or(rest);
        let (authority, path_and_query) = match before_frag.find(['/', '?']) {
            Some(idx) => {
                let auth = &before_frag[..idx];
                let tail = &before_frag[idx..];
                if tail.starts_with('?') {
                    (auth, format!("/{tail}"))
                } else {
                    (auth, tail.to_owned())
                }
            }
            None => (before_frag, "/".to_owned()),
        };

        if authority.is_empty() {
            return Err(T3Error::Protocol("invalid URL: empty host".to_owned()));
        }

        let (has_userinfo, host_port) = match authority.rsplit_once('@') {
            Some((_, hp)) => (true, hp),
            None => (false, authority),
        };

        let (host, port) = if let Some(after_open) = host_port.strip_prefix('[') {
            let Some((ipv6, remainder)) = after_open.split_once(']') else {
                return Err(T3Error::Protocol(
                    "invalid URL: unclosed IPv6 host".to_owned(),
                ));
            };
            let port = if remainder.is_empty() {
                None
            } else if let Some(port_str) = remainder.strip_prefix(':') {
                let parsed = port_str
                    .parse::<u16>()
                    .map_err(|_| T3Error::Protocol("invalid URL port".to_owned()))?;
                if parsed == 0 {
                    return Err(T3Error::Protocol("invalid URL port 0".to_owned()));
                }
                Some(parsed)
            } else {
                return Err(T3Error::Protocol("invalid URL authority".to_owned()));
            };
            (format!("[{}]", ipv6.to_ascii_lowercase()), port)
        } else if let Some((h, port_str)) = host_port.rsplit_once(':') {
            let parsed = port_str
                .parse::<u16>()
                .map_err(|_| T3Error::Protocol("invalid URL port".to_owned()))?;
            if parsed == 0 {
                return Err(T3Error::Protocol("invalid URL port 0".to_owned()));
            }
            (h.to_ascii_lowercase(), Some(parsed))
        } else {
            (host_port.to_ascii_lowercase(), None)
        };

        if host.is_empty()
            || host.contains('/')
            || host.contains('\\')
            || host.contains(' ')
            || host.contains('\t')
        {
            return Err(T3Error::Protocol("invalid URL host".to_owned()));
        }

        Ok(Self {
            scheme,
            host,
            port,
            has_userinfo,
            path_and_query,
        })
    }

    /// Resolves a `Location` header relative to this URL.
    pub fn resolve_location(&self, location: &str) -> T3Result<Self> {
        let loc = location.trim();
        if loc.is_empty() || loc.bytes().any(|b| b <= 0x1F || b == 0x7F) {
            return Err(T3Error::Protocol("invalid redirect location".to_owned()));
        }
        if loc.contains("://") {
            return Self::parse(loc);
        }
        if let Some(after_slashes) = loc.strip_prefix("//") {
            return Self::parse(&format!("{}://{after_slashes}", self.scheme));
        }
        let origin = self.origin();
        if loc.starts_with('/') {
            return Self::parse(&format!("{origin}{loc}"));
        }
        let base_path = self.path_and_query.split('?').next().unwrap_or("/");
        let dir = match base_path.rfind('/') {
            Some(idx) => &base_path[..=idx],
            None => "/",
        };
        Self::parse(&format!("{origin}{dir}{loc}"))
    }

    /// Returns the URL origin (`scheme://host[:port]`), omitting default ports.
    #[must_use]
    pub fn origin(&self) -> String {
        let default_port = if self.scheme == "https" { 443 } else { 80 };
        match self.port {
            Some(p) if p != default_port => format!("{}://{}:{p}", self.scheme, self.host),
            _ => format!("{}://{}", self.scheme, self.host),
        }
    }

    /// Returns the reconstructed full URL string.
    #[must_use]
    pub fn to_url_string(&self) -> String {
        format!("{}{}", self.origin(), self.path_and_query)
    }
}

/// Prepared `curl` CLI invocation with strictly separated static argv and stdin config.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CurlInvocation {
    /// Static CLI arguments — never contains URLs, tokens, headers, or request bodies.
    pub args: Vec<String>,
    /// Configuration payload written to `curl`'s stdin (`--config -`).
    pub stdin_config: Vec<u8>,
}

/// Escapes a string value for `curl --config -` double-quoted parameters.
fn escape_curl_quoted(raw: &str) -> T3Result<String> {
    if raw.bytes().any(|b| b == 0 || b == b'\r' || b == b'\n') {
        return Err(T3Error::Protocol(
            "curl config value contains forbidden control character".to_owned(),
        ));
    }
    let mut out = String::with_capacity(raw.len() + 2);
    out.push('"');
    for ch in raw.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\t' => out.push_str("\\t"),
            c => out.push(c),
        }
    }
    out.push('"');
    Ok(out)
}

/// Escapes a UTF-8 request body for `curl --config -` `data-raw = "..."`.
fn escape_curl_body(bytes: &[u8]) -> T3Result<String> {
    if bytes.contains(&0) {
        return Err(T3Error::Protocol(
            "curl stdin config transport does not accept NUL bytes in body".to_owned(),
        ));
    }
    let text = std::str::from_utf8(bytes)
        .map_err(|_| T3Error::Protocol("curl request body must be valid UTF-8".to_owned()))?;
    let mut out = String::with_capacity(text.len() + 2);
    out.push('"');
    for ch in text.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c => out.push(c),
        }
    }
    out.push('"');
    Ok(out)
}

/// Builds a secret-safe `curl` invocation where URL, headers, method, and body
/// are passed strictly via stdin `--config -` and never appear in `argv`.
pub fn build_curl_invocation(req: &HttpRequest) -> T3Result<CurlInvocation> {
    let parsed = ParsedUrl::parse(&req.url)?;
    if parsed.scheme != "https" || parsed.has_userinfo {
        return Err(T3Error::Protocol(
            "CurlStdinTransport requires an HTTPS URL without embedded credentials".to_owned(),
        ));
    }

    // curl treats 0 as unlimited. Preserve sub-second RPC budgets.
    let timeout_secs = req.timeout.as_millis().max(1) as f64 / 1000.0;
    let max_redirs = if req.allow_redirects { "4" } else { "0" };

    let mut args = vec![
        "-q".to_owned(),
        "--silent".to_owned(),
        "--show-error".to_owned(),
        "--include".to_owned(),
        "--proto".to_owned(),
        "=https".to_owned(),
        "--proto-redir".to_owned(),
        "=https".to_owned(),
        "--max-redirs".to_owned(),
        max_redirs.to_owned(),
        "--max-filesize".to_owned(),
        req.max_bytes.to_string(),
        "--max-time".to_owned(),
        timeout_secs.to_string(),
        "--config".to_owned(),
        "-".to_owned(),
    ];
    if req.allow_redirects {
        args.push("--location".to_owned());
    }

    let mut cfg = String::new();
    cfg.push_str("request = ");
    cfg.push_str(&escape_curl_quoted(req.method.as_str())?);
    cfg.push('\n');

    cfg.push_str("url = ");
    cfg.push_str(&escape_curl_quoted(&req.url)?);
    cfg.push('\n');

    for (name, value) in &req.headers {
        if name.trim().is_empty() || name.contains(':') {
            return Err(T3Error::Protocol(format!(
                "invalid HTTP header name: {name}"
            )));
        }
        let header_line = format!("{name}: {value}");
        cfg.push_str("header = ");
        cfg.push_str(&escape_curl_quoted(&header_line)?);
        cfg.push('\n');
    }

    if let Some(body) = &req.body {
        cfg.push_str("data-raw = ");
        cfg.push_str(&escape_curl_body(body)?);
        cfg.push('\n');
    }

    Ok(CurlInvocation {
        args,
        stdin_config: cfg.into_bytes(),
    })
}

/// Parses raw `curl --include` stdout bytes into an [`HttpResponse`].
pub fn parse_curl_include_response(raw: &[u8], max_body_bytes: usize) -> T3Result<HttpResponse> {
    let mut slice = raw;
    loop {
        let (head_bytes, rest) = split_http_head_body(slice).ok_or_else(|| {
            T3Error::Protocol(
                "malformed HTTP response from curl: missing header delimiter".to_owned(),
            )
        })?;
        let head_str = std::str::from_utf8(head_bytes).map_err(|_| {
            T3Error::Protocol("malformed HTTP response headers: invalid UTF-8".to_owned())
        })?;
        let mut lines = head_str.split('\n');
        let status_line = lines.next().map(|l| l.trim_end_matches('\r')).unwrap_or("");
        let (status, reason) = parse_status_line(status_line)?;

        // Skip intermediate 1xx responses (e.g. `HTTP/1.1 100 Continue`) and
        // upstream HTTPS proxy CONNECT tunnel preambles (e.g.
        // `HTTP/1.1 200 Connection established`).
        if (100..200).contains(&status) || is_proxy_connect_preamble(status, reason, rest) {
            slice = rest;
            continue;
        }

        let mut headers = Vec::new();
        for raw_line in lines {
            let line = raw_line.trim_end_matches('\r');
            if line.is_empty() {
                continue;
            }
            if let Some((k, v)) = line.split_once(':') {
                headers.push((k.trim().to_owned(), v.trim().to_owned()));
            }
        }

        if rest.len() > max_body_bytes {
            return Err(T3Error::Protocol(format!(
                "HTTP response body exceeds max_bytes ({} > {max_body_bytes})",
                rest.len()
            )));
        }

        return Ok(HttpResponse {
            status,
            headers,
            body: rest.to_vec(),
        });
    }
}

fn split_http_head_body(buf: &[u8]) -> Option<(&[u8], &[u8])> {
    if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
        return Some((&buf[..pos], &buf[pos + 4..]));
    }
    if let Some(pos) = buf.windows(2).position(|w| w == b"\n\n") {
        return Some((&buf[..pos], &buf[pos + 2..]));
    }
    None
}

fn is_proxy_connect_preamble(status: u16, reason: &str, rest: &[u8]) -> bool {
    if status != 200 || !rest.starts_with(b"HTTP/") {
        return false;
    }
    let low = reason.to_ascii_lowercase();
    low.contains("connection established") || low.contains("tunnel established")
}

fn parse_status_line(line: &str) -> T3Result<(u16, &str)> {
    let trimmed = line.trim_start();
    let Some((proto, after_proto)) = trimmed.split_once(char::is_whitespace) else {
        return Err(T3Error::Protocol(format!(
            "unexpected HTTP status line: {line}"
        )));
    };
    if !proto.starts_with("HTTP/") {
        return Err(T3Error::Protocol(format!(
            "unexpected HTTP status line: {line}"
        )));
    }
    let after_proto = after_proto.trim_start();
    let (code_str, reason) = match after_proto.split_once(char::is_whitespace) {
        Some((code, rest)) => (code, rest.trim()),
        None => (after_proto, ""),
    };
    let status = code_str
        .parse::<u16>()
        .map_err(|_| T3Error::Protocol(format!("invalid HTTP status code: {code_str}")))?;
    Ok((status, reason))
}

/// Proxy environment variables removed before spawning `curl` unless
/// [`CurlStdinTransport::with_allow_env_proxy`] is explicitly enabled.
pub const PROXY_ENV_VARS: [&str; 8] = [
    "http_proxy",
    "https_proxy",
    "all_proxy",
    "HTTP_PROXY",
    "HTTPS_PROXY",
    "ALL_PROXY",
    "no_proxy",
    "NO_PROXY",
];

/// Production [`HttpTransport`] backed by `curl --config -` over stdin.
///
/// Guarantees that URLs, API keys, Bearer tokens, headers, and request bodies
/// are never passed on the command line (`argv`), and strips ambient proxy
/// environment variables by default (`allow_env_proxy = false`) to match Node
/// `fetch` semantics and prevent credential headers from unexpectedly traversing
/// shell proxies.
#[derive(Debug, Clone)]
pub struct CurlStdinTransport {
    curl_bin: String,
    allow_env_proxy: bool,
}

impl Default for CurlStdinTransport {
    fn default() -> Self {
        Self::new()
    }
}

impl CurlStdinTransport {
    /// Creates a transport using `/usr/bin/curl` with ambient proxy env vars stripped.
    #[must_use]
    pub fn new() -> Self {
        Self {
            curl_bin: "/usr/bin/curl".to_owned(),
            allow_env_proxy: false,
        }
    }

    /// Creates a transport pointing to an explicit `curl` binary path with ambient
    /// proxy env vars stripped by default.
    #[must_use]
    pub fn with_binary(curl_bin: impl Into<String>) -> Self {
        Self {
            curl_bin: curl_bin.into(),
            allow_env_proxy: false,
        }
    }

    /// Controls whether ambient proxy environment variables (`http_proxy`,
    /// `https_proxy`, `all_proxy`, `no_proxy` and uppercase variants) are
    /// inherited by the `curl` subprocess (default: `false`).
    #[must_use]
    pub const fn with_allow_env_proxy(mut self, allow_env_proxy: bool) -> Self {
        self.allow_env_proxy = allow_env_proxy;
        self
    }

    /// Returns `true` if ambient proxy environment variables are allowed for `curl`.
    #[must_use]
    pub const fn allow_env_proxy(&self) -> bool {
        self.allow_env_proxy
    }

    fn build_command(&self, inv: &CurlInvocation) -> Command {
        let mut cmd = Command::new(&self.curl_bin);
        cmd.args(&inv.args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        if !self.allow_env_proxy {
            for var in PROXY_ENV_VARS {
                cmd.env_remove(var);
            }
        }
        cmd
    }
}

struct ChildGuard(Option<Child>);

impl Drop for ChildGuard {
    fn drop(&mut self) {
        if let Some(child) = self.0.as_mut() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

impl HttpTransport for CurlStdinTransport {
    fn request(&self, req: &HttpRequest) -> T3Result<HttpResponse> {
        const HEADER_HEADROOM_BYTES: usize = 64 * 1024;
        let inv = build_curl_invocation(req)?;
        let read_limit = req
            .max_bytes
            .saturating_add(HEADER_HEADROOM_BYTES)
            .saturating_add(1);
        let (status, stdout_buf, stderr_buf) = std::thread::scope(|scope| -> T3Result<_> {
            // Keep the guard inside the scope so a failed stdin write kills curl
            // before scope exit waits for either pipe reader.
            let mut guard = ChildGuard(Some(self.build_command(&inv).spawn()?));
            let missing = || T3Error::Protocol("missing curl pipe".into());
            let child = guard.0.as_mut().ok_or_else(missing)?;
            let stdout = child.stdout.take().ok_or_else(missing)?;
            let mut stderr = child.stderr.take().ok_or_else(missing)?;
            let stdout_reader = std::thread::Builder::new().spawn_scoped(scope, move || {
                let mut buf = Vec::new();
                stdout.take(read_limit as u64).read_to_end(&mut buf)?;
                Ok::<_, std::io::Error>(buf)
            })?;
            let stderr_reader = std::thread::Builder::new().spawn_scoped(scope, move || {
                let mut buf = Vec::new();
                stderr.by_ref().take(8 * 1024).read_to_end(&mut buf)?;
                // Discard excess diagnostics without closing the pipe on a live writer.
                std::io::copy(&mut stderr, &mut std::io::sink())?;
                Ok::<_, std::io::Error>(buf)
            })?;
            let mut stdin = child.stdin.take().ok_or_else(missing)?;
            stdin.write_all(&inv.stdin_config)?;
            drop(stdin);
            let reader_failed = |_| T3Error::Protocol("curl pipe reader failed".into());
            let stdout_buf = stdout_reader.join().map_err(reader_failed)??;
            if stdout_buf.len() >= read_limit {
                return Err(T3Error::Protocol(
                    "HTTP response exceeded maximum byte budget".into(),
                ));
            }
            let stderr_buf = stderr_reader.join().map_err(reader_failed)??;
            let status = child.wait()?;
            guard.0 = None;
            Ok((status, stdout_buf, stderr_buf))
        })?;
        if !status.success() {
            let err_msg = String::from_utf8_lossy(&stderr_buf).trim().to_owned();
            return Err(T3Error::Protocol(format!(
                "curl request failed (exit {:?}): {err_msg}",
                status.code()
            )));
        }
        parse_curl_include_response(&stdout_buf, req.max_bytes)
    }
}

/// In-memory mock [`HttpTransport`] for isolated, deterministic unit tests.
#[derive(Debug, Default)]
pub struct MockHttpTransport {
    responses: Mutex<VecDeque<T3Result<HttpResponse>>>,
    recorded: Mutex<Vec<HttpRequest>>,
}

impl MockHttpTransport {
    /// Creates an empty mock transport.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Enqueues a raw response result to be returned on the next call.
    pub fn push_result(&self, result: T3Result<HttpResponse>) {
        if let Ok(mut queue) = self.responses.lock() {
            queue.push_back(result);
        }
    }

    /// Enqueues an HTTP response with status, headers, and body.
    pub fn push_response(
        &self,
        status: u16,
        headers: Vec<(String, String)>,
        body: impl Into<Vec<u8>>,
    ) {
        self.push_result(Ok(HttpResponse {
            status,
            headers,
            body: body.into(),
        }));
    }

    /// Enqueues a `200 OK` JSON response.
    pub fn push_json(&self, status: u16, body: &serde_json::Value) {
        let bytes = serde_json::to_vec(body).unwrap_or_default();
        self.push_response(
            status,
            vec![("Content-Type".to_owned(), "application/json".to_owned())],
            bytes,
        );
    }

    /// Returns a snapshot of all recorded requests.
    #[must_use]
    pub fn recorded_requests(&self) -> Vec<HttpRequest> {
        self.recorded
            .lock()
            .map(|guard| guard.clone())
            .unwrap_or_default()
    }
}

impl HttpTransport for MockHttpTransport {
    fn request(&self, req: &HttpRequest) -> T3Result<HttpResponse> {
        if let Ok(mut rec) = self.recorded.lock() {
            rec.push(req.clone());
        }
        let next = self
            .responses
            .lock()
            .map_err(|_| T3Error::Other("MockHttpTransport mutex poisoned".to_owned()))?
            .pop_front();
        match next {
            Some(res) => res,
            None => Err(T3Error::Protocol(format!(
                "MockHttpTransport has no queued response for {}",
                req.url
            ))),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn curl_drains_large_stderr_and_reaps_after_stdin_error() -> T3Result<()> {
        use std::fs;
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("t3-curl-pipes-{}", std::process::id()));
        fs::create_dir(&dir)?;
        let script = dir.join("fake-curl");
        let pid_file = dir.join("pid");
        let transport = CurlStdinTransport::with_binary(script.to_string_lossy());
        fs::write(
            &script,
            r#"#!/bin/sh
cat >/dev/null
dd if=/dev/zero bs=65536 count=16 >&2 2>/dev/null || exit 1
printf 'HTTP/1.1 200 OK\r\n\r\nok'
"#,
        )?;
        fs::set_permissions(&script, fs::Permissions::from_mode(0o700))?;
        let (tx, rx) = std::sync::mpsc::channel();
        let worker = transport.clone();
        std::thread::spawn(move || {
            let _ = tx.send(worker.request(&HttpRequest::get(
                "https://example.com",
                Duration::from_secs(2),
                32,
            )));
        });
        let response = rx.recv_timeout(Duration::from_secs(3));
        fs::write(
            &script,
            r#"#!/bin/sh
echo $$ > "$(dirname "$0")/pid"
exec 0<&-
exec sleep 5
"#,
        )?;
        let result = transport.request(&HttpRequest::post_json(
            "https://example.com",
            vec![b'a'; 2 * 1024 * 1024],
            Duration::from_secs(2),
            32,
        ));
        let pid = fs::read_to_string(pid_file)?
            .trim()
            .parse::<i32>()
            .map_err(|e| T3Error::Other(e.to_string()))?;
        fs::remove_dir_all(dir)?;
        assert!(matches!(result, Err(T3Error::Io(_))));
        assert!(!crate::pid_is_alive(pid)?);
        assert_eq!(
            response.map_err(|e| T3Error::Other(e.to_string()))??.body,
            b"ok"
        );
        Ok(())
    }

    #[test]
    fn curl_preserves_subsecond_rpc_budget() -> T3Result<()> {
        let req = HttpRequest::get("https://example.org", Duration::from_millis(125), 1024);
        let inv = build_curl_invocation(&req)?;
        assert!(
            inv.args
                .windows(2)
                .any(|pair| pair == ["--max-time", "0.125"])
        );
        Ok(())
    }

    #[test]
    fn curl_invocation_never_exposes_secrets_in_argv() -> T3Result<()> {
        let secret_token = "sk-super-secret-token-99999";
        let secret_body = br#"{"metadata":{"api_key":"devin-secret-key-123"}}"#.to_vec();
        let req = HttpRequest::post_json(
            "https://server.codeium.com/exa.seat_management_pb.SeatManagementService/GetUserStatus",
            secret_body,
            Duration::from_secs(4),
            512 * 1024,
        )
        .with_header("Authorization", format!("Bearer {secret_token}"));

        let inv = build_curl_invocation(&req)?;
        assert_eq!(inv.args.first().map(String::as_str), Some("-q"));
        let argv_joined = inv.args.join(" ");
        assert!(argv_joined.contains("--proto =https"));
        assert!(argv_joined.contains("--proto-redir =https"));
        assert!(argv_joined.contains("--max-redirs 0"));
        assert!(argv_joined.contains("--max-filesize 524288"));
        assert!(argv_joined.contains("--max-time 4"));
        assert!(argv_joined.contains("--config -"));

        assert!(!argv_joined.contains(secret_token));
        assert!(!argv_joined.contains("devin-secret-key-123"));
        assert!(!argv_joined.contains("server.codeium.com"));
        assert!(!argv_joined.contains("Authorization"));

        let stdin_str = String::from_utf8(inv.stdin_config)
            .map_err(|_| T3Error::Protocol("utf8".to_owned()))?;
        assert!(stdin_str.contains(secret_token));
        assert!(stdin_str.contains("devin-secret-key-123"));
        assert!(stdin_str.contains("https://server.codeium.com/"));
        Ok(())
    }

    #[test]
    fn curl_invocation_rejects_non_https_and_header_injection() {
        let http_req = HttpRequest::get("http://example.com/a", Duration::from_secs(2), 1024);
        assert!(build_curl_invocation(&http_req).is_err());

        let injected = HttpRequest::get("https://example.com/a", Duration::from_secs(2), 1024)
            .with_header("X-Test", "ok\nurl = \"https://evil.test\"");
        assert!(build_curl_invocation(&injected).is_err());
    }

    #[test]
    fn parse_curl_include_skips_100_continue_and_enforces_max_bytes() -> T3Result<()> {
        let raw = b"HTTP/1.1 100 Continue\r\n\r\nHTTP/2 200 \r\nContent-Type: application/json\r\nX-Custom: ok\r\n\r\n{\"ok\":true}";
        let resp = parse_curl_include_response(raw, 1024)?;
        assert_eq!(resp.status, 200);
        assert_eq!(resp.header("x-custom"), Some("ok"));
        assert_eq!(resp.body, br#"{"ok":true}"#);

        let too_big = parse_curl_include_response(raw, 4);
        assert!(too_big.is_err());
        Ok(())
    }

    #[test]
    fn parse_curl_include_strips_single_and_chained_proxy_connect_headers() -> T3Result<()> {
        let single_proxy = concat!(
            "HTTP/1.1 200 Connection established\r\n",
            "Proxy-Agent: CorporateProxy/1.0\r\n\r\n",
            "HTTP/2 200 \r\n",
            "Content-Type: application/json\r\n",
            "X-Origin: upstream\r\n\r\n",
            "{\"status\":\"ok\"}"
        );
        let resp = parse_curl_include_response(single_proxy.as_bytes(), 1024)?;
        assert_eq!(resp.status, 200);
        assert_eq!(resp.header("x-origin"), Some("upstream"));
        assert_eq!(resp.header("proxy-agent"), None);
        assert_eq!(resp.body, br#"{"status":"ok"}"#);

        let chained = concat!(
            "HTTP/1.0 200 Connection Established\r\n\r\n",
            "HTTP/1.1 200 Tunnel established\r\nProxy-Hop: 2\r\n\r\n",
            "HTTP/1.1 100 Continue\r\n\r\n",
            "HTTP/1.1 404 Not Found\r\nX-Final: yes\r\n\r\nnot-found"
        );
        let resp2 = parse_curl_include_response(chained.as_bytes(), 1024)?;
        assert_eq!(resp2.status, 404);
        assert_eq!(resp2.header("x-final"), Some("yes"));
        assert_eq!(resp2.header("proxy-hop"), None);
        assert_eq!(resp2.body, b"not-found");

        // Regular 200 OK whose body starts with "HTTP/" must NOT be stripped.
        let regular_body =
            b"HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\n\r\nHTTP/1.1 500 Fake\r\n\r\nbody";
        let resp3 = parse_curl_include_response(regular_body, 1024)?;
        assert_eq!(resp3.status, 200);
        assert_eq!(resp3.body, b"HTTP/1.1 500 Fake\r\n\r\nbody");
        Ok(())
    }

    #[test]
    fn curl_transport_scrubs_proxy_env_vars_by_default_and_allows_opt_in() -> T3Result<()> {
        let req = HttpRequest::get(
            "https://example.com/status",
            Duration::from_secs(3),
            64 * 1024,
        );

        // Child branch: runs with all 8 proxy env vars set in the process environment.
        #[cfg(unix)]
        if let Some(script_os) = std::env::var_os("T3_CURL_PROXY_TEST_SCRIPT") {
            let script = script_os.to_string_lossy().into_owned();
            let scrubbed_transport = CurlStdinTransport::with_binary(&script);
            assert!(!scrubbed_transport.allow_env_proxy());
            let scrubbed_resp = scrubbed_transport.request(&req)?;
            assert_eq!(scrubbed_resp.status, 200);
            let scrubbed_body = scrubbed_resp.text()?;
            for var in PROXY_ENV_VARS {
                let expected_line = format!("{var}=");
                assert!(
                    scrubbed_body.lines().any(|line| line == expected_line),
                    "expected {var} to be scrubbed, got:\n{scrubbed_body}"
                );
            }

            let passthrough_transport =
                CurlStdinTransport::with_binary(&script).with_allow_env_proxy(true);
            assert!(passthrough_transport.allow_env_proxy());
            let passthrough_resp = passthrough_transport.request(&req)?;
            assert_eq!(passthrough_resp.status, 200);
            let passthrough_body = passthrough_resp.text()?;
            for var in PROXY_ENV_VARS {
                let expected_line = format!("{var}=proxy-val-{var}");
                assert!(
                    passthrough_body.lines().any(|line| line == expected_line),
                    "expected {var} to pass through when allow_env_proxy=true, got:\n{passthrough_body}"
                );
            }
            return Ok(());
        }

        let inv = build_curl_invocation(&req)?;

        // Default transport strips all 8 proxy env vars from the constructed Command.
        let default_transport = CurlStdinTransport::new();
        assert!(!default_transport.allow_env_proxy());
        assert!(!CurlStdinTransport::default().allow_env_proxy());
        let scrubbed_envs: std::collections::HashMap<String, Option<String>> = default_transport
            .build_command(&inv)
            .get_envs()
            .map(|(k, v)| {
                (
                    k.to_string_lossy().into_owned(),
                    v.map(|val| val.to_string_lossy().into_owned()),
                )
            })
            .collect();
        for var in PROXY_ENV_VARS {
            assert_eq!(
                scrubbed_envs.get(var),
                Some(&None),
                "expected default CurlStdinTransport to env_remove({var})"
            );
        }

        // Opt-in transport preserves ambient proxy env vars.
        let opt_in_transport = CurlStdinTransport::new().with_allow_env_proxy(true);
        assert!(opt_in_transport.allow_env_proxy());
        let opt_in_envs: std::collections::HashMap<String, Option<String>> = opt_in_transport
            .build_command(&inv)
            .get_envs()
            .map(|(k, v)| {
                (
                    k.to_string_lossy().into_owned(),
                    v.map(|val| val.to_string_lossy().into_owned()),
                )
            })
            .collect();
        for var in PROXY_ENV_VARS {
            assert!(
                !opt_in_envs.contains_key(var),
                "expected opt-in CurlStdinTransport not to scrub {var}"
            );
        }

        // End-to-end spawn verification with a fake curl script on Unix.
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            use std::time::{SystemTime, UNIX_EPOCH};

            let nanos = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_or(0, |d| d.as_nanos());
            let dir = std::env::temp_dir()
                .join(format!("t3-ctrl-proxy-test-{}-{nanos}", std::process::id()));
            std::fs::create_dir_all(&dir)?;
            let script_path = dir.join("fake-curl.sh");
            let script_body = concat!(
                "#!/bin/sh\n",
                "cat >/dev/null\n",
                "printf 'HTTP/1.1 200 OK\\r\\nContent-Type: text/plain\\r\\n\\r\\n'\n",
                "printf 'http_proxy=%s\\n' \"$http_proxy\"\n",
                "printf 'https_proxy=%s\\n' \"$https_proxy\"\n",
                "printf 'all_proxy=%s\\n' \"$all_proxy\"\n",
                "printf 'HTTP_PROXY=%s\\n' \"$HTTP_PROXY\"\n",
                "printf 'HTTPS_PROXY=%s\\n' \"$HTTPS_PROXY\"\n",
                "printf 'ALL_PROXY=%s\\n' \"$ALL_PROXY\"\n",
                "printf 'no_proxy=%s\\n' \"$no_proxy\"\n",
                "printf 'NO_PROXY=%s\\n' \"$NO_PROXY\"\n",
            );
            std::fs::write(&script_path, script_body)?;
            std::fs::set_permissions(&script_path, std::fs::Permissions::from_mode(0o700))?;

            let exe = std::env::current_exe()?;
            let mut cmd = Command::new(exe);
            cmd.args([
                "--exact",
                "http_transport::tests::curl_transport_scrubs_proxy_env_vars_by_default_and_allows_opt_in",
                "--nocapture",
            ])
            .env("T3_CURL_PROXY_TEST_SCRIPT", &script_path);
            for var in PROXY_ENV_VARS {
                cmd.env(var, format!("proxy-val-{var}"));
            }
            let child_out = cmd.output()?;
            let _ = std::fs::remove_dir_all(&dir);

            let stdout = String::from_utf8_lossy(&child_out.stdout);
            let stderr = String::from_utf8_lossy(&child_out.stderr);
            assert!(
                child_out.status.success(),
                "child proxy test failed:\nstdout:\n{stdout}\nstderr:\n{stderr}"
            );
            assert!(
                stdout.contains("1 passed"),
                "expected child test to run 1 test, stdout:\n{stdout}"
            );
        }

        Ok(())
    }
}
