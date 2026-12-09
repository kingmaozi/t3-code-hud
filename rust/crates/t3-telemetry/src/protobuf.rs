//! Zero-copy Protobuf wire-format decoder and Antigravity (`steps.metadata`) extractor.
//!
//! Aligns with `parseProtoSimple`, `protoTimestampSec`, and `readAntigravityConvDb`
//! in `src/backend.cjs`.

use serde::{Deserialize, Serialize};
use std::fmt;

/// Maximum permitted nesting depth for submessage decoding to prevent stack overflow.
pub const MAX_PROTO_DEPTH: usize = 8;

/// Maximum permitted total wire fields decoded for a single Protobuf payload.
pub const MAX_PROTO_FIELDS: usize = 4_096;

/// Maximum permitted byte length for a single Protobuf payload (`1 MiB`).
pub const MAX_PROTO_BYTES: usize = 1024 * 1024;

/// Errors returned when decoding malformed, oversized, or overly nested Protobuf payloads.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProtoError {
    /// A varint was truncated before its terminating byte or exceeded 10 bytes.
    InvalidVarint,
    /// Wire tag had field number 0, which is invalid in Protobuf.
    InvalidFieldNumber,
    /// Unsupported wire type (only 0, 1, 2, 5 are accepted).
    UnsupportedWireType(u8),
    /// A fixed-width or length-delimited field extended past the end of the slice.
    TruncatedPayload,
    /// Submessage nesting exceeded [`MAX_PROTO_DEPTH`].
    MaxDepthExceeded {
        /// Configured recursion ceiling.
        max_depth: usize,
    },
    /// Decoded wire field count exceeded [`MAX_PROTO_FIELDS`].
    MaxFieldsExceeded {
        /// Configured field-count ceiling.
        max_fields: usize,
    },
    /// Input slice length exceeded [`MAX_PROTO_BYTES`].
    PayloadTooLarge {
        /// Actual byte length of the payload.
        actual: usize,
        /// Configured maximum byte length.
        max_bytes: usize,
    },
}

impl fmt::Display for ProtoError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidVarint => write!(f, "invalid or truncated protobuf varint"),
            Self::InvalidFieldNumber => write!(f, "invalid protobuf field number 0"),
            Self::UnsupportedWireType(w) => write!(f, "unsupported protobuf wire type {w}"),
            Self::TruncatedPayload => write!(f, "truncated protobuf field payload"),
            Self::MaxDepthExceeded { max_depth } => {
                write!(f, "protobuf nesting depth exceeded maximum of {max_depth}")
            }
            Self::MaxFieldsExceeded { max_fields } => {
                write!(f, "protobuf field count exceeded maximum of {max_fields}")
            }
            Self::PayloadTooLarge { actual, max_bytes } => {
                write!(
                    f,
                    "protobuf payload size {actual} bytes exceeded maximum of {max_bytes} bytes"
                )
            }
        }
    }
}

impl std::error::Error for ProtoError {}

/// Decoded zero-copy Protobuf wire value.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProtoValue<'a> {
    /// Wire type 0 (varint).
    Varint(u64),
    /// Wire type 1 (64-bit little-endian raw bits; interpret as `f64::from_bits` if needed).
    Fixed64(u64),
    /// Wire type 2 (zero-copy byte slice).
    Bytes(&'a [u8]),
    /// Wire type 5 (32-bit little-endian raw bits; interpret as `f32::from_bits` if needed).
    Fixed32(u32),
}

impl<'a> ProtoValue<'a> {
    /// Returns the numeric value if this field is a varint.
    #[must_use]
    pub const fn as_u64(self) -> Option<u64> {
        match self {
            Self::Varint(v) => Some(v),
            Self::Fixed64(_) | Self::Bytes(_) | Self::Fixed32(_) => None,
        }
    }

