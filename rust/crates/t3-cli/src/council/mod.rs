//! Heterogeneous expert decision council control plane (`t3-hub council`).
//!
//! Subcommands:
//! - `plan [options]`
//! - `prepare-r2 --input <r1.json> [--seed <str>] [--r0-hash <hash>]`
//! - `verify-r0 --r0-file <path> --expected-hash <hash>`

mod blind;
mod io_guard;
mod plan;
mod plan_eval;
#[cfg(test)]
mod tests;

use regex::Regex;
use serde::ser::SerializeMap;
use serde::{Serialize, Serializer};
use serde_json::{Number, Value};
use std::collections::{HashMap, HashSet};
use std::io::{self, Write};
use std::process::ExitCode;
use std::sync::OnceLock;

pub(super) const OPUS_ROLE: &str = "红队 · 隐性风险与二阶博弈";

pub(super) const ALLOWED_ABSENT_IDS: [&str; 5] =
    ["opus", "devin-opus", "agy-opus", "codex-sol", "agy-carbon"];

#[derive(Clone, Copy, Debug)]
pub(super) struct OpusSourceDef {
    pub(super) source: &'static str,
    pub(super) source_id: &'static str,
    pub(super) provider_instance_id: &'static str,
    pub(super) fault_domain: &'static str,
    pub(super) model: &'static str,
    pub(super) option_key: &'static str,
    pub(super) option_val: &'static str,
    pub(super) role: &'static str,
    pub(super) quota_windows: &'static [&'static str],
}

pub(super) const OPUS_SOURCE_DEVIN: OpusSourceDef = OpusSourceDef {
    source: "devin",
    source_id: "devin-opus",
    provider_instance_id: "acpRegistry_devin",
    fault_domain: "devin",
    model: "claude-opus-5-5-medium",
    option_key: "thought_level",
    option_val: "high",
    role: OPUS_ROLE,
    quota_windows: &[],
};

pub(super) const OPUS_SOURCE_AGY: OpusSourceDef = OpusSourceDef {
    source: "agy",
    source_id: "agy-opus",
    provider_instance_id: "antigravity",
    fault_domain: "antigravity",
    model: "claude-opus-5-5",
    option_key: "thought_level",
    option_val: "high",
    role: OPUS_ROLE,
    quota_windows: &["3p-5h", "3p-weekly"],
};

pub(super) fn opus_source_def(key: &str) -> Option<OpusSourceDef> {
    match key {
        "devin" => Some(OPUS_SOURCE_DEVIN),
        "agy" => Some(OPUS_SOURCE_AGY),
        _ => None,
    }
}

#[derive(Clone, Copy, Debug)]
pub(super) struct FixedSeatDef {
    pub(super) seat_id: &'static str,
    pub(super) provider_instance_id: &'static str,
    pub(super) fault_domain: &'static str,
    pub(super) model: &'static str,
    pub(super) option_key: &'static str,
    pub(super) option_val: &'static str,
    pub(super) role: &'static str,
    pub(super) quota_windows: &'static [&'static str],
}

pub(super) const FIXED_OTHER_SEATS: [FixedSeatDef; 2] = [
    FixedSeatDef {
        seat_id: "codex-sol",
        provider_instance_id: "codex",
        fault_domain: "codex",
        model: "gpt-6.2-sol",
        option_key: "reasoningEffort",
        option_val: "max",
        role: "蓝队 · 账本压测与硬约束",
        quota_windows: &[],
    },
    FixedSeatDef {
        seat_id: "agy-carbon",
        provider_instance_id: "antigravity",
        fault_domain: "antigravity",
        model: "gemini-4-carbon",
        option_key: "thought_level",
        option_val: "high",
        role: "架构 · 生态复用与第三条路",
        quota_windows: &["gemini-5h", "gemini-weekly"],
    },
];

