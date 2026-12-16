use super::*;
use crate::store::tests::unique_temp_dir;
use rusqlite::Connection;
use std::fs;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc;
use std::thread;
use std::time::SystemTime;

type TestResult = Result<(), Box<dyn std::error::Error>>;
const WAIT: Duration = Duration::from_secs(3);

fn paths(root: &Path) -> TelemetryPaths {
    TelemetryPaths {
        statev2_db: root.join("statev2.sqlite"),
        model_rates_path: root.join("rates.json"),
        muse_sessions_root: root.join("muse"),
        muse_index_db: root.join("index.db"),
        codex_sessions_root: root.join("codex"),
        agy_providers_root: root.join("agy"),
        devin_sessions_db: root.join("devin.db"),
    }
}

#[test]
fn projects_and_threads_reuse_snapshots_until_mtime_or_wal_changes() -> TestResult {
    let root = unique_temp_dir("shared");
    let workspace = root.join("app");
    let sibling = root.join("app2");
    fs::create_dir_all(workspace.join("sub"))?;
    fs::create_dir_all(&sibling)?;
    let paths = paths(&root);
    let conn = Connection::open(&paths.statev2_db)?;
    conn.execute_batch(r#"
        PRAGMA journal_mode=WAL;
        PRAGMA synchronous=NORMAL;
        PRAGMA busy_timeout=5000;
        PRAGMA foreign_keys=ON;
        PRAGMA cache_size=-64000;
        CREATE TABLE projection_projects(project_id TEXT PRIMARY KEY,title TEXT,workspace_root TEXT,updated_at TEXT) STRICT;
        CREATE TABLE orchestration_v2_projection_threads(thread_id TEXT PRIMARY KEY,project_id TEXT,title TEXT,default_provider TEXT,updated_at TEXT,payload_json TEXT) STRICT;
        INSERT INTO orchestration_v2_projection_threads VALUES('a','p','initial','codex','1','{}');
    "#)?;
    conn.execute(
        "INSERT INTO projection_projects VALUES('p','App',?1,'1')",
        [workspace.to_string_lossy().as_ref()],
    )?;
    let shared =
        SharedTelemetryAggregator::from_aggregator(TelemetryAggregator::new(paths.clone()));
    let projects = shared.list_projects_arc()?;
    let snap = shared.aggregate_thread_arc(Some("a"))?;
    assert_eq!(snap.title.as_deref(), Some("initial"));
    assert!(Arc::ptr_eq(&projects, &shared.list_projects_arc()?));
    assert!(Arc::ptr_eq(&snap, &shared.aggregate_thread_arc(Some("a"))?));
    assert_eq!(shared.list_projects()?, *projects);
    assert_eq!(shared.aggregate_thread(Some("a"))?, *snap);
    assert!(shared.is_registered_project(&workspace));
    assert!(shared.is_registered_project(&workspace.join("sub")));
    assert!(!shared.is_registered_project(&sibling));
    assert!(!shared.is_registered_project(Path::new("app")));
    assert!(!shared.is_registered_project(&workspace.join("missing")));
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(&sibling, workspace.join("escape"))?;
        assert!(!shared.is_registered_project(&workspace.join("escape")));
    }

    fs::File::open(&paths.statev2_db)?
        .set_modified(SystemTime::UNIX_EPOCH + Duration::from_secs(1000))?;
    let refreshed = shared.list_projects_arc()?;
    let updated = shared.aggregate_thread_arc(Some("a"))?;
    assert!(!Arc::ptr_eq(&projects, &refreshed));
    assert!(!Arc::ptr_eq(&snap, &updated));
    conn.execute_batch("BEGIN IMMEDIATE; UPDATE projection_projects SET title='New'; UPDATE orchestration_v2_projection_threads SET title='changed'; COMMIT;")?;
    assert_eq!(shared.list_projects()?[0].title, "New");
    assert_eq!(
        shared.aggregate_thread(Some("a"))?.title.as_deref(),
        Some("changed")
    );
    assert_eq!(updated.title.as_deref(), Some("initial"));
    let before = shared.list_projects_arc()?;
    fs::File::create(&paths.devin_sessions_db)?;
    assert!(!Arc::ptr_eq(&before, &shared.list_projects_arc()?));
    drop(shared);
    drop(conn);
    fs::remove_dir_all(root)?;
    Ok(())
}

