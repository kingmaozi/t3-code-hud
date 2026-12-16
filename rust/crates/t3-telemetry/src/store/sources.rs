//! Metadata captured before reading each input, including uncheckpointed SQLite writes.
use super::paths::TelemetryPaths;
use super::sqlite::{file_identity, sidecar_path};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

#[derive(PartialEq, Eq)]
struct Stamp {
    identity: (u64, u64),
    len: u64,
    modified: SystemTime,
    kind: fs::FileType,
}

fn stamp(path: &Path) -> io::Result<Option<Stamp>> {
    let metadata = match fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    Ok(Some(Stamp {
        identity: file_identity(&metadata),
        len: metadata.len(),
        modified: metadata.modified()?,
        kind: metadata.file_type(),
    }))
}

/// Disabled for the legacy, uncached entry point. An unreadable stamp prevents reuse.
#[derive(Default)]
pub(super) struct Sources(Option<Vec<(PathBuf, Option<Stamp>)>>);

impl Sources {
    pub(super) fn projects(paths: &TelemetryPaths) -> Self {
        let mut sources = Self(Some(Vec::new()));
        sources.database(&paths.statev2_db);
        sources.database(&paths.devin_sessions_db);
        sources
    }

    pub(super) fn thread(paths: &TelemetryPaths) -> Self {
        let mut sources = Self::projects(paths);
        sources.file(&paths.model_rates_path);
        sources.database(&paths.muse_index_db);
        sources
    }

    pub(super) fn file(&mut self, path: &Path) {
        if let Some(files) = &mut self.0 {
            match stamp(path) {
                Ok(value) => files.push((path.to_owned(), value)),
                Err(_) => self.0 = None,
            }
        }
    }

    pub(super) fn database(&mut self, path: &Path) {
        if self.0.is_some() {
            self.file(path);
            self.file(&sidecar_path(path, "-wal"));
            self.file(&sidecar_path(path, "-shm"));
        }
    }

    pub(super) fn unchanged(&self) -> bool {
        self.0.as_ref().is_some_and(|files| {
            files
                .iter()
                .all(|(path, old)| stamp(path).is_ok_and(|new| new == *old))
        })
    }
}
