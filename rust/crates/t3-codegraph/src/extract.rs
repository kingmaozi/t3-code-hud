//! Multi-language Tree-sitter AST extractor (Rust, TypeScript/TSX, JavaScript,
//! Python, Go) plus deterministic SQL DDL extractor.

use crate::types::{EdgeKind, Language, SymbolKind};
use std::collections::HashSet;
use t3_core::{T3Error, T3Result, sha256_hex};
use tree_sitter::{Node, Parser};

/// Extracted structural symbol before SQLite insertion.
#[derive(Debug, Clone)]
pub struct ExtractedSymbol {
    pub id: String,
    pub name: String,
    pub qualified_name: String,
    pub kind: SymbolKind,
    pub signature: String,
    pub line_start: u32,
    pub line_end: u32,
    pub line_span: u32,
    pub param_count: u32,
    pub body_hash: String,
    pub visibility: String,
    pub is_exported: bool,
}

/// Extracted directed relationship before cross-file resolution.
#[derive(Debug, Clone)]
pub struct ExtractedEdge {
    pub src_symbol_id: String,
    pub dst_name: String,
    pub edge_kind: EdgeKind,
    pub line: u32,
    pub confidence: f64,
}

/// Complete extraction result for a single source file.
#[derive(Debug, Clone, Default)]
pub struct FileExtraction {
    pub line_count: u32,
    pub symbols: Vec<ExtractedSymbol>,
    pub edges: Vec<ExtractedEdge>,
}

const NOISE_CALL_NAMES: &[&str] = &[
    "len",
    "is_empty",
    "push",
    "pop",
    "clone",
    "to_owned",
    "to_string",
    "to_vec",
    "into",
    "from",
    "as_str",
    "as_ref",
    "as_mut",
    "unwrap",
    "unwrap_or",
    "unwrap_or_else",
    "unwrap_or_default",
    "expect",
    "ok",
    "err",
    "some",
    "none",
    "map",
    "and_then",
    "or_else",
    "filter",
    "filter_map",
    "collect",
    "iter",
    "into_iter",
    "enumerate",
    "take",
    "skip",
    "any",
    "all",
    "find",
    "contains",
    "insert",
    "remove",
    "get",
    "get_mut",
    "entry",
    "or_insert",
    "trim",
    "split",
    "join",
    "starts_with",
    "ends_with",
    "replace",
    "format",
    "vec",
    "json",
    "println",
    "eprintln",
    "print",
    "assert",
    "assert_eq",
    "assert_ne",
    "debug_assert",
    "log",
    "warn",
    "error",
    "info",
    "debug",
    "trace",
    "str",
    "int",
    "float",
    "bool",
    "list",
    "dict",
    "set",
    "tuple",
    "range",
    "append",
    "extend",
    "keys",
    "values",
    "items",
    "make",
    "new",
    "cap",
    "close",
    "delete",
    "copy",
    "panic",
    "stringify",
    "parse",
    "slice",
    "map",
    "forEach",
    "reduce",
    "indexOf",
    "includes",
    "hasOwnProperty",
    "assign",
];

fn make_symbol_id(
    worktree_id: &str,
    rel_path: &str,
    qualified_name: &str,
    kind: SymbolKind,
    line_start: u32,
) -> String {
    let raw = format!(
        "{worktree_id}\0{rel_path}\0{qualified_name}\0{}\0{line_start}",
        kind.as_str()
    );
    let hex = sha256_hex(raw.as_bytes());
    hex.chars().take(20).collect()
}

fn file_anchor_id(worktree_id: &str, rel_path: &str) -> String {
    make_symbol_id(worktree_id, rel_path, rel_path, SymbolKind::Module, 1)
}

fn node_text<'a>(node: Node<'_>, source: &'a [u8]) -> &'a str {
    node.utf8_text(source).unwrap_or("")
}

fn single_line_signature(raw: &str, max_chars: usize) -> String {
    let first_chunk = raw.split('{').next().unwrap_or(raw);
    let collapsed = first_chunk.split_whitespace().collect::<Vec<_>>().join(" ");
    let trimmed = collapsed.trim().trim_end_matches([':', ';', '=']).trim();
    trimmed.chars().take(max_chars).collect()
}

fn normalized_body_hash(raw_body: &str, line_span: u32) -> String {
    // Only hash non-trivial functions/methods (>= 8 lines) to avoid false duplicate hits.
    if line_span < 8 {
        return String::new();
    }
    let normalized = raw_body.split_whitespace().collect::<Vec<_>>().join(" ");
    if normalized.len() < 80 {
        return String::new();
    }
    sha256_hex(normalized.as_bytes()).chars().take(16).collect()
}

fn is_noise_call(name: &str) -> bool {
    name.len() <= 1 || NOISE_CALL_NAMES.contains(&name)
}

