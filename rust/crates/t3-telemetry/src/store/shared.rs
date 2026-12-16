//! Immutable snapshots over a small pool of independently owned, read-only aggregators.
use super::sources::Sources;
use super::{ProjectSummary, TelemetryAggregator, TelemetryPaths, ThreadTelemetrySnapshot};
use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, Condvar, Mutex, RwLock};
use std::time::{Duration, Instant};
use t3_core::{T3Error, T3Result};

const PROJECT_TTL: Duration = Duration::from_secs(2);
const THREAD_TTL: Duration = Duration::from_millis(1500);
const MAX_THREADS: usize = 64;
const MAX_IDLE_READERS: usize = 4;

struct Cached<T> {
    at: Instant,
    sources: Sources,
    value: Arc<T>,
}

impl<T> Cached<T> {
    fn fresh(&self, ttl: Duration) -> bool {
        self.at.elapsed() < ttl && self.sources.unchanged()
    }
}

type CachedProjects = Arc<Cached<Vec<ProjectSummary>>>;
type CachedThreadEntry = Arc<Cached<ThreadTelemetrySnapshot>>;
type Snapshot = Arc<ThreadTelemetrySnapshot>;
type Flights = Mutex<HashMap<String, Arc<InFlightSlot>>>;

#[derive(Default)]
struct InFlightSlot {
    result: Mutex<Option<Result<Snapshot, String>>>,
    ready: Condvar,
}

impl InFlightSlot {
    fn wait(&self) -> T3Result<Snapshot> {
        let state = self.result.lock().unwrap_or_else(|e| e.into_inner());
        let completed = self
            .ready
            .wait_while(state, |r| r.is_none())
            .unwrap_or_else(|e| e.into_inner());
        match completed.as_ref() {
            Some(Ok(value)) => Ok(Arc::clone(value)),
            Some(Err(msg)) => Err(T3Error::Other(msg.clone())),
            None => Err(T3Error::Other("telemetry flight cancelled".into())),
        }
    }
}

/// The leader owns cleanup even if SQLite or a native reader unwinds.
struct Leader<'a> {
    flights: &'a Flights,
    key: &'a str,
    slot: Arc<InFlightSlot>,
}

impl Drop for Leader<'_> {
    fn drop(&mut self) {
        self.flights
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(self.key);
        let mut state = self.slot.result.lock().unwrap_or_else(|e| e.into_inner());
        if state.is_none() {
            *state = Some(Err("telemetry aggregation interrupted".into()));
        }
        self.slot.ready.notify_all();
    }
}

/// Concurrent read-only telemetry facade. Cloning an Arc snapshot never clones
/// the project list or the thread's subagent tree.
pub struct SharedTelemetryAggregator {
    paths: TelemetryPaths,
    idle: Mutex<Vec<TelemetryAggregator>>,
    projects: RwLock<Option<CachedProjects>>,
    threads: RwLock<HashMap<String, CachedThreadEntry>>,
    flights: Flights,
}

impl SharedTelemetryAggregator {
    #[must_use]
    pub fn new(paths: TelemetryPaths) -> Self {
        Self::from_aggregator(TelemetryAggregator::new(paths))
    }

    #[must_use]
    pub fn from_aggregator(aggregator: TelemetryAggregator) -> Self {
        Self {
            paths: aggregator.paths().clone(),
            idle: Mutex::new(vec![aggregator]),
            projects: RwLock::default(),
            threads: RwLock::default(),
            flights: Mutex::default(),
        }
    }

    // Only idle readers are pooled. No lock (or pool permit) spans a read.
    fn read<T>(&self, f: impl FnOnce(&mut TelemetryAggregator) -> T) -> T {
        let reader = self.idle.lock().unwrap_or_else(|e| e.into_inner()).pop();
        let mut reader = reader.unwrap_or_else(|| TelemetryAggregator::new(self.paths.clone()));
        let result = f(&mut reader);
        let mut idle = self.idle.lock().unwrap_or_else(|e| e.into_inner());
        if idle.len() < MAX_IDLE_READERS {
            idle.push(reader);
        }
        result
    }

    pub fn list_projects(&self) -> T3Result<Vec<ProjectSummary>> {
        self.list_projects_arc().map(|list| (*list).clone())
    }

