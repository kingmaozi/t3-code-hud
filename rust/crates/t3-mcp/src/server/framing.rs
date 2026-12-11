//! Dual-dialect MCP stdio wire framing (`Content-Length` headers and newline-delimited JSON)
//! with strict size caps and `poll`-backed body read timeouts.

use std::io::{self, BufRead, Read, Write};
use std::time::{Duration, Instant};
use t3_core::{T3Error, T3Result};
use t3_protocol::mcp::JsonRpcResponse;

#[cfg(unix)]
use std::os::unix::io::AsRawFd;

/// Maximum incoming frame payload size (4 MiB) to defend against OOM attacks.
pub const MAX_FRAME_BYTES: usize = 4 * 1024 * 1024;

/// Default total deadline for reading a `Content-Length` frame body after headers arrive.
pub const DEFAULT_FRAME_BODY_TIMEOUT: Duration = Duration::from_secs(10);

/// Maximum bytes accepted across all headers of a single framed message.
const MAX_HEADER_BYTES: usize = 16 * 1024;

/// Maximum header lines accepted for a single framed message.
const MAX_HEADER_LINES: usize = 32;

/// Framing dialect observed on an incoming stdio message.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FrameMode {
    /// Newline-delimited JSON (`{...}\n`).
    Newline,
    /// LSP/MCP HTTP-style header framing (`Content-Length: N\r\n\r\n<body>`).
    ContentLength,
}

fn read_line_bounded<R: BufRead>(reader: &mut R, max_bytes: usize) -> T3Result<Option<Vec<u8>>> {
    let mut buf = Vec::new();
    loop {
        let available = reader.fill_buf()?;
        if available.is_empty() {
            return if buf.is_empty() {
                Ok(None)
            } else {
                Ok(Some(buf))
            };
        }
        if let Some(pos) = available.iter().position(|&b| b == b'\n') {
            let take = pos + 1;
            if buf.len().saturating_add(take) > max_bytes {
                return Err(T3Error::Protocol(format!(
                    "incoming frame exceeds maximum size of {max_bytes} bytes"
                )));
            }
            buf.extend_from_slice(&available[..take]);
            reader.consume(take);
            return Ok(Some(buf));
        }
        let len = available.len();
        if buf.len().saturating_add(len) > max_bytes {
            return Err(T3Error::Protocol(format!(
                "incoming frame exceeds maximum size of {max_bytes} bytes"
            )));
        }
        buf.extend_from_slice(available);
        reader.consume(len);
    }
}

fn looks_like_mcp_header(line: &str) -> bool {
    let Some((name, _value)) = line.split_once(':') else {
        return false;
    };
    let name = name.trim();
    name.eq_ignore_ascii_case("content-length") || name.eq_ignore_ascii_case("content-type")
}

fn parse_content_length_headers<F>(
    first_line: Vec<u8>,
    max_frame_bytes: usize,
    mut read_next_line: F,
) -> T3Result<Option<usize>>
where
    F: FnMut(usize) -> T3Result<Option<Vec<u8>>>,
{
    let first_str = std::str::from_utf8(&first_line)
        .map_err(|err| T3Error::Protocol(format!("non-UTF-8 frame line: {err}")))?;
    let trimmed_first = first_str.trim();

    if !looks_like_mcp_header(trimmed_first) {
        return Ok(None);
    }

    let mut content_length: Option<usize> = None;
    let mut header_bytes = first_line.len();
    let mut header_lines: usize = 1;
    let mut current = trimmed_first.to_owned();

    loop {
        if let Some((name, val)) = current.split_once(':')
            && name.trim().eq_ignore_ascii_case("content-length")
        {
            let parsed = val
                .trim()
                .parse::<usize>()
                .map_err(|_| T3Error::Protocol(format!("invalid Content-Length header: {val}")))?;
            if let Some(prev) = content_length
                && prev != parsed
            {
                return Err(T3Error::Protocol(
                    "conflicting duplicate Content-Length headers".to_owned(),
                ));
            }
            content_length = Some(parsed);
        }

        let Some(next_raw) = read_next_line(MAX_HEADER_BYTES)? else {
            return Err(T3Error::Protocol(
                "unexpected EOF while reading MCP frame headers".to_owned(),
            ));
        };
        header_bytes = header_bytes.saturating_add(next_raw.len());
        header_lines = header_lines.saturating_add(1);
        if header_bytes > MAX_HEADER_BYTES || header_lines > MAX_HEADER_LINES {
            return Err(T3Error::Protocol(
                "MCP frame header block exceeds safety limit".to_owned(),
            ));
        }

        let next_str = std::str::from_utf8(&next_raw)
            .map_err(|err| T3Error::Protocol(format!("non-UTF-8 MCP header: {err}")))?;
        let trimmed = next_str.trim();
        if trimmed.is_empty() {
            break;
        }
        current = trimmed.to_owned();
    }

    let Some(len) = content_length else {
        return Err(T3Error::Protocol(
            "missing Content-Length header in framed MCP message".to_owned(),
        ));
    };
    if len > max_frame_bytes {
        return Err(T3Error::Protocol(format!(
            "framed MCP payload ({len} bytes) exceeds maximum limit ({max_frame_bytes} bytes)"
        )));
    }
    Ok(Some(len))
}

