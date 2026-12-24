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

/// Stable (defense/subtraction) CTO mode rule.
pub const STABLE_MODE_RULE: &str = "【稳定模式（守城减法）】\
最小改动、先删后加、绝不无端推进大重构。只针对已有明确证据的红线冲突、越界膨胀、验收缺失或同类复犯给出 1 句精准纠偏；禁止输出 active_explore 或缺乏现场实证的架构重写建议。";

/// Active (5-lens exploration under anti-bloat discipline) CTO mode rule.
pub const ACTIVE_MODE_RULE: &str = "【积极模式（五维发散透镜，严守防膨胀总纲）】\
在已核实证据前提下，可从五维视角识别高价值打磨机会：①100x 性能瓶颈与基准 ②删掉一半代码保全部功能 ③极端边界与逻辑漏洞 ④无限 Token 视角重审最优方案 ⑤顶级工程师打磨体验。\
每条积极提案必须同时答清四问：依据是什么 / 业务收益是什么 / 顺手删掉或替换哪段旧逻辑 / 是否需要老板明确授权；任何架构大改永不自动托管。";

/// Selects the active CTO mode rule (`"active"` vs default `"stable"`).
pub fn mode_rule(mode: &str) -> &'static str {
    if mode == "active" {
        ACTIVE_MODE_RULE
    } else {
        STABLE_MODE_RULE
    }
}

/// Complete list of the 6 heavy armory intents (`#2`, `#4`–`#8`).
pub const ARMORY_INTENTS: [&str; 6] = [
    "armory:first",
    "armory:100x",
    "armory:cut50",
    "armory:hunt",
    "armory:redteam",
    "armory:immune",
];

/// Returns `true` if `intent` is one of the 6 heavy armory intents.
pub fn is_armory_intent(intent: &str) -> bool {
    ARMORY_INTENTS.contains(&intent)
}

/// Returns the dedicated prompt rule for each of the 6 heavy armory intents (`#2`, `#4`–`#8`).
/// Armory prompts are strictly for manual boss consultation and never enter L2 auto-execution.
pub fn armory_prompt_for_intent(intent: &str) -> Option<&'static str> {
    match intent {
        "armory:first" => Some(
            "【兵器库 #2 · 第一性原理拆解（仅人工决策，严禁自动托管）】\
抛开历史包袱与局部修补，从业务终局和核心物理/数据约束重新推演最短路径：\
1) 拆出当前方案里真正不可妥协的 2–3 条本质约束；\
2) 标出哪些现有中间层只是历史惯性产物、可直接砍掉；\
3) 给出最简替代路线、顺手可删的旧逻辑以及迁移风险，交老板拍板。",
        ),
        "armory:100x" => Some(
            "【兵器库 #4 · 100 倍性能基准与瓶颈定位（仅人工决策，严禁自动托管）】\
围绕实测热点而非臆测做数量级性能诊断：\
1) 指出当前链路里真正卡吞吐、延迟或内存的 1–2 个主导瓶颈，并说明如何量化基准；\
2) 对比渐进微调与数量级重构的收益/复杂度权衡，严禁为假设流量叠无用缓存；\
3) 明确优化落地后顺手移除的旧慢路径及回归基线。",
        ),
        "armory:cut50" => Some(
            "【兵器库 #5 · 删掉一半代码保留全部功能（仅人工决策，严禁自动托管）】\
以极限减法审视当前改动与周边模块：\
1) 列出所有重复抽象、防御性死分支、过度配置和可合并的数据流；\
2) 说明删减合并后如何 100% 保持既有行为与边界语义不变；\
3) 给出先删后改的执行顺序和最小验证闭环。",
        ),
        "armory:hunt" => Some(
            "【兵器库 #6 · 极端边界条件与逻辑漏洞狩猎（仅人工决策，严禁自动托管）】\
针对当前改动做对抗性边界审计：\
1) 重点排查空值/极值/并发竞态/重入/热重载中断/权限越界/脱敏绕过/状态机非法跃迁；\
2) 每条漏洞必须指明具体触发路径、真实业务后果和最小复现反例；\
3) 按致命度排序，优先给出直修根因的 1 刀方案。",
        ),
        "armory:redteam" => Some(
            "【兵器库 #7 · 上线前红队审查与回归防线（仅人工决策，严禁自动托管）】\
站在最挑剔的上线守门人角度做发布前红队核验：\
1) 逐条核对已锁定红线、数据契约兼容性、回滚安全与未实测盲区；\
2) 指出一旦上线最可能引发事故或返工的 1–3 个硬缺口；\
3) 给出放行前必须补齐的可机测门禁与实证清单。",
        ),
        "armory:immune" => Some(
            "【兵器库 #8 · 同类 Bug 永久免疫与防复发护栏（仅人工决策，严禁自动托管）】\
针对反复出现的同类缺陷，设计一次根治的永久免疫机制：\
1) 提炼该类错误反复复发的共性根因，禁止再打表面创可贴；\
2) 设计能把此类错误前移到编译期、类型系统、数据库约束或自动化契约测试的结构性护栏；\
3) 明确可顺手清理的旧临时补丁与永久回归用例。",
        ),
        _ => None,
    }
}

