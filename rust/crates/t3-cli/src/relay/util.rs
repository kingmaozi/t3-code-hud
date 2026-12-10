//! Shared pure utilities for `t3-hub relay`: time, hashing, Base64, path/string helpers.

pub use super::io_lock::{
    lexical_normalize_path, resolve_abs_path, resolve_dot_cli, resolve_dot_socket_path,
    resolve_ledger_path, resolve_lock_path, resolve_policy_path, resolve_publish_journal_path,
    resolve_state_dir, resolve_task_state_path, sanitize_git_env, with_state_lock,
    write_file_atomic, write_json_atomic,
};

use regex::Regex;
use sha2::{Digest, Sha256};
use std::sync::OnceLock;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

pub fn now_millis() -> i64 {
    let dur = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_else(|_| Duration::from_secs(0));
    i64::try_from(dur.as_millis()).unwrap_or(i64::MAX)
}

pub fn format_iso_utc(millis: i64) -> String {
    let secs = millis.div_euclid(1000);
    let ms = millis.rem_euclid(1000);
    let days = secs.div_euclid(86_400);
    let sec_of_day = secs.rem_euclid(86_400);
    let hour = sec_of_day / 3600;
    let minute = (sec_of_day % 3600) / 60;
    let second = sec_of_day % 60;
    let (year, month, day) = civil_from_days(days);
    format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}.{ms:03}Z")
}

fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = y + i64::from(m <= 2);
    (year, m as u32, d as u32)
}

fn days_from_civil(year: i64, month: u32, day: u32) -> i64 {
    let y = year - i64::from(month <= 2);
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = (y - era * 400) as u64;
    let m = u64::from(month);
    let d = u64::from(day);
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + (doe as i64) - 719_468
}

fn is_leap_year(year: i64) -> bool {
    (year % 4 == 0 && year % 100 != 0) || (year % 400 == 0)
}

fn days_in_month(year: i64, month: u32) -> u32 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => {
            if is_leap_year(year) {
                29
            } else {
                28
            }
        }
        _ => 0,
    }
}

pub fn parse_iso_utc(raw: &str) -> Option<i64> {
    static ISO_RE: OnceLock<Option<Regex>> = OnceLock::new();
    let re = ISO_RE
        .get_or_init(|| {
            Regex::new(
                r"^([0-9]{4})-([0-9]{2})-([0-9]{2})(?:[Tt ]([0-9]{2}):([0-9]{2})(?::([0-9]{2})(?:\.([0-9]{1,9}))?)?(Z|z|[+-][0-9]{2}:?[0-9]{2})?)?$",
            )
            .ok()
        })
        .as_ref()?;
    let caps = re.captures(raw.trim())?;
    let year: i64 = caps.get(1)?.as_str().parse().ok()?;
    let month: u32 = caps.get(2)?.as_str().parse().ok()?;
    let day: u32 = caps.get(3)?.as_str().parse().ok()?;
    if !(1..=12).contains(&month) || day < 1 || day > days_in_month(year, month) {
        return None;
    }
    let hour: u32 = caps.get(4).map_or(Some(0), |m| m.as_str().parse().ok())?;
    let minute: u32 = caps.get(5).map_or(Some(0), |m| m.as_str().parse().ok())?;
    let second: u32 = caps.get(6).map_or(Some(0), |m| m.as_str().parse().ok())?;
    if hour > 23 || minute > 59 || second > 59 {
        return None;
    }
    let ms: i64 = match caps.get(7) {
        Some(frac) => {
            let mut padded = frac.as_str().chars().take(3).collect::<String>();
            while padded.len() < 3 {
                padded.push('0');
            }
            padded.parse().ok()?
        }
        None => 0,
    };
    let offset_secs: i64 = match caps.get(8).map(|m| m.as_str()) {
        None | Some("Z") | Some("z") => 0,
        Some(tz) => {
            let sign: i64 = if tz.starts_with('-') { -1 } else { 1 };
            let digits: String = tz[1..].chars().filter(char::is_ascii_digit).collect();
            if digits.len() != 4 {
                return None;
            }
            let oh: i64 = digits[0..2].parse().ok()?;
            let om: i64 = digits[2..4].parse().ok()?;
            if oh > 23 || om > 59 {
                return None;
            }
            sign * (oh * 3600 + om * 60)
        }
    };
    let days = days_from_civil(year, month, day);
    let secs = days
        .checked_mul(86_400)?
        .checked_add(i64::from(hour) * 3600 + i64::from(minute) * 60 + i64::from(second))?
        .checked_sub(offset_secs)?;
    secs.checked_mul(1000)?.checked_add(ms)
}

