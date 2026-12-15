//! Project identity, module metadata, slugification, hashing, and Git worktree
//! context resolution aligned with `src/memory-vault.cjs`.

use crate::error::{T3Error, T3Result};
use crate::fs_guard::read_regular_limited;
use regex::Regex;
use sha2::{Digest, Sha256};
use std::ffi::OsStr;
use std::fs;
use std::io;
use std::path::{Component, Path, PathBuf};
use std::sync::OnceLock;
use std::time::UNIX_EPOCH;

#[cfg(unix)]
use std::os::unix::fs::MetadataExt;

/// Canonical memory module names, in display order.
pub const MODULES: [&str; 4] = ["constraints", "architecture", "pitfalls", "topics"];

/// Metadata describing a canonical memory module.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ModuleMeta {
    /// Module identifier (`constraints`, `architecture`, `pitfalls`, `topics`).
    pub name: &'static str,
    /// Markdown filename inside a project/worktree vault directory.
    pub file_name: &'static str,
    /// Chinese Markdown H1 heading written at the top of the module file.
    pub header: &'static str,
    /// Default memory `kind` assigned when omitted.
    pub default_kind: &'static str,
}

/// Static table mirroring `MODULE_FILES`, `MODULE_HEADERS`, and
/// `MODULE_DEFAULT_KIND` in `src/memory-vault.cjs`.
pub const MODULE_METAS: [ModuleMeta; 4] = [
    ModuleMeta {
        name: "constraints",
        file_name: "constraints.md",
        header: "# 📌 项目铁律与约束",
        default_kind: "constraint",
    },
    ModuleMeta {
        name: "architecture",
        file_name: "architecture.md",
        header: "# 🏗️ 架构与核心决策",
        default_kind: "decision",
    },
    ModuleMeta {
        name: "pitfalls",
        file_name: "pitfalls.md",
        header: "# 🪤 排障与踩坑经验",
        default_kind: "pitfall",
    },
    ModuleMeta {
        name: "topics",
        file_name: "topics.md",
        header: "# 📚 模块专题与交接",
        default_kind: "topic",
    },
];

/// Maximum bytes read from a `.git` file, `HEAD`, or `commondir` pointer.
const MAX_GIT_META_BYTES: u64 = 64 * 1024;

static SLUG_STRIP_RE: OnceLock<Option<Regex>> = OnceLock::new();

fn slug_strip_regex() -> Option<&'static Regex> {
    SLUG_STRIP_RE
        .get_or_init(|| Regex::new(r"[^\p{L}\p{N}_-]").ok())
        .as_ref()
}

/// Looks up metadata for a canonical module name.
#[must_use]
pub fn module_meta(name: &str) -> Option<&'static ModuleMeta> {
    MODULE_METAS.iter().find(|meta| meta.name == name)
}

/// Returns the Markdown filename for a canonical module name.
#[must_use]
pub fn module_file_name(name: &str) -> Option<&'static str> {
    module_meta(name).map(|m| m.file_name)
}

/// Returns the Markdown heading for a canonical module name.
#[must_use]
pub fn module_header(name: &str) -> Option<&'static str> {
    module_meta(name).map(|m| m.header)
}

/// Returns the default `kind` for a canonical module name.
#[must_use]
pub fn module_default_kind(name: &str) -> Option<&'static str> {
    module_meta(name).map(|m| m.default_kind)
}

/// Maps a memory `kind` string to its canonical module name.
///
/// Mirrors `kindToModule` in `src/memory-vault.cjs`.
#[must_use]
pub fn kind_to_module(kind: &str) -> &'static str {
    match kind.trim().to_ascii_lowercase().as_str() {
        "constraint" | "preference" => "constraints",
        "decision" | "fact" => "architecture",
        "pitfall" | "experience" | "working_note" | "troubleshooting" => "pitfalls",
        "topic" | "handoff" => "topics",
        _ => "topics",
    }
}

/// Infers default memory scope (`"worktree"` vs `"shared"`) from `kind` and `tags`.
///
/// Mirrors `inferScopeFromKindAndTags` in `src/memory-vault.cjs`.
#[must_use]
pub fn infer_scope_from_kind_and_tags(kind: &str, tags: &[String]) -> &'static str {
    let k = kind.trim().to_ascii_lowercase();
    if matches!(k.as_str(), "progress" | "wip" | "scratch") {
        return "worktree";
    }
    if tags
        .iter()
        .any(|t| matches!(t.trim().to_ascii_lowercase().as_str(), "wip" | "worktree"))
    {
        return "worktree";
    }
    "shared"
}

fn is_js_whitespace(c: char) -> bool {
    c.is_whitespace() || c == '\u{FEFF}'
}

/// Collapses runs of Unicode whitespace into single ASCII spaces and trims ends.
///
/// Mirrors `normalizeSpace` in `src/memory-vault.cjs`.
///
/// # Examples
///
/// ```
/// use t3_core::project::normalize_space;
///
/// assert_eq!(normalize_space("  hello \n\t  world  "), "hello world");
/// ```
#[must_use]
pub fn normalize_space(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut first = true;
    for part in input.split(is_js_whitespace).filter(|s| !s.is_empty()) {
        if !first {
            out.push(' ');
        }
        out.push_str(part);
        first = false;
    }
    out
}

/// Computes lowercase hex SHA-256 of arbitrary bytes.
#[must_use]
pub fn sha256_hex(bytes: &[u8]) -> String {
    digest_hex(&Sha256::digest(bytes))
}

fn digest_hex(digest: &[u8]) -> String {
    let mut hex = String::with_capacity(digest.len() * 2);
    for b in digest {
        use std::fmt::Write;
        let _ = write!(&mut hex, "{b:02x}");
    }
    hex
}

/// Compute SHA-256 over a stream without allocating a buffer the size of the file.
pub fn sha256_reader(reader: impl io::Read) -> io::Result<String> {
    Ok(sha256_counted(reader)?.1)
}

pub const STREAM_HASH_BUF_SIZE: usize = 64 * 1024;

/// Count bytes actually read from the verified handle, even if the file changes size.
pub fn sha256_counted(mut reader: impl io::Read) -> io::Result<(u64, String)> {
    let mut hash = Sha256::new();
    let mut buffer = [0_u8; STREAM_HASH_BUF_SIZE];
    let mut total = 0u64;
    loop {
        match reader.read(&mut buffer) {
            Ok(0) => break,
            Ok(n) => {
                total = total
                    .checked_add(n as u64)
                    .ok_or_else(|| io::Error::other("file size overflow"))?;
                hash.update(&buffer[..n]);
            }
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        }
    }
    Ok((total, digest_hex(&hash.finalize())))
}

