//! Candidate snapshot aggregation, diff scanning, and deterministic 16-hex SHA-256 hash.

use super::git_io::{
    FileEntryMeta, fetch_all_git_data, is_safe_package_json_change, parse_combined_diff,
    parse_raw_and_numstat_z,
};
use super::scan::{
    is_comment_only_line, is_docs_only, is_env_secret_path, is_prod_code_path, is_red_hard_path,
    is_red_ops_path, is_return_bypassing_existing_test_code, is_sensitive_path, is_test_path,
    matches_re, parse_patch_header_path, pkg_json_path_re, red_hard_camel_re, red_hard_content_re,
    red_hard_path_re, red_ops_camel_re, red_ops_content_re, red_ops_path_re, split_crlf_lines,
    split_text_lines_no_trailing, strip_block_comments_track_state, style_only_re,
    test_bypass_content_re, test_return_stmt_re, worker_safe_path_re, yellow_config_or_lock_re,
};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};
use std::fs;
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

pub const SMALL_PROD_FILES_CAP: usize = 8;
pub const SMALL_PROD_LINES_CAP: usize = 300;
pub const SMALL_TOTAL_LINES_CAP: usize = 1200;
pub const BULK_TEST_DELETE_CAP: usize = 15;

#[derive(Debug, Clone)]
pub struct CandidateInfo {
    pub root: PathBuf,
    pub head_sha: String,
    pub base_ref: Option<String>,
    pub base_sha: Option<String>,
    pub snapshot_hash: String,
    pub files: Vec<String>,
    pub total_lines: usize,
    pub prod_file_count: usize,
    pub prod_lines: usize,
    pub minor_test_edits: Vec<String>,
    pub existing_test_removed_total: usize,
    pub red_hits: Vec<String>,
    pub red_hard_hits: Vec<String>,
    pub red_ops_hits: Vec<String>,
    pub yellow_reasons: Vec<String>,
    pub all_docs: bool,
    pub all_worker_safe: bool,
    pub all_pure_new_tests: bool,
    pub unified_patch: String,
    pub origin_urls_raw: String,
}

