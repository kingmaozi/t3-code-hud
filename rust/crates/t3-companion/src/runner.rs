//! CLI adapters. Prompts never appear in argv or diagnostics.
use crate::{
    Error, Result,
    config::{Backend, Settings},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::HashSet,
    ffi::{OsStr, OsString},
    fs,
    io::{Read, Write},
    os::unix::{
        fs::{DirBuilderExt, OpenOptionsExt, symlink},
        process::CommandExt,
    },
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::atomic::{AtomicBool, AtomicU64, Ordering},
    thread,
    time::{Duration, Instant},
};

#[derive(Default, Serialize, Debug)]
#[serde(rename_all = "camelCase")]
pub struct Usage {
    pub input_tokens: u64,
    pub cached_tokens: u64,
    pub output_tokens: u64,
}
impl Usage {
    /// Returns prompt KV-cache hit rate (`cached_tokens / input_tokens`) when `input_tokens > 0`.
    #[must_use]
    pub fn cache_hit_rate(&self) -> Option<f64> {
        crate::prompt_cache::cache_hit_ratio(self)
    }

    fn from_json(u: &Value) -> Self {
        let count = |key: &str| u[key].as_u64().unwrap_or_default();
        Self {
            input_tokens: count("input_tokens"),
            cached_tokens: count("cached_tokens")
                .max(count("cache_read_tokens"))
                .max(count("cached_input_tokens"))
                .max(count("cache_read_input_tokens")),
            output_tokens: count("output_tokens"),
        }
    }
}
pub struct Output {
    pub text: String,
    pub usage: Usage,
}
impl Settings {
    /// Returns an ephemeral fast-track copy of settings for `companion:tab:predict`.
    /// Preserves `block_api_key_fallback`, `enforce_contributor_off`, `model_id`, and `backend`.
    #[must_use]
    pub fn fast_tab_override(&self) -> Self {
        let mut next = self.clone();
        next.effort = match self.backend {
            Backend::MuseCode => "minimal".into(),
            Backend::ClaudeCode | Backend::Codex => "low".into(),
        };
        next.timeout_secs = self.timeout_secs.min(38);
        next
    }

    /// Returns an ephemeral copy of settings tuned for Wiki compilation.
    /// Preserves `backend`, `model_id`, `block_api_key_fallback`, `enforce_contributor_off`,
    /// and redaction policy, setting `effort = "low"` and capping `timeout_secs` at `55`.
    #[must_use]
    pub fn wiki_compile_override(&self) -> Self {
        let mut next = self.clone();
        next.effort = "low".into();
        next.timeout_secs = self.timeout_secs.min(55);
        next
    }
}

/// Validates or initializes an empty `0500` workspace directory owned by `uid`
/// without traversing symbolic links.
pub(crate) fn fixed_empty_workspace_at(target: &Path, uid: libc::uid_t) -> Result<PathBuf> {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    static WS_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _serial = WS_LOCK.lock().map_err(|_| Error::Unavailable)?;
    let guard = t3_core::SafePathGuard::open_or_create_dir_no_follow(target)?;
    let anchor = guard.anchor();
    let meta = fs::symlink_metadata(anchor)?;
    if !meta.is_dir() || meta.uid() != uid || (meta.dev(), meta.ino()) != (guard.dev(), guard.ino())
    {
        return Err(Error::Unavailable);
    }
    if fs::read_dir(anchor)?.next().is_some() {
        return Err(Error::Unavailable);
    }
    if (meta.mode() & 0o777) != 0o500 {
        fs::set_permissions(anchor, fs::Permissions::from_mode(0o500))?;
        let recheck = fs::symlink_metadata(anchor)?;
        if !recheck.is_dir()
            || recheck.uid() != uid
            || (recheck.dev(), recheck.ino()) != (guard.dev(), guard.ino())
        {
            return Err(Error::Unavailable);
        }
    }
    Ok(anchor.to_path_buf())
}

/// Returns the shared read-only (`0500`) empty workspace directory for locking
/// Muse's system prefix cache across invocations.
pub fn fixed_empty_workspace() -> Result<PathBuf> {
    let uid = crate::server::current_euid();
    let target = std::env::temp_dir().join(format!("t3-companion-empty-ws-{uid}"));
    fixed_empty_workspace_at(&target, uid)
}