/// Computes the canonical content hash (`sha256(normalize_space(content))`).
///
/// Mirrors `contentHashFor` in `src/memory-vault.cjs`.
#[must_use]
pub fn content_hash_for(content: &str) -> String {
    let normalized = normalize_space(content);
    sha256_hex(normalized.as_bytes())
}

fn collapse_and_trim_hyphens(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut prev_hyphen = false;
    for ch in s.chars() {
        if ch == '-' {
            if !prev_hyphen {
                out.push('-');
                prev_hyphen = true;
            }
        } else {
            out.push(ch);
            prev_hyphen = false;
        }
    }
    out.trim_matches('-').to_owned()
}

/// Converts a raw string into a safe vault slug preserving Unicode letters/digits,
/// underscores, and hyphens.
///
/// Mirrors `slugify` in `src/memory-vault.cjs`.
///
/// # Examples
///
/// ```
/// use t3_core::project::slugify;
///
/// assert_eq!(slugify("My Project / 测试!"), "My-Project-测试");
/// assert_eq!(slugify("   "), "project");
/// ```
#[must_use]
pub fn slugify(raw: &str) -> String {
    let trimmed = raw.trim_matches(is_js_whitespace);
    if trimmed.is_empty() {
        return "project".to_owned();
    }

    // Step 1: replace `/`, `\`, control chars 0x00..=0x1f and 0x7f with `-`.
    let mut step1 = String::with_capacity(trimmed.len());
    for ch in trimmed.chars() {
        let code = ch as u32;
        if ch == '/' || ch == '\\' || code <= 0x1f || code == 0x7f {
            step1.push('-');
        } else {
            step1.push(ch);
        }
    }

    // Step 2: replace whitespace runs with `-`.
    let mut step2 = String::with_capacity(step1.len());
    let mut in_ws = false;
    for ch in step1.chars() {
        if is_js_whitespace(ch) {
            if !in_ws {
                step2.push('-');
                in_ws = true;
            }
        } else {
            step2.push(ch);
            in_ws = false;
        }
    }

    // Step 3: collapse `-+` and strip leading/trailing `-`.
    let step3 = collapse_and_trim_hyphens(&step2);

    // Step 4: strip characters outside `[\p{L}\p{N}_-]`.
    let step4 = match slug_strip_regex() {
        Some(re) => re.replace_all(&step3, "").into_owned(),
        None => step3
            .chars()
            .filter(|c| c.is_alphanumeric() || *c == '_' || *c == '-')
            .collect(),
    };

    // Step 5: collapse `-+` and strip leading/trailing `-` again.
    let step5 = collapse_and_trim_hyphens(&step4);
    if step5.is_empty() {
        "project".to_owned()
    } else {
        step5
    }
}

/// Lexically normalizes a path without touching the filesystem (resolves `.` and `..`).
fn lexical_clean(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                if !out.pop() {
                    out.push(comp.as_os_str());
                }
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

/// Canonicalizes `project_root` via `realpath`, falling back to absolute lexical resolution.
///
/// Mirrors `normalizeProjectRoot` in `src/memory-vault.cjs`.
#[must_use]
pub fn normalize_project_root(project_root: &Path) -> PathBuf {
    if let Ok(real) = fs::canonicalize(project_root) {
        return real;
    }
    if project_root.is_absolute() {
        lexical_clean(project_root)
    } else if let Ok(cwd) = std::env::current_dir() {
        lexical_clean(&cwd.join(project_root))
    } else {
        lexical_clean(project_root)
    }
}

/// Derives the project vault slug from the basename of `project_root`.
///
/// Mirrors `slugFromProjectRoot` in `src/memory-vault.cjs`.
#[must_use]
pub fn slug_from_project_root(project_root: &Path) -> String {
    let resolved = normalize_project_root(project_root);
    let base = resolved
        .file_name()
        .and_then(|s| s.to_str())
        .filter(|s| !s.is_empty())
        .map_or_else(|| resolved.to_string_lossy().into_owned(), str::to_owned);
    slugify(&base)
}

/// Computes `sha256(normalize_project_root(project_root))`.
///
/// Mirrors `scopeHashFor` in `src/memory-vault.cjs`.
#[must_use]
pub fn scope_hash_for(project_root: &Path) -> String {
    let norm = normalize_project_root(project_root);
    sha256_hex(norm.to_string_lossy().as_bytes())
}

/// Pinned project directory binding that guards against directory swap / identity drift.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectBinding {
    canonical_root: PathBuf,
    dev: u64,
    ino: u64,
}

impl ProjectBinding {
    /// Binds to an existing directory, capturing its canonical path and `(dev, ino)`.
    #[cfg(unix)]
    pub fn bind(path: impl AsRef<Path>) -> T3Result<Self> {
        let canonical_root = fs::canonicalize(path.as_ref())?;
        let meta = fs::symlink_metadata(&canonical_root)?;
        if meta.file_type().is_symlink() {
            return Err(T3Error::SymlinkEscape {
                path: canonical_root,
            });
        }
        if !meta.file_type().is_dir() {
            return Err(T3Error::InvalidProjectScope(format!(
                "project root is not a directory: {}",
                canonical_root.display()
            )));
        }
        Ok(Self {
            canonical_root,
            dev: meta.dev(),
            ino: meta.ino(),
        })
    }

    /// Binds to an existing directory (non-Unix fallback without inode checks).
    #[cfg(not(unix))]
    pub fn bind(path: impl AsRef<Path>) -> T3Result<Self> {
        let canonical_root = fs::canonicalize(path.as_ref())?;
        let meta = fs::symlink_metadata(&canonical_root)?;
        if !meta.file_type().is_dir() {
            return Err(T3Error::InvalidProjectScope(format!(
                "project root is not a directory: {}",
                canonical_root.display()
            )));
        }
        Ok(Self {
            canonical_root,
            dev: 0,
            ino: 0,
        })
    }

    /// Returns the canonicalized bound project root.
    #[must_use]
    pub fn canonical_root(&self) -> &Path {
        &self.canonical_root
    }

    /// Returns the bound filesystem device ID.
    #[must_use]
    pub fn dev(&self) -> u64 {
        self.dev
    }

    /// Returns the bound directory inode number.
    #[must_use]
    pub fn ino(&self) -> u64 {
        self.ino
    }