/// Insertion-ordered JSON object wrapper (avoids `BTreeMap` key sorting).
#[derive(Clone, Debug, Default)]
pub(super) struct OrderedMap<V>(pub(super) Vec<(String, V)>);

impl<V> OrderedMap<V> {
    pub(super) fn new() -> Self {
        Self(Vec::new())
    }

    pub(super) fn insert(&mut self, key: impl Into<String>, value: V) {
        let key = key.into();
        if let Some((_, slot)) = self.0.iter_mut().find(|(k, _)| k == &key) {
            *slot = value;
        } else {
            self.0.push((key, value));
        }
    }

    pub(super) fn get(&self, key: &str) -> Option<&V> {
        self.0.iter().find(|(k, _)| k == key).map(|(_, v)| v)
    }

    pub(super) fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// Returns entries in ECMAScript `Object.entries` (`OrdinaryOwnPropertyKeys`) order:
    /// canonical array-index keys (`0..2^32-1`) ascending numerically, followed by all
    /// remaining string keys in original document insertion order.
    pub(super) fn js_entries(&self) -> Vec<(&str, &V)> {
        let mut indices: Vec<(u32, &str, &V)> = Vec::new();
        let mut others: Vec<(&str, &V)> = Vec::new();
        for (k, v) in &self.0 {
            if let Some(idx) = js_array_index(k) {
                indices.push((idx, k.as_str(), v));
            } else {
                others.push((k.as_str(), v));
            }
        }
        indices.sort_by_key(|(idx, _, _)| *idx);
        let mut out = Vec::with_capacity(self.0.len());
        for (_, k, v) in indices {
            out.push((k, v));
        }
        out.extend(others);
        out
    }
}

fn js_array_index(key: &str) -> Option<u32> {
    if key == "0" {
        return Some(0);
    }
    if key.starts_with('0') || !key.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let idx = key.parse::<u32>().ok()?;
    (idx < u32::MAX).then_some(idx)
}

impl<V: Serialize> Serialize for OrderedMap<V> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut map = serializer.serialize_map(Some(self.0.len()))?;
        for (k, v) in &self.0 {
            map.serialize_entry(k, v)?;
        }
        map.end()
    }
}

pub(super) fn single_option_map(key: &str, val: &str) -> OrderedMap<String> {
    let mut map = OrderedMap::new();
    map.insert(key, val.to_owned());
    map
}

#[derive(Debug)]
pub(super) struct CouncilError {
    pub(super) error: &'static str,
    pub(super) message: String,
    pub(super) extra: OrderedMap<Value>,
    pub(super) preformatted: Option<String>,
}

impl CouncilError {
    pub(super) fn new(error: &'static str, message: impl Into<String>) -> Self {
        Self {
            error,
            message: message.into(),
            extra: OrderedMap::new(),
            preformatted: None,
        }
    }

    pub(super) fn with_extra(
        error: &'static str,
        message: impl Into<String>,
        extra: Vec<(&str, Value)>,
    ) -> Self {
        let mut map = OrderedMap::new();
        for (k, v) in extra {
            map.insert(k, v);
        }
        Self {
            error,
            message: message.into(),
            extra: map,
            preformatted: None,
        }
    }

    pub(super) fn from_preformatted<T: Serialize>(
        error: &'static str,
        message: impl Into<String>,
        payload: &T,
    ) -> Self {
        Self {
            error,
            message: message.into(),
            extra: OrderedMap::new(),
            preformatted: Some(format_pretty_json(payload)),
        }
    }

    pub(super) fn to_pretty_json(&self) -> String {
        if let Some(raw) = &self.preformatted {
            return raw.clone();
        }
        let mut out = OrderedMap::new();
        out.insert("ok", Value::Bool(false));
        out.insert("error", Value::String(self.error.to_owned()));
        out.insert("message", Value::String(self.message.clone()));
        for (k, v) in &self.extra.0 {
            out.insert(k.clone(), v.clone());
        }
        format_pretty_json(&out)
    }
}

