//! Best-effort Connect copies. Only the home store is authoritative.
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Mutex;

use serde_json::{Value, json};
use t3_core::{FlockGuard, SafePathGuard, T3Error, resolve_worktree_context, sha256_hex};

use super::TaskBoard;
use crate::task_board::{compute_progress, sqlite::mirror_roots};

const DIR: &str = ".t3-hub/plans";
const MAX_BYTES: u64 = 256 * 1024;

#[derive(Debug, Default)]
pub(super) struct MirrorQueue(Mutex<Jobs>);

#[derive(Debug, Default)]
struct Jobs {
    running: bool,
    // A read refresh never replaces a pending clear.
    pending: BTreeMap<(String, String), Option<String>>,
}

impl TaskBoard {
    pub(in crate::task_board) fn queue_mirror(&self, tid: &str, root: &str, clear: Option<String>) {
        if tid.is_empty()
            || tid == "__NEW__"
            || root.is_empty()
            || !self.config.t3_db_path.is_file()
        {
            return;
        }
        let Ok(mut jobs) = self.mirrors.0.lock() else {
            return;
        };
        let entry = jobs
            .pending
            .entry((tid.to_owned(), root.to_owned()))
            .or_default();
        if clear.is_some() {
            *entry = clear;
        }
        if jobs.running {
            return;
        }
        jobs.running = true;
        let board = self.clone();
        if std::thread::Builder::new()
            .name("plan-mirror".into())
            .spawn(move || {
                while let Ok(mut queue) = board.mirrors.0.lock() {
                    let Some(((tid, root), clear)) = queue.pending.pop_first() else {
                        queue.running = false;
                        break;
                    };
                    drop(queue);
                    let _ = board.publish_mirror(&tid, &root, clear);
                }
            })
            .is_err()
        {
            jobs.running = false;
        }
    }

    fn publish_mirror(&self, tid: &str, root: &str, clear: Option<String>) -> Option<()> {
        let db = self.open_t3_db_readonly()?;
        let binding = mirror_roots(&db, tid)?;
        let (workspace, cwd) = &binding;
        let guard = SafePathGuard::open_existing_dir_no_follow(Path::new(cwd)).ok()?;
        let project = SafePathGuard::open_existing_dir_no_follow(Path::new(workspace)).ok()?;
        let requested = SafePathGuard::open_existing_dir_no_follow(Path::new(root)).ok()?;
        if requested.anchor() != guard.anchor() && requested.anchor() != project.anchor() {
            return None;
        }
        let ctx = resolve_worktree_context(guard.anchor()).ok()?;
        if ctx.git_dir == ctx.worktree_path
            || resolve_worktree_context(project.anchor())
                .ok()?
                .canonical_project_root
                != ctx.canonical_project_root
        {
            return None;
        }
        let rel = mirror_path(tid);
        // Serialize mirror writers across daemons without ever holding the home
        // mutation lock during Git checks or slow project filesystem operations.
        let home = self.ensure_plans_guard(false).ok()?;
        let _lock =
            FlockGuard::lock_exclusive_in_guard(&home, Path::new(".plan-mirror.lock")).ok()?;
        let plans = self.list_hub_plans(&home).ok()?;
        let matched = Self::match_hub_plans(&plans, Some(tid), Some(root));
        let plan = Self::build_hub_candidate(&matched, Some(tid), Some(root));
        let (steps, updated, cleared) = match plan {
            Some(p) => (p.steps, p.updated_at, false),
            None => (vec![], clear?, true),
        };
        crate::parse_iso_utc_ms(&updated)?;
        let safe_steps: Vec<_> = steps
            .iter()
            .map(|s| {
                json!({
                    "id":s.id, "text":s.text, "status":s.status,
                })
            })
            .collect();
        let mut data = json!({
            "schemaVersion":1, "source":"hub-mcp", "threadId":tid,
            "projectRoot":guard.anchor(), "updatedAt":updated,
            "steps":safe_steps, "progress":compute_progress(&steps),
        });
        if cleared {
            data["source"] = json!("hub-clear");
            data["cleared"] = json!(true);
        } else if data.to_string().len() > 240 * 1024 {
            data["source"] = json!("hub-unavailable");
            data["unavailable"] = json!(true);
            data["steps"] = json!([]);
            data["progress"] = json!(compute_progress(&[]));
        }
        let bytes = serde_json::to_vec(&data).ok()?;
        if bytes.len() > MAX_BYTES as usize {
            return None;
        }
        match guard.read_regular_limited(&rel, MAX_BYTES) {
            Ok(prev) => {
                let old: Value = serde_json::from_slice(&prev).ok()?;
                if old["schemaVersion"] != 1
                    || old["threadId"] != tid
                    || old["projectRoot"] != data["projectRoot"]
                    || !old["steps"].is_array()
                    || !matches!(
                        old["source"].as_str(),
                        Some("hub-mcp" | "hub-clear" | "hub-unavailable")
                    )
                {
                    return None;
                }
                #[cfg(unix)]
                {
                    use std::os::unix::fs::MetadataExt;
                    let meta = guard.open_regular_nofollow(&rel).ok()?.metadata().ok()?;
                    // SAFETY: geteuid has no preconditions.
                    if meta.nlink() != 1 || meta.uid() != unsafe { libc::geteuid() } {
                        return None;
                    }
                    if prev == bytes && meta.mode() & 0o777 == 0o600 {
                        return Some(());
                    }
                }
            }
            Err(T3Error::Io(err)) if err.kind() == std::io::ErrorKind::NotFound => {}
            Err(_) => return None,
        }
        // Unchanged polling reads above require no Git subprocesses.
        ensure_ignored(&guard, &ctx, &rel)?;
        ctx.verify_unchanged().ok()?;
        if mirror_roots(&db, tid)? != binding {
            return None;
        }
        guard.atomic_write_0600(rel, &bytes).ok()
    }
}

