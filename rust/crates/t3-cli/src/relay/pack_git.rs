//! Git inspection, strict GitHub origin URL parsing, and Markdown rendering for `pack-local-diff`.

use super::proc_exec::{
    BoundedExecError, BoundedExecOptions, DEFAULT_GIT_MAX_BYTES, DEFAULT_GIT_TIMEOUT_MS,
    run_command_bounded,
};
use super::util::{is_sha40, normalize_relative_path, sanitize_git_env, truncate_utf8};
use super::{EXIT_ERROR, EXIT_JUMPBOX_UNSAFE, RelayError};
use regex::Regex;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::fs;
use std::path::Path;
use std::process::Command;
use std::sync::OnceLock;

pub fn format_recommended_title(lane: &str, title: &str) -> Result<String, RelayError> {
    let prefix = match lane {
        "advisor" => "worker · [Fusion·云端破局]",
        "coding" => "coding · [Fusion·云端写分支]",
        "pure-test" => "worker · [Fusion·云端补单测]",
        "review" => "code-review · [Fusion·云端副审]",
        _ => {
            return Err(RelayError::new(
                "INVALID_LANE",
                "Invalid lane specified",
                EXIT_ERROR,
            ));
        }
    };
    let clean = title.trim();
    if clean.is_empty() {
        Ok(prefix.to_owned())
    } else {
        Ok(format!("{prefix} {clean}"))
    }
}

pub fn parse_strict_github_repo_url(raw_url: &str) -> Option<String> {
    static SCP_RE: OnceLock<Option<Regex>> = OnceLock::new();
    static SEG_RE: OnceLock<Option<Regex>> = OnceLock::new();

    let raw = raw_url.trim();
    if raw.is_empty() || raw.bytes().any(|b| b.is_ascii_whitespace() || b == 0) {
        return None;
    }

    if let Some(caps) = SCP_RE
        .get_or_init(|| {
            Regex::new(r"^git@github\.com:([A-Za-z0-9_.-]+)/([A-Za-z0-9_.-]+?)(?:\.git)?$").ok()
        })
        .as_ref()
        .and_then(|re| re.captures(raw))
    {
        let owner = caps.get(1)?.as_str();
        let repo = caps.get(2)?.as_str();
        if owner == "."
            || owner == ".."
            || repo == "."
            || repo == ".."
            || repo.to_ascii_lowercase().ends_with(".git")
        {
            return None;
        }
        return Some(format!("{owner}/{repo}"));
    }

    let lower = raw.to_ascii_lowercase();
    let (proto, after_scheme) = if lower.starts_with("https://") {
        ("https:", &raw[8..])
    } else if lower.starts_with("http://") {
        ("http:", &raw[7..])
    } else if lower.starts_with("ssh://") {
        ("ssh:", &raw[6..])
    } else {
        return None;
    };
    if raw.contains('?') || raw.contains('#') {
        return None;
    }
    let (raw_auth, path_part) = after_scheme.split_once('/')?;
    if raw_auth.matches('@').count() > 1 {
        return None;
    }
    let host_part = if let Some((user_info, host)) = raw_auth.split_once('@') {
        if proto != "ssh:" {
            return None;
        }
        if user_info.contains(':') || (!user_info.is_empty() && user_info != "git") {
            return None;
        }
        host
    } else {
        raw_auth
    };
    if host_part.contains(':') || !host_part.eq_ignore_ascii_case("github.com") {
        return None;
    }
    let clean_path = path_part.strip_suffix('/').unwrap_or(path_part);
    let mut segs = clean_path.split('/');
    let owner = segs.next()?;
    let raw_repo = segs.next()?;
    if segs.next().is_some() {
        return None;
    }
    let seg_re = SEG_RE
        .get_or_init(|| Regex::new(r"^[A-Za-z0-9_.-]+$").ok())
        .as_ref()?;
    if !seg_re.is_match(owner) {
        return None;
    }
    let repo = if raw_repo.to_ascii_lowercase().ends_with(".git") {
        &raw_repo[..raw_repo.len() - 4]
    } else {
        raw_repo
    };
    if !seg_re.is_match(repo)
        || owner == "."
        || owner == ".."
        || repo == "."
        || repo == ".."
        || repo.to_ascii_lowercase().ends_with(".git")
    {
        return None;
    }
    Some(format!("{owner}/{repo}"))
}

