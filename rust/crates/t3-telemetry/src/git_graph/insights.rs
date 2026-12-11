//! Static over-defensive and code-quality unified diff analyzer (`analyze_commit_diff`).

use super::diff::{compute_diff_stats, is_test_file_path, normalize_git_diff_path};
use super::patterns::{
    CatchKind, count_type_guards, extract_diff_git_target, has_debug_statement,
    inspect_catch_on_line, is_closing_catch_brace, is_comment_only_catch_body_line,
    is_debug_skipped_directory, is_insight_skipped_path, is_insight_source_ext,
    is_long_line_excluded, is_redundant_guard_line, parse_hunk_header, truncate_insight_snippet,
};
use super::types::{DiffAnalysis, DiffInsight, InsightLocation, NumstatFile};
use std::collections::{BTreeMap, HashMap};

const INSIGHT_MAX_PATTERN_LINE_LEN: usize = 4_000;

/// Runs static over-defensive and code-quality analysis on a unified diff and numstat list.
#[must_use]
pub fn analyze_commit_diff(files: &[NumstatFile], raw_diff: &str) -> DiffAnalysis {
    let diff_stats = compute_diff_stats(files);
    let mut insights: Vec<DiffInsight> = Vec::new();
    let mut file_insight_counts: HashMap<String, usize> = HashMap::new();

    let mut record_file_hit = |file_path: &str| {
        if !file_path.is_empty() {
            let entry = file_insight_counts.entry(file_path.to_owned()).or_insert(0);
            *entry = entry.saturating_add(1);
        }
    };

    // Parse added lines for non-test, non-skipped source files using hunk line-count state machine.
    let mut added_by_file: BTreeMap<String, Vec<(usize, String)>> = BTreeMap::new();
    if !raw_diff.is_empty() {
        let mut current_file: Option<String> = None;
        let mut current_new_line: usize = 0;
        let mut in_hunk = false;
        let mut remaining_old: usize = 0;
        let mut remaining_new: usize = 0;

        for raw_line in raw_diff.split('\n') {
            let line = raw_line.strip_suffix('\r').unwrap_or(raw_line);
            if line.starts_with("diff --git ") {
                current_file = extract_diff_git_target(line);
                current_new_line = 0;
                in_hunk = false;
                remaining_old = 0;
                remaining_new = 0;
                continue;
            }

            let inside_active_hunk = in_hunk && (remaining_old > 0 || remaining_new > 0);
            if !inside_active_hunk {
                if line.starts_with("--- ") {
                    in_hunk = false;
                    remaining_old = 0;
                    remaining_new = 0;
                    continue;
                }
                if let Some(rest) = line.strip_prefix("+++ ") {
                    in_hunk = false;
                    remaining_old = 0;
                    remaining_new = 0;
                    let target = rest.split('\t').next().unwrap_or("").trim();
                    if target == "/dev/null" {
                        current_file = None;
                    } else if let Some(b_path) = target.strip_prefix("b/") {
                        current_file = Some(normalize_git_diff_path(b_path));
                    } else if target.starts_with("\"b/")
                        && target.ends_with('"')
                        && target.len() > 4
                    {
                        current_file = Some(normalize_git_diff_path(&target[3..target.len() - 1]));
                    }
                    continue;
                }
                if line.starts_with("@@ ") {
                    if let Some((old_c, new_start, new_c)) = parse_hunk_header(line) {
                        remaining_old = old_c;
                        current_new_line = new_start;
                        remaining_new = new_c;
                        in_hunk = remaining_old > 0 || remaining_new > 0;
                    }
                    continue;
                }
                continue;
            }

            if line.starts_with("\\ No newline at end of file") {
                continue;
            }
            if let Some(added_content) = line.strip_prefix('+') {
                let line_no = current_new_line;
                current_new_line = current_new_line.saturating_add(1);
                remaining_new = remaining_new.saturating_sub(1);
                if remaining_old == 0 && remaining_new == 0 {
                    in_hunk = false;
                }
                if let Some(cf) = current_file.as_deref()
                    && !is_test_file_path(cf)
                    && !is_insight_skipped_path(cf)
                    && is_insight_source_ext(cf)
                {
                    added_by_file
                        .entry(cf.to_owned())
                        .or_default()
                        .push((line_no, added_content.to_owned()));
                }
            } else if line.starts_with('-') {
                remaining_old = remaining_old.saturating_sub(1);
                if remaining_old == 0 && remaining_new == 0 {
                    in_hunk = false;
                }
            } else if line.starts_with(' ') {
                current_new_line = current_new_line.saturating_add(1);
                remaining_old = remaining_old.saturating_sub(1);
                remaining_new = remaining_new.saturating_sub(1);
                if remaining_old == 0 && remaining_new == 0 {
                    in_hunk = false;
                }
            } else if line.starts_with("@@ ")
                && let Some((old_c, new_start, new_c)) = parse_hunk_header(line)
            {
                remaining_old = old_c;
                current_new_line = new_start;
                remaining_new = new_c;
                in_hunk = remaining_old > 0 || remaining_new > 0;
            }
        }
    }

    let mut deep_chain_hits: Vec<InsightLocation> = Vec::new();
    let mut empty_catch_hits: Vec<InsightLocation> = Vec::new();
    let mut redundant_guard_hits: Vec<InsightLocation> = Vec::new();
    let mut repeated_guard_hits: Vec<InsightLocation> = Vec::new();
    let mut repeated_guard_total: usize = 0;
    let mut repeated_guard_files: usize = 0;
    let mut long_or_deep_hits: Vec<InsightLocation> = Vec::new();
    let mut debug_stmt_hits: Vec<InsightLocation> = Vec::new();

    for (file, added_lines) in &added_by_file {
        let mut file_type_guard_hits: Vec<InsightLocation> = Vec::new();
        let mut file_type_guard_count: usize = 0;
        let is_debug_skipped_dir = is_debug_skipped_directory(file);

        for (idx, (line_no, content)) in added_lines.iter().enumerate() {
            let trimmed = content.trim();
            if trimmed.is_empty() {
                continue;
            }

            // 7. long-or-deep-code
            if !is_long_line_excluded(content) {
                let mut lead_spaces: usize = 0;
                let mut lead_tabs: usize = 0;
                for ch in content.chars() {
                    if ch == ' ' {
                        lead_spaces += 1;
                    } else if ch == '\t' {
                        lead_tabs += 1;
                    } else {
                        break;
                    }
                }
                if content.chars().count() > 220
                    || lead_spaces >= 14
                    || lead_tabs >= 7
                    || lead_spaces + lead_tabs * 2 >= 14
                {
                    long_or_deep_hits.push(InsightLocation {
                        file: file.clone(),
                        line: Some(*line_no),
                        snippet: truncate_insight_snippet(content),
                    });
                }
            }

            if content.len() > INSIGHT_MAX_PATTERN_LINE_LEN {
                continue;
            }

            let is_comment_only = trimmed.starts_with("//")
                || trimmed.starts_with("/*")
                || trimmed.starts_with('*')
                || trimmed.starts_with('#');
            if is_comment_only {
                continue;
            }

            // 1. deep-defensive-chain
            let opt_chain_count = content.matches("?.").count();
            let fallback_count = content.matches("??").count() + content.matches("||").count();
            if opt_chain_count >= 4 || (opt_chain_count >= 2 && fallback_count >= 2) {
                deep_chain_hits.push(InsightLocation {
                    file: file.clone(),
                    line: Some(*line_no),
                    snippet: truncate_insight_snippet(content),
                });
            }

            // 2. empty-catch (linear O(n) scan + multi-line added catch block)
            match inspect_catch_on_line(content) {
                Some(CatchKind::Empty) => {
                    empty_catch_hits.push(InsightLocation {
                        file: file.clone(),
                        line: Some(*line_no),
                        snippet: truncate_insight_snippet(content),
                    });
                }
                Some(CatchKind::Open) => {
                    let mut j = idx + 1;
                    let mut expected_line = line_no.saturating_add(1);
                    while j < added_lines.len() && j <= idx + 3 {
                        let (next_line_no, next_content) = &added_lines[j];
                        if *next_line_no != expected_line {
                            break;
                        }
                        let next_trim = next_content.trim();
                        if is_closing_catch_brace(next_trim) {
                            empty_catch_hits.push(InsightLocation {
                                file: file.clone(),
                                line: Some(*line_no),
                                snippet: truncate_insight_snippet(content),
                            });
                            break;
                        }
                        if is_comment_only_catch_body_line(next_trim) {
                            j += 1;
                            expected_line = expected_line.saturating_add(1);
                            continue;
                        }
                        break;
                    }
                }
                None => {}
            }

            // 3. redundant-guard
            if is_redundant_guard_line(content) {
                redundant_guard_hits.push(InsightLocation {
                    file: file.clone(),
                    line: Some(*line_no),
                    snippet: truncate_insight_snippet(content),
                });
            }

            // 4. repeated-type-guards
            let tg_count = count_type_guards(content);
            if tg_count > 0 {
                file_type_guard_count = file_type_guard_count.saturating_add(tg_count);
                file_type_guard_hits.push(InsightLocation {
                    file: file.clone(),
                    line: Some(*line_no),
                    snippet: truncate_insight_snippet(content),
                });
            }

            // 8. debug-statements
            if !is_debug_skipped_dir && has_debug_statement(content) {
                debug_stmt_hits.push(InsightLocation {
                    file: file.clone(),
                    line: Some(*line_no),
                    snippet: truncate_insight_snippet(content),
                });
            }
        }

        if file_type_guard_count >= 6 {
            repeated_guard_files += 1;
            repeated_guard_total = repeated_guard_total.saturating_add(file_type_guard_count);
            repeated_guard_hits.extend(file_type_guard_hits);
        }
    }

    if !deep_chain_hits.is_empty() {
        for h in &deep_chain_hits {
            record_file_hit(&h.file);
        }
        let n = deep_chain_hits.len();
        insights.push(DiffInsight {
            id: "deep-defensive-chain".to_owned(),
            category: "over_defensive".to_owned(),
            severity: "warn".to_owned(),
            title_zh: "深层防御链式判空".to_owned(),
            title_en: "Deep defensive optional-chaining".to_owned(),
            detail_zh: format!(
                "发现 {n} 处单行密集 ?. / ?? / || 兜底链，建议在入口边界统一归一化数据结构。"
            ),
            detail_en: format!(
                "Found {n} line(s) with dense ?. / ?? / || fallback chains; consider normalizing data at the boundary."
            ),
            count: n,
            locations: deep_chain_hits.into_iter().take(6).collect(),
        });
    }

    if !empty_catch_hits.is_empty() {
        for h in &empty_catch_hits {
            record_file_hit(&h.file);
        }
        let n = empty_catch_hits.len();
        insights.push(DiffInsight {
            id: "empty-catch".to_owned(),
            category: "over_defensive".to_owned(),
            severity: "warn".to_owned(),
            title_zh: "空 catch 静默吞错".to_owned(),
            title_en: "Empty catch block swallowing errors".to_owned(),
            detail_zh: format!(
                "发现 {n} 处新增空 catch 块，可能掩盖真实异常；建议记录日志或限定预期错误码。"
            ),
            detail_en: format!(
                "Found {n} added empty catch block(s) that may hide failures; consider logging or narrowing expected errors."
            ),
            count: n,
            locations: empty_catch_hits.into_iter().take(6).collect(),
        });
    }

    if !redundant_guard_hits.is_empty() {
        for h in &redundant_guard_hits {
            record_file_hit(&h.file);
        }
        let n = redundant_guard_hits.len();
        insights.push(DiffInsight {
            id: "redundant-guard".to_owned(),
            category: "over_defensive".to_owned(),
            severity: "warn".to_owned(),
            title_zh: "冗余类型与空值守卫".to_owned(),
            title_en: "Redundant type and nullish guard".to_owned(),
            detail_zh: format!(
                "发现 {n} 处单行重复 typeof / ?.() / 空值兜底叠加，可精简为单次明确校验。"
            ),
            detail_en: format!(
                "Found {n} line(s) stacking redundant typeof / ?.() / nullish guards; simplify to a single clear check."
            ),
            count: n,
            locations: redundant_guard_hits.into_iter().take(6).collect(),
        });
    }

    if repeated_guard_total > 0 {
        for h in &repeated_guard_hits {
            record_file_hit(&h.file);
        }
        insights.push(DiffInsight {
            id: "repeated-type-guards".to_owned(),
            category: "over_defensive".to_owned(),
            severity: "info".to_owned(),
            title_zh: "单文件高频重复类型守卫".to_owned(),
            title_en: "Repeated type guards in a single file".to_owned(),
            detail_zh: format!(
                "{repeated_guard_files} 个业务文件内新增 {repeated_guard_total} 处类型/空值守卫，建议抽取公共校验或依赖前置契约。"
            ),
            detail_en: format!(
                "{repeated_guard_total} type/nullish guards added across {repeated_guard_files} source file(s); consider centralizing validation."
            ),
            count: repeated_guard_total,
            locations: repeated_guard_hits.into_iter().take(6).collect(),
        });
    }

    // 5. test-heavy-ratio
    let code_added = diff_stats.code.added;
    let test_added = diff_stats.test.added;
    if (code_added >= 10 && test_added >= 80 && test_added >= code_added.saturating_mul(2))
        || (code_added == 0 && test_added >= 150)
    {
        let mut test_locs: Vec<(String, u64, u64)> = files
            .iter()
            .filter(|f| is_test_file_path(&f.path))
            .map(|f| {
                (
                    normalize_git_diff_path(&f.path),
                    f.added.unwrap_or(0),
                    f.deleted.unwrap_or(0),
                )
            })
            .filter(|(p, a, _)| !p.is_empty() && *a > 0)
            .collect();
        test_locs.sort_by_key(|a| std::cmp::Reverse(a.1));
        let locs: Vec<InsightLocation> = test_locs
            .into_iter()
            .map(|(file, a, d)| InsightLocation {
                file,
                line: None,
                snippet: format!("+{a} / -{d}"),
            })
            .collect();
        for h in &locs {
            record_file_hit(&h.file);
        }
        let ratio_str = if code_added > 0 {
            format!("{:.1}x", (test_added as f64) / (code_added as f64))
        } else {
            "∞".to_owned()
        };
        insights.push(DiffInsight {
            id: "test-heavy-ratio".to_owned(),
            category: "optimizable".to_owned(),
            severity: "warn".to_owned(),
            title_zh: "测试代码占比偏高".to_owned(),
            title_en: "High test-to-code addition ratio".to_owned(),
            detail_zh: format!(
                "业务代码新增 {code_added} 行，测试新增 {test_added} 行（比例 {ratio_str}），可检查是否存在重复样板测试。"
            ),
            detail_en: format!(
                "Added {test_added} test lines vs {code_added} code lines ({ratio_str} ratio); check for repetitive test boilerplate."
            ),
            count: (diff_stats.test.files as usize).max(1),
            locations: locs.into_iter().take(6).collect(),
        });
    }

    // 6. large-net-growth
    let net_code_growth = (diff_stats.code.added as i64) - (diff_stats.code.deleted as i64);
    let commit_wide_growth = net_code_growth >= 180
        && (diff_stats.code.deleted as f64) < (diff_stats.code.added as f64) * 0.12;
    let normalized_biz_files: Vec<(String, u64, u64)> = files
        .iter()
        .map(|f| {
            (
                normalize_git_diff_path(&f.path),
                f.added.unwrap_or(0),
                f.deleted.unwrap_or(0),
            )
        })
        .filter(|(p, _, _)| !p.is_empty() && !is_test_file_path(p) && !is_insight_skipped_path(p))
        .collect();
    let mut large_biz_files: Vec<(String, u64, u64)> = normalized_biz_files
        .iter()
        .filter(|(_, a, d)| *a >= 150 && *d <= 10)
        .cloned()
        .collect();
    large_biz_files.sort_by_key(|a| std::cmp::Reverse(a.1));

    if commit_wide_growth || !large_biz_files.is_empty() {
        let large_count = large_biz_files.len();
        let target_files = if large_count > 0 {
            large_biz_files
        } else {
            let mut growing: Vec<(String, u64, u64)> = normalized_biz_files
                .into_iter()
                .filter(|(_, a, d)| a > d)
                .collect();
            growing.sort_by_key(|a| std::cmp::Reverse(a.1.saturating_sub(a.2)));
            growing
        };
        let locs: Vec<InsightLocation> = target_files
            .into_iter()
            .map(|(file, a, d)| InsightLocation {
                file,
                line: None,
                snippet: format!("+{a} / -{d}"),
            })
            .collect();
        for h in &locs {
            record_file_hit(&h.file);
        }
        insights.push(DiffInsight {
            id: "large-net-growth".to_owned(),
            category: "optimizable".to_owned(),
            severity: "info".to_owned(),
            title_zh: "业务代码大块净增长".to_owned(),
            title_en: "Large net code growth".to_owned(),
            detail_zh: format!(
                "业务代码净增 +{net_code_growth} 行（+{} / -{}），可评估是否能复用现有逻辑或拆分模块。",
                diff_stats.code.added, diff_stats.code.deleted
            ),
            detail_en: format!(
                "Net code growth of +{net_code_growth} lines (+{} / -{}); consider reusing helpers or splitting modules.",
                diff_stats.code.added, diff_stats.code.deleted
            ),
            count: if large_count > 0 { large_count } else { 1 },
            locations: locs.into_iter().take(6).collect(),
        });
    }

    // 7. long-or-deep-code
    if long_or_deep_hits.len() >= 3 {
        for h in &long_or_deep_hits {
            record_file_hit(&h.file);
        }
        let n = long_or_deep_hits.len();
        insights.push(DiffInsight {
            id: "long-or-deep-code".to_owned(),
            category: "optimizable".to_owned(),
            severity: "info".to_owned(),
            title_zh: "超长代码行或过深嵌套".to_owned(),
            title_en: "Long lines or deep nesting".to_owned(),
            detail_zh: format!(
                "发现 {n} 处超长（>220 字符）或深层缩进代码行，建议提取早返回或辅助函数提升可读性。"
            ),
            detail_en: format!(
                "Found {n} long (>220 chars) or deeply indented source line(s); consider early returns or helper extraction."
            ),
            count: n,
            locations: long_or_deep_hits.into_iter().take(6).collect(),
        });
    }

    // 8. debug-statements
    if !debug_stmt_hits.is_empty() {
        for h in &debug_stmt_hits {
            record_file_hit(&h.file);
        }
        let n = debug_stmt_hits.len();
        insights.push(DiffInsight {
            id: "debug-statements".to_owned(),
            category: "optimizable".to_owned(),
            severity: "warn".to_owned(),
            title_zh: "疑似残留调试语句".to_owned(),
            title_en: "Leftover debug statements".to_owned(),
            detail_zh: format!(
                "在业务源码中发现 {n} 处新增 console.log/debug/trace 或 debugger，发布前建议清理。"
            ),
            detail_en: format!(
                "Found {n} added console.log/debug/trace or debugger statement(s) in source code; consider removing before release."
            ),
            count: n,
            locations: debug_stmt_hits.into_iter().take(6).collect(),
        });
    }

    DiffAnalysis {
        diff_stats,
        insights,
        file_insight_counts,
    }
}
