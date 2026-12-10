//! Pack emission helpers (single-file & chunk-dir modes) and pack metadata header parser.

use super::chunks::{
    PACK_PROTOCOL_VERSION, PACK_SINGLE_THRESHOLD_BYTES, cleanup_stale_pack_artifacts,
    encode_base64_chunk_markdown,
};
use super::pack::{FilePackEntry, PackOptions};
use super::pack_git::{HeaderParams, build_header, build_truncation_notice};
use super::policy::json_as_int;
use super::secrets::{is_pack_hard_denied, scan_strict_or_err};
use super::util::{
    is_hex_n, is_sha40, is_valid_repo, sha256_hex, truncate_utf8, write_file_atomic,
    write_json_atomic,
};
use super::{EXIT_ERROR, EXIT_OK, RelayError};
use serde_json::{Value, json};
use std::collections::{BTreeSet, HashSet};
use std::fs;
use std::path::Path;

#[allow(
    dead_code,
    reason = "Pack metadata header parser retained for protocol verification and unit tests"
)]
pub fn parse_pack_meta_header(text: &str) -> Result<Value, RelayError> {
    if text.trim().is_empty() {
        return Err(RelayError::new(
            "PACK_META_MISSING",
            "Decoded pack payload is empty or missing metadata header",
            EXIT_ERROR,
        ));
    }
    let trimmed = text.trim_start();
    let start_tag = "<!-- T3_DOTS_PACK_META_START -->";
    let end_tag = "<!-- T3_DOTS_PACK_META_END -->";
    if !trimmed.starts_with(start_tag) {
        return Err(RelayError::new(
            "PACK_META_MISSING",
            "Decoded pack payload must begin with <!-- T3_DOTS_PACK_META_START -->",
            EXIT_ERROR,
        ));
    }
    let Some(end_rel) = trimmed[start_tag.len()..].find(end_tag) else {
        return Err(RelayError::new(
            "PACK_META_INVALID",
            "Missing <!-- T3_DOTS_PACK_META_END --> marker",
            EXIT_ERROR,
        ));
    };
    let mut inner = trimmed[start_tag.len()..start_tag.len() + end_rel].trim();
    if let Some(stripped) = inner
        .strip_prefix("```json\n")
        .or_else(|| inner.strip_prefix("```json\r\n"))
        .or_else(|| inner.strip_prefix("```\n"))
        .or_else(|| inner.strip_prefix("```\r\n"))
        && let Some(body) = stripped
            .strip_suffix("\n```")
            .or_else(|| stripped.strip_suffix("\r\n```"))
    {
        inner = body;
    }

    let parsed: Value = serde_json::from_str(inner).map_err(|_| {
        RelayError::new(
            "PACK_META_INVALID",
            "Pack metadata header contains invalid JSON",
            EXIT_ERROR,
        )
    })?;
    let Some(obj) = parsed.as_object() else {
        return Err(RelayError::new(
            "PACK_META_INVALID",
            "Pack metadata header must be a JSON object",
            EXIT_ERROR,
        ));
    };
    if obj.get("protocolVersion").and_then(json_as_int) != Some(PACK_PROTOCOL_VERSION) {
        return Err(RelayError::new(
            "PACK_META_INVALID",
            "Unsupported pack metadata protocolVersion",
            EXIT_ERROR,
        ));
    }
    if !obj
        .get("repo")
        .and_then(Value::as_str)
        .is_some_and(is_valid_repo)
    {
        return Err(RelayError::new(
            "PACK_META_INVALID",
            "Pack metadata header missing valid repo",
            EXIT_ERROR,
        ));
    }
    if !obj
        .get("lane")
        .and_then(Value::as_str)
        .is_some_and(|l| matches!(l, "review" | "advisor"))
    {
        return Err(RelayError::new(
            "PACK_META_INVALID",
            "Pack metadata header missing valid read-only lane",
            EXIT_ERROR,
        ));
    }
    if !obj
        .get("headSha")
        .and_then(Value::as_str)
        .is_some_and(is_sha40)
    {
        return Err(RelayError::new(
            "PACK_META_INVALID",
            "Pack metadata header missing valid 40-char headSha",
            EXIT_ERROR,
        ));
    }
    if !obj
        .get("baseRef")
        .and_then(Value::as_str)
        .is_some_and(|s| !s.trim().is_empty())
    {
        return Err(RelayError::new(
            "PACK_META_INVALID",
            "Pack metadata header missing baseRef",
            EXIT_ERROR,
        ));
    }
    if !obj
        .get("snapshotHash")
        .and_then(Value::as_str)
        .is_some_and(|s| is_hex_n(s, 16))
    {
        return Err(RelayError::new(
            "PACK_META_INVALID",
            "Pack metadata header missing valid snapshotHash",
            EXIT_ERROR,
        ));
    }
    if !obj
        .get("coverage")
        .and_then(Value::as_str)
        .is_some_and(|c| matches!(c, "complete" | "partial"))
    {
        return Err(RelayError::new(
            "PACK_META_INVALID",
            "Pack metadata header coverage must be \"complete\" or \"partial\"",
            EXIT_ERROR,
        ));
    }
    if !obj
        .get("files")
        .and_then(Value::as_array)
        .is_some_and(|arr| {
            arr.iter()
                .all(|v| v.as_str().is_some_and(|s| !s.is_empty()))
        })
    {
        return Err(RelayError::new(
            "PACK_META_INVALID",
            "Pack metadata header files must be an array of paths",
            EXIT_ERROR,
        ));
    }
    Ok(parsed)
}

