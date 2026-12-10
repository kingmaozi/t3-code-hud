//! R5.4-A lane classification, reviewer/fallback/Fusion Dots routing,
//! mandatory P1 rules, and review prompt hints.

use super::collect::{
    CandidateInfo, SMALL_PROD_FILES_CAP, SMALL_PROD_LINES_CAP, SMALL_TOTAL_LINES_CAP,
};
use super::fusion::{DOTS_ASTRA_REVIEWER, FusionContext};

pub const EMBER_REVIEWER: &str = r#"muse/muse-ember-1.1 {"reasoningEffort":"max"}"#;
pub const CC_DS_REVIEWER: &str =
    r#"claudeAgent/opencode-go/deepseek-v4.1-flash[1m] {"effort":"max"}"#;
pub const SOL_HIGH: &str = r#"codex/gpt-6.2-sol {"reasoningEffort":"high"}"#;
pub const SOL_MAX: &str = r#"codex/gpt-6.2-sol {"reasoningEffort":"max"}"#;
pub const NEON_HIGH: &str = r#"antigravity/gemini-4-neon {"thought_level":"high"}"#;
pub const NEON_XHIGH: &str = r#"antigravity/gemini-4-neon {"thought_level":"xhigh"}"#;

const RETRY_BEFORE_FALLBACK_RULE: &str = "主模型不可用/报错/限流时，必须先对主模型重复调配重试 2 次；连续 2 次重试仍失败后再切备用模型（仅 6.2 安全风控误拒等确定性拒答除外，直接回切不硬顶）";

const FAIL_FAST_RULE: &str = "若并行的 code-review 先回传 BLOCK，立刻 task_cancel 取消正在跑的 worker 回归，1 秒不等直接进入修码";