    pub fn list_projects_arc(&self) -> T3Result<Arc<Vec<ProjectSummary>>> {
        let cached = self
            .projects
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        if let Some(entry) = cached
            && entry.fresh(PROJECT_TTL)
        {
            return Ok(Arc::clone(&entry.value));
        }
        let sources = Sources::projects(&self.paths);
        let value = Arc::new(self.read(TelemetryAggregator::list_projects)?);
        if sources.unchanged() {
            let entry = Arc::new(Cached {
                at: Instant::now(),
                sources,
                value: Arc::clone(&value),
            });
            *self.projects.write().unwrap_or_else(|e| e.into_inner()) = Some(entry);
        }
        Ok(value)
    }

    /// Matches the registered workspace or a descendant after canonicalization.
    #[must_use]
    pub fn is_registered_project(&self, path: &Path) -> bool {
        if !path.is_absolute() || !path.is_dir() {
            return false;
        }
        let Ok(canonical) = path.canonicalize() else {
            return false;
        };
        self.list_projects_arc().is_ok_and(|projects| {
            projects.iter().any(|project| {
                let root = Path::new(project.workspace_root.trim());
                root.is_absolute()
                    && root
                        .canonicalize()
                        .is_ok_and(|dir| canonical.starts_with(dir))
            })
        })
    }

    pub fn aggregate_thread(&self, thread_id: Option<&str>) -> T3Result<ThreadTelemetrySnapshot> {
        self.aggregate_thread_arc(thread_id)
            .map(|value| (*value).clone())
    }

    pub fn aggregate_thread_arc(
        &self,
        thread_id: Option<&str>,
    ) -> T3Result<Arc<ThreadTelemetrySnapshot>> {
        self.get_or_compute(thread_id, |reader, sources| {
            reader.aggregate_tracked(thread_id, sources)
        })
    }

    fn cached_thread(&self, key: &str) -> Option<Snapshot> {
        let entry = self
            .threads
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .get(key)
            .cloned()?;
        entry.fresh(THREAD_TTL).then(|| Arc::clone(&entry.value))
    }

    fn get_or_compute(
        &self,
        thread_id: Option<&str>,
        compute: impl FnOnce(
            &mut TelemetryAggregator,
            &mut Sources,
        ) -> T3Result<ThreadTelemetrySnapshot>,
    ) -> T3Result<Snapshot> {
        // Distinguish the latest-thread query from every explicit ID, including "".
        let key = thread_id.map_or_else(String::new, |id| format!(":{id}"));
        if let Some(hit) = self.cached_thread(&key) {
            return Ok(hit);
        }
        let leader = {
            let mut flights = self.flights.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(existing) = flights.get(&key).cloned() {
                drop(flights);
                return existing.wait();
            }
            let slot = Arc::new(InFlightSlot::default());
            flights.insert(key.clone(), Arc::clone(&slot));
            Leader {
                flights: &self.flights,
                key: &key,
                slot,
            }
        };
        // Another leader may have completed between our lookup and registration.
        let result = if let Some(hit) = self.cached_thread(&key) {
            Ok(hit)
        } else {
            let mut sources = Sources::thread(&self.paths);
            self.read(|reader| compute(reader, &mut sources))
                .map(|snapshot| {
                    let value = Arc::new(snapshot);
                    if sources.unchanged() {
                        self.publish_thread(&key, sources, Arc::clone(&value));
                    }
                    value
                })
        };
        *leader.slot.result.lock().unwrap_or_else(|e| e.into_inner()) =
            Some(result.as_ref().map(Arc::clone).map_err(ToString::to_string));
        result
    }

    fn publish_thread(&self, key: &str, sources: Sources, value: Snapshot) {
        let entry = Arc::new(Cached {
            at: Instant::now(),
            sources,
            value,
        });
        let mut threads = self.threads.write().unwrap_or_else(|e| e.into_inner());
        if threads.len() >= MAX_THREADS
            && !threads.contains_key(key)
            && let Some(oldest) = threads
                .iter()
                .min_by_key(|(_, entry)| entry.at)
                .map(|(key, _)| key.clone())
        {
            threads.remove(&oldest);
        }
        threads.insert(key.to_owned(), entry);
    }
}

#[cfg(test)]
#[path = "tests_shared.rs"]
mod tests;