fn clean_ident(raw: &str) -> String {
    raw.trim()
        .trim_matches(|c: char| matches!(c, '"' | '\'' | '`' | ';'))
        .to_owned()
}

fn tail_ident(raw: &str) -> String {
    let cleaned = clean_ident(raw);
    cleaned
        .rsplit(['.', ':', '/'])
        .find(|seg| !seg.is_empty())
        .unwrap_or(cleaned.as_str())
        .to_owned()
}

fn count_params(node: Node<'_>) -> u32 {
    let mut count = 0u32;
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        if child.is_named() {
            let k = child.kind();
            if matches!(
                k,
                "parameter"
                    | "self_parameter"
                    | "required_parameter"
                    | "optional_parameter"
                    | "rest_parameter"
                    | "identifier"
                    | "typed_parameter"
                    | "default_parameter"
                    | "typed_default_parameter"
                    | "parameter_declaration"
                    | "variadic_parameter_declaration"
                    | "variadic_parameter"
                    | "formal_parameter"
                    | "assignment_pattern"
                    | "rest_pattern"
                    | "object_pattern"
                    | "array_pattern"
            ) {
                count = count.saturating_add(1);
            }
        }
    }
    count
}

fn extract_rpc_or_sql_edges(
    src_symbol_id: &str,
    literal: &str,
    line: u32,
    seen: &mut HashSet<(String, &'static str, String)>,
    edges: &mut Vec<ExtractedEdge>,
) {
    let inner = literal
        .trim()
        .trim_matches(|c| matches!(c, '"' | '\'' | '`'));
    if inner.is_empty() || inner.len() > 2048 {
        return;
    }

    // RPC dispatch pattern: e.g. "companion:tab:predict", "memory:search", "codegraph:impact"
    if !inner.contains(char::is_whitespace)
        && let Some((prefix, rest)) = inner.split_once(':')
        && matches!(
            prefix,
            "companion" | "memory" | "codegraph" | "hub" | "fleet" | "wiki" | "plan"
        )
        && !rest.is_empty()
        && rest
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b':' | b'_' | b'-' | b'.'))
    {
        let key = (src_symbol_id.to_owned(), "rpc_dispatch", inner.to_owned());
        if seen.insert(key) {
            edges.push(ExtractedEdge {
                src_symbol_id: src_symbol_id.to_owned(),
                dst_name: inner.to_owned(),
                edge_kind: EdgeKind::RpcDispatch,
                line,
                confidence: 0.9,
            });
        }
    }

    // HTTP route literal: "/api/..." or "/v1/..."
    if (inner.starts_with("/api/") || inner.starts_with("/v1/") || inner.starts_with("/rpc/"))
        && !inner.contains(char::is_whitespace)
    {
        let key = (src_symbol_id.to_owned(), "route_handler", inner.to_owned());
        if seen.insert(key) {
            edges.push(ExtractedEdge {
                src_symbol_id: src_symbol_id.to_owned(),
                dst_name: inner.to_owned(),
                edge_kind: EdgeKind::RouteHandler,
                line,
                confidence: 0.85,
            });
        }
    }

    // SQL table reference inside query strings
    let upper = inner.to_ascii_uppercase();
    if upper.contains("SELECT ")
        || upper.contains("INSERT ")
        || upper.contains("UPDATE ")
        || upper.contains("DELETE ")
        || upper.contains("CREATE TABLE")
    {
        let tokens: Vec<&str> = inner
            .split(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
            .filter(|t| !t.is_empty())
            .collect();
        for pair in tokens.windows(2) {
            let kw = pair[0].to_ascii_uppercase();
            if matches!(kw.as_str(), "FROM" | "INTO" | "UPDATE" | "JOIN" | "TABLE") {
                let tbl = pair[1];
                if tbl.len() >= 2
                    && !matches!(
                        tbl.to_ascii_uppercase().as_str(),
                        "IF" | "NOT" | "EXISTS" | "SELECT" | "VALUES" | "SET" | "WHERE" | "TEMP"
                    )
                {
                    let key = (src_symbol_id.to_owned(), "sql_table", tbl.to_owned());
                    if seen.insert(key) {
                        edges.push(ExtractedEdge {
                            src_symbol_id: src_symbol_id.to_owned(),
                            dst_name: tbl.to_owned(),
                            edge_kind: EdgeKind::SqlTable,
                            line,
                            confidence: 0.85,
                        });
                    }
                }
            }
        }
    }
}