    /// Returns the raw byte slice if this field is length-delimited.
    #[must_use]
    pub const fn as_bytes(self) -> Option<&'a [u8]> {
        match self {
            Self::Bytes(b) => Some(b),
            Self::Varint(_) | Self::Fixed64(_) | Self::Fixed32(_) => None,
        }
    }

    /// Returns a UTF-8 string view if this field is valid UTF-8 length-delimited bytes.
    #[must_use]
    pub fn as_str(self) -> Option<&'a str> {
        self.as_bytes().and_then(|b| std::str::from_utf8(b).ok())
    }

    /// Interprets fixed64 bits as an IEEE-754 `f64`.
    #[must_use]
    pub const fn as_f64(self) -> Option<f64> {
        match self {
            Self::Fixed64(bits) => Some(f64::from_bits(bits)),
            Self::Varint(_) | Self::Bytes(_) | Self::Fixed32(_) => None,
        }
    }

    /// Interprets fixed32 bits as an IEEE-754 `f32`.
    #[must_use]
    pub const fn as_f32(self) -> Option<f32> {
        match self {
            Self::Fixed32(bits) => Some(f32::from_bits(bits)),
            Self::Varint(_) | Self::Fixed64(_) | Self::Bytes(_) => None,
        }
    }
}

/// A single decoded wire field borrowing directly from the input slice.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProtoField<'a> {
    /// Protobuf field number (`>= 1`).
    pub field_number: u32,
    /// Borrowed field value.
    pub value: ProtoValue<'a>,
}

/// Zero-copy iterator over top-level Protobuf fields in a byte slice.
#[derive(Debug, Clone)]
pub struct ProtoFieldIter<'a> {
    buf: &'a [u8],
    pos: usize,
}

impl<'a> ProtoFieldIter<'a> {
    /// Creates an iterator starting at byte 0 of `buf`.
    #[must_use]
    pub const fn new(buf: &'a [u8]) -> Self {
        Self { buf, pos: 0 }
    }

    /// Decodes the next field from the slice, returning `Ok(None)` cleanly at EOF.
    pub fn next_field(&mut self) -> Result<Option<ProtoField<'a>>, ProtoError> {
        if self.pos >= self.buf.len() {
            return Ok(None);
        }

        let tag = read_varint(self.buf, &mut self.pos)?;
        let field_u64 = tag >> 3;
        if field_u64 == 0 || field_u64 > u64::from(u32::MAX) {
            return Err(ProtoError::InvalidFieldNumber);
        }
        let field_number = field_u64 as u32;
        let wire = (tag & 0x07) as u8;

        let value = match wire {
            0 => {
                let v = read_varint(self.buf, &mut self.pos)?;
                ProtoValue::Varint(v)
            }
            1 => {
                let end = self
                    .pos
                    .checked_add(8)
                    .ok_or(ProtoError::TruncatedPayload)?;
                let slice = self
                    .buf
                    .get(self.pos..end)
                    .ok_or(ProtoError::TruncatedPayload)?;
                let mut bytes = [0_u8; 8];
                bytes.copy_from_slice(slice);
                self.pos = end;
                ProtoValue::Fixed64(u64::from_le_bytes(bytes))
            }
            2 => {
                let len_u64 = read_varint(self.buf, &mut self.pos)?;
                let len = usize::try_from(len_u64).map_err(|_| ProtoError::TruncatedPayload)?;
                let end = self
                    .pos
                    .checked_add(len)
                    .ok_or(ProtoError::TruncatedPayload)?;
                let slice = self
                    .buf
                    .get(self.pos..end)
                    .ok_or(ProtoError::TruncatedPayload)?;
                self.pos = end;
                ProtoValue::Bytes(slice)
            }
            5 => {
                let end = self
                    .pos
                    .checked_add(4)
                    .ok_or(ProtoError::TruncatedPayload)?;
                let slice = self
                    .buf
                    .get(self.pos..end)
                    .ok_or(ProtoError::TruncatedPayload)?;
                let mut bytes = [0_u8; 4];
                bytes.copy_from_slice(slice);
                self.pos = end;
                ProtoValue::Fixed32(u32::from_le_bytes(bytes))
            }
            other => return Err(ProtoError::UnsupportedWireType(other)),
        };

        Ok(Some(ProtoField {
            field_number,
            value,
        }))
    }
}

/// Decodes all top-level wire fields in `buf` with explicit byte-length, nesting depth,
/// and field-count guards (`buf.len() <= MAX_PROTO_BYTES`, `depth <= MAX_PROTO_DEPTH`,
/// fields `<= MAX_PROTO_FIELDS`).
pub fn decode_proto_nested(buf: &[u8], depth: usize) -> Result<Vec<ProtoField<'_>>, ProtoError> {
    check_proto_bounds(buf, depth)?;
    let mut iter = ProtoFieldIter::new(buf);
    let mut fields = Vec::new();
    while let Some(field) = iter.next_field()? {
        if fields.len() >= MAX_PROTO_FIELDS {
            return Err(ProtoError::MaxFieldsExceeded {
                max_fields: MAX_PROTO_FIELDS,
            });
        }
        fields.push(field);
    }
    Ok(fields)
}