const MANDATORY_P1_RULES: [&str; 5] = [
    "高频/大表新增无索引过滤或排序查询（缺单列或复合索引）→ 必升 P1 BLOCK",
    "前端状态机存在无恢复出口的永久卡死态或无限自动重试循环 → 必升 P1 BLOCK",
    "缓存 key 漏带决定返回结果的动态条件（feature flag / tenant / scope）→ 必升 P1 BLOCK",
    "鉴权/分派吞掉未知值静默放行，或新增分支吞掉上游真实错误码/报错信息 → 必升 P1 BLOCK",
    "模块级全局单例跨实例串台/卸载清零竞态，或宽泛通配符/规则误伤正常业务路径 → 必升 P1 BLOCK（严禁自降 P2 放行）",
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GateVerdict {
    pub lane: &'static str,
    pub review_stance: Option<&'static str>,
    pub reviewer: Option<&'static str>,
    pub fallback_reviewer: Option<&'static str>,
    pub reason: String,
    pub re_review_note: Option<String>,
    pub regression_scope: Option<&'static str>,
    pub fail_fast_rule: Option<&'static str>,
    pub consultant_trigger: Option<&'static str>,
    pub mandatory_p1_rules: Option<Vec<&'static str>>,
    pub review_prompt_hints: Option<Vec<String>>,
}

pub fn is_pure_gpt_author(author: &str) -> bool {
    matches!(author, "gpt" | "sol" | "terra" | "codex")
}

fn build_hints(
    info: &CandidateInfo,
    fusion: &FusionContext,
    round: u64,
    is_re_review: bool,
    reviewer: &str,
    lane: &str,
) -> Vec<String> {
    let mut hints = Vec::new();
    let is_gpt_reviewer =
        reviewer == SOL_HIGH || reviewer == SOL_MAX || reviewer == DOTS_ASTRA_REVIEWER;
    let is_strict_redline = lane == "RED_HARD" || lane == "RELEASE";

    hints.push(format!("【重试后回落铁律】{RETRY_BEFORE_FALLBACK_RULE}"));
    if !info.minor_test_edits.is_empty() {
        let preview = join_prefix(&info.minor_test_edits, 4);
        hints.push(format!(
            "本次微调既有测试文件({preview}，共删 {} 行)：审查首步必核查 test diff，严禁削弱或删除原有断言",
            info.existing_test_removed_total
        ));
    }
    if reviewer == EMBER_REVIEWER {
        hints.push(
            r#"Muse Ember 1.1 (max) 审查优先：传 providerInstanceId="muse", model="muse-ember-1.1", options={"reasoningEffort":"max"}；不可用/报错先重试 2 次，仍失败则切 1 顺位备用 CC DeepSeek V4.1 Flash (max)（claudeAgent/opencode-go/deepseek-v4.1-flash[1m] {"effort":"max"}）；若备用再重试 2 次仍失败才走二级兜底（纯 GPT/Sol 走异构 Neon high，其余走 6.2 Sol high）"#
                .to_owned(),
        );
    }
    if reviewer == CC_DS_REVIEWER {
        hints.push(
            r#"Ember 1.1 自写由 CC DeepSeek V4.1 Flash (max) 异构审查：传 providerInstanceId="claudeAgent", model="opencode-go/deepseek-v4.1-flash[1m]", options={"effort":"max"}；不可用/报错先重试 2 次，仍失败再回落 fallbackReviewer（绿道/黄道 R2+ 回落 Neon high，红线/发版 R2+ 回落 6.2 Sol high）"#
                .to_owned(),
        );
    }
    if reviewer == EMBER_REVIEWER || reviewer == CC_DS_REVIEWER {
        hints.push(
            "审查边界（Ember/V4.1 Flash 轻量护栏）：仅审本次 diff 引入或放大的真实可达缺陷（存量老代码债禁判 BLOCK），最小修法保持精简；保持正常深挖力度，不额外施加“沉默/压低召回”限制"
                .to_owned(),
        );
    }
    if (reviewer == EMBER_REVIEWER || reviewer == CC_DS_REVIEWER) && is_re_review {
        hints.push(
            "R2+ 清单复审铁律：必须附带 R1 BLOCK 清单 + 仅增量 diff + 逐项核验复现单测绿灯，禁把全量 diff 裸扔自由发挥"
                .to_owned(),
        );
    }
    if is_gpt_reviewer {
        hints.push(if is_strict_redline {
            "【资金/硬红线细审档】命中资金/改价/钱包/鉴权/DDL/发版硬红线：可自信从严深挖信任边界、资金与状态一致性、幂等性、并发竞态、回滚安全与静默吞错；仍须锚定本次 diff 引入/放大的真实可达风险（存量债禁判 BLOCK），最小修法保持直白精简，禁借安全名义堆砌多余抽象层".to_owned()
        } else {
            "【反过度防御 / Anti-Bloat 硬闸门（专治 GPT-6.2 臃肿缝合怪）】① Diff 硬边界：仅审本次改动直接引入或放大的问题，存量历史代码债一律禁判 BLOCK，禁借 review 顺手扩范围重构；② 严禁防御性膨胀：上游类型、框架层、内部契约或控制流已保证的不变量，禁要求加多余判空、宽泛 try/catch、无意义 fallback/重试壳或“防未来扩展”的 Factory/Adapter 抽象，尊重 fail-fast，最小修法必须精简直接（禁把十行逻辑扩成百行防御壳）；③ 高置信度 + 奖励沉默：置信度 < 0.80 或拿不出「真实外部入口 → 缺陷行」完整调用链与具体可复现输入的推测性边角一律静默丢弃，无实锤直接 0 条 PASS 即为最佳结果，严禁为刷存在感硬凑意见".to_owned()
        });
    }
    if reviewer == SOL_MAX || reviewer == SOL_HIGH {
        hints.push(
            "【派单者提示·勿原样贴给审查员】涉及鉴权/安全/路径解析时，派单措辞使用中立的代码审计/边界核验表述，防触发 6.2 上游安全风控误拒"
                .to_owned(),
        );
    }
    if reviewer == DOTS_ASTRA_REVIEWER {
        let repo_label = fusion.repo.as_deref().unwrap_or("<repo>");
        let base_arg = info
            .base_ref
            .as_deref()
            .map_or_else(String::new, |b| format!(" --base {b}"));
        let unique_out = format!("/tmp/dots_review_{}.md", info.snapshot_hash);
        hints.push(format!(
            "Fusion 优先省本地 Sol：由免费 Ember 哨兵先跑 node ~/.t3/bin/t3-dots-relay.mjs pack-local-diff --repo {repo_label} --lane review --git-dir <cwd>{base_arg} --title \"...\" --out {unique_out} 脱敏打包私有 Issue 后 dispatch；遇 exit 5 掉线立刻自动回落 fallbackReviewer (Sol high)"
        ));
    }
    if lane != "GREEN_DOCS" && round == 1 {
        hints.push(
            "跨文件改 ORM/SQL 或高基数表查询时，先用免费 Ember 30s 切出关联 Schema/索引定义与上下游调用链喂给审查员"
                .to_owned(),
        );
    }
    hints
}

fn join_prefix(items: &[String], limit: usize) -> String {
    items
        .iter()
        .take(limit)
        .map(String::as_str)
        .collect::<Vec<_>>()
        .join(", ")
}

fn minimal_verdict(
    lane: &'static str,
    reviewer: Option<&'static str>,
    reason: &str,
    regression_scope: Option<&'static str>,
) -> GateVerdict {
    GateVerdict {
        lane,
        review_stance: None,
        reviewer,
        fallback_reviewer: None,
        reason: reason.to_owned(),
        re_review_note: None,
        regression_scope,
        fail_fast_rule: None,
        consultant_trigger: None,
        mandatory_p1_rules: None,
        review_prompt_hints: None,
    }
}

pub fn verify_hash_only_verdict() -> GateVerdict {
    minimal_verdict(
        "VERIFY_HASH",
        None,
        "仅核验快照哈希（未传 --author，不输出审查派单）",
        None,
    )
}

struct ReviewCtx<'a> {
    info: &'a CandidateInfo,
    fusion: &'a FusionContext,
    round: u64,
    is_re_review: bool,
    re_review_note: Option<String>,
    consultant_trigger: Option<&'static str>,
}