/// Extracts symbols and directed edges for one source file.
pub fn extract_file(
    worktree_id: &str,
    rel_path: &str,
    lang: Language,
    source: &str,
) -> T3Result<FileExtraction> {
    let line_count = u32::try_from(source.lines().count().max(usize::from(!source.is_empty())))
        .unwrap_or(u32::MAX);

    let mut parser = Parser::new();
    let ts_lang: tree_sitter::Language = match lang {
        Language::Rust => tree_sitter_rust::LANGUAGE.into(),
        Language::TypeScript => tree_sitter_typescript::LANGUAGE_TYPESCRIPT.into(),
        Language::Tsx => tree_sitter_typescript::LANGUAGE_TSX.into(),
        Language::JavaScript => tree_sitter_javascript::LANGUAGE.into(),
        Language::Python => tree_sitter_python::LANGUAGE.into(),
        Language::Go => tree_sitter_go::LANGUAGE.into(),
        Language::Sql => return Ok(extract_sql(worktree_id, rel_path, source, line_count)),
    };
    parser
        .set_language(&ts_lang)
        .map_err(|err| T3Error::Other(format!("tree-sitter language error: {err}")))?;

    let Some(tree) = parser.parse(source, None) else {
        return Ok(FileExtraction {
            line_count,
            ..FileExtraction::default()
        });
    };

    let file_sym_id = file_anchor_id(worktree_id, rel_path);
    let mut ctx = WalkCtx {
        worktree_id,
        rel_path,
        lang,
        source: source.as_bytes(),
        file_sym_id: &file_sym_id,
        symbols: Vec::new(),
        edges: Vec::new(),
        seen_edges: HashSet::new(),
    };

    ctx.walk(tree.root_node(), None, None, false);

    Ok(FileExtraction {
        line_count,
        symbols: ctx.symbols,
        edges: ctx.edges,
    })
}

struct WalkCtx<'a> {
    worktree_id: &'a str,
    rel_path: &'a str,
    lang: Language,
    source: &'a [u8],
    file_sym_id: &'a str,
    symbols: Vec<ExtractedSymbol>,
    edges: Vec<ExtractedEdge>,
    seen_edges: HashSet<(String, &'static str, String)>,
}

impl<'a> WalkCtx<'a> {
    fn push_edge(&mut self, src_id: &str, kind: EdgeKind, dst: String, line: u32, conf: f64) {
        let trimmed = dst.trim();
        if trimmed.is_empty() {
            return;
        }
        let key = (src_id.to_owned(), kind.as_str(), trimmed.to_owned());
        if self.seen_edges.insert(key) {
            self.edges.push(ExtractedEdge {
                src_symbol_id: src_id.to_owned(),
                dst_name: trimmed.to_owned(),
                edge_kind: kind,
                line,
                confidence: conf,
            });
        }
    }

    fn line_bounds(node: Node<'_>) -> (u32, u32, u32) {
        let start = u32::try_from(node.start_position().row + 1).unwrap_or(u32::MAX);
        let end = u32::try_from(node.end_position().row + 1).unwrap_or(start);
        let span = end.saturating_sub(start).saturating_add(1);
        (start, end, span)
    }

    fn walk(
        &mut self,
        node: Node<'_>,
        enclosing_owner: Option<&str>,
        enclosing_sym_id: Option<&str>,
        exported_parent: bool,
    ) {
        let kind = node.kind();
        let current_src = enclosing_sym_id.unwrap_or(self.file_sym_id);

        match self.lang {
            Language::Rust => {
                if self.handle_rust_node(node, kind, enclosing_owner, current_src) {
                    return;
                }
            }
            Language::TypeScript | Language::Tsx | Language::JavaScript => {
                if self.handle_js_ts_node(node, kind, enclosing_owner, current_src, exported_parent)
                {
                    return;
                }
            }
            Language::Python => {
                if self.handle_python_node(node, kind, enclosing_owner, current_src) {
                    return;
                }
            }
            Language::Go => {
                if self.handle_go_node(node, kind, enclosing_owner, current_src) {
                    return;
                }
            }
            Language::Sql => return,
        }

        // String literals anywhere inside a symbol may denote RPC dispatch, route, or SQL table.
        if matches!(
            kind,
            "string_literal"
                | "raw_string_literal"
                | "string"
                | "template_string"
                | "interpreted_string_literal"
        ) {
            let line = u32::try_from(node.start_position().row + 1).unwrap_or(1);
            let txt = node_text(node, self.source);
            extract_rpc_or_sql_edges(
                current_src,
                txt,
                line,
                &mut self.seen_edges,
                &mut self.edges,
            );
            return;
        }

        let mut cursor = node.walk();
        for child in node.children(&mut cursor) {
            self.walk(child, enclosing_owner, enclosing_sym_id, exported_parent);
        }
    }