pub(super) fn format_pretty_json<T: Serialize>(value: &T) -> String {
    serde_json::to_string_pretty(value).unwrap_or_else(|_| {
        r#"{
  "ok": false,
  "error": "SERIALIZE_ERROR",
  "message": "Failed to serialize JSON output"
}"#
        .to_owned()
    })
}

pub(super) fn js_number_value(n: f64) -> Value {
    if !n.is_finite() {
        return Value::Null;
    }
    if n == 0.0 {
        return Value::Number(Number::from(0));
    }
    if n.fract() == 0.0 && (-9_007_199_254_740_991.0..=9_007_199_254_740_991.0).contains(&n) {
        #[allow(
            clippy::cast_possible_truncation,
            reason = "validated finite integer within JS safe integer range"
        )]
        let int_val = n as i64;
        return Value::Number(Number::from(int_val));
    }
    Number::from_f64(n).map_or(Value::Null, Value::Number)
}

pub(super) fn format_js_number(n: f64) -> String {
    if !n.is_finite() {
        return n.to_string();
    }
    if n == 0.0 {
        return "0".to_owned();
    }
    if n.fract() == 0.0 && (-9_007_199_254_740_991.0..=9_007_199_254_740_991.0).contains(&n) {
        #[allow(
            clippy::cast_possible_truncation,
            reason = "validated finite integer within JS safe integer range"
        )]
        let int_val = n as i64;
        return int_val.to_string();
    }
    format!("{n}")
}

#[derive(Default)]
pub(super) struct ParsedFlags {
    pub(super) bools: HashMap<String, bool>,
    pub(super) values: HashMap<String, String>,
    pub(super) repeatable: HashMap<String, Vec<String>>,
}

impl ParsedFlags {
    pub(super) fn get_bool(&self, name: &str) -> bool {
        self.bools.get(name).copied().unwrap_or(false)
    }

    pub(super) fn get_str(&self, name: &str) -> Option<&str> {
        self.values.get(name).map(String::as_str)
    }

    pub(super) fn get_list(&self, name: &str) -> Option<&[String]> {
        self.repeatable.get(name).map(Vec::as_slice)
    }
}

fn flag_token_re() -> Option<&'static Regex> {
    static RE: OnceLock<Option<Regex>> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^--([a-z0-9-]+)(?:=(.*))?$").ok())
        .as_ref()
}

fn parse_bool_option(name: &str, inline_val: Option<&str>) -> Result<bool, CouncilError> {
    match inline_val {
        None | Some("true" | "1") => Ok(true),
        Some("false" | "0") => Ok(false),
        Some(other) => Err(CouncilError::new(
            "INVALID_ARG",
            format!("--{name} expects boolean, got \"{other}\""),
        )),
    }
}

