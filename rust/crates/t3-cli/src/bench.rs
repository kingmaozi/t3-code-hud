//! Isolated real-workload benchmark (`t3-hub bench [--count 1000] [--dim 768]`).
//!
//! Measures:
//! 1. In-memory pre-normalized SIMD vector top-K search (`count x dim`) in microseconds.
//! 2. End-to-end SQLite FTS5 + in-memory SIMD semantic hybrid RRF search in microseconds.

use serde_json::{Value, json};
use std::env;
use std::fs;
use std::hint::black_box;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Instant, SystemTime, UNIX_EPOCH};
use t3_core::{T3Result, content_hash_for, slug_from_project_root};
use t3_memory::schema::{VaultDb, put_vector, upsert_record};
use t3_memory::time::now_iso;
use t3_memory::{
    EmbedBatch, EmbedHealth, EmbedProvider, MemoryVault, SaveOptions, VaultConfig, VectorIndex,
};
use t3_protocol::memory::{
    MemoryModule, MemoryRecord, MemoryScope, SaveRequest, ScopeFilter, SearchRequest,
};

const BENCH_MODEL_ID: &str = "t3-bench-embed-f32";
const BENCH_VECTOR_ITERATIONS: usize = 100;
const BENCH_HYBRID_ITERATIONS: usize = 50;
const BENCH_TOP_K: usize = 10;

struct BenchTempDir(PathBuf);

impl BenchTempDir {
    fn new() -> Result<Self, String> {
        static SEQ: AtomicUsize = AtomicUsize::new(0);
        let seq = SEQ.fetch_add(1, Ordering::Relaxed);
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let path =
            env::temp_dir().join(format!("t3-hub-bench-{}-{nanos}-{seq}", std::process::id()));
        fs::create_dir_all(&path)
            .map_err(|err| format!("failed to create bench temp dir: {err}"))?;
        let canonical = fs::canonicalize(&path).unwrap_or(path);
        Ok(Self(canonical))
    }
}

impl Drop for BenchTempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

struct XorShift64(u64);

impl XorShift64 {
    const fn new(seed: u64) -> Self {
        Self(if seed == 0 {
            0x9E37_79B9_7F4A_7C15
        } else {
            seed
        })
    }

    fn next_u64(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }

    fn next_f32_signed(&mut self) -> f32 {
        // Maps top 24 bits uniformly into [-1.0, 1.0].
        let bits = (self.next_u64() >> 40) as u32;
        let unit = (bits as f32) / ((1u32 << 24) as f32);
        unit * 2.0 - 1.0
    }

    fn next_vec(&mut self, dim: usize) -> Vec<f32> {
        let mut v = Vec::with_capacity(dim);
        for _ in 0..dim {
            v.push(self.next_f32_signed());
        }
        v
    }
}

struct BenchEmbedProvider {
    dim: usize,
    model_id: String,
}

impl BenchEmbedProvider {
    fn new(dim: usize) -> Self {
        Self {
            dim,
            model_id: BENCH_MODEL_ID.to_owned(),
        }
    }

    fn embed_single(&self, text: &str) -> Vec<f32> {
        let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
        for b in text.as_bytes() {
            hash ^= u64::from(*b);
            hash = hash.wrapping_mul(0x0100_0000_01b3);
        }
        let mut rng = XorShift64::new(hash);
        rng.next_vec(self.dim)
    }
}

impl EmbedProvider for BenchEmbedProvider {
    fn embed(&self, texts: &[String], _input_type: Option<&str>) -> T3Result<EmbedBatch> {
        let vectors = texts.iter().map(|t| self.embed_single(t)).collect();
        Ok(EmbedBatch {
            vectors,
            model_id: Some(self.model_id.clone()),
        })
    }

    fn health(&self) -> Option<EmbedHealth> {
        Some(EmbedHealth {
            model_id: Some(self.model_id.clone()),
            dim: Some(self.dim),
        })
    }
}

struct LatencyStats {
    p50_us: f64,
    p95_us: f64,
    mean_us: f64,
    min_us: f64,
    max_us: f64,
}