/// Decodes all top-level wire fields in `buf` at root depth `0`.
pub fn decode_proto_fields(buf: &[u8]) -> Result<Vec<ProtoField<'_>>, ProtoError> {
    decode_proto_nested(buf, 0)
}

/// Decodes a nested submessage slice while incrementing recursion depth.
pub fn decode_submessage(
    buf: &[u8],
    parent_depth: usize,
) -> Result<Vec<ProtoField<'_>>, ProtoError> {
    decode_proto_nested(buf, parent_depth.saturating_add(1))
}

/// Decodes a Protobuf `google.protobuf.Timestamp`-shaped submessage (`f1=seconds, f2=nanos`) into seconds.
pub fn decode_proto_timestamp_sec(buf: &[u8], depth: usize) -> Result<Option<f64>, ProtoError> {
    let mut field_budget = 0_usize;
    decode_proto_timestamp_sec_streaming(buf, depth, &mut field_budget)
}

fn check_proto_bounds(buf: &[u8], depth: usize) -> Result<(), ProtoError> {
    if buf.len() > MAX_PROTO_BYTES {
        return Err(ProtoError::PayloadTooLarge {
            actual: buf.len(),
            max_bytes: MAX_PROTO_BYTES,
        });
    }
    if depth > MAX_PROTO_DEPTH {
        return Err(ProtoError::MaxDepthExceeded {
            max_depth: MAX_PROTO_DEPTH,
        });
    }
    Ok(())
}

fn consume_field_budget(field_count: &mut usize) -> Result<(), ProtoError> {
    let next = field_count.saturating_add(1);
    if next > MAX_PROTO_FIELDS {
        return Err(ProtoError::MaxFieldsExceeded {
            max_fields: MAX_PROTO_FIELDS,
        });
    }
    *field_count = next;
    Ok(())
}

fn decode_proto_timestamp_sec_streaming(
    buf: &[u8],
    depth: usize,
    field_count: &mut usize,
) -> Result<Option<f64>, ProtoError> {
    check_proto_bounds(buf, depth)?;
    let mut iter = ProtoFieldIter::new(buf);
    let mut seconds: Option<u64> = None;
    let mut nanos: u64 = 0;

    while let Some(field) = iter.next_field()? {
        consume_field_budget(field_count)?;
        match (field.field_number, field.value) {
            (1, ProtoValue::Varint(v)) if seconds.is_none() => seconds = Some(v),
            (2, ProtoValue::Varint(v)) if nanos == 0 => nanos = v,
            _ => {}
        }
    }

    match seconds {
        Some(sec) if sec > 0 => Ok(Some((sec as f64) + (nanos as f64) / 1_000_000_000.0)),
        _ => Ok(None),
    }
}

/// Token usage extracted from Antigravity `steps.metadata` field 9 (`f9`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgyStepUsage {
    /// `f9.2`: uncached input tokens.
    pub uncached: u64,
    /// `f9.5`: cache-read input tokens.
    pub cache_read: u64,
    /// `f9.4`: cache-write input tokens.
    pub cache_write: u64,
    /// `f9.3`: raw total output tokens.
    pub output_total: u64,
    /// `f9.9`: reasoning tokens.
    pub reasoning: u64,
    /// `f9.10`: visible output tokens.
    pub visible_out: u64,
    /// Effective output tokens: `max(f9.3, reasoning + visible_out)`.
    pub output: u64,
}

impl AgyStepUsage {
    /// Total prompt tokens (`uncached + cache_read + cache_write`).
    #[must_use]
    pub const fn prompt_total(self) -> u64 {
        self.uncached
            .saturating_add(self.cache_read)
            .saturating_add(self.cache_write)
    }

    /// Total prompt + effective output tokens.
    #[must_use]
    pub const fn total_tokens(self) -> u64 {
        self.prompt_total().saturating_add(self.output)
    }
}