pub fn run_git_command(
    args: &[String],
    error_code: &str,
    exit_code: u8,
) -> Result<String, RelayError> {
    run_git_command_bounded(
        args,
        error_code,
        exit_code,
        DEFAULT_GIT_TIMEOUT_MS,
        DEFAULT_GIT_MAX_BYTES,
    )
}

pub fn run_git_command_bounded(
    args: &[String],
    error_code: &str,
    exit_code: u8,
    timeout_ms: u64,
    max_bytes: usize,
) -> Result<String, RelayError> {
    let mut cmd = Command::new("git");
    cmd.env_clear();
    cmd.envs(sanitize_git_env());
    cmd.args(args);
    let out = run_command_bounded(
        &mut cmd,
        BoundedExecOptions {
            timeout_ms,
            max_stdout_bytes: max_bytes,
            max_stderr_bytes: max_bytes,
        },
    )
    .map_err(|err| match err {
        BoundedExecError::SpawnFailed(msg) => {
            RelayError::new(error_code, format!("Failed to spawn git: {msg}"), exit_code)
        }
        BoundedExecError::TimedOut { timeout_ms, .. } => RelayError::new(
            error_code,
            format!("git timed out after {timeout_ms}ms"),
            exit_code,
        ),
        BoundedExecError::OutputLimitExceeded {
            stream,
            limit_bytes,
            ..
        } => RelayError::new(
            error_code,
            format!("git {stream} exceeded {limit_bytes} byte limit"),
            exit_code,
        ),
    })?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        let msg = if stderr.trim().is_empty() {
            format!("git exited with status {:?}", out.status.code())
        } else {
            stderr.trim().to_owned()
        };
        return Err(RelayError::new(error_code, msg, exit_code));
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

pub fn build_safe_git_diff_args(repo_root: &str, extra: &[&str]) -> Vec<String> {
    let mut args = vec![
        "--literal-pathspecs".to_owned(),
        "-C".to_owned(),
        repo_root.to_owned(),
        "-c".to_owned(),
        "diff.external=".to_owned(),
        "-c".to_owned(),
        "core.quotepath=false".to_owned(),
        "diff".to_owned(),
        "--no-ext-diff".to_owned(),
        "--no-textconv".to_owned(),
        "--no-color".to_owned(),
        "--ignore-submodules=none".to_owned(),
    ];
    for e in extra {
        args.push((*e).to_owned());
    }
    args
}

pub fn resolve_strict_origin_github_repo(repo_root: &str) -> Result<String, RelayError> {
    let args = vec![
        "-C".to_owned(),
        repo_root.to_owned(),
        "config".to_owned(),
        "--get-all".to_owned(),
        "remote.origin.url".to_owned(),
    ];
    let stdout =
        run_git_command(&args, "SOURCE_REPO_MISMATCH", EXIT_JUMPBOX_UNSAFE).map_err(|_| {
            RelayError::new(
                "SOURCE_REPO_MISMATCH",
                "Worktree is missing a valid GitHub remote.origin.url (fail-closed)",
                EXIT_JUMPBOX_UNSAFE,
            )
        })?;
    let urls: Vec<&str> = stdout
        .lines()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect();
    if urls.is_empty() {
        return Err(RelayError::new(
            "SOURCE_REPO_MISMATCH",
            "Worktree has empty remote.origin.url (fail-closed)",
            EXIT_JUMPBOX_UNSAFE,
        ));
    }
    let mut normalized = HashSet::new();
    let mut first_parsed = None;
    for u in urls {
        let Some(parsed) = parse_strict_github_repo_url(u) else {
            return Err(RelayError::new(
                "SOURCE_REPO_MISMATCH",
                "Worktree remote.origin.url is not a strict unambiguous github.com repository URL",
                EXIT_JUMPBOX_UNSAFE,
            ));
        };
        normalized.insert(parsed.to_ascii_lowercase());
        if first_parsed.is_none() {
            first_parsed = Some(parsed);
        }
    }
    if normalized.len() != 1 {
        return Err(RelayError::new(
            "SOURCE_REPO_MISMATCH",
            "Worktree has multiple remote.origin.url entries pointing to different repositories (fail-closed)",
            EXIT_JUMPBOX_UNSAFE,
        ));
    }
    first_parsed.ok_or_else(|| {
        RelayError::new(
            "SOURCE_REPO_MISMATCH",
            "Worktree is missing a valid GitHub remote.origin.url (fail-closed)",
            EXIT_JUMPBOX_UNSAFE,
        )
    })
}

pub fn resolve_git_commit_sha(
    repo_root: &str,
    git_ref: &str,
    error_code: &str,
) -> Result<String, RelayError> {
    let args = vec![
        "-C".to_owned(),
        repo_root.to_owned(),
        "rev-parse".to_owned(),
        "--verify".to_owned(),
        format!("{git_ref}^{{commit}}"),
    ];
    let sha = run_git_command(&args, error_code, EXIT_ERROR)?
        .trim()
        .to_owned();
    if !is_sha40(&sha) {
        return Err(RelayError::new(
            error_code,
            format!("Invalid commit SHA for ref \"{git_ref}\""),
            EXIT_ERROR,
        ));
    }
    Ok(sha)
}

pub struct WorktreePathInfo {
    pub is_symlink: bool,
    pub is_directory: bool,
    pub is_file: bool,
}

pub fn inspect_worktree_path_safe(
    repo_root: &Path,
    real_repo_root: &Path,
    rel_path: &str,
) -> Result<WorktreePathInfo, RelayError> {
    let segs: Vec<&str> = rel_path.split('/').collect();
    let mut cur = repo_root.to_path_buf();
    let mut leaf_meta = None;
    for (idx, seg) in segs.iter().enumerate() {
        cur.push(seg);
        let meta = match fs::symlink_metadata(&cur) {
            Ok(m) => m,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                return Ok(WorktreePathInfo {
                    is_symlink: false,
                    is_directory: false,
                    is_file: false,
                });
            }
            Err(e) => {
                return Err(RelayError::new(
                    "WORKTREE_IO_ERROR",
                    format!("Failed to inspect worktree path \"{rel_path}\": {e}"),
                    EXIT_ERROR,
                ));
            }
        };
        if meta.file_type().is_symlink() {
            return Ok(WorktreePathInfo {
                is_symlink: true,
                is_directory: false,
                is_file: false,
            });
        }
        if idx + 1 < segs.len() && !meta.is_dir() {
            return Ok(WorktreePathInfo {
                is_symlink: false,
                is_directory: false,
                is_file: false,
            });
        }
        if idx + 1 == segs.len() {
            leaf_meta = Some(meta);
        }
    }
    let real_leaf = fs::canonicalize(&cur).map_err(|e| {
        RelayError::new(
            "WORKTREE_IO_ERROR",
            format!("Failed to canonicalize worktree path \"{rel_path}\": {e}"),
            EXIT_ERROR,
        )
    })?;
    if real_leaf != real_repo_root && !real_leaf.starts_with(real_repo_root) {
        return Ok(WorktreePathInfo {
            is_symlink: true,
            is_directory: false,
            is_file: false,
        });
    }
    Ok(WorktreePathInfo {
        is_symlink: false,
        is_directory: leaf_meta.as_ref().is_some_and(fs::Metadata::is_dir),
        is_file: leaf_meta.as_ref().is_some_and(fs::Metadata::is_file),
    })
}

