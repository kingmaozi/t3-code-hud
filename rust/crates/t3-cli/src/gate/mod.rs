//! R5.4-A deterministic review gate (`t3-hub gate`).

mod args;
mod classify;
mod collect;
mod fusion;
mod git_io;
mod scan;

use serde::Serialize;
use serde_json::{Number, Value};
use std::env;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct FusionOutput {
    mode: &'static str,
    repo: String,
    repo_class: String,
    advisor_first: bool,
    review_prioritized: bool,
    fallback_reviewer: Option<&'static str>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct GateOutput {
    repo: String,
    head: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    base: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    base_sha: Option<String>,
    snapshot_hash: String,
    author: Option<String>,
    round: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    release: Option<bool>,
    lane: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    review_stance: Option<&'static str>,
    reviewer: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    fallback_reviewer: Option<&'static str>,
    reason: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    regression_scope: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    fail_fast_rule: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    re_review_note: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    consultant_trigger: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    review_prompt_hints: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    release_blockers: Option<Vec<t3_protocol::memory::ReleaseBlockerDefect>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    release_check_error: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    fusion: Option<FusionOutput>,
    file_count: usize,
    lines: usize,
    prod_file_count: usize,
    prod_lines: usize,
    files: Vec<String>,
    red_hits: Vec<String>,
    yellow_reasons: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    expected_hash: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    drift: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    logged_to: Option<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct MetricsRow<'a> {
    ts: String,
    repo: &'a str,
    lane: &'static str,
    files: usize,
    lines: usize,
    prod_files: usize,
    prod_lines: usize,
    hash: &'a str,
    wall_sec: Value,
    rejects: Value,
    rereads: Value,
    task: Option<&'a str>,
}

fn js_number_value(opt: Option<f64>) -> Value {
    let Some(n) = opt else {
        return Value::Null;
    };
    if !n.is_finite() {
        return Value::Null;
    }
    if n == 0.0 {
        return Value::Number(Number::from(0));
    }
    if n.fract() == 0.0 && n >= (i64::MIN as f64) && n <= (i64::MAX as f64) {
        #[allow(
            clippy::cast_possible_truncation,
            reason = "validated finite integer within i64 range"
        )]
        let int_val = n as i64;
        return Value::Number(Number::from(int_val));
    }
    Number::from_f64(n).map_or(Value::Null, Value::Number)
}

/// Formats a UTC `SystemTime` as ISO-8601 `YYYY-MM-DDTHH:MM:SS.mmmZ` matching JS `Date.toISOString()`.
fn format_iso8601_utc(now: SystemTime) -> String {
    let dur = now.duration_since(UNIX_EPOCH).unwrap_or_default();
    let total_secs = dur.as_secs();
    let millis = dur.subsec_millis();
    #[allow(
        clippy::cast_possible_wrap,
        reason = "Unix epoch day count fits comfortably in i64"
    )]
    let days = (total_secs / 86_400) as i64;
    let secs_of_day = total_secs % 86_400;
    let hour = secs_of_day / 3600;
    let minute = (secs_of_day % 3600) / 60;
    let second = secs_of_day % 60;

    // Howard Hinnant civil-from-days algorithm (days since 1970-01-01).
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097).cast_unsigned();
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe.cast_signed() + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if month <= 2 { y + 1 } else { y };

    format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}.{millis:03}Z")
}

fn home_dir() -> Result<PathBuf, String> {
    env::var("HOME")
        .ok()
        .filter(|h| !h.is_empty())
        .map(PathBuf::from)
        .ok_or_else(|| "cannot resolve HOME directory for --log".to_owned())
}

enum ReleaseDefectCheck {
    Clear,
    Blocked(Vec<t3_protocol::memory::ReleaseBlockerDefect>),
    CheckFailed(String),
}

