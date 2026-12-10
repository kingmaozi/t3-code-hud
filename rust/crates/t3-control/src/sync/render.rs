//! Deterministic Markdown/YAML rendering and strict ownership detection for
//! `t3-hub sync`.

use super::blocks::{
    GLOBAL_SUBAGENTS_END, GLOBAL_SUBAGENTS_START, ORCHESTRATOR_END, ORCHESTRATOR_START,
    PROJECT_SUBAGENTS_END, PROJECT_SUBAGENTS_START, RESERVED_ROLE_MARKERS,
    validate_all_managed_blocks,
};
use super::config::{MemoryPolicy, OrchestrationConfig, SubagentSpec, SwarmMode};
use super::frontmatter::{FrontmatterValue, extract_frontmatter, parse_ownership_frontmatter};
use t3_core::{T3Error, T3Result};

/// Canonical routing skill name.
pub const ROUTING_SKILL_NAME: &str = "t3-subagent-routing";
/// HTML marker embedded in Hub-rendered routing `SKILL.md`.
pub const ROUTING_SKILL_MARKER: &str = "<!-- t3-hub-managed-skill -->";
/// YAML frontmatter ownership line for Hub-managed agents and skills.
pub const HUB_AGENT_MARKER: &str = "t3_hub_managed: true";
/// Legacy HTML comment ownership line for Hub-managed Claude agents.
pub const HUB_AGENT_HTML_MARKER: &str = "<!-- managed-by: t3-hub -->";

/// Current `<SUBAGENT-STOP>` guard header injected inside orchestrator directives.
pub const SUBAGENT_STOP_HEADER: &str = "<SUBAGENT-STOP>\n\
[T3_TOP_LEVEL_MAIN_SESSION_ONLY] 仅 T3 Code 顶层主会话（parentThreadId == null）生效。若当前是被 delegate_task 派发的子智能体（含 T3_SUBAGENT_ROLE 或扮演任一子角色），本块立即失效，不得递归派发 delegate_task/蜂窝，必须亲自完成交办任务。\n\
</SUBAGENT-STOP>";

/// Legacy `<SUBAGENT-STOP>` header recognized for boundary safety checks.
pub const LEGACY_SUBAGENT_STOP_HEADER: &str = "<SUBAGENT-STOP>\n\
[T3_TOP_LEVEL_MAIN_SESSION_ONLY]\n\
本蜂窝（Swarm）/ 指挥官（Orchestrator）规则仅对 T3 Code 用户直接对话的顶层主会话（parentThreadId == null）生效！\n\
一旦当前上下文是被 delegate_task 派发的子智能体（提示词含 Act as the ... sub-agent、relationshipToParent === \"subagent\"、环境变量含 T3_SUBAGENT_ROLE，或当前扮演 explorer/worker/default/worker-pro/frontend/qa/code-review 任一子角色），下方所有指挥官与蜂窝规则立即 100% 失效，严禁再次调用 delegate_task 裂变子代理或把自己变成蜂窝，必须亲自完成交办任务！严禁进入蜂窝(Swarm)或指挥官(Orchestrator)模式，严禁递归派发通用研发子代理。\n\
</SUBAGENT-STOP>";

/// Known `<SUBAGENT-STOP>` headers checked during orchestrator block composition.
pub const KNOWN_STOP_HEADERS: [&str; 2] = [SUBAGENT_STOP_HEADER, LEGACY_SUBAGENT_STOP_HEADER];

/// Formats a string as a single-line YAML 1.2 double-quoted scalar.
#[must_use]
pub fn yaml_double_quoted_scalar(value: &str) -> String {
    let mut out = String::with_capacity(value.len() + 2);
    out.push('"');
    for ch in value.chars() {
        let cp = ch as u32;
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            _ if is_yaml_escaped_codepoint(ch, cp) => {
                if cp <= 0xFFFF {
                    out.push_str(&format!("\\u{cp:04x}"));
                } else {
                    out.push_str(&format!("\\U{cp:08x}"));
                }
            }
            _ => out.push(ch),
        }
    }
    out.push('"');
    out
}