fn workspace_for_muse(fallback: &Path) -> PathBuf {
    fixed_empty_workspace().unwrap_or_else(|_| fallback.to_path_buf())
}
pub trait CompanionRunner: Send + Sync {
    fn run(&self, settings: &Settings, prompt: &str, cancel: &AtomicBool) -> Result<Output>;
    fn run_with_schema(
        &self,
        settings: &Settings,
        prompt: &str,
        _schema: &Value,
        cancel: &AtomicBool,
    ) -> Result<Output> {
        self.run(settings, prompt, cancel)
    }
}
/// A single wall-clock budget for every backend, including follow-up reads.
pub(crate) fn run_before(
    runner: &dyn CompanionRunner,
    cfg: &Settings,
    prompt: &str,
    cancel: &AtomicBool,
    deadline: Instant,
) -> Result<Output> {
    if cancel.load(Ordering::Acquire) {
        return Err(Error::Unavailable);
    }
    let mut cfg = cfg.clone();
    cfg.timeout_secs = cfg
        .timeout_secs
        .min(deadline.saturating_duration_since(Instant::now()).as_secs());
    if cfg.timeout_secs == 0 {
        return Err(Error::Deadline);
    }
    let out = runner.run(&cfg, prompt, cancel)?;
    if cancel.load(Ordering::Acquire) {
        return Err(Error::Unavailable);
    }
    if Instant::now() >= deadline {
        return Err(Error::Deadline);
    }
    Ok(out)
}
pub struct MuseRunner;
pub struct ClaudeRunner;
pub struct CodexRunner;
pub struct CliRunner;
impl CompanionRunner for CliRunner {
    fn run(&self, s: &Settings, p: &str, c: &AtomicBool) -> Result<Output> {
        match s.backend {
            Backend::MuseCode => MuseRunner.run(s, p, c),
            Backend::ClaudeCode => ClaudeRunner.run(s, p, c),
            Backend::Codex => CodexRunner.run(s, p, c),
        }
    }
    fn run_with_schema(
        &self,
        s: &Settings,
        p: &str,
        schema: &Value,
        c: &AtomicBool,
    ) -> Result<Output> {
        match s.backend {
            Backend::MuseCode => MuseRunner.run_with_schema(s, p, schema, c),
            Backend::ClaudeCode => ClaudeRunner.run_with_schema(s, p, schema, c),
            Backend::Codex => CodexRunner.run_with_schema(s, p, schema, c),
        }
    }
}
fn home() -> Result<PathBuf> {
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .ok_or(Error::Unavailable)
}

const MAX_VERSIONED_NODE_BIN_DIRS: usize = 32;

fn parse_version_sort_key(name: &OsStr) -> (Vec<u64>, String) {
    let lossy = name.to_string_lossy();
    let trimmed = lossy.strip_prefix('v').unwrap_or(&lossy);
    let nums: Vec<u64> = trimmed
        .split(|c: char| !c.is_ascii_digit())
        .filter(|part| !part.is_empty())
        .filter_map(|part| part.parse::<u64>().ok())
        .collect();
    (nums, lossy.into_owned())
}

fn collect_versioned_bin_dirs(
    versions_parent: &Path,
    bin_rel: &str,
    remaining_budget: usize,
) -> Vec<PathBuf> {
    if remaining_budget == 0 {
        return Vec::new();
    }
    let Ok(entries) = fs::read_dir(versions_parent) else {
        return Vec::new();
    };
    let mut subdirs: Vec<(OsString, PathBuf)> = entries
        .flatten()
        .take(64)
        .filter_map(|entry| {
            let path = entry.path();
            let bin_dir = path.join(bin_rel);
            bin_dir.is_dir().then(|| (entry.file_name(), bin_dir))
        })
        .collect();
    subdirs.sort_by_key(|(a, _)| std::cmp::Reverse(parse_version_sort_key(a)));
    subdirs
        .into_iter()
        .take(remaining_budget)
        .map(|(_, dir)| dir)
        .collect()
}

/// Merges `env_path` (preserving caller order first) with standard macOS/Unix CLI installation
/// directories (including bounded `nvm`/`fnm` Node shim scans), keeping only existing directories
/// without duplicates. Performs zero subprocess spawns.
#[must_use]
pub fn augmented_path_with(env_path: Option<&OsStr>, home_dir: Option<&Path>) -> OsString {
    let mut ordered = Vec::new();
    let mut seen = HashSet::new();
    let mut push_if_existing_dir = |candidate: PathBuf| {
        if !candidate.as_os_str().is_empty() && candidate.is_dir() && seen.insert(candidate.clone())
        {
            ordered.push(candidate);
        }
    };

    if let Some(raw_path) = env_path {
        for dir in std::env::split_paths(raw_path) {
            push_if_existing_dir(dir);
        }
    }

    if let Some(h) = home_dir {
        push_if_existing_dir(h.join(".local/bin"));
        push_if_existing_dir(h.join(".t3/bin"));
    }
    push_if_existing_dir(PathBuf::from("/opt/homebrew/bin"));
    push_if_existing_dir(PathBuf::from("/usr/local/bin"));

    if let Some(h) = home_dir {
        for rel in [
            ".volta/bin",
            ".asdf/shims",
            ".local/share/mise/shims",
            "Library/pnpm",
            ".npm-global/bin",
            ".bun/bin",
            ".cargo/bin",
        ] {
            push_if_existing_dir(h.join(rel));
        }

        let mut version_budget = MAX_VERSIONED_NODE_BIN_DIRS;
        let nvm_dirs =
            collect_versioned_bin_dirs(&h.join(".nvm/versions/node"), "bin", version_budget);
        version_budget = version_budget.saturating_sub(nvm_dirs.len());
        for dir in nvm_dirs {
            push_if_existing_dir(dir);
        }
        let fnm_dirs = collect_versioned_bin_dirs(
            &h.join(".fnm/node-versions"),
            "installation/bin",
            version_budget,
        );
        for dir in fnm_dirs {
            push_if_existing_dir(dir);
        }
    }

    for sys in ["/usr/bin", "/bin", "/usr/sbin", "/sbin"] {
        push_if_existing_dir(PathBuf::from(sys));
    }

    std::env::join_paths(ordered).unwrap_or_default()
}