    fn handle_rust_node(
        &mut self,
        node: Node<'_>,
        kind: &str,
        enclosing_owner: Option<&str>,
        current_src: &str,
    ) -> bool {
        let (line_start, line_end, line_span) = Self::line_bounds(node);
        match kind {
            "use_declaration" => {
                let text = node_text(node, self.source)
                    .trim()
                    .trim_start_matches("pub(crate) ")
                    .trim_start_matches("pub(super) ")
                    .trim_start_matches("pub ")
                    .trim_start_matches("use ")
                    .trim_end_matches(';')
                    .trim();
                let clean_path = |raw: &str| -> String {
                    raw.split(" as ")
                        .next()
                        .unwrap_or(raw)
                        .split_whitespace()
                        .collect::<String>()
                };
                if !text.contains('{') {
                    let path = clean_path(text);
                    let tail = tail_ident(&path);
                    if !path.is_empty() && !tail.is_empty() && tail != "*" {
                        self.push_edge(current_src, EdgeKind::Imports, path, line_start, 0.9);
                    }
                } else if let Some((prefix_raw, rest)) = text.split_once('{') {
                    let prefix = clean_path(prefix_raw);
                    for part in rest.split([',', '{', '}', ';']) {
                        let item = clean_path(part);
                        let tail = tail_ident(&item);
                        if !tail.is_empty() && tail != "*" && tail != "self" && tail != "super" {
                            let full = if prefix.is_empty() {
                                item
                            } else {
                                format!("{prefix}{item}")
                            };
                            self.push_edge(current_src, EdgeKind::Imports, full, line_start, 0.85);
                        }
                    }
                }
                true
            }
            "impl_item" => {
                let type_name = node
                    .child_by_field_name("type")
                    .map(|n| single_line_signature(node_text(n, self.source), 80))
                    .unwrap_or_default();
                let clean_type = type_name
                    .split('<')
                    .next()
                    .unwrap_or(&type_name)
                    .trim()
                    .to_owned();
                if let Some(trait_node) = node.child_by_field_name("trait") {
                    let trait_name = tail_ident(
                        node_text(trait_node, self.source)
                            .split('<')
                            .next()
                            .unwrap_or(""),
                    );
                    if !clean_type.is_empty() && !trait_name.is_empty() {
                        let impl_id = make_symbol_id(
                            self.worktree_id,
                            self.rel_path,
                            &format!("{clean_type}::{trait_name}"),
                            SymbolKind::Struct,
                            line_start,
                        );
                        self.push_edge(
                            &impl_id,
                            EdgeKind::Implements,
                            trait_name,
                            line_start,
                            0.95,
                        );
                    }
                }
                if let Some(body) = node.child_by_field_name("body") {
                    let owner = if clean_type.is_empty() {
                        enclosing_owner
                    } else {
                        Some(clean_type.as_str())
                    };
                    let mut cursor = body.walk();
                    for child in body.children(&mut cursor) {
                        self.walk(child, owner, Some(current_src), false);
                    }
                }
                true
            }
            "function_item" => {
                let Some(name_node) = node.child_by_field_name("name") else {
                    return false;
                };
                let name = node_text(name_node, self.source).trim().to_owned();
                if name.is_empty() {
                    return false;
                }
                let raw = node_text(node, self.source);
                let vis = rust_visibility(node, self.source);
                let is_exported = vis == "pub";
                let sym_kind = if enclosing_owner.is_some() {
                    SymbolKind::Method
                } else {
                    SymbolKind::Function
                };
                let qname = match enclosing_owner {
                    Some(owner) => format!("{owner}::{name}"),
                    None => name.clone(),
                };
                let id = make_symbol_id(
                    self.worktree_id,
                    self.rel_path,
                    &qname,
                    sym_kind,
                    line_start,
                );
                let param_count = node
                    .child_by_field_name("parameters")
                    .map_or(0, count_params);
                let body_hash = node
                    .child_by_field_name("body")
                    .map(|b| normalized_body_hash(node_text(b, self.source), line_span))
                    .unwrap_or_default();
                self.symbols.push(ExtractedSymbol {
                    id: id.clone(),
                    name,
                    qualified_name: qname.clone(),
                    kind: sym_kind,
                    signature: single_line_signature(raw, 180),
                    line_start,
                    line_end,
                    line_span,
                    param_count,
                    body_hash,
                    visibility: vis,
                    is_exported,
                });
                if current_src != self.file_sym_id {
                    self.push_edge(current_src, EdgeKind::Contains, qname, line_start, 1.0);
                }
                if let Some(body) = node.child_by_field_name("body") {
                    self.walk(body, enclosing_owner, Some(&id), false);
                }
                true
            }
            "struct_item" | "enum_item" | "trait_item" | "type_item" | "mod_item"
            | "const_item" => {
                let Some(name_node) = node.child_by_field_name("name") else {
                    return false;
                };
                let name = node_text(name_node, self.source).trim().to_owned();
                if name.is_empty() {
                    return false;
                }
                let sym_kind = match kind {
                    "struct_item" => SymbolKind::Struct,
                    "enum_item" => SymbolKind::Enum,
                    "trait_item" => SymbolKind::Trait,
                    "type_item" => SymbolKind::TypeAlias,
                    "mod_item" => SymbolKind::Module,
                    _ => SymbolKind::Constant,
                };
                let vis = rust_visibility(node, self.source);
                let is_exported = vis == "pub";
                let qname = match enclosing_owner {
                    Some(owner) => format!("{owner}::{name}"),
                    None => name.clone(),
                };
                let id = make_symbol_id(
                    self.worktree_id,
                    self.rel_path,
                    &qname,
                    sym_kind,
                    line_start,
                );
                self.symbols.push(ExtractedSymbol {
                    id: id.clone(),
                    name,
                    qualified_name: qname.clone(),
                    kind: sym_kind,
                    signature: single_line_signature(node_text(node, self.source), 180),
                    line_start,
                    line_end,
                    line_span,
                    param_count: 0,
                    body_hash: String::new(),
                    visibility: vis,
                    is_exported,
                });
                if let Some(body) = node.child_by_field_name("body") {
                    let mut cursor = body.walk();
                    for child in body.children(&mut cursor) {
                        self.walk(child, Some(&qname), Some(&id), false);
                    }
                }
                true
            }
            "call_expression" => {
                if let Some(func) = node.child_by_field_name("function") {
                    let callee = extract_callee_name(func, self.source);
                    if !callee.is_empty() && !is_noise_call(&callee) {
                        self.push_edge(current_src, EdgeKind::Calls, callee, line_start, 0.85);
                    }
                }
                // Continue walking arguments to pick up nested calls and string RPC/SQL literals.
                if let Some(args) = node.child_by_field_name("arguments") {
                    self.walk(args, enclosing_owner, Some(current_src), false);
                }
                true
            }
            "macro_invocation" => {
                if let Some(mac) = node.child_by_field_name("macro") {
                    let callee = tail_ident(node_text(mac, self.source));
                    if !callee.is_empty() && !is_noise_call(&callee) {
                        self.push_edge(current_src, EdgeKind::Calls, callee, line_start, 0.75);
                    }
                }
                let mut cursor = node.walk();
                for child in node.children(&mut cursor) {
                    if child.kind() != "identifier" {
                        self.walk(child, enclosing_owner, Some(current_src), false);
                    }
                }
                true
            }
            _ => false,
        }
    }