    /// Verifies the bound directory has not been removed, replaced by a symlink,
    /// or swapped to a different `(dev, ino)` directory.
    #[cfg(unix)]
    pub fn verify_unchanged(&self) -> T3Result<()> {
        let meta = fs::symlink_metadata(&self.canonical_root).map_err(|err| {
            T3Error::InvalidProjectScope(format!(
                "bound project root unavailable ({}): {err}",
                self.canonical_root.display()
            ))
        })?;
        if meta.file_type().is_symlink() {
            return Err(T3Error::SymlinkEscape {
                path: self.canonical_root.clone(),
            });
        }
        if !meta.file_type().is_dir() {
            return Err(T3Error::InvalidProjectScope(format!(
                "bound project root is no longer a directory: {}",
                self.canonical_root.display()
            )));
        }
        if meta.dev() != self.dev || meta.ino() != self.ino {
            return Err(T3Error::InvalidProjectScope(format!(
                "project root identity drifted at {} (expected dev={}, ino={}, observed dev={}, ino={})",
                self.canonical_root.display(),
                self.dev,
                self.ino,
                meta.dev(),
                meta.ino()
            )));
        }
        Ok(())
    }

    /// Verifies the bound directory still exists as a non-symlink directory.
    #[cfg(not(unix))]
    pub fn verify_unchanged(&self) -> T3Result<()> {
        let meta = fs::symlink_metadata(&self.canonical_root).map_err(|err| {
            T3Error::InvalidProjectScope(format!(
                "bound project root unavailable ({}): {err}",
                self.canonical_root.display()
            ))
        })?;
        if !meta.file_type().is_dir() {
            return Err(T3Error::InvalidProjectScope(format!(
                "bound project root is no longer a directory: {}",
                self.canonical_root.display()
            )));
        }
        Ok(())
    }

    /// Resolves and verifies full Git worktree + canonical project path identity
    /// anchored to this binding.
    pub fn resolve_identity(&self) -> T3Result<VerifiedProjectIdentity> {
        self.verify_unchanged()?;
        VerifiedProjectIdentity::from_binding(self.clone())
    }
}

#[cfg(unix)]
fn dir_dev_ino(path: &Path, label: &str) -> T3Result<(u64, u64)> {
    let meta = fs::symlink_metadata(path).map_err(|err| {
        T3Error::InvalidProjectScope(format!("{label} unavailable ({}): {err}", path.display()))
    })?;
    if meta.file_type().is_symlink() {
        return Err(T3Error::SymlinkEscape {
            path: path.to_path_buf(),
        });
    }
    if !meta.file_type().is_dir() {
        return Err(T3Error::InvalidProjectScope(format!(
            "{label} is not a directory: {}",
            path.display()
        )));
    }
    Ok((meta.dev(), meta.ino()))
}

#[cfg(not(unix))]
fn dir_dev_ino(path: &Path, label: &str) -> T3Result<(u64, u64)> {
    let meta = fs::symlink_metadata(path).map_err(|err| {
        T3Error::InvalidProjectScope(format!("{label} unavailable ({}): {err}", path.display()))
    })?;
    if meta.file_type().is_symlink() {
        return Err(T3Error::SymlinkEscape {
            path: path.to_path_buf(),
        });
    }
    if !meta.file_type().is_dir() {
        return Err(T3Error::InvalidProjectScope(format!(
            "{label} is not a directory: {}",
            path.display()
        )));
    }
    Ok((0, 0))
}

#[cfg(unix)]
fn verify_dir_dev_ino(
    path: &Path,
    expected_dev: u64,
    expected_ino: u64,
    label: &str,
) -> T3Result<()> {
    let (dev, ino) = dir_dev_ino(path, label)?;
    if dev != expected_dev || ino != expected_ino {
        return Err(T3Error::InvalidProjectScope(format!(
            "{label} identity drifted at {} (expected dev={expected_dev}, ino={expected_ino}, observed dev={dev}, ino={ino})",
            path.display()
        )));
    }
    Ok(())
}

#[cfg(not(unix))]
fn verify_dir_dev_ino(
    path: &Path,
    _expected_dev: u64,
    _expected_ino: u64,
    label: &str,
) -> T3Result<()> {
    let _ = dir_dev_ino(path, label)?;
    Ok(())
}

/// Resolved Git repository / linked worktree context for a workspace directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorktreeContext {
    /// Canonical root of the primary repository (shared across linked worktrees).
    pub canonical_project_root: PathBuf,
    /// Root path of the active checkout/worktree.
    pub worktree_path: PathBuf,
    /// Stable inode+birthtime worktree identifier (`~<sha256>`).
    pub worktree_id: String,
    /// Linked worktree directory name (empty for main checkout or non-Git dir).
    pub worktree_name: String,
    /// Active branch name or detached HEAD commit (empty if unavailable).
    pub branch_name: String,
    /// `true` when this checkout is a linked Git worktree (`.git` is a `gitdir:` file).
    pub is_linked_worktree: bool,
    /// Vault slug derived from `canonical_project_root`.
    pub canonical_slug: String,
    /// Canonical Git metadata directory (`<common>/worktrees/<name>`, `<repo>/.git`, or `worktree_path`).
    pub git_dir: PathBuf,
    /// Pinned filesystem device ID of `git_dir` (`0` on non-Unix).
    pub git_dir_dev: u64,
    /// Pinned inode number of `git_dir` (`0` on non-Unix).
    pub git_dir_ino: u64,
    /// Pinned filesystem device ID of `canonical_project_root` (`0` on non-Unix).
    pub primary_root_dev: u64,
    /// Pinned inode number of `canonical_project_root` (`0` on non-Unix).
    pub primary_root_ino: u64,
}

impl WorktreeContext {
    /// Verifies that both the primary repository root and `git_dir` still exist as
    /// real non-symlink directories with identical `(dev, ino)` identities.
    pub fn verify_unchanged(&self) -> T3Result<()> {
        verify_dir_dev_ino(
            &self.canonical_project_root,
            self.primary_root_dev,
            self.primary_root_ino,
            "primary repository root",
        )?;
        verify_dir_dev_ino(
            &self.git_dir,
            self.git_dir_dev,
            self.git_dir_ino,
            "git metadata directory",
        )?;
        Ok(())
    }
}

/// Fully verified, inode-pinned project + Git worktree identity passed across
/// `t3-core`, `t3-memory`, and `t3-mcp` to avoid secondary path re-parsing drift.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifiedProjectIdentity {
    binding: ProjectBinding,
    worktree: WorktreeContext,
    canonical_project_path: PathBuf,
    canonical_slug: String,
    scope_hash: String,
}

impl VerifiedProjectIdentity {
    /// Binds to `path`, verifies bidirectional Git worktree registration, maps
    /// subprojects strictly inside the primary repository anchor, and captures
    /// `(dev, ino)` identities for drift detection.
    pub fn bind(path: impl AsRef<Path>) -> T3Result<Self> {
        let binding = ProjectBinding::bind(path)?;
        Self::from_binding(binding)
    }