pub(super) fn parse_flags(
    argv: &[String],
    bool_flags: &[&str],
    value_flags: &[&str],
    repeatable_flags: &[&str],
) -> Result<ParsedFlags, CouncilError> {
    let bool_set: HashSet<&str> = bool_flags.iter().copied().collect();
    let value_set: HashSet<&str> = value_flags.iter().copied().collect();
    let repeat_set: HashSet<&str> = repeatable_flags.iter().copied().collect();

    let Some(re) = flag_token_re() else {
        return Err(CouncilError::new(
            "INTERNAL_ERROR",
            "flag regex init failed",
        ));
    };

    let mut parsed = ParsedFlags::default();
    let mut seen: HashSet<String> = HashSet::new();

    let mut i = 0;
    while i < argv.len() {
        let raw = argv[i].as_str();
        let Some(caps) = re.captures(raw) else {
            return Err(CouncilError::new(
                "INVALID_ARG",
                format!("Unexpected token \"{raw}\""),
            ));
        };
        let name = caps.get(1).map_or("", |m| m.as_str());
        let inline_val = caps.get(2).map(|m| m.as_str());

        if bool_set.contains(name) {
            if seen.contains(name) {
                return Err(CouncilError::with_extra(
                    "DUPLICATE_OPTION",
                    format!("Duplicate CLI option \"--{name}\" is not allowed"),
                    vec![("option", Value::String(name.to_owned()))],
                ));
            }
            seen.insert(name.to_owned());
            let b = parse_bool_option(name, inline_val)?;
            parsed.bools.insert(name.to_owned(), b);
            i += 1;
            continue;
        }

        if !value_set.contains(name) {
            return Err(CouncilError::new(
                "UNKNOWN_FLAG",
                format!("Unknown flag \"--{name}\""),
            ));
        }

        if seen.contains(name) && !repeat_set.contains(name) {
            return Err(CouncilError::with_extra(
                "DUPLICATE_OPTION",
                format!("Duplicate CLI option \"--{name}\" is not allowed"),
                vec![("option", Value::String(name.to_owned()))],
            ));
        }
        seen.insert(name.to_owned());

        let val: String = if let Some(v) = inline_val {
            v.to_owned()
        } else {
            if i + 1 >= argv.len() {
                return Err(CouncilError::new(
                    "MISSING_VALUE",
                    format!("--{name} requires a value"),
                ));
            }
            i += 1;
            let next = argv[i].as_str();
            if next.starts_with("--") {
                return Err(CouncilError::new(
                    "MISSING_VALUE",
                    format!("--{name} got flag \"{next}\" instead of a value"),
                ));
            }
            next.to_owned()
        };

        if val.trim().is_empty() {
            return Err(CouncilError::new(
                "EMPTY_VALUE",
                format!("--{name} cannot be empty"),
            ));
        }

        if repeat_set.contains(name) {
            parsed
                .repeatable
                .entry(name.to_owned())
                .or_default()
                .push(val);
        } else {
            parsed.values.insert(name.to_owned(), val);
        }

        i += 1;
    }

    Ok(parsed)
}

pub(super) fn parse_number_strict(
    name: &str,
    raw: &str,
    min: f64,
    max: f64,
    exclusive_min: bool,
) -> Result<f64, CouncilError> {
    let trimmed = raw.trim();
    let parsed = trimmed.parse::<f64>();
    let Ok(mut n) = parsed else {
        return Err(CouncilError::new(
            "INVALID_NUMBER",
            format!("--{name} must be a finite number, got \"{raw}\""),
        ));
    };
    if !n.is_finite() {
        return Err(CouncilError::new(
            "INVALID_NUMBER",
            format!("--{name} must be a finite number, got \"{raw}\""),
        ));
    }
    if n == 0.0 {
        n = 0.0;
    }
    let below_min = if exclusive_min { n <= min } else { n < min };
    if below_min || n > max {
        return Err(CouncilError::new(
            "INVALID_NUMBER",
            format!("--{name} out of range (got {})", format_js_number(n)),
        ));
    }
    Ok(n)
}

