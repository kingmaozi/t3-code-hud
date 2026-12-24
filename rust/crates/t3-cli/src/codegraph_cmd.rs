//! CLI subcommands for local CodeGraph (`t3-hub codegraph`) and anti-blind-coding
//! sub-session context packs (`t3-hub context-pack`).

use crate::adapter::{default_hub_dir, default_vault_dir};
use serde_json::{Value, json};
use std::collections::HashSet;
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use t3_codegraph::{CodeGraph, SymbolHit};
use t3_core::{T3Result, VerifiedProjectIdentity};
use t3_memory::MemoryVault;
use t3_protocol::memory::{
    MemoryModule, MemoryRecord, ScopeFilter, SearchRequest, is_pinned_or_core,
};

const DEFAULT_CONTEXT_PACK_BUDGET: usize = 4000;
const MIN_CONTEXT_PACK_BUDGET: usize = 600;
const MAX_CONTEXT_PACK_BUDGET: usize = 32_000;

fn next_val(args: &[String], idx: &mut usize, flag: &str) -> Result<String, String> {
    *idx += 1;
    let Some(val) = args.get(*idx) else {
        return Err(format!("missing value for {flag}"));
    };
    if val.trim().is_empty() || val.starts_with("--") || val == "-h" {
        return Err(format!("invalid or missing value for {flag}: {val}"));
    }
    Ok(val.clone())
}

fn resolve_project_identity(
    project_root: Option<&Path>,
) -> Result<VerifiedProjectIdentity, String> {
    let target = match project_root {
        Some(p) => {
            if p.is_absolute() {
                p.to_path_buf()
            } else {
                env::current_dir()
                    .map_err(|e| format!("failed to resolve cwd: {e}"))?
                    .join(p)
            }
        }
        None => env::current_dir().map_err(|e| format!("failed to resolve cwd: {e}"))?,
    };
    let identity = VerifiedProjectIdentity::bind(&target)
        .map_err(|e| format!("failed to bind project root {}: {e}", target.display()))?;
    identity
        .verify_unchanged()
        .map_err(|e| format!("project root verification failed: {e}"))?;
    Ok(identity)
}

fn print_codegraph_help() {
    println!("Usage:");
    println!("  t3-hub codegraph index [--project-root <dir>] [--hub-dir <dir>] [--json]");
    println!(
        "  t3-hub codegraph status [--project-root <dir>] [--hub-dir <dir>] [--refresh] [--json]"
    );
    println!(
        "  t3-hub codegraph search <query> [--project-root <dir>] [--hub-dir <dir>] [--kind <k>] [--path <prefix>] [--limit <n>] [--json]"
    );
    println!(
        "  t3-hub codegraph callers <symbol> [--project-root <dir>] [--hub-dir <dir>] [--depth <d>] [--limit <n>] [--json]"
    );
    println!(
        "  t3-hub codegraph callees <symbol> [--project-root <dir>] [--hub-dir <dir>] [--depth <d>] [--limit <n>] [--json]"
    );
    println!(
        "  t3-hub codegraph impact <symbol> [--project-root <dir>] [--hub-dir <dir>] [--depth <d>] [--limit <n>] [--json]"
    );
    println!("  t3-hub codegraph bloat [--project-root <dir>] [--hub-dir <dir>] [--json]");
}

fn print_context_pack_help() {
    println!("Usage:");
    println!(
        "  t3-hub context-pack [--project-root <dir>] [--query <q>] [--files a.rs,b.ts] [--budget 4000] [--out <file>] [--vault-dir <dir>] [--hub-dir <dir>] [--json]"
    );
}

fn print_json(val: &Value) -> ExitCode {
    match serde_json::to_string_pretty(val) {
        Ok(s) => {
            println!("{s}");
            ExitCode::SUCCESS
        }
        Err(err) => {
            eprintln!("failed to serialize JSON output: {err}");
            ExitCode::from(1)
        }
    }
}

