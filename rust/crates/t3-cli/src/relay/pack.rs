//! `pack-local-diff` and `verify-chunks` core workflow for `t3-hub relay`.

use super::chunks::{
    PACK_DEFAULT_CHUNK_BYTES, PACK_DEFAULT_MAX_CHUNKS, PACK_MAX_CHUNK_BYTES, PACK_MAX_MAX_CHUNKS,
    PACK_MIN_CHUNK_BYTES, PACK_MIN_MAX_CHUNKS, cleanup_stale_pack_artifacts,
    verify_chunks_from_dir,
};
use super::pack_emit::{emit_chunk_dir_pack, emit_single_file_pack};
use super::pack_git::{
    HeaderParams, build_footer, build_safe_git_diff_args, build_summary_block,
    choose_markdown_fence, format_recommended_title, inspect_worktree_path_safe,
    parse_name_status_z, parse_numstat_binary_set, parse_special_modes, resolve_git_commit_sha,
    resolve_strict_origin_github_repo, run_git_command, strip_unified_diff_prefixes,
    trim_trailing_newline,
};
use super::policy::{check_repo_policy, load_ledger, load_policy, lookup_repo_entry};
use super::secrets::{is_pack_hard_denied, scan_strict_or_err};
use super::util::{
    is_valid_repo, normalize_relative_path, now_millis, resolve_abs_path, resolve_ledger_path,
    resolve_policy_path, truncate_utf8,
};
use super::{EXIT_ERROR, EXIT_JUMPBOX_UNSAFE, EXIT_OK, ParsedFlags, RelayError};
use serde_json::Value;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::fs;
use std::path::PathBuf;

pub const PACK_MIN_MAX_BYTES: usize = 4_096;
pub const PACK_MAX_MAX_BYTES: usize = 60_000;
pub const PACK_DEFAULT_MAX_BYTES: usize = 52_000;
const SLACK_PROMPT_MAX_BYTES: usize = 600;

pub struct FilePackEntry {
    pub rel_path: String,
    pub lang: &'static str,
    pub body_text: String,
    pub fence: String,
    pub full_section: String,
}

pub struct PackOptions {
    pub repo: String,
    pub lane: String,
    pub git_dir: String,
    pub title: String,
    pub goal: String,
    pub base: String,
    pub files: Vec<String>,
    pub max_bytes: usize,
    pub out_path: String,
    pub chunk_dir: String,
    pub chunk_bytes: usize,
    pub max_chunks: usize,
    pub policy_path: PathBuf,
    pub ledger_path: PathBuf,
}

