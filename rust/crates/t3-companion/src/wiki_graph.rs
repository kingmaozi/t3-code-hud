//! Structured, sanitized `architectureGraph` and `handoffBrief` for Private Wiki.
//!
//! Stored in `companion_wiki_docs` under private slugs (`architecture-graph`,
//! `handoff-brief`) that are never exported as `.md` files and never included in
//! `docs[]`. Every string field is scrubbed through live `forgotten_rules` and
//! `SessionVault::redact`, and all file anchors enforce strict relative-path rules.
use crate::{RedactionOutcome, Result, ScopeKey, SessionVault, Store, wiki};
use rusqlite::Connection;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};

pub(crate) const GRAPH_SLUG: &str = "architecture-graph";
pub(crate) const GRAPH_TITLE: &str = "架构与动线图谱";
pub(crate) const HANDOFF_SLUG: &str = "handoff-brief";
pub(crate) const HANDOFF_TITLE: &str = "项目快速交接包";

pub(crate) const MAX_GRAPH_BYTES: usize = 24_576;
pub(crate) const MAX_HANDOFF_BYTES: usize = 12_288;
const MAX_AI_HANDOFF_MD_BYTES: usize = 4_096;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct GraphLayer {
    pub id: String,
    pub label: String,
    pub order: u8,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct GraphAnchor {
    pub path: String,
    pub role: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct GraphNode {
    pub id: String,
    pub title: String,
    pub subtitle: String,
    pub layer_id: String,
    pub column: u8,
    pub status: String,
    pub completion_pct: u8,
    pub idea: String,
    pub redlines: Vec<String>,
    pub anchors: Vec<GraphAnchor>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct GraphEdge {
    pub id: String,
    pub from: String,
    pub to: String,
    pub verb: String,
    pub flow_ids: Vec<String>,
    pub feedback: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct GraphFlow {
    pub id: String,
    pub label: String,
    pub summary: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ArchitectureGraph {
    pub source: String,
    pub summary: String,
    pub layers: Vec<GraphLayer>,
    pub nodes: Vec<GraphNode>,
    pub edges: Vec<GraphEdge>,
    pub flows: Vec<GraphFlow>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct HandoffBrief {
    pub source: String,
    pub one_liner: String,
    pub branch: String,
    pub overall_completion_pct: u8,
    pub main_flows: Vec<String>,
    pub done_summary: Vec<String>,
    pub next_steps: Vec<String>,
    pub redlines: Vec<String>,
    pub ai_handoff_md: String,
}

#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct RawGraphLayer {
    id: String,
    label: String,
    order: Option<i64>,
}

#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct RawGraphAnchor {
    path: String,
    role: String,
}

#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct RawGraphNode {
    id: String,
    title: String,
    subtitle: String,
    #[serde(alias = "layer_id")]
    layer_id: String,
    column: Option<i64>,
    status: String,
    #[serde(alias = "completion_pct")]
    completion_pct: Option<f64>,
    idea: String,
    redlines: Vec<String>,
    anchors: Vec<RawGraphAnchor>,
}

#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct RawGraphEdge {
    id: String,
    #[serde(alias = "source")]
    from: String,
    #[serde(alias = "target")]
    to: String,
    verb: String,
    #[serde(alias = "flow_ids")]
    flow_ids: Vec<String>,
    feedback: bool,
}

#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct RawGraphFlow {
    id: String,
    label: String,
    summary: String,
}

#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct RawArchitectureGraph {
    source: Option<String>,
    summary: String,
    layers: Vec<RawGraphLayer>,
    nodes: Vec<RawGraphNode>,
    edges: Vec<RawGraphEdge>,
    flows: Vec<RawGraphFlow>,
}

#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct RawHandoffBrief {
    source: Option<String>,
    #[serde(alias = "one_liner")]
    one_liner: String,
    branch: String,
    #[serde(alias = "overall_completion_pct")]
    overall_completion_pct: Option<f64>,
    #[serde(alias = "main_flows")]
    main_flows: Vec<String>,
    #[serde(alias = "done_summary")]
    done_summary: Vec<String>,
    #[serde(alias = "next_steps")]
    next_steps: Vec<String>,
    redlines: Vec<String>,
    #[serde(alias = "ai_handoff_md")]
    ai_handoff_md: String,
}

trait TextCleaner {
    fn clean_text(&mut self, raw: &str) -> Result<String>;
    fn clean_md(&mut self, raw: &str) -> Result<String>;
}

struct StoreCleaner<'a> {
    db: &'a mut Store,
    scope: &'a ScopeKey,
}

impl TextCleaner for StoreCleaner<'_> {
    fn clean_text(&mut self, raw: &str) -> Result<String> {
        wiki::clean_text(self.db, self.scope, raw)
    }

    fn clean_md(&mut self, raw: &str) -> Result<String> {
        wiki::clean_markdown_lines(self.db, self.scope, raw)
    }
}

struct TxCleaner<'a> {
    conn: &'a Connection,
    vault: &'a mut SessionVault,
    scope: &'a ScopeKey,
}

impl TextCleaner for TxCleaner<'_> {
    fn clean_text(&mut self, raw: &str) -> Result<String> {
        if wiki::is_forgotten_for_wiki_conn(self.conn, self.scope, raw)? {
            return Ok(String::new());
        }
        match self.vault.redact(raw) {
            RedactionOutcome::Masked { text, kinds } if kinds.is_empty() => Ok(text),
            _ => Ok(String::new()),
        }
    }

    fn clean_md(&mut self, raw: &str) -> Result<String> {
        wiki::clean_markdown_lines_conn(self.conn, self.vault, self.scope, raw)
    }
}