fn read_exact_with_deadline<R: Read>(
    reader: &mut R,
    buf: &mut [u8],
    timeout: Duration,
) -> T3Result<()> {
    let deadline = Instant::now() + timeout;
    let mut read_total = 0usize;
    while read_total < buf.len() {
        if Instant::now() >= deadline {
            return Err(T3Error::Protocol(
                "timed out reading Content-Length MCP frame body".to_owned(),
            ));
        }
        match reader.read(&mut buf[read_total..]) {
            Ok(0) => {
                return Err(T3Error::Io(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "unexpected EOF while reading Content-Length MCP frame body",
                )));
            }
            Ok(n) => {
                read_total = read_total.saturating_add(n);
                if read_total < buf.len() && Instant::now() >= deadline {
                    return Err(T3Error::Protocol(
                        "timed out reading Content-Length MCP frame body".to_owned(),
                    ));
                }
            }
            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
            Err(err) => return Err(T3Error::Io(err)),
        }
    }
    Ok(())
}

/// Reads a single JSON-RPC frame from `reader`, auto-detecting `Content-Length`
/// headers versus newline-delimited JSON while enforcing `max_frame_bytes` and
/// [`DEFAULT_FRAME_BODY_TIMEOUT`].
pub fn read_frame<R: BufRead>(
    reader: &mut R,
    max_frame_bytes: usize,
) -> T3Result<Option<(Vec<u8>, FrameMode)>> {
    read_frame_with_timeout(reader, max_frame_bytes, DEFAULT_FRAME_BODY_TIMEOUT)
}

/// Reads a single JSON-RPC frame from `reader` with an explicit `Content-Length`
/// body read timeout.
pub fn read_frame_with_timeout<R: BufRead>(
    reader: &mut R,
    max_frame_bytes: usize,
    body_timeout: Duration,
) -> T3Result<Option<(Vec<u8>, FrameMode)>> {
    let first_line = loop {
        let Some(raw_line) = read_line_bounded(reader, max_frame_bytes)? else {
            return Ok(None);
        };
        if !raw_line.iter().all(u8::is_ascii_whitespace) {
            break raw_line;
        }
    };

    let Some(len) = parse_content_length_headers(first_line.clone(), max_frame_bytes, |limit| {
        read_line_bounded(reader, limit)
    })?
    else {
        let trimmed = std::str::from_utf8(&first_line)
            .map_err(|err| T3Error::Protocol(format!("non-UTF-8 frame line: {err}")))?
            .trim();
        return Ok(Some((trimmed.as_bytes().to_vec(), FrameMode::Newline)));
    };

    let mut body = vec![0_u8; len];
    read_exact_with_deadline(reader, &mut body, body_timeout)?;
    Ok(Some((body, FrameMode::ContentLength)))
}

#[cfg(unix)]
pub(super) struct FdFrameReader<R: Read + AsRawFd> {
    inner: R,
    buf: Vec<u8>,
    pos: usize,
    filled: usize,
}

#[cfg(unix)]
impl<R: Read + AsRawFd> FdFrameReader<R> {
    pub(super) fn new(inner: R) -> Self {
        Self {
            inner,
            buf: vec![0_u8; 8192],
            pos: 0,
            filled: 0,
        }
    }

    fn buffered(&self) -> &[u8] {
        &self.buf[self.pos..self.filled]
    }

    fn consume(&mut self, amt: usize) {
        self.pos = (self.pos + amt).min(self.filled);
        if self.pos == self.filled {
            self.pos = 0;
            self.filled = 0;
        }
    }

    fn fill_buf_blocking(&mut self) -> T3Result<&[u8]> {
        if self.pos >= self.filled {
            self.pos = 0;
            self.filled = 0;
            loop {
                match self.inner.read(&mut self.buf) {
                    Ok(n) => {
                        self.filled = n;
                        break;
                    }
                    Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
                    Err(err) => return Err(T3Error::Io(err)),
                }
            }
        }
        Ok(self.buffered())
    }

