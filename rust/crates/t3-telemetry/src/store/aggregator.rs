//! Persistent read-only [`TelemetryAggregator`] coordinating cached SQLite handles,
//! rate catalog reloads, incremental JSONL tailing, and recursive subagent aggregation.

use super::paths::{TelemetryPaths, find_muse_session_jsonl_guarded};
use super::payload::{extract_muse_subagent_uuid, normalize_effective_driver, parse_json_opt};
use super::queries::{
    load_latest_provider_session, load_project_row, load_subagent_rows, load_thread_row,
    session_has_newer_turn,
};
use super::readers::{read_antigravity_conv_db, read_devin_session_conn};
use super::sources::Sources;
use super::sqlite::{CachedReadOnlyConn, is_missing_schema_error, refresh_cached_conn};
use super::task_runtime::compute_task_runtime;
use super::thread_agg::aggregate_single_thread;
use super::types::{
    ProjectSummary, SubagentSummary, ThreadAggregationTarget, ThreadTelemetrySnapshot,
};
use crate::jsonl_tail::{IncrementalJsonlTailer, JsonlFormat, UsageSummary};
use crate::rates::{ModelRate, RateCatalogCache, resolve_model_rate};
use serde_json::Value;
use std::collections::{HashSet, VecDeque};
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};
use t3_core::{T3Error, T3Result};

const MAX_VISITED_SUBAGENT_THREADS: usize = 2_000;

/// Persistent read-only telemetry aggregator designed for millisecond-level reuse in `t3-daemon`.
pub struct TelemetryAggregator {
    paths: TelemetryPaths,
    statev2: Option<CachedReadOnlyConn>,
    devin: Option<CachedReadOnlyConn>,
    rates_cache: RateCatalogCache,
    jsonl_tailer: IncrementalJsonlTailer,
}

impl TelemetryAggregator {
    /// Creates an aggregator with explicit filesystem paths.
    #[must_use]
    pub fn new(paths: TelemetryPaths) -> Self {
        let rates_cache = RateCatalogCache::new(&paths.model_rates_path);
        Self {
            paths,
            statev2: None,
            devin: None,
            rates_cache,
            jsonl_tailer: IncrementalJsonlTailer::default(),
        }
    }

    /// Creates an aggregator configured from environment defaults.
    #[must_use]
    pub fn from_env() -> Self {
        Self::new(TelemetryPaths::from_env())
    }

    /// Returns the configured [`TelemetryPaths`].
    #[must_use]
    pub fn paths(&self) -> &TelemetryPaths {
        &self.paths
    }

    /// Returns a reference to the underlying incremental JSONL tailer.
    #[must_use]
    pub fn jsonl_tailer(&self) -> &IncrementalJsonlTailer {
        &self.jsonl_tailer
    }

    /// Resolves a model rate using the cached official rate catalog and HUD fallback rules.
    pub fn resolve_rate(
        &mut self,
        model: Option<&str>,
        provider: Option<&str>,
        prompt_tokens: u64,
    ) -> ModelRate {
        let catalog = self.rates_cache.get_or_reload();
        resolve_model_rate(catalog, model, provider, prompt_tokens)
    }

    /// Incrementally tails a Muse or Codex JSONL log using the internal cursor cache.
    pub fn tail_jsonl(
        &mut self,
        path: impl AsRef<Path>,
        format: JsonlFormat,
        fallback_model: Option<&str>,
    ) -> T3Result<Option<UsageSummary>> {
        let catalog = self.rates_cache.get_or_reload().cloned();
        self.jsonl_tailer
            .tail_file(path, format, fallback_model, catalog.as_ref())
    }

    /// Reads an Antigravity `conversations/<convId>.db` strictly read-only.
    pub fn read_antigravity_conv(
        &mut self,
        db_path: impl AsRef<Path>,
        fallback_model: Option<&str>,
    ) -> T3Result<Option<UsageSummary>> {
        let catalog = self.rates_cache.get_or_reload().cloned();
        read_antigravity_conv_db(db_path, fallback_model, catalog.as_ref())
    }

    /// Reads a Devin session from `sessions.db` strictly read-only (reusing cached connection if matching path).
    pub fn read_devin_session(
        &mut self,
        session_id: &str,
        fallback_model: Option<&str>,
    ) -> T3Result<Option<UsageSummary>> {
        let catalog = self.rates_cache.get_or_reload().cloned();
        let db_path = self.paths.devin_sessions_db.clone();
        refresh_cached_conn(&mut self.devin, &db_path)?;
        let Some(cached) = self.devin.as_ref() else {
            return Ok(None);
        };
        read_devin_session_conn(&cached.conn, session_id, fallback_model, catalog.as_ref())
    }

