use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde_json::Value;
use t3_core::{SafePathGuard, T3Error, T3Result};

use super::artifact_identity::{
    VerifiedArtifactTarget, capture_artifact_identity, is_dangerous_executable, is_strictly_inside,
    meta_dev_ino, meta_unix_mode, validate_artifact_request,
};
use super::board::TaskBoard;
use super::lock::MAX_ARTIFACT_PREVIEW_BYTES;
use super::parse::metadata_mtime_iso;
use super::types::{
    ArtifactAccessRequest, ArtifactAccessResponse, ArtifactOperation, BoardArtifact, BoardQuery,
};

/// Tie the observed metadata to both the pinned directory and the verified leaf.
pub(super) fn listed_artifact(
    guard: &SafePathGuard,
    root: &Path,
    target: &Path,
    anchor: Option<&Path>,
) -> Option<BoardArtifact> {
    let identity = capture_artifact_identity(root, target, anchor).ok()?;
    let root_entry = identity.entries.iter().find(|e| e.path == root)?;
    let leaf = identity.entries.last()?;
    if (root_entry.dev, root_entry.ino) != (guard.dev(), guard.ino()) {
        return None;
    }
    let meta = fs::symlink_metadata(target).ok()?;
    if (!meta.is_file() && !meta.is_dir()) || meta_dev_ino(&meta) != (leaf.dev, leaf.ino) {
        return None;
    }
    Some(BoardArtifact {
        name: target.file_name()?.to_str()?.to_owned(),
        path: target.to_str()?.to_owned(),
        summary: String::new(),
        updated_at: metadata_mtime_iso(&meta),
        size_bytes: meta.is_file().then_some(meta.len()),
        is_directory: meta.is_dir(),
        ext: target
            .extension()
            .and_then(|s| s.to_str())
            .map(|e| format!(".{}", e.to_ascii_lowercase()))
            .unwrap_or_default(),
        access_identity: Some(identity),
    })
}

/// Safe artifact reader/previewer enforcing root containment, symlink/inode pinning,
/// Markdown size bounds, and executable safe-degradation.
#[derive(Debug, Clone)]
pub struct ArtifactAccessService {
    home_dir: PathBuf,
    allowed_roots: Vec<PathBuf>,
    verify_board: Option<TaskBoard>,
    opener: Arc<dyn crate::artifact_open::ArtifactOpener>,
}

impl ArtifactAccessService {
    /// Creates an artifact access service anchored at `home_dir` with default
    /// Antigravity brain roots (`~/.t3/userdata/providers/antigravity` and
    /// `~/.gemini/antigravity/brain`).
    #[must_use]
    pub fn new(home_dir: impl AsRef<Path>, extra_allowed_roots: Vec<PathBuf>) -> Self {
        let home = home_dir.as_ref().to_path_buf();
        let mut allowed_roots = vec![
            home.join(".t3")
                .join("userdata")
                .join("providers")
                .join("antigravity"),
            home.join(".gemini").join("antigravity").join("brain"),
        ];
        allowed_roots.extend(extra_allowed_roots);
        Self {
            home_dir: home,
            allowed_roots,
            verify_board: None,
            opener: Arc::new(crate::artifact_open::SystemArtifactOpener),
        }
    }

    /// Attaches a [`TaskBoard`] to additionally enforce SQLite ownership and
    /// board snapshot listing membership (matching `createArtifactAccess` in Node).
    #[must_use]
    pub fn with_board(mut self, board: TaskBoard) -> Self {
        self.verify_board = Some(board);
        self
    }

    /// Overrides the desktop [`crate::artifact_open::ArtifactOpener`] (used in unit tests).
    #[must_use]
    pub fn with_opener(mut self, opener: Arc<dyn crate::artifact_open::ArtifactOpener>) -> Self {
        self.opener = opener;
        self
    }

    /// Convenience wrapper that performs a strict Markdown preview (`operation = Preview`).
    pub fn preview_artifact(
        &self,
        path: impl Into<String>,
        project_root: impl Into<String>,
        thread_id: impl Into<String>,
    ) -> T3Result<ArtifactAccessResponse> {
        self.read_artifact(&ArtifactAccessRequest {
            path: path.into(),
            project_root: project_root.into(),
            thread_id: thread_id.into(),
            operation: ArtifactOperation::Preview,
        })
    }

