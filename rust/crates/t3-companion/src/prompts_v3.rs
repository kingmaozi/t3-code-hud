//! V3 CTO anti-bloat prompts, `/grill-me` vocabulary elevation rules, and
//! zero-LLM deterministic `#3` commercial delivery compiler.
use crate::{Config, Error, Result, SessionVault};
use serde_json::Value;

/// Shared anti-bloat rule for both `stable` and `active` CTO modes.
pub const CTO_ANTI_BLOAT_RULE: &str = "【顶级 CTO 防膨胀总纲】\
先删后加：每条优化建议必须明确说明顺手删简或替换哪段旧逻辑，禁止只加不删、叠床架屋。\
每轮只吐最值钱的 1 刀：聚焦当下最致命的 1 个风险、漏项或边界歧义，不列冗长清单。\
证据驱动：结论必须锚定已核实的现场证据，缺证据就先读再断，绝不拍脑袋猜测。\
架构大改永不自动托管：涉及架构变更、状态机重构、资金或权限红线的决策一律交老板人工拍板，严禁自动执行。";

/// Boss `#1` requirement deep grilling & vocabulary elevation rule.
pub const GRILL_ME_PROMPT_RULE: &str = "【需求互搏与词汇升维规范】\
智能分流：遇到 /btw 或明确的随手快问时，直接给出简洁答复，保持 grill 为 null 或返回 grill.action=\"direct_fast_answer\"（旁路快问保持 grill 为 null 或 direct_fast_answer 均不会破坏已进行中的拍板状态或已拍板交付包）；遇到明确 /grill 或存在关键歧义的新需求时，按状态机推进 grill。\
1) reframe：用不超过 3 句大白话为商业目标降噪（summary、goal），并输出专业工程词汇升维表 terms[{raw, formal}]，把老板口语准确对齐为工程概念。\
2) question：每次只问 1 个最致命的架构或边界问题，提供 2 至 4 个具体选项 options[{id, label, tradeOff, recommended}]，标出推荐项与真实代价权衡，并设置 allowCustom=true 允许自定义补充。\
3) spec：关键歧义清零后输出极简 4 项一页纸规格 spec{goal, invariants[], nonGoals[], contract, acceptance[]}，交老板人工核对。\
严禁越权：模型绝对禁止伪造或输出 approved、package_ready、approvalId、approvedSpecDigest、handoffPackage 或 digest；拍板落盘、重置活跃拍板或生成交付包只能由老板点击按钮在服务端完成。";

fn str_list(v: &Value) -> Vec<String> {
    v.as_array()
        .map(|arr| {
            arr.iter()
                .filter_map(|item| item.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default()
}

fn push_bullets(out: &mut String, title: &str, items: &[String]) {
    if items.is_empty() {
        return;
    }
    out.push_str(title);
    out.push('\n');
    for (idx, item) in items.iter().enumerate() {
        out.push_str(&format!("{}. {}\n", idx + 1, item));
    }
}

/// Deterministic zero-LLM `#3` commercial zero-bandaid delivery compiler using a
/// fresh default `SessionVault` for redaction verification.
pub fn compile_delivery_package(
    spec: &Value,
    card: &Value,
    locked_constraints: &Value,
) -> Result<String> {
    let mut vault = SessionVault::new(Config::default())?;
    compile_delivery_package_with_vault(spec, card, locked_constraints, &mut vault)
}

/// Deterministic zero-LLM `#3` commercial zero-bandaid delivery compiler using
/// the caller's scoped `SessionVault`.
///
/// The resulting package is strictly for human copy/fill into the main chat
/// composer and never enters L2 automatic execution.
pub fn compile_delivery_package_with_vault(
    spec: &Value,
    card: &Value,
    locked_constraints: &Value,
    vault: &mut SessionVault,
) -> Result<String> {
    let goal = spec["goal"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or(Error::Invalid)?;
    let invariants = str_list(&spec["invariants"]);
    let non_goals = str_list(&spec["nonGoals"]);
    let contract = spec["contract"].as_str().map(str::trim).unwrap_or_default();
    let acceptance = str_list(&spec["acceptance"]);

    let mut card_redlines = Vec::new();
    let mut card_preferences = Vec::new();
    if let Some(items) = card["items"].as_array() {
        for item in items {
            let kind = item["kind"].as_str().unwrap_or_default();
            let Some(text) = item["text"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            else {
                continue;
            };
            match kind {
                "redline" => card_redlines.push(text.to_owned()),
                "preference" => card_preferences.push(text.to_owned()),
                _ => {}
            }
        }
    }

    let mut host_locked = Vec::new();
    if let Some(items) = locked_constraints.as_array() {
        for item in items {
            let text = item
                .as_str()
                .or_else(|| item["text"].as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty());
            if let Some(t) = text {
                host_locked.push(t.to_owned());
            }
        }
    }

    let mut out = String::new();
    out.push_str(
        "请按以下老板已拍板的商用交付规格直接执行。请自行定位相关源码、完成改动并跑全量验收，严禁打创可贴。\n\n",
    );
    out.push_str(&format!("【目标】\n{goal}\n\n"));

    if !invariants.is_empty() {
        push_bullets(&mut out, "【核心不变量（严禁破坏）】", &invariants);
        out.push('\n');
    }
    if !non_goals.is_empty() {
        push_bullets(&mut out, "【系统边界与明确不做】", &non_goals);
        out.push('\n');
    }
    if !contract.is_empty() {
        out.push_str(&format!("【数据契约与状态机】\n{contract}\n\n"));
    }
    if !acceptance.is_empty() {
        push_bullets(&mut out, "【可机测验收标准】", &acceptance);
        out.push('\n');
    }
    if !card_redlines.is_empty() {
        push_bullets(&mut out, "【项目战略卡已锁定红线】", &card_redlines);
        out.push('\n');
    }
    if !card_preferences.is_empty() {
        push_bullets(&mut out, "【项目偏好约束】", &card_preferences);
        out.push('\n');
    }
    if !host_locked.is_empty() {
        push_bullets(&mut out, "【宿主锁定临时红线】", &host_locked);
        out.push('\n');
    }

    out.push_str(
        "【交付硬纪律】\n\
1. 零创可贴：发现根因直修根因，先删简或替换旧逻辑再加新代码，严禁补丁叠补丁或绕过校验。\n\
2. 先红后绿：涉及缺陷修复或红线约束，先补修复前必红的最小复现单测，再落补丁跑全绿并附真实实证。\n\
3. 4 行白话验收单：完工后仅用 4 行大白话汇报（改了什么业务行为 / 核验了哪些红线与边界 / 实测验证结果 / 是否可上线及剩余风险）。",
    );

    vault.clean(&out)
}

/// Formats explicitly selected strategy card items into a redacted plain-language
/// handoff package without persisting or incrementing any revision.
pub fn format_handoff_items(items: &[(&str, &str)], vault: &mut SessionVault) -> Result<String> {
    if items.is_empty() {
        return Err(Error::Invalid);
    }
    let mut out = String::from("请按以下项目已确认约束执行，并自行定位源码完成验证：\n");
    for (idx, (kind, text)) in items.iter().enumerate() {
        let label = match *kind {
            "redline" => "红线",
            "preference" => "偏好",
            "spec" => "已拍板规格",
            _ => "目标",
        };
        out.push_str(&format!("{}. [{}] {}\n", idx + 1, label, text.trim()));
    }
    vault.clean(out.trim_end())
}