    /// Lists projects recorded in `statev2.sqlite` (`projection_projects`), returning empty if DB is absent.
    pub fn list_projects(&mut self) -> T3Result<Vec<ProjectSummary>> {
        let db_path = self.paths.statev2_db.clone();
        refresh_cached_conn(&mut self.statev2, &db_path)?;
        let Some(cached) = self.statev2.as_ref() else {
            return Ok(Vec::new());
        };
        let mut stmt = match cached.conn.prepare_cached(
            "SELECT project_id, title, workspace_root, updated_at FROM projection_projects ORDER BY updated_at DESC",
        ) {
            Ok(s) => s,
            Err(err) if is_missing_schema_error(&err) => return Ok(Vec::new()),
            Err(err) => return Err(T3Error::Sqlite(err.to_string())),
        };
        let mut rows = stmt
            .query([])
            .map_err(|err| T3Error::Sqlite(err.to_string()))?;
        let mut out = Vec::new();
        while let Some(row) = rows
            .next()
            .map_err(|err| T3Error::Sqlite(err.to_string()))?
        {
            let project_id: String = row.get(0).unwrap_or_default();
            let title: String = row.get(1).unwrap_or_default();
            let workspace_root: String = row.get(2).unwrap_or_default();
            let updated_at: Option<String> = row.get(3).ok();
            out.push(ProjectSummary {
                project_id,
                title,
                workspace_root,
                updated_at,
            });
        }
        Ok(out)
    }

    /// Aggregates full telemetry for `thread_id` (or the latest non-archived thread when `None`).
    ///
    /// Gracefully returns [`ThreadTelemetrySnapshot::empty()`] if `statev2.sqlite` or the thread does not exist.
    pub fn aggregate_thread(
        &mut self,
        thread_id: Option<&str>,
    ) -> T3Result<ThreadTelemetrySnapshot> {
        self.aggregate_tracked(thread_id, &mut Sources::default())
    }