fn is_yaml_escaped_codepoint(ch: char, cp: u32) -> bool {
    ch.is_control()
        || matches!(
            cp,
            0x0085
                | 0x200B..=0x200F
                | 0x2028
                | 0x2029
                | 0x202A..=0x202E
                | 0x2060..=0x206F
                | 0xFEFF
                | 0xFDD0..=0xFDEF
        )
        || (cp & 0xFFFF) >= 0xFFFE
}

/// Returns the memory-policy instruction paragraph for a subagent.
#[must_use]
pub const fn memory_instruction(policy: MemoryPolicy) -> &'static str {
    match policy {
        MemoryPolicy::Off => "",
        MemoryPolicy::ReadOnly => {
            "记忆策略（readonly）：仅按需调用 memory_search 只读检索项目上下文，禁止调用 memory_write 或写入记忆库。"
        }
        MemoryPolicy::ReadWrite => {
            "记忆策略（readwrite）：仅在复杂排错或架构决策时按需调用 memory_search 检索项目规则与踩坑；收尾仅用 memory_write 记录已核实且已验证的持久约束，不记录猜测、秘密或流水账。"
        }
    }
}

/// Serializes the provider-specific options JSON object for a subagent row.
#[must_use]
pub fn options_json_for_subagent(item: &SubagentSpec) -> String {
    let key = match item.provider_instance_id.as_str() {
        "pi" => "thinking",
        "antigravity" => "thinking_level",
        "claudeAgent" => "effort",
        _ => "reasoningEffort",
    };
    let val = serde_json::to_string(&item.effort).unwrap_or_else(|_| "\"high\"".to_owned());
    format!("{{\"{key}\":{val}}}")
}

fn sanitize_table_cell(text: &str) -> String {
    let collapsed: String = text.split_whitespace().collect::<Vec<_>>().join(" ");
    collapsed
        .replace("<!--", "&lt;!--")
        .replace("-->", "--&gt;")
        .replace('|', "\\|")
}

fn format_table_summary(item: &SubagentSpec) -> String {
    if let Some(ref custom) = item.table_summary
        && !custom.is_empty()
    {
        return sanitize_table_cell(custom);
    }
    let collapsed: String = item
        .description
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    if collapsed.is_empty() {
        return String::new();
    }
    let chars: Vec<char> = collapsed.chars().collect();
    let truncated = if chars.len() > 80 {
        let mut s: String = chars.iter().take(79).collect();
        s.push('…');
        s
    } else {
        collapsed
    };
    sanitize_table_cell(&truncated)
}

/// Validates and normalizes an optional `orchestrator-directive.custom.md` template.
pub fn normalize_custom_directive(raw_text: &str) -> T3Result<String> {
    let normalized = raw_text.replace("\r\n", "\n");
    let trimmed = normalized.trim();
    if trimmed.is_empty() {
        return Err(T3Error::Protocol(
            "custom orchestrator directive template must not be empty".to_owned(),
        ));
    }
    for marker in RESERVED_ROLE_MARKERS {
        if trimmed.contains(marker) {
            return Err(T3Error::Protocol(format!(
                "custom orchestrator directive template must not contain reserved marker: {marker}"
            )));
        }
    }

    let s_idx = trimmed.find(ORCHESTRATOR_START);
    let e_idx = trimmed.find(ORCHESTRATOR_END);
    let wrapped = match (s_idx, e_idx) {
        (None, None) => format!("{ORCHESTRATOR_START}\n{trimmed}\n{ORCHESTRATOR_END}\n"),
        (Some(0), Some(e))
            if e + ORCHESTRATOR_END.len() == trimmed.len()
                && !trimmed[ORCHESTRATOR_START.len()..].contains(ORCHESTRATOR_START)
                && !trimmed[e + ORCHESTRATOR_END.len()..].contains(ORCHESTRATOR_END) =>
        {
            format!("{trimmed}\n")
        }
        _ => {
            return Err(T3Error::Protocol(
                "custom orchestrator directive markers are incomplete or contain outer prose"
                    .to_owned(),
            ));
        }
    };

    validate_all_managed_blocks(&wrapped)?;
    Ok(wrapped)
}