    fn read_line_bounded(&mut self, max_bytes: usize) -> T3Result<Option<Vec<u8>>> {
        let mut out = Vec::new();
        loop {
            let available = self.fill_buf_blocking()?;
            if available.is_empty() {
                return if out.is_empty() {
                    Ok(None)
                } else {
                    Ok(Some(out))
                };
            }
            if let Some(pos) = available.iter().position(|&b| b == b'\n') {
                let take = pos + 1;
                if out.len().saturating_add(take) > max_bytes {
                    return Err(T3Error::Protocol(format!(
                        "incoming frame exceeds maximum size of {max_bytes} bytes"
                    )));
                }
                out.extend_from_slice(&available[..take]);
                self.consume(take);
                return Ok(Some(out));
            }
            let len = available.len();
            if out.len().saturating_add(len) > max_bytes {
                return Err(T3Error::Protocol(format!(
                    "incoming frame exceeds maximum size of {max_bytes} bytes"
                )));
            }
            out.extend_from_slice(available);
            self.consume(len);
        }
    }

    fn read_exact_with_poll_deadline(
        &mut self,
        dest: &mut [u8],
        timeout: Duration,
    ) -> T3Result<()> {
        let deadline = Instant::now() + timeout;
        let mut written = 0usize;

        // First drain any already-buffered bytes that arrived alongside the headers.
        let buffered_len = self.buffered().len();
        if buffered_len > 0 {
            let take = buffered_len.min(dest.len());
            dest[..take].copy_from_slice(&self.buffered()[..take]);
            self.consume(take);
            written = take;
        }

        let fd = self.inner.as_raw_fd();
        while written < dest.len() {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Err(T3Error::Protocol(
                    "timed out reading Content-Length MCP frame body".to_owned(),
                ));
            }

            let timeout_ms =
                i32::try_from(remaining.as_millis().clamp(1, i32::MAX as u128)).unwrap_or(i32::MAX);
            let mut pfd = libc::pollfd {
                fd,
                events: libc::POLLIN,
                revents: 0,
            };

            // SAFETY: `pfd` is a valid mutable `libc::pollfd` pointing to a live fd owned
            // by `self.inner`, and `nfds == 1`.
            let rc = unsafe { libc::poll(&mut pfd, 1, timeout_ms) };
            if rc == 0 {
                return Err(T3Error::Protocol(
                    "timed out reading Content-Length MCP frame body".to_owned(),
                ));
            }
            if rc < 0 {
                let err = io::Error::last_os_error();
                if err.raw_os_error() == Some(libc::EINTR) {
                    continue;
                }
                return Err(T3Error::Io(err));
            }

            match self.inner.read(&mut dest[written..]) {
                Ok(0) => {
                    return Err(T3Error::Io(io::Error::new(
                        io::ErrorKind::UnexpectedEof,
                        "unexpected EOF while reading Content-Length MCP frame body",
                    )));
                }
                Ok(n) => {
                    written = written.saturating_add(n);
                }
                Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
                Err(err) => return Err(T3Error::Io(err)),
            }
        }
        Ok(())
    }
}

#[cfg(unix)]
pub(super) fn read_frame_with_fd_timeout<R: Read + AsRawFd>(
    reader: &mut FdFrameReader<R>,
    max_frame_bytes: usize,
    body_timeout: Duration,
) -> T3Result<Option<(Vec<u8>, FrameMode)>> {
    let first_line = loop {
        let Some(raw_line) = reader.read_line_bounded(max_frame_bytes)? else {
            return Ok(None);
        };
        if !raw_line.iter().all(u8::is_ascii_whitespace) {
            break raw_line;
        }
    };

    let Some(len) = parse_content_length_headers(first_line.clone(), max_frame_bytes, |limit| {
        reader.read_line_bounded(limit)
    })?
    else {
        let trimmed = std::str::from_utf8(&first_line)
            .map_err(|err| T3Error::Protocol(format!("non-UTF-8 frame line: {err}")))?
            .trim();
        return Ok(Some((trimmed.as_bytes().to_vec(), FrameMode::Newline)));
    };

    let mut body = vec![0_u8; len];
    reader.read_exact_with_poll_deadline(&mut body, body_timeout)?;
    Ok(Some((body, FrameMode::ContentLength)))
}

/// Writes a [`JsonRpcResponse`] using the matching wire [`FrameMode`].
pub fn write_frame<W: Write>(
    writer: &mut W,
    response: &JsonRpcResponse,
    mode: FrameMode,
) -> T3Result<()> {
    let body = serde_json::to_string(response)
        .map_err(|err| T3Error::Protocol(format!("failed to serialize response: {err}")))?;
    match mode {
        FrameMode::ContentLength => {
            write!(writer, "Content-Length: {}\r\n\r\n{body}", body.len())?;
        }
        FrameMode::Newline => {
            writer.write_all(body.as_bytes())?;
            writer.write_all(b"\n")?;
        }
    }
    writer.flush()?;
    Ok(())
}
