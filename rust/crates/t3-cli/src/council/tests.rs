//! Unit tests for `t3-hub council` (`plan`, `prepare-r2`, `verify-r0`, guards, and shuffle).

use super::blind::deterministic_shuffle;
use super::io_guard::{
    MAX_REGULAR_FILE_BYTES, cred_bearer_header_re, cred_kv_assignment_re, cred_pem_private_key_re,
    cred_secret_token_prefix_re, detect_summary_identity_leak, find_forbidden_credential_key,
    forbidden_basename_re, forbidden_json_key_re, read_and_hash_r0, read_regular_file_limited,
    scan_credential_text,
};
use super::plan_eval::evaluate_quorum;
use super::{execute_council_json, format_js_number, parse_iso_date_ms};
use serde_json::{Value, json};
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

static TEST_SEQ: AtomicU64 = AtomicU64::new(0);

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(tag: &str) -> Result<Self, String> {
        let id = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir =
            std::env::temp_dir().join(format!("t3-council-unit-{tag}-{}-{id}", std::process::id()));
        fs::create_dir_all(&dir).map_err(|e| format!("create temp dir failed: {e}"))?;
        Ok(Self { path: dir })
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn svec(items: &[&str]) -> Vec<String> {
    items.iter().map(|s| (*s).to_owned()).collect()
}

fn parse_out(args: &[&str]) -> Result<(Value, u8), String> {
    let (raw, code) = execute_council_json(&svec(args));
    let val: Value =
        serde_json::from_str(&raw).map_err(|e| format!("invalid JSON output: {e}\n{raw}"))?;
    Ok((val, code))
}

#[test]
fn council_static_regexes_compile() {
    assert!(forbidden_basename_re().is_some());
    assert!(forbidden_json_key_re().is_some());
    assert!(cred_pem_private_key_re().is_some());
    assert!(cred_kv_assignment_re().is_some());
    assert!(cred_secret_token_prefix_re().is_some());
    assert!(cred_bearer_header_re().is_some());
}

#[test]
fn council_iso_date_and_number_formatting() {
    assert_eq!(parse_iso_date_ms("1970-01-01T00:00:00.000Z"), Some(0));
    assert_eq!(
        parse_iso_date_ms("2026-12-10T18:00:00+08:00"),
        parse_iso_date_ms("2026-12-10T10:00:00Z")
    );
    assert_eq!(
        parse_iso_date_ms("2026-12-10T10:00Z"),
        parse_iso_date_ms("2026-12-10T10:00:00.000Z")
    );
    assert_eq!(
        parse_iso_date_ms("2026-12-10"),
        parse_iso_date_ms("2026-12-10T00:00:00.000Z")
    );
    assert_eq!(parse_iso_date_ms("not-a-date"), None);

    assert_eq!(format_js_number(-0.0), "0");
    assert_eq!(format_js_number(88.0), "88");
    assert_eq!(format_js_number(12.25), "12.25");
}

#[test]
fn council_cli_fail_closed_validation() -> Result<(), String> {
    let (v, code) = parse_out(&[])?;
    assert_eq!(code, 2);
    assert_eq!(v["ok"], false);
    assert_eq!(v["error"], "MISSING_SUBCOMMAND");

    let (v, code) = parse_out(&["bogus"])?;
    assert_eq!(code, 2);
    assert_eq!(v["error"], "INVALID_SUBCOMMAND");

    let (v, code) = parse_out(&["plan", "--unknown-flag"])?;
    assert_eq!(code, 2);
    assert_eq!(v["error"], "UNKNOWN_FLAG");

    let (v, code) = parse_out(&["plan", "--threshold", "--strict-stale"])?;
    assert_eq!(code, 2);
    assert_eq!(v["error"], "MISSING_VALUE");

    let (v, code) = parse_out(&["plan", "--threshold", "88", "--threshold", "90"])?;
    assert_eq!(code, 2);
    assert_eq!(v["error"], "DUPLICATE_OPTION");
    assert_eq!(v["option"], "threshold");

    let (v, code) = parse_out(&["plan", "--threshold", "0"])?;
    assert_eq!(code, 2);
    assert_eq!(v["error"], "INVALID_NUMBER");

    let (v, code) = parse_out(&["plan", "--opus-order", "devin,devin"])?;
    assert_eq!(code, 2);
    assert_eq!(v["error"], "INVALID_OPUS_ORDER");

    Ok(())
}

#[test]
fn council_quorum_modes() {
    let q3 = evaluate_quorum(&["devin", "codex", "antigravity"]);
    assert_eq!(q3.mode, "full_council_3");
    assert!(q3.quorum_met);
    assert!(q3.allow_r2);
    assert!(!q3.freeze_irreversible);

    let q2 = evaluate_quorum(&["devin", "codex"]);
    assert_eq!(q2.mode, "dual_domain_2");
    assert!(q2.quorum_met);
    assert!(q2.allow_r2);

    let q1 = evaluate_quorum(&["antigravity", "antigravity"]);
    assert_eq!(q1.mode, "single_domain_risk_only");
    assert!(!q1.quorum_met);
    assert!(!q1.allow_r2);
    assert!(q1.freeze_irreversible);

    let q0 = evaluate_quorum(&[]);
    assert_eq!(q0.mode, "suspended_no_quorum");
    assert!(!q0.quorum_met);
}

#[test]
fn council_credential_and_identity_guards() {
    assert!(scan_credential_text("plain decision brief", "r0-file", "/tmp/r0.md").is_ok());

    let pem_err = scan_credential_text(
        "-----BEGIN RSA PRIVATE KEY-----\nabc",
        "r0-file",
        "/tmp/r0.md",
    );
    assert!(pem_err.is_err());

    let kv_err = scan_credential_text("api_key = supersecret123", "r0-file", "/tmp/r0.md");
    assert!(kv_err.is_err());

    let tok_err = scan_credential_text("leaked sk-proj-abcdefghij1234", "r0-file", "/tmp/r0.md");
    assert!(tok_err.is_err());

    let bearer_err = scan_credential_text(
        "Authorization: Bearer abcdefghijklmnop1234",
        "r0-file",
        "/tmp/r0.md",
    );
    assert!(bearer_err.is_err());

    let key_hit = find_forbidden_credential_key(&json!({
        "nested": { "items": [{ "accessToken": "x" }] }
    }));
    assert_eq!(
        key_hit,
        Some((
            "accessToken".to_owned(),
            "nested.items[0].accessToken".to_owned()
        ))
    );

    assert_eq!(detect_summary_identity_leak("方案安全可行，无身份词"), None);
    assert_eq!(
        detect_summary_identity_leak("建议采用 agy-opus 观点"),
        Some("agy-opus")
    );
    assert_eq!(
        detect_summary_identity_leak("红队认为风险偏高"),
        Some("红队")
    );
    assert_eq!(detect_summary_identity_leak("solution is solid"), None);
}

#[test]
fn council_file_cap_and_r0_hash_verify() -> Result<(), String> {
    let dir = TempDir::new("io")?;
    let r0 = dir.path.join("r0.md");
    fs::write(&r0, b"# R0 Brief\nhello council\n").map_err(|e| e.to_string())?;

    let info = read_and_hash_r0(&r0.to_string_lossy()).map_err(|e| e.message)?;
    assert_eq!(info.r0_hash.len(), 16);
    assert_eq!(info.r0_bytes, 25);

    let r0_str = r0.to_string_lossy().into_owned();
    let (ok_val, ok_code) = parse_out(&[
        "verify-r0",
        "--r0-file",
        &r0_str,
        "--expected-hash",
        &info.r0_hash,
    ])?;
    assert_eq!(ok_code, 0);
    assert_eq!(ok_val["ok"], true);
    assert_eq!(ok_val["r0Hash"], info.r0_hash);

    let (bad_val, bad_code) = parse_out(&[
        "verify-r0",
        "--r0-file",
        &r0_str,
        "--expected-hash",
        "0000000000000000",
    ])?;
    assert_eq!(bad_code, 2);
    assert_eq!(bad_val["error"], "R0_HASH_MISMATCH");

    let big = dir.path.join("too-big.txt");
    let big_data = vec![b'a'; MAX_REGULAR_FILE_BYTES + 1];
    fs::write(&big, &big_data).map_err(|e| e.to_string())?;
    let big_res = read_regular_file_limited(
        &big.to_string_lossy(),
        "r0-file",
        MAX_REGULAR_FILE_BYTES,
        false,
        "R0_FILE_UNREADABLE",
    );
    match big_res {
        Err(e) => assert_eq!(e.error, "FILE_TOO_LARGE"),
        Ok(_) => return Err("expected FILE_TOO_LARGE".to_owned()),
    }

    Ok(())
}

#[test]
fn council_deterministic_shuffle_and_prepare_r2() -> Result<(), String> {
    let a = deterministic_shuffle(vec!["agy-carbon", "codex-sol", "opus"], "fixed-seed-42");
    let b = deterministic_shuffle(vec!["agy-carbon", "codex-sol", "opus"], "fixed-seed-42");
    assert_eq!(a, b);

    let dir = TempDir::new("r2")?;
    let r1_path = dir.path.join("r1.json");
    let payload = json!({
        "r0Hash": "0123456789abcdef",
        "stances": [
            { "seatId": "devin-opus", "stance": "approve", "summary": "成本可控且回滚路径清晰" },
            { "seatId": "codex-sol", "stance": "approve", "summary": "账本无明显资金敞口" },
            { "seatId": "agy-carbon", "stance": "approve", "summary": "复用现有接口改动最小" }
        ]
    });
    fs::write(
        &r1_path,
        serde_json::to_string_pretty(&payload).map_err(|e| e.to_string())?,
    )
    .map_err(|e| e.to_string())?;

    let r1_str = r1_path.to_string_lossy().into_owned();
    let (v, code) = parse_out(&[
        "prepare-r2",
        "--input",
        &r1_str,
        "--seed",
        "fixed-seed-42",
        "--r0-hash",
        "0123456789ABCDEF",
    ])?;
    assert_eq!(code, 0);
    assert_eq!(v["ok"], true);
    assert_eq!(v["unanimousDetected"], true);
    assert_eq!(v["rebuttalAssignments"][0]["forcedDevilsAdvocate"], true);
    assert!(v["rebuttalAssignments"][0]["devilsAdvocatePrompt"].is_string());

    Ok(())
}

#[test]
fn council_plan_end_to_end_with_quota_and_oversize_r0() -> Result<(), String> {
    let dir = TempDir::new("plan")?;
    let quota_path = dir.path.join("quota.json");
    let quota = json!({
        "instances": {
            "inst-1": {
                "usageLimits": {
                    "checkedAt": "2026-12-10T09:00:00.000Z",
                    "windows": [
                        { "id": "3p-5h", "usedPercent": 92 },
                        { "id": "3p-weekly", "usedPercent": 40 },
                        { "id": "gemini-5h", "usedPercent": 20 },
                        { "id": "gemini-weekly", "usedPercent": 35 }
                    ]
                }
            }
        }
    });
    fs::write(
        &quota_path,
        serde_json::to_string_pretty(&quota).map_err(|e| e.to_string())?,
    )
    .map_err(|e| e.to_string())?;

    let r0_path = dir.path.join("big-r0.md");
    fs::write(&r0_path, vec![b'x'; 5000]).map_err(|e| e.to_string())?;

    let q_str = quota_path.to_string_lossy().into_owned();
    let r0_str = r0_path.to_string_lossy().into_owned();
    let (v, code) = parse_out(&[
        "plan",
        "--quota-file",
        &q_str,
        "--r0-file",
        &r0_str,
        "--now",
        "2026-12-10T10:00:00.000Z",
    ])?;
    assert_eq!(code, 0);
    assert_eq!(v["ok"], true);
    assert_eq!(v["mode"], "full_council_3");
    assert_eq!(v["r0Oversize"], true);
    assert_eq!(v["r0Bytes"], 5000);
    assert_eq!(v["seats"][0]["activeSourceId"], "devin-opus");
    assert_eq!(v["seats"][0]["fallbackReady"], false);
    assert_eq!(
        v["seats"][0]["fallbackTarget"]["unavailableReason"],
        "quota_threshold_exceeded"
    );

    Ok(())
}

#[test]
fn council_iso_date_utf8_no_panic_and_tz_validation() -> Result<(), String> {
    // Non-ASCII UTF-8 bytes crossing slice offsets must return None (never panic).
    for bad in [
        "2026-12-1日",
        "2026-1日-10",
        "2026-12-10T18:0日:00Z",
        "2026-12-10T18:00:00+08:0日",
        "日日日日-12-10",
    ] {
        assert_eq!(parse_iso_date_ms(bad), None, "expected None for {bad}");
    }

    // Invalid timezone offsets must be rejected to match Node Date.parse.
    for bad_tz in [
        "2026-12-10T18:00:00+08",
        "2026-12-10T18:00:00-08",
        "2026-12-10T18:00:00+24:00",
        "2026-12-10T18:00:00+25:00",
        "2026-12-10T18:00:00+08:60",
        "2026-12-10T18:00:00+08:00:00",
        "2026-12-10T18:00:00XYZ",
    ] {
        assert_eq!(
            parse_iso_date_ms(bad_tz),
            None,
            "expected None for {bad_tz}"
        );
    }

    // Valid offsets & fractional seconds.
    assert_eq!(
        parse_iso_date_ms("2026-12-10T18:00:00+0800"),
        parse_iso_date_ms("2026-12-10T10:00:00Z")
    );
    assert_eq!(
        parse_iso_date_ms("2026-12-10T18:00:00-00:00"),
        parse_iso_date_ms("2026-12-10T18:00:00Z")
    );
    assert_eq!(
        parse_iso_date_ms("2026-12-10T24:00:00Z"),
        parse_iso_date_ms("2026-12-11T00:00:00Z")
    );

    // Naive date-time parses deterministically and advances 1 hour cleanly.
    let naive_a = parse_iso_date_ms("2026-12-10T18:00:00").ok_or("naive_a parse failed")?;
    let naive_b = parse_iso_date_ms("2026-12-10T19:00:00").ok_or("naive_b parse failed")?;
    assert_eq!(naive_b - naive_a, 3_600_000);

    // CLI `--now 2026-12-1日` returns INVALID_NOW with exit 2 (never panics).
    let (v, code) = parse_out(&["plan", "--now", "2026-12-1日"])?;
    assert_eq!(code, 2);
    assert_eq!(v["ok"], false);
    assert_eq!(v["error"], "INVALID_NOW");

    Ok(())
}

#[test]
fn council_plan_instances_array_and_tie_key_order() -> Result<(), String> {
    let dir = TempDir::new("instances")?;

    // 1) `instances` as JSON array with an over-threshold AGY Carbon snapshot.
    let arr_quota = dir.path.join("quota-array.json");
    let arr_json = r#"{
  "instances": [
    {
      "usageLimits": {
        "checkedAt": "2026-12-1日",
        "windows": [{ "id": "gemini-5h", "usedPercent": 10 }]
      }
    },
    {
      "usageLimits": {
        "checkedAt": "2026-12-10T09:30:00.000Z",
        "windows": [
          { "id": "3p-5h", "usedPercent": 20 },
          { "id": "3p-weekly", "usedPercent": 30 },
          { "id": "gemini-5h", "usedPercent": 95 },
          { "id": "gemini-weekly", "usedPercent": 40 }
        ]
      }
    }
  ]
}"#;
    fs::write(&arr_quota, arr_json).map_err(|e| e.to_string())?;
    let arr_str = arr_quota.to_string_lossy().into_owned();
    let (v, code) = parse_out(&[
        "plan",
        "--quota-file",
        &arr_str,
        "--now",
        "2026-12-10T10:00:00.000Z",
    ])?;
    assert_eq!(code, 0);
    assert_eq!(v["quotaAvailable"], true);
    assert_eq!(v["selectedInstanceId"], "1");
    assert_eq!(v["seats"][2]["seatId"], "agy-carbon");
    assert_eq!(v["seats"][2]["status"], "absent");
    assert_eq!(v["seats"][2]["reason"], "quota_threshold_exceeded");
    assert_eq!(v["mode"], "dual_domain_2");

    // 2) `instances` as JSON object with tied `checkedAt` and non-alphabetical keys
    // (`z-inst` before `a-inst`): original document order must win (`z-inst`).
    let tie_quota = dir.path.join("quota-tie.json");
    let tie_json = r#"{
  "instances": {
    "z-inst": {
      "usageLimits": {
        "checkedAt": "2026-12-10T09:00:00.000Z",
        "windows": [
          { "id": "3p-5h", "usedPercent": 96 },
          { "id": "3p-weekly", "usedPercent": 40 },
          { "id": "gemini-5h", "usedPercent": 96 },
          { "id": "gemini-weekly", "usedPercent": 40 }
        ]
      }
    },
    "a-inst": {
      "usageLimits": {
        "checkedAt": "2026-12-10T09:00:00.000Z",
        "windows": [
          { "id": "3p-5h", "usedPercent": 10 },
          { "id": "3p-weekly", "usedPercent": 10 },
          { "id": "gemini-5h", "usedPercent": 10 },
          { "id": "gemini-weekly", "usedPercent": 10 }
        ]
      }
    }
  }
}"#;
    fs::write(&tie_quota, tie_json).map_err(|e| e.to_string())?;
    let tie_str = tie_quota.to_string_lossy().into_owned();
    let (v, code) = parse_out(&[
        "plan",
        "--quota-file",
        &tie_str,
        "--opus-order",
        "agy",
        "--absent",
        "codex-sol",
        "--now",
        "2026-12-10T10:00:00.000Z",
    ])?;
    assert_eq!(code, 0);
    assert_eq!(v["selectedInstanceId"], "z-inst");
    assert_eq!(v["mode"], "suspended_no_quorum");
    assert_eq!(v["freezeIrreversible"], true);

    Ok(())
}

#[test]
fn council_r0_exact_1mib_boundary_succeeds() -> Result<(), String> {
    let dir = TempDir::new("exact-1mib")?;
    let exact = dir.path.join("exact-1mib.md");
    fs::write(&exact, vec![b'a'; MAX_REGULAR_FILE_BYTES]).map_err(|e| e.to_string())?;
    let exact_str = exact.to_string_lossy().into_owned();

    let info = read_and_hash_r0(&exact_str).map_err(|e| e.message)?;
    assert_eq!(info.r0_bytes, MAX_REGULAR_FILE_BYTES);
    assert_eq!(info.r0_hash.len(), 16);

    let (v, code) = parse_out(&[
        "verify-r0",
        "--r0-file",
        &exact_str,
        "--expected-hash",
        &info.r0_hash,
    ])?;
    assert_eq!(code, 0);
    assert_eq!(v["ok"], true);
    assert_eq!(v["r0Bytes"], MAX_REGULAR_FILE_BYTES);

    Ok(())
}
