//! Cryptographic token generation, constant-time token comparison, and strict
//! Origin / CORS allowlist validation for `t3-daemon`.

use std::hint::black_box;
use t3_core::T3Result;

#[cfg(not(unix))]
use t3_core::T3Error;

#[cfg(unix)]
use std::fs::File;
#[cfg(unix)]
use std::io::Read;

/// Length of the hex-encoded HUD bridge authentication token (32 random bytes = 64 hex chars).
pub const TOKEN_HEX_LEN: usize = 64;

/// Exact desktop Electron / T3 Code custom-scheme origins permitted by the daemon.
pub const EXACT_T3_ORIGINS: [&str; 2] = ["t3code://app", "t3code-dev://app"];

/// Generates a 64-character lowercase hexadecimal token from 32 OS CSPRNG bytes
/// (`/dev/urandom` on Unix). Never falls back to wall-clock or weak PRNG seeds.
pub fn generate_token() -> T3Result<String> {
    #[cfg(unix)]
    {
        let mut bytes = [0u8; 32];
        let mut urandom = File::open("/dev/urandom")?;
        urandom.read_exact(&mut bytes)?;
        Ok(hex_encode_lower(&bytes))
    }
    #[cfg(not(unix))]
    {
        Err(T3Error::Other(
            "cryptographic token generation requires Unix /dev/urandom".to_owned(),
        ))
    }
}

/// Encodes `bytes` into a lowercase hexadecimal string without heap allocations beyond the output.
#[must_use]
pub fn hex_encode_lower(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(char::from(HEX[usize::from(b >> 4)]));
        out.push(char::from(HEX[usize::from(b & 0x0f)]));
    }
    out
}

/// Constant-time byte-slice equality comparison preventing timing side-channels
/// on `X-T3-Hud-Token` verification.
#[must_use]
pub fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    let mut diff = (a.len() ^ b.len()) as u64;
    let max_len = a.len().max(b.len());
    for idx in 0..max_len {
        let lhs = a.get(idx).copied().unwrap_or(0);
        let rhs = b.get(idx).copied().unwrap_or(0);
        diff |= u64::from(black_box(lhs ^ rhs));
    }
    black_box(diff) == 0
}

/// Validates a caller-provided `X-T3-Hud-Token` header value against the daemon token
/// using [`constant_time_eq`].
#[must_use]
pub fn verify_token(provided: Option<&str>, expected: &str) -> bool {
    if expected.is_empty() {
        return false;
    }
    let Some(candidate) = provided else {
        return false;
    };
    constant_time_eq(candidate.as_bytes(), expected.as_bytes())
}

/// Validates and returns an exact T3 desktop custom-scheme origin (`t3code://app` or
/// `t3code-dev://app`).
#[must_use]
pub fn normalize_desktop_origin(value: Option<&str>) -> Option<String> {
    let raw = value?;
    if EXACT_T3_ORIGINS.contains(&raw) {
        Some(raw.to_owned())
    } else {
        None
    }
}

/// Strictly validates a loopback HTTP origin with an explicit port:
/// - `http://127.0.0.1:<port>`
/// - `http://localhost:<port>`
/// - `http://[::1]:<port>`
///
/// Rejects missing ports, port `0`, leading-zero ports, paths, queries, fragments,
/// credentials, control characters, and any non-loopback host or non-`http://` scheme.
#[must_use]
pub fn normalize_loopback_origin(value: Option<&str>) -> Option<String> {
    let raw = value?;
    if raw.is_empty()
        || raw
            .bytes()
            .any(|b| b <= 0x20 || b == 0x7f || b == b'\r' || b == b'\n')
    {
        return None;
    }
    let rest = raw.strip_prefix("http://")?;
    if rest.contains('/') || rest.contains('?') || rest.contains('#') || rest.contains('@') {
        return None;
    }

    let (host, port_str) = if let Some(after_ipv6) = rest.strip_prefix("[::1]:") {
        ("[::1]", after_ipv6)
    } else if let Some(after_v4) = rest.strip_prefix("127.0.0.1:") {
        ("127.0.0.1", after_v4)
    } else {
        let after_local = rest.strip_prefix("localhost:")?;
        ("localhost", after_local)
    };

    if port_str.is_empty()
        || port_str.starts_with('0')
        || !port_str.bytes().all(|b| b.is_ascii_digit())
    {
        return None;
    }
    let port: u16 = port_str.parse().ok()?;
    if port == 0 {
        return None;
    }

    Some(format!("http://{host}:{port}"))
}