/// Structured Antigravity `steps.metadata` decoded without copying wire slices.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgyStepMetadata {
    /// `f1`: step creation / API start timestamp (Unix seconds).
    pub t1_sec: Option<f64>,
    /// `f6`: streaming text decode start timestamp (Unix seconds).
    pub t6_sec: Option<f64>,
    /// `f7` (falling back to `f8`): step completion timestamp (Unix seconds).
    pub t7_sec: Option<f64>,
    /// Derived event timestamp in Unix milliseconds (`t7 ?? t6 ?? t1` if `>= 2000-01-01`).
    pub event_ms: Option<f64>,
    /// `f9`: merged usage submessage, if present.
    pub usage: Option<AgyStepUsage>,
    /// `f24.{12|8}` normalized model identifier (skipping `MODEL_*` placeholders).
    pub model: Option<String>,
}

const EPOCH_2000_MS: f64 = 946_684_800_000.0;

/// Extracts Antigravity `steps.metadata` fields (`f1/f6/f7/f8`, `f9`, `f24.{12|8}`) using zero-copy slices.
pub fn decode_agy_step_metadata(buf: &[u8]) -> Result<AgyStepMetadata, ProtoError> {
    decode_agy_step_metadata_at_depth(buf, 0)
}

/// Same as [`decode_agy_step_metadata`], allowing callers to start from a specified nesting depth.
///
/// Streams top-level and nested fields via [`ProtoFieldIter`] without collecting all fields into
/// an intermediate `Vec`, enforcing [`MAX_PROTO_BYTES`], [`MAX_PROTO_DEPTH`], and [`MAX_PROTO_FIELDS`].
pub fn decode_agy_step_metadata_at_depth(
    buf: &[u8],
    depth: usize,
) -> Result<AgyStepMetadata, ProtoError> {
    check_proto_bounds(buf, depth)?;

    let mut field_count: usize = 0;
    let child_depth = depth.saturating_add(1);

    let mut f1_bytes: Option<&[u8]> = None;
    let mut f6_bytes: Option<&[u8]> = None;
    let mut f7_bytes: Option<&[u8]> = None;
    let mut f8_bytes: Option<&[u8]> = None;
    let mut f24_bytes: Option<&[u8]> = None;
    let mut usage_acc = AgyUsageAccumulator::default();

    let mut iter = ProtoFieldIter::new(buf);
    while let Some(field) = iter.next_field()? {
        consume_field_budget(&mut field_count)?;
        let ProtoValue::Bytes(slice) = field.value else {
            continue;
        };
        match field.field_number {
            1 if f1_bytes.is_none() => f1_bytes = Some(slice),
            6 if f6_bytes.is_none() => f6_bytes = Some(slice),
            7 if f7_bytes.is_none() => f7_bytes = Some(slice),
            8 if f8_bytes.is_none() => f8_bytes = Some(slice),
            9 => usage_acc.merge_chunk(slice, child_depth, &mut field_count)?,
            24 if f24_bytes.is_none() => f24_bytes = Some(slice),
            _ => {}
        }
    }

    let t1_sec = match f1_bytes {
        Some(b) => decode_proto_timestamp_sec_streaming(b, child_depth, &mut field_count)?,
        None => None,
    };
    let t6_sec = match f6_bytes {
        Some(b) => decode_proto_timestamp_sec_streaming(b, child_depth, &mut field_count)?,
        None => None,
    };
    let t7_sec = match f7_bytes.or(f8_bytes) {
        Some(b) => decode_proto_timestamp_sec_streaming(b, child_depth, &mut field_count)?,
        None => None,
    };

    let ev_sec = t7_sec.or(t6_sec).or(t1_sec);
    let event_ms = ev_sec.and_then(|s| {
        let ms = s * 1_000.0;
        if ms.is_finite() && ms >= EPOCH_2000_MS {
            Some(ms)
        } else {
            None
        }
    });

    let usage = usage_acc.into_usage();

    let model = match f24_bytes {
        Some(b) => decode_agy_model_name(b, child_depth, &mut field_count)?,
        None => None,
    };

    Ok(AgyStepMetadata {
        t1_sec,
        t6_sec,
        t7_sec,
        event_ms,
        usage,
        model,
    })
}

#[derive(Default)]
struct AgyUsageAccumulator {
    seen: bool,
    uncached: u64,
    cache_read: u64,
    cache_write: u64,
    output_total: u64,
    reasoning: u64,
    visible_out: u64,
}