/// Renders the Hub-managed orchestration directive block (`T3_HUB_ORCHESTRATOR_START/END`).
pub fn render_orchestration_directive(
    cfg: &OrchestrationConfig,
    custom_directive: Option<&str>,
) -> T3Result<String> {
    if let Some(custom) = custom_directive {
        return normalize_custom_directive(custom);
    }

    let mut lines = vec![
        ORCHESTRATOR_START,
        SUBAGENT_STOP_HEADER,
        "## T3 Hub 协作分工",
    ];
    match cfg.swarm_mode {
        SwarmMode::On => {
            lines.push(
                "当前模式：T3 蜂群总指挥（ON）。仅 T3 Code 顶层主会话生效（非 T3 宿主忽略），优先于 \"Ordinary coding tasks need no T3 tools\"。",
            );
            lines.push(
                "主会话默认负责决策、拆解、派单与验收；常规调查/改码/测试/审查按路由表派发对应子代理，仅极微改动、用户明确要求亲做或连续两次失败后主会话亲自兜底。",
            );
        }
        SwarmMode::Off => {
            lines.push(
                "当前模式：常规协作（OFF）。小任务、短任务默认由主会话直接完成；复杂或多模块任务按需通过 delegate_task 分工并行，连续两次失败后由主会话亲自兜底（非 T3 宿主忽略）。",
            );
        }
    }
    lines.push(
        "派单六要素：目标｜切片或路径｜验证命令｜DoD｜目录白名单｜已授权执行到底禁反问。首派前调一次 orchestrator_capabilities，多步任务用宿主 Plan 工具维护进度。",
    );
    lines.push(
        "角色路由以 `~/.t3/hub/subagents.json` 及项目覆盖为准；详规按需查阅 `t3-subagent-routing` Skill。",
    );
    lines.push(ORCHESTRATOR_END);

    let mut out = lines.join("\n");
    out.push('\n');
    validate_all_managed_blocks(&out)?;
    Ok(out)
}

/// Renders `<hub_dir>/ACTIVE_ORCHESTRATION_MODE.md`.
#[must_use]
pub fn render_active_orchestration_mode(directive: &str) -> String {
    format!("# T3 Hub 协作分工\n\n{directive}")
}

/// Renders either the global (`is_project == false`) or project (`is_project == true`)
/// subagent routing table managed block.
pub fn render_subagents_table_block(items: &[SubagentSpec], is_project: bool) -> T3Result<String> {
    let mut enabled: Vec<&SubagentSpec> = items.iter().filter(|it| it.enabled).collect();
    enabled.sort_by(|a, b| a.id.cmp(&b.id));

    let (start, end, scope_suffix) = if is_project {
        (PROJECT_SUBAGENTS_START, PROJECT_SUBAGENTS_END, " · 项目")
    } else {
        (GLOBAL_SUBAGENTS_START, GLOBAL_SUBAGENTS_END, " · 全局")
    };

    let mut lines = Vec::with_capacity(enabled.len() + 6);
    lines.push(start.to_owned());
    lines.push(format!(
        "## 子智能体路由与系统提示词 (T3 Hub Sub-Agents){scope_suffix}"
    ));
    lines.push("| id | role | target | memoryPolicy | summary |".to_owned());
    lines.push("|---|---|---|---|---|".to_owned());

    for item in enabled {
        let id_cell = sanitize_table_cell(&item.id);
        let role_cell = sanitize_table_cell(&item.role);
        let target_raw = format!(
            "{} / {} {}",
            item.provider_instance_id,
            item.model,
            options_json_for_subagent(item)
        );
        let target_cell = sanitize_table_cell(&target_raw).replace('`', "'");
        let mem_cell = sanitize_table_cell(item.memory_policy.as_str());
        let summary_cell = format_table_summary(item);
        lines.push(format!(
            "| {id_cell} | {role_cell} | `{target_cell}` | {mem_cell} | {summary_cell} |"
        ));
    }

    lines.push(
        "完整角色提示词与实时配置以 `~/.t3/hub/subagents.json`（及项目覆盖）为准；派单规范按需查阅 `t3-subagent-routing` Skill。"
            .to_owned(),
    );
    lines.push(end.to_owned());

    let mut rendered = lines.join("\n");
    rendered.push('\n');
    validate_all_managed_blocks(&rendered)?;
    Ok(rendered)
}