/// Mutable origin allowlist shared across HTTP/SSE requests and updated by `POST /reload`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct OriginPolicy {
    desktop_origin: Option<String>,
    loopback_origin: Option<String>,
}

impl OriginPolicy {
    /// Creates an origin policy from optional desktop and loopback origins.
    /// Invalid values are ignored (normalized to `None`).
    #[must_use]
    pub fn new(desktop_origin: Option<&str>, loopback_origin: Option<&str>) -> Self {
        Self {
            desktop_origin: normalize_desktop_origin(desktop_origin),
            loopback_origin: normalize_loopback_origin(loopback_origin),
        }
    }

    /// Returns the explicit configured desktop origin, if any.
    #[must_use]
    pub fn desktop_origin(&self) -> Option<&str> {
        self.desktop_origin.as_deref()
    }

    /// Returns the explicit configured loopback origin, if any.
    #[must_use]
    pub fn loopback_origin(&self) -> Option<&str> {
        self.loopback_origin.as_deref()
    }

    /// Mirrors `strippedDesktopOrigin()` in `src/hub-bridge.cjs`:
    /// returns configured `desktop_origin`, or `None` when a `loopback_origin` is active,
    /// otherwise defaults to `"t3code://app"`.
    #[must_use]
    pub fn stripped_desktop_origin(&self) -> Option<&str> {
        if let Some(desktop) = self.desktop_origin.as_deref() {
            Some(desktop)
        } else if self.loopback_origin.is_some() {
            None
        } else {
            Some("t3code://app")
        }
    }

    /// Checks whether a caller-sent `Origin` header is permitted by the strict allowlist.
    #[must_use]
    pub fn allowed_origin(&self, origin: &str) -> Option<String> {
        if origin.is_empty() || origin == "null" {
            return None;
        }
        if EXACT_T3_ORIGINS.contains(&origin) {
            return Some(origin.to_owned());
        }
        if self.loopback_origin.as_deref() == Some(origin) {
            return Some(origin.to_owned());
        }
        None
    }

    /// Computes the `Access-Control-Allow-Origin` header for a request given its optional `Origin`.
    #[must_use]
    pub fn cors_header_for(&self, req_origin: Option<&str>) -> Option<String> {
        match req_origin.filter(|s| !s.is_empty()) {
            Some(origin) => self.allowed_origin(origin),
            None => self.stripped_desktop_origin().map(ToOwned::to_owned),
        }
    }