    fn handle_js_ts_node(
        &mut self,
        node: Node<'_>,
        kind: &str,
        enclosing_owner: Option<&str>,
        current_src: &str,
        exported_parent: bool,
    ) -> bool {
        let (line_start, line_end, line_span) = Self::line_bounds(node);
        match kind {
            "export_statement" => {
                let mut cursor = node.walk();
                for child in node.children(&mut cursor) {
                    self.walk(child, enclosing_owner, Some(current_src), true);
                }
                true
            }
            "import_statement" => {
                if let Some(src) = node.child_by_field_name("source") {
                    let target = clean_ident(node_text(src, self.source));
                    if !target.is_empty() {
                        self.push_edge(current_src, EdgeKind::Imports, target, line_start, 0.9);
                    }
                }
                true
            }
            "function_declaration" | "generator_function_declaration" | "method_definition" => {
                let Some(name_node) = node.child_by_field_name("name") else {
                    return false;
                };
                let name = node_text(name_node, self.source).trim().to_owned();
                if name.is_empty() || name == "constructor" {
                    return false;
                }
                let sym_kind = if kind == "method_definition" {
                    SymbolKind::Method
                } else {
                    SymbolKind::Function
                };
                let qname = match enclosing_owner {
                    Some(owner) => format!("{owner}.{name}"),
                    None => name.clone(),
                };
                let id = make_symbol_id(
                    self.worktree_id,
                    self.rel_path,
                    &qname,
                    sym_kind,
                    line_start,
                );
                let param_count = node
                    .child_by_field_name("parameters")
                    .map_or(0, count_params);
                let body_hash = node
                    .child_by_field_name("body")
                    .map(|b| normalized_body_hash(node_text(b, self.source), line_span))
                    .unwrap_or_default();
                self.symbols.push(ExtractedSymbol {
                    id: id.clone(),
                    name,
                    qualified_name: qname,
                    kind: sym_kind,
                    signature: single_line_signature(node_text(node, self.source), 180),
                    line_start,
                    line_end,
                    line_span,
                    param_count,
                    body_hash,
                    visibility: if exported_parent {
                        "pub".to_owned()
                    } else {
                        "private".to_owned()
                    },
                    is_exported: exported_parent,
                });
                if let Some(body) = node.child_by_field_name("body") {
                    self.walk(body, enclosing_owner, Some(&id), false);
                }
                true
            }
            "variable_declarator" => {
                let (Some(name_node), Some(val_node)) = (
                    node.child_by_field_name("name"),
                    node.child_by_field_name("value"),
                ) else {
                    return false;
                };
                if matches!(val_node.kind(), "arrow_function" | "function_expression") {
                    let name = node_text(name_node, self.source).trim().to_owned();
                    if name.is_empty() {
                        return false;
                    }
                    let qname = match enclosing_owner {
                        Some(owner) => format!("{owner}.{name}"),
                        None => name.clone(),
                    };
                    let id = make_symbol_id(
                        self.worktree_id,
                        self.rel_path,
                        &qname,
                        SymbolKind::Function,
                        line_start,
                    );
                    let param_count = val_node
                        .child_by_field_name("parameters")
                        .map_or(0, count_params);
                    let body_hash = val_node
                        .child_by_field_name("body")
                        .map(|b| normalized_body_hash(node_text(b, self.source), line_span))
                        .unwrap_or_default();
                    self.symbols.push(ExtractedSymbol {
                        id: id.clone(),
                        name,
                        qualified_name: qname,
                        kind: SymbolKind::Function,
                        signature: single_line_signature(node_text(node, self.source), 180),
                        line_start,
                        line_end,
                        line_span,
                        param_count,
                        body_hash,
                        visibility: if exported_parent {
                            "pub".to_owned()
                        } else {
                            "private".to_owned()
                        },
                        is_exported: exported_parent,
                    });
                    if let Some(body) = val_node.child_by_field_name("body") {
                        self.walk(body, enclosing_owner, Some(&id), false);
                    }
                    return true;
                }
                false
            }
            "class_declaration"
            | "interface_declaration"
            | "type_alias_declaration"
            | "enum_declaration" => {
                let Some(name_node) = node.child_by_field_name("name") else {
                    return false;
                };
                let name = node_text(name_node, self.source).trim().to_owned();
                if name.is_empty() {
                    return false;
                }
                let sym_kind = match kind {
                    "class_declaration" => SymbolKind::Class,
                    "interface_declaration" => SymbolKind::Interface,
                    "enum_declaration" => SymbolKind::Enum,
                    _ => SymbolKind::TypeAlias,
                };
                let id =
                    make_symbol_id(self.worktree_id, self.rel_path, &name, sym_kind, line_start);
                self.symbols.push(ExtractedSymbol {
                    id: id.clone(),
                    name: name.clone(),
                    qualified_name: name.clone(),
                    kind: sym_kind,
                    signature: single_line_signature(node_text(node, self.source), 180),
                    line_start,
                    line_end,
                    line_span,
                    param_count: 0,
                    body_hash: String::new(),
                    visibility: if exported_parent {
                        "pub".to_owned()
                    } else {
                        "private".to_owned()
                    },
                    is_exported: exported_parent,
                });
                // Capture `extends` / `implements` clauses if present.
                let mut cursor = node.walk();
                for child in node.children(&mut cursor) {
                    if child.kind() == "class_heritage" {
                        let txt = node_text(child, self.source);
                        if let Some(after) = txt.strip_prefix("extends") {
                            let base = tail_ident(after.split_whitespace().next().unwrap_or(""));
                            self.push_edge(&id, EdgeKind::Extends, base, line_start, 0.9);
                        } else if let Some(after) = txt.strip_prefix("implements") {
                            for iface in after.split(',') {
                                let t = tail_ident(iface.split_whitespace().next().unwrap_or(""));
                                self.push_edge(&id, EdgeKind::Implements, t, line_start, 0.9);
                            }
                        }
                    } else if child.kind() == "class_body" {
                        self.walk(child, Some(&name), Some(&id), false);
                    }
                }
                true
            }
            "call_expression" => {
                if let Some(func) = node.child_by_field_name("function") {
                    let callee = extract_callee_name(func, self.source);
                    if callee == "require" {
                        if let Some(args) = node.child_by_field_name("arguments") {
                            let mut c = args.walk();
                            for arg in args.named_children(&mut c) {
                                let target = clean_ident(node_text(arg, self.source));
                                if !target.is_empty() {
                                    self.push_edge(
                                        current_src,
                                        EdgeKind::Imports,
                                        target,
                                        line_start,
                                        0.9,
                                    );
                                }
                            }
                        }
                    } else if !callee.is_empty() && !is_noise_call(&callee) {
                        self.push_edge(current_src, EdgeKind::Calls, callee, line_start, 0.85);
                    }
                }
                if let Some(args) = node.child_by_field_name("arguments") {
                    self.walk(args, enclosing_owner, Some(current_src), false);
                }
                true
            }
            _ => false,
        }
    }

