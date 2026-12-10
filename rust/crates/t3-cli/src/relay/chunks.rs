//! Base64 chunk encoding, parsing, manifest validation, and reassembly for `t3-hub relay`.

use super::policy::json_as_int;
use super::util::{
    base64_decode_canonical, base64_encode, is_hex_n, lexical_normalize_path, resolve_abs_path,
    sha256_hex,
};
use super::{EXIT_ERROR, EXIT_PATH_VIOLATION, RelayError};
use regex::Regex;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fs;
use std::path::Path;
use std::sync::OnceLock;

pub const PACK_PROTOCOL_VERSION: i64 = 1;
pub const PACK_SINGLE_THRESHOLD_BYTES: usize = 49_152;
pub const PACK_DEFAULT_CHUNK_BYTES: usize = 24_576;
pub const PACK_MIN_CHUNK_BYTES: usize = 4_096;
pub const PACK_MAX_CHUNK_BYTES: usize = 32_768;
pub const PACK_DEFAULT_MAX_CHUNKS: usize = 6;
pub const PACK_MIN_MAX_CHUNKS: usize = 1;
pub const PACK_MAX_MAX_CHUNKS: usize = 10;

pub struct EncodedChunk {
    pub markdown: String,
    pub b64_bytes: usize,
}

pub struct ParsedChunk {
    pub index: usize,
    pub total_chunks: usize,
    pub raw_bytes: usize,
    pub sha256: String,
    pub raw_buf: Vec<u8>,
}

pub struct ChunkPayloadInput {
    pub source_label: String,
    pub file_name: Option<String>,
    pub text: String,
}

fn chunk_header_re() -> Option<&'static Regex> {
    static RE: OnceLock<Option<Regex>> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r"<!--\s*T3_DOTS_CHUNK\s+index=([0-9]+)/([0-9]+)\s+rawBytes=([0-9]+)\s+sha256=([0-9a-f]{64})\s+encoding=base64\s*-->",
        )
        .ok()
    })
    .as_ref()
}

fn chunk_footer_re() -> Option<&'static Regex> {
    static RE: OnceLock<Option<Regex>> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"<!--\s*/T3_DOTS_CHUNK\s+index=([0-9]+)/([0-9]+)\s*-->").ok())
        .as_ref()
}

pub fn cleanup_stale_pack_artifacts(abs_chunk_dir: Option<&Path>, abs_out_path: Option<&Path>) {
    static RE_CHUNK: OnceLock<Option<Regex>> = OnceLock::new();
    let chunk_re = RE_CHUNK
        .get_or_init(|| Regex::new(r"^chunk_[0-9]+\.md$").ok())
        .as_ref();

    let norm_dir = abs_chunk_dir.map(lexical_normalize_path);
    let mut dir_is_symlink = false;
    if let Some(ref dir) = norm_dir
        && let Ok(meta) = fs::symlink_metadata(dir)
    {
        if meta.file_type().is_symlink() {
            dir_is_symlink = true;
        } else if meta.is_dir()
            && let Ok(entries) = fs::read_dir(dir)
        {
            for entry in entries.flatten() {
                let name = entry.file_name().to_string_lossy().into_owned();
                let is_chunk =
                    name == "manifest.json" || chunk_re.is_some_and(|re| re.is_match(&name));
                if is_chunk {
                    let target = entry.path();
                    if let Ok(lst) = fs::symlink_metadata(&target)
                        && (lst.is_file() || lst.file_type().is_symlink())
                    {
                        let _ = fs::remove_file(&target);
                    }
                }
            }
        }
    }

    if let Some(out) = abs_out_path {
        let norm_out = lexical_normalize_path(out);
        let inside_symlink_dir = dir_is_symlink
            && norm_dir
                .as_deref()
                .is_some_and(|d| norm_out.starts_with(d) && norm_out != d);
        if !inside_symlink_dir
            && let Ok(lst) = fs::symlink_metadata(&norm_out)
            && (lst.is_file() || lst.file_type().is_symlink())
        {
            let _ = fs::remove_file(&norm_out);
        }
    }
}