fn push_diff_layer(
    repo_root_str: &str,
    rel_path: &str,
    label: String,
    diff_args: &[&str],
    track: &mut Vec<String>,
    sections: &mut Vec<(String, &'static str, String)>,
) -> Result<bool, RelayError> {
    let mut extra = diff_args.to_vec();
    extra.push("--");
    extra.push(rel_path);
    let patch = run_git_command(
        &build_safe_git_diff_args(repo_root_str, &extra),
        "GIT_ERROR",
        EXIT_ERROR,
    )?;
    let is_bin = patch
        .lines()
        .any(|l| l.starts_with("Binary files ") && l.ends_with(" differ"))
        && !patch.contains("@@");
    if is_bin {
        return Ok(true);
    }
    if !patch.trim().is_empty() {
        track.push(rel_path.to_owned());
        sections.push((label, "diff", trim_trailing_newline(&patch).to_owned()));
    }
    Ok(false)
}

pub fn pack_local_diff_for_review(opts: &PackOptions) -> Result<(Value, u8), RelayError> {
    let clean_lane = opts.lane.trim();
    if !matches!(clean_lane, "review" | "advisor") {
        return Err(RelayError::new(
            "INVALID_LANE",
            "pack-local-diff strictly permits read-only lanes \"review\" or \"advisor\" only",
            EXIT_ERROR,
        ));
    }
    let clean_repo = opts.repo.trim();
    if clean_repo.is_empty() || !is_valid_repo(clean_repo) {
        return Err(RelayError::new(
            "INVALID_REPO",
            "Invalid --repo (expected owner/repo format)",
            EXIT_ERROR,
        ));
    }
    if opts.git_dir.trim().is_empty() {
        return Err(RelayError::new(
            "INVALID_GIT_DIR",
            "Missing or invalid --git-dir",
            EXIT_ERROR,
        ));
    }
    let abs_git_dir = resolve_abs_path(opts.git_dir.trim());
    if !abs_git_dir.is_dir() {
        return Err(RelayError::new(
            "INVALID_GIT_DIR",
            "--git-dir must be an existing directory",
            EXIT_ERROR,
        ));
    }
    let clean_title = opts.title.trim();
    if clean_title.is_empty() {
        return Err(RelayError::new(
            "INVALID_TITLE",
            "Missing --title",
            EXIT_ERROR,
        ));
    }
    let has_chunk_dir = !opts.chunk_dir.trim().is_empty();
    let abs_chunk_dir = if has_chunk_dir {
        Some(resolve_abs_path(opts.chunk_dir.trim()))
    } else {
        None
    };
    if !has_chunk_dir && opts.out_path.trim().is_empty() {
        return Err(RelayError::new(
            "INVALID_OUT_PATH",
            "Missing --out",
            EXIT_ERROR,
        ));
    }
    let abs_out_path = if !opts.out_path.trim().is_empty() {
        Some(resolve_abs_path(opts.out_path.trim()))
    } else {
        abs_chunk_dir.as_ref().map(|d| d.join("issue.md"))
    };

    if !(PACK_MIN_MAX_BYTES..=PACK_MAX_MAX_BYTES).contains(&opts.max_bytes) {
        return Err(RelayError::new(
            "INVALID_MAX_BYTES",
            format!(
                "--max-bytes must be an integer in [{PACK_MIN_MAX_BYTES}, {PACK_MAX_MAX_BYTES}]"
            ),
            EXIT_ERROR,
        ));
    }
    if !(PACK_MIN_CHUNK_BYTES..=PACK_MAX_CHUNK_BYTES).contains(&opts.chunk_bytes) {
        return Err(RelayError::new(
            "INVALID_CHUNK_BYTES",
            format!(
                "--chunk-bytes must be an integer in [{PACK_MIN_CHUNK_BYTES}, {PACK_MAX_CHUNK_BYTES}]"
            ),
            EXIT_ERROR,
        ));
    }
    if !(PACK_MIN_MAX_CHUNKS..=PACK_MAX_MAX_CHUNKS).contains(&opts.max_chunks) {
        return Err(RelayError::new(
            "INVALID_MAX_CHUNKS",
            format!(
                "--max-chunks must be an integer in [{PACK_MIN_MAX_CHUNKS}, {PACK_MAX_MAX_CHUNKS}]"
            ),
            EXIT_ERROR,
        ));
    }

    if has_chunk_dir {
        cleanup_stale_pack_artifacts(abs_chunk_dir.as_deref(), abs_out_path.as_deref());
    }

    let mut requested_files = Vec::new();
    let mut requested_seen = HashSet::new();
    for rf in &opts.files {
        let trimmed = rf.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Some(norm) = normalize_relative_path(trimmed) else {
            return Err(RelayError::new(
                "INVALID_FILE_PATH",
                "Invalid relative path in --files (must be clean relative POSIX path)",
                EXIT_ERROR,
            ));
        };
        if requested_seen.insert(norm.clone()) {
            requested_files.push(norm);
        }
    }

    let policy = load_policy(&opts.policy_path)?;
    let ledger = load_ledger(&opts.ledger_path)?;
    let (admission, adm_exit) = check_repo_policy(
        Some(clean_repo),
        Some(clean_lane),
        &policy,
        Some(&ledger),
        now_millis(),
    );
    if admission.get("allowed").and_then(Value::as_bool) != Some(true) {
        let code = admission
            .get("code")
            .and_then(Value::as_str)
            .unwrap_or("REPO_FORBIDDEN");
        let reason = admission
            .get("reason")
            .and_then(Value::as_str)
            .unwrap_or(code);
        let mut err = RelayError::new(code, reason, adm_exit);
        if let Some(fb) = admission.get("fallback").and_then(Value::as_str) {
            err = err.with_fallback(fb);
        }
        return Err(err);
    }
    let canonical_repo = admission
        .get("repo")
        .and_then(Value::as_str)
        .unwrap_or(clean_repo)
        .to_owned();
    let (_, repo_entry) = lookup_repo_entry(&policy, &canonical_repo);

    let repo_root_str = run_git_command(
        &[
            "-C".to_owned(),
            abs_git_dir.to_string_lossy().into_owned(),
            "rev-parse".to_owned(),
            "--show-toplevel".to_owned(),
        ],
        "INVALID_GIT_DIR",
        EXIT_ERROR,
    )?
    .trim()
    .to_owned();
    let repo_root = PathBuf::from(&repo_root_str);
    let real_repo_root = fs::canonicalize(&repo_root).map_err(|e| {
        RelayError::new(
            "INVALID_GIT_DIR",
            format!("Failed to resolve git root: {e}"),
            EXIT_ERROR,
        )
    })?;

    let actual_origin = resolve_strict_origin_github_repo(&repo_root_str)?;
    let mut allowed_origins = HashSet::new();
    allowed_origins.insert(canonical_repo.to_ascii_lowercase());
    if let Some(sr) = repo_entry
        .and_then(|e| e.get("sourceRepo"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        allowed_origins.insert(sr.to_ascii_lowercase());
    }
    if !allowed_origins.contains(&actual_origin.to_ascii_lowercase()) {
        return Err(RelayError::new(
            "SOURCE_REPO_MISMATCH",
            format!(
                "Worktree origin \"{actual_origin}\" does not match permitted repository \"{canonical_repo}\""
            ),
            EXIT_JUMPBOX_UNSAFE,
        ));
    }

    let head_sha = resolve_git_commit_sha(&repo_root_str, "HEAD", "INVALID_HEAD_SHA")?;
    let clean_base = opts.base.trim();
    let base_sha = if clean_base.is_empty() {
        head_sha.clone()
    } else {
        resolve_git_commit_sha(&repo_root_str, clean_base, "INVALID_BASE_REF")?
    };
    let diff_base = if clean_base.is_empty() {
        "HEAD"
    } else {
        base_sha.as_str()
    };

    let staged_ns = run_git_command(
        &build_safe_git_diff_args(
            &repo_root_str,
            &["--cached", "--name-status", "-z", "-M", "HEAD"],
        ),
        "GIT_ERROR",
        EXIT_ERROR,
    )?;
    let unstaged_ns = run_git_command(
        &build_safe_git_diff_args(&repo_root_str, &["--name-status", "-z", "-M"]),
        "GIT_ERROR",
        EXIT_ERROR,
    )?;
    let base_to_wt_ns = run_git_command(
        &build_safe_git_diff_args(&repo_root_str, &["--name-status", "-z", "-M", diff_base]),
        "GIT_ERROR",
        EXIT_ERROR,
    )?;
    let untracked_raw = run_git_command(
        &[
            "--literal-pathspecs".to_owned(),
            "-C".to_owned(),
            repo_root_str.clone(),
            "-c".to_owned(),
            "core.quotepath=false".to_owned(),
            "ls-files".to_owned(),
            "--others".to_owned(),
            "--exclude-standard".to_owned(),
            "-z".to_owned(),
        ],
        "GIT_ERROR",
        EXIT_ERROR,
    )?;
    let staged_numstat = run_git_command(
        &build_safe_git_diff_args(&repo_root_str, &["--cached", "--numstat", "-z", "HEAD"]),
        "GIT_ERROR",
        EXIT_ERROR,
    )?;
    let unstaged_numstat = run_git_command(
        &build_safe_git_diff_args(&repo_root_str, &["--numstat", "-z"]),
        "GIT_ERROR",
        EXIT_ERROR,
    )?;
    let base_tree_z = run_git_command(
        &[
            "--literal-pathspecs".to_owned(),
            "-C".to_owned(),
            repo_root_str.clone(),
            "-c".to_owned(),
            "core.quotepath=false".to_owned(),
            "ls-tree".to_owned(),
            "-r".to_owned(),
            "-z".to_owned(),
            diff_base.to_owned(),
        ],
        "GIT_ERROR",
        EXIT_ERROR,
    )?;
    let index_stage_z = run_git_command(
        &[
            "--literal-pathspecs".to_owned(),
            "-C".to_owned(),
            repo_root_str.clone(),
            "-c".to_owned(),
            "core.quotepath=false".to_owned(),
            "ls-files".to_owned(),
            "-s".to_owned(),
            "-z".to_owned(),
        ],
        "GIT_ERROR",
        EXIT_ERROR,
    )?;

    let mut special_modes = HashSet::new();
    parse_special_modes(&base_tree_z, &mut special_modes);
    parse_special_modes(&index_stage_z, &mut special_modes);

    let mut git_binary_set = parse_numstat_binary_set(&staged_numstat);
    git_binary_set.extend(parse_numstat_binary_set(&unstaged_numstat));

    let mut discovered = BTreeSet::new();
    let mut related_olds: HashMap<String, BTreeSet<String>> = HashMap::new();
    let mut staged_set = HashSet::new();
    let mut unstaged_set = HashSet::new();
    let mut committed_set = HashSet::new();

    parse_name_status_z(
        &staged_ns,
        &mut discovered,
        &mut related_olds,
        Some(&mut staged_set),
    );
    parse_name_status_z(
        &unstaged_ns,
        &mut discovered,
        &mut related_olds,
        Some(&mut unstaged_set),
    );
    parse_name_status_z(&base_to_wt_ns, &mut discovered, &mut related_olds, None);

    if !clean_base.is_empty() {
        let committed_ns = run_git_command(
            &build_safe_git_diff_args(
                &repo_root_str,
                &["--name-status", "-z", "-M", &base_sha, "HEAD"],
            ),
            "GIT_ERROR",
            EXIT_ERROR,
        )?;
        let committed_numstat = run_git_command(
            &build_safe_git_diff_args(&repo_root_str, &["--numstat", "-z", &base_sha, "HEAD"]),
            "GIT_ERROR",
            EXIT_ERROR,
        )?;
        let head_tree_z = run_git_command(
            &[
                "--literal-pathspecs".to_owned(),
                "-C".to_owned(),
                repo_root_str.clone(),
                "-c".to_owned(),
                "core.quotepath=false".to_owned(),
                "ls-tree".to_owned(),
                "-r".to_owned(),
                "-z".to_owned(),
                "HEAD".to_owned(),
            ],
            "GIT_ERROR",
            EXIT_ERROR,
        )?;
        parse_special_modes(&head_tree_z, &mut special_modes);
        git_binary_set.extend(parse_numstat_binary_set(&committed_numstat));
        parse_name_status_z(
            &committed_ns,
            &mut discovered,
            &mut related_olds,
            Some(&mut committed_set),
        );
    }

    let mut untracked_set = HashSet::new();
    for raw_p in untracked_raw.split('\0') {
        if let Some(norm) = normalize_relative_path(raw_p.trim()) {
            untracked_set.insert(norm.clone());
            discovered.insert(norm);
        }
    }

    let candidate_files: Vec<String> = if requested_files.is_empty() {
        discovered.iter().cloned().collect()
    } else {
        requested_files.clone()
    };

    let mut excluded_files = Vec::new();
    let mut excluded_binary_files = Vec::new();
    let mut file_entries: Vec<FilePackEntry> = Vec::new();
    let mut eligible_committed: Vec<String> = Vec::new();
    let mut eligible_staged: Vec<String> = Vec::new();
    let mut eligible_unstaged: Vec<String> = Vec::new();
    let mut untracked_stat_lines: Vec<String> = Vec::new();

    for rel_path in &candidate_files {
        let mut all_endpoints = vec![rel_path.as_str()];
        if let Some(olds) = related_olds.get(rel_path) {
            for op in olds {
                all_endpoints.push(op.as_str());
            }
        }
        if all_endpoints
            .iter()
            .any(|p| is_pack_hard_denied(p).is_some() || special_modes.contains(*p))
        {
            excluded_files.push(rel_path.clone());
            continue;
        }

        let path_info = inspect_worktree_path_safe(&repo_root, &real_repo_root, rel_path)?;
        if path_info.is_symlink {
            excluded_files.push(rel_path.clone());
            continue;
        }
        if path_info.is_directory {
            continue;
        }

        let mut file_buf: Option<Vec<u8>> = None;
        if path_info.is_file {
            let bytes = fs::read(repo_root.join(rel_path)).map_err(|e| {
                RelayError::new(
                    "WORKTREE_IO_ERROR",
                    format!("Failed to read \"{rel_path}\": {e}"),
                    EXIT_ERROR,
                )
            })?;
            if bytes.contains(&0) {
                excluded_binary_files.push(rel_path.clone());
                continue;
            }
            file_buf = Some(bytes);
        }
        if git_binary_set.contains(rel_path) {
            excluded_binary_files.push(rel_path.clone());
            continue;
        }

        let mut sections: Vec<(String, &'static str, String)> = Vec::new();
        if untracked_set.contains(rel_path)
            && let Some(ref bytes) = file_buf
        {
            let text = String::from_utf8_lossy(bytes);
            let lines_arr: Vec<&str> = if text.is_empty() {
                Vec::new()
            } else {
                trim_trailing_newline(&text)
                    .split('\n')
                    .map(|l| l.strip_suffix('\r').unwrap_or(l))
                    .collect()
            };
            let plus_body = lines_arr
                .iter()
                .map(|l| format!("+{l}"))
                .collect::<Vec<_>>()
                .join("\n");
            let patch = format!("--- /dev/null\n+++ b/{rel_path}\n{plus_body}");
            sections.push(("Untracked (new file)".to_owned(), "diff", patch));
            let plus_bar = "+".repeat(lines_arr.len().clamp(1, 10));
            untracked_stat_lines.push(format!(
                " {rel_path} | {} {plus_bar} (untracked)",
                lines_arr.len()
            ));
        } else {
            let mut binary_detected = false;
            if !clean_base.is_empty()
                && (committed_set.contains(rel_path) || !requested_files.is_empty())
            {
                binary_detected = push_diff_layer(
                    &repo_root_str,
                    rel_path,
                    format!("Committed ({clean_base} → HEAD)"),
                    &["-U5", &base_sha, "HEAD"],
                    &mut eligible_committed,
                    &mut sections,
                )?;
            }
            if !binary_detected && (staged_set.contains(rel_path) || !requested_files.is_empty()) {
                binary_detected = push_diff_layer(
                    &repo_root_str,
                    rel_path,
                    "Staged (HEAD → index)".to_owned(),
                    &["--cached", "-U5", "HEAD"],
                    &mut eligible_staged,
                    &mut sections,
                )?;
            }
            if !binary_detected && (unstaged_set.contains(rel_path) || !requested_files.is_empty())
            {
                binary_detected = push_diff_layer(
                    &repo_root_str,
                    rel_path,
                    "Unstaged (index → worktree)".to_owned(),
                    &["-U5"],
                    &mut eligible_unstaged,
                    &mut sections,
                )?;
            }
            if binary_detected {
                excluded_binary_files.push(rel_path.clone());
                continue;
            }
            if sections.is_empty() {
                if !requested_files.is_empty()
                    && let Some(ref bytes) = file_buf
                {
                    let base_label = if clean_base.is_empty() {
                        "HEAD"
                    } else {
                        clean_base
                    };
                    sections.push((
                        format!("Context Slice (unchanged vs {base_label})"),
                        "text",
                        trim_trailing_newline(&String::from_utf8_lossy(bytes)).to_owned(),
                    ));
                } else {
                    continue;
                }
            }
        }

        let mut rendered = format!("### `{rel_path}`\n");
        let mut raw_parts = Vec::with_capacity(sections.len());
        let all_text = sections.iter().all(|(_, lang, _)| *lang == "text");
        for (label, lang, content) in sections {
            let fence = choose_markdown_fence(&content);
            rendered.push_str(&format!(
                "#### {label}\n{fence}{lang}\n{content}\n{fence}\n\n"
            ));
            raw_parts.push(content);
        }
        let combined_raw = raw_parts.join("\n");
        let primary_fence = choose_markdown_fence(&combined_raw);
        file_entries.push(FilePackEntry {
            rel_path: rel_path.clone(),
            lang: if all_text { "text" } else { "diff" },
            body_text: combined_raw,
            fence: primary_fence,
            full_section: rendered,
        });
    }

    let clean_goal = if opts.goal.trim().is_empty() {
        clean_title
    } else {
        opts.goal.trim()
    };
    scan_strict_or_err(clean_title, "pack title")?;
    scan_strict_or_err(clean_goal, "pack goal")?;
    for entry in &file_entries {
        scan_strict_or_err(
            &entry.body_text,
            &format!("file diff \"{}\"", entry.rel_path),
        )?;
        let logical = strip_unified_diff_prefixes(&entry.body_text);
        scan_strict_or_err(
            &logical,
            &format!("logical lines of \"{}\"", entry.rel_path),
        )?;
    }

    let summary_block = build_summary_block(
        &repo_root_str,
        clean_base,
        &base_sha,
        &eligible_committed,
        &eligible_staged,
        &eligible_unstaged,
        &untracked_stat_lines,
    )?;
    let footer_md = build_footer(clean_lane);
    let hp = HeaderParams {
        lane: clean_lane,
        canonical_repo: &canonical_repo,
        head_sha: &head_sha,
        clean_base,
        base_sha: &base_sha,
        excluded_count: excluded_files.len(),
        excluded_bin_count: excluded_binary_files.len(),
    };

    let lane_hint = if clean_lane == "review" {
        "只读全量副审(禁推分支禁建PR)，按文件逐一清单覆盖全部已证实P0/P1。"
    } else {
        "只读输出<=30行一刀破局单与反例(禁改码禁推分支禁建PR)。"
    };
    let slack_prefix = format!(
        "[T3-Fusion/{clean_lane}] Repo: {canonical_repo} @ local-worktree ({}) | Issue: <ISSUE_URL> | ",
        &head_sha[..12]
    );
    let slack_suffix = format!(
        " | {lane_hint} 强制 GPT-6.2 Astra (max) 禁降级 Terra；结尾必附 Model Used: 与 <!-- DOTS_FINAL -->"
    );
    let avail_title =
        SLACK_PROMPT_MAX_BYTES.saturating_sub(slack_prefix.len() + slack_suffix.len());
    let title_part = if avail_title > 4 {
        truncate_utf8(clean_title, avail_title)
    } else {
        String::new()
    };
    let slack_pointer_template = format!("{slack_prefix}{title_part}{slack_suffix}");
    scan_strict_or_err(&slack_pointer_template, "slackPointerTemplate")?;
    let recommended_title = format_recommended_title(clean_lane, clean_title)?;

    if let Some(chunk_dir) = abs_chunk_dir.as_deref() {
        return emit_chunk_dir_pack(
            opts,
            &hp,
            clean_title,
            clean_goal,
            &summary_block,
            &footer_md,
            &recommended_title,
            &slack_pointer_template,
            chunk_dir,
            abs_out_path.as_deref(),
            &file_entries,
            &requested_files,
            &discovered,
            &excluded_files,
            &excluded_binary_files,
            &special_modes,
            &git_binary_set,
        );
    }

    emit_single_file_pack(
        opts,
        &hp,
        clean_title,
        clean_goal,
        &summary_block,
        &footer_md,
        &recommended_title,
        &slack_pointer_template,
        abs_out_path.as_deref(),
        &file_entries,
        &excluded_files,
        &excluded_binary_files,
    )
}

fn parse_pos_int_flag(
    parsed: &ParsedFlags,
    name: &str,
    default_val: usize,
    error_code: &str,
) -> Result<usize, RelayError> {
    let Some(raw) = parsed.require_string(name, false)? else {
        return Ok(default_val);
    };
    if !raw.bytes().all(|b| b.is_ascii_digit()) {
        return Err(RelayError::new(
            error_code,
            format!("Option --{name} must be a positive integer"),
            EXIT_ERROR,
        ));
    }
    raw.parse::<usize>().map_err(|_| {
        RelayError::new(
            error_code,
            format!("Option --{name} must be a positive integer"),
            EXIT_ERROR,
        )
    })
}

pub fn cmd_pack_local_diff(parsed: &ParsedFlags) -> Result<(Value, u8), RelayError> {
    let repo = parsed.require_string("repo", true)?.unwrap_or_default();
    let lane = parsed.require_string("lane", true)?.unwrap_or_default();
    let git_dir = parsed.require_string("git-dir", true)?.unwrap_or_default();
    let title = parsed.require_string("title", true)?.unwrap_or_default();
    let chunk_dir = parsed
        .require_string("chunk-dir", false)?
        .unwrap_or_default();
    let out_path = parsed
        .require_string("out", chunk_dir.is_empty())?
        .unwrap_or_default();
    let goal = parsed.require_string("goal", false)?.unwrap_or_default();
    let base = parsed.require_string("base", false)?.unwrap_or_default();
    let files = parsed
        .require_string("files", false)?
        .map(|s| s.split(',').map(str::to_owned).collect())
        .unwrap_or_default();
    let max_bytes = parse_pos_int_flag(
        parsed,
        "max-bytes",
        PACK_DEFAULT_MAX_BYTES,
        "INVALID_MAX_BYTES",
    )?;
    let chunk_bytes = parse_pos_int_flag(
        parsed,
        "chunk-bytes",
        PACK_DEFAULT_CHUNK_BYTES,
        "INVALID_CHUNK_BYTES",
    )?;
    let max_chunks = parse_pos_int_flag(
        parsed,
        "max-chunks",
        PACK_DEFAULT_MAX_CHUNKS,
        "INVALID_MAX_CHUNKS",
    )?;

    let opts = PackOptions {
        repo,
        lane,
        git_dir,
        title,
        goal,
        base,
        files,
        max_bytes,
        out_path,
        chunk_dir,
        chunk_bytes,
        max_chunks,
        policy_path: resolve_policy_path(),
        ledger_path: resolve_ledger_path(),
    };
    pack_local_diff_for_review(&opts)
}

pub fn cmd_verify_chunks(parsed: &ParsedFlags) -> Result<(Value, u8), RelayError> {
    let manifest = parsed.require_string("manifest", true)?.unwrap_or_default();
    let chunks_dir = parsed
        .require_string("chunks-dir", true)?
        .unwrap_or_default();
    let res = verify_chunks_from_dir(&manifest, &chunks_dir)?;
    Ok((res, EXIT_OK))
}