pub fn parse_special_modes(raw: &str, special_set: &mut HashSet<String>) {
    for entry in raw.split('\0') {
        if entry.is_empty() {
            continue;
        }
        let Some((meta, path_part)) = entry.split_once('\t') else {
            continue;
        };
        let mode = meta.split(' ').next().unwrap_or("");
        if (mode == "120000" || mode == "160000")
            && let Some(norm) = normalize_relative_path(path_part)
        {
            special_set.insert(norm);
        }
    }
}

pub fn parse_name_status_z(
    raw: &str,
    discovered: &mut BTreeSet<String>,
    related_olds: &mut HashMap<String, BTreeSet<String>>,
    mut layer_set: Option<&mut HashSet<String>>,
) {
    let tokens: Vec<&str> = raw.split('\0').collect();
    let mut i = 0;
    while i < tokens.len() {
        let st = tokens[i];
        i += 1;
        if st.is_empty() {
            continue;
        }
        if st.starts_with('R') || st.starts_with('C') {
            let old_p = tokens.get(i).copied().and_then(normalize_relative_path);
            let new_p = tokens.get(i + 1).copied().and_then(normalize_relative_path);
            i += 2;
            if let Some(np) = new_p {
                discovered.insert(np.clone());
                if let Some(ls) = layer_set.as_deref_mut() {
                    ls.insert(np.clone());
                }
                if let Some(op) = old_p {
                    related_olds.entry(np).or_default().insert(op);
                }
            }
        } else {
            let p = tokens.get(i).copied().and_then(normalize_relative_path);
            i += 1;
            if let Some(np) = p {
                discovered.insert(np.clone());
                if let Some(ls) = layer_set.as_deref_mut() {
                    ls.insert(np);
                }
            }
        }
    }
}

