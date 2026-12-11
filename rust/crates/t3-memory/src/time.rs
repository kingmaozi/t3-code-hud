//! Zero-dependency UTC ISO-8601 timestamp helpers and memory/revision ID generators.

use std::collections::hash_map::RandomState;
use std::fmt::Write as _;
use std::hash::{BuildHasher, Hasher};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};
use t3_core::sha256_hex;

static ID_SEQ: AtomicU64 = AtomicU64::new(0);

/// Returns current UTC epoch milliseconds.
#[must_use]
pub fn now_epoch_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|d| i64::try_from(d.as_millis()).ok())
        .unwrap_or(0)
}

/// Formats UTC epoch milliseconds as ISO-8601 `YYYY-MM-DDTHH:MM:SS.mmmZ`
/// matching JavaScript `Date.prototype.toISOString()`.
#[must_use]
pub fn format_epoch_ms_iso(epoch_ms: i64) -> String {
    let secs = epoch_ms.div_euclid(1000);
    let millis = epoch_ms.rem_euclid(1000);
    let days = secs.div_euclid(86_400);
    let secs_of_day = secs.rem_euclid(86_400);

    let hour = secs_of_day / 3_600;
    let minute = (secs_of_day % 3_600) / 60;
    let second = secs_of_day % 60;

    let (year, month, day) = civil_from_days(days);
    format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}.{millis:03}Z")
}

/// Returns current UTC timestamp in ISO-8601 `YYYY-MM-DDTHH:MM:SS.mmmZ` format.
#[must_use]
pub fn now_iso() -> String {
    format_epoch_ms_iso(now_epoch_ms())
}

/// Parses an ISO-8601 / RFC 3339 timestamp string into UTC epoch milliseconds.
///
/// Supports `YYYY-MM-DD`, `YYYY-MM-DDTHH:MM:SS`, fractional seconds, `Z`,
/// `+HH:MM`, `-HH:MM`, and space separator between date and time.
#[must_use]
pub fn parse_iso_to_epoch_ms(raw: &str) -> Option<i64> {
    let s = raw.trim();
    if s.len() < 10 {
        return None;
    }
    let bytes = s.as_bytes();
    if bytes.get(4).copied() != Some(b'-') || bytes.get(7).copied() != Some(b'-') {
        return None;
    }
    let year = parse_u32_ascii(&s[0..4])? as i64;
    let month = parse_u32_ascii(&s[5..7])?;
    let day = parse_u32_ascii(&s[8..10])?;
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }
    let days = days_from_civil(year, month, day);
    if s.len() == 10 {
        return days.checked_mul(86_400_000);
    }

    let sep = bytes.get(10).copied()?;
    if sep != b'T' && sep != b't' && sep != b' ' {
        return None;
    }
    if s.len() < 19 {
        return None;
    }
    if bytes.get(13).copied() != Some(b':') || bytes.get(16).copied() != Some(b':') {
        return None;
    }
    let hour = parse_u32_ascii(&s[11..13])? as i64;
    let minute = parse_u32_ascii(&s[14..16])? as i64;
    let second = parse_u32_ascii(&s[17..19])? as i64;
    if hour > 23 || minute > 59 || second > 60 {
        return None;
    }

    let mut idx = 19;
    let mut millis: i64 = 0;
    if bytes.get(idx).copied() == Some(b'.') {
        idx += 1;
        let frac_start = idx;
        while idx < bytes.len() && bytes[idx].is_ascii_digit() {
            idx += 1;
        }
        if idx == frac_start {
            return None;
        }
        let frac = &s[frac_start..idx];
        let mut scale = 100_i64;
        for b in frac.bytes().take(3) {
            millis += i64::from(b - b'0') * scale;
            scale /= 10;
        }
    }

    let mut tz_offset_secs: i64 = 0;
    if idx < bytes.len() {
        match bytes[idx] {
            b'Z' | b'z' => {
                if idx + 1 != bytes.len() {
                    return None;
                }
            }
            b'+' | b'-' => {
                let sign = if bytes[idx] == b'+' { 1_i64 } else { -1_i64 };
                let rest = &s[idx + 1..];
                let (th, tm) = if rest.len() == 5 && rest.as_bytes()[2] == b':' {
                    (
                        parse_u32_ascii(&rest[0..2])? as i64,
                        parse_u32_ascii(&rest[3..5])? as i64,
                    )
                } else if rest.len() == 4 {
                    (
                        parse_u32_ascii(&rest[0..2])? as i64,
                        parse_u32_ascii(&rest[2..4])? as i64,
                    )
                } else {
                    return None;
                };
                if th > 23 || tm > 59 {
                    return None;
                }
                tz_offset_secs = sign * (th * 3_600 + tm * 60);
            }
            _ => return None,
        }
    }

    let total_secs = days
        .checked_mul(86_400)?
        .checked_add(hour * 3_600 + minute * 60 + second)?
        .checked_sub(tz_offset_secs)?;
    total_secs.checked_mul(1000)?.checked_add(millis)
}