    /// Builds a verified identity from an already-bound [`ProjectBinding`].
    pub fn from_binding(binding: ProjectBinding) -> T3Result<Self> {
        binding.verify_unchanged()?;
        let worktree = resolve_worktree_context(binding.canonical_root())?;
        let canonical_project_path = map_worktree_subpath(binding.canonical_root(), &worktree)?;
        let canonical_slug = slug_from_project_root(&canonical_project_path);
        let scope_hash = scope_hash_for(&canonical_project_path);

        let identity = Self {
            binding,
            worktree,
            canonical_project_path,
            canonical_slug,
            scope_hash,
        };
        identity.verify_unchanged()?;
        Ok(identity)
    }

    /// Re-verifies that the bound project root, primary repository root, and
    /// `git_dir` have not been swapped, removed, or replaced by symlinks.
    pub fn verify_unchanged(&self) -> T3Result<()> {
        self.binding.verify_unchanged()?;
        self.worktree.verify_unchanged()?;
        Ok(())
    }

    /// Returns the underlying inode-pinned [`ProjectBinding`].
    #[must_use]
    pub fn binding(&self) -> &ProjectBinding {
        &self.binding
    }

    /// Returns the verified [`WorktreeContext`] (including `git_dir` and primary root `(dev, ino)`).
    #[must_use]
    pub fn worktree(&self) -> &WorktreeContext {
        &self.worktree
    }

    /// Returns the canonicalized checkout/subproject root that was bound.
    #[must_use]
    pub fn canonical_root(&self) -> &Path {
        self.binding.canonical_root()
    }

    /// Returns the canonical project path mapped strictly inside the primary repository root.
    #[must_use]
    pub fn canonical_project_path(&self) -> &Path {
        &self.canonical_project_path
    }

    /// Returns the vault slug derived from `canonical_project_path`.
    #[must_use]
    pub fn canonical_slug(&self) -> &str {
        &self.canonical_slug
    }

    /// Returns the SHA-256 scope hash derived from `canonical_project_path`.
    #[must_use]
    pub fn scope_hash(&self) -> &str {
        &self.scope_hash
    }

    /// Returns the bound project directory's filesystem device ID.
    #[must_use]
    pub const fn dev(&self) -> u64 {
        self.binding.dev
    }

    /// Returns the bound project directory's inode number.
    #[must_use]
    pub const fn ino(&self) -> u64 {
        self.binding.ino
    }
}

/// Computes the stable worktree ID: `"~" + sha256("{real}\0{dev}\0{ino}\0{birthtime_ns}")`.
///
/// Mirrors `stableWorktreeId` in `src/memory-vault.cjs`.
#[cfg(unix)]
pub fn stable_worktree_id(git_dir: &Path) -> T3Result<String> {
    let real = fs::canonicalize(git_dir)?;
    let meta = fs::metadata(&real)?;
    if !meta.is_dir() {
        return Err(T3Error::InvalidProjectScope(
            "worktree identity unavailable".to_owned(),
        ));
    }
    let ino = meta.ino();
    if ino == 0 {
        return Err(T3Error::InvalidProjectScope(
            "worktree identity unavailable".to_owned(),
        ));
    }
    let birthtime_ns = meta
        .created()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map_or(0_u128, |d| d.as_nanos());
    if birthtime_ns == 0 {
        return Err(T3Error::InvalidProjectScope(
            "worktree identity unavailable".to_owned(),
        ));
    }
    let payload = format!(
        "{}\0{}\0{}\0{}",
        real.to_string_lossy(),
        meta.dev(),
        ino,
        birthtime_ns
    );
    Ok(format!("~{}", sha256_hex(payload.as_bytes())))
}

/// Fallback for non-Unix platforms where inode metadata is unavailable.
#[cfg(not(unix))]
pub fn stable_worktree_id(_git_dir: &Path) -> T3Result<String> {
    Err(T3Error::InvalidProjectScope(
        "worktree identity unavailable".to_owned(),
    ))
}

fn read_branch_from_head(git_dir: &Path) -> String {
    let Ok(bytes) = read_regular_limited(git_dir, Path::new("HEAD"), MAX_GIT_META_BYTES) else {
        return String::new();
    };
    let head = String::from_utf8_lossy(&bytes).trim().to_owned();
    if let Some(rest) = head.strip_prefix("ref:") {
        let trimmed = rest.trim();
        if let Some(branch) = trimmed.strip_prefix("refs/heads/") {
            return branch.trim().to_owned();
        }
        return String::new();
    }
    head
}

fn parse_gitdir_pointer(checkout_dir: &Path) -> Option<PathBuf> {
    let bytes = read_regular_limited(checkout_dir, Path::new(".git"), MAX_GIT_META_BYTES).ok()?;
    let text = String::from_utf8_lossy(&bytes);
    for line in text.lines() {
        if let Some(rest) = line.trim().strip_prefix("gitdir:") {
            let raw = rest.trim();
            if raw.is_empty() {
                return None;
            }
            let p = PathBuf::from(raw);
            return Some(if p.is_absolute() {
                lexical_clean(&p)
            } else {
                lexical_clean(&checkout_dir.join(p))
            });
        }
    }
    None
}

fn resolve_commondir(git_dir: &Path) -> Option<PathBuf> {
    if let Ok(bytes) = read_regular_limited(git_dir, Path::new("commondir"), MAX_GIT_META_BYTES) {
        let cd = String::from_utf8_lossy(&bytes).trim().to_owned();
        if !cd.is_empty() {
            let p = PathBuf::from(cd);
            let resolved = if p.is_absolute() {
                lexical_clean(&p)
            } else {
                lexical_clean(&git_dir.join(p))
            };
            if resolved.is_dir() {
                return Some(resolved);
            }
        }
    }
    let fallback = lexical_clean(&git_dir.join("../.."));
    if fallback.is_dir() {
        Some(fallback)
    } else {
        None
    }
}

