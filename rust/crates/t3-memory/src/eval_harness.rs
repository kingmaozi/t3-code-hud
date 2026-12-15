//! Offline replay of synthetic or sanitized snapshots. The harness takes only
//! borrowed data. It has no filesystem, vault, network, or model dependency.
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskSnapshot {
    pub relevant: BTreeSet<String>,
    pub expired: BTreeSet<String>,
    /// Ordered outputs from the two retrieval strategies on the same task.
    pub flat: Vec<Injection>,
    pub map_spec: Vec<Injection>,
}
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Injection {
    pub id: String,
    #[serde(default)]
    pub marked_drifted: bool,
}
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Metrics {
    pub group: &'static str,
    pub tasks: usize,
    pub injected: usize,
    #[serde(rename = "recall@5")]
    pub recall_at_5: f64,
    pub irrelevant_injection_rate: f64,
    pub expired_unmarked_injection_rate: f64,
}

/// Macro-average recall on tasks with known relevant facts. Rates use the
/// number of injected facts across all tasks, including irrelevant duplicates.
pub fn evaluate(tasks: &[TaskSnapshot]) -> [Metrics; 3] {
    ["A", "B", "C"].map(|group| {
        let mut recall = 0.;
        let mut labeled = 0usize;
        let mut injected = 0;
        let mut irrelevant = 0;
        let mut stale = 0;
        for t in tasks {
            let hits: &[Injection] = match group {
                "B" => &t.flat,
                "C" => &t.map_spec,
                _ => &[],
            };
            let correct: BTreeSet<_> = hits
                .iter()
                .take(5)
                .filter(|h| t.relevant.contains(&h.id))
                .map(|h| &h.id)
                .collect();
            if !t.relevant.is_empty() {
                recall += correct.len() as f64 / t.relevant.len() as f64;
                labeled += 1;
            }
            injected += hits.len();
            irrelevant += hits.iter().filter(|h| !t.relevant.contains(&h.id)).count();
            stale += hits
                .iter()
                .filter(|h| t.expired.contains(&h.id) && !h.marked_drifted)
                .count();
        }
        Metrics {
            group,
            tasks: tasks.len(),
            injected,
            recall_at_5: recall / labeled.max(1) as f64,
            irrelevant_injection_rate: irrelevant as f64 / injected.max(1) as f64,
            expired_unmarked_injection_rate: stale as f64 / injected.max(1) as f64,
        }
    })
}

#[test]
fn eval_harness_sandbox_metrics_run_cleanly() -> Result<(), serde_json::Error> {
    let fixture = serde_json::json!([{"relevant":["a","b"],"expired":["x"],
        "flat":[{"id":"x"},{"id":"a"},{"id":"a"},{"id":"x"},{"id":"z"},{"id":"b"}],
        "mapSpec":[{"id":"a"},{"id":"b"},{"id":"x","markedDrifted":true}]}]);
    let tasks: Vec<TaskSnapshot> = serde_json::from_value(fixture)?;
    let [a, b, c] = evaluate(&tasks);
    assert_eq!(a.injected, 0);
    assert_eq!(b.recall_at_5, 0.5);
    assert_eq!(b.irrelevant_injection_rate, 0.5);
    assert_eq!(b.expired_unmarked_injection_rate, 1. / 3.);
    assert_eq!(c.recall_at_5, 1.);
    assert_eq!(c.expired_unmarked_injection_rate, 0.);
    assert_eq!(evaluate(&[])[0].recall_at_5, 0.);
    Ok(())
}