    pub(super) fn aggregate_tracked(
        &mut self,
        thread_id: Option<&str>,
        sources: &mut Sources,
    ) -> T3Result<ThreadTelemetrySnapshot> {
        let db_path = self.paths.statev2_db.clone();
        refresh_cached_conn(&mut self.statev2, &db_path)?;
        let catalog = self.rates_cache.get_or_reload().cloned();

        let Some(cached) = self.statev2.as_ref() else {
            return Ok(ThreadTelemetrySnapshot::empty());
        };
        let conn = &cached.conn;

        let Some(thread_row) = load_thread_row(conn, thread_id)? else {
            return Ok(ThreadTelemetrySnapshot::empty());
        };

        let thread_payload = parse_json_opt(thread_row.payload_json.as_deref());
        let project_row = load_project_row(conn, &thread_row.project_id)?;
        let ps_row = load_latest_provider_session(conn, &thread_row.thread_id)?;

        let selected_provider = thread_payload
            .as_ref()
            .and_then(|p| p.get("modelSelection"))
            .and_then(|ms| {
                ms.get("provider")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .or_else(|| ms.get("instanceId")?.as_str())
            })
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        let selected_model = thread_payload
            .as_ref()
            .and_then(|p| p.get("modelSelection"))
            .and_then(|ms| ms.get("model"))
            .and_then(Value::as_str)
            .map(str::to_owned);
        let active_provider_thread_id = thread_payload
            .as_ref()
            .and_then(|p| p.get("activeProviderThreadId"))
            .and_then(Value::as_str)
            .filter(|id| !id.is_empty())
            .map(str::to_owned);

        let ps_provider = ps_row.as_ref().and_then(|ps| {
            normalize_effective_driver(ps.driver.as_deref(), ps.provider.as_deref())
        });
        // A session can outlive a provider switch. Only a later turn proves it resumed.
        let selection_wins = match (selected_provider.as_deref(), ps_provider.as_deref()) {
            (Some(selected), Some(session)) if selected != session => !session_has_newer_turn(
                conn,
                &thread_row.thread_id,
                session,
                active_provider_thread_id.as_deref(),
            )?,
            (Some(_), None) => true,
            _ => false,
        };
        let base_model = if selection_wins {
            selected_model
        } else {
            ps_row
                .as_ref()
                .and_then(|ps| ps.model.clone())
                .or(selected_model)
        };
        let base_provider = if selection_wins {
            selected_provider.clone()
        } else {
            ps_provider.clone()
        };

        // Aggregate main thread (reading native files + statev2 turns).
        let main_tel = aggregate_single_thread(
            conn,
            &self.paths,
            &mut self.jsonl_tailer,
            catalog.as_ref(),
            sources,
            ThreadAggregationTarget {
                thread_id: &thread_row.thread_id,
                fallback_model: base_model.as_deref(),
                fallback_provider: base_provider.as_deref(),
                active_provider_thread_id: active_provider_thread_id.as_deref(),
            },
        )?;

        // Recursively aggregate child/grandchild subagents via BFS.
        let mut visited_threads: HashSet<String> = HashSet::new();
        visited_threads.insert(thread_row.thread_id.clone());
        let mut visited_subagent_ids: HashSet<String> = HashSet::new();
        let mut visited_muse_native: HashSet<String> = HashSet::new();
        let mut subagents: Vec<SubagentSummary> = Vec::new();
        let mut queue: VecDeque<(String, Option<String>)> = VecDeque::new();
        queue.push_back((thread_row.thread_id.clone(), None));

        let mut subagent_usd = 0.0_f64;
        let mut subagent_saved_usd = 0.0_f64;
        let mut subagent_input = 0_u64;
        let mut subagent_cached = 0_u64;
        let mut subagent_output = 0_u64;
        let mut subagent_reasoning = 0_u64;
        let mut subagent_count = 0_u64;

        while let Some((cur_parent, parent_run_id)) = queue.pop_front() {
            if visited_threads.len() >= MAX_VISITED_SUBAGENT_THREADS {
                break;
            }
            let rows = load_subagent_rows(conn, &cur_parent)?;
            for sr in rows {
                let effective_run_id = if cur_parent == thread_row.thread_id {
                    sr.run_id.clone()
                } else {
                    parent_run_id.clone().or_else(|| sr.run_id.clone())
                };
                let sub_key = sr
                    .subagent_id
                    .as_deref()
                    .or(sr.child_thread_id.as_deref())
                    .map(str::to_owned);
                let record_sub = match &sub_key {
                    Some(k) => visited_subagent_ids.insert(k.clone()),
                    None => true,
                };
                if record_sub {
                    subagents.push(SubagentSummary {
                        subagent_id: sr.subagent_id.clone(),
                        run_id: effective_run_id.clone(),
                        child_thread_id: sr.child_thread_id.clone(),
                        driver: sr.driver.clone(),
                        status: sr.status.clone(),
                        started_at: sr.started_at.clone(),
                        completed_at: sr.completed_at.clone(),
                    });
                }

                if let Some(child_tid) = sr
                    .child_thread_id
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    if !visited_threads.insert(child_tid.to_owned()) {
                        continue;
                    }
                    queue.push_back((child_tid.to_owned(), effective_run_id));
                    subagent_count = subagent_count.saturating_add(1);

                    let child_meta = load_thread_row(conn, Some(child_tid))?;
                    let child_payload = child_meta
                        .as_ref()
                        .and_then(|c| parse_json_opt(c.payload_json.as_deref()));
                    let child_model = child_payload
                        .as_ref()
                        .and_then(|p| p.get("modelSelection"))
                        .and_then(|ms| ms.get("model"))
                        .and_then(Value::as_str)
                        .or(base_model.as_deref());
                    let child_provider = child_payload
                        .as_ref()
                        .and_then(|p| p.get("modelSelection"))
                        .and_then(|ms| ms.get("provider"))
                        .and_then(Value::as_str)
                        .or_else(|| {
                            child_meta
                                .as_ref()
                                .and_then(|c| c.default_provider.as_deref())
                        })
                        .or(base_provider.as_deref());
                    let child_active_pt = child_payload
                        .as_ref()
                        .and_then(|p| p.get("activeProviderThreadId"))
                        .and_then(Value::as_str);

                    let c_tel = aggregate_single_thread(
                        conn,
                        &self.paths,
                        &mut self.jsonl_tailer,
                        catalog.as_ref(),
                        sources,
                        ThreadAggregationTarget {
                            thread_id: child_tid,
                            fallback_model: child_model,
                            fallback_provider: child_provider,
                            active_provider_thread_id: child_active_pt,
                        },
                    )?;
                    subagent_usd += c_tel.usd;
                    subagent_saved_usd += c_tel.saved_usd;
                    subagent_input = subagent_input.saturating_add(c_tel.input);
                    subagent_cached = subagent_cached.saturating_add(c_tel.cached);
                    subagent_output = subagent_output.saturating_add(c_tel.output);
                    subagent_reasoning = subagent_reasoning.saturating_add(c_tel.reasoning);
                } else if sr.driver.as_deref() == Some("muse")
                    && let Some(sub_id) = sr.subagent_id.as_deref()
                    && let Some(native_uuid) = extract_muse_subagent_uuid(sub_id)
                    && visited_muse_native.insert(native_uuid.clone())
                    && let Some((guard, fp)) =
                        find_muse_session_jsonl_guarded(&self.paths, &native_uuid)
                            .inspect(|(_, path)| sources.file(path))
                    && let Some(md) = self.jsonl_tailer.tail_file_in_guard(
                        &guard,
                        &fp,
                        JsonlFormat::Muse,
                        base_model.as_deref(),
                        catalog.as_ref(),
                    )?
                    && md.step_count > 0
                {
                    subagent_count = subagent_count.saturating_add(1);
                    subagent_usd += md.usd;
                    subagent_saved_usd += md.saved_usd;
                    subagent_input = subagent_input
                        .saturating_add(md.uncached)
                        .saturating_add(md.cached)
                        .saturating_add(md.cache_write);
                    subagent_cached = subagent_cached.saturating_add(md.cached);
                    subagent_output = subagent_output.saturating_add(md.output);
                    subagent_reasoning = subagent_reasoning.saturating_add(md.reasoning);
                }
            }
        }

