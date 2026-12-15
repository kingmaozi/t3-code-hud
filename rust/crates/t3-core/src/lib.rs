//! Zero-trust foundational library for T3 Hub.
//!
//! Provides unified errors ([`error`]), symlink-free and TOCTOU-safe filesystem
//! primitives ([`fs_guard`]), OS kernel advisory locks ([`lock`]), secret
//! detection/redaction ([`redact`]), and project/worktree identity ([`project`]).

pub mod error;
pub mod fs_guard;
pub mod lock;
pub mod project;
pub mod redact;
pub mod ro_vfs;

pub use error::{T3Error, T3Result};
pub use fs_guard::{
    CopyTreeStats, SafePathGuard, assert_no_symlink_segments, atomic_write_0600, copy_tree_safe,
    read_regular_limited, remove_file_safe, write_atomic_private,
};
pub use lock::{FlockGuard, LockMode};
pub use project::{
    MODULE_METAS, MODULES, ModuleMeta, ProjectBinding, VerifiedProjectIdentity, WorktreeContext,
    canonical_project_path, content_hash_for, infer_scope_from_kind_and_tags, kind_to_module,
    module_default_kind, module_file_name, module_header, module_meta, normalize_project_root,
    normalize_space, resolve_worktree_context, scope_hash_for, sha256_hex, slug_from_project_root,
    slugify, stable_worktree_id,
};
pub use redact::{REDACTED_PLACEHOLDER, SECRET_ERROR, contains_secret, redact_secrets};