fn verify_reverse_gitdir_registration(
    git_dir_real: &Path,
    checkout_root_real: &Path,
    checkout_git_file_meta: &fs::Metadata,
) -> T3Result<()> {
    let bytes = read_regular_limited(git_dir_real, Path::new("gitdir"), MAX_GIT_META_BYTES)
        .map_err(|_| {
            T3Error::InvalidProjectScope(
                "linked worktree missing reverse gitdir registration".to_owned(),
            )
        })?;
    let text = String::from_utf8_lossy(&bytes);
    let raw = text.trim();
    if raw.is_empty() || raw.contains('\n') || raw.contains('\r') || raw.contains('\0') {
        return Err(T3Error::InvalidProjectScope(
            "linked worktree reverse gitdir registration is invalid".to_owned(),
        ));
    }

    let p = PathBuf::from(raw);
    let back_path = if p.is_absolute() {
        lexical_clean(&p)
    } else {
        lexical_clean(&git_dir_real.join(p))
    };

    if back_path.file_name() != Some(OsStr::new(".git")) {
        return Err(T3Error::InvalidProjectScope(
            "linked worktree reverse gitdir does not target a .git file".to_owned(),
        ));
    }
    let Some(back_parent) = back_path.parent() else {
        return Err(T3Error::InvalidProjectScope(
            "linked worktree reverse gitdir has no parent directory".to_owned(),
        ));
    };
    let back_parent_real = fs::canonicalize(back_parent).map_err(|_| {
        T3Error::InvalidProjectScope("linked worktree reverse gitdir parent unavailable".to_owned())
    })?;
    if back_parent_real != checkout_root_real {
        return Err(T3Error::InvalidProjectScope(
            "linked worktree reverse gitdir registration mismatch".to_owned(),
        ));
    }

    let back_meta = fs::symlink_metadata(&back_path).map_err(|_| {
        T3Error::InvalidProjectScope("linked worktree reverse gitdir target missing".to_owned())
    })?;
    if back_meta.file_type().is_symlink() {
        return Err(T3Error::SymlinkEscape { path: back_path });
    }
    if !back_meta.file_type().is_file() {
        return Err(T3Error::InvalidProjectScope(
            "linked worktree reverse gitdir target is not a regular file".to_owned(),
        ));
    }

    #[cfg(unix)]
    if back_meta.dev() != checkout_git_file_meta.dev()
        || back_meta.ino() != checkout_git_file_meta.ino()
    {
        return Err(T3Error::InvalidProjectScope(
            "linked worktree reverse gitdir file identity mismatch".to_owned(),
        ));
    }
    #[cfg(not(unix))]
    let _ = checkout_git_file_meta;

    Ok(())
}

fn verify_worktree_under_commondir(
    git_dir_real: &Path,
    common_git_dir_real: &Path,
) -> T3Result<String> {
    // Confirm `common_git_dir_real` is a genuine Git metadata directory containing a regular HEAD.
    let _ = read_regular_limited(common_git_dir_real, Path::new("HEAD"), MAX_GIT_META_BYTES)
        .map_err(|_| {
            T3Error::InvalidProjectScope(
                "linked worktree commondir is missing a valid HEAD file".to_owned(),
            )
        })?;

    let worktrees_dir = common_git_dir_real.join("worktrees");
    let wt_dir_meta = fs::symlink_metadata(&worktrees_dir).map_err(|_| {
        T3Error::InvalidProjectScope(
            "linked worktree commondir/worktrees directory missing".to_owned(),
        )
    })?;
    if wt_dir_meta.file_type().is_symlink() {
        return Err(T3Error::SymlinkEscape {
            path: worktrees_dir,
        });
    }
    if !wt_dir_meta.file_type().is_dir() {
        return Err(T3Error::InvalidProjectScope(
            "linked worktree commondir/worktrees is not a directory".to_owned(),
        ));
    }
    let worktrees_real = fs::canonicalize(&worktrees_dir)?;
    if worktrees_real != worktrees_dir {
        return Err(T3Error::InvalidProjectScope(
            "linked worktree commondir/worktrees path is not canonical".to_owned(),
        ));
    }

    let rel = git_dir_real.strip_prefix(&worktrees_real).map_err(|_| {
        T3Error::InvalidProjectScope(
            "linked worktree gitdir is outside common_git_dir/worktrees".to_owned(),
        )
    })?;

    let mut comps = rel.components();
    match (comps.next(), comps.next()) {
        (Some(Component::Normal(name)), None) => Ok(name.to_string_lossy().into_owned()),
        _ => Err(T3Error::InvalidProjectScope(
            "linked worktree gitdir must be a direct child of common_git_dir/worktrees".to_owned(),
        )),
    }
}