pub fn encode_base64_chunk_markdown(
    index: usize,
    total_chunks: usize,
    raw_buf: &[u8],
    sha256: &str,
) -> Result<EncodedChunk, RelayError> {
    if index < 1 || total_chunks < 1 || index > total_chunks {
        return Err(RelayError::new(
            "INVALID_CHUNK_INDEX",
            "Invalid chunk index or totalChunks",
            EXIT_ERROR,
        ));
    }
    let b64_raw = base64_encode(raw_buf);
    let mut wrapped = String::with_capacity(b64_raw.len() + b64_raw.len() / 76 + 1);
    for (i, chunk) in b64_raw.as_bytes().chunks(76).enumerate() {
        if i > 0 {
            wrapped.push('\n');
        }
        if let Ok(s) = std::str::from_utf8(chunk) {
            wrapped.push_str(s);
        }
    }
    let markdown = format!(
        "<!-- T3_DOTS_CHUNK index={index}/{total_chunks} rawBytes={} sha256={sha256} encoding=base64 -->\n```text\n{wrapped}\n```\n<!-- /T3_DOTS_CHUNK index={index}/{total_chunks} -->\n",
        raw_buf.len()
    );
    Ok(EncodedChunk {
        markdown,
        b64_bytes: b64_raw.len(),
    })
}

pub fn parse_chunk_markdown(text: &str, source_label: &str) -> Result<ParsedChunk, RelayError> {
    if text.trim().is_empty() {
        return Err(RelayError::new(
            "CHUNK_FORMAT_INVALID",
            format!("{source_label}: empty chunk payload"),
            EXIT_ERROR,
        ));
    }
    let Some(header_re) = chunk_header_re() else {
        return Err(RelayError::new(
            "INTERNAL_ERROR",
            "Regex init failed",
            EXIT_ERROR,
        ));
    };
    let Some(footer_re) = chunk_footer_re() else {
        return Err(RelayError::new(
            "INTERNAL_ERROR",
            "Regex init failed",
            EXIT_ERROR,
        ));
    };
    let Some(h_caps) = header_re.captures(text) else {
        return Err(RelayError::new(
            "CHUNK_FORMAT_INVALID",
            format!("{source_label}: missing or malformed T3_DOTS_CHUNK header"),
            EXIT_ERROR,
        ));
    };
    let Some(h_whole) = h_caps.get(0) else {
        return Err(RelayError::new(
            "CHUNK_FORMAT_INVALID",
            format!("{source_label}: missing T3_DOTS_CHUNK header"),
            EXIT_ERROR,
        ));
    };
    let Some(f_caps) = footer_re.captures(text) else {
        return Err(RelayError::new(
            "CHUNK_FORMAT_INVALID",
            format!("{source_label}: missing or malformed T3_DOTS_CHUNK closing marker"),
            EXIT_ERROR,
        ));
    };
    let Some(f_whole) = f_caps.get(0) else {
        return Err(RelayError::new(
            "CHUNK_FORMAT_INVALID",
            format!("{source_label}: missing T3_DOTS_CHUNK closing marker"),
            EXIT_ERROR,
        ));
    };
    if f_whole.start() < h_whole.end() {
        return Err(RelayError::new(
            "CHUNK_FORMAT_INVALID",
            format!("{source_label}: missing or malformed T3_DOTS_CHUNK closing marker"),
            EXIT_ERROR,
        ));
    }

    if !text[..h_whole.start()].trim().is_empty() || !text[f_whole.end()..].trim().is_empty() {
        return Err(RelayError::new(
            "CHUNK_EXTRA_WRAPPER",
            format!("{source_label}: unexpected unverified content outside T3_DOTS_CHUNK markers"),
            EXIT_ERROR,
        ));
    }

    let index: usize = h_caps
        .get(1)
        .and_then(|m| m.as_str().parse().ok())
        .unwrap_or(0);
    let total_chunks: usize = h_caps
        .get(2)
        .and_then(|m| m.as_str().parse().ok())
        .unwrap_or(0);
    let raw_bytes: usize = h_caps
        .get(3)
        .and_then(|m| m.as_str().parse().ok())
        .unwrap_or(usize::MAX);
    let expected_sha = h_caps.get(4).map_or("", |m| m.as_str());
    let footer_index: usize = f_caps
        .get(1)
        .and_then(|m| m.as_str().parse().ok())
        .unwrap_or(0);
    let footer_total: usize = f_caps
        .get(2)
        .and_then(|m| m.as_str().parse().ok())
        .unwrap_or(0);

    if index < 1
        || total_chunks < 1
        || index > total_chunks
        || footer_index != index
        || footer_total != total_chunks
    {
        return Err(RelayError::new(
            "CHUNK_FORMAT_INVALID",
            format!("{source_label}: chunk header/footer index mismatch"),
            EXIT_ERROR,
        ));
    }

    let body = text[h_whole.end()..f_whole.start()].trim();
    let inner_body = strip_markdown_code_fence(body);
    let clean_b64: String = inner_body.chars().filter(|c| !c.is_whitespace()).collect();

    let raw_buf = base64_decode_canonical(&clean_b64).map_err(|()| {
        RelayError::new(
            "CHUNK_BASE64_INVALID",
            format!("{source_label}: chunk #{index} contains invalid or non-canonical Base64"),
            EXIT_ERROR,
        )
    })?;

    if raw_buf.len() != raw_bytes {
        return Err(RelayError::new(
            "CHUNK_SIZE_MISMATCH",
            format!(
                "{source_label}: chunk #{index} decoded size {}B !== header rawBytes {raw_bytes}B",
                raw_buf.len()
            ),
            EXIT_ERROR,
        ));
    }
    let actual_sha = sha256_hex(&raw_buf);
    if actual_sha != expected_sha {
        return Err(RelayError::new(
            "CHUNK_SHA_MISMATCH",
            format!(
                "{source_label}: chunk #{index} SHA-256 mismatch (expected {}, got {})",
                &expected_sha[..expected_sha.len().min(12)],
                &actual_sha[..12]
            ),
            EXIT_ERROR,
        ));
    }

    Ok(ParsedChunk {
        index,
        total_chunks,
        raw_bytes,
        sha256: actual_sha,
        raw_buf,
    })
}