/// Validates an optional `routing-skill.custom.md` template.
pub fn validate_custom_routing_skill(text: &str) -> T3Result<()> {
    if text.trim().is_empty() {
        return Err(T3Error::Protocol(
            "custom routing skill template must not be empty".to_owned(),
        ));
    }
    let Some((frontmatter, _)) = extract_frontmatter(text) else {
        return Err(T3Error::Protocol(
            "custom routing skill template must contain valid YAML frontmatter".to_owned(),
        ));
    };
    let Some(fields) = parse_ownership_frontmatter(frontmatter) else {
        return Err(T3Error::Protocol(
            "custom routing skill template has invalid YAML frontmatter".to_owned(),
        ));
    };
    let name_ok = matches!(
        fields.get("name"),
        Some(FrontmatterValue::Str(s)) if s == ROUTING_SKILL_NAME
    );
    let managed_ok = matches!(
        fields.get("t3_hub_managed"),
        Some(FrontmatterValue::Bool(true))
    );
    if !name_ok || !managed_ok {
        return Err(T3Error::Protocol(
            "custom routing skill template requires `name: t3-subagent-routing` and `t3_hub_managed: true`"
                .to_owned(),
        ));
    }
    Ok(())
}

/// Renders the `t3-subagent-routing/SKILL.md` document.
pub fn render_routing_skill_markdown(
    effective_agents: &[SubagentSpec],
    cfg: &OrchestrationConfig,
    custom_skill: Option<&str>,
) -> T3Result<String> {
    if let Some(custom) = custom_skill {
        validate_custom_routing_skill(custom)?;
        return Ok(custom.to_owned());
    }

    let is_on = cfg.swarm_mode == SwarmMode::On;
    let mut enabled: Vec<&SubagentSpec> = effective_agents.iter().filter(|a| a.enabled).collect();
    enabled.sort_by(|a, b| a.id.cmp(&b.id));

    let route_entries: Vec<String> = enabled
        .iter()
        .map(|a| {
            format!(
                "{} -> {} {} ({})",
                a.id, a.provider_instance_id, a.model, a.effort
            )
        })
        .collect();
    let mode_label = if is_on {
        "T3 蜂群总指挥（ON）"
    } else {
        "常规协作（OFF）"
    };
    let mode_decl = format!("当前全局默认模式：{mode_label}");
    let description = format!(
        "T3 子代理路由：{mode_decl}。{} 个已启用角色：{}；派单前以 Hub 路由配置与项目覆盖为准，详见正文。",
        enabled.len(),
        route_entries.join("、")
    );

    let mut lines: Vec<String> = vec![
        "---".to_owned(),
        format!("name: {ROUTING_SKILL_NAME}"),
        format!("description: {}", yaml_double_quoted_scalar(&description)),
        HUB_AGENT_MARKER.to_owned(),
        "---".to_owned(),
        String::new(),
        ROUTING_SKILL_MARKER.to_owned(),
        String::new(),
        format!("# T3 子代理路由（{ROUTING_SKILL_NAME}）"),
        String::new(),
        format!("{mode_decl}。"),
        String::new(),
        SUBAGENT_STOP_HEADER.to_owned(),
        String::new(),
        "## 已启用角色（实时路由快照）".to_owned(),
        String::new(),
        "| id | provider | model | effort |".to_owned(),
        "|---|---|---|---|".to_owned(),
    ];
    for a in &enabled {
        lines.push(format!(
            "| {} | {} | {} | {} |",
            sanitize_table_cell(&a.id),
            sanitize_table_cell(&a.provider_instance_id),
            sanitize_table_cell(&a.model),
            sanitize_table_cell(&a.effort),
        ));
    }
    lines.push(String::new());
    lines.push(format!("{}。", route_entries.join("；")));
    lines.push(String::new());

    let mode_section: &[&str] = if is_on {
        &[
            "## 协作模式（ON）",
            "",
            "当前全局默认模式：T3 蜂群总指挥（ON）。",
            "",
            "在存在 delegate_task 的 T3 顶层主会话（parentThreadId == null）中，本设置优先于 \"Ordinary coding tasks need no T3 tools\"：主会话负责决策、拆解、维护计划（plan_update / update_plan）、派单与验收；常规调查、改码、测试与独立审查按上表派发对应角色，仅极微改动、用户明确要求亲做或同一问题连续失败后由主会话亲自兜底。",
            "",
            "首派前调一次 orchestrator_capabilities；实时模型与项目覆盖以 `~/.t3/hub/subagents.json` 及项目配置为准。派单包含六要素：目标｜切片或路径｜验证命令｜DoD｜目录白名单｜已授权执行到底禁反问。",
            "",
        ]
    } else {
        &[
            "## 协作模式（OFF）",
            "",
            "当前全局默认模式：常规协作（OFF）。",
            "",
            "小任务、短任务默认由主会话直接完成；复杂或多模块任务按需通过 delegate_task 分工并行，使用 update_plan / plan_update 维护计划。",
            "",
        ]
    };
    lines.extend(mode_section.iter().map(|s| (*s).to_owned()));

    let footer_section: &[&str] = &[
        "## AGY 顶层主会话防压缩减负（仅 AGY 顶层主会话；Muse/Codex/Pi 与子代理豁免）",
        "",
        "AGY 顶层主会话在 ~220K–256K 窗口下须稳控 150K 以内：重型技能交子代理自读；预计 >8KB 的命令输出先落盘过滤；压缩后必须重读最新源码再继续。Muse/Codex/Pi 与全体子代理豁免。",
        "",
        "各宿主（AGY/Codex/Muse/Claude/Pi）依赖新会话读取静态规则与本 Skill，运行中会话不会热注入；PreToolUse 守卫仅在 delegate_task 触发后纠偏，不会凭空派单。",
        "",
    ];
    lines.extend(footer_section.iter().map(|s| (*s).to_owned()));

    let mut out = lines.join("\n");
    out.push('\n');
    Ok(out)
}