    fn verify_artifact_target(
        &self,
        req: &ArtifactAccessRequest,
    ) -> T3Result<VerifiedArtifactTarget> {
        validate_artifact_request(req)?;

        let target = PathBuf::from(&req.path);
        if target.iter().any(|seg| seg.eq_ignore_ascii_case(".git")) {
            return Err(T3Error::InvalidProjectScope(
                "不可访问 Git 元数据".to_owned(),
            ));
        }
        let allowed = self
            .allowed_roots
            .iter()
            .find(|root| is_strictly_inside(root, &target));
        // A request cannot grant access to its own projectRoot. Require SQLite
        // ownership and a fresh listing before probing any workspace path.
        let listed = if let Some(board) = &self.verify_board {
            let ownership = board.verify_artifact_scope(&req.project_root, &req.thread_id);
            if !ownership.ok {
                return Err(T3Error::InvalidProjectScope(
                    if ownership.reason == Some("mismatch") {
                        "产物不属于当前会话或项目，请刷新后重试".to_owned()
                    } else {
                        "暂无法核实当前会话与项目的归属，请稍后刷新重试".to_owned()
                    },
                ));
            }
            let snap = board.board_get(&BoardQuery {
                thread_id: Some(req.thread_id.clone()),
                project_root: Some(req.project_root.clone()),
                strict_thread_match: true,
                exclude_subagent_inference: true,
            })?;
            let listed_id = snap
                .artifacts
                .into_iter()
                .find(|item| Path::new(&item.path) == target)
                .and_then(|item| item.access_identity)
                .filter(|id| {
                    id.root == Path::new(&req.project_root)
                        || allowed.is_some_and(|base| id.root.starts_with(base))
                })
                .ok_or_else(|| {
                    T3Error::InvalidProjectScope(
                        "产物不属于当前会话或项目，请刷新后重试".to_owned(),
                    )
                })?;
            Some(listed_id)
        } else {
            None
        };
        let Some(trusted_root) = listed.as_ref().map(|id| &id.root).or(allowed).cloned() else {
            return Err(T3Error::PathOutsideRoot {
                path: target,
                root: self.home_dir.clone(),
            });
        };
        let anchor = trusted_root
            .starts_with(&self.home_dir)
            .then(|| self.home_dir.clone());
        let identity = capture_artifact_identity(&trusted_root, &target, anchor.as_deref())?;
        if listed.as_ref().is_some_and(|id| *id != identity) {
            return Err(T3Error::Other(
                "产物会话或文件实体已变化，请刷新产物列表后重试".to_owned(),
            ));
        }

        let Some(leaf) = identity.entries.last() else {
            return Err(T3Error::Other("empty artifact identity chain".to_owned()));
        };

        let lstat_meta = fs::symlink_metadata(&target)?;
        let (dev, ino) = meta_dev_ino(&lstat_meta);
        if lstat_meta.file_type().is_symlink() || dev != leaf.dev || ino != leaf.ino {
            return Err(T3Error::Other(
                "产物文件实体已变化，请刷新后重试".to_owned(),
            ));
        }

        let ext_lower = target
            .extension()
            .and_then(|e| e.to_str())
            .map(|e| format!(".{}", e.to_ascii_lowercase()))
            .unwrap_or_default();
        let is_dir = lstat_meta.is_dir();
        let unix_mode = meta_unix_mode(&lstat_meta);
        let is_exec = is_dangerous_executable(&target, unix_mode, is_dir);

        Ok(VerifiedArtifactTarget {
            target,
            trusted_root,
            anchor,
            leaf_dev: leaf.dev,
            leaf_ino: leaf.ino,
            identity,
            ext_lower,
            is_dir,
            is_exec,
        })
    }

    fn revalidate_before_open(&self, verified: &VerifiedArtifactTarget) -> T3Result<()> {
        let refreshed = capture_artifact_identity(
            &verified.trusted_root,
            &verified.target,
            verified.anchor.as_deref(),
        )?;
        if refreshed != verified.identity {
            return Err(T3Error::Other(
                "产物会话或文件实体已变化，请刷新产物列表后重试".to_owned(),
            ));
        }
        Ok(())
    }

