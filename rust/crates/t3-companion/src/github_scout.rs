//! Sanitized GitHub repository scouting via local `gh` CLI.
//!
//! No internal project names, paths, or custom sensitive words may ever enter
//! the outbound search query. Failures degrade cleanly without aborting analysis.
use crate::{Error, Result, SessionVault};
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;
use std::{
    ffi::OsString,
    io::Read,
    path::PathBuf,
    process::{Command, Stdio},
    sync::atomic::{AtomicBool, Ordering},
    thread,
    time::{Duration, Instant},
};

const GH_TIMEOUT: Duration = Duration::from_secs(8);
const GH_MAX_STDOUT_BYTES: usize = 256 * 1024;
const MAX_QUERY_WORDS: usize = 6;
const MAX_QUERY_LEN: usize = 80;
const DEFAULT_GH_PATH: &str = "/opt/homebrew/bin:/usr/local/bin:/usr/bin:/bin";

const GH_PASSTHROUGH_ENV_KEYS: &[&str] = &[
    "HOME",
    "USER",
    "LOGNAME",
    "GH_CONFIG_DIR",
    "XDG_CONFIG_HOME",
    "GH_TOKEN",
    "GITHUB_TOKEN",
    "TMPDIR",
];

pub const TECH_WHITELIST: &[&str] = &[
    "rust",
    "typescript",
    "javascript",
    "react",
    "electron",
    "sqlite",
    "postgres",
    "postgresql",
    "python",
    "nextjs",
    "next",
    "mcp",
    "desktop",
    "agent",
    "cli",
    "workflow",
    "cache",
    "api",
    "sdk",
    "library",
    "framework",
    "ui",
    "app",
    "web",
    "server",
    "database",
    "auth",
    "sync",
    "markdown",
    "llm",
    "ai",
    "bot",
    "tool",
    "plugin",
    "extension",
    "tauri",
    "vue",
    "svelte",
    "node",
    "go",
    "golang",
    "java",
    "swift",
    "docker",
    "redis",
    "duckdb",
    "tailwind",
    "axum",
    "tokio",
    "fastapi",
    "graphql",
    "grpc",
    "websocket",
    "oauth",
    "rag",
    "vector",
    "embedding",
    "queue",
    "scheduler",
    "proxy",
    "gateway",
    "router",
    "telemetry",
    "observability",
    "playwright",
    "chromium",
    "cdp",
    "editor",
    "dashboard",
    "sidebar",
    "hud",
    "tui",
    "daemon",
    "ipc",
    "sandbox",
    "redaction",
    "security",
    "ecommerce",
    "chatbot",
    "support",
    "search",
    "diff",
    "git",
    "testing",
    "benchmark",
    "compiler",
    "parser",
    "ocr",
    "architecture",
    "memory",
];

const ZH_TECH_MAPPINGS: &[(&str, &str)] = &[
    ("客服", "chatbot"),
    ("桌面", "desktop"),
    ("缓存", "cache"),
    ("队列", "queue"),
    ("搜索", "search"),
    ("检索", "search"),
    ("向量", "vector"),
    ("架构", "architecture"),
    ("代理", "proxy"),
    ("同步", "sync"),
    ("插件", "plugin"),
    ("数据库", "database"),
    ("看板", "dashboard"),
    ("工作流", "workflow"),
    ("脱敏", "redaction"),
    ("记忆", "memory"),
    ("测试", "testing"),
];

fn string_or_null<'de, D>(deserializer: D) -> std::result::Result<String, D::Error>
where
    D: Deserializer<'de>,
{
    let v = Option::<Value>::deserialize(deserializer)?;
    Ok(match v {
        Some(Value::String(s)) => s,
        _ => String::new(),
    })
}