struct VerdictSpec {
    lane: &'static str,
    hint_lane: &'static str,
    stance: &'static str,
    reviewer: &'static str,
    fallback: Option<&'static str>,
    reason: String,
    scope: &'static str,
}

impl ReviewCtx<'_> {
    fn into_verdict(self, spec: VerdictSpec) -> GateVerdict {
        GateVerdict {
            lane: spec.lane,
            review_stance: Some(spec.stance),
            reviewer: Some(spec.reviewer),
            fallback_reviewer: spec.fallback,
            reason: spec.reason,
            re_review_note: self.re_review_note,
            regression_scope: Some(spec.scope),
            fail_fast_rule: Some(FAIL_FAST_RULE),
            consultant_trigger: self.consultant_trigger,
            mandatory_p1_rules: Some(MANDATORY_P1_RULES.to_vec()),
            review_prompt_hints: Some(build_hints(
                self.info,
                self.fusion,
                self.round,
                self.is_re_review,
                spec.reviewer,
                spec.hint_lane,
            )),
        }
    }
}

pub fn classify(
    info: &CandidateInfo,
    author: &str,
    round: u64,
    is_final: bool,
    is_release: bool,
    fusion: &FusionContext,
) -> Result<GateVerdict, String> {
    let is_pure_gpt = is_pure_gpt_author(author);
    let is_frontend = author == "frontend";
    let is_gpt = is_pure_gpt;
    let can_use_dots_review = fusion.active && fusion.can_dots_review && !is_gpt;
    let can_use_dots_advisor = fusion.active && fusion.can_dots_advisor && !is_gpt;

    if info.files.is_empty() {
        if is_release {
            return Err(
                "RELEASE_NO_DIFF: --release requires uncommitted changes or --base <ref> with non-empty diff"
                    .to_owned(),
            );
        }
        return Ok(minimal_verdict(
            "CLEAN",
            None,
            "工作区与暂存区均无变更",
            None,
        ));
    }

    let is_ds = matches!(author, "ds" | "deepseek");
    let is_ember = matches!(author, "ember" | "muse" | "tinsel" | "opencode");
    let is_re_review = round >= 2;
    let is_small_diff = info.prod_file_count <= SMALL_PROD_FILES_CAP
        && info.prod_lines <= SMALL_PROD_LINES_CAP
        && info.total_lines <= SMALL_TOTAL_LINES_CAP;

    let ctx = ReviewCtx {
        info,
        fusion,
        round,
        is_re_review,
        re_review_note: is_re_review.then(|| {
            if round >= 3 {
                format!("第 {round} 轮复审已达上限（最多 R1+2 轮复审）：仅核实既有阻塞项，严禁新造极端合成反例；仅剩非生产可达边角时由主会话拍板放行")
            } else {
                format!("R{round} 复审：仅核对上轮阻塞清单 + 仅增量 diff + 已补复现单测绿灯与真实生产可达新回归，严禁新造极端合成反例挤牙膏")
            }
        }),
        consultant_trigger: is_re_review.then_some(if can_use_dots_advisor {
            "若本轮仍 BLOCK，【Fusion优先·零耗本地】第 1 顺位立即派云端 Dots GPT-6.2 Astra max（由免费 Ember 哨兵跑 t3-dots-relay.mjs pack-local-diff 将脱敏切片+阻塞清单写入私有 Issue 派 advisor，支持本地未 push worktree；若 exit 5 掉线或未破局，再依次降级 ② AGY Opus 5.5 high → ③ AGY Carbon high → ④ Codex Astra max）出 ≤30 行《一刀破局单》，再开全新净窗 Neon high 先补反例后一刀修死"
        } else if is_gpt {
            "若本轮仍 BLOCK，【异构禁令·严禁GPT破GPT】立即触发异构只读外援顾问（① AGY Opus 5.5 high → ② AGY Carbon high）出 ≤30 行《一刀破局单》，再开全新净窗 Neon high 先补反例后一刀修死"
        } else {
            "若本轮仍 BLOCK，立即触发 R5.4 三级只读外援顾问（① AGY Opus 5.5 high → ② AGY Carbon high → ③ Codex Astra max）出 ≤30 行《一刀破局单》，再开全新净窗 Neon high 先补反例后一刀修死"
        }),
    };

    // 1. Explicit --release gate
    if is_release {
        let (reviewer, fallback, reason) = if is_gpt {
            (
                if is_re_review { NEON_HIGH } else { NEON_XHIGH },
                None,
                format!(
                    "合并上线/发版终审(--release)，审GPT用异构 Neon({})",
                    if is_re_review { "high" } else { "xhigh" }
                ),
            )
        } else if round == 1 {
            (
                SOL_MAX,
                None,
                "合并上线/重大发版终审(--release) → R1 动用 Sol max 全量把死".to_owned(),
            )
        } else if is_frontend {
            (
                SOL_HIGH,
                None,
                format!(
                    "合并上线/重大发版终审(--release) 且 frontend(Neon/Ember) 禁自审 → R{round} 复审交异构 Sol high"
                ),
            )
        } else if is_ember {
            (
                CC_DS_REVIEWER,
                Some(SOL_HIGH),
                format!(
                    "合并上线/重大发版终审(--release) 且 Ember 禁自审 → R{round} 复审交异构 CC DeepSeek V4.1 Flash (max)（失败回落 Sol high）"
                ),
            )
        } else {
            let r = if round == 2 {
                "合并上线/重大发版终审(--release) → R2 复审优先交 Muse Ember 1.1 max（不可用先重试 2 次再切备用 CC DeepSeek V4.1 Flash max，二级兜底 Sol high）".to_owned()
            } else {
                format!(
                    "发版终审(--release) R{round} 清单闭环 → 交 Muse Ember 1.1 max 按清单秒核（不可用先重试 2 次再切备用 CC DeepSeek V4.1 Flash max，二级兜底 Sol high）"
                )
            };
            (EMBER_REVIEWER, Some(CC_DS_REVIEWER), r)
        };
        return Ok(ctx.into_verdict(VerdictSpec {
            lane: "RELEASE",
            hint_lane: "RELEASE",
            stance: "STRICT_REDLINE",
            reviewer,
            fallback,
            reason,
            scope: "FULL_GREEN_CERT",
        }));
    }

    // 2. RED lane
    if !info.red_hits.is_empty() {
        let is_hard_red = !info.red_hard_hits.is_empty();
        let (reviewer, fallback, reason) = if is_gpt {
            (
                if is_hard_red && !is_re_review {
                    NEON_XHIGH
                } else {
                    NEON_HIGH
                },
                None,
                format!(
                    "命中{}红线({})，审GPT用Neon({})",
                    if is_hard_red { "硬" } else { "写操作" },
                    join_prefix(&info.red_hits, 5),
                    if is_hard_red && !is_re_review {
                        "xhigh"
                    } else {
                        "high"
                    }
                ),
            )
        } else if round == 1 {
            if is_hard_red {
                (
                    SOL_MAX,
                    None,
                    format!(
                        "命中资金/鉴权/DDL硬红线({}) → R1 首审 Sol max 深水挖穿+两段式QA",
                        join_prefix(&info.red_hard_hits, 5)
                    ),
                )
            } else if can_use_dots_review {
                (
                    DOTS_ASTRA_REVIEWER,
                    Some(SOL_HIGH),
                    format!(
                        "命中业务写操作红线({}) → 【Fusion优先】R1 派云端 Dots GPT-6.2 Astra max（独立池省本地 Sol，掉线自动回落 Sol high）",
                        join_prefix(&info.red_ops_hits, 5)
                    ),
                )
            } else {
                (
                    SOL_HIGH,
                    None,
                    format!(
                        "命中业务写操作红线({}) → R1 首审 Sol high 把关（大改/写操作不手软；合并上线加 --release 升 Sol max）",
                        join_prefix(&info.red_ops_hits, 5)
                    ),
                )
            }
        } else if is_hard_red && round == 2 {
            if can_use_dots_review {
                let fb = if is_frontend {
                    SOL_HIGH
                } else if is_ember {
                    CC_DS_REVIEWER
                } else {
                    EMBER_REVIEWER
                };
                let fb_label = if is_frontend {
                    "Sol high（禁自审）"
                } else if is_ember {
                    "CC DeepSeek V4.1 Flash max（禁 Ember 自审）"
                } else {
                    "Muse Ember 1.1 max / Sol high"
                };
                (
                    DOTS_ASTRA_REVIEWER,
                    Some(fb),
                    format!(
                        "命中资金/鉴权/DDL硬红线({}) → 【Fusion优先】R2 复审派云端 Dots GPT-6.2 Astra max（掉线回落 {fb_label}）",
                        join_prefix(&info.red_hard_hits, 5)
                    ),
                )
            } else if is_frontend {
                (
                    SOL_HIGH,
                    None,
                    format!(
                        "命中资金/鉴权/DDL硬红线({}) 且 frontend(Neon/Ember) 禁自审 → R2 复审交异构 Sol high",
                        join_prefix(&info.red_hard_hits, 5)
                    ),
                )
            } else if is_ember {
                (
                    CC_DS_REVIEWER,
                    Some(SOL_HIGH),
                    format!(
                        "命中资金/鉴权/DDL硬红线({}) 且 Ember 禁自审 → R2 复审交异构 CC DeepSeek V4.1 Flash (max)（R1 已过 Sol max，失败回落 Sol high）",
                        join_prefix(&info.red_hard_hits, 5)
                    ),
                )
            } else {
                (
                    EMBER_REVIEWER,
                    Some(CC_DS_REVIEWER),
                    format!(
                        "命中资金/鉴权/DDL硬红线({}) → R2 复审优先交 Muse Ember 1.1 max（R1 已过 Sol max；不可用先重试 2 次再切备用 CC DeepSeek V4.1 Flash max，二级兜底 Sol high）",
                        join_prefix(&info.red_hard_hits, 5)
                    ),
                )
            }
        } else if is_frontend {
            (
                SOL_HIGH,
                None,
                format!("命中红线且 frontend(Neon/Ember) 禁自审，R{round} 交异构 Sol high 复核"),
            )
        } else if is_ember {
            (
                CC_DS_REVIEWER,
                Some(SOL_HIGH),
                format!(
                    "命中红线且 Ember 禁自审，R{round} 交异构 CC DeepSeek V4.1 Flash (max) 按清单复核（不可用先重试 2 次再回落 Sol high）"
                ),
            )
        } else {
            let r = if is_hard_red {
                format!(
                    "硬红线 R{round} 终轮清单闭环（前两轮已过 Sol max + R2）→ 交 Muse Ember 1.1 max 按清单秒核（不可用先重试 2 次再切备用 CC DeepSeek V4.1 Flash max，二级兜底 Sol high）"
                )
            } else {
                format!(
                    "写操作红线 R{round} 阻塞清单复审（R1 已过 Sol high 深审）→ 交 Muse Ember 1.1 max 按清单秒核（不可用先重试 2 次再切备用 CC DeepSeek V4.1 Flash max，二级兜底 Sol high）"
                )
            };
            (EMBER_REVIEWER, Some(CC_DS_REVIEWER), r)
        };

        return Ok(ctx.into_verdict(VerdictSpec {
            lane: "RED",
            hint_lane: if is_hard_red { "RED_HARD" } else { "RED_OPS" },
            stance: if is_hard_red {
                "STRICT_REDLINE"
            } else {
                "ANTI_BLOAT_MINIMAL"
            },
            reviewer,
            fallback,
            reason,
            scope: if is_final {
                "FULL_GREEN_CERT"
            } else {
                "TARGETED_ONLY_UNTIL_REVIEW_PASS"
            },
        }));
    }

    if info.all_docs {
        return Ok(minimal_verdict(
            "GREEN_DOCS",
            Some("EXEMPT_AFTER_LOCAL_GATE"),
            "纯文档改动，过本地校验门禁即可免审",
            Some("LOCAL_GATE_ONLY"),
        ));
    }

    // 3. GREEN lane
    let hit_ds_pure_new_tests =
        is_ds && info.all_pure_new_tests && info.files.len() <= 12 && info.total_lines <= 800;
    let hit_ds_small_green = is_ds && info.yellow_reasons.is_empty() && is_small_diff;
    let hit_ember_pure_new_tests =
        is_ember && info.all_pure_new_tests && info.files.len() <= 12 && info.total_lines <= 800;
    let hit_ember_green = is_ember
        && info.yellow_reasons.is_empty()
        && (is_small_diff
            || (info.all_worker_safe && info.files.len() <= 12 && info.total_lines <= 800));
    let hit_gpt_small_green = is_pure_gpt && info.yellow_reasons.is_empty() && is_small_diff;
    let hit_frontend_small_green = is_frontend && info.yellow_reasons.is_empty() && is_small_diff;
    let hit_std_green = !is_ds
        && !is_gpt
        && !is_ember
        && !is_frontend
        && info.yellow_reasons.is_empty()
        && is_small_diff;

    if hit_ds_pure_new_tests
        || hit_ds_small_green
        || hit_ember_pure_new_tests
        || hit_ember_green
        || hit_gpt_small_green
        || hit_frontend_small_green
        || hit_std_green
    {
        let scope = if is_final {
            "FULL_GREEN_CERT"
        } else {
            "TARGETED_OR_LOCAL_GATE"
        };
        let (reviewer, fallback, reason) = if round >= 3 {
            if is_pure_gpt {
                (
                    NEON_HIGH,
                    None,
                    format!(
                        "绿道第 {round} 轮仍未清零（GPT/Sol 自写禁自审），自动升级异构 Neon high 兜底收口"
                    ),
                )
            } else {
                (
                    SOL_HIGH,
                    None,
                    format!("绿道第 {round} 轮仍未清零，自动升级 Sol high 兜底收口"),
                )
            }
        } else if hit_ds_pure_new_tests {
            (
                NEON_HIGH,
                None,
                format!(
                    "DS 纯追加新单测（{}f/{}L，0 碰业务代码与既有断言）→ 异构 Neon high 秒核（禁 DS 自审、零 Codex 厚池）",
                    info.files.len(),
                    info.total_lines
                ),
            )
        } else if hit_ds_small_green {
            (
                NEON_HIGH,
                None,
                format!(
                    "DS 自写非红线小修（业务 {}f/{}L，总 {}L）→ 异构 Neon high 审（禁 DS 自审、Ultra 厚池零 Codex）",
                    info.prod_file_count, info.prod_lines, info.total_lines
                ),
            )
        } else if hit_ember_pure_new_tests {
            (
                CC_DS_REVIEWER,
                Some(NEON_HIGH),
                format!(
                    "Ember 纯追加新单测（{}f/{}L，0 碰业务代码与既有断言）→ 异构 CC DeepSeek V4.1 Flash (max) 盲审（失败回落 Neon high，零耗 AGY/Codex）",
                    info.files.len(),
                    info.total_lines
                ),
            )
        } else if hit_ember_green {
            (
                CC_DS_REVIEWER,
                Some(NEON_HIGH),
                format!(
                    "Ember 自写非红线改动/脚本（业务 {}f/{}L，总 {}L）→ 异构 CC DeepSeek V4.1 Flash (max) 盲审（严禁 Ember 自审，失败回落 Neon high）",
                    info.prod_file_count, info.prod_lines, info.total_lines
                ),
            )
        } else if hit_gpt_small_green {
            let r = if is_re_review {
                format!(
                    "GPT/Sol 常规绿道 R{round} 阻塞清单复审（业务 {}f/{}L，总 {}L）→ Muse Ember 1.1 max 异构盲审（不可用先重试 2 次再切备用 CC DeepSeek V4.1 Flash max，二级兜底异构 Neon high）",
                    info.prod_file_count, info.prod_lines, info.total_lines
                )
            } else {
                format!(
                    "GPT/Sol 常规绿道 R1（业务 {}f/{}L ≤{SMALL_PROD_FILES_CAP}f/{SMALL_PROD_LINES_CAP}L，总 {}L ≤{SMALL_TOTAL_LINES_CAP}L）→ Muse Ember 1.1 max 异构盲审（不可用先重试 2 次再切备用 CC DeepSeek V4.1 Flash max，二级兜底异构 Neon high）",
                    info.prod_file_count, info.prod_lines, info.total_lines
                )
            };
            (EMBER_REVIEWER, Some(CC_DS_REVIEWER), r)
        } else if hit_frontend_small_green {
            let r = if is_re_review {
                format!(
                    "frontend(Neon/Ember) 常规绿道 R{round} 阻塞清单复审（业务 {}f/{}L，总 {}L）→ 异构 Sol high 盲审（防 Neon/Ember 自审）",
                    info.prod_file_count, info.prod_lines, info.total_lines
                )
            } else {
                format!(
                    "frontend(Neon/Ember) 常规绿道 R1（业务 {}f/{}L ≤{SMALL_PROD_FILES_CAP}f/{SMALL_PROD_LINES_CAP}L，总 {}L ≤{SMALL_TOTAL_LINES_CAP}L）→ 异构 Sol high 盲审（防 Neon/Ember 自审）",
                    info.prod_file_count, info.prod_lines, info.total_lines
                )
            };
            (SOL_HIGH, None, r)
        } else {
            let r = if is_re_review {
                format!(
                    "绿道 R{round} 阻塞清单复审 → Muse Ember 1.1 max 按清单秒核（不可用先重试 2 次再切备用 CC DeepSeek V4.1 Flash max，二级兜底 Sol high）"
                )
            } else {
                format!(
                    "常规非红线中小改动 R1（业务 {}f/{}L ≤{SMALL_PROD_FILES_CAP}f/{SMALL_PROD_LINES_CAP}L，总 {}L ≤{SMALL_TOTAL_LINES_CAP}L）→ Muse Ember 1.1 max（不可用先重试 2 次再切备用 CC DeepSeek V4.1 Flash max，二级兜底 Sol high）",
                    info.prod_file_count, info.prod_lines, info.total_lines
                )
            };
            (EMBER_REVIEWER, Some(CC_DS_REVIEWER), r)
        };

        return Ok(ctx.into_verdict(VerdictSpec {
            lane: "GREEN",
            hint_lane: "GREEN",
            stance: "ANTI_BLOAT_MINIMAL",
            reviewer,
            fallback,
            reason,
            scope,
        }));
    }

    // 4. YELLOW lane
    let has_sensitive_path = info
        .yellow_reasons
        .iter()
        .any(|r| r.starts_with("sensitive_path:"));
    let mut reasons = info.yellow_reasons.clone();
    if is_ds {
        reasons.push("ds_no_self_review".to_owned());
    }
    if is_ember {
        reasons.push("ember_no_self_review".to_owned());
    }
    if is_gpt {
        reasons.push("gpt_heterogeneous_review".to_owned());
    }
    if is_ember && info.all_worker_safe {
        if info.files.len() > 12 || info.total_lines > 800 {
            reasons.push(format!(
                "size:{}f/{}L(worker_limit:12f/800L)",
                info.files.len(),
                info.total_lines
            ));
        }
    } else if !is_small_diff {
        reasons.push(format!(
            "size:prod={}f/{}L,total={}L(limit:{SMALL_PROD_FILES_CAP}f/{SMALL_PROD_LINES_CAP}L,tot:{SMALL_TOTAL_LINES_CAP}L)",
            info.prod_file_count, info.prod_lines, info.total_lines
        ));
    }

    let (reviewer, fallback, reason) = if is_gpt {
        (NEON_HIGH, None, join_prefix(&reasons, 5))
    } else if !is_re_review || has_sensitive_path {
        if !is_re_review && can_use_dots_review {
            (
                DOTS_ASTRA_REVIEWER,
                Some(SOL_HIGH),
                format!(
                    "【Fusion优先·省本地Sol】{} → R1 派云端 Dots GPT-6.2 Astra max（独立池零耗本地 Sol，掉线自动回落 Sol high）",
                    join_prefix(&reasons, 5)
                ),
            )
        } else {
            (
                SOL_HIGH,
                None,
                format!(
                    "{} → R1 由 Sol high 深度首审（大改动防手软，R2+ 复审切回 Muse Ember 1.1 max）",
                    join_prefix(&reasons, 5)
                ),
            )
        }
    } else if is_frontend {
        (
            SOL_HIGH,
            None,
            format!(
                "黄道 R{round} 增量复审（frontend 为 Neon/Ember 混写禁自审）→ 异构 Sol high 复核（原触发: {}）",
                join_prefix(&reasons, 3)
            ),
        )
    } else if is_ember {
        (
            CC_DS_REVIEWER,
            Some(NEON_HIGH),
            format!(
                "黄道 R{round} 增量复审（Ember 自写禁自审）→ 异构 CC DeepSeek V4.1 Flash (max) 复核（失败回落 Neon high；原触发: {}）",
                join_prefix(&reasons, 3)
            ),
        )
    } else if is_ds {
        (
            NEON_HIGH,
            None,
            format!(
                "黄道 R{round} 增量复审（DS 自写禁自审）→ 异构 Neon high 复核（原触发: {}）",
                join_prefix(&reasons, 3)
            ),
        )
    } else {
        (
            EMBER_REVIEWER,
            Some(CC_DS_REVIEWER),
            format!(
                "黄道 R{round} 增量复审（R1 已过 Sol high，本次按阻塞清单+增量 diff 交 Muse Ember 1.1 max 秒验；不可用先重试 2 次再切备用 CC DeepSeek V4.1 Flash max，二级兜底 Sol high；原触发: {}）",
                join_prefix(&reasons, 3)
            ),
        )
    };

    Ok(ctx.into_verdict(VerdictSpec {
        lane: "YELLOW",
        hint_lane: "YELLOW",
        stance: "ANTI_BLOAT_MINIMAL",
        reviewer,
        fallback,
        reason,
        scope: if is_final {
            "FULL_GREEN_CERT"
        } else {
            "TARGETED_ONLY_UNTIL_REVIEW_PASS"
        },
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn sample_info() -> CandidateInfo {
        CandidateInfo {
            root: PathBuf::from("/tmp/repo"),
            head_sha: "0123456789abcdef0123456789abcdef01234567".to_owned(),
            base_ref: None,
            base_sha: None,
            snapshot_hash: "0123456789abcdef".to_owned(),
            files: vec!["src/app.js".to_owned()],
            total_lines: 10,
            prod_file_count: 1,
            prod_lines: 10,
            minor_test_edits: Vec::new(),
            existing_test_removed_total: 0,
            red_hits: Vec::new(),
            red_hard_hits: Vec::new(),
            red_ops_hits: Vec::new(),
            yellow_reasons: Vec::new(),
            all_docs: false,
            all_worker_safe: false,
            all_pure_new_tests: false,
            unified_patch: String::new(),
            origin_urls_raw: String::new(),
        }
    }

    #[test]
    fn classifies_green_authors_correctly() {
        let info = sample_info();
        let no_fusion = FusionContext::default();

        let v_neon = classify(&info, "neon", 1, false, false, &no_fusion);
        assert!(v_neon.is_ok());
        if let Ok(v) = v_neon {
            assert_eq!(v.lane, "GREEN");
            assert_eq!(v.reviewer, Some(EMBER_REVIEWER));
            assert_eq!(v.fallback_reviewer, Some(CC_DS_REVIEWER));
        }

        let v_ember = classify(&info, "ember", 1, false, false, &no_fusion);
        assert!(v_ember.is_ok());
        if let Ok(v) = v_ember {
            assert_eq!(v.lane, "GREEN");
            assert_eq!(v.reviewer, Some(CC_DS_REVIEWER));
            assert_eq!(v.fallback_reviewer, Some(NEON_HIGH));
        }

        let v_frontend = classify(&info, "frontend", 1, false, false, &no_fusion);
        assert!(v_frontend.is_ok());
        if let Ok(v) = v_frontend {
            assert_eq!(v.lane, "GREEN");
            assert_eq!(v.reviewer, Some(SOL_HIGH));
            assert_eq!(v.fallback_reviewer, None);
        }
    }

    #[test]
    fn release_without_diff_returns_error() {
        let mut info = sample_info();
        info.files.clear();
        let res = classify(&info, "neon", 1, false, true, &FusionContext::default());
        assert_eq!(
            res.err().map(|e| e.starts_with("RELEASE_NO_DIFF:")),
            Some(true)
        );
    }
}