fn clip_chars(s: &str, max: usize) -> String {
    s.chars().take(max).collect()
}

fn clip_bytes(s: &str, max: usize) -> &str {
    &s[..s.floor_char_boundary(max.min(s.len()))]
}

fn collapse_ws(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn clean_inline(cleaner: &mut impl TextCleaner, raw: &str, max_chars: usize) -> Result<String> {
    let safe = cleaner.clean_text(raw)?;
    let collapsed = collapse_ws(&safe);
    Ok(clip_chars(&collapsed, max_chars))
}

fn clean_id(cleaner: &mut impl TextCleaner, raw: &str) -> Result<String> {
    let safe = cleaner.clean_text(raw)?;
    let filtered: String = safe
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-')
        .take(32)
        .collect();
    Ok(filtered)
}

pub(crate) fn is_safe_relative_path(raw: &str) -> bool {
    let p = raw.trim();
    if p.is_empty() || p.chars().count() > 200 {
        return false;
    }
    if p.starts_with('/') || p.starts_with('\\') || p.starts_with('~') {
        return false;
    }
    !crate::workspace::is_denied_rel_path(p)
}

fn default_layers() -> Vec<GraphLayer> {
    vec![
        GraphLayer {
            id: "L1".to_owned(),
            label: "交互与入口".to_owned(),
            order: 0,
        },
        GraphLayer {
            id: "L2".to_owned(),
            label: "核心业务与编排".to_owned(),
            order: 1,
        },
        GraphLayer {
            id: "L3".to_owned(),
            label: "数据存储与外部依赖".to_owned(),
            order: 2,
        },
    ]
}

fn normalize_status(raw: &str) -> String {
    match raw.trim().to_ascii_lowercase().as_str() {
        "done" => "done".to_owned(),
        "risk" => "risk".to_owned(),
        _ => "wip".to_owned(),
    }
}

fn clamp_pct(raw: Option<f64>) -> u8 {
    match raw {
        Some(v) if v.is_finite() => v.round().clamp(0.0, 100.0) as u8,
        _ => 0,
    }
}

fn clamp_column(raw: Option<i64>) -> u8 {
    raw.unwrap_or(0).clamp(0, 2) as u8
}

fn normalize_graph(
    cleaner: &mut impl TextCleaner,
    raw: RawArchitectureGraph,
    forced_source: &str,
) -> Result<Option<ArchitectureGraph>> {
    let summary = clean_inline(cleaner, &raw.summary, 160)?;

    let mut seen_layers = HashSet::new();
    let mut layers_indexed: Vec<(i64, usize, GraphLayer)> = Vec::new();
    for (idx, layer) in raw.layers.into_iter().enumerate() {
        if layers_indexed.len() >= 4 {
            break;
        }
        let id = clean_id(cleaner, &layer.id)?;
        let label = clean_inline(cleaner, &layer.label, 40)?;
        if id.is_empty() || label.is_empty() || !seen_layers.insert(id.clone()) {
            continue;
        }
        let ord = layer.order.unwrap_or(idx as i64).clamp(0, 16);
        layers_indexed.push((
            ord,
            idx,
            GraphLayer {
                id,
                label,
                order: ord.clamp(0, 3) as u8,
            },
        ));
    }
    layers_indexed.sort_by_key(|(ord, idx, _)| (*ord, *idx));
    let mut layers: Vec<GraphLayer> = layers_indexed
        .into_iter()
        .enumerate()
        .map(|(i, (_, _, mut l))| {
            l.order = i as u8;
            l
        })
        .collect();
    if layers.is_empty() {
        layers = default_layers();
    }
    let layer_ids: HashSet<String> = layers.iter().map(|l| l.id.clone()).collect();
    let fallback_layer = if layer_ids.contains("L2") {
        "L2".to_owned()
    } else {
        layers[0].id.clone()
    };

    let mut seen_nodes = HashSet::new();
    let mut nodes = Vec::new();
    for node in raw.nodes {
        if nodes.len() >= 9 {
            break;
        }
        let id = clean_id(cleaner, &node.id)?;
        let title = clean_inline(cleaner, &node.title, 40)?;
        if id.is_empty() || title.is_empty() || !seen_nodes.insert(id.clone()) {
            continue;
        }
        let subtitle = clean_inline(cleaner, &node.subtitle, 64)?;
        let candidate_layer = clean_id(cleaner, &node.layer_id)?;
        let layer_id = if layer_ids.contains(&candidate_layer) {
            candidate_layer
        } else {
            fallback_layer.clone()
        };
        let column = clamp_column(node.column);
        let status = normalize_status(&node.status);
        let completion_pct = clamp_pct(node.completion_pct);
        let idea = clean_inline(cleaner, &node.idea, 240)?;

        let mut redlines = Vec::new();
        for rl in node.redlines {
            if redlines.len() >= 3 {
                break;
            }
            let safe_rl = clean_inline(cleaner, &rl, 120)?;
            if !safe_rl.is_empty() && !redlines.contains(&safe_rl) {
                redlines.push(safe_rl);
            }
        }

        let mut anchors = Vec::new();
        let mut seen_paths = HashSet::new();
        for anchor in node.anchors {
            if anchors.len() >= 4 {
                break;
            }
            let safe_path = clean_inline(cleaner, &anchor.path, 200)?;
            if !is_safe_relative_path(&safe_path) || !seen_paths.insert(safe_path.clone()) {
                continue;
            }
            let safe_role = clean_inline(cleaner, &anchor.role, 80)?;
            anchors.push(GraphAnchor {
                path: safe_path,
                role: safe_role,
            });
        }

        nodes.push(GraphNode {
            id,
            title,
            subtitle,
            layer_id,
            column,
            status,
            completion_pct,
            idea,
            redlines,
            anchors,
        });
    }

    if nodes.is_empty() {
        return Ok(None);
    }

    let mut seen_flows = HashSet::new();
    let mut flows = Vec::new();
    for flow in raw.flows {
        if flows.len() >= 3 {
            break;
        }
        let id = clean_id(cleaner, &flow.id)?;
        let label = clean_inline(cleaner, &flow.label, 24)?;
        if id.is_empty() || label.is_empty() || !seen_flows.insert(id.clone()) {
            continue;
        }
        let summary_flow = clean_inline(cleaner, &flow.summary, 140)?;
        flows.push(GraphFlow {
            id,
            label,
            summary: summary_flow,
        });
    }

    let valid_nodes: HashSet<String> = nodes.iter().map(|n| n.id.clone()).collect();
    let valid_flows: HashSet<String> = flows.iter().map(|f| f.id.clone()).collect();

    let mut seen_edges = HashSet::new();
    let mut edges = Vec::new();
    let mut edge_seq = 1usize;
    for edge in raw.edges {
        if edges.len() >= 16 {
            break;
        }
        let from = clean_id(cleaner, &edge.from)?;
        let to = clean_id(cleaner, &edge.to)?;
        if from.is_empty()
            || to.is_empty()
            || from == to
            || !valid_nodes.contains(&from)
            || !valid_nodes.contains(&to)
        {
            continue;
        }
        let mut id = clean_id(cleaner, &edge.id)?;
        if id.is_empty() || seen_edges.contains(&id) {
            loop {
                let cand = format!("e{edge_seq}");
                edge_seq += 1;
                if !seen_edges.contains(&cand) {
                    id = cand;
                    break;
                }
            }
        }
        seen_edges.insert(id.clone());

        let verb_clean = clean_inline(cleaner, &edge.verb, 24)?;
        let verb = if verb_clean.is_empty() {
            "流转".to_owned()
        } else {
            verb_clean
        };

        let mut flow_ids = Vec::new();
        for fid in edge.flow_ids {
            let safe_fid = clean_id(cleaner, &fid)?;
            if valid_flows.contains(&safe_fid) && !flow_ids.contains(&safe_fid) {
                flow_ids.push(safe_fid);
            }
        }

        edges.push(GraphEdge {
            id,
            from,
            to,
            verb,
            flow_ids,
            feedback: edge.feedback,
        });
    }

    let mut graph = ArchitectureGraph {
        source: forced_source.to_owned(),
        summary,
        layers,
        nodes,
        edges,
        flows,
    };

    while serde_json::to_vec(&graph)?.len() > MAX_GRAPH_BYTES {
        if !graph.edges.is_empty() {
            graph.edges.pop();
        } else if graph.nodes.len() > 1 {
            if let Some(removed) = graph.nodes.pop() {
                graph
                    .edges
                    .retain(|e| e.from != removed.id && e.to != removed.id);
            }
        } else {
            return Ok(None);
        }
    }

    Ok(Some(graph))
}

fn normalize_handoff(
    cleaner: &mut impl TextCleaner,
    raw: RawHandoffBrief,
    forced_source: &str,
) -> Result<Option<HandoffBrief>> {
    let one_liner = clean_inline(cleaner, &raw.one_liner, 200)?;
    if one_liner.is_empty() {
        return Ok(None);
    }
    let branch_clean = clean_inline(cleaner, &raw.branch, 80)?;
    let branch = if branch_clean.is_empty() {
        "未知".to_owned()
    } else {
        branch_clean
    };
    let overall_completion_pct = clamp_pct(raw.overall_completion_pct);

    let mut main_flows = Vec::new();
    for item in raw.main_flows {
        if main_flows.len() >= 3 {
            break;
        }
        let s = clean_inline(cleaner, &item, 120)?;
        if !s.is_empty() && !main_flows.contains(&s) {
            main_flows.push(s);
        }
    }

    let mut done_summary = Vec::new();
    for item in raw.done_summary {
        if done_summary.len() >= 4 {
            break;
        }
        let s = clean_inline(cleaner, &item, 120)?;
        if !s.is_empty() && !done_summary.contains(&s) {
            done_summary.push(s);
        }
    }

    let mut next_steps = Vec::new();
    for item in raw.next_steps {
        if next_steps.len() >= 4 {
            break;
        }
        let s = clean_inline(cleaner, &item, 120)?;
        if !s.is_empty() && !next_steps.contains(&s) {
            next_steps.push(s);
        }
    }

    let mut redlines = Vec::new();
    for item in raw.redlines {
        if redlines.len() >= 6 {
            break;
        }
        let s = clean_inline(cleaner, &item, 140)?;
        if !s.is_empty() && !redlines.contains(&s) {
            redlines.push(s);
        }
    }

    let md_clean = cleaner.clean_md(&raw.ai_handoff_md)?;
    let ai_handoff_md = clip_bytes(md_clean.trim(), MAX_AI_HANDOFF_MD_BYTES).to_owned();

    let mut brief = HandoffBrief {
        source: forced_source.to_owned(),
        one_liner,
        branch,
        overall_completion_pct,
        main_flows,
        done_summary,
        next_steps,
        redlines,
        ai_handoff_md,
    };

    if serde_json::to_vec(&brief)?.len() > MAX_HANDOFF_BYTES {
        let excess = serde_json::to_vec(&brief)?.len() - MAX_HANDOFF_BYTES;
        let new_limit = brief.ai_handoff_md.len().saturating_sub(excess + 64);
        brief.ai_handoff_md = clip_bytes(&brief.ai_handoff_md, new_limit).to_owned();
        if serde_json::to_vec(&brief)?.len() > MAX_HANDOFF_BYTES {
            return Ok(None);
        }
    }

    Ok(Some(brief))
}

/// Sanitizes an optional LLM-emitted `architecture_graph` JSON value.
/// Any malformed structure, secret, or forgotten term is filtered or degraded to `None`
/// without failing the overall compilation.
pub(crate) fn sanitize_llm_graph(
    db: &mut Store,
    scope: &ScopeKey,
    raw: Option<&Value>,
) -> Result<Option<String>> {
    let Some(val) = raw else {
        return Ok(None);
    };
    if val.is_null() {
        return Ok(None);
    }
    let Ok(parsed) = serde_json::from_value::<RawArchitectureGraph>(val.clone()) else {
        return Ok(None);
    };
    let mut cleaner = StoreCleaner { db, scope };
    let Some(graph) = normalize_graph(&mut cleaner, parsed, "llm")? else {
        return Ok(None);
    };
    Ok(Some(serde_json::to_string(&graph)?))
}

/// Sanitizes an optional LLM-emitted `handoff_brief` JSON value.
/// Any malformed structure, secret, or forgotten term is filtered or degraded to `None`
/// without failing the overall compilation.
pub(crate) fn sanitize_llm_handoff(
    db: &mut Store,
    scope: &ScopeKey,
    raw: Option<&Value>,
) -> Result<Option<String>> {
    let Some(val) = raw else {
        return Ok(None);
    };
    if val.is_null() {
        return Ok(None);
    }
    let Ok(parsed) = serde_json::from_value::<RawHandoffBrief>(val.clone()) else {
        return Ok(None);
    };
    let mut cleaner = StoreCleaner { db, scope };
    let Some(brief) = normalize_handoff(&mut cleaner, parsed, "llm")? else {
        return Ok(None);
    };
    Ok(Some(serde_json::to_string(&brief)?))
}

/// Loads and live-scrubs a stored `architecture-graph` JSON string.
/// Returns `None` if empty, unparseable, or invalidated by live forgotten rules.
pub(crate) fn sanitize_stored_graph(
    db: &mut Store,
    scope: &ScopeKey,
    raw_json: &str,
) -> Result<Option<ArchitectureGraph>> {
    if raw_json.trim().is_empty() {
        return Ok(None);
    }
    let Ok(parsed) = serde_json::from_str::<RawArchitectureGraph>(raw_json) else {
        return Ok(None);
    };
    let src = if parsed.source.as_deref() == Some("llm") {
        "llm"
    } else {
        "derived"
    };
    let mut cleaner = StoreCleaner { db, scope };
    normalize_graph(&mut cleaner, parsed, src)
}

/// Loads and live-scrubs a stored `handoff-brief` JSON string.
/// Returns `None` if empty, unparseable, or invalidated by live forgotten rules.
pub(crate) fn sanitize_stored_handoff(
    db: &mut Store,
    scope: &ScopeKey,
    raw_json: &str,
) -> Result<Option<HandoffBrief>> {
    if raw_json.trim().is_empty() {
        return Ok(None);
    }
    let Ok(parsed) = serde_json::from_str::<RawHandoffBrief>(raw_json) else {
        return Ok(None);
    };
    let src = if parsed.source.as_deref() == Some("llm") {
        "llm"
    } else {
        "derived"
    };
    let mut cleaner = StoreCleaner { db, scope };
    normalize_handoff(&mut cleaner, parsed, src)
}

/// Live-scrubs a `Value` representation of `ArchitectureGraph` (used by `connect_mirror`).
pub(crate) fn sanitize_value_graph(
    db: &mut Store,
    scope: &ScopeKey,
    raw: &Value,
) -> Result<Option<ArchitectureGraph>> {
    if raw.is_null() {
        return Ok(None);
    }
    let Ok(parsed) = serde_json::from_value::<RawArchitectureGraph>(raw.clone()) else {
        return Ok(None);
    };
    let src = if parsed.source.as_deref() == Some("llm") {
        "llm"
    } else {
        "derived"
    };
    let mut cleaner = StoreCleaner { db, scope };
    normalize_graph(&mut cleaner, parsed, src)
}

/// Live-scrubs a `Value` representation of `HandoffBrief` (used by `connect_mirror`).
pub(crate) fn sanitize_value_handoff(
    db: &mut Store,
    scope: &ScopeKey,
    raw: &Value,
) -> Result<Option<HandoffBrief>> {
    if raw.is_null() {
        return Ok(None);
    }
    let Ok(parsed) = serde_json::from_value::<RawHandoffBrief>(raw.clone()) else {
        return Ok(None);
    };
    let src = if parsed.source.as_deref() == Some("llm") {
        "llm"
    } else {
        "derived"
    };
    let mut cleaner = StoreCleaner { db, scope };
    normalize_handoff(&mut cleaner, parsed, src)
}

/// Scrubs a stored `architecture-graph` row inside a `BEGIN IMMEDIATE` transaction.
/// Returns `Ok(Some(new_json))` if still valid, or `Ok(None)` if the row should be deleted.
pub(crate) fn scrub_stored_graph_conn(
    conn: &Connection,
    vault: &mut SessionVault,
    scope: &ScopeKey,
    raw_json: &str,
) -> Result<Option<String>> {
    if raw_json.trim().is_empty() {
        return Ok(None);
    }
    let Ok(parsed) = serde_json::from_str::<RawArchitectureGraph>(raw_json) else {
        return Ok(None);
    };
    let src = if parsed.source.as_deref() == Some("llm") {
        "llm"
    } else {
        "derived"
    };
    let mut cleaner = TxCleaner { conn, vault, scope };
    let Some(graph) = normalize_graph(&mut cleaner, parsed, src)? else {
        return Ok(None);
    };
    Ok(Some(serde_json::to_string(&graph)?))
}

/// Scrubs a stored `handoff-brief` row inside a `BEGIN IMMEDIATE` transaction.
/// Returns `Ok(Some(new_json))` if still valid, or `Ok(None)` if the row should be deleted.
pub(crate) fn scrub_stored_handoff_conn(
    conn: &Connection,
    vault: &mut SessionVault,
    scope: &ScopeKey,
    raw_json: &str,
) -> Result<Option<String>> {
    if raw_json.trim().is_empty() {
        return Ok(None);
    }
    let Ok(parsed) = serde_json::from_str::<RawHandoffBrief>(raw_json) else {
        return Ok(None);
    };
    let src = if parsed.source.as_deref() == Some("llm") {
        "llm"
    } else {
        "derived"
    };
    let mut cleaner = TxCleaner { conn, vault, scope };
    let Some(brief) = normalize_handoff(&mut cleaner, parsed, src)? else {
        return Ok(None);
    };
    Ok(Some(serde_json::to_string(&brief)?))
}

fn classify_layer(text: &str) -> &'static str {
    let lower = text.to_ascii_lowercase();
    if [
        "ui",
        "hud",
        "web",
        "frontend",
        "view",
        "client",
        "app",
        "page",
        "component",
        "前台",
        "交互",
        "界面",
        "入口",
    ]
    .iter()
    .any(|kw| lower.contains(kw))
    {
        return "L1";
    }
    if [
        "store",
        "db",
        "sql",
        "migrat",
        "data",
        "storage",
        "cache",
        "memory",
        "infra",
        "repo",
        "存储",
        "数据库",
        "账本",
    ]
    .iter()
    .any(|kw| lower.contains(kw))
    {
        return "L3";
    }
    "L2"
}