fn hex_encode(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

fn sha256_hex_str(data: &[u8]) -> String {
    hex_encode(&Sha256::digest(data))
}

fn js_str_cmp(a: &str, b: &str) -> std::cmp::Ordering {
    a.encode_utf16().cmp(b.encode_utf16())
}

fn scan_unified_patch(
    unified_patch: &str,
    red_hard_hits: &mut HashSet<String>,
    red_ops_hits: &mut HashSet<String>,
) -> HashSet<String> {
    let mut added_bypass_files: HashSet<String> = HashSet::new();
    let patch_lines = split_crlf_lines(unified_patch);
    let mut cur_minus_file: Option<String> = None;
    let mut cur_plus_file: Option<String> = None;
    let mut in_block_old = false;
    let mut in_block_new = false;

    for (li, &line) in patch_lines.iter().enumerate() {
        if line.starts_with("diff --git ") || line.starts_with("@@") {
            if line.starts_with("diff --git ") {
                cur_minus_file = None;
                cur_plus_file = None;
            }
            in_block_old = false;
            in_block_new = false;
            continue;
        }
        if line.starts_with("--- ") {
            cur_minus_file = parse_patch_header_path(line, "--- ");
            continue;
        }
        if line.starts_with("+++ ") {
            cur_plus_file = parse_patch_header_path(line, "+++ ");
            continue;
        }
        if let Some(body) = line.strip_prefix(' ') {
            in_block_old = strip_block_comments_track_state(body, in_block_old).1;
            in_block_new = strip_block_comments_track_state(body, in_block_new).1;
            continue;
        }

        let is_added = line.starts_with('+') && !line.starts_with("+++");
        let is_removed = line.starts_with('-') && !line.starts_with("---");
        if !is_added && !is_removed {
            continue;
        }

        let body = &line[1..];
        let active_file = if is_removed {
            cur_minus_file.as_deref().or(cur_plus_file.as_deref())
        } else {
            cur_plus_file.as_deref().or(cur_minus_file.as_deref())
        };
        let known_test = active_file.is_some_and(is_test_path);
        let known_doc = active_file.is_some_and(is_docs_only);

        let prev_in_block = if is_removed {
            in_block_old
        } else {
            in_block_new
        };
        let (code_part, next_in_block) = strip_block_comments_track_state(body, prev_in_block);
        if is_removed {
            in_block_old = next_in_block;
        } else {
            in_block_new = next_in_block;
        }

        if is_added
            && known_test
            && let Some(af) = active_file
            && (matches_re(test_bypass_content_re(), &code_part)
                || (matches_re(test_return_stmt_re(), &code_part)
                    && is_return_bypassing_existing_test_code(&patch_lines, li)))
        {
            added_bypass_files.insert(af.to_owned());
        }

        if !known_test && !known_doc && !is_comment_only_line(&code_part, false) {
            if let Some(m) = red_hard_content_re().and_then(|re| re.find(&code_part)) {
                red_hard_hits.insert(format!("diff:{}", m.as_str().to_lowercase()));
            }
            if let Some(m) = red_ops_content_re().and_then(|re| re.find(&code_part)) {
                red_ops_hits.insert(format!("diff:{}", m.as_str().to_lowercase()));
            }
        }
    }

    added_bypass_files
}

pub fn collect_candidate(
    cwd: &Path,
    base_opt: Option<&str>,
    need_origin_url: bool,
) -> Result<CandidateInfo, String> {
    let (rev, wave) = fetch_all_git_data(cwd, base_opt, need_origin_url)?;
    let root = rev.root;
    let base_ref = rev.base_ref;
    let has_base = rev.has_base;

    let mut entries: HashMap<String, FileEntryMeta> = HashMap::new();
    let mut binary_paths: HashSet<String> = HashSet::new();

    let (ns_staged, staged_patch) = parse_combined_diff(
        &wave.staged_combined,
        &mut entries,
        "staged",
        &mut binary_paths,
    );
    let base_source_tag = if base_opt.is_some() { "base" } else { "head" };
    let (ns_base, base_patch) = if has_base {
        parse_combined_diff(
            &wave.base_combined,
            &mut entries,
            base_source_tag,
            &mut binary_paths,
        )
    } else {
        let mut dummy_entries = HashMap::new();
        let mut dummy_bin = HashSet::new();
        let (_, patch) = parse_combined_diff(
            &wave.base_combined,
            &mut dummy_entries,
            "worktree",
            &mut dummy_bin,
        );
        (HashMap::new(), patch)
    };
    let ns_idx_work = parse_raw_and_numstat_z(
        &wave.worktree_raw_numstat,
        &mut entries,
        "worktree",
        &mut binary_paths,
    );

    for p in wave.ls_files_others_z.split('\0').filter(|s| !s.is_empty()) {
        let prev = entries.entry(p.to_owned()).or_default();
        prev.statuses.insert('?');
        prev.sources.insert("untracked");
    }

    let mut stage_map: HashMap<&str, &str> = HashMap::new();
    for line in wave.ls_files_stage_z.split('\0').filter(|s| !s.is_empty()) {
        if let Some(tab) = line.find('\t')
            && tab > 0
        {
            stage_map.insert(&line[tab + 1..], &line[..tab]);
        }
    }

    let mut files: Vec<String> = entries.keys().cloned().collect();
    files.sort_by(|a, b| js_str_cmp(a, b));

    let mut stat_files: HashSet<&str> = HashSet::new();
    for k in ns_staged
        .keys()
        .chain(ns_base.keys())
        .chain(ns_idx_work.keys())
    {
        stat_files.insert(k.as_str());
    }

    let mut tracked_lines: usize = 0;
    let mut prod_lines: usize = 0;
    for fp in stat_files {
        let s = ns_staged.get(fp);
        let hd = ns_base.get(fp);
        let iw = ns_idx_work.get(fp);
        let s_tot = s.map_or(0, |m| m.added + m.removed);
        let h_tot = hd.map_or(0, |m| m.added + m.removed);
        let w_tot = iw.map_or(0, |m| m.added + m.removed);
        let max_tot = s_tot.max(h_tot).max(w_tot);
        tracked_lines += max_tot;

        let any_prod = is_prod_code_path(fp)
            || [s, hd, iw]
                .into_iter()
                .flatten()
                .any(|m| m.old_paths.iter().any(|op| is_prod_code_path(op)))
            || entries
                .get(fp)
                .is_some_and(|meta| meta.old_paths.iter().any(|op| is_prod_code_path(op)));
        if any_prod {
            prod_lines += max_tot;
        }
    }
    let mut added_lines = tracked_lines;

    let mut unified_patch = String::new();
    if !staged_patch.is_empty() {
        unified_patch.push_str(&format!(
            "### STAGED ({base_ref} -> INDEX)\n{staged_patch}\n"
        ));
    }
    if !base_patch.is_empty() && base_patch != staged_patch {
        let from_label = if has_base { base_ref.as_str() } else { "INDEX" };
        unified_patch.push_str(&format!(
            "### WORKTREE ({from_label} -> WORKTREE)\n{base_patch}\n"
        ));
    }

    let mut hasher = Sha256::new();
    hasher.update(format!("HEAD:{}\n", rev.head_sha).as_bytes());
    if base_opt.is_some() {
        hasher.update(format!("BASE:{}\n", rev.base_sha).as_bytes());
    }
    hasher.update(
        format!(
            "STAGED_DIFF_SHA:{}\n",
            sha256_hex_str(staged_patch.as_bytes())
        )
        .as_bytes(),
    );

    let mut red_hard_hits: HashSet<String> = HashSet::new();
    let mut red_ops_hits: HashSet<String> = HashSet::new();
    let mut yellow_reasons: HashSet<String> = HashSet::new();

    let added_bypass_files =
        scan_unified_patch(&unified_patch, &mut red_hard_hits, &mut red_ops_hits);

    let mut prod_file_count: usize = 0;
    let mut existing_test_removed_total: usize = 0;
    let mut minor_test_edits: Vec<String> = Vec::new();
    let mut existing_test_files_with_removals: Vec<String> = Vec::new();

    for p in &files {
        let Some(meta) = entries.get(p) else {
            continue;
        };
        let abs = root.join(p);
        let mut statuses_vec: Vec<char> = meta.statuses.iter().copied().collect();
        statuses_vec.sort_unstable();
        let statuses_str: String = statuses_vec
            .iter()
            .map(char::to_string)
            .collect::<Vec<_>>()
            .join(",");

        let mut old_paths_arr: Vec<String> = meta.old_paths.iter().cloned().collect();
        old_paths_arr.sort_by(|a, b| js_str_cmp(a, b));

        let mut all_paths: Vec<&str> = Vec::with_capacity(1 + old_paths_arr.len());
        all_paths.push(p.as_str());
        for op in &old_paths_arr {
            all_paths.push(op.as_str());
        }

        let index_entry = stage_map.get(p.as_str()).copied().unwrap_or("UNSTAGED");
        hasher.update(
            format!(
                "ENTRY:{statuses_str}:{}:{p}:INDEX={index_entry}\n",
                old_paths_arr.join("|")
            )
            .as_bytes(),
        );

        if all_paths.iter().any(|cp| is_prod_code_path(cp)) {
            prod_file_count += 1;
        }

        let mut symlink_target: Option<String> = None;
        let mut is_binary = binary_paths.contains(p);

        match fs::symlink_metadata(&abs) {
            Err(_) => {
                hasher.update(b"WORKTREE:MISSING\n");
            }
            Ok(lstat) => {
                let ft = lstat.file_type();
                #[cfg(unix)]
                let mode_oct = lstat.permissions().mode() & 0o7777;
                #[cfg(not(unix))]
                let mode_oct = 0o644u32;

                if ft.is_symlink() {
                    let target = fs::read_link(&abs)
                        .map(|t| t.to_string_lossy().into_owned())
                        .unwrap_or_default();
                    hasher.update(
                        format!("WORKTREE:SYMLINK:mode={mode_oct:o}:target={target}\n").as_bytes(),
                    );
                    yellow_reasons.insert(format!("symlink:{p}"));
                    symlink_target = Some(target);
                } else if ft.is_file() {
                    let buf = fs::read(&abs)
                        .map_err(|err| format!("failed to read {}: {err}", abs.display()))?;
                    hasher.update(
                        format!("WORKTREE:FILE:mode={mode_oct:o}:size={}\n", buf.len()).as_bytes(),
                    );
                    hasher.update(&buf);
                    if buf.contains(&0) {
                        is_binary = true;
                    }
                    if meta.sources.contains("untracked") {
                        if is_binary {
                            unified_patch.push_str(&format!(
                                "\n--- /dev/null\n+++ b/{p}\nBinary file ({} bytes)\n",
                                buf.len()
                            ));
                        } else {
                            let text = String::from_utf8_lossy(&buf);
                            let lines_arr = split_text_lines_no_trailing(&text);
                            let lc = lines_arr.len();
                            added_lines += lc;
                            if is_prod_code_path(p) {
                                prod_lines += lc;
                            }
                            let skip_red_scan = is_test_path(p) || is_docs_only(p);
                            let mut in_block_untracked = false;
                            for ul in &lines_arr {
                                let (code_part, next_in_block) =
                                    strip_block_comments_track_state(ul, in_block_untracked);
                                in_block_untracked = next_in_block;
                                if !skip_red_scan && !is_comment_only_line(&code_part, false) {
                                    if let Some(m) =
                                        red_hard_content_re().and_then(|re| re.find(&code_part))
                                    {
                                        red_hard_hits
                                            .insert(format!("diff:{}", m.as_str().to_lowercase()));
                                    }
                                    if let Some(m) =
                                        red_ops_content_re().and_then(|re| re.find(&code_part))
                                    {
                                        red_ops_hits
                                            .insert(format!("diff:{}", m.as_str().to_lowercase()));
                                    }
                                }
                            }
                            unified_patch.push_str(&format!("\n--- /dev/null\n+++ b/{p}\n"));
                            for (idx, line) in lines_arr.iter().enumerate() {
                                if idx > 0 {
                                    unified_patch.push('\n');
                                }
                                unified_patch.push('+');
                                unified_patch.push_str(line);
                            }
                            unified_patch.push('\n');
                        }
                    }
                } else {
                    hasher.update(format!("WORKTREE:OTHER:mode={mode_oct:o}\n").as_bytes());
                    yellow_reasons.insert(format!("dir_or_gitlink:{p}"));
                }
            }
        }

        if is_binary {
            yellow_reasons.insert(format!("binary:{p}"));
        }

        let is_pure_new =
            !meta.statuses.is_empty() && meta.statuses.iter().all(|s| *s == '?' || *s == 'A');
        let max_removed = ns_staged
            .get(p)
            .map_or(0, |m| m.removed)
            .max(ns_base.get(p).map_or(0, |m| m.removed))
            .max(ns_idx_work.get(p).map_or(0, |m| m.removed));
        let is_deleted_or_renamed = meta.statuses.iter().any(|s| matches!(s, 'D' | 'R' | 'C'));

        for check_path in &all_paths {
            if is_red_hard_path(check_path) {
                red_hard_hits.insert(format!("path:{check_path}"));
            }
            if is_red_ops_path(check_path) {
                red_ops_hits.insert(format!("path:{check_path}"));
            }
            if matches_re(yellow_config_or_lock_re(), check_path) {
                yellow_reasons.insert(format!("config_or_lock:{check_path}"));
            }
            if matches_re(pkg_json_path_re(), check_path)
                && (*check_path != p.as_str()
                    || !is_safe_package_json_change(&root, &rev.base_sha, has_base, p, meta, &abs))
            {
                yellow_reasons.insert(format!("config_or_lock:{check_path}"));
            }
            if is_sensitive_path(check_path) {
                yellow_reasons.insert(format!("sensitive_path:{check_path}"));
            }
            if is_test_path(check_path) && !is_pure_new {
                if is_deleted_or_renamed
                    || added_bypass_files.contains(p)
                    || max_removed > BULK_TEST_DELETE_CAP
                {
                    yellow_reasons.insert(format!("existing_test_or_fixture:{check_path}"));
                } else if *check_path == p.as_str() && max_removed > 0 {
                    existing_test_removed_total += max_removed;
                    minor_test_edits.push(format!("{check_path}(-{max_removed}L)"));
                    existing_test_files_with_removals.push((*check_path).to_owned());
                }
            }
        }

        if let Some(target) = symlink_target {
            if is_env_secret_path(&target)
                || matches_re(red_hard_path_re(), &target)
                || matches_re(red_hard_camel_re(), &target)
            {
                red_hard_hits.insert(format!("symlink_target:{target}"));
            }
            if matches_re(red_ops_path_re(), &target) || matches_re(red_ops_camel_re(), &target) {
                red_ops_hits.insert(format!("symlink_target:{target}"));
            }
        }
    }

    if existing_test_removed_total > BULK_TEST_DELETE_CAP {
        for tp in &existing_test_files_with_removals {
            yellow_reasons.insert(format!("existing_test_or_fixture:{tp}"));
        }
    }

    let mut red_hits_set: HashSet<String> = HashSet::new();
    for h in red_hard_hits.iter().chain(red_ops_hits.iter()) {
        red_hits_set.insert(h.clone());
    }
    let mut red_hits: Vec<String> = red_hits_set.into_iter().collect();
    red_hits.sort_by(|a, b| js_str_cmp(a, b));
    let mut red_hard_vec: Vec<String> = red_hard_hits.into_iter().collect();
    red_hard_vec.sort_by(|a, b| js_str_cmp(a, b));
    let mut red_ops_vec: Vec<String> = red_ops_hits.into_iter().collect();
    red_ops_vec.sort_by(|a, b| js_str_cmp(a, b));
    let mut yellow_vec: Vec<String> = yellow_reasons.into_iter().collect();
    yellow_vec.sort_by(|a, b| js_str_cmp(a, b));

    let full_hex = hex_encode(&hasher.finalize());
    let snapshot_hash = full_hex[..16].to_owned();
    let total_lines = added_lines;

    let all_docs = !files.is_empty()
        && yellow_vec.is_empty()
        && files.iter().all(|p| {
            entries.get(p).is_some_and(|meta| {
                is_docs_only(p) && meta.old_paths.iter().all(|cp| is_docs_only(cp))
            })
        });

    let all_worker_safe = !files.is_empty()
        && yellow_vec.is_empty()
        && files.iter().all(|p| {
            entries.get(p).is_some_and(|meta| {
                let all_p: Vec<&str> = std::iter::once(p.as_str())
                    .chain(meta.old_paths.iter().map(String::as_str))
                    .collect();
                all_p
                    .iter()
                    .all(|cp| matches_re(style_only_re(), cp) || is_docs_only(cp))
                    || all_p.iter().all(|cp| is_test_path(cp))
                    || all_p.iter().all(|cp| matches_re(worker_safe_path_re(), cp))
            })
        });

    let all_pure_new_tests = !files.is_empty()
        && yellow_vec.is_empty()
        && files.iter().all(|p| {
            entries.get(p).is_some_and(|meta| {
                let is_pure_new = !meta.statuses.is_empty()
                    && meta.statuses.iter().all(|s| *s == '?' || *s == 'A');
                is_pure_new && is_test_path(p) && meta.old_paths.iter().all(|cp| is_test_path(cp))
            })
        });

    Ok(CandidateInfo {
        root,
        head_sha: rev.head_sha,
        base_ref: base_opt.map(|_| base_ref),
        base_sha: base_opt.map(|_| rev.base_sha),
        snapshot_hash,
        files,
        total_lines,
        prod_file_count,
        prod_lines,
        minor_test_edits,
        existing_test_removed_total,
        red_hits,
        red_hard_hits: red_hard_vec,
        red_ops_hits: red_ops_vec,
        yellow_reasons: yellow_vec,
        all_docs,
        all_worker_safe,
        all_pure_new_tests,
        unified_patch,
        origin_urls_raw: wave.origin_urls_raw,
    })
}