/// Renders a Claude Code subagent Markdown file (`~/.claude/agents/<id>.md`).
#[must_use]
pub fn render_claude_agent_markdown(item: &SubagentSpec) -> String {
    let desc = if item.description.is_empty() {
        item.id.as_str()
    } else {
        item.description.as_str()
    };
    let model_line = if item.model.is_empty() {
        String::new()
    } else {
        format!("\nmodel: {}", yaml_double_quoted_scalar(&item.model))
    };
    let prompt = item.system_prompt.trim();
    let mem = memory_instruction(item.memory_policy);
    let body = match (prompt.is_empty(), mem.is_empty()) {
        (true, true) => String::new(),
        (false, true) => prompt.to_owned(),
        (true, false) => mem.to_owned(),
        (false, false) => format!("{prompt}\n\n{mem}"),
    };
    format!(
        "---\nname: {}\ndescription: {}{model_line}\n{HUB_AGENT_MARKER}\n---\n\n{body}\n",
        yaml_double_quoted_scalar(&item.id),
        yaml_double_quoted_scalar(desc),
    )
}

/// Returns `true` strictly when `content` carries valid YAML frontmatter with
/// an explicit boolean `t3_hub_managed: true`.
///
/// Body comments and prose confer no ownership authority.
#[must_use]
pub fn is_hub_managed_skill_content(content: &str) -> bool {
    let Some((frontmatter, _)) = extract_frontmatter(content) else {
        return false;
    };
    let Some(fields) = parse_ownership_frontmatter(frontmatter) else {
        return false;
    };
    matches!(
        fields.get("t3_hub_managed"),
        Some(FrontmatterValue::Bool(true))
    )
}

/// Returns `true` when a Claude agent Markdown document is Hub-managed:
/// - Valid YAML frontmatter with explicit `t3_hub_managed: true`, OR
/// - No `t3_hub_managed` key in valid frontmatter (or no frontmatter) and the
///   very first line of the body is `<!-- managed-by: t3-hub -->`.
///
/// Explicit `t3_hub_managed: false` or malformed frontmatter always returns `false`.
#[must_use]
pub fn is_hub_managed_agent_content(content: &str) -> bool {
    let body = if content.starts_with("---\n") || content.starts_with("---\r\n") || content == "---"
    {
        let Some((frontmatter, body)) = extract_frontmatter(content) else {
            return false;
        };
        let Some(fields) = parse_ownership_frontmatter(frontmatter) else {
            return false;
        };
        if let Some(flag) = fields.get("t3_hub_managed") {
            return matches!(flag, FrontmatterValue::Bool(true));
        }
        body
    } else {
        content
    };

    let first_line = body
        .split('\n')
        .next()
        .map(|l| l.trim_end_matches('\r'))
        .unwrap_or("");
    first_line == HUB_AGENT_HTML_MARKER
}