    fn handle_python_node(
        &mut self,
        node: Node<'_>,
        kind: &str,
        enclosing_owner: Option<&str>,
        current_src: &str,
    ) -> bool {
        let (line_start, line_end, line_span) = Self::line_bounds(node);
        match kind {
            "import_statement" | "import_from_statement" => {
                let raw = node_text(node, self.source);
                for tok in raw.split([',', ' ', '\n', '\t']) {
                    let t = tok.trim();
                    if t.is_empty() || matches!(t, "import" | "from" | "as" | "*") {
                        continue;
                    }
                    let target = tail_ident(t);
                    if !target.is_empty() {
                        self.push_edge(current_src, EdgeKind::Imports, target, line_start, 0.85);
                    }
                }
                true
            }
            "class_definition" => {
                let Some(name_node) = node.child_by_field_name("name") else {
                    return false;
                };
                let name = node_text(name_node, self.source).trim().to_owned();
                if name.is_empty() {
                    return false;
                }
                let id = make_symbol_id(
                    self.worktree_id,
                    self.rel_path,
                    &name,
                    SymbolKind::Class,
                    line_start,
                );
                let is_exported = !name.starts_with('_');
                self.symbols.push(ExtractedSymbol {
                    id: id.clone(),
                    name: name.clone(),
                    qualified_name: name.clone(),
                    kind: SymbolKind::Class,
                    signature: single_line_signature(node_text(node, self.source), 180),
                    line_start,
                    line_end,
                    line_span,
                    param_count: 0,
                    body_hash: String::new(),
                    visibility: if is_exported {
                        "pub".to_owned()
                    } else {
                        "private".to_owned()
                    },
                    is_exported,
                });
                if let Some(supers) = node.child_by_field_name("superclasses") {
                    let mut c = supers.walk();
                    for base in supers.named_children(&mut c) {
                        let bname = tail_ident(node_text(base, self.source));
                        if !bname.is_empty() && bname != "object" {
                            self.push_edge(&id, EdgeKind::Extends, bname, line_start, 0.9);
                        }
                    }
                }
                if let Some(body) = node.child_by_field_name("body") {
                    self.walk(body, Some(&name), Some(&id), false);
                }
                true
            }
            "function_definition" => {
                let Some(name_node) = node.child_by_field_name("name") else {
                    return false;
                };
                let name = node_text(name_node, self.source).trim().to_owned();
                if name.is_empty() {
                    return false;
                }
                let sym_kind = if enclosing_owner.is_some() {
                    SymbolKind::Method
                } else {
                    SymbolKind::Function
                };
                let qname = match enclosing_owner {
                    Some(owner) => format!("{owner}.{name}"),
                    None => name.clone(),
                };
                let id = make_symbol_id(
                    self.worktree_id,
                    self.rel_path,
                    &qname,
                    sym_kind,
                    line_start,
                );
                let param_count = node
                    .child_by_field_name("parameters")
                    .map_or(0, count_params);
                let body_hash = node
                    .child_by_field_name("body")
                    .map(|b| normalized_body_hash(node_text(b, self.source), line_span))
                    .unwrap_or_default();
                let is_exported = !name.starts_with('_');
                self.symbols.push(ExtractedSymbol {
                    id: id.clone(),
                    name,
                    qualified_name: qname,
                    kind: sym_kind,
                    signature: single_line_signature(node_text(node, self.source), 180),
                    line_start,
                    line_end,
                    line_span,
                    param_count,
                    body_hash,
                    visibility: if is_exported {
                        "pub".to_owned()
                    } else {
                        "private".to_owned()
                    },
                    is_exported,
                });
                if let Some(body) = node.child_by_field_name("body") {
                    self.walk(body, enclosing_owner, Some(&id), false);
                }
                true
            }
            "call" => {
                if let Some(func) = node.child_by_field_name("function") {
                    let callee = extract_callee_name(func, self.source);
                    if !callee.is_empty() && !is_noise_call(&callee) {
                        self.push_edge(current_src, EdgeKind::Calls, callee, line_start, 0.85);
                    }
                }
                if let Some(args) = node.child_by_field_name("arguments") {
                    self.walk(args, enclosing_owner, Some(current_src), false);
                }
                true
            }
            _ => false,
        }
    }