fn strip_markdown_code_fence(body: &str) -> &str {
    static RE_FENCE: OnceLock<Option<Regex>> = OnceLock::new();
    static RE_EMPTY_FENCE: OnceLock<Option<Regex>> = OnceLock::new();

    if let Some(re) = RE_FENCE
        .get_or_init(|| Regex::new(r"(?s)^```[A-Za-z0-9_-]*\r?\n(.*?)\r?\n```$").ok())
        .as_ref()
        && let Some(caps) = re.captures(body)
        && let Some(m) = caps.get(1)
    {
        return m.as_str();
    }
    if let Some(re) = RE_EMPTY_FENCE
        .get_or_init(|| Regex::new(r"^```[A-Za-z0-9_-]*\r?\n```$").ok())
        .as_ref()
        && re.is_match(body)
    {
        return "";
    }
    body
}

pub fn reassemble_and_verify_chunks(
    manifest: &Value,
    chunk_payloads: &[ChunkPayloadInput],
) -> Result<(Value, String), RelayError> {
    let Some(obj) = manifest.as_object() else {
        return Err(RelayError::new(
            "INVALID_MANIFEST",
            "Manifest must be a JSON object",
            EXIT_ERROR,
        ));
    };
    if obj.get("protocolVersion").and_then(json_as_int) != Some(PACK_PROTOCOL_VERSION) {
        return Err(RelayError::new(
            "INVALID_MANIFEST",
            "Unsupported manifest protocolVersion",
            EXIT_ERROR,
        ));
    }
    let Some(total_chunks_i) = obj.get("totalChunks").and_then(json_as_int) else {
        return Err(RelayError::new(
            "INVALID_MANIFEST",
            format!("Manifest totalChunks must be an integer in [1, {PACK_MAX_MAX_CHUNKS}]"),
            EXIT_ERROR,
        ));
    };
    if total_chunks_i < 1 || total_chunks_i > PACK_MAX_MAX_CHUNKS as i64 {
        return Err(RelayError::new(
            "INVALID_MANIFEST",
            format!("Manifest totalChunks must be an integer in [1, {PACK_MAX_MAX_CHUNKS}]"),
            EXIT_ERROR,
        ));
    }
    let total_chunks = total_chunks_i as usize;
    let Some(total_bytes_i) = obj.get("totalBytes").and_then(json_as_int) else {
        return Err(RelayError::new(
            "INVALID_MANIFEST",
            "Manifest totalBytes must be a non-negative integer",
            EXIT_ERROR,
        ));
    };
    if total_bytes_i < 0 {
        return Err(RelayError::new(
            "INVALID_MANIFEST",
            "Manifest totalBytes must be a non-negative integer",
            EXIT_ERROR,
        ));
    }
    let total_bytes = total_bytes_i as usize;
    let Some(total_sha) = obj
        .get("totalSha256")
        .and_then(Value::as_str)
        .filter(|s| is_hex_n(s, 64))
    else {
        return Err(RelayError::new(
            "INVALID_MANIFEST",
            "Manifest totalSha256 must be a 64-char lowercase hex digest",
            EXIT_ERROR,
        ));
    };
    let Some(chunks_arr) = obj.get("chunks").and_then(Value::as_array) else {
        return Err(RelayError::new(
            "INVALID_MANIFEST",
            format!("Manifest chunks array length must equal totalChunks ({total_chunks})"),
            EXIT_ERROR,
        ));
    };
    if chunks_arr.len() != total_chunks {
        return Err(RelayError::new(
            "INVALID_MANIFEST",
            format!("Manifest chunks array length must equal totalChunks ({total_chunks})"),
            EXIT_ERROR,
        ));
    }

    struct ManifestEntry {
        file: Option<String>,
        raw_bytes: usize,
        sha256: String,
    }
    let mut manifest_by_index: HashMap<usize, ManifestEntry> = HashMap::new();
    let mut sum_bytes: usize = 0;
    for entry in chunks_arr {
        let Some(m) = entry.as_object() else {
            return Err(RelayError::new(
                "INVALID_MANIFEST",
                "Manifest contains invalid chunk descriptor",
                EXIT_ERROR,
            ));
        };
        let Some(idx_i) = m.get("index").and_then(json_as_int) else {
            return Err(RelayError::new(
                "INVALID_MANIFEST",
                "Manifest contains invalid chunk descriptor",
                EXIT_ERROR,
            ));
        };
        if idx_i < 1 || idx_i > total_chunks as i64 {
            return Err(RelayError::new(
                "INVALID_MANIFEST",
                "Manifest contains invalid chunk descriptor",
                EXIT_ERROR,
            ));
        }
        let idx = idx_i as usize;
        let Some(rb_i) = m.get("rawBytes").and_then(json_as_int).filter(|&n| n >= 0) else {
            return Err(RelayError::new(
                "INVALID_MANIFEST",
                "Manifest contains invalid chunk descriptor",
                EXIT_ERROR,
            ));
        };
        let Some(sha) = m
            .get("sha256")
            .and_then(Value::as_str)
            .filter(|s| is_hex_n(s, 64))
        else {
            return Err(RelayError::new(
                "INVALID_MANIFEST",
                "Manifest contains invalid chunk descriptor",
                EXIT_ERROR,
            ));
        };
        if manifest_by_index.contains_key(&idx) {
            return Err(RelayError::new(
                "INVALID_MANIFEST",
                format!("Manifest contains duplicate chunk index #{idx}"),
                EXIT_ERROR,
            ));
        }
        let entry_file = match m.get("file") {
            None => None,
            Some(file_val) => Some(validate_manifest_file_field(file_val)?),
        };
        sum_bytes = sum_bytes.saturating_add(rb_i as usize);
        manifest_by_index.insert(
            idx,
            ManifestEntry {
                file: entry_file,
                raw_bytes: rb_i as usize,
                sha256: sha.to_owned(),
            },
        );
    }
    if sum_bytes != total_bytes {
        return Err(RelayError::new(
            "INVALID_MANIFEST",
            format!("Manifest chunk rawBytes sum ({sum_bytes}) !== totalBytes ({total_bytes})"),
            EXIT_ERROR,
        ));
    }

    let mut seen: BTreeMap<usize, ParsedChunk> = BTreeMap::new();
    for item in chunk_payloads {
        let parsed = parse_chunk_markdown(&item.text, &item.source_label)?;
        if parsed.total_chunks != total_chunks {
            return Err(RelayError::new(
                "CHUNK_TOTAL_MISMATCH",
                format!(
                    "{}: chunk reports totalChunks={}, expected {total_chunks}",
                    item.source_label, parsed.total_chunks
                ),
                EXIT_ERROR,
            ));
        }
        let Some(expected) = manifest_by_index.get(&parsed.index) else {
            return Err(RelayError::new(
                "CHUNK_INDEX_OUT_OF_RANGE",
                format!(
                    "{}: chunk index #{} not in manifest",
                    item.source_label, parsed.index
                ),
                EXIT_ERROR,
            ));
        };
        if seen.contains_key(&parsed.index) {
            return Err(RelayError::new(
                "CHUNK_DUPLICATE_CONFLICT",
                format!(
                    "{}: duplicate chunk index #{} detected (fail-closed)",
                    item.source_label, parsed.index
                ),
                EXIT_ERROR,
            ));
        }
        if let (Some(fname), Some(exp_file)) = (&item.file_name, &expected.file)
            && fname != exp_file
        {
            return Err(RelayError::new(
                "CHUNK_FILENAME_MISMATCH",
                format!(
                    "{}: chunk #{} was read from \"{fname}\", expected manifest entry.file \"{exp_file}\"",
                    item.source_label, parsed.index
                ),
                EXIT_ERROR,
            ));
        }
        if parsed.raw_bytes != expected.raw_bytes {
            return Err(RelayError::new(
                "CHUNK_SIZE_MISMATCH",
                format!(
                    "{}: chunk #{} rawBytes ({}) !== manifest ({})",
                    item.source_label, parsed.index, parsed.raw_bytes, expected.raw_bytes
                ),
                EXIT_ERROR,
            ));
        }
        if parsed.sha256 != expected.sha256 {
            return Err(RelayError::new(
                "CHUNK_SHA_MISMATCH",
                format!(
                    "{}: chunk #{} sha256 does not match manifest",
                    item.source_label, parsed.index
                ),
                EXIT_ERROR,
            ));
        }
        seen.insert(parsed.index, parsed);
    }

    let missing: Vec<String> = (1..=total_chunks)
        .filter(|i| !seen.contains_key(i))
        .map(|i| format!("#{i}"))
        .collect();
    if !missing.is_empty() {
        return Err(RelayError::new(
            "CHUNK_MISSING",
            format!(
                "Missing chunk(s): {} (expected 1..{total_chunks})",
                missing.join(", ")
            ),
            EXIT_ERROR,
        ));
    }

    let mut full_buf = Vec::with_capacity(total_bytes);
    for idx in 1..=total_chunks {
        if let Some(ch) = seen.get(&idx) {
            full_buf.extend_from_slice(&ch.raw_buf);
        }
    }
    if full_buf.len() != total_bytes {
        return Err(RelayError::new(
            "CHUNK_TOTAL_SIZE_MISMATCH",
            format!(
                "Reassembled size {}B !== manifest totalBytes {total_bytes}B",
                full_buf.len()
            ),
            EXIT_ERROR,
        ));
    }
    let actual_total_sha = sha256_hex(&full_buf);
    if actual_total_sha != total_sha {
        return Err(RelayError::new(
            "CHUNK_TOTAL_SHA_MISMATCH",
            format!(
                "Reassembled SHA-256 mismatch (expected {}, got {})",
                &total_sha[..12],
                &actual_total_sha[..12]
            ),
            EXIT_ERROR,
        ));
    }
    let decoded = String::from_utf8(full_buf).map_err(|_| {
        RelayError::new(
            "INVALID_UTF8_PATH",
            "Invalid UTF-8 byte sequence in reassembled chunk payload",
            EXIT_PATH_VIOLATION,
        )
    })?;

    Ok((
        json!({
            "ok": true,
            "code": "CHUNKS_VERIFIED",
            "protocolVersion": PACK_PROTOCOL_VERSION,
            "totalChunks": total_chunks,
            "totalBytes": total_bytes,
            "totalSha256": actual_total_sha,
        }),
        decoded,
    ))
}