fn parse_u32_ascii(s: &str) -> Option<u32> {
    if s.is_empty() || !s.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    s.parse::<u32>().ok()
}

/// Howard Hinnant's `civil_from_days` algorithm (exact Gregorian proleptic calendar).
fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if m <= 2 { y + 1 } else { y };
    (year, m as u32, d as u32)
}

/// Howard Hinnant's `days_from_civil` algorithm (inverse of `civil_from_days`).
fn days_from_civil(y: i64, m: u32, d: u32) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = (y - era * 400) as u64;
    let m_u64 = u64::from(m);
    let d_u64 = u64::from(d);
    let doy = (153 * (if m_u64 > 2 { m_u64 - 3 } else { m_u64 + 9 }) + 2) / 5 + d_u64 - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + (doe as i64) - 719_468
}

fn fill_random_bytes(out: &mut [u8]) {
    #[cfg(unix)]
    {
        use std::fs::File;
        use std::io::Read;
        if let Ok(mut f) = File::open("/dev/urandom")
            && f.read_exact(out).is_ok()
        {
            return;
        }
    }

    // Portable deterministic-free fallback mixing OS entropy via RandomState,
    // high-resolution clock, PID, and atomic sequence counter.
    let mut produced = 0;
    while produced < out.len() {
        let seq = ID_SEQ.fetch_add(1, Ordering::Relaxed);
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0_u128, |d| d.as_nanos());
        let pid = std::process::id();
        let rs = RandomState::new();
        let mut h = rs.build_hasher();
        h.write_u64(seq);
        h.write_u128(nanos);
        h.write_u32(pid);
        let mixed = h.finish();
        let seed = format!("{pid}:{nanos}:{seq}:{mixed}");
        let hex = sha256_hex(seed.as_bytes());
        for pair in hex.as_bytes().as_chunks::<2>().0 {
            if produced >= out.len() {
                break;
            }
            if let Ok(s) = std::str::from_utf8(pair)
                && let Ok(byte) = u8::from_str_radix(s, 16)
            {
                out[produced] = byte;
                produced += 1;
            }
        }
    }
}

fn encode_hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

/// Generates a unique memory ID matching JS `generateMemId()` (`mem_<24-hex>`).
#[must_use]
pub fn generate_mem_id() -> String {
    let mut buf = [0u8; 12];
    fill_random_bytes(&mut buf);
    format!("mem_{}", encode_hex(&buf))
}

/// Generates a unique managed backup ID (`bak_<24-hex>`).
#[must_use]
pub fn generate_backup_id() -> String {
    let mut buf = [0u8; 12];
    fill_random_bytes(&mut buf);
    format!("bak_{}", encode_hex(&buf))
}

/// Generates a unique revision ID matching JS `rev_<uuid-v4>`.
#[must_use]
pub fn generate_revision_id() -> String {
    let mut b = [0u8; 16];
    fill_random_bytes(&mut b);
    // RFC 4122 version 4 and variant 1 bits.
    b[6] = (b[6] & 0x0f) | 0x40;
    b[8] = (b[8] & 0x3f) | 0x80;
    format!(
        "rev_{:02x}{:02x}{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
        b[0],
        b[1],
        b[2],
        b[3],
        b[4],
        b[5],
        b[6],
        b[7],
        b[8],
        b[9],
        b[10],
        b[11],
        b[12],
        b[13],
        b[14],
        b[15]
    )
}

/// Generates a deterministic revision ID for legacy history entries missing `revisionId`.
///
/// Mirrors `src/memory-vault.cjs:372-373`:
/// `"rev_" + sha256(JSON.stringify([value.id || null, index, entry])).slice(0, 32)`.
#[must_use]
pub fn deterministic_legacy_revision_id(
    mem_id: Option<&str>,
    index: usize,
    entry_json: &str,
) -> String {
    let id_json = match mem_id.filter(|s| !s.is_empty()) {
        Some(id) => serde_json::to_string(id).unwrap_or_else(|_| "null".to_owned()),
        None => "null".to_owned(),
    };
    let payload = format!("[{id_json},{index},{entry_json}]");
    let hex = sha256_hex(payload.as_bytes());
    let prefix: String = hex.chars().take(32).collect();
    format!("rev_{prefix}")
}