pub fn parse_numstat_binary_set(raw: &str) -> HashSet<String> {
    let mut bin_set = HashSet::new();
    let tokens: Vec<&str> = raw.split('\0').collect();
    let mut i = 0;
    while i < tokens.len() {
        let row = tokens[i];
        i += 1;
        if row.is_empty() {
            continue;
        }
        let Some((a, rest)) = row.split_once('\t') else {
            continue;
        };
        let Some((r, p1)) = rest.split_once('\t') else {
            continue;
        };
        let file_path = if p1.is_empty() {
            let old_p = tokens.get(i).copied().unwrap_or("");
            let new_p = tokens.get(i + 1).copied().unwrap_or("");
            i += 2;
            if new_p.is_empty() { old_p } else { new_p }
        } else {
            p1
        };
        if (a == "-" || r == "-")
            && let Some(norm) = normalize_relative_path(file_path)
        {
            bin_set.insert(norm);
        }
    }
    bin_set
}

pub fn strip_unified_diff_prefixes(text: &str) -> String {
    let mut logical = Vec::new();
    for raw_line in text.split('\n') {
        let line = raw_line.strip_suffix('\r').unwrap_or(raw_line);
        if line.starts_with("diff --git ")
            || line.starts_with("index ")
            || line.starts_with("--- ")
            || line.starts_with("+++ ")
            || line.starts_with("@@ ")
        {
            continue;
        }
        if let Some(rest) = line
            .strip_prefix('+')
            .or_else(|| line.strip_prefix('-'))
            .or_else(|| line.strip_prefix(' '))
        {
            logical.push(rest);
        } else {
            logical.push(line);
        }
    }
    logical.join("\n")
}

pub fn choose_markdown_fence(content: &str) -> String {
    let mut max_run = 2usize;
    let mut cur_run = 0usize;
    for b in content.bytes() {
        if b == b'`' {
            cur_run += 1;
            if cur_run > max_run {
                max_run = cur_run;
            }
        } else {
            cur_run = 0;
        }
    }
    "`".repeat(max_run + 1)
}

pub fn trim_trailing_newline(s: &str) -> &str {
    s.strip_suffix("\r\n")
        .or_else(|| s.strip_suffix('\n'))
        .unwrap_or(s)
}

