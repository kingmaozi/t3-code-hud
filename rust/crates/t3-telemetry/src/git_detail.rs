//! Single-commit detail loader (`git:commitDetail`) with strict SHA validation
//! and `--end-of-options` injection protection.

use crate::git_graph::{
    DiffAnalysis, DiffFileEntry, DiffInsight, DiffStats, FileCategory, analyze_commit_diff,
    compute_diff_stats, is_test_file_path, normalize_git_diff_path, parse_numstat_lines, run_git,
    truncate_patch_chars, verify_git_repo,
};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::Path;

const MAX_DIFF_FILES: usize = 80;
const MAX_PATCH_CHARS: usize = 36_000;

/// Returns `true` iff `sha` matches `^[0-9a-fA-F]{7,64}$`.
#[must_use]
pub fn is_valid_commit_sha(sha: &str) -> bool {
    let len = sha.len();
    (7..=64).contains(&len) && sha.bytes().all(|b| b.is_ascii_hexdigit())
}

fn is_false(value: &bool) -> bool {
    !*value
}

/// Response returned by [`get_commit_detail`] (`git:commitDetail`).
///
/// Includes both `renderer-ui.js` fields (`authorName`, `authorEmail`, `authorDate`,
/// `message`, `diffStats`, `patch`, `insights`) and structured summary aliases
/// (`shortHash`, `subject`, `body`, `author`, `date`, `stats`, `diff`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CommitDetailResponse {
    /// Whether commit metadata and file list were loaded cleanly.
    pub ok: bool,
    /// Full commit SHA.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hash: Option<String>,
    /// Abbreviated commit SHA.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub short_hash: Option<String>,
    /// Commit subject line (`%s`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub subject: Option<String>,
    /// Commit body (`%b`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub body: Option<String>,
    /// Full commit message (`%B`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    /// Author name alias.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub author: Option<String>,
    /// Author name (`%an`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub author_name: Option<String>,
    /// Author email (`%ae`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub author_email: Option<String>,
    /// Author ISO date alias.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub date: Option<String>,
    /// Author ISO date (`%ai`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub author_date: Option<String>,
    /// Up to 80 changed files tagged with `category` and `insightCount`.
    #[serde(default)]
    pub files: Vec<DiffFileEntry>,
    /// Code vs test vs total diff statistics alias.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stats: Option<DiffStats>,
    /// Code vs test vs total diff statistics (`renderer-ui.js` field).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub diff_stats: Option<DiffStats>,
    /// Static over-defensive / optimizable insights.
    #[serde(default)]
    pub insights: Vec<DiffInsight>,
    /// Unified diff text truncated at 36,000 characters.
    #[serde(default)]
    pub diff: String,
    /// Unified diff text alias (`renderer-ui.js` field).
    #[serde(default)]
    pub patch: String,
    /// Set when `git show --unified=2` failed while metadata & numstat succeeded.
    #[serde(default, skip_serializing_if = "is_false")]
    pub diff_unavailable: bool,
    /// Set when static insights could not be computed due to diff failure.
    #[serde(default, skip_serializing_if = "is_false")]
    pub insights_unavailable: bool,
    /// Underlying diff error message if diff failed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub patch_error: Option<String>,
    /// Top-level error when `ok == false`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

impl CommitDetailResponse {
    fn error(msg: impl Into<String>) -> Self {
        Self {
            ok: false,
            hash: None,
            short_hash: None,
            subject: None,
            body: None,
            message: None,
            author: None,
            author_name: None,
            author_email: None,
            date: None,
            author_date: None,
            files: Vec::new(),
            stats: None,
            diff_stats: None,
            insights: Vec::new(),
            diff: String::new(),
            patch: String::new(),
            diff_unavailable: false,
            insights_unavailable: false,
            patch_error: None,
            error: Some(msg.into()),
        }
    }
}

