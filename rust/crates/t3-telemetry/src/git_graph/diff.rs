//! Branch diff detail loader, `--numstat` parser, diff path normalization, and patch truncation.

use super::insights::analyze_commit_diff;
use super::patterns::{brace_rename_regex, test_file_regexes};
use super::runner::{run_git, verify_git_repo};
use super::types::{
    BranchDiffDetailRequest, BranchDiffDetailResponse, DiffAnalysis, DiffFileEntry, DiffStatBucket,
    DiffStats, FileCategory, NumstatFile, is_allowed_base_ref,
};
use std::collections::HashMap;

const MAX_DIFF_FILES: usize = 80;
pub(super) const MAX_PATCH_CHARS: usize = 36_000;

/// Computes `git:branchDiffDetail` with strict `baseRef` whitelist validation and static insights.
#[must_use]
pub fn get_branch_diff_detail(req: &BranchDiffDetailRequest) -> BranchDiffDetailResponse {
    if !is_allowed_base_ref(&req.base_ref) {
        return BranchDiffDetailResponse {
            ok: false,
            hash: None,
            is_branch_diff: false,
            base_ref: None,
            author_name: None,
            author_email: None,
            author_date: None,
            message: None,
            files: Vec::new(),
            diff_stats: None,
            insights: Vec::new(),
            patch: String::new(),
            diff_unavailable: false,
            insights_unavailable: false,
            patch_error: None,
            error: Some("非法基线引用 baseRef".to_owned()),
        };
    }

    let canonical = match verify_git_repo(&req.repo_path) {
        Ok(p) => p,
        Err(msg) => {
            return BranchDiffDetailResponse {
                ok: false,
                hash: None,
                is_branch_diff: false,
                base_ref: None,
                author_name: None,
                author_email: None,
                author_date: None,
                message: None,
                files: Vec::new(),
                diff_stats: None,
                insights: Vec::new(),
                patch: String::new(),
                diff_unavailable: false,
                insights_unavailable: false,
                patch_error: None,
                error: Some(msg),
            };
        }
    };

    let stat_stdout = match run_git(&canonical, &["diff", "--numstat", &req.base_ref, "--"]) {
        Ok(out) => out,
        Err(msg) => {
            return BranchDiffDetailResponse {
                ok: false,
                hash: None,
                is_branch_diff: false,
                base_ref: None,
                author_name: None,
                author_email: None,
                author_date: None,
                message: None,
                files: Vec::new(),
                diff_stats: None,
                insights: Vec::new(),
                patch: String::new(),
                diff_unavailable: false,
                insights_unavailable: false,
                patch_error: None,
                error: Some(msg),
            };
        }
    };

    let (raw_diff, patch_failed, patch_error) =
        match run_git(&canonical, &["diff", "--unified=2", &req.base_ref, "--"]) {
            Ok(out) => (out, false, None),
            Err(err_msg) => (String::new(), true, Some(err_msg)),
        };

    let branch_stdout = run_git(&canonical, &["branch", "--show-current"]).unwrap_or_default();
    let branch_label = {
        let trimmed = branch_stdout.trim();
        if trimmed.is_empty() { "HEAD" } else { trimmed }
    };

    let all_files = parse_numstat_lines(&stat_stdout);
    let analysis = if patch_failed {
        DiffAnalysis {
            diff_stats: compute_diff_stats(&all_files),
            insights: Vec::new(),
            file_insight_counts: HashMap::new(),
        }
    } else {
        analyze_commit_diff(&all_files, &raw_diff)
    };

    let files = all_files
        .iter()
        .take(MAX_DIFF_FILES)
        .map(|f| {
            let norm = normalize_git_diff_path(&f.path);
            let category = if is_test_file_path(&f.path) {
                FileCategory::Test
            } else {
                FileCategory::Code
            };
            let insight_count = if patch_failed {
                0
            } else {
                analysis
                    .file_insight_counts
                    .get(&norm)
                    .or_else(|| analysis.file_insight_counts.get(&f.path))
                    .copied()
                    .unwrap_or(0)
            };
            DiffFileEntry {
                added: f.added,
                deleted: f.deleted,
                path: f.path.clone(),
                category,
                insight_count,
            }
        })
        .collect();

    let patch = if patch_failed {
        String::new()
    } else {
        truncate_patch_chars(&raw_diff, MAX_PATCH_CHARS)
    };

    let message = if req.base_ref == "HEAD" {
        format!("工作区未提交改动 ({branch_label} vs HEAD)")
    } else {
        format!("分支累计改动 ({branch_label} vs {})", req.base_ref)
    };

    BranchDiffDetailResponse {
        ok: true,
        hash: Some(req.base_ref.clone()),
        is_branch_diff: true,
        base_ref: Some(req.base_ref.clone()),
        author_name: Some(String::new()),
        author_email: Some(String::new()),
        author_date: Some(String::new()),
        message: Some(message),
        files,
        diff_stats: Some(analysis.diff_stats),
        insights: analysis.insights,
        patch,
        diff_unavailable: patch_failed,
        insights_unavailable: patch_failed,
        patch_error,
        error: None,
    }
}