fn string_or_object_name<'de, D>(deserializer: D) -> std::result::Result<String, D::Error>
where
    D: Deserializer<'de>,
{
    let v = Option::<Value>::deserialize(deserializer)?;
    Ok(match v {
        Some(Value::String(s)) => s,
        Some(Value::Object(obj)) => obj
            .get("spdxId")
            .or_else(|| obj.get("name"))
            .or_else(|| obj.get("key"))
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned(),
        _ => String::new(),
    })
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ScoutRepo {
    #[serde(deserialize_with = "string_or_null")]
    pub full_name: String,
    #[serde(deserialize_with = "string_or_null")]
    pub description: String,
    pub stargazers_count: u64,
    #[serde(deserialize_with = "string_or_null")]
    pub updated_at: String,
    #[serde(deserialize_with = "string_or_null")]
    pub url: String,
    #[serde(deserialize_with = "string_or_object_name")]
    pub language: String,
    #[serde(deserialize_with = "string_or_object_name")]
    pub license: String,
}

pub trait ScoutFetcher: Send + Sync {
    fn search_repos(&self, query: &str, cancel: &AtomicBool) -> Result<Vec<ScoutRepo>>;
}

#[derive(Default)]
pub struct GhCliScoutFetcher;

fn merged_gh_path(host_path: Option<OsString>, host_home: Option<OsString>) -> OsString {
    let home_buf = host_home.map(PathBuf::from).filter(|p| p.is_absolute());
    let discovered = crate::runner::augmented_path_with(None, home_buf.as_deref());
    match host_path {
        Some(p) if !p.is_empty() => {
            let mut paths: Vec<PathBuf> = std::env::split_paths(&p).collect();
            for extra in std::env::split_paths(&discovered) {
                if !paths.iter().any(|existing| existing == &extra) {
                    paths.push(extra);
                }
            }
            for fallback in ["/opt/homebrew/bin", "/usr/local/bin", "/usr/bin", "/bin"] {
                let pb = PathBuf::from(fallback);
                if !paths.iter().any(|existing| existing == &pb) {
                    paths.push(pb);
                }
            }
            std::env::join_paths(paths).unwrap_or(p)
        }
        _ if !discovered.is_empty() => discovered,
        _ => OsString::from(DEFAULT_GH_PATH),
    }
}

/// Constructs the minimal controlled environment for `gh` CLI invocations using
/// `lookup`, passing through only local auth/runtime keys and fixed non-interactive flags.
pub fn gh_command_env_from<F>(lookup: F) -> Vec<(String, OsString)>
where
    F: Fn(&str) -> Option<OsString>,
{
    let mut env = Vec::with_capacity(GH_PASSTHROUGH_ENV_KEYS.len() + 4);
    env.push((
        "PATH".to_owned(),
        merged_gh_path(lookup("PATH"), lookup("HOME")),
    ));
    for &key in GH_PASSTHROUGH_ENV_KEYS {
        if let Some(val) = lookup(key)
            && !val.is_empty()
        {
            env.push((key.to_owned(), val));
        }
    }
    env.push(("LC_ALL".to_owned(), OsString::from("C")));
    env.push(("GH_PROMPT_DISABLED".to_owned(), OsString::from("1")));
    env.push(("NO_COLOR".to_owned(), OsString::from("1")));
    env
}

/// Constructs the minimal controlled environment for `gh` CLI invocations from the host process,
/// reusing [`crate::runner::augmented_path`] for `PATH`.
pub fn gh_command_env() -> Vec<(String, OsString)> {
    let mut env = gh_command_env_from(|k| std::env::var_os(k));
    if let Some((_, val)) = env.iter_mut().find(|(k, _)| k == "PATH") {
        *val = crate::runner::augmented_path();
    }
    env
}

pub fn build_gh_command(query: &str) -> Command {
    let prog = crate::runner::resolve_cli_binary("gh").unwrap_or_else(|| PathBuf::from("gh"));
    let mut cmd = Command::new(prog);
    cmd.env_clear();
    for (k, v) in gh_command_env() {
        cmd.env(k, v);
    }
    cmd.args([
        "search",
        "repos",
        query,
        "--sort",
        "stars",
        "--limit",
        "5",
        "--json",
        "fullName,description,stargazersCount,updatedAt,url,language,license",
    ])
    .stdin(Stdio::null())
    .stdout(Stdio::piped())
    .stderr(Stdio::piped());
    cmd
}

fn drain(mut pipe: impl Read, limit: usize) -> std::io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    pipe.by_ref().take(limit as u64).read_to_end(&mut bytes)?;
    std::io::copy(&mut pipe, &mut std::io::sink())?;
    Ok(bytes)
}