/// Strictly read-only, fail-closed query against Vault A for active open/deferred
/// high-risk or release-blocking skipped defects bound to `project_root`.
///
/// Uses `crate::adapter::default_vault_dir()` so `$T3_MEMORY_VAULT_DIR`,
/// `$T3_HUB_MEMORY_DIR`, `$T3_HUB_DIR/memory`, and `$HOME/.t3/hub/memory` stay
/// 100% aligned with `t3-hub memory`, `t3-hub dream`, and `t3-hub defect`.
/// Only a cleanly absent vault returns `Clear`; symlinks, corrupt DBs, bind errors,
/// or SQL failures return `CheckFailed` so `--release` fails closed.
fn check_release_blockers_readonly(project_root: &std::path::Path) -> ReleaseDefectCheck {
    let vault_dir = crate::adapter::default_vault_dir();
    match fs::symlink_metadata(&vault_dir) {
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            return ReleaseDefectCheck::Clear;
        }
        Err(err) => {
            return ReleaseDefectCheck::CheckFailed(format!(
                "无法检查记忆库目录 {}: {err}",
                vault_dir.display()
            ));
        }
        Ok(meta) => {
            if meta.file_type().is_symlink() || !meta.file_type().is_dir() {
                return ReleaseDefectCheck::CheckFailed(format!(
                    "记忆库目录异常（非普通目录或为符号链接）: {}",
                    vault_dir.display()
                ));
            }
        }
    }

    let db_path = vault_dir.join("index.sqlite");
    match fs::symlink_metadata(&db_path) {
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            return ReleaseDefectCheck::Clear;
        }
        Err(err) => {
            return ReleaseDefectCheck::CheckFailed(format!(
                "无法检查记忆库文件 {}: {err}",
                db_path.display()
            ));
        }
        Ok(meta) => {
            if meta.file_type().is_symlink() || !meta.file_type().is_file() {
                return ReleaseDefectCheck::CheckFailed(format!(
                    "记忆库文件异常（非普通文件或为符号链接）: {}",
                    db_path.display()
                ));
            }
        }
    }

    let identity = match t3_core::VerifiedProjectIdentity::bind(project_root) {
        Ok(id) => id,
        Err(err) => {
            return ReleaseDefectCheck::CheckFailed(format!(
                "发版缺陷核查项目绑定失败 ({}): {err}",
                project_root.display()
            ));
        }
    };

    let vault = match t3_memory::MemoryVault::open_readonly_offline(&vault_dir) {
        Ok(v) => v,
        Err(err) => {
            return ReleaseDefectCheck::CheckFailed(format!(
                "发版缺陷只读打开记忆库失败 ({}): {err}",
                db_path.display()
            ));
        }
    };

    match vault.list_release_blockers_with_identity(&identity) {
        Ok(blockers) if blockers.is_empty() => ReleaseDefectCheck::Clear,
        Ok(blockers) => ReleaseDefectCheck::Blocked(blockers),
        Err(err) => ReleaseDefectCheck::CheckFailed(format!("发版缺陷查询失败: {err}")),
    }
}

/// Strictly read-only CodeGraph advisory hint for reviewers (cycles / oversized touched files).
fn query_codegraph_bloat_hint(
    project_root: &std::path::Path,
    touched_files: &[String],
) -> Option<String> {
    let hub_dir = crate::adapter::default_hub_dir();
    let identity = t3_core::VerifiedProjectIdentity::bind(project_root).ok()?;
    let cg = t3_codegraph::CodeGraph::open_readonly_offline(&hub_dir, &identity)
        .ok()
        .flatten()?;
    let bloat = cg.bloat_signals().ok()?;
    let oversized_touched: Vec<String> = bloat
        .oversized_files
        .iter()
        .filter(|f| touched_files.iter().any(|t| t == &f.rel_path))
        .take(4)
        .map(|f| format!("{}({}行)", f.rel_path, f.line_count))
        .collect();
    let mut parts = Vec::new();
    if !bloat.module_cycles.is_empty() {
        parts.push(format!("模块循环依赖={}组", bloat.module_cycles.len()));
    }
    if !oversized_touched.is_empty() {
        parts.push(format!(
            "本次改到超大文件=[{}]",
            oversized_touched.join(", ")
        ));
    }
    if parts.is_empty() {
        None
    } else {
        Some(format!(
            "【CodeGraph 防臃肿雷达】{} — 审查时重点核查是否继续堆叠职责或引入新耦合",
            parts.join("；")
        ))
    }
}