/// Splits a raw JSON array string into compact top-level element strings while
/// preserving each element's exact original object key ordering (matching Node
/// `JSON.parse` + `JSON.stringify` byte-for-byte for legacy revision hashing).
#[must_use]
pub fn split_compact_json_array_elements(raw: &str) -> Option<Vec<String>> {
    let trimmed = raw.trim();
    if !trimmed.starts_with('[') || !trimmed.ends_with(']') {
        return None;
    }

    let mut elements = Vec::new();
    let mut current = String::new();
    let mut depth = 0usize;
    let mut in_string = false;
    let mut escaped = false;
    let mut ended = false;

    for ch in trimmed.chars() {
        if ended {
            if !ch.is_ascii_whitespace() {
                return None;
            }
            continue;
        }
        if depth == 0 {
            if ch == '[' {
                depth = 1;
                continue;
            }
            return None;
        }

        if in_string {
            current.push(ch);
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                in_string = false;
            }
            continue;
        }

        match ch {
            '"' => {
                in_string = true;
                current.push(ch);
            }
            '{' | '[' => {
                depth += 1;
                current.push(ch);
            }
            '}' => {
                if depth <= 1 {
                    return None;
                }
                depth -= 1;
                current.push(ch);
            }
            ']' => {
                if depth == 1 {
                    if !current.is_empty() {
                        elements.push(std::mem::take(&mut current));
                    }
                    depth = 0;
                    ended = true;
                } else {
                    depth -= 1;
                    current.push(ch);
                }
            }
            ',' if depth == 1 => {
                if current.is_empty() {
                    return None;
                }
                elements.push(std::mem::take(&mut current));
            }
            c if c.is_ascii_whitespace() => {}
            other => {
                current.push(other);
            }
        }
    }

    if !ended || in_string || depth != 0 {
        return None;
    }
    Some(elements)
}

/// Generates a deterministic memory ID for manual Markdown entries without `<!-- mem:... -->`.
///
/// Mirrors `syncOneFile` and `syncWorktreeOneFile` in `src/memory-vault.cjs`.
#[must_use]
pub fn deterministic_md_entry_id(
    slug: &str,
    module: &str,
    scope: &str,
    worktree_id: &str,
    content_hash: &str,
    title: &str,
) -> String {
    let payload = if scope == "worktree" {
        format!("{slug}\0{module}\0worktree\0{worktree_id}\0{content_hash}\0{title}")
    } else {
        format!("{slug}\0{module}\0shared\0{content_hash}\0{title}")
    };
    let hex = sha256_hex(payload.as_bytes());
    let prefix: String = hex.chars().take(24).collect();
    format!("mem_{prefix}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn iso_roundtrip_and_epoch_boundaries() {
        assert_eq!(format_epoch_ms_iso(0), "1970-01-01T00:00:00.000Z");
        assert_eq!(parse_iso_to_epoch_ms("1970-01-01T00:00:00.000Z"), Some(0));

        // Leap day 2024-02-29T12:34:56.789Z
        let ms = parse_iso_to_epoch_ms("2024-02-29T12:34:56.789Z").unwrap();
        assert_eq!(format_epoch_ms_iso(ms), "2024-02-29T12:34:56.789Z");

        // Timezone offset +08:00
        let cn = parse_iso_to_epoch_ms("2026-12-09T08:00:00+08:00").unwrap();
        assert_eq!(format_epoch_ms_iso(cn), "2026-12-09T00:00:00.000Z");

        let now = now_iso();
        assert!(now.ends_with('Z'));
        assert_eq!(now.len(), 24);
        assert!(parse_iso_to_epoch_ms(&now).is_some());
    }

    #[test]
    fn ids_follow_expected_format_and_uniqueness() {
        let a = generate_mem_id();
        let b = generate_mem_id();
        assert!(a.starts_with("mem_"));
        assert_eq!(a.len(), 28);
        assert_ne!(a, b);

        let r1 = generate_revision_id();
        let r2 = generate_revision_id();
        assert!(r1.starts_with("rev_"));
        assert_ne!(r1, r2);
    }

    #[test]
    fn legacy_revision_id_matches_node_json_stringify_byte_for_byte() {
        let raw_arr =
            r#"[ { "version": 1, "title": "Old rule", "content": "Body", "extra": { "k": 1 } } ]"#;
        let elems = split_compact_json_array_elements(raw_arr).unwrap();
        assert_eq!(elems.len(), 1);
        assert_eq!(
            elems[0],
            r#"{"version":1,"title":"Old rule","content":"Body","extra":{"k":1}}"#
        );

        let h1 = deterministic_legacy_revision_id(Some("mem_abc123"), 0, &elems[0]);
        assert_eq!(h1, "rev_d9aa18cc78cd040658f3857956b16ed6");

        let h2 = deterministic_legacy_revision_id(None, 2, &elems[0]);
        assert_eq!(h2, "rev_8ea12b056ff05a62f5ce8bb00c28c6f1");

        // Empty string mem_id matches JS `"" || null` -> `null`.
        let h2_empty = deterministic_legacy_revision_id(Some(""), 2, &elems[0]);
        assert_eq!(h2_empty, h2);
    }
}