fn compute_stats(samples: &mut [f64]) -> LatencyStats {
    if samples.is_empty() {
        return LatencyStats {
            p50_us: 0.0,
            p95_us: 0.0,
            mean_us: 0.0,
            min_us: 0.0,
            max_us: 0.0,
        };
    }
    samples.sort_by(f64::total_cmp);
    let n = samples.len();
    let p50_idx = (n.saturating_mul(50).div_ceil(100))
        .saturating_sub(1)
        .min(n - 1);
    let p95_idx = (n.saturating_mul(95).div_ceil(100))
        .saturating_sub(1)
        .min(n - 1);
    let sum: f64 = samples.iter().sum();
    LatencyStats {
        p50_us: round2(samples.get(p50_idx).copied().unwrap_or(0.0)),
        p95_us: round2(samples.get(p95_idx).copied().unwrap_or(0.0)),
        mean_us: round2(sum / (n as f64)),
        min_us: round2(samples.first().copied().unwrap_or(0.0)),
        max_us: round2(samples.last().copied().unwrap_or(0.0)),
    }
}

fn round2(val: f64) -> f64 {
    (val * 100.0).round() / 100.0
}

/// Runs the isolated SIMD vector + SQLite FTS5 hybrid search benchmark.
pub fn run_bench(count: usize, dim: usize) -> Result<Value, String> {
    let count = count.clamp(1, 50_000);
    let dim = dim.clamp(8, 4096);

    // 1. Pure in-memory SIMD VectorIndex top-K benchmark (`count x dim`).
    let mut vec_index = VectorIndex::new();
    let mut rng = XorShift64::new(0x5433_4855_425F_4245);
    for i in 0..count {
        let v = rng.next_vec(dim);
        vec_index.upsert("bench-proj", BENCH_MODEL_ID, format!("mem_{i:06}"), &v);
    }
    let query_vec = rng.next_vec(dim);

    // Warm up caches and branch predictors.
    for _ in 0..5 {
        let hits = vec_index.top_k("bench-proj", BENCH_MODEL_ID, &query_vec, BENCH_TOP_K, None);
        let _ = black_box(hits.len());
    }

    let mut vec_samples = Vec::with_capacity(BENCH_VECTOR_ITERATIONS);
    let mut last_vec_hits = 0usize;
    for _ in 0..BENCH_VECTOR_ITERATIONS {
        let t0 = Instant::now();
        let hits = vec_index.top_k("bench-proj", BENCH_MODEL_ID, &query_vec, BENCH_TOP_K, None);
        let elapsed_us = (t0.elapsed().as_nanos() as f64) / 1_000.0;
        last_vec_hits = black_box(hits.len());
        vec_samples.push(elapsed_us);
    }
    let vec_stats = compute_stats(&mut vec_samples);

    // 2. End-to-end SQLite FTS5 + in-memory SIMD hybrid search benchmark in isolated temp dir.
    let tmp = BenchTempDir::new()?;
    let vault_dir = tmp.0.join("vault");
    let project_dir = tmp.0.join("project");
    fs::create_dir_all(&project_dir)
        .map_err(|err| format!("failed to create bench project dir: {err}"))?;
    let project_root = project_dir.to_string_lossy().into_owned();
    let slug = slug_from_project_root(&project_dir);

    let provider = Arc::new(BenchEmbedProvider::new(dim));

    // Seed 1 record via MemoryVault::save so `_meta.json`, module Markdown files, and `vault_sync`
    // are initialized identically to production.
    {
        let mut cfg = VaultConfig::new(&vault_dir);
        cfg.default_embed_model_id = Some(BENCH_MODEL_ID.to_owned());
        let vault = MemoryVault::open_with_config(cfg, provider.clone())
            .map_err(|err| format!("failed to open bench vault: {err}"))?;
        let seed_req = SaveRequest {
            project_root: Some(project_root.clone()),
            project_slug: None,
            id: None,
            supersedes_id: None,
            module: Some(MemoryModule::Architecture),
            kind: Some("decision".to_owned()),
            title: "SQLite WAL and SIMD vector hybrid indexing".to_owned(),
            content: "T3 Hub Memory Vault uses SQLite FTS5 BM25 combined with contiguous f32 SIMD cosine similarity via RRF fusion.".to_owned(),
            agent: Some("bench".to_owned()),
            tags: vec!["sqlite".to_owned(), "simd".to_owned()],
            scope: Some(MemoryScope::Shared),
            worktree_id: None,
            branch_name: Some("main".to_owned()),
            record_history: Some(false),
            reject_protected_supersedes: None,
            conflict_guard: None,
            spec: Default::default(), auto_evolve: None,
        };
        vault
            .save_with_options(&seed_req, SaveOptions { auto_evolve: false })
            .map_err(|err| format!("failed to seed initial bench memory: {err}"))?;
    }

    // Bulk-seed remaining `count - 1` records + `dim`-d vectors into SQLite in a single transaction
    // via `VaultDb` so setup stays fast even at 1,000+ records.
    {
        let db = VaultDb::open(vault_dir.join("index.sqlite"))
            .map_err(|err| format!("failed to open bench sqlite db: {err}"))?;
        let ts = now_iso();
        let topics = [
            (
                "SQLite WAL checkpoint tuning",
                "Configure busy_timeout and WAL synchronous NORMAL for concurrent memory reads.",
            ),
            (
                "SIMD dot product layout",
                "Keep pre-normalized f32 vectors contiguous per project and model bucket for NEON/AVX2.",
            ),
            (
                "MCP JSON-RPC stdio framing",
                "Support both Content-Length headers and newline-delimited JSON frames safely.",
            ),
            (
                "Worktree isolation contract",
                "Keep worktree-private memories isolated by worktree_id while sharing project rules.",
            ),
            (
                "Secret detection guardrail",
                "Reject API keys, GitHub PATs, and private keys before acquiring vault write locks.",
            ),
        ];

        for i in 1..count {
            let (base_title, base_body) = topics[i % topics.len()];
            let id = format!("mem_bench_{i:06}");
            let title = format!("{base_title} #{i}");
            let content = format!(
                "{base_body} Entry index {i} covering module routing, FTS5 ranking, and latency budget."
            );
            let module = match i % 4 {
                0 => MemoryModule::Constraints,
                1 => MemoryModule::Architecture,
                2 => MemoryModule::Pitfalls,
                _ => MemoryModule::Topics,
            };
            let rec = MemoryRecord {
                id: id.clone(),
                project_slug: slug.clone(),
                project_root: Some(project_root.clone()),
                module,
                kind: "fact".to_owned(),
                title: title.clone(),
                content: content.clone(),
                agent: "bench".to_owned(),
                tags: vec!["bench".to_owned()],
                content_hash: Some(content_hash_for(&content)),
                created_at: ts.clone(),
                updated_at: ts.clone(),
                scope: MemoryScope::Shared,
                worktree_id: String::new(),
                branch_name: "main".to_owned(),
                version: 1,
                hit_count: 0,
                last_recalled_at: None,
                supersedes_id: None,
                history: Vec::new(),
                spec: Default::default(),
                score: None,
            };
            upsert_record(db.conn(), &rec)
                .map_err(|err| format!("failed to insert bench record {i}: {err}"))?;
            let vec = provider.embed_single(&format!("{title}\n{content}"));
            put_vector(db.conn(), &id, BENCH_MODEL_ID, &vec, &ts)
                .map_err(|err| format!("failed to insert bench vector {i}: {err}"))?;
        }
    }

    // Open before the first lazy vector load.
    let load_start = Instant::now();
    let mut cfg = VaultConfig::new(&vault_dir);
    cfg.default_embed_model_id = Some(BENCH_MODEL_ID.to_owned());
    let vault = MemoryVault::open_with_config(cfg, provider)
        .map_err(|err| format!("failed to reopen bench vault: {err}"))?;
    let load_ms = round2((load_start.elapsed().as_nanos() as f64) / 1_000_000.0);

    let search_req = SearchRequest {
        project_root: Some(project_root),
        project_slug: None,
        query: Some("SQLite WAL SIMD vector hybrid".to_owned()),
        module: None,
        scope: None,
        scope_filter: Some(ScopeFilter::Auto),
        id: None,
        limit: Some(BENCH_TOP_K as u32),
        min_cosine: Some(0.05),
        check_code_anchors: Some(false),
        track_hits: Some(false),
        include_history: false,
        include_candidates: false,
        track_read: None,
    };

    // Warm up hybrid search.
    for _ in 0..3 {
        let resp = vault
            .search(&search_req)
            .map_err(|err| format!("bench warmup search failed: {err}"))?;
        let _ = black_box(resp.items.len());
    }

    let mut hybrid_samples = Vec::with_capacity(BENCH_HYBRID_ITERATIONS);
    let mut last_hybrid_hits = 0usize;
    for _ in 0..BENCH_HYBRID_ITERATIONS {
        let t0 = Instant::now();
        let resp = vault
            .search(&search_req)
            .map_err(|err| format!("bench hybrid search failed: {err}"))?;
        let elapsed_us = (t0.elapsed().as_nanos() as f64) / 1_000.0;
        last_hybrid_hits = black_box(resp.items.len());
        hybrid_samples.push(elapsed_us);
    }
    let hybrid_stats = compute_stats(&mut hybrid_samples);

    Ok(json!({
        "ok": true,
        "count": count,
        "dim": dim,
        "vectorSearch": {
            "iterations": BENCH_VECTOR_ITERATIONS,
            "topK": BENCH_TOP_K,
            "hits": last_vec_hits,
            "p50Us": vec_stats.p50_us,
            "p95Us": vec_stats.p95_us,
            "meanUs": vec_stats.mean_us,
            "minUs": vec_stats.min_us,
            "maxUs": vec_stats.max_us,
        },
        "hybridSearch": {
            "iterations": BENCH_HYBRID_ITERATIONS,
            "topK": BENCH_TOP_K,
            "indexedVectors": vault.indexed_vector_count(),
            "loadFromSqliteMs": load_ms,
            "hits": last_hybrid_hits,
            "p50Us": hybrid_stats.p50_us,
            "p95Us": hybrid_stats.p95_us,
            "meanUs": hybrid_stats.mean_us,
            "minUs": hybrid_stats.min_us,
            "maxUs": hybrid_stats.max_us,
        }
    }))
}