    /// Lists trusted applications able to open the verified artifact (`artifact:listApps`).
    pub fn list_apps(
        &self,
        req: &ArtifactAccessRequest,
    ) -> T3Result<crate::artifact_open::ArtifactAppsResponse> {
        let verified = self.verify_artifact_target(req)?;
        self.revalidate_before_open(&verified)?;
        let apps = self
            .opener
            .list_apps(&verified.target, verified.is_dir, &self.home_dir)?;
        Ok(crate::artifact_open::ArtifactAppsResponse {
            ok: true,
            kind: "apps".to_owned(),
            path: req.path.clone(),
            is_executable: verified.is_exec,
            apps,
        })
    }

    /// Opens a verified artifact with its system default handler (`artifact:openDefault`),
    /// safely degrading directories and dangerous executables to Finder / TextEdit.
    pub fn open_default(&self, req: &ArtifactAccessRequest) -> T3Result<ArtifactAccessResponse> {
        let verified = self.verify_artifact_target(req)?;
        self.revalidate_before_open(&verified)?;
        let name = verified
            .target
            .file_name()
            .map(|n| n.to_string_lossy().into_owned());

        if verified.is_dir {
            self.opener.reveal(&verified.target)?;
            return Ok(ArtifactAccessResponse {
                ok: true,
                kind: "revealed".to_owned(),
                path: req.path.clone(),
                name,
                content: None,
                reason: Some("directory".to_owned()),
                opened_with: Some("Finder".to_owned()),
                app_path: None,
                app_name: None,
            });
        }

        if verified.is_exec {
            let text_edit = crate::artifact_open::validate_allowed_app_path(
                "/System/Applications/TextEdit.app",
                &self.home_dir,
            );
            let degrade_to_editor =
                !matches!(verified.ext_lower.as_str(), ".app" | ".dmg" | ".pkg");
            if degrade_to_editor && let Some(editor_path) = text_edit {
                self.opener.open_with(&verified.target, &editor_path)?;
                return Ok(ArtifactAccessResponse {
                    ok: true,
                    kind: "safe-degraded".to_owned(),
                    path: req.path.clone(),
                    name,
                    content: None,
                    reason: Some("executable_guard".to_owned()),
                    opened_with: Some("TextEdit".to_owned()),
                    app_path: None,
                    app_name: None,
                });
            }
            self.opener.reveal(&verified.target)?;
            return Ok(ArtifactAccessResponse {
                ok: true,
                kind: "safe-degraded".to_owned(),
                path: req.path.clone(),
                name,
                content: None,
                reason: Some("executable_guard".to_owned()),
                opened_with: Some("Finder".to_owned()),
                app_path: None,
                app_name: None,
            });
        }

        self.opener.open_default(&verified.target)?;
        Ok(ArtifactAccessResponse {
            ok: true,
            kind: "opened".to_owned(),
            path: req.path.clone(),
            name,
            content: None,
            reason: None,
            opened_with: None,
            app_path: None,
            app_name: None,
        })
    }

    /// Opens a verified artifact with an explicitly validated `.app` bundle (`artifact:openWith`).
    pub fn open_with(
        &self,
        req: &ArtifactAccessRequest,
        app_path: Option<&str>,
        choose_app: bool,
    ) -> T3Result<ArtifactAccessResponse> {
        let verified = self.verify_artifact_target(req)?;
        if verified.is_exec {
            return Err(T3Error::InvalidProjectScope(
                "不可用指定应用执行危险产物".to_owned(),
            ));
        }
        let name = verified
            .target
            .file_name()
            .map(|n| n.to_string_lossy().into_owned());

        let resolved_app = if choose_app {
            let Some(chosen) = self.opener.choose_app(&self.home_dir)? else {
                return Ok(ArtifactAccessResponse {
                    ok: true,
                    kind: "cancelled".to_owned(),
                    path: req.path.clone(),
                    name,
                    content: None,
                    reason: None,
                    opened_with: None,
                    app_path: None,
                    app_name: None,
                });
            };
            let chosen_str = chosen.to_string_lossy();
            crate::artifact_open::validate_allowed_app_path(&chosen_str, &self.home_dir)
                .ok_or_else(|| {
                    T3Error::InvalidProjectScope("所选应用路径无效或不在可信应用目录".to_owned())
                })?
        } else {
            let raw = app_path.unwrap_or("").trim();
            crate::artifact_open::validate_allowed_app_path(raw, &self.home_dir).ok_or_else(
                || T3Error::InvalidProjectScope("所选应用路径无效或不在可信应用目录".to_owned()),
            )?
        };

        self.revalidate_before_open(&verified)?;
        self.opener.open_with(&verified.target, &resolved_app)?;
        let app_name = resolved_app
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_default();
        Ok(ArtifactAccessResponse {
            ok: true,
            kind: "opened-with".to_owned(),
            path: req.path.clone(),
            name,
            content: None,
            reason: None,
            opened_with: None,
            app_path: Some(resolved_app.to_string_lossy().into_owned()),
            app_name: Some(app_name),
        })
    }