pub struct HeaderParams<'a> {
    pub lane: &'a str,
    pub canonical_repo: &'a str,
    pub head_sha: &'a str,
    pub clean_base: &'a str,
    pub base_sha: &'a str,
    pub excluded_count: usize,
    pub excluded_bin_count: usize,
}

pub fn build_header(
    p: &HeaderParams<'_>,
    title_str: &str,
    goal_str: &str,
    stat_str: &str,
) -> String {
    let stat_fence = choose_markdown_fence(stat_str);
    let mode_desc = if p.lane == "review" {
        "Read-Only Deep Review"
    } else {
        "Read-Only Advisor · 一刀破局顾问"
    };
    let mut lines = vec![
        format!("# [{}] {title_str}", p.lane.to_ascii_uppercase()),
        String::new(),
        "## 任务元数据".to_owned(),
        format!("- **Mode**: `{}` ({mode_desc})", p.lane),
        format!("- **Target Repo**: `{}`", p.canonical_repo),
        format!(
            "- **Local HEAD SHA (unpushed worktree snapshot)**: `{}`",
            p.head_sha
        ),
    ];
    if !p.clean_base.is_empty() {
        lines.push(format!(
            "- **Base Ref**: `{}` (`{}`)",
            p.clean_base, p.base_sha
        ));
    }
    if p.excluded_count > 0 || p.excluded_bin_count > 0 {
        lines.push(format!(
            "- **Auto-Filtered**: {} hard-denied file(s), {} binary file(s) omitted",
            p.excluded_count, p.excluded_bin_count
        ));
    }
    lines.push(String::new());
    lines.push("## Goal / Findings Checklist".to_owned());
    lines.push(goal_str.to_owned());
    lines.push(String::new());
    lines.push("## Changed Files Summary (git diff --stat)".to_owned());
    lines.push(format!("{stat_fence}text"));
    lines.push(stat_str.to_owned());
    lines.push(stat_fence);
    lines.push(String::new());
    lines.push("## Local Worktree Diff / Slices".to_owned());
    lines.push(String::new());
    lines.join("\n")
}

pub fn build_footer(lane: &str) -> String {
    let lane_instr = if lane == "review" {
        [
            "- **按修改文件逐一清单覆盖**：必须对上方修改文件逐一核查并在报告中显式覆盖，**完整列出全部经调用链证实的 P0/P1 缺陷（不限条数），禁止仅挑 2–3 条草率收工**。",
            "- **首步核查测试差异**：确认测试未被削弱或静默跳过；重点审计缺索引高频查询、前端永久卡死/无限重试、缓存 key 漏带租户/flag、以及新分支静默吞错。",
            "- **结构化输出**：`Verdict: BLOCK | WARN | PASS`、`Per-File Checklist`、`Findings (P0/P1)`。",
        ]
        .join("\n")
    } else {
        [
            "- **输出结构（≤30 行《一刀破局单》）**：",
            "  1. 盲区定位（指出既有排查忽略的真实调用链/状态机根因）；",
            "  2. 2–3 条真实端到端边界反例（含输入条件与预期不变量）；",
            "  3. 精确改点（`file:line` 级最小改动方案）。",
        ]
        .join("\n")
    };
    [
        "## 防降级与只读硬约束（Read-Only Protocol）",
        "- **最高难度强制使用 `GPT-6.2 Astra (max)`，严禁降级使用 `Terra`**（如最高档模型不可用请直接显式报错说明，严禁静默降级）。",
        "- **严格只读，严禁推送分支、提交代码或创建 PR**：仅基于本 Issue 中的脱敏本地 worktree 切片进行分析并回复。",
        "- **防御性代码不变量声明**：本任务聚焦防御性架构审计、边界条件与代码不变量验证（输入校验、状态一致性、故障隔离与可复现测试），不涉及任何越权或攻击行为。",
        &lane_instr,
        "",
        "## 完成协议尾标（必填，供本机哨兵机判）",
        "完成后必须在最终消息末尾包含以下两行（禁止省略）：",
        "```text",
        "Model Used: GPT-6.2 Astra (max)",
        "```",
        "<!-- DOTS_FINAL -->",
        "",
    ]
    .join("\n")
}

