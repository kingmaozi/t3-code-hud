//! Gemini.app review CLI only. No alternate provider or model fallback.
use crate::{Error, Result, runner::capture};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    env,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::atomic::AtomicBool,
    time::Duration,
};

/// 方案 A（全员 Carbon + 30 分钟预算）：单次 `advise` 外层超时硬顶 1800s（旧 240s）。
pub const MAX_ADVISE_TIMEOUT: Duration = Duration::from_secs(1800);

/// `advise` 实际执行超时：调用方传参超过硬顶时截断至 `MAX_ADVISE_TIMEOUT`。
pub fn capped_advise_timeout(timeout: Duration) -> Duration {
    timeout.min(MAX_ADVISE_TIMEOUT)
}

#[derive(Debug, Default)]
pub struct AdvisorStatus {
    pub available: bool,
    pub reason: Option<String>,
}
#[derive(Debug, Serialize, Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
pub struct AdvisorResult {
    pub summary: String,
    pub drift_detected: bool,
    pub memory_hygiene_needed: bool,
    pub next_suggestion: Option<String>,
    pub draft_prompt: Option<String>,
}
pub trait AdvisorRunner: Send + Sync {
    fn status(&self) -> AdvisorStatus;
    fn status_with_cancel(&self, _cancel: &AtomicBool) -> AdvisorStatus {
        self.status()
    }
    fn advise(
        &self,
        project_root: &Path,
        redacted_brief: &str,
        timeout: Duration,
        cancel: &AtomicBool,
    ) -> Result<AdvisorResult>;
}
#[derive(Default)]
pub struct GeminiCliAdvisor {
    binary: Option<PathBuf>,
}
impl GeminiCliAdvisor {
    pub fn with_binary(binary: PathBuf) -> Self {
        Self {
            binary: Some(binary),
        }
    }
    fn command(&self) -> Result<Command> {
        let exe = self
            .binary
            .clone()
            .or_else(|| env::var_os("T3_GEMINI_REVIEW_BIN").map(PathBuf::from))
            .or_else(|| {
                env::var_os("HOME").map(|home| PathBuf::from(home).join(".t3/bin/t3-gemini-review"))
            })
            .filter(|p| p.is_absolute())
            .ok_or(Error::Unavailable)?;
        let mut cmd = Command::new(exe);
        cmd.stdin(Stdio::null());
        Ok(cmd)
    }
    fn probe(&self, cancel: &AtomicBool) -> Result<bool> {
        // One retry absorbs transient spawn/timeout failures under load; a
        // definitive Ok(false) (policy disabled) is never retried.
        let mut attempt = 0;
        loop {
            match self.probe_once(cancel) {
                Ok(available) => return Ok(available),
                Err(e) => {
                    attempt += 1;
                    if attempt >= 2 || cancel.load(std::sync::atomic::Ordering::Acquire) {
                        return Err(e);
                    }
                }
            }
        }
    }
    fn probe_once(&self, cancel: &AtomicBool) -> Result<bool> {
        let (exit, bytes) = capture(
            self.command()?.arg("status"),
            Duration::from_secs(2),
            cancel,
            65536,
        )?;
        if !exit.success() {
            return Err(Error::Unavailable);
        }
        let v: Value = serde_json::from_slice(&bytes)?;
        Ok(v["available"] == true
            && v["policy"]["enabled"]
                .as_bool()
                .unwrap_or(v["policy"].is_null()))
    }
}
impl AdvisorRunner for GeminiCliAdvisor {
    fn status(&self) -> AdvisorStatus {
        self.status_with_cancel(&AtomicBool::new(false))
    }
    fn status_with_cancel(&self, cancel: &AtomicBool) -> AdvisorStatus {
        let reason = match self.probe(cancel) {
            Ok(true) => None,
            Ok(false) => Some("advisor_disabled_or_unavailable".into()),
            Err(Error::Deadline) => Some("advisor_status_timeout".into()),
            Err(_) => Some("advisor_cli_unavailable".into()),
        };
        AdvisorStatus {
            available: reason.is_none(),
            reason,
        }
    }
    fn advise(
        &self,
        project_root: &Path,
        redacted_brief: &str,
        timeout: Duration,
        cancel: &AtomicBool,
    ) -> Result<AdvisorResult> {
        let (exit, bytes) = capture(
            self.command()?
                .arg("advise")
                .arg("--cwd")
                .arg(project_root)
                .args(["--mode", "plan", "--brief", redacted_brief]),
            capped_advise_timeout(timeout),
            cancel,
            256 * 1024,
        )
        .map_err(|e| {
            if matches!(e, Error::Deadline) {
                e
            } else {
                Error::Unavailable
            }
        })?;
        match exit.code() {
            Some(11) => Err(Error::Blocked),
            Some(3) => Err(Error::AdvisorNeedsInteraction),
            Some(4) => Err(Error::Deadline),
            Some(0) => parse(std::str::from_utf8(&bytes).map_err(|_| Error::Unavailable)?),
            _ => Err(Error::Unavailable),
        }
    }
}
fn unfence(raw: &str) -> &str {
    let trimmed = raw.trim();
    let Some(rest) = trimmed.strip_prefix("```") else {
        return trimmed;
    };
    let rest = rest
        .strip_prefix("json")
        .or_else(|| rest.strip_prefix("JSON"))
        .unwrap_or(rest)
        .trim();
    rest.strip_suffix("```").map_or(rest, str::trim)
}
fn structured(candidate: &str) -> Option<AdvisorResult> {
    let value: Value = serde_json::from_str(unfence(candidate)).ok()?;
    if !value.is_object() {
        return None;
    }
    let parsed: AdvisorResult = serde_json::from_value(value).ok()?;
    (!parsed.summary.trim().is_empty()).then_some(parsed)
}
fn parse(raw: &str) -> Result<AdvisorResult> {
    let raw = raw.trim();
    if raw.is_empty() {
        return Err(Error::Unavailable);
    }
    if let Some(parsed) = structured(raw) {
        return Ok(parsed);
    }
    let Ok(mut value) = serde_json::from_str::<Value>(raw) else {
        return Ok(AdvisorResult {
            summary: raw.into(),
            ..Default::default()
        });
    };
    if value.is_object() {
        for key in ["plan", "text", "output", "markdown"] {
            if let Some(wrapper) = value.get(key).and_then(Value::as_str)
                && let Some(parsed) = structured(wrapper)
            {
                return Ok(parsed);
            }
        }
    }
    let summary = ["summary", "plan", "text", "output", "markdown"]
        .into_iter()
        .find_map(|k| value[k].as_str().filter(|s| !s.trim().is_empty()))
        .or_else(|| value.as_str().filter(|s| !s.trim().is_empty()))
        .ok_or(Error::Unavailable)?
        .to_owned();
    if !value.is_object() {
        return Ok(AdvisorResult {
            summary,
            ..Default::default()
        });
    }
    value["summary"] = Value::String(summary);
    serde_json::from_value(value).map_err(|_| Error::Unavailable)
}