/// Entrypoint for `t3-hub codegraph <subcommand>`.
pub fn run_codegraph_cmd(args: &[String]) -> ExitCode {
    let Some(sub) = args.first().map(String::as_str) else {
        eprintln!(
            "t3-hub codegraph: missing subcommand (index|status|search|callers|callees|impact|bloat)"
        );
        return ExitCode::from(2);
    };
    if matches!(sub, "--help" | "-h") {
        print_codegraph_help();
        return ExitCode::SUCCESS;
    }

    let mut project_root: Option<PathBuf> = None;
    let mut hub_dir: Option<PathBuf> = None;
    let mut kind: Option<String> = None;
    let mut path_prefix: Option<String> = None;
    let mut depth: u32 = if sub == "impact" { 3 } else { 2 };
    let mut limit: usize = 20;
    let mut refresh = false;
    let mut json_out = false;
    let mut positionals: Vec<String> = Vec::new();

    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "--project-root" | "--project" => match next_val(args, &mut i, "--project-root") {
                Ok(v) => project_root = Some(PathBuf::from(v)),
                Err(e) => {
                    eprintln!("t3-hub codegraph: {e}");
                    return ExitCode::from(2);
                }
            },
            "--hub-dir" => match next_val(args, &mut i, "--hub-dir") {
                Ok(v) => hub_dir = Some(PathBuf::from(v)),
                Err(e) => {
                    eprintln!("t3-hub codegraph: {e}");
                    return ExitCode::from(2);
                }
            },
            "--kind" => match next_val(args, &mut i, "--kind") {
                Ok(v) => kind = Some(v),
                Err(e) => {
                    eprintln!("t3-hub codegraph: {e}");
                    return ExitCode::from(2);
                }
            },
            "--path" | "--path-prefix" => match next_val(args, &mut i, "--path") {
                Ok(v) => path_prefix = Some(v),
                Err(e) => {
                    eprintln!("t3-hub codegraph: {e}");
                    return ExitCode::from(2);
                }
            },
            "--depth" => match next_val(args, &mut i, "--depth").and_then(|v| {
                v.parse::<u32>()
                    .map_err(|e| format!("invalid --depth: {e}"))
            }) {
                Ok(d) => depth = d.clamp(1, 4),
                Err(e) => {
                    eprintln!("t3-hub codegraph: {e}");
                    return ExitCode::from(2);
                }
            },
            "--limit" => match next_val(args, &mut i, "--limit").and_then(|v| {
                v.parse::<usize>()
                    .map_err(|e| format!("invalid --limit: {e}"))
            }) {
                Ok(n) => limit = n.clamp(1, 50),
                Err(e) => {
                    eprintln!("t3-hub codegraph: {e}");
                    return ExitCode::from(2);
                }
            },
            "--refresh" => refresh = true,
            "--json" => json_out = true,
            "--help" | "-h" => {
                print_codegraph_help();
                return ExitCode::SUCCESS;
            }
            other if other.starts_with("--") => {
                eprintln!("t3-hub codegraph {sub}: unknown flag: {other}");
                return ExitCode::from(2);
            }
            pos => positionals.push(pos.to_owned()),
        }
        i += 1;
    }

    let identity = match resolve_project_identity(project_root.as_deref()) {
        Ok(id) => id,
        Err(e) => {
            eprintln!("t3-hub codegraph {sub}: {e}");
            return ExitCode::from(1);
        }
    };
    let resolved_hub = hub_dir.unwrap_or_else(default_hub_dir);

    match sub {
        "index" => match CodeGraph::open_or_sync(&resolved_hub, &identity) {
            Ok((cg, sync)) => match cg.status() {
                Ok(status) => {
                    if json_out {
                        print_json(&json!({ "ok": true, "sync": sync, "status": status }))
                    } else {
                        println!(
                            "CodeGraph indexed {} (files={}, symbols={}, edges={}, modules={}, cycles={}, elapsed={}ms)",
                            status.canonical_slug,
                            status.file_count,
                            status.symbol_count,
                            status.edge_count,
                            status.module_count,
                            status.cycle_count,
                            sync.elapsed_ms
                        );
                        println!(
                            "  delta: indexed={}, deleted={}, unchanged={}, overlay={}",
                            sync.indexed_files,
                            sync.deleted_files,
                            sync.unchanged_files,
                            sync.is_worktree_overlay
                        );
                        ExitCode::SUCCESS
                    }
                }
                Err(e) => {
                    eprintln!("t3-hub codegraph index: {e}");
                    ExitCode::from(1)
                }
            },
            Err(e) => {
                eprintln!("t3-hub codegraph index: {e}");
                ExitCode::from(1)
            }
        },
        "status" => {
            let open_res = if refresh {
                CodeGraph::open_or_sync(&resolved_hub, &identity)
                    .map(|(cg, sync)| (Some(cg), Some(sync)))
            } else {
                CodeGraph::open_readonly_offline(&resolved_hub, &identity).map(|opt| (opt, None))
            };
            match open_res {
                Ok((Some(cg), sync)) => match (cg.status(), cg.project_skeleton(8, 6)) {
                    (Ok(status), Ok(skeleton)) => {
                        if json_out {
                            print_json(&json!({
                                "ok": true,
                                "sync": sync,
                                "status": status,
                                "skeleton": skeleton,
                            }))
                        } else {
                            println!(
                                "CodeGraph {} (files={}, symbols={}, edges={}, modules={}, cycles={}, stale={})",
                                status.canonical_slug,
                                status.file_count,
                                status.symbol_count,
                                status.edge_count,
                                status.module_count,
                                status.cycle_count,
                                status.stale
                            );
                            for m in &skeleton.top_modules {
                                println!(
                                    "  - {}: {} files, {} symbols (in={}, out={})",
                                    m.module,
                                    m.file_count,
                                    m.symbol_count,
                                    m.incoming_deps,
                                    m.outgoing_deps
                                );
                            }
                            ExitCode::SUCCESS
                        }
                    }
                    (Err(e), _) | (_, Err(e)) => {
                        eprintln!("t3-hub codegraph status: {e}");
                        ExitCode::from(1)
                    }
                },
                Ok((None, _)) => {
                    if json_out {
                        print_json(&json!({
                            "ok": true,
                            "available": false,
                            "canonicalSlug": identity.canonical_slug(),
                        }))
                    } else {
                        println!(
                            "CodeGraph not indexed yet for {}. Run `t3-hub codegraph index`.",
                            identity.canonical_slug()
                        );
                        ExitCode::SUCCESS
                    }
                }
                Err(e) => {
                    eprintln!("t3-hub codegraph status: {e}");
                    ExitCode::from(1)
                }
            }
        }
        "search" => {
            let query = positionals.join(" ");
            if query.trim().is_empty() {
                eprintln!("t3-hub codegraph search: missing <query>");
                return ExitCode::from(2);
            }
            let Ok((cg, sync)) = CodeGraph::open_or_sync(&resolved_hub, &identity) else {
                eprintln!("t3-hub codegraph search: failed to open or sync CodeGraph");
                return ExitCode::from(1);
            };
            let fetch_limit = if path_prefix.is_some() {
                limit.saturating_mul(3).clamp(1, 50)
            } else {
                limit
            };
            match cg.search(&query, None, kind.as_deref(), fetch_limit) {
                Ok(mut hits) => {
                    if let Some(prefix) = path_prefix
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                    {
                        let norm = prefix.trim_start_matches("./");
                        hits.retain(|h| h.rel_path.starts_with(norm));
                    }
                    hits.truncate(limit);
                    if json_out {
                        print_json(&json!({
                            "ok": true,
                            "query": query,
                            "stale": sync.skipped_lock_busy,
                            "count": hits.len(),
                            "items": hits,
                        }))
                    } else {
                        for h in &hits {
                            println!(
                                "[{}] {} ({}:{}, callers={}) — {}",
                                h.kind,
                                h.qualified_name,
                                h.rel_path,
                                h.line_start,
                                h.caller_count,
                                h.signature
                            );
                        }
                        ExitCode::SUCCESS
                    }
                }
                Err(e) => {
                    eprintln!("t3-hub codegraph search: {e}");
                    ExitCode::from(1)
                }
            }
        }
        "callers" | "callees" => {
            let symbol = positionals.join(" ");
            if symbol.trim().is_empty() {
                eprintln!("t3-hub codegraph {sub}: missing <symbol>");
                return ExitCode::from(2);
            }
            let Ok((cg, sync)) = CodeGraph::open_or_sync(&resolved_hub, &identity) else {
                eprintln!("t3-hub codegraph {sub}: failed to open or sync CodeGraph");
                return ExitCode::from(1);
            };
            let res = if sub == "callers" {
                cg.callers(&symbol, depth, limit)
            } else {
                cg.callees(&symbol, depth, limit)
            };
            match res {
                Ok(items) => {
                    if json_out {
                        print_json(&json!({
                            "ok": true,
                            "symbol": symbol,
                            "depth": depth,
                            "stale": sync.skipped_lock_busy,
                            "count": items.len(),
                            "items": items,
                        }))
                    } else {
                        for e in &items {
                            println!(
                                "d={} [{}] {} ({}:{}) -> {}",
                                e.depth,
                                e.edge_kind,
                                e.src_name,
                                e.src_rel_path,
                                e.line,
                                e.dst_name
                            );
                        }
                        ExitCode::SUCCESS
                    }
                }
                Err(e) => {
                    eprintln!("t3-hub codegraph {sub}: {e}");
                    ExitCode::from(1)
                }
            }
        }
        "impact" => {
            let symbol = positionals.join(" ");
            if symbol.trim().is_empty() {
                eprintln!("t3-hub codegraph impact: missing <symbol>");
                return ExitCode::from(2);
            }
            let Ok((cg, sync)) = CodeGraph::open_or_sync(&resolved_hub, &identity) else {
                eprintln!("t3-hub codegraph impact: failed to open or sync CodeGraph");
                return ExitCode::from(1);
            };
            match cg.impact(&symbol, depth) {
                Ok(mut report) => {
                    report.affected_symbols.truncate(limit);
                    if json_out {
                        print_json(&json!({
                            "ok": true,
                            "stale": sync.skipped_lock_busy,
                            "report": report,
                        }))
                    } else {
                        println!(
                            "Impact for `{}`: risk={} ({} affected files, {} modules, {} edges)",
                            report.target,
                            report.risk_level,
                            report.affected_files.len(),
                            report.affected_modules.len(),
                            report.affected_symbols.len()
                        );
                        for f in &report.affected_files {
                            println!("  file: {f}");
                        }
                        ExitCode::SUCCESS
                    }
                }
                Err(e) => {
                    eprintln!("t3-hub codegraph impact: {e}");
                    ExitCode::from(1)
                }
            }
        }
        "bloat" => {
            let Ok((cg, sync)) = CodeGraph::open_or_sync(&resolved_hub, &identity) else {
                eprintln!("t3-hub codegraph bloat: failed to open or sync CodeGraph");
                return ExitCode::from(1);
            };
            match cg.bloat_signals() {
                Ok(bloat) => {
                    if json_out {
                        print_json(&json!({
                            "ok": true,
                            "stale": sync.skipped_lock_busy,
                            "bloat": bloat,
                        }))
                    } else {
                        println!(
                            "Bloat signals: oversizedFiles={}, oversizedFunctions={}, highParamFunctions={}, duplicateWheels={}, moduleCycles={}",
                            bloat.oversized_files.len(),
                            bloat.oversized_functions.len(),
                            bloat.high_param_functions.len(),
                            bloat.duplicate_wheels.len(),
                            bloat.module_cycles.len()
                        );
                        for c in &bloat.module_cycles {
                            println!("  cycle({}): {}", c.size, c.modules.join(" -> "));
                        }
                        for f in bloat.oversized_files.iter().take(10) {
                            println!("  large file: {} ({} lines)", f.rel_path, f.line_count);
                        }
                        for d in bloat.duplicate_wheels.iter().take(10) {
                            println!(
                                "  duplicate wheel ({} lines): {}",
                                d.line_span,
                                d.locations.join(", ")
                            );
                        }
                        ExitCode::SUCCESS
                    }
                }
                Err(e) => {
                    eprintln!("t3-hub codegraph bloat: {e}");
                    ExitCode::from(1)
                }
            }
        }
        other => {
            eprintln!("t3-hub codegraph: unknown subcommand: {other}");
            ExitCode::from(2)
        }
    }
}