fn run_gate_inner(raw_args: &[String]) -> Result<ExitCode, String> {
    let parsed = args::parse_args(raw_args)?;
    let policy = fusion::load_validated_fusion_policy(parsed.no_fusion);
    let info = collect::collect_candidate(&parsed.cwd, parsed.base.as_deref(), policy.is_some())?;
    let fusion_ctx = fusion::build_fusion_context(policy.as_ref(), &info.origin_urls_raw);

    let verdict = if let Some(author) = parsed.author.as_deref() {
        classify::classify(
            &info,
            author,
            parsed.round,
            parsed.is_final,
            parsed.release,
            &fusion_ctx,
        )?
    } else {
        classify::verify_hash_only_verdict()
    };

    if let Some(diff_out) = parsed.diff_out.as_deref() {
        fs::write(diff_out, &info.unified_patch)
            .map_err(|err| format!("failed to write --diff-out {}: {err}", diff_out.display()))?;
    }

    let repo = info
        .root
        .file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    let head: String = info.head_sha.chars().take(12).collect();
    let base_sha = info
        .base_sha
        .as_deref()
        .map(|s| s.chars().take(12).collect());

    let mut review_prompt_hints = verdict.review_prompt_hints.filter(|h| !h.is_empty());
    if let Some(hints) = review_prompt_hints.as_mut()
        && let Some(cg_hint) = query_codegraph_bloat_hint(&info.root, &info.files)
    {
        hints.push(cg_hint);
    }

    let release_defect_check = if parsed.release {
        check_release_blockers_readonly(&info.root)
    } else {
        ReleaseDefectCheck::Clear
    };
    let (release_blockers_found, release_check_error) = match release_defect_check {
        ReleaseDefectCheck::Clear => (Vec::new(), None),
        ReleaseDefectCheck::Blocked(blockers) => (blockers, None),
        ReleaseDefectCheck::CheckFailed(err) => (Vec::new(), Some(err)),
    };
    let hard_blocked_release = !release_blockers_found.is_empty();
    let failed_release_check = release_check_error.is_some();
    let release_denied = hard_blocked_release || failed_release_check;

    let fusion_out = if fusion_ctx.active {
        let is_gpt_or_frontend = parsed
            .author
            .as_deref()
            .is_some_and(classify::is_gpt_or_frontend_author);
        Some(FusionOutput {
            mode: "fusion",
            repo: fusion_ctx.repo.unwrap_or_default(),
            repo_class: fusion_ctx.repo_class.unwrap_or_default(),
            advisor_first: fusion_ctx.can_dots_advisor && !is_gpt_or_frontend,
            review_prioritized: verdict.reviewer == Some(fusion::DOTS_ASTRA_REVIEWER),
            fallback_reviewer: verdict.fallback_reviewer,
        })
    } else {
        None
    };

    let (expected_hash, drift) = match parsed.verify_hash {
        Some(expected) => {
            let is_drift = expected != info.snapshot_hash;
            (Some(expected), Some(is_drift))
        }
        None => (None, None),
    };

    let mut out = GateOutput {
        repo,
        head,
        base: info.base_ref,
        base_sha,
        snapshot_hash: info.snapshot_hash,
        author: parsed.author,
        round: parsed.round,
        release: if parsed.release { Some(true) } else { None },
        lane: if hard_blocked_release {
            "BLOCKED_RELEASE_DEFECT"
        } else if failed_release_check {
            "BLOCKED_RELEASE_DEFECT_CHECK_FAILED"
        } else {
            verdict.lane
        },
        review_stance: verdict.review_stance,
        reviewer: if release_denied {
            None
        } else {
            verdict.reviewer
        },
        fallback_reviewer: if release_denied {
            None
        } else {
            verdict.fallback_reviewer
        },
        reason: if hard_blocked_release {
            format!(
                "发版硬拦截：存在 {} 项未闭环的高危/发版阻断跳过问题，禁止发版；请先修复并用 `t3-hub defect mark --id <id> --state fixed` 闭环后再发版",
                release_blockers_found.len()
            )
        } else if let Some(err) = release_check_error.as_deref() {
            format!("发版硬拦截（Fail-Closed）：无法完成高危缺陷核查，禁止静默放行：{err}")
        } else {
            verdict.reason
        },
        regression_scope: verdict.regression_scope,
        fail_fast_rule: verdict.fail_fast_rule,
        re_review_note: verdict.re_review_note,
        consultant_trigger: verdict.consultant_trigger,
        review_prompt_hints,
        release_blockers: if hard_blocked_release {
            Some(release_blockers_found)
        } else {
            None
        },
        release_check_error,
        fusion: fusion_out,
        file_count: info.files.len(),
        lines: info.total_lines,
        prod_file_count: info.prod_file_count,
        prod_lines: info.prod_lines,
        files: info.files,
        red_hits: info.red_hits.into_iter().take(8).collect(),
        yellow_reasons: info.yellow_reasons.into_iter().take(8).collect(),
        expected_hash,
        drift,
        logged_to: None,
    };

    if parsed.log {
        let metrics_file = home_dir()?.join(".t3").join("hub").join("metrics.jsonl");
        if let Some(parent) = metrics_file.parent() {
            fs::create_dir_all(parent).map_err(|err| {
                format!(
                    "failed to create metrics directory {}: {err}",
                    parent.display()
                )
            })?;
        }
        let row = MetricsRow {
            ts: format_iso8601_utc(SystemTime::now()),
            repo: &out.repo,
            lane: out.lane,
            files: out.file_count,
            lines: out.lines,
            prod_files: out.prod_file_count,
            prod_lines: out.prod_lines,
            hash: &out.snapshot_hash,
            wall_sec: js_number_value(parsed.wall_sec),
            rejects: js_number_value(parsed.rejects),
            rereads: js_number_value(parsed.rereads),
            task: if parsed.task.is_empty() {
                None
            } else {
                Some(parsed.task.as_str())
            },
        };
        let line = serde_json::to_string(&row)
            .map_err(|err| format!("failed to serialize metrics row: {err}"))?;
        let mut file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&metrics_file)
            .map_err(|err| format!("failed to open {}: {err}", metrics_file.display()))?;
        writeln!(file, "{line}")
            .map_err(|err| format!("failed to write {}: {err}", metrics_file.display()))?;
        out.logged_to = Some(metrics_file.to_string_lossy().into_owned());
    }

    let json = serde_json::to_string_pretty(&out)
        .map_err(|err| format!("failed to serialize gate output: {err}"))?;
    println!("{json}");

    if let Some(blockers) = out.release_blockers.as_ref()
        && !blockers.is_empty()
    {
        for b in blockers {
            eprintln!(
                "RELEASE_BLOCKED: id={} state={} severity={} title={}",
                b.id,
                b.defect_state.as_str(),
                b.severity.map_or("unspecified", |s| s.as_str()),
                b.title
            );
        }
        return Ok(ExitCode::from(3));
    }

    if let Some(err) = out.release_check_error.as_deref() {
        eprintln!("RELEASE_BLOCKED_CHECK_FAILED: {err}");
        return Ok(ExitCode::from(3));
    }

    if let (Some(expected), Some(true)) = (out.expected_hash.as_deref(), out.drift) {
        eprintln!(
            "DRIFT_DETECTED: expected={expected} actual={}",
            out.snapshot_hash
        );
        return Ok(ExitCode::from(2));
    }

    Ok(ExitCode::SUCCESS)
}