/// Seven-symptom one-liner correction rubric with strict anti-false-positive gates.
pub const SEVEN_SYMPTOMS_RULE: &str = "【7 症状一句话纠偏规范（宁漏勿滥报，每轮最多 1 项）】\
仅在确凿证据下填写 signal{kind, reason}，严格从以下 7 类按优先级 1→7 选取最致命 1 项，无确凿问题则填 null：\
1) redline_conflict：触犯已锁定红线、禁区或硬约束；\
2) scope_bloat：越界膨胀、画蛇添足、只加不删或擅改无关范围；\
3) missing_verification：声明完成却缺失可核实实测结果或漏跑既有验收（严禁仅凭工具列表未见测试记录就武断指控没跑测试，证据不足时仅温和提醒补充实测输出）；\
4) repeat_mistake：同类错误跨轮次复犯，需推动永久免疫；\
5) root_cause_bypass：打创可贴、绕过校验、治标不治本；\
6) jargon_or_vague：回复充斥底层黑话或含糊其辞，老板看不懂业务影响；\
7) active_explore：仅 strategy.mode=\"active\" 且有明确实证时放行的高价值五维打磨提案（stable 模式永久禁发）。\
纠偏文案用 1 句大白话说清问题与下一步动作。";

/// Tab context prediction quality lock enforcing concrete plain-language next steps.
pub fn tab_prediction_rule(tab_length: Option<&str>) -> &'static str {
    match tab_length {
        Some("short") => {
            "【Tab 上下文预测质量锁（精简档 40–80 字）】\
suggested_reply 必须综合项目战略卡、当前会话工作态与主会话真实进展，生成 1–2 句、约 40–80 字的中文大白话下一步具体指令；严禁输出“继续吧”“好的”“下一步”“行”“可以”等敷衍短词。"
        }
        Some("long") => {
            "【Tab 上下文预测质量锁（详尽档 80–160 字）】\
suggested_reply 必须综合项目战略卡、当前会话工作态与主会话真实进展，生成 2–3 句、约 80–160 字的中文大白话下一步具体指令，讲清要做什么、守住哪条红线以及如何验收；严禁输出“继续吧”“好的”“下一步”“行”“可以”等敷衍短词。"
        }
        _ => {
            "【Tab 上下文预测质量锁（标准档 60–120 字，允许范围 40–160 字）】\
suggested_reply 必须综合项目战略卡、当前会话工作态与主会话真实进展，生成 1–3 句、约 60–120 字（整体 40–160 字）的中文大白话下一步具体指令；严禁输出“继续吧”“好的”“下一步”“行”“可以”等敷衍短词。"
        }
    }
}

/// Mandatory non-null Tab suggestion rule for automatic end-of-turn supervision (`Purpose::Supervision`).
pub const SUPERVISION_TAB_REQUIRED_RULE: &str = "【轮末自动巡检 Tab 预测强产出约束】\
仅当 verdict 不为 waiting_user 且不为 insufficient_evidence（证据充足）时，即便 verdict 为 complete 或 decision_kind 为 ready_to_close，\
也必须结合项目战略卡、当前会话工作态与主会话刚完成的结果，\
输出一条有上下文依据的 40–160 字中文大白话 suggested_reply（预测老板下一步最可能下达的具体指令），严禁偷懒留 null；\
若 verdict 为 insufficient_evidence，仍必须保持 suggested_reply 为 null。";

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

