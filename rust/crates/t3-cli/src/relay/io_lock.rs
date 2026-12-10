//! Atomic 0600/0644 file IO, cross-process state locking, and environment path resolvers.

use super::util::now_millis;
use super::util::slugify_segment;
use super::{EXIT_ERROR, RelayError};
use serde_json::{Value, json};
use std::cmp::Ordering;
use std::collections::HashMap;
use std::env;
use std::fs::{self, OpenOptions};
use std::io::Write;
#[cfg(unix)]
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering as AtomicOrdering};
use std::thread;
use std::time::{Duration, UNIX_EPOCH};

static UNIQUE_SEQ: AtomicU64 = AtomicU64::new(0);

pub const GIT_POISON_ENV_KEYS: &[&str] = &[
    "GIT_DIR",
    "GIT_WORK_TREE",
    "GIT_INDEX_FILE",
    "GIT_OBJECT_DIRECTORY",
    "GIT_ALTERNATE_OBJECT_DIRECTORIES",
    "GIT_COMMON_DIR",
    "GIT_CONFIG_PARAMETERS",
    "GIT_CONFIG_COUNT",
    "GIT_EXTERNAL_DIFF",
    "GIT_DIFF_OPTS",
    "GIT_CONFIG_GLOBAL",
    "GIT_CONFIG_SYSTEM",
    "GIT_CONFIG_NOSYSTEM",
    "GIT_ATTR_SOURCE",
    "GIT_LITERAL_PATHSPECS",
    "GIT_GLOB_PATHSPECS",
    "GIT_NOGLOB_PATHSPECS",
    "GIT_ICASE_PATHSPECS",
    "GIT_TEXTCONV",
];

pub fn home_dir() -> PathBuf {
    env::var_os("HOME")
        .or_else(|| env::var_os("USERPROFILE"))
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."))
}

pub fn resolve_policy_path() -> PathBuf {
    if let Ok(val) = env::var("T3_DOTS_POLICY_PATH")
        && !val.trim().is_empty()
    {
        return PathBuf::from(val);
    }
    home_dir().join(".t3").join("hub").join("dots-policy.json")
}

pub fn resolve_state_dir() -> PathBuf {
    if let Ok(val) = env::var("T3_DOTS_STATE_DIR")
        && !val.trim().is_empty()
    {
        return PathBuf::from(val);
    }
    home_dir()
        .join(".t3")
        .join("hub")
        .join("run")
        .join("dots-relay")
}

pub fn resolve_ledger_path() -> PathBuf {
    resolve_state_dir().join("ledger.json")
}

pub fn resolve_lock_path() -> PathBuf {
    resolve_state_dir().join(".relay.lock")
}

pub fn resolve_dot_socket_path() -> PathBuf {
    if let Ok(val) = env::var("DOT_SOCKET_PATH")
        && !val.trim().is_empty()
    {
        return PathBuf::from(val.trim());
    }
    let code_dot_home = env::var("CODE_DOT_HOME")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| home_dir().join(".local").join("share").join("code-dot"));
    code_dot_home.join("code-dot.sock")
}

pub fn resolve_task_state_path(repo: &str, task_id: &str, state_dir: &Path) -> PathBuf {
    let repo_slug = slugify_segment(repo);
    let task_slug = slugify_segment(task_id);
    state_dir
        .join("tasks")
        .join(format!("{repo_slug}__{task_slug}.state.json"))
}

pub fn resolve_publish_journal_path(repo: &str, task_id: &str, state_dir: &Path) -> PathBuf {
    let repo_slug = slugify_segment(repo);
    let task_slug = slugify_segment(task_id);
    state_dir
        .join("publish-journals")
        .join(format!("{repo_slug}__{task_slug}.json"))
}

pub fn lexical_normalize_path(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    let mut normal_depth: usize = 0;
    let mut has_root = false;
    for comp in path.components() {
        match comp {
            Component::Prefix(p) => {
                out.push(p.as_os_str());
                has_root = true;
            }
            Component::RootDir => {
                out.push(comp.as_os_str());
                has_root = true;
            }
            Component::CurDir => {}
            Component::ParentDir => {
                if normal_depth > 0 {
                    out.pop();
                    normal_depth -= 1;
                } else if !has_root {
                    out.push("..");
                }
            }
            Component::Normal(seg) => {
                out.push(seg);
                normal_depth += 1;
            }
        }
    }
    if out.as_os_str().is_empty() {
        PathBuf::from(".")
    } else {
        out
    }
}

pub fn resolve_abs_path(raw: &str) -> PathBuf {
    let p = PathBuf::from(raw);
    let abs = if p.is_absolute() {
        p
    } else {
        env::current_dir().map_or_else(|_| p.clone(), |cwd| cwd.join(&p))
    };
    lexical_normalize_path(&abs)
}