pub fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(64);
    for b in digest {
        use std::fmt::Write as _;
        let _ = write!(out, "{b:02x}");
    }
    out
}

const B64_TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

pub fn base64_encode(input: &[u8]) -> String {
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    let mut i = 0;
    while i < input.len() {
        let b0 = u32::from(input[i]);
        let b1 = if i + 1 < input.len() {
            u32::from(input[i + 1])
        } else {
            0
        };
        let b2 = if i + 2 < input.len() {
            u32::from(input[i + 2])
        } else {
            0
        };
        let triple = (b0 << 16) | (b1 << 8) | b2;
        out.push(char::from(B64_TABLE[((triple >> 18) & 0x3f) as usize]));
        out.push(char::from(B64_TABLE[((triple >> 12) & 0x3f) as usize]));
        if i + 1 < input.len() {
            out.push(char::from(B64_TABLE[((triple >> 6) & 0x3f) as usize]));
        } else {
            out.push('=');
        }
        if i + 2 < input.len() {
            out.push(char::from(B64_TABLE[(triple & 0x3f) as usize]));
        } else {
            out.push('=');
        }
        i += 3;
    }
    out
}

fn b64_val(b: u8) -> Option<u8> {
    match b {
        b'A'..=b'Z' => Some(b - b'A'),
        b'a'..=b'z' => Some(b - b'a' + 26),
        b'0'..=b'9' => Some(b - b'0' + 52),
        b'+' => Some(62),
        b'/' => Some(63),
        _ => None,
    }
}

pub fn base64_decode_canonical(clean: &str) -> Result<Vec<u8>, ()> {
    let bytes = clean.as_bytes();
    if !bytes.len().is_multiple_of(4) {
        return Err(());
    }
    if bytes.is_empty() {
        return Ok(Vec::new());
    }
    let (quads, rem) = bytes.as_chunks::<4>();
    if !rem.is_empty() {
        return Err(());
    }
    let mut out = Vec::with_capacity(quads.len() * 3);
    let total = quads.len();
    for (idx, quad) in quads.iter().enumerate() {
        let is_last = idx + 1 == total;
        let v0 = b64_val(quad[0]).ok_or(())?;
        let v1 = b64_val(quad[1]).ok_or(())?;
        if quad[2] == b'=' {
            if !is_last || quad[3] != b'=' || (v1 & 0x0f) != 0 {
                return Err(());
            }
            out.push((v0 << 2) | (v1 >> 4));
        } else if quad[3] == b'=' {
            if !is_last {
                return Err(());
            }
            let v2 = b64_val(quad[2]).ok_or(())?;
            if (v2 & 0x03) != 0 {
                return Err(());
            }
            out.push((v0 << 2) | (v1 >> 4));
            out.push((v1 << 4) | (v2 >> 2));
        } else {
            let v2 = b64_val(quad[2]).ok_or(())?;
            let v3 = b64_val(quad[3]).ok_or(())?;
            out.push((v0 << 2) | (v1 >> 4));
            out.push((v1 << 4) | (v2 >> 2));
            out.push((v2 << 6) | v3);
        }
    }
    if base64_encode(&out) != clean {
        return Err(());
    }
    Ok(out)
}

pub fn is_valid_repo(raw: &str) -> bool {
    static REPO_RE: OnceLock<Option<Regex>> = OnceLock::new();
    REPO_RE
        .get_or_init(|| Regex::new(r"^[A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+$").ok())
        .as_ref()
        .is_some_and(|re| re.is_match(raw))
}

pub fn is_sha40(raw: &str) -> bool {
    is_hex_n(raw, 40)
}