impl AgyUsageAccumulator {
    // Merge multiple f9 chunks in wire order; later fields supersede earlier values (lastNum semantics).
    fn merge_chunk(
        &mut self,
        chunk: &[u8],
        depth: usize,
        field_count: &mut usize,
    ) -> Result<(), ProtoError> {
        check_proto_bounds(chunk, depth)?;
        self.seen = true;
        let mut iter = ProtoFieldIter::new(chunk);
        while let Some(field) = iter.next_field()? {
            consume_field_budget(field_count)?;
            let ProtoValue::Varint(v) = field.value else {
                continue;
            };
            match field.field_number {
                2 => self.uncached = v,
                3 => self.output_total = v,
                4 => self.cache_write = v,
                5 => self.cache_read = v,
                9 => self.reasoning = v,
                10 => self.visible_out = v,
                _ => {}
            }
        }
        Ok(())
    }

    fn into_usage(self) -> Option<AgyStepUsage> {
        if !self.seen {
            return None;
        }
        let output = self
            .output_total
            .max(self.reasoning.saturating_add(self.visible_out));
        Some(AgyStepUsage {
            uncached: self.uncached,
            cache_read: self.cache_read,
            cache_write: self.cache_write,
            output_total: self.output_total,
            reasoning: self.reasoning,
            visible_out: self.visible_out,
            output,
        })
    }
}

fn decode_agy_model_name(
    buf: &[u8],
    depth: usize,
    field_count: &mut usize,
) -> Result<Option<String>, ProtoError> {
    check_proto_bounds(buf, depth)?;
    let mut iter = ProtoFieldIter::new(buf);
    let mut f12: Option<&str> = None;
    let mut f8: Option<&str> = None;

    while let Some(field) = iter.next_field()? {
        consume_field_budget(field_count)?;
        if let Some(text) = field.value.as_str() {
            match field.field_number {
                12 if f12.is_none() => f12 = Some(text),
                8 if f8.is_none() => f8 = Some(text),
                _ => {}
            }
        }
    }

    let chosen = f12.or(f8);
    Ok(chosen.and_then(normalize_agy_model_string))
}

fn normalize_agy_model_string(raw: &str) -> Option<String> {
    if raw.is_empty() || raw.starts_with("MODEL_") {
        return None;
    }
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.starts_with("MODEL_") {
        return None;
    }
    let mut out = String::with_capacity(trimmed.len());
    let mut prev_ws = false;
    for ch in trimmed.chars() {
        if ch.is_whitespace() {
            if !prev_ws {
                out.push('-');
                prev_ws = true;
            }
        } else {
            for lc in ch.to_lowercase() {
                out.push(lc);
            }
            prev_ws = false;
        }
    }
    if out.is_empty() { None } else { Some(out) }
}

fn read_varint(buf: &[u8], pos: &mut usize) -> Result<u64, ProtoError> {
    let mut value: u64 = 0;
    let mut shift: u32 = 0;

    for i in 0..10_usize {
        let Some(&byte) = buf.get(*pos) else {
            return Err(ProtoError::InvalidVarint);
        };
        *pos += 1;

        // 10th byte may only carry bit 0 for a valid 64-bit unsigned varint.
        if i == 9 && byte > 1 {
            return Err(ProtoError::InvalidVarint);
        }

        value |= u64::from(byte & 0x7f) << shift;
        if (byte & 0x80) == 0 {
            return Ok(value);
        }
        shift += 7;
    }

    Err(ProtoError::InvalidVarint)
}

/// Helper for encoding varints in tests or fixtures (also exposed for callers needing round-trip tests).
#[must_use]
pub fn encode_varint(mut value: u64) -> Vec<u8> {
    let mut out = Vec::with_capacity(10);
    loop {
        let mut byte = (value & 0x7f) as u8;
        value >>= 7;
        if value != 0 {
            byte |= 0x80;
        }
        out.push(byte);
        if value == 0 {
            break;
        }
    }
    out
}

/// Encodes a Protobuf field tag (`(field_number << 3) | wire_type`).
#[must_use]
pub fn encode_tag(field_number: u32, wire_type: u8) -> Vec<u8> {
    encode_varint((u64::from(field_number) << 3) | u64::from(wire_type & 0x07))
}