/// Resolves repository and worktree context by walking upward from `cwd`.
///
/// For linked worktrees (`.git` file), enforces bidirectional Git registration:
/// 1. `git_dir` resolves strictly inside `<common_git_dir>/worktrees/<name>`;
/// 2. `<common_git_dir>` is a real directory containing a regular `HEAD` file;
/// 3. `<git_dir>/gitdir` points back to this checkout's `.git` file.
///
/// Mirrors `resolveWorktreeContext` in `src/memory-vault.cjs`.
pub fn resolve_worktree_context(cwd: &Path) -> T3Result<WorktreeContext> {
    if cwd.as_os_str().is_empty() {
        return Err(T3Error::InvalidProjectScope(
            "cwd must not be empty".to_owned(),
        ));
    }

    let worktree_path = normalize_project_root(cwd);
    let mut cur = worktree_path.clone();

    loop {
        let git_path = cur.join(".git");
        if let Ok(meta) = fs::symlink_metadata(&git_path) {
            if meta.file_type().is_symlink() {
                return Err(T3Error::SymlinkEscape { path: git_path });
            }

            if meta.file_type().is_dir() {
                let git_dir_real = fs::canonicalize(&git_path)?;
                let (git_dir_dev, git_dir_ino) = dir_dev_ino(&git_dir_real, "git directory")?;
                let canonical_project_root = fs::canonicalize(&cur)?;
                let (primary_root_dev, primary_root_ino) =
                    dir_dev_ino(&canonical_project_root, "primary repository root")?;
                let branch_name = read_branch_from_head(&git_dir_real);
                let worktree_id = stable_worktree_id(&git_dir_real)?;
                let canonical_slug = slug_from_project_root(&canonical_project_root);
                return Ok(WorktreeContext {
                    canonical_project_root,
                    worktree_path: cur,
                    worktree_id,
                    worktree_name: String::new(),
                    branch_name,
                    is_linked_worktree: false,
                    canonical_slug,
                    git_dir: git_dir_real,
                    git_dir_dev,
                    git_dir_ino,
                    primary_root_dev,
                    primary_root_ino,
                });
            }

            if meta.file_type().is_file() {
                let cur_real = fs::canonicalize(&cur)?;
                let git_dir_raw = parse_gitdir_pointer(&cur_real).ok_or_else(|| {
                    T3Error::InvalidProjectScope("worktree identity unavailable".to_owned())
                })?;
                let git_dir_real = fs::canonicalize(&git_dir_raw).map_err(|_| {
                    T3Error::InvalidProjectScope("worktree gitdir target unavailable".to_owned())
                })?;
                let (git_dir_dev, git_dir_ino) =
                    dir_dev_ino(&git_dir_real, "linked worktree gitdir")?;

                let common_git_dir_raw = resolve_commondir(&git_dir_real).ok_or_else(|| {
                    T3Error::InvalidProjectScope("worktree commondir unavailable".to_owned())
                })?;
                let common_git_dir_real = fs::canonicalize(&common_git_dir_raw).map_err(|_| {
                    T3Error::InvalidProjectScope("worktree commondir unavailable".to_owned())
                })?;
                let _ = dir_dev_ino(&common_git_dir_real, "worktree commondir")?;

                let worktree_name =
                    verify_worktree_under_commondir(&git_dir_real, &common_git_dir_real)?;
                verify_reverse_gitdir_registration(&git_dir_real, &cur_real, &meta)?;

                let canonical_root_raw = common_git_dir_real.parent().ok_or_else(|| {
                    T3Error::InvalidProjectScope("worktree parent root unavailable".to_owned())
                })?;
                let canonical_project_root =
                    fs::canonicalize(canonical_root_raw).map_err(|_| {
                        T3Error::InvalidProjectScope("worktree parent root unavailable".to_owned())
                    })?;
                let (primary_root_dev, primary_root_ino) =
                    dir_dev_ino(&canonical_project_root, "primary repository root")?;

                let branch_name = read_branch_from_head(&git_dir_real);
                let worktree_id = stable_worktree_id(&git_dir_real)?;
                let canonical_slug = slug_from_project_root(&canonical_project_root);
                return Ok(WorktreeContext {
                    canonical_project_root,
                    worktree_path: cur_real,
                    worktree_id,
                    worktree_name,
                    branch_name,
                    is_linked_worktree: true,
                    canonical_slug,
                    git_dir: git_dir_real,
                    git_dir_dev,
                    git_dir_ino,
                    primary_root_dev,
                    primary_root_ino,
                });
            }

            return Err(T3Error::InvalidProjectScope(format!(
                "unsupported .git entry type at {}",
                git_path.display()
            )));
        }

        let Some(parent) = cur.parent() else {
            break;
        };
        if parent == cur {
            break;
        }
        cur = parent.to_path_buf();
    }

    let worktree_real = fs::canonicalize(&worktree_path)?;
    let (dir_dev, dir_ino) = dir_dev_ino(&worktree_real, "project root")?;
    let worktree_id = stable_worktree_id(&worktree_real)?;
    let canonical_slug = slug_from_project_root(&worktree_real);
    Ok(WorktreeContext {
        canonical_project_root: worktree_real.clone(),
        worktree_path: worktree_real.clone(),
        worktree_id,
        worktree_name: String::new(),
        branch_name: String::new(),
        is_linked_worktree: false,
        canonical_slug,
        git_dir: worktree_real,
        git_dir_dev: dir_dev,
        git_dir_ino: dir_ino,
        primary_root_dev: dir_dev,
        primary_root_ino: dir_ino,
    })
}

fn map_relative_inside_anchor(anchor: &Path, relative: &Path) -> T3Result<PathBuf> {
    let canonical_anchor = fs::canonicalize(anchor)?;
    let _ = dir_dev_ino(&canonical_anchor, "primary repository root")?;

    if relative.as_os_str().is_empty() {
        return Ok(canonical_anchor);
    }

    let mut cur = canonical_anchor.clone();
    let mut exists_so_far = true;

    for comp in relative.components() {
        match comp {
            Component::CurDir => {}
            Component::Normal(seg) => {
                cur.push(seg);
                if exists_so_far {
                    match fs::symlink_metadata(&cur) {
                        Ok(meta) => {
                            if meta.file_type().is_symlink() {
                                let resolved = fs::canonicalize(&cur)
                                    .map_err(|_| T3Error::SymlinkEscape { path: cur.clone() })?;
                                if !resolved.starts_with(&canonical_anchor) {
                                    return Err(T3Error::SymlinkEscape { path: cur });
                                }
                                cur = resolved;
                            }
                        }
                        Err(err) if err.kind() == io::ErrorKind::NotFound => {
                            exists_so_far = false;
                        }
                        Err(err) => return Err(T3Error::Io(err)),
                    }
                }
            }
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(T3Error::PathOutsideRoot {
                    path: relative.to_path_buf(),
                    root: canonical_anchor,
                });
            }
        }
    }

    if exists_so_far {
        let final_real = fs::canonicalize(&cur)?;
        if !final_real.starts_with(&canonical_anchor) {
            return Err(T3Error::PathOutsideRoot {
                path: final_real,
                root: canonical_anchor,
            });
        }
        Ok(final_real)
    } else {
        let cleaned = lexical_clean(&cur);
        if !cleaned.starts_with(&canonical_anchor) {
            return Err(T3Error::PathOutsideRoot {
                path: cleaned,
                root: canonical_anchor,
            });
        }
        Ok(cleaned)
    }
}

fn map_worktree_subpath(input_normalized: &Path, ctx: &WorktreeContext) -> T3Result<PathBuf> {
    let worktree_root = normalize_project_root(&ctx.worktree_path);
    let relative = input_normalized.strip_prefix(&worktree_root).map_err(|_| {
        T3Error::InvalidProjectScope("invalid project/worktree identity".to_owned())
    })?;
    map_relative_inside_anchor(&ctx.canonical_project_root, relative)
}