    /// Updates `desktop_origin` with strict validation.
    /// `None` or empty string clears it; any non-empty invalid value returns an error.
    pub fn set_desktop_origin(&mut self, raw: Option<&str>) -> Result<bool, &'static str> {
        let next = match raw {
            None | Some("") => None,
            Some(val) => match normalize_desktop_origin(Some(val)) {
                Some(norm) => Some(norm),
                None => return Err("invalid desktopOrigin"),
            },
        };
        let changed = self.desktop_origin != next;
        self.desktop_origin = next;
        Ok(changed)
    }

    /// Updates `loopback_origin` with strict validation.
    /// `None` or empty string clears it; any non-empty invalid value returns an error.
    pub fn set_loopback_origin(&mut self, raw: Option<&str>) -> Result<bool, &'static str> {
        let next = match raw {
            None | Some("") => None,
            Some(val) => match normalize_loopback_origin(Some(val)) {
                Some(norm) => Some(norm),
                None => return Err("invalid loopbackOrigin"),
            },
        };
        let changed = self.loopback_origin != next;
        self.loopback_origin = next;
        Ok(changed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generate_token_produces_unique_64_hex_chars() -> T3Result<()> {
        let t1 = generate_token()?;
        let t2 = generate_token()?;
        assert_eq!(t1.len(), TOKEN_HEX_LEN);
        assert_eq!(t2.len(), TOKEN_HEX_LEN);
        assert_ne!(t1, t2);
        assert!(t1.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')));
        Ok(())
    }

    #[test]
    fn constant_time_eq_and_verify_token_work_strictly() {
        assert!(constant_time_eq(b"abcdef", b"abcdef"));
        assert!(!constant_time_eq(b"abcdef", b"abcdeg"));
        assert!(!constant_time_eq(b"abcdef", b"abcde"));
        assert!(!constant_time_eq(b"", b"a"));
        assert!(constant_time_eq(b"", b""));

        assert!(verify_token(Some("secret-token"), "secret-token"));
        assert!(!verify_token(Some("secret-tokeN"), "secret-token"));
        assert!(!verify_token(None, "secret-token"));
        assert!(!verify_token(Some(""), ""));
    }

    #[test]
    fn origin_validation_enforces_strict_loopback_and_desktop_whitelist() {
        assert_eq!(
            normalize_desktop_origin(Some("t3code://app")).as_deref(),
            Some("t3code://app")
        );
        assert_eq!(
            normalize_desktop_origin(Some("t3code-dev://app")).as_deref(),
            Some("t3code-dev://app")
        );
        assert_eq!(normalize_desktop_origin(Some("t3code://app/sub")), None);
        assert_eq!(normalize_desktop_origin(Some("https://example.com")), None);

        // Valid loopback origins with explicit port
        assert_eq!(
            normalize_loopback_origin(Some("http://127.0.0.1:5173")).as_deref(),
            Some("http://127.0.0.1:5173")
        );
        assert_eq!(
            normalize_loopback_origin(Some("http://localhost:3000")).as_deref(),
            Some("http://localhost:3000")
        );
        assert_eq!(
            normalize_loopback_origin(Some("http://[::1]:8080")).as_deref(),
            Some("http://[::1]:8080")
        );

        // Rejected origins: no port, path, query, non-loopback, https, userinfo, port 0
        for bad in [
            "http://127.0.0.1",
            "http://localhost",
            "http://[::1]",
            "http://127.0.0.1:0",
            "http://127.0.0.1:08080",
            "http://127.0.0.1:99999",
            "http://127.0.0.1:5173/",
            "http://127.0.0.1:5173/path",
            "http://localhost:3000?a=1",
            "http://user@127.0.0.1:3000",
            "https://127.0.0.1:5173",
            "http://192.168.1.1:5173",
            "http://evil.com:5173",
            "http://localhost.evil.com:5173",
            "null",
            "",
        ] {
            assert_eq!(
                normalize_loopback_origin(Some(bad)),
                None,
                "expected rejection for {bad}"
            );
        }

        let mut policy = OriginPolicy::new(None, None);
        assert_eq!(policy.stripped_desktop_origin(), Some("t3code://app"));
        assert_eq!(
            policy.allowed_origin("t3code://app").as_deref(),
            Some("t3code://app")
        );
        assert_eq!(policy.allowed_origin("http://127.0.0.1:5173"), None);

        assert!(
            policy
                .set_loopback_origin(Some("http://127.0.0.1:5173"))
                .is_ok()
        );
        assert_eq!(policy.stripped_desktop_origin(), None);
        assert_eq!(
            policy.allowed_origin("http://127.0.0.1:5173").as_deref(),
            Some("http://127.0.0.1:5173")
        );
        assert_eq!(policy.allowed_origin("http://127.0.0.1:9999"), None);
        assert!(
            policy
                .set_loopback_origin(Some("http://evil.com:80"))
                .is_err()
        );
    }
}