fn run_scout_command(mut cmd: Command, timeout: Duration, cancel: &AtomicBool) -> Result<Vec<u8>> {
    if cancel.load(Ordering::Acquire) {
        return Err(Error::Unavailable);
    }
    let start = Instant::now();
    let mut child = cmd.spawn().map_err(|_| Error::Unavailable)?;

    let result = (|| -> Option<Vec<u8>> {
        let stdout = child.stdout.take()?;
        let stderr = child.stderr.take()?;
        let out = thread::Builder::new()
            .spawn(move || drain(stdout, GH_MAX_STDOUT_BYTES))
            .ok()?;
        let err = thread::Builder::new()
            .spawn(move || drain(stderr, 4096))
            .ok()?;
        while start.elapsed() < timeout {
            if cancel.load(Ordering::Acquire) {
                return None;
            }
            if out.is_finished()
                && err.is_finished()
                && let Some(status) = child.try_wait().ok()?
            {
                err.join().ok()?.ok()?;
                return status.success().then(|| out.join().ok()?.ok()).flatten();
            }
            thread::sleep(Duration::from_millis(4));
        }
        None
    })();

    if result.is_none() {
        let _ = child.kill();
        let _ = child.wait();
    }
    result.ok_or(Error::Unavailable)
}

fn run_gh_search(query: &str, cancel: &AtomicBool) -> Result<Vec<u8>> {
    run_scout_command(build_gh_command(query), GH_TIMEOUT, cancel)
}

impl ScoutFetcher for GhCliScoutFetcher {
    fn search_repos(&self, query: &str, cancel: &AtomicBool) -> Result<Vec<ScoutRepo>> {
        let bytes = run_gh_search(query, cancel)?;
        serde_json::from_slice::<Vec<ScoutRepo>>(&bytes).map_err(|_| Error::Unavailable)
    }
}

fn strip_mask_spans(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while !rest.is_empty() {
        if let Some(after_open) = rest.strip_prefix("{{") {
            if let Some(end) = after_open.find("}}") {
                out.push(' ');
                rest = &after_open[end + 2..];
                continue;
            }
            out.push(' ');
            rest = after_open;
            continue;
        }
        if let Some(after_open) = rest.strip_prefix('[') {
            if let Some(end) = after_open.find(']') {
                out.push(' ');
                rest = &after_open[end + 1..];
                continue;
            }
            out.push(' ');
            rest = after_open;
            continue;
        }
        let mut chars = rest.chars();
        if let Some(ch) = chars.next() {
            out.push(ch);
            rest = chars.as_str();
        } else {
            break;
        }
    }
    out
}

fn looks_like_abs_path(token: &str) -> bool {
    let trimmed =
        token.trim_matches(|c: char| matches!(c, '"' | '\'' | '`' | '(' | ')' | ',' | ';'));
    let bytes = trimmed.as_bytes();
    trimmed.starts_with('/')
        || trimmed.starts_with('\\')
        || trimmed.starts_with("~/")
        || trimmed.starts_with("file://")
        || (bytes.len() >= 3
            && bytes[0].is_ascii_alphabetic()
            && bytes[1] == b':'
            && matches!(bytes[2], b'/' | b'\\'))
}

fn looks_like_unsafe_user_word(word: &str) -> bool {
    if looks_like_abs_path(word) || word.contains(['/', '\\', '@', ':']) {
        return true;
    }
    let trimmed = word.trim_matches(|c: char| {
        matches!(
            c,
            '.' | ',' | ';' | '!' | '?' | '(' | ')' | '[' | ']' | '"' | '\'' | '`'
        )
    });
    trimmed.contains('.')
}

fn try_push_term(selected: &mut Vec<String>, total_len: &mut usize, term: &str) {
    if term.is_empty() || selected.len() >= MAX_QUERY_WORDS || selected.iter().any(|w| w == term) {
        return;
    }
    let added = if selected.is_empty() {
        term.len()
    } else {
        1 + term.len()
    };
    if *total_len + added <= MAX_QUERY_LEN {
        selected.push(term.to_owned());
        *total_len += added;
    }
}