    /// Executes a full `board:openArtifact` action, dispatching Markdown preview,
    /// Finder reveal, default open, app listing, or open-with through [`Self::opener`].
    pub fn open_artifact(
        &self,
        req: &ArtifactAccessRequest,
        app_path: Option<&str>,
        choose_app: bool,
    ) -> T3Result<Value> {
        match req.operation {
            ArtifactOperation::ListApps => {
                let res = self.list_apps(req)?;
                serde_json::to_value(res)
                    .map_err(|e| T3Error::Protocol(format!("serialize apps response failed: {e}")))
            }
            ArtifactOperation::OpenDefault => {
                let res = self.open_default(req)?;
                serde_json::to_value(res).map_err(|e| {
                    T3Error::Protocol(format!("serialize openDefault response failed: {e}"))
                })
            }
            ArtifactOperation::OpenWith => {
                let res = self.open_with(req, app_path, choose_app)?;
                serde_json::to_value(res).map_err(|e| {
                    T3Error::Protocol(format!("serialize openWith response failed: {e}"))
                })
            }
            ArtifactOperation::Preview => {
                let res = self.read_artifact(req)?;
                serde_json::to_value(res).map_err(|e| {
                    T3Error::Protocol(format!("serialize preview response failed: {e}"))
                })
            }
            ArtifactOperation::Reveal | ArtifactOperation::Folder | ArtifactOperation::Open => {
                let verified = self.verify_artifact_target(req)?;
                if req.operation == ArtifactOperation::Open
                    && !verified.is_dir
                    && !verified.is_exec
                    && verified.ext_lower == ".md"
                {
                    let res = self.read_artifact(&ArtifactAccessRequest {
                        path: req.path.clone(),
                        project_root: req.project_root.clone(),
                        thread_id: req.thread_id.clone(),
                        operation: ArtifactOperation::Preview,
                    })?;
                    return serde_json::to_value(res).map_err(|e| {
                        T3Error::Protocol(format!("serialize markdown response failed: {e}"))
                    });
                }
                self.revalidate_before_open(&verified)?;
                self.opener.reveal(&verified.target)?;
                let res = ArtifactAccessResponse {
                    ok: true,
                    kind: "revealed".to_owned(),
                    path: req.path.clone(),
                    name: verified
                        .target
                        .file_name()
                        .map(|n| n.to_string_lossy().into_owned()),
                    content: None,
                    reason: None,
                    opened_with: None,
                    app_path: None,
                    app_name: None,
                };
                serde_json::to_value(res).map_err(|e| {
                    T3Error::Protocol(format!("serialize reveal response failed: {e}"))
                })
            }
        }
    }