/// Built context-pack output for isolated worktrees, delegates, and sub-sessions.
#[derive(Debug, Clone)]
pub struct ContextPackOutput {
    pub markdown: String,
    pub payload: Value,
}

/// Builds a bounded, self-contained anti-blind-coding context pack combining Vault A
/// protected rules/pitfalls + query memories + CodeGraph skeleton, symbols, callers,
/// impact, and bloat signals for touched files.
pub fn build_context_pack(
    identity: &VerifiedProjectIdentity,
    hub_dir: &Path,
    vault_dir: &Path,
    query: Option<&str>,
    files: &[String],
    budget_chars: usize,
) -> T3Result<ContextPackOutput> {
    let budget = budget_chars.clamp(MIN_CONTEXT_PACK_BUDGET, MAX_CONTEXT_PACK_BUDGET);
    let root_str = identity.canonical_root().to_string_lossy().into_owned();

    // 1. CodeGraph incremental sync + skeleton + bloat
    let (cg, sync) = CodeGraph::open_or_sync(hub_dir, identity)?;
    let status = cg.status()?;
    let skeleton = cg.project_skeleton(8, 6)?;
    let bloat = cg.bloat_signals()?;

    // 2. Vault A read-only lookup (never creates missing vault)
    let mut guardrails: Vec<MemoryRecord> = Vec::new();
    let mut query_memories: Vec<MemoryRecord> = Vec::new();
    let mut seen_mem_ids: HashSet<String> = HashSet::new();

    let vault_db = vault_dir.join("index.sqlite");
    if fs::symlink_metadata(&vault_db)
        .is_ok_and(|m| !m.file_type().is_symlink() && m.file_type().is_file())
        && let Ok(vault) = MemoryVault::open_readonly_offline(vault_dir)
    {
        if let Ok(ss) = vault.session_start_with_identity(identity, 16)
            && ss.ok
        {
            for rec in ss.items {
                if (is_pinned_or_core(&rec)
                    || matches!(
                        rec.module,
                        MemoryModule::Constraints | MemoryModule::Pitfalls
                    ))
                    && seen_mem_ids.insert(rec.id.clone())
                {
                    guardrails.push(rec);
                }
            }
            guardrails.sort_by_key(|r| {
                if is_pinned_or_core(r) {
                    0
                } else if r.module == MemoryModule::Constraints {
                    1
                } else {
                    2
                }
            });
            guardrails.truncate(6);
        }

        if let Some(q) = query.map(str::trim).filter(|s| !s.is_empty()) {
            let req = SearchRequest {
                project_root: Some(root_str.clone()),
                project_slug: None,
                query: Some(q.to_owned()),
                module: None,
                scope: None,
                scope_filter: Some(ScopeFilter::Auto),
                id: None,
                limit: Some(8),
                min_cosine: Some(0.35),
                check_code_anchors: Some(false),
                track_hits: Some(false),
                include_history: false,
                include_candidates: false,
                track_read: None,
            };
            if let Ok(sr) = vault.search_with_identity(identity, &req)
                && sr.ok
            {
                for rec in sr.items {
                    if !seen_mem_ids.insert(rec.id.clone()) {
                        continue;
                    }
                    if is_pinned_or_core(&rec)
                        || matches!(
                            rec.module,
                            MemoryModule::Constraints | MemoryModule::Pitfalls
                        )
                    {
                        guardrails.push(rec);
                    } else {
                        query_memories.push(rec);
                    }
                }
                guardrails.truncate(8);
                query_memories.truncate(6);
            }
        }
    }

    // 3. Query-matched CodeGraph symbols + impact
    let mut matched_symbols: Vec<SymbolHit> = Vec::new();
    let mut top_impact: Option<t3_codegraph::ImpactReport> = None;
    if let Some(q) = query.map(str::trim).filter(|s| !s.is_empty()) {
        matched_symbols = cg.search(q, None, None, 10)?;
        if let Some(first) = matched_symbols.first()
            && let Ok(imp) = cg.impact(&first.id, 2)
        {
            top_impact = Some(imp);
        }
    }

    // 4. Touched files analysis (symbols + bloat warnings)
    let mut file_sections: Vec<Value> = Vec::new();
    for raw_file in files {
        let norm = raw_file.trim().trim_start_matches("./");
        if norm.is_empty() {
            continue;
        }
        let fname = Path::new(norm)
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or(norm);
        let mut syms = cg.search(fname, None, None, 20).unwrap_or_default();
        syms.retain(|s| s.rel_path == norm || s.rel_path.ends_with(norm));
        syms.truncate(8);
        let oversized = bloat.oversized_files.iter().any(|f| f.rel_path == norm);
        file_sections.push(json!({
            "file": norm,
            "oversized": oversized,
            "symbols": syms,
        }));
    }

    // 5. Render bounded Markdown with proportional per-section budgets so guardrails
    //    always retain >= 20% of the total budget while never starving CodeGraph sections.
    fn render_capped(heading: &str, lines: &[String], cap: usize) -> (Option<String>, usize) {
        if lines.is_empty() || cap < heading.chars().count().saturating_add(12) {
            return (None, 0);
        }
        let mut out = String::from(heading);
        let mut used = out.chars().count();
        for (idx, line) in lines.iter().enumerate() {
            let needed = 1 + line.chars().count();
            if used + needed <= cap {
                out.push('\n');
                out.push_str(line);
                used += needed;
            } else if idx == 0 {
                let avail = cap.saturating_sub(used + 4);
                if avail >= 16 {
                    out.push('\n');
                    let clipped: String = line.chars().take(avail).collect();
                    out.push_str(&clipped);
                    out.push_str("...");
                    used = out.chars().count();
                }
                break;
            } else {
                break;
            }
        }
        (Some(out), used)
    }

    let mut sections: Vec<String> = Vec::new();
    let wt = identity.worktree();
    let header = format!(
        "# T3 Context Pack: {}\n- Root: `{}` (branch=`{}`, worktree=`{}`)\n- CodeGraph: {} files, {} symbols, {} edges, {} modules, {} cycles (sync={}ms)",
        identity.canonical_slug(),
        root_str,
        wt.branch_name,
        if wt.is_linked_worktree {
            wt.worktree_id.as_str()
        } else {
            "base"
        },
        status.file_count,
        status.symbol_count,
        status.edge_count,
        status.module_count,
        status.cycle_count,
        sync.elapsed_ms
    );
    let header_chars = header.chars().count();
    sections.push(header);

    let body_budget = budget.saturating_sub(header_chars + 24);
    let mut carryover: usize = 0;

    let mut guardrail_lines: Vec<String> = Vec::new();
    for r in &guardrails {
        let pin = if is_pinned_or_core(r) {
            "[pinned] "
        } else {
            ""
        };
        let snippet: String = r.content.replace('\n', " ").chars().take(120).collect();
        guardrail_lines.push(format!(
            "- {pin}[{}] {}: {}",
            r.module.as_str(),
            r.title,
            snippet
        ));
    }
    let guardrail_cap = (body_budget * 32 / 100).max(budget / 5);
    let (guardrail_sec, guardrail_used) = render_capped(
        "## Guardrails (Constraints & Pitfalls)",
        &guardrail_lines,
        guardrail_cap,
    );
    carryover = carryover.saturating_add(guardrail_cap.saturating_sub(guardrail_used));
    if let Some(sec) = guardrail_sec {
        sections.push(sec);
    }

    let mut skeleton_lines: Vec<String> = Vec::new();
    for m in skeleton.top_modules.iter().take(6) {
        skeleton_lines.push(format!(
            "- `{}`: {} files, {} symbols (in={}, out={})",
            m.module, m.file_count, m.symbol_count, m.incoming_deps, m.outgoing_deps
        ));
    }
    if !skeleton.hub_symbols.is_empty() {
        skeleton_lines.push(format!("- Key hubs: {}", skeleton.hub_symbols.join("; ")));
    }
    if !bloat.module_cycles.is_empty() {
        let cycles: Vec<String> = bloat
            .module_cycles
            .iter()
            .take(3)
            .map(|c| c.modules.join(" -> "))
            .collect();
        skeleton_lines.push(format!("- WARNING cycles: {}", cycles.join(" | ")));
    }
    let skeleton_target = body_budget * 22 / 100;
    let skeleton_cap = skeleton_target.saturating_add(carryover / 2);
    let (skeleton_sec, skeleton_used) = render_capped(
        "## CodeGraph Module Skeleton",
        &skeleton_lines,
        skeleton_cap,
    );
    carryover = carryover
        .saturating_add(skeleton_target)
        .saturating_sub(skeleton_used);
    if let Some(sec) = skeleton_sec {
        sections.push(sec);
    }

    let mut symbol_lines: Vec<String> = Vec::new();
    for s in matched_symbols.iter().take(8) {
        let sig: String = s.signature.chars().take(80).collect();
        symbol_lines.push(format!(
            "- [{}] `{}` ({}:{}, callers={}): {}",
            s.kind, s.qualified_name, s.rel_path, s.line_start, s.caller_count, sig
        ));
    }
    if let Some(imp) = &top_impact {
        symbol_lines.push(format!(
            "- Blast radius for `{}`: risk={}, affectedFiles={}",
            imp.target,
            imp.risk_level,
            imp.affected_files
                .iter()
                .take(6)
                .cloned()
                .collect::<Vec<_>>()
                .join(", ")
        ));
    }
    let symbol_target = body_budget * 26 / 100;
    let symbol_cap = symbol_target.saturating_add(carryover / 2);
    let (symbol_sec, symbol_used) =
        render_capped("## Matched Code Symbols", &symbol_lines, symbol_cap);
    carryover = carryover
        .saturating_add(symbol_target)
        .saturating_sub(symbol_used);
    if let Some(sec) = symbol_sec {
        sections.push(sec);
    }

    let mut mem_lines: Vec<String> = Vec::new();
    for r in query_memories.iter().take(5) {
        let snippet: String = r.content.replace('\n', " ").chars().take(120).collect();
        mem_lines.push(format!(
            "- [{}] {}: {}",
            r.module.as_str(),
            r.title,
            snippet
        ));
    }
    let mem_target = body_budget * 10 / 100;
    let mem_cap = mem_target.saturating_add(carryover / 2);
    let (mem_sec, mem_used) = render_capped("## Related Project Memories", &mem_lines, mem_cap);
    carryover = carryover
        .saturating_add(mem_target)
        .saturating_sub(mem_used);
    if let Some(sec) = mem_sec {
        sections.push(sec);
    }

    let mut file_lines: Vec<String> = Vec::new();
    for fs_val in &file_sections {
        let file = fs_val["file"].as_str().unwrap_or("");
        let oversized = fs_val["oversized"].as_bool().unwrap_or(false);
        let sym_count = fs_val["symbols"].as_array().map_or(0, Vec::len);
        let warn = if oversized { " [OVERSIZED FILE]" } else { "" };
        file_lines.push(format!("- `{file}`{warn}: {sym_count} matched symbol(s)"));
    }
    let file_cap = (body_budget * 10 / 100).saturating_add(carryover);
    let (file_sec, _) = render_capped("## Touched Files Snapshot", &file_lines, file_cap);
    if let Some(sec) = file_sec {
        sections.push(sec);
    }

    let mut markdown = sections.join("\n\n");
    if markdown.chars().count() > budget {
        let truncated: String = markdown.chars().take(budget.saturating_sub(18)).collect();
        markdown = format!("{truncated}\n...(truncated)");
    }

    let payload = json!({
        "ok": true,
        "projectSlug": identity.canonical_slug(),
        "projectRoot": root_str,
        "budget": budget,
        "markdownChars": markdown.chars().count(),
        "status": status,
        "guardrailCount": guardrails.len(),
        "memoryCount": query_memories.len(),
        "symbolCount": matched_symbols.len(),
        "topImpact": top_impact,
        "touchedFiles": file_sections,
        "markdown": markdown,
    });

    Ok(ContextPackOutput { markdown, payload })
}