fn assert_safe_chunk_filename(name: &str) -> Result<(), RelayError> {
    if name.is_empty()
        || name.contains('/')
        || name.contains('\\')
        || name.contains('\0')
        || name == "."
        || name == ".."
    {
        return Err(RelayError::new(
            "INVALID_MANIFEST",
            format!("Invalid chunk filename in manifest: \"{name}\""),
            EXIT_ERROR,
        ));
    }
    Ok(())
}

fn validate_manifest_file_field(val: &Value) -> Result<String, RelayError> {
    let Some(s) = val.as_str() else {
        return Err(RelayError::new(
            "INVALID_MANIFEST",
            format!("Invalid chunk filename in manifest: \"{val}\""),
            EXIT_ERROR,
        ));
    };
    assert_safe_chunk_filename(s)?;
    Ok(s.to_owned())
}

pub fn verify_chunks_from_dir(manifest_path: &str, chunks_dir: &str) -> Result<Value, RelayError> {
    let abs_manifest = resolve_abs_path(manifest_path);
    if !abs_manifest.exists() {
        return Err(RelayError::new(
            "MANIFEST_NOT_FOUND",
            "Manifest file not found",
            EXIT_ERROR,
        ));
    }
    let raw_manifest = fs::read_to_string(&abs_manifest).map_err(|_| {
        RelayError::new("MANIFEST_NOT_FOUND", "Manifest file not found", EXIT_ERROR)
    })?;
    let manifest: Value = serde_json::from_str(&raw_manifest).map_err(|_| {
        RelayError::new(
            "INVALID_MANIFEST",
            "Manifest file is corrupt JSON",
            EXIT_ERROR,
        )
    })?;

    let abs_dir = resolve_abs_path(chunks_dir);
    if !abs_dir.is_dir() {
        return Err(RelayError::new(
            "CHUNKS_DIR_NOT_FOUND",
            "Chunks directory not found",
            EXIT_ERROR,
        ));
    }
    let real_dir = fs::canonicalize(&abs_dir).map_err(|_| {
        RelayError::new(
            "CHUNKS_DIR_NOT_FOUND",
            "Chunks directory not found",
            EXIT_ERROR,
        )
    })?;

    let mut manifest_files: HashSet<String> = HashSet::new();
    if let Some(arr) = manifest.get("chunks").and_then(Value::as_array) {
        for c in arr {
            if let Some(file_val) = c.as_object().and_then(|o| o.get("file")) {
                let valid = validate_manifest_file_field(file_val)?;
                manifest_files.insert(valid);
            }
        }
    }

    let mut candidates: BTreeSet<String> = BTreeSet::new();
    let entries = fs::read_dir(&abs_dir).map_err(|e| {
        RelayError::new(
            "IO_ERROR",
            format!("Failed to read chunks dir: {e}"),
            EXIT_ERROR,
        )
    })?;
    let header_re = chunk_header_re();
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if !name.ends_with(".md") && !manifest_files.contains(&name) {
            continue;
        }
        let full = entry.path();
        let Ok(lst) = fs::symlink_metadata(&full) else {
            continue;
        };
        if lst.file_type().is_symlink() {
            if name.starts_with("chunk") || manifest_files.contains(&name) {
                return Err(RelayError::new(
                    "CHUNK_SYMLINK_FORBIDDEN",
                    format!("Chunk file \"{name}\" cannot be a symlink"),
                    EXIT_ERROR,
                ));
            }
            continue;
        }
        if !lst.is_file() {
            continue;
        }
        if name.starts_with("chunk") || manifest_files.contains(&name) {
            candidates.insert(name);
        } else if let Ok(content) = fs::read_to_string(&full)
            && header_re.is_some_and(|re| re.is_match(&content))
        {
            candidates.insert(name);
        }
    }

    let mut payloads = Vec::with_capacity(candidates.len());
    for name in candidates {
        let full = abs_dir.join(&name);
        let lst = fs::symlink_metadata(&full).map_err(|e| {
            RelayError::new(
                "IO_ERROR",
                format!("Failed to inspect chunk \"{name}\": {e}"),
                EXIT_ERROR,
            )
        })?;
        if lst.file_type().is_symlink() {
            return Err(RelayError::new(
                "CHUNK_SYMLINK_FORBIDDEN",
                format!("Chunk file \"{name}\" cannot be a symlink"),
                EXIT_ERROR,
            ));
        }
        let real = fs::canonicalize(&full).map_err(|e| {
            RelayError::new(
                "IO_ERROR",
                format!("Failed to canonicalize chunk \"{name}\": {e}"),
                EXIT_ERROR,
            )
        })?;
        if real != real_dir && !real.starts_with(&real_dir) {
            return Err(RelayError::new(
                "CHUNK_PATH_ESCAPE",
                format!("Chunk file \"{name}\" escapes chunksDir"),
                EXIT_ERROR,
            ));
        }
        let text = fs::read_to_string(&full).map_err(|e| {
            RelayError::new(
                "IO_ERROR",
                format!("Failed to read chunk \"{name}\": {e}"),
                EXIT_ERROR,
            )
        })?;
        payloads.push(ChunkPayloadInput {
            source_label: name.clone(),
            file_name: Some(name),
            text,
        });
    }

    let (summary, _decoded) = reassemble_and_verify_chunks(&manifest, &payloads)?;
    Ok(summary)
}