pub fn run_gate_cmd(raw_args: &[String]) -> ExitCode {
    match run_gate_inner(raw_args) {
        Ok(code) => code,
        Err(err) => {
            eprintln!("Error: {err}");
            ExitCode::from(1)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn formats_iso8601_utc_correctly() {
        let epoch_plus = UNIX_EPOCH + Duration::from_millis(1_700_000_000_123);
        assert_eq!(format_iso8601_utc(epoch_plus), "2023-11-14T22:13:20.123Z");
        assert_eq!(format_iso8601_utc(UNIX_EPOCH), "1970-01-01T00:00:00.000Z");
    }

    #[test]
    fn formats_js_numbers_without_trailing_dot_zero() {
        assert_eq!(js_number_value(Some(12.0)), Value::Number(Number::from(12)));
        assert_eq!(js_number_value(Some(-0.0)), Value::Number(Number::from(0)));
        assert_eq!(js_number_value(Some(12.5)).to_string(), "12.5");
        assert_eq!(js_number_value(None), Value::Null);
    }

    #[test]
    fn release_gate_hard_blocks_on_deferred_high_risk_defect_and_unblocks_after_fix()
    -> Result<(), Box<dyn std::error::Error>> {
        use std::process::Command;
        use t3_core::VerifiedProjectIdentity;
        use t3_memory::MemoryVault;
        use t3_protocol::memory::{
            DefectSeverity, DefectState, MemoryModule, RecordSpec, SaveRequest, SourceOrigin,
        };

        let base = env::temp_dir().join(format!("t3-gate-release-block-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let repo = base.join("repo");
        let vault_dir = base.join("vault");
        fs::create_dir_all(&repo)?;
        fs::create_dir_all(&vault_dir)?;

        let run_git = |args: &[&str]| -> Result<(), Box<dyn std::error::Error>> {
            let st = Command::new("git")
                .arg("-C")
                .arg(&repo)
                .args(args)
                .status()?;
            assert!(st.success(), "git {args:?} failed");
            Ok(())
        };
        run_git(&["init", "-q"])?;
        run_git(&["config", "user.email", "test@local.invalid"])?;
        run_git(&["config", "user.name", "Test User"])?;
        fs::write(repo.join("app.rs"), "pub fn init() {}\n")?;
        run_git(&["add", "."])?;
        run_git(&["commit", "-q", "-m", "init"])?;
        fs::write(repo.join("app.rs"), "pub fn init() { let _ = 1; }\n")?;

        let identity = VerifiedProjectIdentity::bind(&repo)?;
        let vault = MemoryVault::open_offline(&vault_dir)?;
        let saved = vault.save_with_identity(
            &identity,
            &SaveRequest {
                project_root: Some(identity.canonical_root().to_string_lossy().into_owned()),
                project_slug: None,
                id: None,
                module: Some(MemoryModule::Pitfalls),
                kind: Some("pitfall".to_owned()),
                title: "高危跳过缺陷：并发扣款缺锁".to_owned(),
                content: "并发扣款路径未加行锁，开发阶段临时跳过，上线前必须修复。".to_owned(),
                agent: Some("claude".to_owned()),
                tags: vec!["skipped-bug".to_owned()],
                scope: None,
                worktree_id: None,
                branch_name: None,
                supersedes_id: None,
                conflict_guard: None,
                auto_evolve: None,
                record_history: None,
                reject_protected_supersedes: None,
                spec: RecordSpec {
                    source_origin: Some(SourceOrigin::Agent),
                    defect_state: Some(DefectState::Deferred),
                    severity: Some(DefectSeverity::Critical),
                    release_blocker: Some(true),
                    evidence_ref: Some("app.rs:1".to_owned()),
                    ..RecordSpec::default()
                },
            },
        )?;
        let defect_id = saved
            .item
            .as_ref()
            .map(|i| i.id.clone())
            .ok_or("missing saved defect")?;

        // Direct read-only helper detects the blocker without creating/writing anything.
        let ro_vault = MemoryVault::open_readonly_offline(&vault_dir)?;
        let blockers = ro_vault.list_release_blockers_with_identity(&identity)?;
        assert_eq!(blockers.len(), 1);
        assert_eq!(blockers[0].id, defect_id);

        // Mark fixed -> unblocked.
        vault.update_defect_state_with_identity(
            &identity,
            &defect_id,
            DefectState::Fixed,
            None,
            Some(false),
            Some("fixed-in-test"),
        )?;
        let ro_vault2 = MemoryVault::open_readonly_offline(&vault_dir)?;
        assert!(
            ro_vault2
                .list_release_blockers_with_identity(&identity)?
                .is_empty()
        );

        let _ = fs::remove_dir_all(&base);
        Ok(())
    }
}