pub fn compare_release_names_desc(a: &str, b: &str) -> Ordering {
    fn parse_ver(s: &str) -> Option<(u64, u64, u64)> {
        let mut parts = s.split('.');
        let major: u64 = parts.next()?.parse().ok()?;
        let minor: u64 = parts.next()?.parse().ok()?;
        let patch_tok = parts.next()?;
        let digits: String = patch_tok.chars().take_while(char::is_ascii_digit).collect();
        if digits.is_empty() {
            return None;
        }
        let patch: u64 = digits.parse().ok()?;
        Some((major, minor, patch))
    }
    match (parse_ver(a), parse_ver(b)) {
        (Some(va), Some(vb)) => vb.cmp(&va).then_with(|| b.cmp(a)),
        (Some(_), None) => Ordering::Less,
        (None, Some(_)) => Ordering::Greater,
        (None, None) => b.cmp(a),
    }
}

pub fn resolve_dot_cli() -> Option<PathBuf> {
    if let Ok(val) = env::var("DOT_CLI")
        && !val.trim().is_empty()
    {
        return Some(PathBuf::from(val.trim()));
    }
    let service_base = env::var("DOT_SERVICE_DIR")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            home_dir()
                .join(".local")
                .join("share")
                .join("code-dot")
                .join("service")
        });
    let current_path = service_base.join("current");
    if let Ok(meta) = fs::symlink_metadata(&current_path) {
        let target = if meta.file_type().is_symlink() {
            fs::canonicalize(&current_path).ok()
        } else if meta.is_file() {
            fs::read_to_string(&current_path)
                .ok()
                .map(|s| PathBuf::from(s.trim()))
                .filter(|p| !p.as_os_str().is_empty())
        } else if meta.is_dir() {
            Some(current_path)
        } else {
            None
        };
        if let Some(t) = target {
            let candidate = if t.file_name().and_then(|n| n.to_str()) == Some("cli.mjs") {
                t
            } else {
                t.join("scripts").join("cli.mjs")
            };
            if candidate.exists() {
                return Some(candidate);
            }
        }
    }

    let releases_dir = service_base.join("releases");
    if let Ok(read_dir) = fs::read_dir(&releases_dir) {
        let mut entries: Vec<(String, PathBuf, i64)> = Vec::new();
        for entry in read_dir.flatten() {
            if !entry.file_type().is_ok_and(|ft| ft.is_dir()) {
                continue;
            }
            let name = entry.file_name().to_string_lossy().into_owned();
            let cli = entry.path().join("scripts").join("cli.mjs");
            if !cli.exists() {
                continue;
            }
            let mtime_ms = fs::metadata(&cli)
                .ok()
                .and_then(|m| m.modified().ok())
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .and_then(|d| i64::try_from(d.as_millis()).ok())
                .unwrap_or(0);
            entries.push((name, cli, mtime_ms));
        }
        entries.sort_by(|a, b| compare_release_names_desc(&a.0, &b.0).then_with(|| b.2.cmp(&a.2)));
        if let Some((_, cli, _)) = entries.into_iter().next() {
            return Some(cli);
        }
    }
    None
}

pub fn write_file_atomic(path: &Path, content: &[u8], mode: u32) -> Result<(), RelayError> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| {
            RelayError::new(
                "IO_ERROR",
                format!("Failed to create directory: {e}"),
                EXIT_ERROR,
            )
        })?;
    }
    let seq = UNIQUE_SEQ.fetch_add(1, AtomicOrdering::Relaxed);
    let pid = std::process::id();
    let ts = now_millis();
    let file_name = path
        .file_name()
        .map_or_else(|| "tmp".to_owned(), |n| n.to_string_lossy().into_owned());
    let tmp_path = path.with_file_name(format!("{file_name}.tmp-{pid}-{ts}-{seq}"));

    let mut opts = OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    opts.mode(mode);

    let mut file = opts.open(&tmp_path).map_err(|e| {
        RelayError::new(
            "IO_ERROR",
            format!("Failed to create temp file: {e}"),
            EXIT_ERROR,
        )
    })?;
    if let Err(e) = file.write_all(content) {
        let _ = fs::remove_file(&tmp_path);
        return Err(RelayError::new(
            "IO_ERROR",
            format!("Failed to write temp file: {e}"),
            EXIT_ERROR,
        ));
    }
    drop(file);

    #[cfg(unix)]
    if let Err(e) = fs::set_permissions(&tmp_path, fs::Permissions::from_mode(mode)) {
        let _ = fs::remove_file(&tmp_path);
        return Err(RelayError::new(
            "IO_ERROR",
            format!("Failed to chmod temp file: {e}"),
            EXIT_ERROR,
        ));
    }
    #[cfg(not(unix))]
    let _ = mode;

    fs::rename(&tmp_path, path).map_err(|e| {
        let _ = fs::remove_file(&tmp_path);
        RelayError::new(
            "IO_ERROR",
            format!("Failed to rename temp file: {e}"),
            EXIT_ERROR,
        )
    })?;
    Ok(())
}