/// Loads full metadata, file list, diff statistics, static insights, and truncated
/// unified diff for `commit_sha` in `repo_path`.
///
/// Enforces `^[0-9a-fA-F]{7,64}$` on `commit_sha` and passes `--end-of-options`
/// to every `git` subprocess to prevent option injection.
#[must_use]
pub fn get_commit_detail(repo_path: impl AsRef<Path>, commit_sha: &str) -> CommitDetailResponse {
    let sha = commit_sha.trim();
    if !is_valid_commit_sha(sha) {
        return CommitDetailResponse::error("非法 Commit SHA");
    }

    let canonical = match verify_git_repo(repo_path.as_ref()) {
        Ok(p) => p,
        Err(msg) => return CommitDetailResponse::error(msg),
    };

    let meta_out = match run_git(
        &canonical,
        &[
            "show",
            "-s",
            "--format=%H%x1f%h%x1f%an%x1f%ae%x1f%ai%x1f%s%x1f%b%x1f%B",
            "--end-of-options",
            sha,
        ],
    ) {
        Ok(out) => out,
        Err(msg) => return CommitDetailResponse::error(msg),
    };

    let stat_out = match run_git(
        &canonical,
        &[
            "show",
            "--numstat",
            "--format=",
            "--end-of-options",
            sha,
            "--",
        ],
    ) {
        Ok(out) => out,
        Err(msg) => return CommitDetailResponse::error(msg),
    };

    let (raw_diff, patch_failed, patch_error) = match run_git(
        &canonical,
        &[
            "show",
            "--unified=2",
            "--format=",
            "--end-of-options",
            sha,
            "--",
        ],
    ) {
        Ok(out) => (out, false, None),
        Err(err_msg) => (String::new(), true, Some(err_msg)),
    };

    let mut fields = meta_out.split('\x1f');
    let full_hash = fields.next().unwrap_or(sha).trim().to_owned();
    let short_hash = {
        let raw = fields.next().unwrap_or("").trim();
        if raw.is_empty() {
            full_hash.chars().take(7).collect()
        } else {
            raw.to_owned()
        }
    };
    let author_name = fields.next().unwrap_or("").trim().to_owned();
    let author_email = fields.next().unwrap_or("").trim().to_owned();
    let author_date = fields.next().unwrap_or("").trim().to_owned();
    let subject = fields.next().unwrap_or("").trim().to_owned();
    let body = fields.next().unwrap_or("").trim().to_owned();
    let message = fields.next().unwrap_or(&subject).trim().to_owned();

    let all_files = parse_numstat_lines(&stat_out);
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

    CommitDetailResponse {
        ok: true,
        hash: Some(full_hash),
        short_hash: Some(short_hash),
        subject: Some(subject),
        body: Some(body),
        message: Some(message),
        author: Some(author_name.clone()),
        author_name: Some(author_name),
        author_email: Some(author_email),
        date: Some(author_date.clone()),
        author_date: Some(author_date),
        files,
        stats: Some(analysis.diff_stats),
        diff_stats: Some(analysis.diff_stats),
        insights: analysis.insights,
        diff: patch.clone(),
        patch,
        diff_unavailable: patch_failed,
        insights_unavailable: patch_failed,
        patch_error,
        error: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::path::PathBuf;
    use std::process::Command;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(label: &str) -> Result<Self, std::io::Error> {
            static SEQ: AtomicUsize = AtomicUsize::new(0);
            let n = SEQ.fetch_add(1, Ordering::Relaxed);
            let dir = std::env::temp_dir()
                .join(format!("t3-git-detail-{label}-{}-{n}", std::process::id()));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(&dir)?;
            Ok(Self(fs::canonicalize(&dir)?))
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn git_ok(cwd: &Path, args: &[&str]) -> String {
        let out = Command::new("git")
            .args(args)
            .current_dir(cwd)
            .env("GIT_AUTHOR_NAME", "Tester")
            .env("GIT_AUTHOR_EMAIL", "tester@example.com")
            .env("GIT_COMMITTER_NAME", "Tester")
            .env("GIT_COMMITTER_EMAIL", "tester@example.com")
            .output();
        match out {
            Ok(o) if o.status.success() => String::from_utf8_lossy(&o.stdout).trim().to_owned(),
            _ => String::new(),
        }
    }

    #[test]
    fn get_commit_detail_reads_metadata_files_stats_and_rejects_option_injection()
    -> Result<(), std::io::Error> {
        let dir = TempDir::new("commit")?;
        git_ok(&dir.0, &["init"]);
        fs::write(
            dir.0.join("app.rs"),
            "fn main() {\n    println!(\"hi\");\n}\n",
        )?;
        fs::write(dir.0.join("app_test.rs"), "#[test]\nfn t() {}\n")?;
        git_ok(&dir.0, &["add", "."]);
        git_ok(
            &dir.0,
            &["commit", "-m", "feat: initial\n\ndetailed body line"],
        );
        let sha = git_ok(&dir.0, &["rev-parse", "HEAD"]);
        assert!(is_valid_commit_sha(&sha));

        let detail = get_commit_detail(&dir.0, &sha);
        assert!(detail.ok, "detail error: {:?}", detail.error);
        assert_eq!(detail.hash.as_deref(), Some(sha.as_str()));
        assert_eq!(detail.subject.as_deref(), Some("feat: initial"));
        assert_eq!(detail.body.as_deref(), Some("detailed body line"));
        assert_eq!(detail.author.as_deref(), Some("Tester"));
        assert_eq!(detail.files.len(), 2);
        assert!(detail.stats.is_some());
        assert!(detail.diff.contains("println!"));
        assert_eq!(detail.diff, detail.patch);

        let injected = get_commit_detail(&dir.0, "--output=/tmp/pwned");
        assert!(!injected.ok);
        let short = get_commit_detail(&dir.0, "abc12");
        assert!(!short.ok);
        Ok(())
    }
}
