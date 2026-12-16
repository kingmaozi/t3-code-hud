//! Short-lived graph snapshots. Git resolves packed, symbolic and worktree refs.
//! The cache lock never spans filesystem access, subprocesses or graph clones.
use super::runner::check_deadline;
use super::types::{GitGraphResponse, WorkingTreeStatus};
use std::collections::{VecDeque, hash_map::DefaultHasher};
use std::fs;
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

const TTL: Duration = Duration::from_secs(3);
const CAPACITY: usize = 32;
static CACHE: Mutex<VecDeque<Entry>> = Mutex::new(VecDeque::new());

#[derive(PartialEq, Eq)]
pub(super) struct Fingerprint {
    root: PathBuf,
    cwd: PathBuf,
    limit: usize,
    head: String,
    index_mtime: SystemTime,
    dirty_hash: u64,
    refs_hash: u64,
}

struct Entry {
    key: Fingerprint,
    at: Instant,
    graph: Arc<GitGraphResponse>,
}

impl Fingerprint {
    pub(super) fn lookup(&self) -> Option<GitGraphResponse> {
        let graph = CACHE
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .find(|entry| entry.key == *self && entry.at.elapsed() < TTL)
            .map(|entry| Arc::clone(&entry.graph))?;
        Some((*graph).clone())
    }

    pub(super) fn publish(self, graph: &GitGraphResponse) {
        let graph = Arc::new(graph.clone());
        let mut cache = CACHE.lock().unwrap_or_else(|e| e.into_inner());
        cache.retain(|entry| entry.key.cwd != self.cwd || entry.key.limit != self.limit);
        if cache.len() >= CAPACITY {
            cache.pop_front();
        }
        cache.push_back(Entry {
            key: self,
            at: Instant::now(),
            graph,
        });
    }
}

fn index_mtime(root: &Path) -> Option<SystemTime> {
    let marker = root.join(".git");
    let meta = fs::symlink_metadata(&marker).ok()?;
    let dir = if meta.is_dir() {
        marker
    } else if meta.is_file() && meta.len() <= 8192 {
        let pointer = fs::read_to_string(marker).ok()?;
        root.join(
            pointer
                .trim_end_matches(['\r', '\n'])
                .strip_prefix("gitdir: ")?,
        )
    } else {
        return None;
    };
    fs::symlink_metadata(dir.join("index"))
        .ok()?
        .modified()
        .ok()
}

pub(super) struct Status {
    pub branch: String,
    pub oid: String,
    pub tree: WorkingTreeStatus,
    pub dirty_hash: Option<u64>,
}

impl Status {
    // Porcelain v2 -z keeps arbitrary whitespace and rename source names unambiguous.
    pub(super) fn parse(root: &Path, raw: &str, deadline: Option<Instant>) -> Result<Self, String> {
        let mut tree = WorkingTreeStatus::default();
        let mut branch = "HEAD".to_owned();
        let mut oid = String::new();
        let mut dirty = DefaultHasher::new();
        raw.hash(&mut dirty);
        let mut cacheable = !raw.contains('\u{fffd}');
        let mut records = raw.split_terminator('\0');
        while let Some(record) = records.next() {
            check_deadline(deadline)?;
            if let Some(name) = record.strip_prefix("# branch.head ") {
                if name != "(detached)" {
                    branch = name.to_owned();
                }
                continue;
            }
            if let Some(id) = record.strip_prefix("# branch.oid ") {
                oid = id.to_owned();
                continue;
            }
            let path = if let Some(name) = record.strip_prefix("? ") {
                tree.untracked += 1;
                // A collapsed untracked directory hides modifications to its children.
                cacheable &= !name.ends_with('/');
                name
            } else {
                let fields = match record.as_bytes().first() {
                    Some(b'1') => 9,
                    Some(b'2') => {
                        records.next();
                        10
                    }
                    Some(b'u') => 11,
                    _ => continue,
                };
                let mut parts = record.splitn(fields, ' ');
                let xy = parts.nth(1).unwrap_or_default().as_bytes();
                tree.staged += usize::from(xy.first() != Some(&b'.'));
                tree.modified += usize::from(xy.get(1) != Some(&b'.'));
                // A dirty submodule may change without touching its directory mtime.
                if parts.next().is_some_and(|sub| sub.starts_with('S')) {
                    cacheable = false;
                }
                parts.last().unwrap_or_default()
            };
            tree.total += 1;
            if cacheable {
                // XY alone is unchanged on the second edit to an already dirty file.
                match fs::symlink_metadata(root.join(path)) {
                    Ok(meta) => {
                        meta.len().hash(&mut dirty);
                        meta.modified().ok().hash(&mut dirty);
                        #[cfg(unix)]
                        {
                            use std::os::unix::fs::MetadataExt;
                            (meta.ino(), meta.ctime(), meta.ctime_nsec(), meta.mode())
                                .hash(&mut dirty);
                        }
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => false.hash(&mut dirty),
                    Err(_) => cacheable = false,
                }
            }
        }
        tree.clean = tree.total == 0;
        Ok(Self {
            branch,
            oid,
            tree,
            dirty_hash: cacheable.then(|| dirty.finish()),
        })
    }

    pub(super) fn fingerprint(
        &self,
        root: &Path,
        cwd: &Path,
        limit: usize,
        refs: &str,
    ) -> Option<Fingerprint> {
        if self.oid.is_empty() || refs.contains('\u{fffd}') {
            return None;
        }
        let mut hash = DefaultHasher::new();
        refs.hash(&mut hash);
        Some(Fingerprint {
            root: root.to_owned(),
            cwd: cwd.to_owned(),
            limit,
            head: self.oid.clone(),
            dirty_hash: self.dirty_hash?,
            refs_hash: hash.finish(),
            index_mtime: index_mtime(root)?,
        })
    }
}