fn mirror_path(tid: &str) -> PathBuf {
    let uuid = tid.len() == 36
        && tid.bytes().enumerate().all(|(i, c)| {
            if matches!(i, 8 | 13 | 18 | 23) {
                c == b'-'
            } else {
                c.is_ascii_hexdigit()
            }
        });
    let key = if uuid {
        tid.to_ascii_lowercase()
    } else {
        let mut hex = sha256_hex(format!("t3-hub-plan-mirror-v1\0{tid}").as_bytes());
        hex.replace_range(12..13, "5");
        let variant = (hex.as_bytes()[16] as char)
            .to_digit(16)
            .unwrap_or_default()
            & 3;
        hex.replace_range(16..17, &format!("{:x}", variant | 8));
        format!(
            "{}-{}-{}-{}-{}",
            &hex[..8],
            &hex[8..12],
            &hex[12..16],
            &hex[16..20],
            &hex[20..32]
        )
    };
    Path::new(DIR).join(format!("{key}.json"))
}

// Keep plan text out of Git, including in linked worktrees and subprojects.
// The common directory is derived from verified forward/reverse registrations.
fn ensure_ignored(guard: &SafePathGuard, ctx: &t3_core::WorktreeContext, rel: &Path) -> Option<()> {
    let git = |args: &[&str], path: &Path| {
        Command::new("git")
            .current_dir(guard.anchor())
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .args(["-c", "core.fsmonitor=false"])
            .args(args)
            .arg("--")
            .arg(path)
            .output()
            .ok()
    };
    let tracked = git(&["ls-files", "-z"], Path::new(DIR))?;
    if !tracked.status.success() || !tracked.stdout.is_empty() {
        return None;
    }
    let ignored = || git(&["check-ignore", "-q"], rel).is_some_and(|out| out.status.success());
    if ignored() {
        return Some(());
    }
    let relative = guard
        .anchor()
        .strip_prefix(&ctx.worktree_path)
        .ok()?
        .join(DIR);
    let mut pattern = String::from("/");
    for ch in relative.to_str()?.chars() {
        if ch.is_control() {
            return None;
        }
        if matches!(ch, '\\' | '*' | '?' | '[' | ']' | ' ') {
            pattern.push('\\');
        }
        pattern.push(ch);
    }
    pattern.push('/');
    let git_guard =
        SafePathGuard::open_existing_dir_no_follow(&ctx.canonical_project_root.join(".git"))
            .ok()?;
    let exclude = Path::new("info/exclude");
    let content = match git_guard.read_regular_limited(exclude, 1024 * 1024) {
        Ok(bytes) => String::from_utf8(bytes).ok()?,
        Err(T3Error::Io(e)) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(_) => return None,
    };
    if content.lines().any(|line| line == pattern) {
        return None;
    }
    let newline = if content.is_empty() || content.ends_with('\n') {
        ""
    } else {
        "\n"
    };
    let addition = format!("{newline}# t3-hub connect plan mirror v1 (local only)\n{pattern}\n");
    append_exclude(&git_guard, addition.as_bytes())?;
    ignored().then_some(())
}

// Preserve existing content, permissions, and unrelated concurrent edits.
#[cfg(unix)]
fn append_exclude(guard: &SafePathGuard, addition: &[u8]) -> Option<()> {
    use std::io::Write;
    use std::os::fd::{AsRawFd, FromRawFd};
    use std::os::unix::fs::MetadataExt;

    let (parent, _) = guard
        .open_parent_dirfd(Path::new("info/exclude"), true)
        .ok()?;
    let flags = libc::O_WRONLY
        | libc::O_APPEND
        | libc::O_CREAT
        | libc::O_NOFOLLOW
        | libc::O_NONBLOCK
        | libc::O_CLOEXEC;
    // SAFETY: the directory fd is held live, the leaf is a constant C string
    // and the variadic mode is promoted to unsigned int for openat.
    let fd = unsafe {
        libc::openat(
            parent.as_raw_fd(),
            c"exclude".as_ptr(),
            flags,
            0o600 as libc::c_uint,
        )
    };
    if fd < 0 {
        return None;
    }
    // SAFETY: a successful openat transfers ownership of a new descriptor.
    let mut file = unsafe { std::fs::File::from_raw_fd(fd) };
    let meta = file.metadata().ok()?;
    // SAFETY: geteuid takes no pointers and has no preconditions.
    if !meta.is_file() || meta.nlink() != 1 || meta.uid() != unsafe { libc::geteuid() } {
        return None;
    }
    file.write_all(addition).ok()?;
    file.sync_all().ok()
}

#[cfg(not(unix))]
fn append_exclude(_guard: &SafePathGuard, _addition: &[u8]) -> Option<()> {
    None
}

#[cfg(test)]
impl TaskBoard {
    pub(crate) fn wait_for_mirrors(&self) {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while self.mirrors.0.lock().is_ok_and(|jobs| jobs.running) {
            assert!(
                std::time::Instant::now() < deadline,
                "mirror worker stalled"
            );
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    }
}

#[cfg(test)]
#[test]
fn mirror_names_match_connect() {
    assert_eq!(
        mirror_path("thread-alpha"),
        Path::new(".t3-hub/plans/640df9d6-b351-5d1a-8e5f-180680133d42.json")
    );
    assert_eq!(
        mirror_path("AABBCCDD-EEEE-FFFF-AAAA-123456789012"),
        Path::new(".t3-hub/plans/aabbccdd-eeee-ffff-aaaa-123456789012.json")
    );
}