fn measure(
    iterations: usize,
    mut run: impl FnMut(usize) -> Result<(), String>,
) -> Result<Value, String> {
    let mut samples = Vec::with_capacity(iterations);
    for i in 0..iterations {
        let start = Instant::now();
        run(i)?;
        samples.push(start.elapsed().as_secs_f64() * 1e6);
    }
    let stats = compute_stats(&mut samples);
    Ok(json!({"samples":iterations,"p50Us":stats.p50_us,"p95Us":stats.p95_us}))
}

/// A fresh SQLite vault, synthetic vectors and production SessionStart and search paths.
pub fn run_memory_v2(count: usize, dim: usize) -> Result<Value, String> {
    use crate::hook_cmd::{HookKind, execute_hook_bytes};
    use t3_memory::schema::run_in_immediate_tx;
    let tmp = BenchTempDir::new()?;
    let dir = tmp.0.join("vault");
    let count = count.clamp(10, 10_000);
    let dim = dim.clamp(8, 4096);
    let provider = BenchEmbedProvider::new(dim);
    let writer = MemoryVault::open_offline(&dir).map_err(|e| e.to_string())?;
    let db = VaultDb::open(dir.join("index.sqlite")).map_err(|e| e.to_string())?;
    let mut seeds = Vec::new();
    let seed_project = |i: usize| -> Result<MemoryRecord, String> {
        let root = tmp.0.join(format!("project-{i}"));
        fs::create_dir_all(&root).map_err(|e| e.to_string())?;
        let req:SaveRequest=serde_json::from_value(json!({"projectRoot":root,"title":"发布排障","content":"事务锁 回滚 漂移检测 src/store.rs E_BUSY ::","module":"pitfalls"})).map_err(|e|e.to_string())?;
        writer
            .save(&req)
            .map_err(|e| e.to_string())?
            .item
            .ok_or_else(|| "missing seed".to_owned())
    };
    let populate = |record: &MemoryRecord, range: std::ops::Range<usize>, noise: bool| {
        let mut record = record.clone();
        run_in_immediate_tx(db.conn(), |conn| {
            for i in range {
                if i != 0 {
                    record.id = format!("mem_bench_{}_{i}", record.project_slug);
                    // Every twentieth row duplicates its predecessor.
                    let key = if i.is_multiple_of(20) { i - 1 } else { i };
                    record.title = format!("部署记录 {key}");
                    let topic = if noise {
                        "回滚 回滚 回滚"
                    } else {
                        match key % 10 {
                            1 => "数据库事务锁",
                            2 => "回滚发布",
                            3 => "配置漂移检测",
                            4 => "src/store.rs",
                            5 => "E_BUSY ::",
                            _ => "缓存分区 容量检查",
                        }
                    };
                    record.content = format!("第 {key} 次巡检 {topic} 复核发布流程并保存诊断记录");
                    record.content_hash = Some(content_hash_for(&record.content));
                    upsert_record(conn, &record)?;
                }
                let vec = provider.embed_single(&record.content);
                put_vector(conn, &record.id, BENCH_MODEL_ID, &vec, &record.updated_at)?;
            }
            Ok(())
        })
        .map_err(|e| e.to_string())
    };
    for i in 0..10 {
        let seed = seed_project(i)?;
        populate(&seed, 0..count, false)?;
        seeds.push(seed);
    }
    let root = seeds[0].project_root.as_deref().ok_or("missing root")?;
    let hook = measure(20, |i| {
        let payload = json!({"sessionId":format!("cold-{i}"),"projectRoot":root}).to_string();
        let out = execute_hook_bytes(
            HookKind::SessionStart,
            payload.as_bytes(),
            Some(&dir),
            None,
            Some(&tmp.0),
            Some(&tmp.0),
        );
        if out.recalled_ids.is_empty() {
            return Err("SessionStart did not inject any record".into());
        }
        Ok(())
    })?;
    // Same DB and strict VFS on both sides. Separate open latency from the
    // full SessionStart path (identity checks, recent rules and session dedup).
    let open_db = || VaultDb::open_readonly(dir.join("index.sqlite")).map_err(|e| e.to_string());
    let open = measure(20, |_| {
        drop(open_db()?);
        Ok(())
    })?;
    let load = measure(5, |_| {
        let snapshot = open_db()?;
        let index = VectorIndex::load_from_db(snapshot.conn()).map_err(|e| e.to_string())?;
        if index.total_vectors() != count * 10 {
            return Err("incomplete vector fixture".into());
        }
        Ok(())
    })?;
    let reader = MemoryVault::open_readonly_offline(&dir).map_err(|e| e.to_string())?;
    let search = |q: &str| {
        reader
            .search_readonly(&SearchRequest {
                project_root: Some(root.into()),
                query: Some(q.into()),
                limit: Some(10),
                ..Default::default()
            })
            .map_err(|e| e.to_string())
    };
    let mut queries = json!({});
    for q in ["锁", "回滚", "漂移检测", "src/store.rs", "E_BUSY", "::"] {
        queries[q] = measure(30, |_| {
            if search(q)?.items.is_empty() {
                return Err(format!("missing lexical result for {q}"));
            }
            Ok(())
        })?;
    }
    let before = search("回滚 漂移检测")?;
    populate(&seeds[1], count..count + 100, true)?;
    if before.items.len() < 2
        || before != search("回滚 漂移检测")?
        || reader.indexed_vector_count() != 0
    {
        return Err("cross-project ranking or lazy-load assertion failed".into());
    }
    let mut exact = json!({});
    for size in [1000, 5000] {
        let seed = seed_project(size)?;
        populate(&seed, 0..size, false)?;
        let req = t3_memory::ConsolidateRequest {
            project_root: seed.project_root,
            dry_run: Some(true),
            exact_only: Some(true),
            ..Default::default()
        };
        exact[size.to_string()] = measure(5, |_| {
            let result = reader.consolidate(&req).map_err(|e| e.to_string())?;
            if result.pairs.len() != (size - 1) / 20 {
                return Err(format!(
                    "unexpected dedup plan at {size}: {}",
                    result.pairs.len()
                ));
            }
            Ok(())
        })?;
    }
    Ok(
        json!({"ok":true,"suite":"memory-v2","projects":10,"vectorsAtStartup":count*10,"dim":dim,"sessionStart":hook,
        "readonlyOpen":open,"readonlyOpenWithFullVectorLoad":load,"lexical":queries,"exactDryRun":exact,"crossProjectBm25Isolated":true,"offlineLoadedVectors":reader.indexed_vector_count()}),
    )
}