    fn handle_go_node(
        &mut self,
        node: Node<'_>,
        kind: &str,
        enclosing_owner: Option<&str>,
        current_src: &str,
    ) -> bool {
        let (line_start, line_end, line_span) = Self::line_bounds(node);
        match kind {
            "import_spec" => {
                if let Some(path_node) = node.child_by_field_name("path") {
                    let target = tail_ident(node_text(path_node, self.source));
                    if !target.is_empty() {
                        self.push_edge(current_src, EdgeKind::Imports, target, line_start, 0.9);
                    }
                }
                true
            }
            "function_declaration" | "method_declaration" => {
                let Some(name_node) = node.child_by_field_name("name") else {
                    return false;
                };
                let name = node_text(name_node, self.source).trim().to_owned();
                if name.is_empty() {
                    return false;
                }
                let sym_kind = if kind == "method_declaration" {
                    SymbolKind::Method
                } else {
                    SymbolKind::Function
                };
                let is_exported = name.chars().next().is_some_and(char::is_uppercase);
                let id =
                    make_symbol_id(self.worktree_id, self.rel_path, &name, sym_kind, line_start);
                let param_count = node
                    .child_by_field_name("parameters")
                    .map_or(0, count_params);
                let body_hash = node
                    .child_by_field_name("body")
                    .map(|b| normalized_body_hash(node_text(b, self.source), line_span))
                    .unwrap_or_default();
                self.symbols.push(ExtractedSymbol {
                    id: id.clone(),
                    name: name.clone(),
                    qualified_name: name,
                    kind: sym_kind,
                    signature: single_line_signature(node_text(node, self.source), 180),
                    line_start,
                    line_end,
                    line_span,
                    param_count,
                    body_hash,
                    visibility: if is_exported {
                        "pub".to_owned()
                    } else {
                        "private".to_owned()
                    },
                    is_exported,
                });
                if let Some(body) = node.child_by_field_name("body") {
                    self.walk(body, enclosing_owner, Some(&id), false);
                }
                true
            }
            "type_spec" => {
                let Some(name_node) = node.child_by_field_name("name") else {
                    return false;
                };
                let name = node_text(name_node, self.source).trim().to_owned();
                if name.is_empty() {
                    return false;
                }
                let sym_kind = match node.child_by_field_name("type").map(|t| t.kind()) {
                    Some("struct_type") => SymbolKind::Struct,
                    Some("interface_type") => SymbolKind::Interface,
                    _ => SymbolKind::TypeAlias,
                };
                let is_exported = name.chars().next().is_some_and(char::is_uppercase);
                let id =
                    make_symbol_id(self.worktree_id, self.rel_path, &name, sym_kind, line_start);
                self.symbols.push(ExtractedSymbol {
                    id,
                    name: name.clone(),
                    qualified_name: name,
                    kind: sym_kind,
                    signature: single_line_signature(node_text(node, self.source), 180),
                    line_start,
                    line_end,
                    line_span,
                    param_count: 0,
                    body_hash: String::new(),
                    visibility: if is_exported {
                        "pub".to_owned()
                    } else {
                        "private".to_owned()
                    },
                    is_exported,
                });
                true
            }
            "call_expression" => {
                if let Some(func) = node.child_by_field_name("function") {
                    let callee = extract_callee_name(func, self.source);
                    if !callee.is_empty() && !is_noise_call(&callee) {
                        self.push_edge(current_src, EdgeKind::Calls, callee, line_start, 0.85);
                    }
                }
                if let Some(args) = node.child_by_field_name("arguments") {
                    self.walk(args, enclosing_owner, Some(current_src), false);
                }
                true
            }
            _ => false,
        }
    }
}