    /// Safely reads, previews, or evaluates desktop-opening disposition for an artifact
    /// (side-effect-free; use [`Self::open_artifact`]/[`Self::open_default`]/[`Self::open_with`]
    /// to invoke the desktop opener).
    pub fn read_artifact(&self, req: &ArtifactAccessRequest) -> T3Result<ArtifactAccessResponse> {
        let verified = self.verify_artifact_target(req)?;
        let target = verified.target;
        let trusted_root = verified.trusted_root;
        let anchor = verified.anchor;
        let identity = verified.identity;
        let leaf_dev = verified.leaf_dev;
        let leaf_ino = verified.leaf_ino;
        let ext_lower = verified.ext_lower;
        let is_dir = verified.is_dir;
        let is_exec = verified.is_exec;

        if req.operation == ArtifactOperation::Preview && (is_dir || ext_lower != ".md") {
            return Err(T3Error::Protocol("只可预览 Markdown 文件".to_owned()));
        }

        if req.operation == ArtifactOperation::OpenDefault || is_exec {
            if is_dir {
                return Ok(ArtifactAccessResponse {
                    ok: true,
                    kind: "revealed".to_owned(),
                    path: req.path.clone(),
                    name: target.file_name().map(|n| n.to_string_lossy().into_owned()),
                    content: None,
                    reason: Some("directory".to_owned()),
                    opened_with: Some("Finder".to_owned()),
                    app_path: None,
                    app_name: None,
                });
            }
            if is_exec {
                let degrade_to_editor =
                    ext_lower != ".app" && ext_lower != ".dmg" && ext_lower != ".pkg";
                return Ok(ArtifactAccessResponse {
                    ok: true,
                    kind: "safe-degraded".to_owned(),
                    path: req.path.clone(),
                    name: target.file_name().map(|n| n.to_string_lossy().into_owned()),
                    content: None,
                    reason: Some("executable_guard".to_owned()),
                    opened_with: Some(if degrade_to_editor {
                        "TextEdit".to_owned()
                    } else {
                        "Finder".to_owned()
                    }),
                    app_path: None,
                    app_name: None,
                });
            }
            if req.operation == ArtifactOperation::OpenDefault {
                return Ok(ArtifactAccessResponse {
                    ok: true,
                    kind: "opened".to_owned(),
                    path: req.path.clone(),
                    name: target.file_name().map(|n| n.to_string_lossy().into_owned()),
                    content: None,
                    reason: None,
                    opened_with: None,
                    app_path: None,
                    app_name: None,
                });
            }
        }

        if is_dir
            || matches!(
                req.operation,
                ArtifactOperation::Folder | ArtifactOperation::Reveal
            )
            || ext_lower != ".md"
        {
            return Ok(ArtifactAccessResponse {
                ok: true,
                kind: "revealed".to_owned(),
                path: req.path.clone(),
                name: target.file_name().map(|n| n.to_string_lossy().into_owned()),
                content: None,
                reason: None,
                opened_with: None,
                app_path: None,
                app_name: None,
            });
        }

        // Open via SafePathGuard anchored at trusted_root (`O_NOFOLLOW`) and verify `(dev, ino)` on fstat.
        let guard = SafePathGuard::open_existing_dir_no_follow(&trusted_root)?;
        let file = guard.open_regular_nofollow(&target)?;
        let fstat_meta = file.metadata()?;
        let (fdev, fino) = meta_dev_ino(&fstat_meta);
        if !fstat_meta.is_file() || fdev != leaf_dev || fino != leaf_ino {
            return Err(T3Error::Other(
                "产物文件实体已变化，请刷新后重试".to_owned(),
            ));
        }
        if fstat_meta.len() > MAX_ARTIFACT_PREVIEW_BYTES {
            return Err(T3Error::FileTooLarge {
                path: target,
                actual: fstat_meta.len(),
                limit: MAX_ARTIFACT_PREVIEW_BYTES,
            });
        }

        let mut buf = Vec::new();
        file.take(MAX_ARTIFACT_PREVIEW_BYTES + 1)
            .read_to_end(&mut buf)?;
        if buf.len() as u64 > MAX_ARTIFACT_PREVIEW_BYTES {
            return Err(T3Error::FileTooLarge {
                path: target,
                actual: buf.len() as u64,
                limit: MAX_ARTIFACT_PREVIEW_BYTES,
            });
        }

        // Re-verify full identity chain after read to close TOCTOU window.
        let post_identity = capture_artifact_identity(&trusted_root, &target, anchor.as_deref())?;
        if post_identity != identity {
            return Err(T3Error::Other(
                "产物会话或文件实体已变化，请刷新产物列表后重试".to_owned(),
            ));
        }

        let content = String::from_utf8(buf)
            .map_err(|_| T3Error::Protocol("Markdown artifact is not valid UTF-8".to_owned()))?;
        let name = target
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();

        Ok(ArtifactAccessResponse {
            ok: true,
            kind: "markdown".to_owned(),
            path: req.path.clone(),
            name: Some(name),
            content: Some(content),
            reason: None,
            opened_with: None,
            app_path: None,
            app_name: None,
        })
    }
}