#[allow(
    clippy::too_many_arguments,
    reason = "Internal pack emission helper consolidating shared local diff state"
)]
pub fn emit_chunk_dir_pack(
    opts: &PackOptions,
    hp: &HeaderParams<'_>,
    clean_title: &str,
    clean_goal: &str,
    summary_block: &str,
    footer_md: &str,
    recommended_title: &str,
    slack_pointer_template: &str,
    chunk_dir: &Path,
    abs_out_path: Option<&Path>,
    file_entries: &[FilePackEntry],
    requested_files: &[String],
    discovered: &BTreeSet<String>,
    excluded_files: &[String],
    excluded_binary_files: &[String],
    special_modes: &HashSet<String>,
    git_binary_set: &HashSet<String>,
) -> Result<(Value, u8), RelayError> {
    let full_header = build_header(hp, clean_title, clean_goal, summary_block);
    let all_included: Vec<String> = file_entries.iter().map(|e| e.rel_path.clone()).collect();
    let excluded_set: HashSet<&str> = excluded_files
        .iter()
        .chain(excluded_binary_files.iter())
        .map(String::as_str)
        .collect();
    let included_set: HashSet<&str> = all_included.iter().map(String::as_str).collect();
    let is_partial = !requested_files.is_empty()
        && discovered.iter().any(|p| {
            !included_set.contains(p.as_str())
                && !excluded_set.contains(p.as_str())
                && is_pack_hard_denied(p).is_none()
                && !special_modes.contains(p)
                && !git_binary_set.contains(p)
        });
    let pack_coverage = if is_partial { "partial" } else { "complete" };
    let full_body = if file_entries.is_empty() {
        "_(No eligible text diff slices to include.)_\n\n".to_owned()
    } else {
        file_entries
            .iter()
            .map(|e| e.full_section.as_str())
            .collect::<String>()
    };
    let effective_base_ref = if hp.clean_base.is_empty() {
        "HEAD"
    } else {
        hp.clean_base
    };
    let files_json = serde_json::to_string(&all_included).unwrap_or_else(|_| "[]".to_owned());
    let snap_input = format!(
        "{}\n{}\n{}\n{}\n{files_json}\n{full_header}{full_body}",
        hp.canonical_repo, hp.lane, hp.head_sha, hp.base_sha
    );
    let snapshot_hash = sha256_hex(snap_input.as_bytes())[..16].to_owned();
    let pack_meta = json!({
        "protocolVersion": PACK_PROTOCOL_VERSION,
        "repo": hp.canonical_repo,
        "lane": hp.lane,
        "headSha": hp.head_sha,
        "baseRef": effective_base_ref,
        "baseSha": hp.base_sha,
        "snapshotHash": snapshot_hash,
        "coverage": pack_coverage,
        "files": all_included,
    });
    let meta_json = serde_json::to_string_pretty(&pack_meta).unwrap_or_else(|_| "{}".to_owned());
    let full_markdown = format!(
        "<!-- T3_DOTS_PACK_META_START -->\n```json\n{meta_json}\n```\n<!-- T3_DOTS_PACK_META_END -->\n{full_header}{full_body}{footer_md}"
    );
    scan_strict_or_err(&full_markdown, "packed local diff markdown")?;

    let full_bytes = full_markdown.as_bytes();
    let total_bytes = full_bytes.len();
    let total_sha256 = sha256_hex(full_bytes);
    let chunk_budget = opts.chunk_bytes * opts.max_chunks;
    let out_file = abs_out_path.unwrap_or_else(|| Path::new("issue.md"));

    if total_bytes <= PACK_SINGLE_THRESHOLD_BYTES {
        cleanup_stale_pack_artifacts(Some(chunk_dir), Some(out_file));
        write_file_atomic(out_file, full_bytes, 0o600)?;
        let manifest_path = chunk_dir.join("manifest.json");
        let manifest = json!({
            "protocolVersion": PACK_PROTOCOL_VERSION, "mode": "single",
            "repo": hp.canonical_repo, "lane": hp.lane, "title": clean_title,
            "recommendedTitle": recommended_title, "headSha": hp.head_sha,
            "baseRef": effective_base_ref, "baseSha": hp.base_sha,
            "snapshotHash": snapshot_hash, "coverage": pack_coverage,
            "files": all_included, "issueFile": out_file.to_string_lossy(),
            "totalChunks": 0, "totalBytes": total_bytes, "totalSha256": total_sha256,
            "chunks": [],
        });
        write_json_atomic(&manifest_path, &manifest, 0o600)?;
        return Ok((
            json!({
                "ok": true, "code": "PACKED", "exitCode": EXIT_OK, "mode": "single",
                "repo": hp.canonical_repo, "lane": hp.lane, "headSha": hp.head_sha,
                "baseRef": effective_base_ref, "snapshotHash": snapshot_hash,
                "coverage": pack_coverage, "outPath": out_file.to_string_lossy(),
                "chunkDir": chunk_dir.to_string_lossy(), "manifestPath": manifest_path.to_string_lossy(),
                "bytes": total_bytes, "totalBytes": total_bytes, "totalSha256": total_sha256,
                "chunkBudget": chunk_budget, "totalChunks": 0, "chunks": [],
                "truncated": false, "exceedsChunkBudget": false,
                "includedFiles": all_included, "excludedFiles": excluded_files,
                "excludedBinaryFiles": excluded_binary_files,
                "recommendedTitle": recommended_title, "slackPointerTemplate": slack_pointer_template,
            }),
            EXIT_OK,
        ));
    }

    if total_bytes <= chunk_budget {
        cleanup_stale_pack_artifacts(Some(chunk_dir), Some(out_file));
        fs::create_dir_all(chunk_dir).map_err(|e| {
            RelayError::new(
                "IO_ERROR",
                format!("Failed to create chunk dir: {e}"),
                EXIT_ERROR,
            )
        })?;
        let total_chunks = total_bytes.div_ceil(opts.chunk_bytes);
        let mut manifest_chunks = Vec::with_capacity(total_chunks);
        for idx in 1..=total_chunks {
            let start = (idx - 1) * opts.chunk_bytes;
            let end = (start + opts.chunk_bytes).min(total_bytes);
            let slice = &full_bytes[start..end];
            let raw_sha = sha256_hex(slice);
            let file_name = format!("chunk_{idx:02}.md");
            let encoded = encode_base64_chunk_markdown(idx, total_chunks, slice, &raw_sha)?;
            write_file_atomic(
                &chunk_dir.join(&file_name),
                encoded.markdown.as_bytes(),
                0o600,
            )?;
            manifest_chunks.push(json!({
                "index": idx, "file": file_name, "rawBytes": slice.len(),
                "sha256": raw_sha, "b64Bytes": encoded.b64_bytes,
            }));
        }
        let manifest_path = chunk_dir.join("manifest.json");
        let manifest = json!({
            "protocolVersion": PACK_PROTOCOL_VERSION, "mode": "chunked",
            "repo": hp.canonical_repo, "lane": hp.lane, "title": clean_title,
            "recommendedTitle": recommended_title, "headSha": hp.head_sha,
            "baseRef": effective_base_ref, "baseSha": hp.base_sha,
            "snapshotHash": snapshot_hash, "coverage": pack_coverage,
            "files": all_included, "totalChunks": total_chunks,
            "totalBytes": total_bytes, "totalSha256": total_sha256,
            "chunkBytes": opts.chunk_bytes, "maxChunks": opts.max_chunks,
            "chunks": manifest_chunks,
        });
        write_json_atomic(&manifest_path, &manifest, 0o600)?;
        return Ok((
            json!({
                "ok": true, "code": "PACKED_CHUNKED", "exitCode": EXIT_OK, "mode": "chunked",
                "repo": hp.canonical_repo, "lane": hp.lane, "headSha": hp.head_sha,
                "baseRef": effective_base_ref, "snapshotHash": snapshot_hash,
                "coverage": pack_coverage, "outPath": null,
                "chunkDir": chunk_dir.to_string_lossy(), "manifestPath": manifest_path.to_string_lossy(),
                "bytes": total_bytes, "totalBytes": total_bytes, "totalSha256": total_sha256,
                "chunkBudget": chunk_budget, "totalChunks": total_chunks, "chunks": manifest_chunks,
                "truncated": false, "exceedsChunkBudget": false,
                "includedFiles": all_included, "excludedFiles": excluded_files,
                "excludedBinaryFiles": excluded_binary_files,
                "recommendedTitle": recommended_title, "slackPointerTemplate": slack_pointer_template,
            }),
            EXIT_OK,
        ));
    }

    cleanup_stale_pack_artifacts(Some(chunk_dir), Some(out_file));
    Ok((
        json!({
            "ok": false, "code": "OVER_BUDGET", "exitCode": EXIT_ERROR, "mode": "over-budget",
            "repo": hp.canonical_repo, "lane": hp.lane, "headSha": hp.head_sha,
            "baseRef": effective_base_ref, "snapshotHash": snapshot_hash,
            "outPath": null, "chunkDir": chunk_dir.to_string_lossy(), "manifestPath": null,
            "bytes": total_bytes, "totalBytes": total_bytes, "totalSha256": total_sha256,
            "chunkBudget": chunk_budget, "chunkBytes": opts.chunk_bytes, "maxChunks": opts.max_chunks,
            "totalChunks": 0, "chunks": [], "truncated": true, "exceedsChunkBudget": true,
            "includedFiles": all_included, "excludedFiles": excluded_files,
            "excludedBinaryFiles": excluded_binary_files, "recommendedTitle": recommended_title,
            "hint": format!(
                "Diff payload ({total_bytes}B) exceeds chunk budget ({chunk_budget}B = {}B * {}). Never silently truncate: use `prepare-base` to push a sanitized temporary branch on a private jumpbox repo, or narrow scope with `--files`.",
                opts.chunk_bytes, opts.max_chunks
            ),
        }),
        EXIT_ERROR,
    ))
}