/// Entrypoint for `t3-hub context-pack`.
pub fn run_context_pack_cmd(args: &[String]) -> ExitCode {
    let mut project_root: Option<PathBuf> = None;
    let mut hub_dir: Option<PathBuf> = None;
    let mut vault_dir: Option<PathBuf> = None;
    let mut query: Option<String> = None;
    let mut files: Vec<String> = Vec::new();
    let mut budget = DEFAULT_CONTEXT_PACK_BUDGET;
    let mut out_path: Option<PathBuf> = None;
    let mut json_out = false;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--project-root" | "--project" => match next_val(args, &mut i, "--project-root") {
                Ok(v) => project_root = Some(PathBuf::from(v)),
                Err(e) => {
                    eprintln!("t3-hub context-pack: {e}");
                    return ExitCode::from(2);
                }
            },
            "--hub-dir" => match next_val(args, &mut i, "--hub-dir") {
                Ok(v) => hub_dir = Some(PathBuf::from(v)),
                Err(e) => {
                    eprintln!("t3-hub context-pack: {e}");
                    return ExitCode::from(2);
                }
            },
            "--vault-dir" | "--vault" => match next_val(args, &mut i, "--vault-dir") {
                Ok(v) => vault_dir = Some(PathBuf::from(v)),
                Err(e) => {
                    eprintln!("t3-hub context-pack: {e}");
                    return ExitCode::from(2);
                }
            },
            "--query" | "-q" => match next_val(args, &mut i, "--query") {
                Ok(v) => query = Some(v),
                Err(e) => {
                    eprintln!("t3-hub context-pack: {e}");
                    return ExitCode::from(2);
                }
            },
            "--files" => match next_val(args, &mut i, "--files") {
                Ok(v) => {
                    for part in v.split(',') {
                        let t = part.trim();
                        if !t.is_empty() {
                            files.push(t.to_owned());
                        }
                    }
                }
                Err(e) => {
                    eprintln!("t3-hub context-pack: {e}");
                    return ExitCode::from(2);
                }
            },
            "--budget" => match next_val(args, &mut i, "--budget").and_then(|v| {
                v.parse::<usize>()
                    .map_err(|e| format!("invalid --budget: {e}"))
            }) {
                Ok(b) => budget = b,
                Err(e) => {
                    eprintln!("t3-hub context-pack: {e}");
                    return ExitCode::from(2);
                }
            },
            "--out" => match next_val(args, &mut i, "--out") {
                Ok(v) => out_path = Some(PathBuf::from(v)),
                Err(e) => {
                    eprintln!("t3-hub context-pack: {e}");
                    return ExitCode::from(2);
                }
            },
            "--json" => json_out = true,
            "--help" | "-h" => {
                print_context_pack_help();
                return ExitCode::SUCCESS;
            }
            other => {
                eprintln!("t3-hub context-pack: unknown argument: {other}");
                return ExitCode::from(2);
            }
        }
        i += 1;
    }

    let identity = match resolve_project_identity(project_root.as_deref()) {
        Ok(id) => id,
        Err(e) => {
            eprintln!("t3-hub context-pack: {e}");
            return ExitCode::from(1);
        }
    };
    let explicit_hub = hub_dir.is_some();
    let resolved_hub = hub_dir.unwrap_or_else(default_hub_dir);
    let resolved_vault = vault_dir.unwrap_or_else(|| {
        if explicit_hub {
            resolved_hub.join("memory")
        } else {
            default_vault_dir()
        }
    });

    match build_context_pack(
        &identity,
        &resolved_hub,
        &resolved_vault,
        query.as_deref(),
        &files,
        budget,
    ) {
        Ok(pack) => {
            if let Some(dest) = out_path {
                let content = if json_out {
                    match serde_json::to_string_pretty(&pack.payload) {
                        Ok(s) => s,
                        Err(e) => {
                            eprintln!("t3-hub context-pack: serialize error: {e}");
                            return ExitCode::from(1);
                        }
                    }
                } else {
                    pack.markdown.clone()
                };
                if let Some(parent) = dest.parent()
                    && !parent.as_os_str().is_empty()
                    && let Err(e) = fs::create_dir_all(parent)
                {
                    eprintln!("t3-hub context-pack: failed to create output dir: {e}");
                    return ExitCode::from(1);
                }
                if let Err(e) = fs::write(&dest, content) {
                    eprintln!(
                        "t3-hub context-pack: failed to write {}: {e}",
                        dest.display()
                    );
                    return ExitCode::from(1);
                }
                if json_out {
                    print_json(&json!({
                        "ok": true,
                        "outPath": dest.to_string_lossy(),
                        "markdownChars": pack.markdown.chars().count(),
                    }))
                } else {
                    println!(
                        "Wrote context pack ({} chars) to {}",
                        pack.markdown.chars().count(),
                        dest.display()
                    );
                    ExitCode::SUCCESS
                }
            } else if json_out {
                print_json(&pack.payload)
            } else {
                println!("{}", pack.markdown);
                ExitCode::SUCCESS
            }
        }
        Err(e) => {
            eprintln!("t3-hub context-pack: {e}");
            ExitCode::from(1)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use t3_protocol::memory::SaveRequest;

    struct TmpDir(PathBuf);

    impl TmpDir {
        fn new(label: &str) -> Result<Self, Box<dyn std::error::Error>> {
            static SEQ: AtomicUsize = AtomicUsize::new(0);
            let n = SEQ.fetch_add(1, Ordering::Relaxed);
            let dir = env::temp_dir().join(format!("t3-cg-cmd-{label}-{}-{n}", std::process::id()));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(&dir)?;
            Ok(Self(fs::canonicalize(&dir)?))
        }
    }

    impl Drop for TmpDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn context_pack_combines_vault_guardrails_and_codegraph_within_budget()
    -> Result<(), Box<dyn std::error::Error>> {
        let tmp = TmpDir::new("pack")?;
        let proj = tmp.0.join("repo");
        let hub = tmp.0.join("hub");
        let vault_dir = hub.join("memory");
        fs::create_dir_all(proj.join("src"))?;
        fs::write(
            proj.join("src/engine.rs"),
            "pub fn verify_and_finalize(input: &str) -> bool { check_rules(input) }\nfn check_rules(s: &str) -> bool { !s.is_empty() }\n",
        )?;
        fs::write(
            proj.join("src/api.rs"),
            "use crate::engine::verify_and_finalize;\npub fn submit_job() -> bool { verify_and_finalize(\"ok\") }\n",
        )?;

        let vault = MemoryVault::open_offline(&vault_dir)?;
        let saved = vault.save(&SaveRequest {
            project_root: Some(proj.to_string_lossy().into_owned()),
            project_slug: None,
            id: None,
            supersedes_id: None,
            module: Some(MemoryModule::Constraints),
            kind: Some("constraint".to_owned()),
            title: "Never restart T3".to_owned(),
            content: "Preserve live host state at all times.".to_owned(),
            agent: Some("user".to_owned()),
            tags: vec!["pinned".to_owned()],
            scope: None,
            worktree_id: None,
            branch_name: None,
            record_history: None,
            reject_protected_supersedes: None,
            conflict_guard: None,
            spec: Default::default(),
            auto_evolve: None,
        })?;
        assert!(saved.ok);
        drop(vault);

        let identity = VerifiedProjectIdentity::bind(&proj)?;
        let pack = build_context_pack(
            &identity,
            &hub,
            &vault_dir,
            Some("verify_and_finalize"),
            &["src/engine.rs".to_owned()],
            2500,
        )?;
        assert!(pack.markdown.chars().count() <= 2500);
        assert!(pack.markdown.contains("Never restart T3"));
        assert!(pack.markdown.contains("verify_and_finalize"));
        assert!(pack.markdown.contains("src/engine.rs"));
        assert_eq!(pack.payload["guardrailCount"], 1);
        assert!(pack.payload["symbolCount"].as_u64().unwrap_or(0) >= 1);
        Ok(())
    }
}