pub fn build_safe_github_query(
    stack_hints: &[String],
    user_hint: &str,
    vault: &mut SessionVault,
) -> String {
    let mut selected = Vec::new();
    let mut total_len = 0usize;

    for hint in stack_hints {
        if selected.len() >= MAX_QUERY_WORDS {
            break;
        }
        let non_path_words: Vec<&str> = hint
            .split_whitespace()
            .filter(|w| !looks_like_abs_path(w))
            .collect();
        if non_path_words.is_empty() {
            continue;
        }
        let joined = non_path_words.join(" ");
        let Ok(cleaned) = vault.clean(&joined) else {
            continue;
        };
        let stripped = strip_mask_spans(&cleaned).to_ascii_lowercase();
        for tok in stripped.split(|c: char| !(c.is_ascii_alphanumeric() || c == '_')) {
            if TECH_WHITELIST.contains(&tok) {
                try_push_term(&mut selected, &mut total_len, tok);
                if selected.len() >= MAX_QUERY_WORDS {
                    break;
                }
            }
        }
    }

    let trimmed_user = user_hint.trim_start();
    let user_body = trimmed_user
        .strip_prefix("/scout")
        .filter(|rest| rest.is_empty() || rest.starts_with(char::is_whitespace))
        .unwrap_or(trimmed_user);
    let safe_user_words: Vec<&str> = user_body
        .split_whitespace()
        .filter(|w| !looks_like_unsafe_user_word(w))
        .collect();
    if !safe_user_words.is_empty() && selected.len() < MAX_QUERY_WORDS {
        let joined = safe_user_words.join(" ");
        let Ok(cleaned) = vault.clean(&joined) else {
            return String::new();
        };
        let stripped = strip_mask_spans(&cleaned);
        let lower = stripped.to_ascii_lowercase();
        for tok in lower.split(|c: char| !(c.is_ascii_alphanumeric() || c == '_')) {
            if TECH_WHITELIST.contains(&tok) {
                try_push_term(&mut selected, &mut total_len, tok);
                if selected.len() >= MAX_QUERY_WORDS {
                    break;
                }
            }
        }
        if selected.len() < MAX_QUERY_WORDS {
            for &(zh, en) in ZH_TECH_MAPPINGS {
                if stripped.contains(zh) && TECH_WHITELIST.contains(&en) {
                    try_push_term(&mut selected, &mut total_len, en);
                    if selected.len() >= MAX_QUERY_WORDS {
                        break;
                    }
                }
            }
        }
    }

    selected.join(" ")
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GithubScoutResult {
    pub query: String,
    pub repos: Vec<ScoutRepo>,
    pub degraded: bool,
    pub reason: Option<String>,
}

pub fn scout_github(
    fetcher: &dyn ScoutFetcher,
    stack_hints: &[String],
    user_hint: &str,
    vault: &mut SessionVault,
    cancel: &AtomicBool,
) -> GithubScoutResult {
    if cancel.load(Ordering::Acquire) {
        return GithubScoutResult {
            query: String::new(),
            repos: Vec::new(),
            degraded: true,
            reason: Some("cancelled".to_owned()),
        };
    }
    let query = build_safe_github_query(stack_hints, user_hint, vault);
    if query.is_empty() {
        return GithubScoutResult {
            query,
            repos: Vec::new(),
            degraded: true,
            reason: Some("no safe public tech terms".to_owned()),
        };
    }
    if cancel.load(Ordering::Acquire) {
        return GithubScoutResult {
            query,
            repos: Vec::new(),
            degraded: true,
            reason: Some("cancelled".to_owned()),
        };
    }
    match fetcher.search_repos(&query, cancel) {
        Ok(repos) => {
            if cancel.load(Ordering::Acquire) {
                return GithubScoutResult {
                    query,
                    repos: Vec::new(),
                    degraded: true,
                    reason: Some("cancelled".to_owned()),
                };
            }
            let capped = repos
                .into_iter()
                .take(5)
                .map(|mut r| {
                    r.description = r.description.chars().take(200).collect();
                    r
                })
                .collect();
            GithubScoutResult {
                query,
                repos: capped,
                degraded: false,
                reason: None,
            }
        }
        Err(_) => GithubScoutResult {
            query,
            repos: Vec::new(),
            degraded: true,
            reason: Some(if cancel.load(Ordering::Acquire) {
                "cancelled".to_owned()
            } else {
                "gh search unavailable".to_owned()
            }),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    #[test]
    fn run_scout_command_cancels_inflight_child_immediately() {
        let cancel = Arc::new(AtomicBool::new(false));
        let trigger = Arc::clone(&cancel);
        let handle = thread::spawn(move || {
            thread::sleep(Duration::from_millis(30));
            trigger.store(true, Ordering::Release);
        });

        let mut cmd = Command::new("/bin/sleep");
        cmd.arg("5")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let start = Instant::now();
        let res = run_scout_command(cmd, Duration::from_secs(8), &cancel);
        let elapsed = start.elapsed();
        let _ = handle.join();

        assert!(res.is_err(), "cancelled child must return Err");
        assert!(
            elapsed < Duration::from_secs(1),
            "cancelled child blocked for {elapsed:?} instead of aborting promptly"
        );
    }
}