/// Builds the augmented `PATH` for GUI-launched `companiond` and `github_scout` child processes.
#[must_use]
pub fn augmented_path() -> OsString {
    let env_path = std::env::var_os("PATH");
    let home_dir = home().ok();
    augmented_path_with(env_path.as_deref(), home_dir.as_deref())
}

fn is_executable_regular_file(path: &Path) -> bool {
    let Ok(meta) = fs::metadata(path) else {
        return false;
    };
    if !meta.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        (meta.permissions().mode() & 0o111) != 0
    }
    #[cfg(not(unix))]
    {
        true
    }
}

/// Resolves `name` against `search_path` using pure `stat` (zero subprocesses).
#[must_use]
pub fn resolve_cli_binary_in(name: &str, search_path: &OsStr) -> Option<PathBuf> {
    if name.is_empty() || name.contains('\0') {
        return None;
    }
    if name.chars().any(std::path::is_separator) {
        let candidate = PathBuf::from(name);
        return is_executable_regular_file(&candidate).then_some(candidate);
    }
    for dir in std::env::split_paths(search_path) {
        if dir.as_os_str().is_empty() {
            continue;
        }
        let candidate = dir.join(name);
        if is_executable_regular_file(&candidate) {
            return Some(candidate);
        }
    }
    None
}

/// Resolves `name` against [`augmented_path`] using pure `stat` (zero subprocesses).
#[must_use]
pub fn resolve_cli_binary(name: &str) -> Option<PathBuf> {
    let path = augmented_path();
    resolve_cli_binary_in(name, &path)
}

/// Detects installed companion backends in fixed `[MuseCode, ClaudeCode, Codex]` order
/// against `search_path` (pure `stat`).
#[must_use]
pub fn detect_available_backends_in(search_path: &OsStr) -> Vec<Backend> {
    [Backend::MuseCode, Backend::ClaudeCode, Backend::Codex]
        .into_iter()
        .filter(|b| resolve_cli_binary_in(b.cli_binary_name(), search_path).is_some())
        .collect()
}

/// Detects installed companion backends in fixed `[MuseCode, ClaudeCode, Codex]` order.
#[must_use]
pub fn detect_available_backends() -> Vec<Backend> {
    let path = augmented_path();
    detect_available_backends_in(&path)
}

/// Formats a sanitized `CliNotFound` detail string carrying only bare binary name and
/// available backend kebab-case identifiers (never `HOME`, paths, or tokens).
#[must_use]
pub fn format_cli_not_found_detail(binary_name: &str, available: &[Backend]) -> String {
    let avail = if available.is_empty() {
        "none".to_owned()
    } else {
        available
            .iter()
            .map(|b| b.as_str())
            .collect::<Vec<_>>()
            .join(",")
    };
    format!("{binary_name}; available: {avail}")
}

fn normalize_backend_not_found(err: Error, backend: Backend) -> Error {
    match err {
        Error::CliNotFound(_) => Error::CliNotFound(format_cli_not_found_detail(
            backend.cli_binary_name(),
            &detect_available_backends(),
        )),
        other => other,
    }
}

#[derive(Deserialize, Default)]
struct ClaudeSettings {
    #[serde(default)]
    env: RouteEnv,
}
#[derive(Deserialize, Default)]
struct RouteEnv {
    #[serde(rename = "ANTHROPIC_BASE_URL")]
    base: Option<String>,
}
// Unknown values are skipped by serde (IgnoredAny), never deserialized into a map.
fn proxy_origin(home: &Path) -> Result<Option<String>> {
    let file = match fs::File::open(home.join(".claude/settings.json")) {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.into()),
    };
    let settings: ClaudeSettings = serde_json::from_reader(file.take(1 << 20))?;
    let Some(base) = settings.env.base.filter(|v| !v.is_empty()) else {
        return Ok(None);
    };
    let (scheme, tail) = base.split_once("://").ok_or(Error::Invalid)?;
    let authority = tail.split(['/', '?', '#']).next().ok_or(Error::Invalid)?;
    if !matches!(scheme, "http" | "https")
        || authority.is_empty()
        || !authority
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b".-:[]".contains(&b))
    {
        return Err(Error::Invalid);
    }
    Ok(Some(format!("{scheme}://{authority}")))
}

fn custom_proxy_degraded_route(s: &Settings) -> Value {
    json!({
        "routeKind": "custom_proxy",
        "baseUrl": Value::Null,
        "billingNote": "检测到自定义代理配置（格式非标准，已脱敏隐藏地址），请核对代理账单。",
        "blockApiKeyFallback": s.block_api_key_fallback
    })
}