#[test]
fn same_thread_has_one_leader_and_different_thread_can_finish_first() -> TestResult {
    let shared = Arc::new(SharedTelemetryAggregator::new(paths(&unique_temp_dir(
        "flight",
    ))));
    let calls = Arc::new(AtomicUsize::new(0));
    let (entered_tx, entered_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    let owner = Arc::clone(&shared);
    let count = Arc::clone(&calls);
    let leader = thread::spawn(move || {
        owner.get_or_compute(Some("a"), |reader, _| {
            count.fetch_add(1, Ordering::SeqCst);
            entered_tx
                .send(())
                .map_err(|e| T3Error::Other(e.to_string()))?;
            release_rx
                .recv_timeout(WAIT)
                .map_err(|e| T3Error::Other(e.to_string()))?;
            reader.aggregate_thread(Some("a"))
        })
    });
    entered_rx.recv_timeout(WAIT)?;
    let mut followers = Vec::new();
    for _ in 0..6 {
        let client = Arc::clone(&shared);
        let count = Arc::clone(&calls);
        followers.push(thread::spawn(move || {
            client.get_or_compute(Some("a"), |reader, _| {
                count.fetch_add(1, Ordering::SeqCst);
                reader.aggregate_thread(Some("a"))
            })
        }));
    }
    // Wait for every follower to hold its own slot reference before releasing the leader.
    let start = Instant::now();
    loop {
        let refs = shared
            .flights
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(":a")
            .map_or(0, Arc::strong_count);
        if refs == followers.len() + 2 {
            break;
        }
        assert!(start.elapsed() < WAIT, "followers never joined the flight");
        thread::yield_now();
    }
    let other = shared.aggregate_thread_arc(Some("b"))?;
    assert!(shared.list_projects_arc()?.is_empty());
    release_tx.send(())?;
    let first = leader.join().map_err(|_| "leader failed")??;
    assert!(!Arc::ptr_eq(&first, &other));
    for follower in followers {
        let value = follower.join().map_err(|_| "follower failed")??;
        assert!(Arc::ptr_eq(&first, &value));
    }
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert!(
        shared
            .flights
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .is_empty()
    );
    Ok(())
}

#[test]
fn failed_and_abandoned_flights_wake_waiters_and_allow_retry() -> TestResult {
    let shared = SharedTelemetryAggregator::new(paths(&unique_temp_dir("aborted")));
    let bad = shared.get_or_compute(Some("a"), |_, _| Err(T3Error::Sqlite("read failed".into())));
    assert!(bad.is_err());
    let mut flights = shared.flights.lock().unwrap_or_else(|e| e.into_inner());
    assert!(flights.is_empty());
    let slot = Arc::new(InFlightSlot::default());
    flights.insert(":a".to_owned(), Arc::clone(&slot));
    drop(flights);
    let leader = Leader {
        flights: &shared.flights,
        key: ":a",
        slot: Arc::clone(&slot),
    };
    let (tx, rx) = mpsc::channel();
    let waiter = thread::spawn(move || tx.send(slot.wait().is_err()));
    // Simulate the leader being dropped before publishing a result during unwinding.
    drop(leader);
    assert!(rx.recv_timeout(WAIT)?);
    waiter.join().map_err(|_| "waiter failed")??;
    assert!(!shared.aggregate_thread(Some("a"))?.ok);
    Ok(())
}

#[test]
fn thread_cache_is_bounded_and_distinguishes_latest_from_empty_id() -> TestResult {
    let shared = SharedTelemetryAggregator::new(paths(&unique_temp_dir("limit")));
    let latest = shared.aggregate_thread_arc(None)?;
    let empty = shared.aggregate_thread_arc(Some(""))?;
    assert!(!Arc::ptr_eq(&latest, &empty));
    for id in 0..MAX_THREADS {
        shared.aggregate_thread_arc(Some(&id.to_string()))?;
    }
    assert_eq!(
        shared
            .threads
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .len(),
        MAX_THREADS
    );
    assert!(!Arc::ptr_eq(&latest, &shared.aggregate_thread_arc(None)?));
    Ok(())
}

#[test]
fn native_log_append_invalidates_without_a_database_write() -> TestResult {
    use std::io::Write;
    let root = unique_temp_dir("native");
    let paths = paths(&root);
    fs::create_dir_all(&paths.codex_sessions_root)?;
    let log = paths.codex_sessions_root.join("session.jsonl");
    let event = r#"{"timestamp":"2026-11-16T10:00:02.000Z","type":"token_usage_record","payload":{"usage":{"input_tokens":1500,"output_tokens":100}}}"#;
    fs::write(&log, format!("{event}\n"))?;
    let conn = Connection::open(&paths.statev2_db)?;
    conn.execute_batch(r#"
        PRAGMA journal_mode=WAL;
        PRAGMA synchronous=NORMAL;
        PRAGMA busy_timeout=5000;
        PRAGMA foreign_keys=ON;
        PRAGMA cache_size=-64000;
        CREATE TABLE orchestration_v2_projection_threads(thread_id TEXT PRIMARY KEY,project_id TEXT,title TEXT,default_provider TEXT,updated_at TEXT,payload_json TEXT) STRICT;
        CREATE TABLE orchestration_v2_projection_provider_threads(thread_id TEXT,provider_thread_id TEXT,driver TEXT,updated_at TEXT,payload_json TEXT) STRICT;
        INSERT INTO orchestration_v2_projection_threads VALUES('a','p','initial','codex','1','{}');
        INSERT INTO orchestration_v2_projection_provider_threads VALUES('a','pt','codex','1','{"nativeThreadRef":{"nativeId":"session"}}');
    "#)?;
    drop(conn);
    let shared = SharedTelemetryAggregator::new(paths);
    let first = shared.aggregate_thread_arc(Some("a"))?;
    assert_eq!(first.output, 100);
    assert!(Arc::ptr_eq(
        &first,
        &shared.aggregate_thread_arc(Some("a"))?
    ));
    writeln!(
        fs::OpenOptions::new().append(true).open(log)?,
        "{}",
        event.replace("00:02", "00:03")
    )?;
    let next = shared.aggregate_thread_arc(Some("a"))?;
    assert_eq!(next.output, 200);
    assert!(!Arc::ptr_eq(&first, &next));
    drop(shared);
    fs::remove_dir_all(root)?;
    Ok(())
}