fn extract_anchor_path(name: &str, role: &str) -> Option<String> {
    if let Some(rest) = role.strip_prefix("扫描到的本地模块：") {
        let cand = rest.trim();
        if is_safe_relative_path(cand) {
            return Some(cand.to_owned());
        }
    }
    let trimmed = name.trim();
    if (trimmed.contains('/') || trimmed.contains('.')) && is_safe_relative_path(trimmed) {
        return Some(trimmed.to_owned());
    }
    None
}

fn extract_section_bullets(md: &str, heading: &str, limit: usize) -> Vec<String> {
    let mut out = Vec::new();
    let mut in_section = false;
    for line in md.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with("### ") || trimmed.starts_with("## ") {
            if trimmed == heading {
                in_section = true;
                continue;
            }
            if in_section {
                break;
            }
        }
        if !in_section || trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let body = trimmed
            .strip_prefix("- ")
            .or_else(|| trimmed.strip_prefix("* "))
            .unwrap_or(trimmed)
            .trim();
        if !body.is_empty() && body != "暂无记录" && !body.starts_with("暂无") {
            out.push(body.to_owned());
            if out.len() >= limit {
                break;
            }
        }
    }
    out
}

/// Deterministically derives an `ArchitectureGraph` (`source: "derived"`) from
/// `project_scan`, active `boundaries`, `overview_body`, and `requirements_body`.
pub(crate) fn derive_architecture_graph(
    db: &mut Store,
    scope: &ScopeKey,
    project_scan: &Value,
    boundaries: &[Value],
    overview_body: &str,
    requirements_body: &str,
) -> Result<ArchitectureGraph> {
    let mut cleaner = StoreCleaner { db, scope };
    let layers = default_layers();
    let overall_pct = project_scan["overallCompletionPct"]
        .as_u64()
        .unwrap_or(0)
        .min(100) as u8;

    let mut active_redlines: Vec<(String, String)> = Vec::new();
    for b in boundaries {
        if b["status"].as_str() == Some("obsolete") {
            continue;
        }
        let Some(plain) = b["plainText"].as_str() else {
            continue;
        };
        let safe = clean_inline(&mut cleaner, plain, 120)?;
        if safe.is_empty() {
            continue;
        }
        let level = b["level"].as_str().unwrap_or("amber").to_owned();
        if !active_redlines.iter().any(|(t, _)| t == &safe) {
            active_redlines.push((safe, level));
        }
    }

    let mut raw_nodes: Vec<GraphNode> = Vec::new();
    let mut layer_cols: HashMap<&'static str, u8> = HashMap::new();

    if let Some(modules) = project_scan["modules"].as_array() {
        for (idx, m) in modules.iter().enumerate() {
            if raw_nodes.len() >= 9 {
                break;
            }
            let name_raw = m["name"].as_str().unwrap_or_default();
            let title = clean_inline(&mut cleaner, name_raw, 40)?;
            if title.is_empty() {
                continue;
            }
            let summary_raw = m["summary"].as_str().unwrap_or_default();
            let role_raw = m["role"].as_str().unwrap_or_default();
            let subtitle = clean_inline(&mut cleaner, summary_raw, 64)?;
            let idea_src = if !role_raw.is_empty() {
                role_raw
            } else if !summary_raw.is_empty() {
                summary_raw
            } else {
                name_raw
            };
            let idea = clean_inline(&mut cleaner, idea_src, 240)?;
            let layer = classify_layer(&format!("{name_raw} {role_raw}"));
            let col_entry = layer_cols.entry(layer).or_insert(0);
            let column = (*col_entry).min(2);
            *col_entry = col_entry.saturating_add(1);

            let pct = m["completionPct"]
                .as_u64()
                .map(|v| v.min(100) as u8)
                .unwrap_or(overall_pct);

            let mut anchors = Vec::new();
            if let Some(path) = extract_anchor_path(name_raw, role_raw) {
                let safe_path = clean_inline(&mut cleaner, &path, 200)?;
                if is_safe_relative_path(&safe_path) {
                    anchors.push(GraphAnchor {
                        path: safe_path,
                        role: clean_inline(&mut cleaner, &title, 80)?,
                    });
                }
            }

            let mut node_redlines = Vec::new();
            let mut has_red = false;
            for (rl, lvl) in &active_redlines {
                if node_redlines.len() >= 3 {
                    break;
                }
                if rl.contains(&title) || (layer == "L3" && lvl == "red") {
                    node_redlines.push(rl.clone());
                    if lvl == "red" {
                        has_red = true;
                    }
                }
            }

            let status = if pct >= 100 {
                "done".to_owned()
            } else if has_red {
                "risk".to_owned()
            } else {
                "wip".to_owned()
            };

            raw_nodes.push(GraphNode {
                id: format!("n{}", idx + 1),
                title,
                subtitle,
                layer_id: layer.to_owned(),
                column,
                status,
                completion_pct: pct,
                idea,
                redlines: node_redlines,
                anchors,
            });
        }
    }

    if raw_nodes.is_empty() {
        raw_nodes = vec![
            GraphNode {
                id: "n1".to_owned(),
                title: "入口与交互层".to_owned(),
                subtitle: "承接用户输入与界面展示".to_owned(),
                layer_id: "L1".to_owned(),
                column: 0,
                status: if overall_pct >= 100 { "done" } else { "wip" }.to_owned(),
                completion_pct: overall_pct,
                idea: "负责接收业务请求、展示当前状态并引导用户操作。".to_owned(),
                redlines: Vec::new(),
                anchors: Vec::new(),
            },
            GraphNode {
                id: "n2".to_owned(),
                title: "核心业务编排".to_owned(),
                subtitle: "执行主流程校验与逻辑调度".to_owned(),
                layer_id: "L2".to_owned(),
                column: 0,
                status: if overall_pct >= 100 { "done" } else { "wip" }.to_owned(),
                completion_pct: overall_pct,
                idea: "统一协调核心业务规则、边界检查与模块协作。".to_owned(),
                redlines: Vec::new(),
                anchors: Vec::new(),
            },
            GraphNode {
                id: "n3".to_owned(),
                title: "私有存储与状态".to_owned(),
                subtitle: "持久化项目数据与外部依赖".to_owned(),
                layer_id: "L3".to_owned(),
                column: 0,
                status: if overall_pct >= 100 { "done" } else { "wip" }.to_owned(),
                completion_pct: overall_pct,
                idea: "保存本地状态快照、历史记录与受保护的边界配置。".to_owned(),
                redlines: Vec::new(),
                anchors: Vec::new(),
            },
        ];
    }

    // Attach remaining active redlines to the first L2 (or first) node if none were attached yet.
    if !active_redlines.is_empty() && raw_nodes.iter().all(|n| n.redlines.is_empty()) {
        let target_idx = raw_nodes
            .iter()
            .position(|n| n.layer_id == "L2")
            .unwrap_or(0);
        for (rl, lvl) in active_redlines.iter().take(3) {
            raw_nodes[target_idx].redlines.push(rl.clone());
            if lvl == "red" && raw_nodes[target_idx].status != "done" {
                raw_nodes[target_idx].status = "risk".to_owned();
            }
        }
    }

    let l1_ids: Vec<String> = raw_nodes
        .iter()
        .filter(|n| n.layer_id == "L1")
        .map(|n| n.id.clone())
        .collect();
    let l2_ids: Vec<String> = raw_nodes
        .iter()
        .filter(|n| n.layer_id == "L2")
        .map(|n| n.id.clone())
        .collect();
    let l3_ids: Vec<String> = raw_nodes
        .iter()
        .filter(|n| n.layer_id == "L3")
        .map(|n| n.id.clone())
        .collect();

    let mut flows = vec![GraphFlow {
        id: "f1".to_owned(),
        label: "核心业务主链路".to_owned(),
        summary: "入口触发业务编排、落盘持久化并回流最新状态。".to_owned(),
    }];
    if !active_redlines.is_empty() {
        flows.push(GraphFlow {
            id: "f2".to_owned(),
            label: "红线守卫链路".to_owned(),
            summary: "关键变更前核验已锁定红线与项目边界，阻断越界风险。".to_owned(),
        });
    }

    let mut edges = Vec::new();
    let mut edge_seq = 1usize;
    let mut push_edge = |from: &str, to: &str, verb: &str, feedback: bool, flow_id: &str| {
        if edges.len() >= 16 || from == to {
            return;
        }
        if edges
            .iter()
            .any(|e: &GraphEdge| e.from == from && e.to == to && e.feedback == feedback)
        {
            return;
        }
        edges.push(GraphEdge {
            id: format!("e{edge_seq}"),
            from: from.to_owned(),
            to: to.to_owned(),
            verb: verb.to_owned(),
            flow_ids: vec![flow_id.to_owned()],
            feedback,
        });
        edge_seq += 1;
    };

    // L1 -> L2
    if let Some(first_l2) = l2_ids.first() {
        for src in &l1_ids {
            push_edge(src, first_l2, "触发请求", false, "f1");
        }
    } else if let Some(first_l3) = l3_ids.first() {
        for src in &l1_ids {
            push_edge(src, first_l3, "触发请求", false, "f1");
        }
    }

    // L2 -> L3 and feedback L3 -> L2
    if let (Some(first_l2), Some(first_l3)) = (l2_ids.first(), l3_ids.first()) {
        for dst in &l3_ids {
            push_edge(first_l2, dst, "读写落盘", false, "f1");
        }
        push_edge(first_l3, first_l2, "状态回流", true, "f1");
    }

    // Same-layer collaboration edges
    for group in [&l1_ids, &l2_ids, &l3_ids] {
        for pair in group.windows(2) {
            push_edge(&pair[0], &pair[1], "协同处理", false, "f1");
        }
    }

    // Summary derived from requirements/overview/scan
    let goal_hint = extract_section_bullets(requirements_body, "### 核心目标", 1)
        .into_iter()
        .next()
        .or_else(|| {
            overview_body
                .lines()
                .map(str::trim)
                .find(|l| !l.is_empty() && !l.starts_with('#'))
                .map(str::to_owned)
        })
        .unwrap_or_else(|| {
            project_scan["statusSummary"]
                .as_str()
                .unwrap_or("已按项目模块自动生成三层架构与动线视图。")
                .to_owned()
        });
    let summary_clean = clean_inline(&mut cleaner, &goal_hint, 160)?;
    let summary = if summary_clean.is_empty() {
        "已按项目模块自动生成三层架构与动线视图。".to_owned()
    } else {
        summary_clean
    };

    Ok(ArchitectureGraph {
        source: "derived".to_owned(),
        summary,
        layers,
        nodes: raw_nodes,
        edges,
        flows,
    })
}