/// Maps a checkout path (including nested subprojects inside linked worktrees)
/// to its canonical project path strictly within the primary repository root.
///
/// Rejects symlinks inside the primary repository that escape the primary anchor
/// (including missing subpaths underneath an escaping symlink ancestor).
///
/// Mirrors `canonicalProjectPath` in `src/memory-vault.cjs`.
pub fn canonical_project_path(project_root: &Path) -> T3Result<PathBuf> {
    let input = normalize_project_root(project_root);
    let ctx = resolve_worktree_context(&input)?;
    map_worktree_subpath(&input, &ctx)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct TestDir(PathBuf);

    impl TestDir {
        fn new(label: &str) -> Self {
            static COUNTER: AtomicUsize = AtomicUsize::new(0);
            let n = COUNTER.fetch_add(1, Ordering::Relaxed);
            let dir = std::env::temp_dir()
                .join(format!("t3-core-proj-{label}-{}-{n}", std::process::id()));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }
    }

    impl Drop for TestDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn module_constants_match_js_vault() {
        assert_eq!(
            MODULES,
            ["constraints", "architecture", "pitfalls", "topics"]
        );
        assert_eq!(module_file_name("constraints"), Some("constraints.md"));
        assert_eq!(module_header("constraints"), Some("# 📌 项目铁律与约束"));
        assert_eq!(module_default_kind("constraints"), Some("constraint"));
        assert_eq!(module_file_name("architecture"), Some("architecture.md"));
        assert_eq!(module_header("architecture"), Some("# 🏗️ 架构与核心决策"));
        assert_eq!(module_default_kind("architecture"), Some("decision"));
        assert_eq!(module_file_name("pitfalls"), Some("pitfalls.md"));
        assert_eq!(module_header("pitfalls"), Some("# 🪤 排障与踩坑经验"));
        assert_eq!(module_default_kind("pitfalls"), Some("pitfall"));
        assert_eq!(module_file_name("topics"), Some("topics.md"));
        assert_eq!(module_header("topics"), Some("# 📚 模块专题与交接"));
        assert_eq!(module_default_kind("topics"), Some("topic"));
        assert_eq!(module_meta("unknown"), None);
    }

    #[test]
    fn slugify_and_content_hash_match_js_semantics() {
        assert_eq!(slugify(""), "project");
        assert_eq!(slugify("   \t\n "), "project");
        assert_eq!(slugify("!!!@@@###"), "project");
        assert_eq!(slugify("t3-hub"), "t3-hub");
        assert_eq!(slugify("  My_Repo / 中文测试! "), "My_Repo-中文测试");
        assert_eq!(slugify("a/b\\c\x01d"), "a-b-c-d");
        assert_eq!(slugify("--hello---world--"), "hello-world");

        // SHA-256("hello world") == b94d27b9934d3e08a52e52d7da7dabfac484efe37a5380ee9088f7ace2efcde9
        assert_eq!(
            content_hash_for("  hello\n\t  world  "),
            "b94d27b9934d3e08a52e52d7da7dabfac484efe37a5380ee9088f7ace2efcde9"
        );
    }

    #[test]
    fn project_binding_detects_directory_replacement_drift() {
        let parent = TestDir::new("bind-drift");
        let target = parent.0.join("workspace");
        fs::create_dir(&target).unwrap();

        let binding = ProjectBinding::bind(&target).unwrap();
        binding.verify_unchanged().unwrap();

        // Swap out the directory with a brand-new directory at the same path.
        fs::remove_dir(&target).unwrap();
        fs::create_dir(&target).unwrap();

        let err = binding.verify_unchanged();
        assert!(matches!(err, Err(T3Error::InvalidProjectScope(_))));
    }

    #[test]
    fn resolves_primary_and_linked_worktree_contexts() {
        let base = TestDir::new("worktree");
        let primary = base.0.join("my-repo");
        let primary_git = primary.join(".git");
        let linked_gitdir = primary_git.join("worktrees/feat-rust");
        let linked_wt = base.0.join("wt-feat-rust");
        let linked_sub = linked_wt.join("packages/subapp");

        fs::create_dir_all(&linked_gitdir).unwrap();
        fs::create_dir_all(&linked_sub).unwrap();
        fs::create_dir_all(primary.join("packages/subapp")).unwrap();

        fs::write(primary_git.join("HEAD"), "ref: refs/heads/main\n").unwrap();
        fs::write(linked_gitdir.join("HEAD"), "ref: refs/heads/feat/rust\n").unwrap();
        fs::write(linked_gitdir.join("commondir"), "../..\n").unwrap();
        fs::write(
            linked_gitdir.join("gitdir"),
            format!("{}\n", linked_wt.join(".git").display()),
        )
        .unwrap();
        fs::write(
            linked_wt.join(".git"),
            format!("gitdir: {}\n", linked_gitdir.display()),
        )
        .unwrap();

        let primary_ctx = resolve_worktree_context(&primary).unwrap();
        assert!(!primary_ctx.is_linked_worktree);
        assert_eq!(primary_ctx.branch_name, "main");
        assert_eq!(primary_ctx.canonical_slug, "my-repo");
        assert!(primary_ctx.worktree_id.starts_with('~'));
        assert_eq!(primary_ctx.worktree_id.len(), 65);
        primary_ctx.verify_unchanged().unwrap();

        let linked_ctx = resolve_worktree_context(&linked_sub).unwrap();
        assert!(linked_ctx.is_linked_worktree);
        assert_eq!(linked_ctx.branch_name, "feat/rust");
        assert_eq!(linked_ctx.worktree_name, "feat-rust");
        assert_eq!(
            linked_ctx.canonical_project_root,
            fs::canonicalize(&primary).unwrap()
        );
        assert_eq!(
            linked_ctx.worktree_path,
            fs::canonicalize(&linked_wt).unwrap()
        );
        assert_eq!(
            linked_ctx.git_dir,
            fs::canonicalize(&linked_gitdir).unwrap()
        );
        assert_eq!(linked_ctx.canonical_slug, "my-repo");
        assert_ne!(linked_ctx.worktree_id, primary_ctx.worktree_id);
        linked_ctx.verify_unchanged().unwrap();

        // Nested subproject in linked worktree maps to corresponding nested path in primary repo.
        let canon_sub = canonical_project_path(&linked_sub).unwrap();
        assert_eq!(
            canon_sub,
            fs::canonicalize(primary.join("packages/subapp")).unwrap()
        );

        // VerifiedProjectIdentity captures and validates binding + worktree + subproject mapping.
        let identity = VerifiedProjectIdentity::bind(&linked_sub).unwrap();
        assert_eq!(identity.canonical_project_path(), canon_sub.as_path());
        assert_eq!(identity.canonical_slug(), "subapp");
        assert!(identity.worktree().is_linked_worktree);
        identity.verify_unchanged().unwrap();

        // Missing subproject in primary repo still maps lexically inside primary anchor.
        let wt_only_sub = linked_wt.join("packages/wt-only-pkg");
        fs::create_dir_all(&wt_only_sub).unwrap();
        let canon_wt_only = canonical_project_path(&wt_only_sub).unwrap();
        assert_eq!(
            canon_wt_only,
            fs::canonicalize(&primary)
                .unwrap()
                .join("packages/wt-only-pkg")
        );
    }

    #[test]
    fn rejects_spoofed_linked_worktree_without_reverse_gitdir_registration() {
        let base = TestDir::new("spoof-wt");
        let primary = base.0.join("victim-repo");
        let primary_git = primary.join(".git");
        let real_wt_gitdir = primary_git.join("worktrees/legit");
        let legit_wt = base.0.join("legit-wt");
        let attacker_wt = base.0.join("attacker-wt");

        fs::create_dir_all(&real_wt_gitdir).unwrap();
        fs::create_dir_all(&legit_wt).unwrap();
        fs::create_dir_all(&attacker_wt).unwrap();

        fs::write(primary_git.join("HEAD"), "ref: refs/heads/main\n").unwrap();
        fs::write(real_wt_gitdir.join("HEAD"), "ref: refs/heads/feat\n").unwrap();
        fs::write(real_wt_gitdir.join("commondir"), "../..\n").unwrap();
        // Case 1: missing reverse `gitdir` file altogether.
        fs::write(
            attacker_wt.join(".git"),
            format!("gitdir: {}\n", real_wt_gitdir.display()),
        )
        .unwrap();

        let err_missing = resolve_worktree_context(&attacker_wt);
        assert!(matches!(err_missing, Err(T3Error::InvalidProjectScope(_))));

        // Case 2: reverse `gitdir` points to `legit_wt/.git`, NOT `attacker_wt/.git`.
        fs::write(
            legit_wt.join(".git"),
            format!("gitdir: {}\n", real_wt_gitdir.display()),
        )
        .unwrap();
        fs::write(
            real_wt_gitdir.join("gitdir"),
            format!("{}\n", legit_wt.join(".git").display()),
        )
        .unwrap();

        let err_mismatch = resolve_worktree_context(&attacker_wt);
        assert!(matches!(err_mismatch, Err(T3Error::InvalidProjectScope(_))));

        // Case 3: `gitdir:` points outside `common_git_dir/worktrees/<name>`.
        let rogue_dir = base.0.join("rogue-gitdir");
        fs::create_dir_all(&rogue_dir).unwrap();
        fs::write(rogue_dir.join("HEAD"), "ref: refs/heads/evil\n").unwrap();
        fs::write(
            rogue_dir.join("commondir"),
            format!("{}\n", primary_git.display()),
        )
        .unwrap();
        fs::write(
            rogue_dir.join("gitdir"),
            format!("{}\n", attacker_wt.join(".git").display()),
        )
        .unwrap();
        fs::write(
            attacker_wt.join(".git"),
            format!("gitdir: {}\n", rogue_dir.display()),
        )
        .unwrap();
        let err_outside = resolve_worktree_context(&attacker_wt);
        assert!(matches!(err_outside, Err(T3Error::InvalidProjectScope(_))));

        // Legitimate worktree still passes.
        let ok = resolve_worktree_context(&legit_wt).unwrap();
        assert!(ok.is_linked_worktree);
    }

    #[cfg(unix)]
    #[test]
    fn rejects_linked_worktree_subpath_escaping_primary_via_symlink() {
        use std::os::unix::fs::symlink;

        let base = TestDir::new("wt-sub-escape");
        let primary = base.0.join("primary-repo");
        let primary_git = primary.join(".git");
        let wt_gitdir = primary_git.join("worktrees/feat-x");
        let linked_wt = base.0.join("wt-feat-x");
        let outside = TestDir::new("wt-outside-target");

        fs::create_dir_all(&wt_gitdir).unwrap();
        fs::create_dir_all(primary.join("packages")).unwrap();
        fs::create_dir_all(linked_wt.join("packages/escaped/nested")).unwrap();

        fs::write(primary_git.join("HEAD"), "ref: refs/heads/main\n").unwrap();
        fs::write(wt_gitdir.join("HEAD"), "ref: refs/heads/feat/x\n").unwrap();
        fs::write(wt_gitdir.join("commondir"), "../..\n").unwrap();
        fs::write(
            wt_gitdir.join("gitdir"),
            format!("{}\n", linked_wt.join(".git").display()),
        )
        .unwrap();
        fs::write(
            linked_wt.join(".git"),
            format!("gitdir: {}\n", wt_gitdir.display()),
        )
        .unwrap();

        // Plant a symlink inside primary repo pointing outside the repository root.
        symlink(&outside.0, primary.join("packages/escaped")).unwrap();

        // Direct escaped directory must be rejected.
        let err_direct = canonical_project_path(&linked_wt.join("packages/escaped"));
        assert!(matches!(err_direct, Err(T3Error::SymlinkEscape { .. })));

        // Non-existent nested child beneath the escaping symlink ancestor must ALSO be rejected.
        let err_nested = canonical_project_path(&linked_wt.join("packages/escaped/nested"));
        assert!(matches!(err_nested, Err(T3Error::SymlinkEscape { .. })));

        // VerifiedProjectIdentity::bind must also reject it.
        let err_id = VerifiedProjectIdentity::bind(linked_wt.join("packages/escaped/nested"));
        assert!(matches!(err_id, Err(T3Error::SymlinkEscape { .. })));
    }

    #[cfg(unix)]
    #[test]
    fn verified_identity_detects_git_dir_swap_drift() {
        let base = TestDir::new("id-gitdir-drift");
        let repo = base.0.join("repo");
        let git_dir = repo.join(".git");
        fs::create_dir_all(&git_dir).unwrap();
        fs::write(git_dir.join("HEAD"), "ref: refs/heads/main\n").unwrap();

        let id = VerifiedProjectIdentity::bind(&repo).unwrap();
        id.verify_unchanged().unwrap();

        // Replace `.git` with a brand-new directory (new inode) at the same path.
        fs::remove_dir_all(&git_dir).unwrap();
        fs::create_dir(&git_dir).unwrap();
        fs::write(git_dir.join("HEAD"), "ref: refs/heads/main\n").unwrap();

        let err = id.verify_unchanged();
        assert!(matches!(err, Err(T3Error::InvalidProjectScope(_))));
    }

    #[test]
    fn non_git_directory_resolves_to_self_context() {
        let dir = TestDir::new("non-git");
        let ctx = resolve_worktree_context(&dir.0).unwrap();
        let expected = fs::canonicalize(&dir.0).unwrap();
        assert!(!ctx.is_linked_worktree);
        assert_eq!(ctx.canonical_project_root, expected);
        assert_eq!(ctx.worktree_path, expected);
        assert_eq!(ctx.branch_name, "");
        assert!(ctx.worktree_id.starts_with('~'));
        assert_eq!(ctx.worktree_id.len(), 65);
    }

    #[cfg(unix)]
    #[test]
    fn stable_worktree_id_matches_inode_birthtime_sha256_formula() {
        let dir = TestDir::new("wt-formula");
        let real = fs::canonicalize(&dir.0).unwrap();
        let meta = fs::metadata(&real).unwrap();
        let btime_ns = meta
            .created()
            .unwrap()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let expected = format!(
            "~{}",
            sha256_hex(
                format!(
                    "{}\0{}\0{}\0{}",
                    real.to_string_lossy(),
                    meta.dev(),
                    meta.ino(),
                    btime_ns
                )
                .as_bytes()
            )
        );
        assert_eq!(stable_worktree_id(&dir.0).unwrap(), expected);
    }
}