        let worktree_path = thread_payload
            .as_ref()
            .and_then(|p| p.get("worktreePath"))
            .and_then(Value::as_str)
            .filter(|p| Path::new(p).exists())
            .map(str::to_owned);
        let repo_path = worktree_path.or_else(|| {
            project_row
                .as_ref()
                .map(|p| p.workspace_root.as_str())
                .filter(|p| !p.is_empty() && Path::new(p).exists())
                .map(str::to_owned)
        });
        let branch = thread_payload
            .as_ref()
            .and_then(|p| p.get("branch"))
            .and_then(Value::as_str)
            .map(str::to_owned);

        let combined_input = main_tel.input.saturating_add(subagent_input);
        let combined_cached = main_tel.cached.saturating_add(subagent_cached);
        let combined_output = main_tel.output.saturating_add(subagent_output);
        let combined_session_cache_rate = if combined_input > 0 {
            Some((combined_cached as f64) / (combined_input as f64))
        } else {
            main_tel.session_cache_rate
        };

        let resolved_provider = main_tel
            .provider
            .clone()
            .or(base_provider)
            .or(selected_provider)
            .or(thread_row.default_provider);
        let resolved_model = main_tel.model.clone().or(base_model);

        let session_running = ps_row.as_ref().is_some_and(|ps| {
            ps.status.as_deref() == Some("running")
                && main_tel
                    .turn_metrics
                    .latest_completion
                    .is_none_or(|done| ps.updated_ms.is_some_and(|updated| updated > done))
        }) && ps_provider == resolved_provider;
        let is_running = main_tel.is_running || session_running;
        let running_without_active_turn = is_running && !main_tel.is_running;
        let live = |metric| {
            if running_without_active_turn {
                None
            } else {
                metric
            }
        };
        let metrics = main_tel.turn_metrics;
        let now_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_millis() as i64);
        let task_runtime = compute_task_runtime(
            conn,
            &thread_row.thread_id,
            is_running,
            &subagents,
            &main_tel.turn_timeline,
            now_ms,
        )?;

        Ok(ThreadTelemetrySnapshot {
            ok: true,
            thread_id: Some(thread_row.thread_id),
            project_id: Some(thread_row.project_id),
            project_title: project_row.map(|p| p.title),
            repo_path,
            branch,
            title: thread_row.title,
            source: main_tel.source,
            provider: resolved_provider,
            model: resolved_model,
            is_running,
            active_turn_id: metrics.active_ids.first().cloned(),
            active_turn_ids: metrics.active_ids,
            running_without_active_turn,
            prev_turn_rate: metrics.prev_rate,
            prev_decode_tps: metrics.prev_speed,
            current_turn_estimate_tps: live(metrics.estimate),
            task_runtime,
            turn_count: main_tel.turn_count,
            step_count: main_tel.step_count,
            uncached: main_tel.uncached,
            cached: main_tel.cached,
            cache_write: main_tel.cache_write,
            input: main_tel.input,
            output: main_tel.output,
            reasoning: main_tel.reasoning,
            usd: main_tel.usd,
            saved_usd: main_tel.saved_usd,
            session_cache_rate: combined_session_cache_rate,
            turn_cache_rate: live(main_tel.turn_cache_rate),
            last_call_cache_rate: live(main_tel.last_call_cache_rate),
            tok_per_sec: main_tel.tok_per_sec,
            last_decode_tps: live(main_tel.last_decode_tps),
            e2e_tok_per_sec: main_tel.e2e_tok_per_sec,
            by_model_speed: main_tel.by_model_speed,
            context_used: main_tel.context_used,
            context_updated_ms: main_tel.context_updated_ms,
            context_cleared: main_tel.context_cleared,
            context_max: main_tel.context_max,
            context_max_source: main_tel.context_max_source,
            subagent_count,
            subagent_usd,
            subagent_saved_usd,
            subagent_input,
            subagent_cached,
            subagent_output,
            subagent_reasoning,
            combined_usd: main_tel.usd + subagent_usd,
            combined_saved_usd: main_tel.saved_usd + subagent_saved_usd,
            combined_tokens: combined_input.saturating_add(combined_output),
            subagents,
        })
    }
}