/// Deterministically derives a `HandoffBrief` (`source: "derived"`) from
/// `project_scan`, `boundaries`, `graph`, `requirements_body`, `progress_body`, and `branch`.
#[allow(clippy::too_many_arguments, reason = "deterministic derivation inputs")]
pub(crate) fn derive_handoff_brief(
    db: &mut Store,
    scope: &ScopeKey,
    project_scan: &Value,
    boundaries: &[Value],
    graph: &ArchitectureGraph,
    requirements_body: &str,
    progress_body: &str,
    branch: &str,
) -> Result<HandoffBrief> {
    let mut cleaner = StoreCleaner { db, scope };
    let overall_pct = project_scan["overallCompletionPct"]
        .as_u64()
        .unwrap_or(0)
        .min(100) as u8;

    let branch_clean = clean_inline(&mut cleaner, branch, 80)?;
    let safe_branch = if branch_clean.is_empty() {
        "未知".to_owned()
    } else {
        branch_clean
    };

    let raw_one_liner = extract_section_bullets(requirements_body, "### 核心目标", 1)
        .into_iter()
        .next()
        .filter(|s| !s.is_empty())
        .or_else(|| (!graph.summary.is_empty()).then(|| graph.summary.clone()))
        .unwrap_or_else(|| {
            project_scan["statusSummary"]
                .as_str()
                .unwrap_or("当前项目已完成本地骨架梳理，可结合架构图谱与边界清单快速接手。")
                .to_owned()
        });
    let one_liner_clean = clean_inline(&mut cleaner, &raw_one_liner, 200)?;
    let one_liner = if one_liner_clean.is_empty() {
        "当前项目已完成本地骨架梳理，可结合架构图谱与边界清单快速接手。".to_owned()
    } else {
        one_liner_clean
    };

    let mut main_flows = Vec::new();
    for flow in graph.flows.iter().take(3) {
        let entry = if flow.summary.is_empty() {
            flow.label.clone()
        } else {
            format!("{}：{}", flow.label, flow.summary)
        };
        let safe = clean_inline(&mut cleaner, &entry, 120)?;
        if !safe.is_empty() && !main_flows.contains(&safe) {
            main_flows.push(safe);
        }
    }

    let mut done_summary = Vec::new();
    for line in requirements_body.lines() {
        if done_summary.len() >= 4 {
            break;
        }
        let t = line.trim();
        if t.contains("[已实现]") {
            let item = t
                .strip_prefix("- ")
                .or_else(|| t.strip_prefix("* "))
                .unwrap_or(t);
            let safe = clean_inline(&mut cleaner, item, 120)?;
            if !safe.is_empty() && !done_summary.contains(&safe) {
                done_summary.push(safe);
            }
        }
    }
    if done_summary.is_empty()
        && let Some(status) = project_scan["statusSummary"].as_str()
    {
        let safe = clean_inline(&mut cleaner, status, 120)?;
        if !safe.is_empty() {
            done_summary.push(safe);
        }
    }

    let mut next_steps = Vec::new();
    for line in requirements_body.lines() {
        if next_steps.len() >= 4 {
            break;
        }
        let t = line.trim();
        if t.contains("[进行中]") || t.contains("[待拍板]") {
            let item = t
                .strip_prefix("- ")
                .or_else(|| t.strip_prefix("* "))
                .unwrap_or(t);
            let safe = clean_inline(&mut cleaner, item, 120)?;
            if !safe.is_empty() && !next_steps.contains(&safe) {
                next_steps.push(safe);
            }
        }
    }
    if next_steps.is_empty() {
        for line in progress_body.lines() {
            if next_steps.len() >= 4 {
                break;
            }
            let t = line.trim();
            if let Some(item) = t.strip_prefix("- ").or_else(|| t.strip_prefix("* ")) {
                let item_trim = item.trim();
                if !item_trim.is_empty()
                    && !item_trim.starts_with("Git 脏文件")
                    && !item_trim.starts_with("暂无")
                {
                    let safe = clean_inline(&mut cleaner, item_trim, 120)?;
                    if !safe.is_empty() && !next_steps.contains(&safe) {
                        next_steps.push(safe);
                    }
                }
            }
        }
    }

    let mut redlines = Vec::new();
    for b in boundaries {
        if redlines.len() >= 6 {
            break;
        }
        if b["status"].as_str() == Some("obsolete") {
            continue;
        }
        if let Some(plain) = b["plainText"].as_str() {
            let safe = clean_inline(&mut cleaner, plain, 140)?;
            if !safe.is_empty() && !redlines.contains(&safe) {
                redlines.push(safe);
            }
        }
    }

    let mut md = format!(
        "# 项目交接速览\n\n## 项目定位\n- 概览：{one_liner}\n- 分支：{safe_branch}\n- 整体进度：{overall_pct}%\n"
    );
    if !main_flows.is_empty() {
        md.push_str("\n## 核心主链路\n");
        for item in &main_flows {
            md.push_str(&format!("- {item}\n"));
        }
    }
    if !done_summary.is_empty() {
        md.push_str("\n## 已完成\n");
        for item in &done_summary {
            md.push_str(&format!("- {item}\n"));
        }
    }
    if !next_steps.is_empty() {
        md.push_str("\n## 下一步\n");
        for item in &next_steps {
            md.push_str(&format!("- {item}\n"));
        }
    }
    if !redlines.is_empty() {
        md.push_str("\n## 硬红线与边界\n");
        for item in &redlines {
            md.push_str(&format!("- {item}\n"));
        }
    }
    let cleaned_md = cleaner.clean_md(&md)?;
    let ai_handoff_md = clip_bytes(cleaned_md.trim(), MAX_AI_HANDOFF_MD_BYTES).to_owned();

    Ok(HandoffBrief {
        source: "derived".to_owned(),
        one_liner,
        branch: safe_branch,
        overall_completion_pct: overall_pct,
        main_flows,
        done_summary,
        next_steps,
        redlines,
        ai_handoff_md,
    })
}