pub fn build_truncation_notice(
    max_bytes: usize,
    omitted: &[String],
    last_truncated_file: Option<&str>,
    budget_bytes: usize,
) -> String {
    let mut lines = vec![format!("> **[TRUNCATED to fit --max-bytes={max_bytes}]**")];
    if let Some(last) = last_truncated_file {
        lines.push(format!(
            "> Last included file `{last}` was truncated at byte budget."
        ));
    }
    if !omitted.is_empty() {
        lines.push(format!("> Remaining omitted file(s) ({}):", omitted.len()));
        for (shown, f) in omitted.iter().enumerate() {
            let candidate = format!("> - `{f}`");
            let probe = format!(
                "{}\n{candidate}\n> - ... ({} more)\n\n",
                lines.join("\n"),
                omitted.len() - shown
            );
            if probe.len() > budget_bytes {
                lines.push(format!(
                    "> - ... ({} more file(s) omitted)",
                    omitted.len() - shown
                ));
                break;
            }
            lines.push(candidate);
        }
    }
    lines.push(String::new());
    lines.push(String::new());
    let notice = lines.join("\n");
    if notice.len() <= budget_bytes {
        notice
    } else {
        truncate_utf8(
            &format!("> **[TRUNCATED: {} file(s) omitted]**\n\n", omitted.len()),
            budget_bytes.max(32),
        )
    }
}

pub fn build_summary_block(
    repo_root_str: &str,
    clean_base: &str,
    base_sha: &str,
    eligible_committed: &[String],
    eligible_staged: &[String],
    eligible_unstaged: &[String],
    untracked_stat_lines: &[String],
) -> Result<String, RelayError> {
    let mut summary_lines = Vec::new();
    if !eligible_committed.is_empty() {
        let mut extra = vec!["--stat=100", base_sha, "HEAD", "--"];
        for f in eligible_committed {
            extra.push(f.as_str());
        }
        let s = run_git_command(
            &build_safe_git_diff_args(repo_root_str, &extra),
            "GIT_ERROR",
            EXIT_ERROR,
        )?;
        if !s.trim().is_empty() {
            summary_lines.push(format!("[Committed: {clean_base} -> HEAD]"));
            summary_lines.push(s.trim().to_owned());
        }
    }
    if !eligible_staged.is_empty() {
        let mut extra = vec!["--cached", "--stat=100", "HEAD", "--"];
        for f in eligible_staged {
            extra.push(f.as_str());
        }
        let s = run_git_command(
            &build_safe_git_diff_args(repo_root_str, &extra),
            "GIT_ERROR",
            EXIT_ERROR,
        )?;
        if !s.trim().is_empty() {
            summary_lines.push("[Staged: HEAD -> index]".to_owned());
            summary_lines.push(s.trim().to_owned());
        }
    }
    if !eligible_unstaged.is_empty() {
        let mut extra = vec!["--stat=100", "--"];
        for f in eligible_unstaged {
            extra.push(f.as_str());
        }
        let s = run_git_command(
            &build_safe_git_diff_args(repo_root_str, &extra),
            "GIT_ERROR",
            EXIT_ERROR,
        )?;
        if !s.trim().is_empty() {
            summary_lines.push("[Unstaged: index -> worktree]".to_owned());
            summary_lines.push(s.trim().to_owned());
        }
    }
    if !untracked_stat_lines.is_empty() {
        summary_lines.push("[Untracked]".to_owned());
        summary_lines.extend(untracked_stat_lines.iter().cloned());
    }
    if summary_lines.is_empty() {
        summary_lines.push("(no text diff changes)".to_owned());
    }
    Ok(summary_lines.join("\n"))
}