fn rust_visibility(node: Node<'_>, source: &[u8]) -> String {
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        if child.kind() == "visibility_modifier" {
            let txt = node_text(child, source).trim();
            return if txt == "pub" {
                "pub".to_owned()
            } else {
                "pub_restricted".to_owned()
            };
        }
    }
    "private".to_owned()
}

fn extract_callee_name(func_node: Node<'_>, source: &[u8]) -> String {
    let raw = node_text(func_node, source).trim();
    let base = raw.split('<').next().unwrap_or(raw).trim();
    tail_ident(base)
}

/// Lightweight deterministic SQL DDL extractor (zero external grammar dependency).
fn extract_sql(worktree_id: &str, rel_path: &str, source: &str, line_count: u32) -> FileExtraction {
    let mut symbols = Vec::new();
    for (idx, line) in source.lines().enumerate() {
        let trimmed = line.trim();
        let upper = trimmed.to_ascii_uppercase();
        if !upper.starts_with("CREATE ") {
            continue;
        }
        let tokens: Vec<&str> = trimmed
            .split(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
            .filter(|t| !t.is_empty())
            .collect();
        let Some((pos, sym_kind)) = tokens.iter().enumerate().find_map(|(i, tok)| {
            match tok.to_ascii_uppercase().as_str() {
                "TABLE" => Some((i, SymbolKind::Table)),
                "TRIGGER" => Some((i, SymbolKind::Trigger)),
                "VIEW" => Some((i, SymbolKind::View)),
                _ => None,
            }
        }) else {
            continue;
        };
        let name = tokens
            .iter()
            .skip(pos + 1)
            .find(|t| !matches!(t.to_ascii_uppercase().as_str(), "IF" | "NOT" | "EXISTS"))
            .copied()
            .unwrap_or("");
        if name.is_empty() {
            continue;
        }
        let line_no = u32::try_from(idx + 1).unwrap_or(u32::MAX);
        let id = make_symbol_id(worktree_id, rel_path, name, sym_kind, line_no);
        symbols.push(ExtractedSymbol {
            id,
            name: name.to_owned(),
            qualified_name: name.to_owned(),
            kind: sym_kind,
            signature: single_line_signature(trimmed, 180),
            line_start: line_no,
            line_end: line_no,
            line_span: 1,
            param_count: 0,
            body_hash: String::new(),
            visibility: "pub".to_owned(),
            is_exported: true,
        });
    }
    FileExtraction {
        line_count,
        symbols,
        edges: Vec::new(),
    }
}
