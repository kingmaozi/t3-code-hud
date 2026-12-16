//! Fixed loopback destination, no DNS, redirects, proxy or caller-supplied headers.
use super::{Result, Value};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::time::{Duration, Instant};

const MAX: usize = 512 * 1024;
const BAD: &str = "INVALID_RESPONSE";

pub(super) fn address(url: &str) -> Result<(SocketAddr, &str)> {
    const INVALID: &str = "INVALID_BASE_URL";
    let base = url.strip_prefix("http://").ok_or(INVALID)?;
    let (authority, prefix) = base.split_at(base.find('/').unwrap_or(base.len()));
    if prefix.len() > 2048
        || prefix.contains("..")
        || prefix.contains("//")
        || !prefix
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"/-._~".contains(&c))
    {
        return Err(INVALID);
    }
    let prefix = prefix.trim_end_matches('/');
    let (host, port) = if authority.ends_with(']') || !authority.contains(':') {
        (authority, 80)
    } else {
        let (host, port) = authority.rsplit_once(':').ok_or(INVALID)?;
        if !port.bytes().all(|c| c.is_ascii_digit()) {
            return Err(INVALID);
        }
        (host, port.parse::<u16>().map_err(|_| INVALID)?)
    };
    if port == 0 {
        return Err(INVALID);
    }
    match host {
        "127.0.0.1" | "localhost" => Ok((([127, 0, 0, 1], port).into(), prefix)),
        "[::1]" => Ok(((std::net::Ipv6Addr::LOCALHOST, port).into(), prefix)),
        _ => Err(INVALID),
    }
}

fn io_error(e: io::Error) -> &'static str {
    match e.kind() {
        io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock => "GATEWAY_TIMEOUT",
        _ => "GATEWAY_IO",
    }
}

struct TimedStream(TcpStream, Instant);
impl TimedStream {
    fn remaining(&self) -> io::Result<Duration> {
        self.1
            .checked_duration_since(Instant::now())
            .filter(|d| !d.is_zero())
            .ok_or(io::ErrorKind::TimedOut.into())
    }
}
impl Read for TimedStream {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.0.set_read_timeout(Some(self.remaining()?))?;
        self.0.read(buf)
    }
}

pub(super) fn get(
    url: &str,
    suffix: &str,
    token: &str,
    key: &str,
    timeout: Duration,
) -> Result<Value> {
    request(url, suffix, token, key, None, timeout)
}

pub(super) fn post(url: &str, suffix: &str, token: &str, key: &str, body: &Value) -> Result<Value> {
    request(url, suffix, token, key, Some(body), Duration::from_secs(12))
}

fn request(
    url: &str,
    suffix: &str,
    token: &str,
    key: &str,
    body: Option<&Value>,
    timeout: Duration,
) -> Result<Value> {
    let (addr, prefix) = address(url)?;
    let (method, connect_timeout) = match (body, suffix) {
        (None, "/v1/models" | "/api/tags") => ("GET", Duration::from_millis(800)),
        (Some(_), "/v1/messages" | "/api/chat") => ("POST", Duration::from_secs(2)),
        _ => return Err("INVALID_PATH"),
    };
    let auth = if !token.is_empty() {
        format!("Authorization: Bearer {token}")
    } else if !key.is_empty() {
        format!("x-api-key: {key}")
    } else {
        String::new()
    };
    if auth.bytes().any(|b| !(32..=126).contains(&b)) {
        return Err("INVALID_GATEWAY_SETTINGS");
    }
    let mut request =
        format!("{method} {prefix}{suffix} HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\n");
    if suffix.starts_with("/v1/") {
        request.push_str("anthropic-version: 2023-06-01\r\n");
    }
    if !auth.is_empty() {
        request.push_str(&auth);
        request.push_str("\r\n");
    }
    if let Some(body) = body {
        let json = body.to_string();
        request.push_str(&format!(
            "Content-Type: application/json\r\nContent-Length: {}\r\n\r\n{json}",
            json.len()
        ));
    } else {
        request.push_str("\r\n");
    }
    let deadline = Instant::now() + timeout;
    let stream =
        TcpStream::connect_timeout(&addr, connect_timeout.min(timeout)).map_err(io_error)?;
    let mut stream = TimedStream(stream, deadline);
    let mut bytes = request.as_bytes();
    while !bytes.is_empty() {
        stream
            .0
            .set_write_timeout(Some(stream.remaining().map_err(io_error)?))
            .map_err(io_error)?;
        let n = stream.0.write(bytes).map_err(io_error)?;
        if n == 0 {
            return Err("GATEWAY_IO");
        }
        bytes = &bytes[n..];
    }
    let data = response(&mut BufReader::new(stream))?;
    serde_json::from_slice(&data).map_err(|_| BAD)
}

fn line(reader: &mut impl BufRead, budget: &mut usize) -> Result<String> {
    let mut s = String::new();
    let n = reader
        .take(*budget as u64)
        .read_line(&mut s)
        .map_err(io_error)?;
    *budget -= n;
    if !s.ends_with("\r\n") {
        return Err(BAD);
    }
    s.truncate(n - 2);
    Ok(s)
}

pub(super) fn response(reader: &mut impl BufRead) -> Result<Vec<u8>> {
    let mut budget = 16384;
    let status = line(reader, &mut budget)?;
    let mut parts = status.split_ascii_whitespace();
    if !matches!(parts.next(), Some("HTTP/1.1" | "HTTP/1.0")) {
        return Err(BAD);
    }
    let code = parts
        .next()
        .and_then(|s| s.parse::<u16>().ok())
        .ok_or(BAD)?;
    if !(200..300).contains(&code) {
        return Err("GATEWAY_HTTP");
    }
    let mut len = None;
    let mut chunked = false;
    loop {
        let s = line(reader, &mut budget)?;
        if s.is_empty() {
            break;
        }
        let (name, val) = s.split_once(':').ok_or(BAD)?;
        match name.to_ascii_lowercase().as_str() {
            "content-length" if len.is_none() && !chunked => {
                len = Some(val.trim().parse::<usize>().map_err(|_| BAD)?)
            }
            "transfer-encoding"
                if !chunked && len.is_none() && val.trim().eq_ignore_ascii_case("chunked") =>
            {
                chunked = true
            }
            "content-length" | "transfer-encoding" => return Err(BAD),
            _ => {}
        }
    }
    let mut data = Vec::new();
    if chunked {
        let mut framing = MAX * 6;
        loop {
            let header = line(reader, &mut framing)?;
            let size = usize::from_str_radix(header.split(';').next().ok_or(BAD)?.trim(), 16)
                .map_err(|_| BAD)?;
            if size == 0 {
                while !line(reader, &mut budget)?.is_empty() {}
                break;
            }
            let offset = data.len();
            if size > MAX - offset {
                return Err("RESPONSE_TOO_LARGE");
            }
            data.resize(offset + size, 0);
            reader.read_exact(&mut data[offset..]).map_err(io_error)?;
            if !line(reader, &mut framing)?.is_empty() {
                return Err(BAD);
            }
        }
    } else if let Some(size) = len {
        if size > MAX {
            return Err("RESPONSE_TOO_LARGE");
        }
        data.resize(size, 0);
        reader.read_exact(&mut data).map_err(io_error)?;
    } else {
        reader
            .take(MAX as u64 + 1)
            .read_to_end(&mut data)
            .map_err(io_error)?;
        if data.len() > MAX {
            return Err("RESPONSE_TOO_LARGE");
        }
    }
    Ok(data)
}