/// Normalizes a git diff path (strips quotes, expands `{a => b}` / `a => b` renames, normalizes slashes).
#[must_use]
pub fn normalize_git_diff_path(file_path: &str) -> String {
    let mut p = file_path.trim().to_owned();
    if p.len() >= 2 && p.starts_with('"') && p.ends_with('"') {
        p = p[1..p.len() - 1].to_owned();
    }
    p = p.replace('\\', "/");
    if p.is_empty() {
        return String::new();
    }
    if let Some(re) = brace_rename_regex()
        && re.is_match(&p)
    {
        p = re.replace_all(&p, "$1").into_owned();
    } else if let Some(idx) = p.rfind(" => ") {
        p = p[idx + 4..].to_owned();
    }
    let mut collapsed = String::with_capacity(p.len());
    let mut prev_slash = false;
    for ch in p.chars() {
        if ch == '/' {
            if !prev_slash && !collapsed.is_empty() {
                collapsed.push('/');
            }
            prev_slash = true;
        } else {
            collapsed.push(ch);
            prev_slash = false;
        }
    }
    collapsed
}

/// Classifies whether a repository path is a test/spec/fixture file.
#[must_use]
pub fn is_test_file_path(file_path: &str) -> bool {
    let norm = normalize_git_diff_path(file_path);
    if norm.is_empty() {
        return false;
    }
    test_file_regexes()
        .iter()
        .any(|opt| opt.as_ref().is_some_and(|re| re.is_match(&norm)))
}

/// Computes code vs test vs total diff statistics from parsed `--numstat` entries.
#[must_use]
pub fn compute_diff_stats(files: &[NumstatFile]) -> DiffStats {
    let mut code = DiffStatBucket::default();
    let mut test = DiffStatBucket::default();
    for f in files {
        let bucket = if is_test_file_path(&f.path) {
            &mut test
        } else {
            &mut code
        };
        bucket.added = bucket.added.saturating_add(f.added.unwrap_or(0));
        bucket.deleted = bucket.deleted.saturating_add(f.deleted.unwrap_or(0));
        bucket.files = bucket.files.saturating_add(1);
    }
    DiffStats {
        code,
        test,
        total: DiffStatBucket {
            added: code.added.saturating_add(test.added),
            deleted: code.deleted.saturating_add(test.deleted),
            files: code.files.saturating_add(test.files),
        },
    }
}

/// Parses `git diff --numstat` output lines.
#[must_use]
pub fn parse_numstat_lines(text: &str) -> Vec<NumstatFile> {
    let mut files = Vec::new();
    for raw_line in text.split('\n') {
        let line = raw_line.strip_suffix('\r').unwrap_or(raw_line);
        if line.trim().is_empty() {
            continue;
        }
        let mut parts = line.splitn(3, '\t');
        let (Some(add_str), Some(del_str), Some(file_path)) =
            (parts.next(), parts.next(), parts.next())
        else {
            continue;
        };
        if file_path.is_empty() {
            continue;
        }
        let added = match parse_numstat_col(add_str) {
            Some(v) => v,
            None => continue,
        };
        let deleted = match parse_numstat_col(del_str) {
            Some(v) => v,
            None => continue,
        };
        files.push(NumstatFile {
            added,
            deleted,
            path: file_path.to_owned(),
        });
    }
    files
}

fn parse_numstat_col(col: &str) -> Option<Option<u64>> {
    if col == "-" {
        return Some(None);
    }
    if !col.is_empty() && col.bytes().all(|b| b.is_ascii_digit()) {
        return col.parse::<u64>().ok().map(Some);
    }
    None
}

pub(crate) fn truncate_patch_chars(raw: &str, max_chars: usize) -> String {
    let mut iter = raw.char_indices();
    if let Some((byte_idx, _)) = iter.nth(max_chars) {
        let mut out = String::with_capacity(byte_idx + 32);
        out.push_str(&raw[..byte_idx]);
        out.push_str("\n\n... (Diff 已截断)");
        out
    } else {
        raw.to_owned()
    }
}