/// JSON Schema snippet for optional `architecture_graph` in `wiki_compile_schema()`.
pub(crate) fn architecture_graph_schema() -> Value {
    json!({
        "anyOf": [
            { "type": "null" },
            {
                "type": "object",
                "additionalProperties": false,
                "required": ["summary", "layers", "nodes", "edges", "flows"],
                "properties": {
                    "summary": { "type": "string" },
                    "layers": {
                        "type": "array",
                        "items": {
                            "type": "object",
                            "additionalProperties": false,
                            "required": ["id", "label", "order"],
                            "properties": {
                                "id": { "type": "string" },
                                "label": { "type": "string" },
                                "order": { "type": "integer" }
                            }
                        }
                    },
                    "nodes": {
                        "type": "array",
                        "items": {
                            "type": "object",
                            "additionalProperties": false,
                            "required": ["id", "title", "subtitle", "layerId", "column", "status", "completionPct", "idea", "redlines", "anchors"],
                            "properties": {
                                "id": { "type": "string" },
                                "title": { "type": "string" },
                                "subtitle": { "type": "string" },
                                "layerId": { "type": "string" },
                                "column": { "type": "integer" },
                                "status": { "type": "string" },
                                "completionPct": { "type": "integer" },
                                "idea": { "type": "string" },
                                "redlines": {
                                    "type": "array",
                                    "items": { "type": "string" }
                                },
                                "anchors": {
                                    "type": "array",
                                    "items": {
                                        "type": "object",
                                        "additionalProperties": false,
                                        "required": ["path", "role"],
                                        "properties": {
                                            "path": { "type": "string" },
                                            "role": { "type": "string" }
                                        }
                                    }
                                }
                            }
                        }
                    },
                    "edges": {
                        "type": "array",
                        "items": {
                            "type": "object",
                            "additionalProperties": false,
                            "required": ["id", "from", "to", "verb", "flowIds", "feedback"],
                            "properties": {
                                "id": { "type": "string" },
                                "from": { "type": "string" },
                                "to": { "type": "string" },
                                "verb": { "type": "string" },
                                "flowIds": {
                                    "type": "array",
                                    "items": { "type": "string" }
                                },
                                "feedback": { "type": "boolean" }
                            }
                        }
                    },
                    "flows": {
                        "type": "array",
                        "items": {
                            "type": "object",
                            "additionalProperties": false,
                            "required": ["id", "label", "summary"],
                            "properties": {
                                "id": { "type": "string" },
                                "label": { "type": "string" },
                                "summary": { "type": "string" }
                            }
                        }
                    }
                }
            }
        ]
    })
}

/// JSON Schema snippet for optional `handoff_brief` in `wiki_compile_schema()`.
pub(crate) fn handoff_brief_schema() -> Value {
    json!({
        "anyOf": [
            { "type": "null" },
            {
                "type": "object",
                "additionalProperties": false,
                "required": ["oneLiner", "branch", "overallCompletionPct", "mainFlows", "doneSummary", "nextSteps", "redlines", "aiHandoffMd"],
                "properties": {
                    "oneLiner": { "type": "string" },
                    "branch": { "type": "string" },
                    "overallCompletionPct": { "type": "integer" },
                    "mainFlows": {
                        "type": "array",
                        "items": { "type": "string" }
                    },
                    "doneSummary": {
                        "type": "array",
                        "items": { "type": "string" }
                    },
                    "nextSteps": {
                        "type": "array",
                        "items": { "type": "string" }
                    },
                    "redlines": {
                        "type": "array",
                        "items": { "type": "string" }
                    },
                    "aiHandoffMd": { "type": "string" }
                }
            }
        ]
    })
}