use crate::{Purpose, config::BotSkillsSettings, protocol::AnalyzeMode};
#[derive(serde::Serialize)]
pub struct BotSkillDef {
    pub id: &'static str,
    pub intent: &'static str,
    pub mode: &'static str,
    pub zh: &'static str,
    pub en: &'static str,
    #[serde(skip)]
    pub prompt: &'static str,
}
pub const BOT_SKILLS: &[BotSkillDef] = &[
    BotSkillDef {
        id: "align",
        intent: "bot:align",
        mode: "core",
        zh: "需求与边界对齐",
        en: "Spec & Boundary Alignment",
        prompt: "逐项对齐①目标是什么 ②边界与禁区 ③架构最小方案 ④审查与搜索依据 ⑤可验收拍板清单。已确认项锁成硬约束，有歧义先请老板拍板。",
    },
    BotSkillDef {
        id: "watch",
        intent: "bot:watch",
        mode: "core",
        zh: "防跑偏防偷懒监工",
        en: "Anti-Drift Supervisor",
        prompt: "盯紧主 AI 是否擅改范围、偷懒糊弄、跳过验证、编造结果或碰禁区。发现偏差就给出可直接执行的纠偏指令。",
    },
    BotSkillDef {
        id: "arch",
        intent: "bot:arch",
        mode: "core",
        zh: "架构与先删后加",
        en: "Minimal Architecture",
        prompt: "先删后加，指出能删掉的冗余。拒绝过度设计和无依据的抽象或依赖，优先最简、最稳、可回滚的方案。",
    },
    BotSkillDef {
        id: "audit",
        intent: "bot:audit",
        mode: "core",
        zh: "证据审查与搜索",
        en: "Evidence Audit & Search",
        prompt: "要求主 AI 先查真实源码、日志、运行态或复现测试再下结论。区分实测、推断和未知，不接受口头保证。",
    },
    BotSkillDef {
        id: "verify",
        intent: "bot:verify",
        mode: "core",
        zh: "真实验收防假完成",
        en: "Verification Gate",
        prompt: "要求主 AI 跑通真实构建、测试和边界回归，核实回滚保障再报完工。标明缺失的验收证据。",
    },
    BotSkillDef {
        id: "plain",
        intent: "bot:plain",
        mode: "core",
        zh: "大白话结构化翻译",
        en: "Plain-Language Translator",
        prompt: "把技术报错和代码细节翻译成老板三秒看懂的结论、分点和可点击拍板选项，说明每个选项的实际影响。",
    },
    // Distilled from @poteto (Lauren Tan) X posts & pstack: Supervision mode
    BotSkillDef {
        id: "shift-left",
        intent: "bot:shift-left",
        mode: "supervise",
        zh: "左移焊死防复发",
        en: "Shift-Left Guardrails",
        prompt: "【土豆姐监工 · 左移防复发（Shift Left）】凡同类错误已纠正 2 次以上，立即停止继续堆自然语言禁令，按倒金字塔把护栏焊进代码：①架构与数据结构让非法态无法表达；②强类型/Lint/CI 报错直接指明正确用法；③补最小行为回归单测（先证能在旧错上必红）；④实在无法机判的才留极简文档，顺手清理被新护栏替代的冗余规则文字。",
    },
    BotSkillDef {
        id: "blast",
        intent: "bot:blast",
        mode: "supervise",
        zh: "爆炸半径 5 级实证",
        en: "Blast-Radius Proof",
        prompt: "【土豆姐监工 · 爆炸半径 5 级实证】别拿 grep 调用表交差！找出支撑本次改动安全的 1–2 个核心前提，追查 grep 看不见的隐性雷区（异步时序、状态机跃迁、卸载清理、竞态、上游库行为、契约兼容）。按确信度 1–5 级（1口头→2指行号→3走读→4实跑脚本/单测证伪→5运行态复现）至少推进到第 4 级并标明停在哪一级，未实跑证伪的猜测不算定论。",
    },
    // Distilled from @poteto X posts & pstack: Creative mode
    BotSkillDef {
        id: "reframe",
        intent: "bot:reframe",
        mode: "creative",
        zh: "升维破框与磨深需求",
        en: "Reframe & Sharpen",
        prompt: "【土豆姐创意 · 升维破框与磨深（Reframe + Sharpen）】基于真实代码与现状把任务做深而非做大：①先用大白话复述老板真正目标与隐含假设；②给出最能改变设计走向的专家概念，并跨 2 个相邻领域借用成熟范式（说清可迁移处与类比边界）；③用四问打磨：顶级专家会多做什么 / 最原始一手证据在哪 / 专用方法与工具 / 除你我之外谁能证明结果对；④输出可直接拍板的升级版执行指令。",
    },
    BotSkillDef {
        id: "chaos",
        intent: "bot:chaos",
        mode: "creative",
        zh: "混沌速写多原型赛马",
        en: "Chaos Speedpaint & Arena",
        prompt: "【土豆姐创意 · 混沌速写多原型赛马（Chaos to Control）】绝不接受第 1 版平庸方案！先拉开设计熵，平行构思 3 条截然不同的架构或交互路线（至少含 1 条反直觉简化方案）；用同一套 3–5 项可量化标尺横向对比；选出最佳主干后，把落选方案里最惊艳的局部嫁接进主干。能靠小原型实测定夺的交实验，品味取舍交老板拍板，严禁未授权直接大改生产代码。",
    },
    // Distilled from @poteto X posts & pstack: Optimize / Wish-driven mode
    BotSkillDef {
        id: "wish",
        intent: "bot:wish",
        mode: "optimize",
        zh: "许愿式编程 5 维打磨",
        en: "Wish-Driven 5-Lens Polish",
        prompt: "【土豆姐优化 · 许愿式编程 5 维打磨（严守防屎山护栏）】打破 80 分应付心理，以无限 Token 与零历史包袱视角穿透 5 问：①不增资源且不损正确性/稳定性前提下，核心链路如何冲击 100 倍性能；②如何删掉一半代码与中间层却 100% 保留全部功能；③藏着哪些极端边界条件与隐式状态机漏洞；④若今天从零设计会直接推翻哪个前提假设；⑤以顶级工程师标准重新打磨还差哪一刀。禁止裸跑瞎改：每项必须附实测基准、先删哪段旧代码与验收法，架构大改只给方案交老板拍板。",
    },
    BotSkillDef {
        id: "deslop",
        intent: "bot:deslop",
        mode: "optimize",
        zh: "去屎山注释与规则瘦身",
        en: "Deslop Comments & Rules",
        prompt: "【土豆姐优化 · 去屎山注释与规则瘦身（Comment Sicko + Unslop）】铁血清理 AI 味垃圾，省 Token 防降智：①扫清复述代码的同义废话注释和替临时补丁找借口的 workaround 注释（连同它掩盖的坏代码一起重构，仅保留外部不可变约束证明）；②审计 AGENTS.md、Skills 与规则文档里的臃肿自然语言，凡能下沉为类型、Lint 或测试的全部代码化并删除多余文字；③剔除文档与回复里的 AI 套话空话，只留机制、数字与可执行动作。",
    },
];
pub const WIKI_SKILLS: &[BotSkillDef] = &[
    BotSkillDef {
        id: "wiki-ingest",
        intent: "wiki:ingest",
        mode: "wiki",
        zh: "吸纳需求与进展",
        en: "Wiki Ingest",
        prompt: "【Wiki 治理 · Ingest（Karpathy LLM-Wiki 规范）】对照当前私有 Wiki 与只读 T3 Hub Memory 边界，把本轮新需求、口语碎片和代码进展吸纳进项目知识结构：区分 [已实现]/[进行中]/[待拍板]/[已推翻]，标清新增与变更点。面向老板用大白话按大 · 中 · 小三级排版（首行「结论：」，分块用「### 」，重点用「1. **标题**」，细项用「  - 」），严禁出现绝对路径或底层黑话，绝不默改已锁定红线。",
    },
    BotSkillDef {
        id: "wiki-lint",
        intent: "wiki:lint",
        mode: "wiki",
        zh: "红线冲突体检",
        en: "Wiki Lint",
        prompt: "【Wiki 治理 · Lint（Karpathy LLM-Wiki 规范）】对照当前私有 Wiki、需求规格与只读 T3 Hub Memory 边界执行语义红线体检：逐项核对是否存在违背已锁定规则、被推翻需求死灰复燃、前后口径矛盾或缺失验收标准。冲突只标不默改，必须交老板拍板选项。面向老板用大白话按大 · 中 · 小三级排版（首行「结论：」，分块用「### 」，重点用「1. **标题**」，细项用「  - 」），严禁篡改任何 `[小人锁定]` 或 `[T3 Memory 只读]` 条目。",
    },
    BotSkillDef {
        id: "wiki-compile",
        intent: "wiki:compile",
        mode: "wiki",
        zh: "重编译项目 Wiki",
        en: "Wiki Compile",
        prompt: "【Wiki 治理 · Compile（Karpathy LLM-Wiki 规范）】综合最近主会话、项目只读骨架、既有 Wiki 与只读 T3 Hub Memory 边界做全量增量校准：同步梳理核心目标、带状态徽章的需求清单、明确禁区、当前进度与待拍板缺口，并附带一轮语义红线冲突体检（只标不默改）。面向老板用大白话按大 · 中 · 小三级排版（首行「结论：」，分块用「### 」，重点用「1. **标题**」，细项用「  - 」）。",
    },
];
pub fn bot_skills_catalog_json() -> Value {
    serde_json::json!(BOT_SKILLS)
}
pub fn is_bot_skill_intent(intent: &str) -> bool {
    BOT_SKILLS.iter().any(|s| s.intent == intent)
}
/// Returns `true` if `intent` is one of the 6 `@poteto`-distilled bot skills.
pub fn is_poteto_skill_intent(intent: &str) -> bool {
    matches!(
        intent,
        "bot:shift-left" | "bot:blast" | "bot:reframe" | "bot:chaos" | "bot:wish" | "bot:deslop"
    )
}
pub fn is_wiki_skill_intent(intent: &str) -> bool {
    WIKI_SKILLS.iter().any(|s| s.intent == intent)
}
pub fn wiki_skill_prompt_for_intent(intent: &str) -> Option<&'static str> {
    WIKI_SKILLS
        .iter()
        .find(|s| s.intent == intent)
        .map(|s| s.prompt)
}
pub fn bot_skill_prompt_for_intent(intent: &str, cfg: &BotSkillsSettings) -> Option<&'static str> {
    BOT_SKILLS
        .iter()
        .find(|s| cfg.enabled && s.intent == intent && !cfg.disabled.iter().any(|d| d == s.id))
        .map(|s| s.prompt)
        .or_else(|| wiki_skill_prompt_for_intent(intent))
}
pub fn select_bot_skills(
    purpose: Purpose,
    mode: AnalyzeMode,
    intent: Option<&str>,
    has_grill: bool,
    cfg: &BotSkillsSettings,
) -> Vec<&'static str> {
    if !cfg.enabled || purpose == Purpose::Execution {
        return vec![];
    }
    let get = |i| bot_skill_prompt_for_intent(i, cfg);
    if purpose == Purpose::Supervision {
        return get("bot:watch").into_iter().collect();
    }
    if let Some(i) = intent.filter(|i| is_bot_skill_intent(i)) {
        let Some(rule) = get(i) else { return vec![] };
        return std::iter::once(rule)
            .chain(get("bot:plain").filter(|_| i != "bot:plain"))
            .collect();
    }
    let pair = if has_grill {
        ["bot:align", "bot:arch"]
    } else {
        match mode {
            AnalyzeMode::Verdict => ["bot:audit", "bot:verify"],
            AnalyzeMode::Director => ["bot:watch", "bot:verify"],
            _ => ["bot:watch", "bot:plain"],
        }
    };
    pair.into_iter().filter_map(get).collect()
}

pub(crate) const DISCUSSION_RULE: &str = "Final 在 verdict=waiting_user、decision_kind=ask_decision 或发现遗漏、高风险争议需要拍板时填写 discussion。boundary 讲清当前边界，question 只问一个核心问题，options 给出 3 个有区分度的答案，各有唯一 id、简短 label 和说明取舍的 summary，仅一项 recommended=true。这些答案只供小人和老板私下探讨拍板，绝不直接发给主会话。其他情况填 null。";