pub fn write_json_atomic(path: &Path, data: &Value, mode: u32) -> Result<(), RelayError> {
    let mut rendered = serde_json::to_string_pretty(data).map_err(|e| {
        RelayError::new(
            "JSON_ERROR",
            format!("Failed to serialize JSON: {e}"),
            EXIT_ERROR,
        )
    })?;
    rendered.push('\n');
    write_file_atomic(path, rendered.as_bytes(), mode)
}

#[cfg(unix)]
fn is_pid_alive(pid: i32) -> bool {
    if pid <= 0 {
        return false;
    }
    // SAFETY: `libc::kill(pid, 0)` only checks process existence without sending a signal.
    let rc = unsafe { libc::kill(pid, 0) };
    if rc == 0 {
        return true;
    }
    std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
}

#[cfg(not(unix))]
fn is_pid_alive(_pid: i32) -> bool {
    true
}

fn local_hostname() -> String {
    env::var("HOSTNAME")
        .or_else(|_| env::var("COMPUTERNAME"))
        .unwrap_or_else(|_| "localhost".to_owned())
}

pub fn with_state_lock<T, F>(lock_path: &Path, f: F) -> Result<T, RelayError>
where
    F: FnOnce() -> Result<T, RelayError>,
{
    with_state_lock_opts(lock_path, 10_000, 30_000, f)
}

pub fn with_state_lock_opts<T, F>(
    lock_path: &Path,
    timeout_ms: i64,
    stale_ms: i64,
    f: F,
) -> Result<T, RelayError>
where
    F: FnOnce() -> Result<T, RelayError>,
{
    if let Some(parent) = lock_path.parent() {
        fs::create_dir_all(parent).map_err(|e| {
            RelayError::new(
                "IO_ERROR",
                format!("Failed to create lock dir: {e}"),
                EXIT_ERROR,
            )
        })?;
    }
    let pid = std::process::id();
    let seq = UNIQUE_SEQ.fetch_add(1, AtomicOrdering::Relaxed);
    let token = format!("{pid}-{}-{seq}", now_millis());
    let host = local_hostname();
    let deadline = now_millis() + timeout_ms.max(1);

    loop {
        let mut opts = OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        opts.mode(0o600);
        match opts.open(lock_path) {
            Ok(mut file) => {
                let meta = json!({
                    "pid": pid,
                    "token": token,
                    "acquiredAt": now_millis(),
                    "hostname": host,
                });
                if let Err(err) = file.write_all(meta.to_string().as_bytes()) {
                    drop(file);
                    let _ = fs::remove_file(lock_path);
                    return Err(RelayError::new(
                        "LOCK_ERROR",
                        format!("Failed to write lock metadata: {err}"),
                        EXIT_ERROR,
                    ));
                }
                break;
            }
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {
                let mut cleared_stale = false;
                if let Ok(meta) = fs::metadata(lock_path) {
                    let mtime_ms = meta
                        .modified()
                        .ok()
                        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                        .and_then(|d| i64::try_from(d.as_millis()).ok())
                        .unwrap_or(0);
                    let age_ms = now_millis() - mtime_ms;
                    let dead_local = fs::read_to_string(lock_path)
                        .ok()
                        .and_then(|s| serde_json::from_str::<Value>(&s).ok())
                        .is_some_and(|holder| {
                            holder.get("hostname").and_then(Value::as_str) == Some(host.as_str())
                                && holder
                                    .get("pid")
                                    .and_then(Value::as_i64)
                                    .and_then(|p| i32::try_from(p).ok())
                                    .is_some_and(|p| !is_pid_alive(p))
                        });
                    if (dead_local || age_ms > stale_ms) && fs::remove_file(lock_path).is_ok() {
                        cleared_stale = true;
                    }
                }
                if now_millis() >= deadline {
                    return Err(RelayError::new(
                        "LOCK_TIMEOUT",
                        format!("Failed to acquire state lock within {timeout_ms}ms"),
                        EXIT_ERROR,
                    ));
                }
                if !cleared_stale {
                    thread::sleep(Duration::from_millis(20));
                }
            }
            Err(err) => {
                return Err(RelayError::new(
                    "LOCK_ERROR",
                    format!("Failed to open lock file: {err}"),
                    EXIT_ERROR,
                ));
            }
        }
    }

    let result = f();

    if let Ok(raw) = fs::read_to_string(lock_path)
        && let Ok(val) = serde_json::from_str::<Value>(&raw)
        && val.get("token").and_then(Value::as_str) == Some(token.as_str())
    {
        let _ = fs::remove_file(lock_path);
    }

    result
}

pub fn sanitize_git_env() -> HashMap<String, String> {
    let mut clean: HashMap<String, String> = env::vars().collect();
    for key in GIT_POISON_ENV_KEYS {
        clean.remove(*key);
    }
    clean.insert("GIT_CONFIG_NOSYSTEM".to_owned(), "1".to_owned());
    clean.insert("GIT_ATTR_NOSYSTEM".to_owned(), "1".to_owned());
    clean
}