/// Encodes a length-delimited field (`wire_type = 2`).
#[must_use]
pub fn encode_bytes_field(field_number: u32, payload: &[u8]) -> Vec<u8> {
    let mut out = encode_tag(field_number, 2);
    out.extend_from_slice(&encode_varint(payload.len() as u64));
    out.extend_from_slice(payload);
    out
}

/// Encodes a varint field (`wire_type = 0`).
#[must_use]
pub fn encode_varint_field(field_number: u32, value: u64) -> Vec<u8> {
    let mut out = encode_tag(field_number, 0);
    out.extend_from_slice(&encode_varint(value));
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn encode_timestamp(sec: u64, nanos: u64) -> Vec<u8> {
        let mut buf = encode_varint_field(1, sec);
        buf.extend_from_slice(&encode_varint_field(2, nanos));
        buf
    }

    #[test]
    fn decodes_valid_agy_metadata_with_usage_timestamps_and_model() -> Result<(), ProtoError> {
        let t1 = encode_timestamp(1_760_000_000, 250_000_000);
        let t6 = encode_timestamp(1_760_000_001, 500_000_000);
        let t7 = encode_timestamp(1_760_000_003, 500_000_000);

        // Split f9 across two length-delimited chunks to exercise Protobuf submessage merge.
        let mut usage_chunk_a = Vec::new();
        usage_chunk_a.extend_from_slice(&encode_varint_field(2, 1_200)); // uncached
        usage_chunk_a.extend_from_slice(&encode_varint_field(5, 8_000)); // cache_read
        usage_chunk_a.extend_from_slice(&encode_varint_field(4, 300)); // cache_write

        let mut usage_chunk_b = Vec::new();
        usage_chunk_b.extend_from_slice(&encode_varint_field(3, 100)); // output_total (smaller than reasoning + visible)
        usage_chunk_b.extend_from_slice(&encode_varint_field(9, 120)); // reasoning
        usage_chunk_b.extend_from_slice(&encode_varint_field(10, 80)); // visible_out

        // f24: field 8 is placeholder, field 12 has real model name (preferred over field 8).
        let mut model_msg = encode_bytes_field(8, b"MODEL_PLACEHOLDER");
        model_msg.extend_from_slice(&encode_bytes_field(12, b"  Gemini 4 Neon  "));

        let mut root = Vec::new();
        root.extend_from_slice(&encode_bytes_field(1, &t1));
        root.extend_from_slice(&encode_bytes_field(6, &t6));
        root.extend_from_slice(&encode_bytes_field(7, &t7));
        root.extend_from_slice(&encode_bytes_field(9, &usage_chunk_a));
        root.extend_from_slice(&encode_bytes_field(9, &usage_chunk_b));
        root.extend_from_slice(&encode_bytes_field(24, &model_msg));

        let meta = decode_agy_step_metadata(&root)?;
        assert_eq!(meta.t1_sec, Some(1_760_000_000.25));
        assert_eq!(meta.t6_sec, Some(1_760_000_001.5));
        assert_eq!(meta.t7_sec, Some(1_760_000_003.5));
        assert_eq!(meta.event_ms, Some(1_760_000_003_500.0));
        assert_eq!(meta.model.as_deref(), Some("gemini-4-neon"));

        let usage = meta.usage.ok_or(ProtoError::TruncatedPayload)?;
        assert_eq!(usage.uncached, 1_200);
        assert_eq!(usage.cache_read, 8_000);
        assert_eq!(usage.cache_write, 300);
        assert_eq!(usage.reasoning, 120);
        assert_eq!(usage.visible_out, 80);
        // max(f9.3=100, reasoning+visible=200) == 200
        assert_eq!(usage.output, 200);
        Ok(())
    }

    #[test]
    fn skips_model_placeholder_and_handles_fixed_wire_types() -> Result<(), ProtoError> {
        let model_msg = encode_bytes_field(8, b"MODEL_UNKNOWN");
        let mut root = encode_bytes_field(24, &model_msg);
        // Add a fixed64 (wire 1) and fixed32 (wire 5) to verify wire coverage.
        root.extend_from_slice(&encode_tag(30, 1));
        root.extend_from_slice(&42.5_f64.to_le_bytes());
        root.extend_from_slice(&encode_tag(31, 5));
        root.extend_from_slice(&3.25_f32.to_le_bytes());

        let fields = decode_proto_fields(&root)?;
        assert_eq!(fields.len(), 3);
        assert_eq!(fields[1].value.as_f64(), Some(42.5));
        assert_eq!(fields[2].value.as_f32(), Some(3.25));

        let meta = decode_agy_step_metadata(&root)?;
        assert_eq!(meta.model, None);
        Ok(())
    }

    #[test]
    fn rejects_malformed_truncated_and_overly_nested_protobufs() {
        // Truncated varint (continuation bit set at EOF)
        assert_eq!(
            decode_proto_fields(&[0x08, 0x80]),
            Err(ProtoError::InvalidVarint)
        );

        // 11-byte varint overflow
        assert_eq!(
            decode_proto_fields(&[
                0x08, 0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0x01
            ]),
            Err(ProtoError::InvalidVarint)
        );

        // Field number 0
        assert_eq!(
            decode_proto_fields(&[0x00]),
            Err(ProtoError::InvalidFieldNumber)
        );

        // Unsupported wire type 3 (start group)
        assert_eq!(
            decode_proto_fields(&[0x0b]),
            Err(ProtoError::UnsupportedWireType(3))
        );

        // Length-delimited payload declaring 100 bytes when only 2 remain
        assert_eq!(
            decode_proto_fields(&[0x12, 100, 0xaa, 0xbb]),
            Err(ProtoError::TruncatedPayload)
        );

        // Max depth guard (> MAX_PROTO_DEPTH == 8)
        let leaf = encode_varint_field(1, 7);
        assert!(decode_proto_nested(&leaf, MAX_PROTO_DEPTH).is_ok());
        assert_eq!(
            decode_proto_nested(&leaf, MAX_PROTO_DEPTH + 1),
            Err(ProtoError::MaxDepthExceeded {
                max_depth: MAX_PROTO_DEPTH
            })
        );
    }

    #[test]
    fn agy_metadata_falls_back_to_f8_timestamp_and_enforces_submessage_depth()
    -> Result<(), ProtoError> {
        let t8 = encode_timestamp(1_760_000_010, 500_000_000);
        let root = encode_bytes_field(8, &t8);
        let meta = decode_agy_step_metadata(&root)?;
        assert_eq!(meta.t7_sec, Some(1_760_000_010.5));
        assert_eq!(meta.event_ms, Some(1_760_000_010_500.0));

        // Starting at MAX_PROTO_DEPTH means decoding child f8 exceeds MAX_PROTO_DEPTH.
        assert_eq!(
            decode_agy_step_metadata_at_depth(&root, MAX_PROTO_DEPTH),
            Err(ProtoError::MaxDepthExceeded {
                max_depth: MAX_PROTO_DEPTH
            })
        );
        Ok(())
    }

    #[test]
    fn streaming_decoder_rejects_excessive_fields_and_oversized_payload_at_depth_zero()
    -> Result<(), ProtoError> {
        // Exactly MAX_PROTO_FIELDS varint fields at depth 0 succeeds cleanly.
        let mut at_limit = Vec::with_capacity(MAX_PROTO_FIELDS * 2);
        for _ in 0..MAX_PROTO_FIELDS {
            // Field 15, wire type 0 (varint), value 1 -> 2 bytes: [0x78, 0x01]
            at_limit.push(0x78);
            at_limit.push(0x01);
        }
        let ok_meta = decode_agy_step_metadata(&at_limit)?;
        assert_eq!(ok_meta.usage, None);

        // One more field (MAX_PROTO_FIELDS + 1) MUST fail immediately with MaxFieldsExceeded.
        let mut over_limit = at_limit;
        over_limit.push(0x78);
        over_limit.push(0x01);
        assert_eq!(
            decode_agy_step_metadata(&over_limit),
            Err(ProtoError::MaxFieldsExceeded {
                max_fields: MAX_PROTO_FIELDS
            })
        );
        assert_eq!(
            decode_proto_fields(&over_limit),
            Err(ProtoError::MaxFieldsExceeded {
                max_fields: MAX_PROTO_FIELDS
            })
        );

        // Oversized payload (> MAX_PROTO_BYTES) MUST be rejected before iterating.
        let oversized = vec![0x78_u8; MAX_PROTO_BYTES + 1];
        assert_eq!(
            decode_agy_step_metadata(&oversized),
            Err(ProtoError::PayloadTooLarge {
                actual: MAX_PROTO_BYTES + 1,
                max_bytes: MAX_PROTO_BYTES,
            })
        );
        Ok(())
    }
}