pub fn route_with_home(s: &Settings, home_dir: Option<&Path>) -> Result<Value> {
    Ok(match s.backend {
        Backend::MuseCode => {
            json!({"routeKind":"direct_meta_subscription","billingNote":"Meta 订阅配额（Contributor 已关闭，无按量扣费）"})
        }
        Backend::ClaudeCode => match home_dir.ok_or(Error::Unavailable).and_then(proxy_origin) {
            Ok(proxy) => json!({
                "routeKind": if proxy.is_some() { "local_proxy" } else { "anthropic_direct" },
                "baseUrl": proxy,
                "billingNote": if proxy.is_some() {
                    "由代理路由并计费，可能按量扣费，请核对代理账单。"
                } else {
                    "Anthropic 直连，实际计费取决于登录和订阅状态，可能按量扣费。"
                },
                "blockApiKeyFallback": s.block_api_key_fallback
            }),
            Err(_) => custom_proxy_degraded_route(s),
        },
        Backend::Codex => json!({
            "routeKind": "codex_cli",
            "billingNote": "走本机 Codex CLI（已忽略用户 config/rules，遵循 Codex 登录态计费）",
            "blockApiKeyFallback": s.block_api_key_fallback
        }),
    })
}

pub fn route(s: &Settings) -> Result<Value> {
    let h = home().ok();
    route_with_home(s, h.as_deref())
}
struct Sandbox(PathBuf);
impl Sandbox {
    fn create() -> Result<Self> {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let root = std::env::temp_dir().join(format!(
            "companion-{}-{}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        fs::DirBuilder::new().mode(0o700).create(&root)?;
        let dir = Self(root);
        fs::create_dir(dir.0.join("work"))?;
        Ok(dir)
    }
}
impl Drop for Sandbox {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}
impl MuseRunner {
    pub fn command(
        s: &Settings,
        xdg: &Path,
        schema: &Path,
        prompt_file: &Path,
        workspace: &Path,
    ) -> Command {
        let prog = resolve_cli_binary("muse").unwrap_or_else(|| PathBuf::from("muse"));
        let mut cmd = Command::new(prog);
        cmd.env("PATH", augmented_path())
            .env("XDG_CONFIG_HOME", xdg)
            .args([
                "exec",
                "--json",
                "--model",
                &s.model_id,
                "--reasoning-effort",
                &s.effort,
                "--contributor-mode",
                "off",
                "--preset",
                "empty",
                "--disable-shell",
                "--disable-write",
                "--disable-web-tools",
                "--disable-reminders",
                "--disable-request-user-input",
                "--no-foreign-personal-context",
                "--output-schema",
            ])
            .arg(schema)
            .arg("--prompt-file")
            .arg(prompt_file)
            .arg("--workspace")
            .arg(workspace);
        if s.block_api_key_fallback {
            cmd.env_remove("MUSE_API_KEY");
        }
        cmd
    }

    pub fn exec_command(
        s: &Settings,
        xdg: &Path,
        schema: &Path,
        prompt_file: &Path,
        workspace: &Path,
    ) -> Command {
        let mut cmd = Self::command(s, xdg, schema, prompt_file, workspace);
        cmd.arg("--no-session-log");
        cmd
    }
}
impl ClaudeRunner {
    pub fn command(s: &Settings) -> Command {
        let prog = resolve_cli_binary("claude").unwrap_or_else(|| PathBuf::from("claude"));
        let mut cmd = Command::new(prog);
        cmd.env("PATH", augmented_path()).args([
            "-p",
            "--bare",
            "--model",
            &s.model_id,
            "--effort",
            &s.effort,
            "--output-format",
            "json",
            "--no-session-persistence",
            "--disable-slash-commands",
            "--allowedTools",
            "",
        ]);
        if s.block_api_key_fallback {
            cmd.env_remove("ANTHROPIC_API_KEY");
        }
        cmd
    }
}
impl CodexRunner {
    fn build_command(program: &Path, s: &Settings, schema: &Path, workspace: &Path) -> Command {
        let mut cmd = Command::new(program);
        cmd.env("PATH", augmented_path())
            .args([
                "exec",
                "--json",
                "--model",
                &s.model_id,
                "-c",
                &format!("model_reasoning_effort={}", s.effort),
                "-c",
                r#"web_search="disabled""#,
                "--sandbox",
                "read-only",
                "--ephemeral",
                "--skip-git-repo-check",
                "--ignore-user-config",
                "--ignore-rules",
                "--disable",
                "shell_tool",
                "--disable",
                "apps",
                "--disable",
                "browser_use",
                "--color",
                "never",
                "--output-schema",
            ])
            .arg(schema)
            .arg("-C")
            .arg(workspace)
            .arg("-");
        if s.block_api_key_fallback {
            cmd.env_remove("OPENAI_API_KEY").env_remove("CODEX_API_KEY");
        }
        cmd
    }

    pub fn command(s: &Settings, schema: &Path, workspace: &Path) -> Command {
        Self::build_command(Path::new("codex"), s, schema, workspace)
    }

    pub fn resolved_command(s: &Settings, schema: &Path, workspace: &Path) -> Command {
        let prog = resolve_cli_binary("codex").unwrap_or_else(|| PathBuf::from("codex"));
        Self::build_command(&prog, s, schema, workspace)
    }
}
fn run_child(
    mut cmd: Command,
    dir: &Sandbox,
    s: &Settings,
    prompt: &str,
    cancel: &AtomicBool,
) -> Result<String> {
    if cancel.load(Ordering::Acquire) {
        return Err(Error::Unavailable);
    }
    let path = dir.0.join("input");
    let mut input = fs::File::create_new(&path)?;
    input.write_all(prompt.as_bytes())?;
    drop(input);
    let input = fs::File::open(&path)?;
    fs::remove_file(path)?;
    cmd.current_dir(dir.0.join("work")).stdin(input);
    let (status, bytes) = capture(
        &mut cmd,
        Duration::from_secs(s.timeout_secs.min(90)),
        cancel,
        2_097_152,
    )?;
    if !status.success() {
        return Err(Error::Unavailable);
    }
    String::from_utf8(bytes).map_err(|_| Error::Invalid)
}
fn run_child_null_stdin(
    mut cmd: Command,
    dir: &Sandbox,
    s: &Settings,
    cancel: &AtomicBool,
) -> Result<String> {
    if cancel.load(Ordering::Acquire) {
        return Err(Error::Unavailable);
    }
    cmd.current_dir(dir.0.join("work")).stdin(Stdio::null());
    let (status, bytes) = capture(
        &mut cmd,
        Duration::from_secs(s.timeout_secs.min(90)),
        cancel,
        2_097_152,
    )?;
    if !status.success() {
        return Err(Error::Unavailable);
    }
    String::from_utf8(bytes).map_err(|_| Error::Invalid)
}

// Drain both pipes concurrently. Retain only bounded stdout, never log stderr.
pub(crate) fn capture(
    cmd: &mut Command,
    timeout: Duration,
    cancel: &AtomicBool,
    limit: usize,
) -> Result<(std::process::ExitStatus, Vec<u8>)> {
    if cancel.load(Ordering::Acquire) {
        return Err(Error::Unavailable);
    }
    let end = Instant::now() + timeout;
    let prog_leaf = Path::new(cmd.get_program())
        .file_name()
        .and_then(|n| n.to_str())
        .filter(|s| !s.is_empty() && !s.contains('/'))
        .unwrap_or("cli")
        .to_owned();
    cmd.process_group(0);
    // Serialize pipe creation + FIOCLEX + posix_spawn across threads on macOS
    // (which lacks atomic pipe2(O_CLOEXEC)) so concurrent long-lived children
    // never inherit another thread's freshly opened pipe write descriptor.
    static SPAWN_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let mut spawn_attempt = 0u8;
    let mut child = loop {
        let spawn_res = {
            let _guard = SPAWN_LOCK.lock().unwrap_or_else(|e| e.into_inner());
            cmd.stdout(Stdio::piped()).stderr(Stdio::piped()).spawn()
        };
        match spawn_res {
            Ok(c) => break c,
            Err(e)
                if e.kind() == std::io::ErrorKind::ExecutableFileBusy
                    && spawn_attempt < 5
                    && !cancel.load(Ordering::Acquire) =>
            {
                spawn_attempt += 1;
                thread::sleep(Duration::from_millis(5));
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                return Err(Error::CliNotFound(format_cli_not_found_detail(
                    &prog_leaf,
                    &detect_available_backends(),
                )));
            }
            Err(e) => return Err(Error::Io(e)),
        }
    };
    let mut stdout = child.stdout.take().ok_or(Error::Unavailable)?;
    let mut stderr = child.stderr.take().ok_or(Error::Unavailable)?;
    let drain = thread::spawn(move || std::io::copy(&mut stderr, &mut std::io::sink()));
    let reader = thread::spawn(move || {
        let mut bytes = vec![];
        stdout
            .by_ref()
            .take(limit as u64 + 1)
            .read_to_end(&mut bytes)?;
        std::io::copy(&mut stdout, &mut std::io::sink())?;
        Ok::<_, std::io::Error>(bytes)
    });
    let mut poll_sleep_ms = 1u64;
    loop {
        if cancel.load(Ordering::Acquire) || Instant::now() >= end {
            // SAFETY: process_group(0) created a group owned by this still-unreaped child.
            unsafe {
                libc::kill(-(child.id() as i32), libc::SIGKILL);
            }
            let _ = child.wait();
            return Err(if cancel.load(Ordering::Acquire) {
                Error::Unavailable
            } else {
                Error::Deadline
            });
        }
        if drain.is_finished()
            && reader.is_finished()
            && let Some(status) = child.try_wait()?
        {
            let bytes = reader.join().map_err(|_| Error::Unavailable)??;
            drain.join().map_err(|_| Error::Unavailable)??;
            if status.success() && bytes.len() > limit {
                return Err(Error::Unavailable);
            }
            return Ok((status, bytes));
        }
        thread::sleep(Duration::from_millis(poll_sleep_ms));
        poll_sleep_ms = (poll_sleep_ms * 2).min(15);
    }
}
fn is_blocked_ident(raw: &str) -> bool {
    let lower = raw.to_ascii_lowercase();
    [
        "tool",
        "command",
        "shell",
        "web_search",
        "file_change",
        "mcp",
        "function_call",
    ]
    .iter()
    .any(|k| lower.contains(k))
}
fn is_valid_turn_submit_payload(o: &serde_json::Map<String, Value>) -> bool {
    o.get("kind").and_then(Value::as_str) == Some("command_accepted")
        && o.get("command_kind").and_then(Value::as_str) == Some("turn.submit")
}
fn check_tools(v: &Value) -> Result<()> {
    match v {
        Value::Object(o) => {
            let task_kind_ok = match o.get("task_kind") {
                None | Some(Value::Null) => true,
                Some(Value::String(s)) => s.starts_with("model."),
                Some(_) => false,
            };
            if !task_kind_ok {
                return Err(Error::Blocked);
            }
            let valid_payload = is_valid_turn_submit_payload(o);
            let valid_envelope = o.get("payload_type").and_then(Value::as_str)
                == Some("runtime.command.accepted")
                && o.get("payload")
                    .and_then(Value::as_object)
                    .is_some_and(is_valid_turn_submit_payload);
            for key in ["type", "kind", "payload_type"] {
                if let Some(val) = v[key].as_str() {
                    let exempted = (key == "kind" && valid_payload)
                        || (key == "payload_type" && valid_envelope);
                    if !exempted && is_blocked_ident(val) {
                        return Err(Error::Blocked);
                    }
                }
            }
            for (k, item) in o {
                if matches!(k.as_str(), "tool_calls" | "tool_use" | "toolCalls")
                    && !item.is_null()
                    && !item.as_array().is_some_and(Vec::is_empty)
                {
                    return Err(Error::Blocked);
                }
                check_tools(item)?;
            }
        }
        Value::Array(a) => {
            for item in a {
                check_tools(item)?;
            }
        }
        _ => {}
    }
    Ok(())
}
pub fn parse_codex(raw: &str) -> Result<Output> {
    let mut answer = None;
    let mut usage = Usage::default();
    for line in raw.lines().filter(|line| !line.trim().is_empty()) {
        let v: Value = serde_json::from_str(line)?;
        check_tools(&v)?;
        match v["type"].as_str().ok_or(Error::Invalid)? {
            "error" | "turn.failed" => return Err(Error::Unavailable),
            "turn.completed" => usage = Usage::from_json(&v["usage"]),
            event if event.starts_with("item.") => {
                let item = &v["item"];
                match item["type"].as_str() {
                    Some("agent_message") if event == "item.completed" => {
                        answer = Some(item["text"].as_str().ok_or(Error::Invalid)?.to_owned());
                    }
                    Some("agent_message" | "reasoning" | "error") => {}
                    _ => return Err(Error::Blocked),
                }
            }
            _ => {}
        }
    }
    Ok(Output {
        text: answer.ok_or(Error::Invalid)?,
        usage,
    })
}
pub fn parse_muse(raw: &str) -> Result<Output> {
    let mut usage = Usage::default();
    let mut answer = None;
    let mut delta = String::new();
    for line in raw.lines().filter(|l| !l.trim().is_empty()) {
        let raw_v: Value = serde_json::from_str(line)?;
        check_tools(&raw_v)?;
        let payload_type = raw_v["payload_type"].as_str();
        if matches!(
            payload_type,
            Some("run.terminal.failed" | "run.terminal.cancelled")
        ) {
            return Err(Error::Unavailable);
        }
        let v = raw_v
            .pointer("/payload/event")
            .filter(|e| e.is_object())
            .or_else(|| raw_v.get("event").filter(|e| e.is_object()))
            .or_else(|| raw_v.get("payload").filter(|e| e.is_object()))
            .unwrap_or(&raw_v);
        let kind = v["kind"].as_str().or_else(|| v["type"].as_str());
        if matches!(kind, Some("error" | "turn.failed" | "turn_failed")) {
            return Err(Error::Unavailable);
        }
        if (payload_type == Some("run.usage") || kind == Some("run_usage"))
            && let Some(models) = v.get("models").and_then(Value::as_array)
        {
            let mut total = Usage::default();
            for entry in models {
                let part = Usage::from_json(entry);
                total.input_tokens = total.input_tokens.saturating_add(part.input_tokens);
                total.cached_tokens = total.cached_tokens.saturating_add(part.cached_tokens);
                total.output_tokens = total.output_tokens.saturating_add(part.output_tokens);
            }
            usage = total;
        } else if let Some(u) = v.get("usage").or_else(|| v.pointer("/turn/usage")) {
            usage = Usage::from_json(u);
        }
        if kind == Some("run_terminal") {
            if v["terminal"].as_str() != Some("completed") {
                return Err(Error::Unavailable);
            }
            if let Some(text) = v["text"].as_str() {
                answer = Some(text.to_owned());
            }
        } else if payload_type == Some("run.output.delta") || kind == Some("run_output_delta") {
            if let Some(text) = v["text"].as_str() {
                delta.push_str(text);
            }
        } else if matches!(
            kind,
            Some(
                "assistant_message"
                    | "agent_message"
                    | "final_answer"
                    | "message_completed"
                    | "turn_completed"
                    | "model_completed"
            )
        ) && let Some(text) = v["text"]
            .as_str()
            .or_else(|| v["message"].as_str())
            .or_else(|| v["content"].as_str())
            .or_else(|| v["final_answer"].as_str())
        {
            answer = Some(text.to_owned());
        } else if v["item"]["type"] == "agent_message" && v["type"] == "item.completed" {
            answer = v["item"]["text"].as_str().map(str::to_owned);
        } else if let Some(t) = v["result"].as_str().or_else(|| v["output_text"].as_str()) {
            answer = Some(t.to_owned());
        } else if matches!(v["type"].as_str(), Some("Final" | "NeedRead")) {
            answer = Some(line.into());
        }
    }
    let text = match answer {
        Some(text) => text,
        None if !delta.is_empty() => delta,
        None => return Err(Error::Invalid),
    };
    Ok(Output { text, usage })
}
fn validate_muse_settings(s: &Settings) -> Result<()> {
    if s.backend == Backend::MuseCode && s.effort == "minimal" {
        let mut check = s.clone();
        check.effort = "low".into();
        return check.validate();
    }
    s.validate()
}

impl CompanionRunner for MuseRunner {
    fn run(&self, s: &Settings, p: &str, c: &AtomicBool) -> Result<Output> {
        self.run_with_schema(s, p, &crate::protocol::schema(), c)
    }
    fn run_with_schema(
        &self,
        s: &Settings,
        p: &str,
        schema_val: &Value,
        c: &AtomicBool,
    ) -> Result<Output> {
        validate_muse_settings(s)?;
        let dir = Sandbox::create()?;
        let xdg = dir.0.join("xdg");
        let config = xdg.join("muse");
        fs::create_dir_all(&config)?;
        symlink(
            home()?.join(".config/muse/auth.json"),
            config.join("auth.json"),
        )?;
        fs::write(config.join("settings.json"),br#"{"schema_version":1,"contributor_mode_enabled":false,"mcpServers":{},"telemetry":{"enabled":false}}"#)?;
        let schema = dir.0.join("schema.json");
        fs::write(&schema, serde_json::to_vec(schema_val)?)?;
        let prompt_file = dir.0.join("prompt.txt");
        let mut prompt_out = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&prompt_file)?;
        prompt_out.write_all(p.as_bytes())?;
        drop(prompt_out);
        let fallback_ws = dir.0.join("work");
        let workspace = workspace_for_muse(&fallback_ws);
        let cmd = Self::exec_command(s, &xdg, &schema, &prompt_file, &workspace);
        let raw = run_child_null_stdin(cmd, &dir, s, c)
            .map_err(|e| normalize_backend_not_found(e, Backend::MuseCode))?;
        parse_muse(&raw)
    }
}
impl CompanionRunner for ClaudeRunner {
    fn run(&self, s: &Settings, p: &str, c: &AtomicBool) -> Result<Output> {
        s.validate()?;
        let dir = Sandbox::create()?;
        let raw = run_child(Self::command(s), &dir, s, p, c)
            .map_err(|e| normalize_backend_not_found(e, Backend::ClaudeCode))?;
        let v: Value = serde_json::from_str(&raw)?;
        check_tools(&v)?;
        if v["is_error"] == true {
            return Err(Error::Unavailable);
        }
        Ok(Output {
            text: v["result"].as_str().ok_or(Error::Invalid)?.into(),
            usage: Usage::from_json(&v["usage"]),
        })
    }
}

impl CompanionRunner for CodexRunner {
    fn run(&self, s: &Settings, p: &str, c: &AtomicBool) -> Result<Output> {
        self.run_with_schema(s, p, &crate::protocol::schema(), c)
    }
    fn run_with_schema(
        &self,
        s: &Settings,
        p: &str,
        schema_val: &Value,
        c: &AtomicBool,
    ) -> Result<Output> {
        s.validate()?;
        let dir = Sandbox::create()?;
        let schema = dir.0.join("schema.json");
        t3_core::SafePathGuard::open_existing_dir_no_follow(&dir.0)?
            .atomic_write_0600("schema.json", &serde_json::to_vec(schema_val)?)?;
        let cmd = Self::resolved_command(s, &schema, &dir.0.join("work"));
        let raw = run_child(cmd, &dir, s, p, c)
            .map_err(|e| normalize_backend_not_found(e, Backend::Codex))?;
        parse_codex(&raw)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn route_reads_only_origin_and_rejects_userinfo() -> Result<()> {
        let dir = Sandbox::create()?;
        fs::create_dir(dir.0.join(".claude"))?;
        let settings = dir.0.join(".claude/settings.json");
        assert!(proxy_origin(&dir.0)?.is_none());
        fs::write(&settings, br#"{"env":{"IGNORED":{"nested":["synthetic"]},"ANTHROPIC_BASE_URL":"http://127.0.0.1:9010/v1?q=private"}}"#)?;
        assert_eq!(
            proxy_origin(&dir.0)?.as_deref(),
            Some("http://127.0.0.1:9010")
        );
        fs::write(
            settings,
            br#"{"env":{"ANTHROPIC_BASE_URL":"https://user:synthetic@local.invalid"}}"#,
        )?;
        assert!(proxy_origin(&dir.0).is_err());
        Ok(())
    }
    #[test]
    fn muse_event_envelope_rejects_tools_and_collects_usage() -> Result<()> {
        let output = parse_muse(
            r#"{"payload":{"event":{"kind":"model_completed","usage":{"cached_tokens":43,"input_tokens":45,"output_tokens":10}}}}
{"event":{"kind":"assistant_message","text":"answer"}}"#,
        )?;
        assert_eq!(output.text, "answer");
        assert_eq!(output.usage.cached_tokens, 43);
        assert!(matches!(
            parse_muse(
                r#"{"event":{"kind":"tool_call"}}
{"result":"invalid"}"#
            ),
            Err(Error::Blocked)
        ));
        Ok(())
    }
    #[test]
    fn cancellation_kills_live_test_process() -> Result<()> {
        let dir = Sandbox::create()?;
        let cancel = AtomicBool::new(false);
        let mut cmd = Command::new("/bin/sleep");
        cmd.arg("6");
        let start = Instant::now();
        thread::scope(|scope| {
            scope.spawn(|| {
                thread::sleep(Duration::from_millis(50));
                cancel.store(true, Ordering::Release);
            });
            assert!(run_child(cmd, &dir, &Settings::default(), "", &cancel).is_err());
        });
        assert!(start.elapsed() < Duration::from_secs(2));
        Ok(())
    }

    #[test]
    fn missing_binary_spawn_maps_to_sanitized_cli_not_found() -> Result<()> {
        let cancel = AtomicBool::new(false);
        let mut cmd = Command::new("/__t3_missing_dir__/muse");
        let res = capture(&mut cmd, Duration::from_secs(1), &cancel, 1024);
        assert!(matches!(res, Err(Error::CliNotFound(_))));
        if let Err(err) = res {
            let normalized = normalize_backend_not_found(err, Backend::MuseCode);
            assert!(matches!(normalized, Error::CliNotFound(_)));
            if let Error::CliNotFound(detail) = normalized {
                assert!(detail.starts_with("muse; available: "));
                assert!(!detail.contains('/'));
            }
        }
        Ok(())
    }

    #[test]
    fn fast_tab_override_and_muse_exec_command_flags() -> Result<()> {
        let base = Settings {
            timeout_secs: 60,
            ..Settings::default()
        };
        let fast_muse = base.fast_tab_override();
        assert_eq!(fast_muse.backend, Backend::MuseCode);
        assert_eq!(fast_muse.effort, "minimal");
        assert_eq!(fast_muse.timeout_secs, 38);
        assert_eq!(fast_muse.model_id, base.model_id);
        assert_eq!(
            fast_muse.block_api_key_fallback,
            base.block_api_key_fallback
        );
        assert_eq!(
            fast_muse.enforce_contributor_off,
            base.enforce_contributor_off
        );
        validate_muse_settings(&fast_muse)?;

        let short_timeout = Settings {
            timeout_secs: 15,
            ..Settings::default()
        };
        assert_eq!(short_timeout.fast_tab_override().timeout_secs, 15);

        let fast_codex = Settings {
            backend: Backend::Codex,
            model_id: "gpt-6.3-astra".into(),
            effort: "max".into(),
            ..Settings::default()
        }
        .fast_tab_override();
        assert_eq!(fast_codex.effort, "low");
        assert_eq!(fast_codex.timeout_secs, 38);
        fast_codex.validate()?;

        let fast_claude = Settings {
            backend: Backend::ClaudeCode,
            model_id: "claude-sonnet-5-5".into(),
            effort: "max".into(),
            ..Settings::default()
        }
        .fast_tab_override();
        assert_eq!(fast_claude.effort, "low");
        assert_eq!(fast_claude.timeout_secs, 38);
        fast_claude.validate()?;

        let mut bad_muse = fast_muse.clone();
        bad_muse.effort = "none".into();
        assert!(validate_muse_settings(&bad_muse).is_err());

        let p = Path::new("/synthetic");
        let cmd = MuseRunner::exec_command(&fast_muse, p, p, p, p);
        let args: Vec<_> = cmd.get_args().collect();
        assert!(args.iter().any(|a| *a == "--no-session-log"));
        assert!(
            args.windows(2)
                .any(|w| w == ["--reasoning-effort", "minimal"])
        );
        assert!(
            cmd.get_envs()
                .any(|(k, v)| k == "XDG_CONFIG_HOME" && v == Some(p.as_os_str()))
        );
        assert!(!cmd.get_envs().any(|(k, _)| k == "HOME"));
        Ok(())
    }

    #[test]
    fn fixed_empty_workspace_rejects_symlink_and_non_empty() -> Result<()> {
        let dir = Sandbox::create()?;
        let uid = crate::server::current_euid();
        let target = dir.0.join("shared-empty");
        let created = fixed_empty_workspace_at(&target, uid)?;
        assert_eq!(created, fixed_empty_workspace_at(&target, uid)?);

        let nonempty = dir.0.join("nonempty");
        fs::create_dir(&nonempty)?;
        fs::write(nonempty.join("file.txt"), b"x")?;
        assert!(fixed_empty_workspace_at(&nonempty, uid).is_err());

        let link = dir.0.join("link");
        symlink(&target, &link)?;
        assert!(fixed_empty_workspace_at(&link, uid).is_err());

        let fallback = dir.0.join("work");
        assert_eq!(workspace_for_muse(&fallback), fixed_empty_workspace()?);
        Ok(())
    }
}