/// Parses ISO-8601 date / timestamp strings into UTC epoch milliseconds,
/// matching JavaScript `Date.parse()` behavior for standard ISO formats:
/// - Date-only (`YYYY`, `YYYY-MM`, `YYYY-MM-DD`) is interpreted as UTC.
/// - Date-time without explicit timezone (`YYYY-MM-DD[Tt ]HH:MM...`) is
///   interpreted in the process local timezone (respecting `TZ` on Unix).
/// - Date-time with `Z`/`z` or `±HH:MM`/`±HHMM` uses that explicit offset.
/// - Non-ASCII inputs and invalid timezone offsets are rejected without panicking.
pub(super) fn parse_iso_date_ms(raw: &str) -> Option<i64> {
    let s = raw.trim();
    if s.is_empty() || !s.is_ascii() {
        return None;
    }
    let bytes = s.as_bytes();
    // YYYY
    if bytes.len() == 4 {
        let year = i64::from(parse_u32_ascii(bytes)?);
        return days_from_civil(year, 1, 1).checked_mul(86_400_000);
    }
    // YYYY-MM
    if bytes.len() == 7 && bytes.get(4) == Some(&b'-') {
        let year = i64::from(parse_u32_ascii(bytes.get(0..4)?)?);
        let month = parse_u32_ascii(bytes.get(5..7)?)?;
        if !(1..=12).contains(&month) {
            return None;
        }
        return days_from_civil(year, month, 1).checked_mul(86_400_000);
    }
    // At least YYYY-MM-DD
    if bytes.len() < 10 || bytes.get(4) != Some(&b'-') || bytes.get(7) != Some(&b'-') {
        return None;
    }
    let year = i64::from(parse_u32_ascii(bytes.get(0..4)?)?);
    let month = parse_u32_ascii(bytes.get(5..7)?)?;
    let day = parse_u32_ascii(bytes.get(8..10)?)?;
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }
    if bytes.len() == 10 {
        return days_from_civil(year, month, day).checked_mul(86_400_000);
    }

    let sep = *bytes.get(10)?;
    if sep != b'T' && sep != b't' && sep != b' ' {
        return None;
    }
    // At least HH:MM (len >= 16)
    if bytes.len() < 16 || bytes.get(13) != Some(&b':') {
        return None;
    }
    let hour = i64::from(parse_u32_ascii(bytes.get(11..13)?)?);
    let minute = i64::from(parse_u32_ascii(bytes.get(14..16)?)?);
    let mut idx = 16;
    let mut second: i64 = 0;
    let mut millis: i64 = 0;

    if bytes.get(idx) == Some(&b':') {
        if bytes.len() < 19 {
            return None;
        }
        second = i64::from(parse_u32_ascii(bytes.get(17..19)?)?);
        idx = 19;
        if bytes.get(idx) == Some(&b'.') {
            idx += 1;
            let frac_start = idx;
            while idx < bytes.len() && bytes[idx].is_ascii_digit() {
                idx += 1;
            }
            if idx == frac_start {
                return None;
            }
            let frac = bytes.get(frac_start..idx)?;
            let mut scale = 100_i64;
            for &b in frac.iter().take(3) {
                millis += i64::from(b - b'0') * scale;
                scale /= 10;
            }
        }
    }

    let valid_time = (hour <= 23 && minute <= 59 && second <= 59)
        || (hour == 24 && minute == 0 && second == 0 && millis == 0);
    if !valid_time {
        return None;
    }

    if idx == bytes.len() {
        let total_secs = local_datetime_to_epoch_secs(year, month, day, hour, minute, second)?;
        return total_secs.checked_mul(1_000)?.checked_add(millis);
    }

    let tz_offset_secs: i64 = match bytes[idx] {
        b'Z' | b'z' => {
            if idx + 1 != bytes.len() {
                return None;
            }
            0
        }
        b'+' | b'-' => {
            let sign = if bytes[idx] == b'+' { 1_i64 } else { -1_i64 };
            let rest = bytes.get(idx + 1..)?;
            let (th, tm) = if rest.len() == 5 && rest.get(2) == Some(&b':') {
                (
                    i64::from(parse_u32_ascii(rest.get(0..2)?)?),
                    i64::from(parse_u32_ascii(rest.get(3..5)?)?),
                )
            } else if rest.len() == 4 {
                (
                    i64::from(parse_u32_ascii(rest.get(0..2)?)?),
                    i64::from(parse_u32_ascii(rest.get(2..4)?)?),
                )
            } else {
                return None;
            };
            if th > 23 || tm > 59 {
                return None;
            }
            sign * (th * 3_600 + tm * 60)
        }
        _ => return None,
    };

    let days = days_from_civil(year, month, day);
    let total_secs = days
        .checked_mul(86_400)?
        .checked_add(hour * 3_600 + minute * 60 + second)?
        .checked_sub(tz_offset_secs)?;
    total_secs.checked_mul(1_000)?.checked_add(millis)
}