#[allow(
    clippy::too_many_arguments,
    reason = "Internal single-file pack emission helper"
)]
pub fn emit_single_file_pack(
    opts: &PackOptions,
    hp: &HeaderParams<'_>,
    clean_title: &str,
    clean_goal: &str,
    summary_block: &str,
    footer_md: &str,
    recommended_title: &str,
    slack_pointer_template: &str,
    abs_out_path: Option<&Path>,
    file_entries: &[FilePackEntry],
    excluded_files: &[String],
    excluded_binary_files: &[String],
) -> Result<(Value, u8), RelayError> {
    let footer_bytes = footer_md.len();
    let mut header_md = build_header(hp, clean_title, clean_goal, summary_block);
    let max_header_bytes = opts.max_bytes.saturating_sub(footer_bytes + 512).max(512);
    let mut truncated = false;
    if header_md.len() > max_header_bytes {
        truncated = true;
        let trimmed_title = truncate_utf8(clean_title, (max_header_bytes / 5).min(256));
        let trimmed_goal = truncate_utf8(clean_goal, ((max_header_bytes * 35) / 100).min(1024));
        let skeleton = build_header(hp, &trimmed_title, &trimmed_goal, "");
        let trimmed_stat = truncate_utf8(
            summary_block,
            max_header_bytes.saturating_sub(skeleton.len()).max(64),
        );
        header_md = build_header(hp, &trimmed_title, &trimmed_goal, &trimmed_stat);
    }
    let header_bytes = header_md.len();
    let total_unbounded_body: usize = file_entries.iter().map(|e| e.full_section.len()).sum();
    let mut included_files = Vec::new();
    let mut body_md = String::new();

    if file_entries.is_empty() {
        body_md.push_str("_(No eligible text diff slices to include.)_\n\n");
    } else if header_bytes + total_unbounded_body + footer_bytes <= opts.max_bytes {
        for entry in file_entries {
            body_md.push_str(&entry.full_section);
            included_files.push(entry.rel_path.clone());
        }
    } else {
        truncated = true;
        let mut used_bytes = header_bytes + footer_bytes;
        let mut omitted_files: Vec<String> = Vec::new();
        let mut last_truncated: Option<String> = None;

        for (i, entry) in file_entries.iter().enumerate() {
            let remaining: Vec<String> = file_entries[i + 1..]
                .iter()
                .map(|e| e.rel_path.clone())
                .collect();
            let notice_budget = opts.max_bytes.saturating_sub(used_bytes).clamp(128, 1200);
            let next_notice =
                build_truncation_notice(opts.max_bytes, &remaining, None, notice_budget);
            let sec_bytes = entry.full_section.len();
            if used_bytes + sec_bytes + next_notice.len() <= opts.max_bytes {
                body_md.push_str(&entry.full_section);
                used_bytes += sec_bytes;
                included_files.push(entry.rel_path.clone());
            } else {
                let partial_budget =
                    ((opts.max_bytes.saturating_sub(used_bytes) * 40) / 100).clamp(128, 1200);
                let partial_notice = build_truncation_notice(
                    opts.max_bytes,
                    &remaining,
                    Some(&entry.rel_path),
                    partial_budget,
                );
                let prefix_part = format!(
                    "### `{}` (truncated)\n{}{}\n",
                    entry.rel_path, entry.fence, entry.lang
                );
                let suffix_part = format!(
                    "\n... [truncated to fit maxBytes={}]\n{}\n\n",
                    opts.max_bytes, entry.fence
                );
                let avail_body = opts.max_bytes.saturating_sub(
                    used_bytes + partial_notice.len() + prefix_part.len() + suffix_part.len(),
                );
                if avail_body >= 128 {
                    let clipped = truncate_utf8(&entry.body_text, avail_body);
                    let partial_sec = format!("{prefix_part}{clipped}{suffix_part}");
                    used_bytes += partial_sec.len();
                    body_md.push_str(&partial_sec);
                    included_files.push(entry.rel_path.clone());
                    last_truncated = Some(entry.rel_path.clone());
                    omitted_files.extend(remaining);
                } else {
                    omitted_files.push(entry.rel_path.clone());
                    omitted_files.extend(remaining);
                }
                break;
            }
        }
        let final_budget = opts.max_bytes.saturating_sub(used_bytes).max(32);
        body_md.push_str(&build_truncation_notice(
            opts.max_bytes,
            &omitted_files,
            last_truncated.as_deref(),
            final_budget,
        ));
    }

    let mut final_md = format!("{header_md}{body_md}{footer_md}");
    if final_md.len() > opts.max_bytes {
        let avail = opts
            .max_bytes
            .saturating_sub(header_bytes + footer_bytes + 4);
        let hard_body = if avail > 4 {
            format!("{}\n\n", truncate_utf8(&body_md, avail - 2))
        } else {
            String::new()
        };
        final_md = format!("{header_md}{hard_body}{footer_md}");
        truncated = true;
    }

    let final_bytes = final_md.len();
    if final_bytes > opts.max_bytes {
        return Err(RelayError::new(
            "MAX_BYTES_EXCEEDED",
            format!(
                "Packed markdown ({final_bytes}B) exceeded --max-bytes ({}B)",
                opts.max_bytes
            ),
            EXIT_ERROR,
        ));
    }
    scan_strict_or_err(&final_md, "packed local diff markdown")?;
    let Some(out_file) = abs_out_path else {
        return Err(RelayError::new(
            "INVALID_OUT_PATH",
            "Missing --out",
            EXIT_ERROR,
        ));
    };
    write_file_atomic(out_file, final_md.as_bytes(), 0o600)?;

    Ok((
        json!({
            "ok": true, "code": "PACKED", "repo": hp.canonical_repo, "lane": hp.lane,
            "headSha": hp.head_sha, "outPath": out_file.to_string_lossy(),
            "bytes": final_bytes, "truncated": truncated,
            "includedFiles": included_files, "excludedFiles": excluded_files,
            "excludedBinaryFiles": excluded_binary_files,
            "recommendedTitle": recommended_title, "slackPointerTemplate": slack_pointer_template,
        }),
        EXIT_OK,
    ))
}