pub fn is_hex_n(raw: &str, len: usize) -> bool {
    raw.len() == len
        && raw
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

pub fn is_slack_ts(raw: &str) -> bool {
    static TS_RE: OnceLock<Option<Regex>> = OnceLock::new();
    TS_RE
        .get_or_init(|| Regex::new(r"^[0-9]+(?:\.[0-9]+)?$").ok())
        .as_ref()
        .is_some_and(|re| re.is_match(raw))
}

pub fn sanitize_code(raw: Option<&str>, fallback: &str) -> String {
    static CODE_RE: OnceLock<Option<Regex>> = OnceLock::new();
    let s = raw.unwrap_or("").trim().to_ascii_uppercase();
    let matched = CODE_RE
        .get_or_init(|| Regex::new(r"^[A-Z][A-Z0-9_]{1,60}$").ok())
        .as_ref()
        .is_some_and(|re| re.is_match(&s));
    if matched { s } else { fallback.to_owned() }
}

pub fn sanitize_short_reason(raw: &str, max_len: usize) -> String {
    static RE_GH: OnceLock<Option<Regex>> = OnceLock::new();
    static RE_GHPAT: OnceLock<Option<Regex>> = OnceLock::new();
    static RE_SLACK: OnceLock<Option<Regex>> = OnceLock::new();
    static RE_SK: OnceLock<Option<Regex>> = OnceLock::new();
    static RE_NL: OnceLock<Option<Regex>> = OnceLock::new();

    let mut s = raw.to_owned();
    if let Some(re) = RE_GH
        .get_or_init(|| Regex::new(r"(?-u:\b)(?:ghp|gho|ghu|ghs|ghr)_[A-Za-z0-9]+(?-u:\b)").ok())
        .as_ref()
    {
        s = re.replace_all(&s, "<REDACTED>").into_owned();
    }
    if let Some(re) = RE_GHPAT
        .get_or_init(|| Regex::new(r"(?-u:\b)github_pat_[A-Za-z0-9_]+(?-u:\b)").ok())
        .as_ref()
    {
        s = re.replace_all(&s, "<REDACTED>").into_owned();
    }
    if let Some(re) = RE_SLACK
        .get_or_init(|| Regex::new(r"(?-u:\b)xox[baprsd]-[A-Za-z0-9%/+=_-]+(?-u:\b)").ok())
        .as_ref()
    {
        s = re.replace_all(&s, "<REDACTED>").into_owned();
    }
    if let Some(re) = RE_SK
        .get_or_init(|| Regex::new(r"(?-u:\b)sk-[A-Za-z0-9_-]{12,}(?-u:\b)").ok())
        .as_ref()
    {
        s = re.replace_all(&s, "<REDACTED>").into_owned();
    }
    if let Some(re) = RE_NL.get_or_init(|| Regex::new(r"[\r\n]+").ok()).as_ref() {
        s = re.replace_all(&s, " ").into_owned();
    }
    s.trim().chars().take(max_len).collect()
}

pub fn slugify_segment(raw: &str) -> String {
    static RE_SEG: OnceLock<Option<Regex>> = OnceLock::new();
    let lower = raw.trim().to_ascii_lowercase();
    RE_SEG
        .get_or_init(|| Regex::new(r"[^a-z0-9._-]+").ok())
        .as_ref()
        .map_or_else(
            || lower.clone(),
            |re| re.replace_all(&lower, "__").into_owned(),
        )
}

pub fn truncate_utf8(s: &str, max_bytes: usize) -> String {
    if max_bytes == 0 {
        return String::new();
    }
    if s.len() <= max_bytes {
        return s.to_owned();
    }
    let ellipsis = "...";
    if max_bytes <= ellipsis.len() {
        return ellipsis[..max_bytes].to_owned();
    }
    let target = max_bytes - ellipsis.len();
    let mut out = String::new();
    let mut used = 0;
    for ch in s.chars() {
        let len = ch.len_utf8();
        if used + len > target {
            break;
        }
        out.push(ch);
        used += len;
    }
    out.push_str(ellipsis);
    out
}

pub fn normalize_relative_path(raw: &str) -> Option<String> {
    if raw.is_empty() || raw.contains('\0') || raw.contains('\\') || raw.starts_with('/') {
        return None;
    }
    let bytes = raw.as_bytes();
    if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        return None;
    }
    let mut clean = Vec::new();
    for seg in raw.split('/') {
        if seg == ".." {
            return None;
        }
        if seg.is_empty() || seg == "." {
            continue;
        }
        clean.push(seg);
    }
    if clean.is_empty() {
        return None;
    }
    Some(clean.join("/"))
}