#[cfg(unix)]
fn local_datetime_to_epoch_secs(
    year: i64,
    month: u32,
    day: u32,
    hour: i64,
    minute: i64,
    second: i64,
) -> Option<i64> {
    let tm_year = i32::try_from(year.checked_sub(1900)?).ok()?;
    let tm_mon = i32::try_from(month.checked_sub(1)?).ok()?;
    let tm_mday = i32::try_from(day).ok()?;
    let tm_hour = i32::try_from(hour).ok()?;
    let tm_min = i32::try_from(minute).ok()?;
    let tm_sec = i32::try_from(second).ok()?;

    // SAFETY: `libc::tm` is a plain C struct; zero-initialization is valid before
    // setting calendar fields and handing a valid `&mut libc::tm` to `libc::mktime`.
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    tm.tm_year = tm_year;
    tm.tm_mon = tm_mon;
    tm.tm_mday = tm_mday;
    tm.tm_hour = tm_hour;
    tm.tm_min = tm_min;
    tm.tm_sec = tm_sec;
    tm.tm_isdst = -1;
    tm.tm_wday = -1;

    // SAFETY: `&mut tm` is a valid, initialized `libc::tm`; `mktime` honors `TZ`.
    let epoch = unsafe { libc::mktime(&mut tm) };
    if epoch == -1 && tm.tm_wday < 0 {
        return None;
    }
    #[allow(
        clippy::useless_conversion,
        reason = "libc::time_t width varies across Unix targets (i32 vs i64)"
    )]
    i64::try_from(epoch).ok()
}

#[cfg(not(unix))]
fn local_datetime_to_epoch_secs(
    year: i64,
    month: u32,
    day: u32,
    hour: i64,
    minute: i64,
    second: i64,
) -> Option<i64> {
    days_from_civil(year, month, day)
        .checked_mul(86_400)?
        .checked_add(hour * 3_600 + minute * 60 + second)
}

fn parse_u32_ascii(bytes: &[u8]) -> Option<u32> {
    if bytes.is_empty() {
        return None;
    }
    let mut val: u32 = 0;
    for &b in bytes {
        if !b.is_ascii_digit() {
            return None;
        }
        val = val.checked_mul(10)?.checked_add(u32::from(b - b'0'))?;
    }
    Some(val)
}

/// Howard Hinnant `days_from_civil` (days since 1970-01-01).
fn days_from_civil(year: i64, month: u32, day: u32) -> i64 {
    let y = if month <= 2 { year - 1 } else { year };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = (y - era * 400) as u64;
    let m = u64::from(month);
    let d = u64::from(day);
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe.cast_signed() - 719_468
}

pub(super) fn execute_council_json(args: &[String]) -> (String, u8) {
    let result = match args.first().map(String::as_str) {
        None => Err(CouncilError::new(
            "MISSING_SUBCOMMAND",
            "Usage: t3-council.mjs <plan|prepare-r2|verify-r0> [options]",
        )),
        Some("plan") => plan::handle_plan(&args[1..]),
        Some("prepare-r2") => blind::handle_prepare_r2(&args[1..]),
        Some("verify-r0") => blind::handle_verify_r0(&args[1..]),
        Some(other) => Err(CouncilError::new(
            "INVALID_SUBCOMMAND",
            format!("Unknown subcommand \"{other}\" (expected: plan|prepare-r2|verify-r0)"),
        )),
    };

    match result {
        Ok(json) => (json, 0),
        Err(err) => (err.to_pretty_json(), 2),
    }
}

pub fn run_council_cmd(args: &[String]) -> ExitCode {
    let (json, code) = execute_council_json(args);
    let mut stdout = io::stdout().lock();
    let _ = stdout.write_all(json.as_bytes());
    let _ = stdout.write_all(b"\n");
    let _ = stdout.flush();
    ExitCode::from(code)
}
