//! Core schema descriptors (IR, unions, envelope, telemetry, git, quota, board, artifact)
//! consumed by [`crate::ts_export`].

#[derive(Debug, Clone, Copy)]
pub(crate) enum Ty {
    Str,
    Bool,
    Int,
    Num,
    Ref(&'static str),
    Nullable(&'static Ty),
    Array(&'static Ty),
    Record(&'static Ty),
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct FieldSpec {
    pub name: &'static str,
    pub ty: Ty,
    pub optional: bool,
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct UnionSpec {
    pub name: &'static str,
    pub variants: &'static [&'static str],
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct InterfaceSpec {
    pub name: &'static str,
    pub fields: &'static [FieldSpec],
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct RpcActionSpec {
    pub action: &'static str,
    pub request: &'static str,
    pub response: &'static str,
}

pub(crate) const fn req(name: &'static str, ty: Ty) -> FieldSpec {
    FieldSpec {
        name,
        ty,
        optional: false,
    }
}

pub(crate) const fn opt(name: &'static str, ty: Ty) -> FieldSpec {
    FieldSpec {
        name,
        ty,
        optional: true,
    }
}

pub(crate) const T_STR: Ty = Ty::Str;
pub(crate) const T_BOOL: Ty = Ty::Bool;
pub(crate) const T_INT: Ty = Ty::Int;
pub(crate) const T_NUM: Ty = Ty::Num;
pub(crate) const T_STR_NULL: Ty = Ty::Nullable(&T_STR);
pub(crate) const T_INT_NULL: Ty = Ty::Nullable(&T_INT);
pub(crate) const T_NUM_NULL: Ty = Ty::Nullable(&T_NUM);
pub(crate) const T_BOOL_NULL: Ty = Ty::Nullable(&T_BOOL);
pub(crate) const T_STR_ARR: Ty = Ty::Array(&T_STR);
pub(crate) const T_INT_ARR: Ty = Ty::Array(&T_INT);
pub(crate) const T_NUM_MAP: Ty = Ty::Record(&T_NUM);

const T_REF_DIFF_STATS: Ty = Ty::Ref("HudGitDiffStats");
const T_REF_DIFF_STATS_NULL: Ty = Ty::Nullable(&T_REF_DIFF_STATS);
const T_REF_BRANCH_DIFF: Ty = Ty::Ref("HudGitBranchDiffSummary");
const T_REF_BRANCH_DIFF_NULL: Ty = Ty::Nullable(&T_REF_BRANCH_DIFF);
const T_REF_SUBAGENT_ARR: Ty = Ty::Array(&Ty::Ref("HudThreadSubagentSummary"));
const T_REF_RATE_RULE_ARR: Ty = Ty::Array(&Ty::Ref("HudFallbackModelRateRule"));
const T_REF_GIT_REF_ARR: Ty = Ty::Array(&Ty::Ref("HudGitRef"));
const T_REF_GIT_CONN_ARR: Ty = Ty::Array(&Ty::Ref("HudGitParentConnection"));
const T_REF_GIT_COMMIT_ARR: Ty = Ty::Array(&Ty::Ref("HudGitCommitNode"));
const T_REF_GIT_FILE_ARR: Ty = Ty::Array(&Ty::Ref("HudGitDiffFile"));
const T_REF_GIT_LOC_ARR: Ty = Ty::Array(&Ty::Ref("HudGitInsightLocation"));
const T_REF_GIT_INSIGHT_ARR: Ty = Ty::Array(&Ty::Ref("HudGitDiffInsight"));
const T_REF_QUOTA_WIN_ARR: Ty = Ty::Array(&Ty::Ref("HudQuotaWindow"));
const T_REF_QUOTA_PROV_ARR: Ty = Ty::Array(&Ty::Ref("HudSingleProviderQuota"));
const T_REF_PLAN_STEP_ARR: Ty = Ty::Array(&Ty::Ref("HudPlanStep"));
const T_REF_BOARD_SUB_ARR: Ty = Ty::Array(&Ty::Ref("HudBoardSubagentSummary"));
const T_REF_ARTIFACT_ENT_ARR: Ty = Ty::Array(&Ty::Ref("HudArtifactEntityEntry"));
const T_REF_ARTIFACT_ARR: Ty = Ty::Array(&Ty::Ref("HudBoardArtifact"));
const T_REF_ARTIFACT_APP_ARR: Ty = Ty::Array(&Ty::Ref("HudArtifactApp"));

pub(crate) const UNIONS: &[UnionSpec] = &[
    UnionSpec {
        name: "HudGitParentConnectionKind",
        variants: &["primary", "merge-into", "branch-parent"],
    },
    UnionSpec {
        name: "HudGitRefKind",
        variants: &["head", "tag", "remote", "branch"],
    },
    UnionSpec {
        name: "HudGitFileCategory",
        variants: &["code", "test"],
    },
    UnionSpec {
        name: "HudPlanStepStatus",
        variants: &["completed", "in_progress", "pending", "cancelled"],
    },
];

pub(crate) const INTERFACES_CORE: &[InterfaceSpec] = &[
    InterfaceSpec {
        name: "RpcErrorEnvelope",
        fields: &[req("ok", T_BOOL), opt("code", T_STR), req("error", T_STR)],
    },
    InterfaceSpec {
        name: "HudEmptyRequest",
        fields: &[],
    },
    InterfaceSpec {
        name: "HudDaemonStatusResponse",
        fields: &[
            req("ok", T_BOOL),
            req("running", T_BOOL),
            req("pid", T_INT),
            req("uptimeMs", T_INT),
            req("version", T_STR),
            req("socketPath", T_STR),
            req("httpUrl", T_STR),
        ],
    },
    InterfaceSpec {
        name: "HudThreadStatsRequest",
        fields: &[opt("environmentId", T_STR), opt("threadId", T_STR)],
    },
    InterfaceSpec {
        name: "HudContextUsage",
        fields: &[
            req("used", T_INT_NULL),
            req("max", T_INT_NULL),
            req("maxSource", T_STR_NULL),
        ],
    },
    InterfaceSpec {
        name: "HudTaskRuntime",
        fields: &[
            req("isRunning", T_BOOL),
            req("mainRunning", T_BOOL),
            req("activeSubagentCount", T_INT),
            req("startedAtMs", T_INT_NULL),
            req("completedAtMs", T_INT_NULL),
            req("elapsedMs", T_INT_NULL),
        ],
    },
    InterfaceSpec {
        name: "HudThreadSubagentSummary",
        fields: &[
            req("subagentId", T_STR_NULL),
            req("runId", T_STR_NULL),
            req("childThreadId", T_STR_NULL),
            req("driver", T_STR_NULL),
            req("status", T_STR_NULL),
            req("startedAt", T_STR_NULL),
            req("completedAt", T_STR_NULL),
        ],
    },
    InterfaceSpec {
        name: "HudTokenUsage",
        fields: &[
            req("input", T_INT),
            req("uncached", T_INT),
            req("output", T_INT),
            req("reasoning", T_INT),
            req("cacheRead", T_INT),
            req("cacheWrite", T_INT),
            req("mainTotal", T_INT),
            req("subagentTokens", T_INT),
            req("total", T_INT),
            req("contextUsed", T_INT_NULL),
            req("contextCleared", T_BOOL),
            req("contextUpdatedMs", T_INT_NULL),
            req("contextMax", T_INT_NULL),
            req("contextMaxSource", T_STR_NULL),
        ],
    },
    InterfaceSpec {
        name: "HudCostBreakdown",
        fields: &[
            req("sessionUsd", T_NUM),
            req("mainUsd", T_NUM),
            req("subagentUsd", T_NUM),
            req("subagentCount", T_INT),
            req("withSubagentsUsd", T_NUM),
            req("estimated", T_BOOL),
        ],
    },
    InterfaceSpec {
        name: "HudCacheMetrics",
        fields: &[
            req("cachedTokens", T_INT),
            req("mainCachedTokens", T_INT),
            req("withSubagentsCachedTokens", T_INT),
            req("cacheWriteTokens", T_INT),
            req("displayRate", T_NUM_NULL),
            req("turnRate", T_NUM_NULL),
            req("lastTurnRate", T_NUM_NULL),
            req("prevTurnRate", T_NUM_NULL),
            req("lastCallRate", T_NUM_NULL),
            req("sessionRate", T_NUM_NULL),
            req("mainSessionRate", T_NUM_NULL),
            req("withSubagentsSessionRate", T_NUM_NULL),
            req("savedUsd", T_NUM),
        ],
    },
    InterfaceSpec {
        name: "HudSpeedMetrics",
        fields: &[
            req("tokPerSec", T_NUM_NULL),
            req("byModel", T_NUM_MAP),
            req("lastDecodeTps", T_NUM_NULL),
            req("prevDecodeTps", T_NUM_NULL),
            req("currentTurnEstimateTps", T_NUM_NULL),
            req("e2eTokPerSec", T_NUM_NULL),
            req("durationSec", T_NUM_NULL),
        ],
    },
    InterfaceSpec {
        name: "RawThreadTelemetrySnapshot",
        fields: &[
            req("ok", T_BOOL),
            req("threadId", T_STR_NULL),
            req("projectId", T_STR_NULL),
            req("projectTitle", T_STR_NULL),
            req("repoPath", T_STR_NULL),
            req("branch", T_STR_NULL),
            req("title", T_STR_NULL),
            req("source", T_STR),
            req("provider", T_STR_NULL),
            req("model", T_STR_NULL),
            req("isRunning", T_BOOL),
            opt("activeTurnIds", T_STR_ARR),
            opt("activeTurnId", T_STR_NULL),
            opt("runningWithoutActiveTurn", T_BOOL),
            opt("prevTurnRate", T_NUM_NULL),
            opt("prevDecodeTps", T_NUM_NULL),
            opt("currentTurnEstimateTps", T_NUM_NULL),
            req("taskRuntime", Ty::Ref("HudTaskRuntime")),
            req("turnCount", T_INT),
            req("stepCount", T_INT),
            req("uncached", T_INT),
            req("cached", T_INT),
            req("cacheWrite", T_INT),
            req("input", T_INT),
            req("output", T_INT),
            req("reasoning", T_INT),
            req("usd", T_NUM),
            req("savedUsd", T_NUM),
            req("sessionCacheRate", T_NUM_NULL),
            req("turnCacheRate", T_NUM_NULL),
            req("lastCallCacheRate", T_NUM_NULL),
            req("tokPerSec", T_NUM_NULL),
            req("lastDecodeTps", T_NUM_NULL),
            req("e2eTokPerSec", T_NUM_NULL),
            req("byModelSpeed", T_NUM_MAP),
            req("contextUsed", T_INT_NULL),
            req("contextCleared", T_BOOL),
            req("contextUpdatedMs", T_INT_NULL),
            req("contextMax", T_INT_NULL),
            req("contextMaxSource", T_STR_NULL),
            req("subagentCount", T_INT),
            req("subagentUsd", T_NUM),
            req("subagentSavedUsd", T_NUM),
            req("subagentInput", T_INT),
            req("subagentCached", T_INT),
            req("subagentOutput", T_INT),
            req("subagentReasoning", T_INT),
            req("combinedUsd", T_NUM),
            req("combinedSavedUsd", T_NUM),
            req("combinedTokens", T_INT),
            req("subagents", T_REF_SUBAGENT_ARR),
        ],
    },
    InterfaceSpec {
        name: "HudThreadStatsResponse",
        fields: &[
            req("isRemote", T_BOOL),
            req("descendantChildThreadIds", T_STR_ARR),
            req("ok", T_BOOL),
            req("threadId", T_STR_NULL),
            req("projectId", T_STR_NULL),
            req("projectTitle", T_STR),
            req("repoPath", T_STR_NULL),
            req("branch", T_STR_NULL),
            req("title", T_STR),
            req("source", T_STR),
            req("telemetrySource", T_STR),
            req("provider", T_STR_NULL),
            req("model", T_STR_NULL),
            opt("environmentId", T_STR_NULL),
            req("isRunning", T_BOOL),
            opt("activeTurnIds", T_STR_ARR),
            opt("activeTurnId", T_STR_NULL),
            opt("runningWithoutActiveTurn", T_BOOL),
            req("turnCount", T_INT),
            req("stepCount", T_INT),
            req("taskRuntime", Ty::Ref("HudTaskRuntime")),
            req("context", Ty::Ref("HudContextUsage")),
            req("tokens", Ty::Ref("HudTokenUsage")),
            req("cache", Ty::Ref("HudCacheMetrics")),
            req("speed", Ty::Ref("HudSpeedMetrics")),
            req("cost", Ty::Ref("HudCostBreakdown")),
            req("subagents", T_REF_SUBAGENT_ARR),
            opt("nonThreadRoute", T_STR),
            opt("error", T_STR),
        ],
    },
    InterfaceSpec {
        name: "HudFallbackModelRateRule",
        fields: &[
            req("id", T_STR),
            req("patterns", T_STR_ARR),
            req("exact", T_STR_ARR),
            req("providers", T_STR_ARR),
            req("matchProviderInModes", T_STR_ARR),
            req("input", T_NUM),
            req("output", T_NUM),
            req("cacheRead", T_NUM),
            req("cacheWrite", T_NUM),
        ],
    },
    InterfaceSpec {
        name: "HudModelRatesResponse",
        fields: &[
            req("ok", T_BOOL),
            req("fallbackModelRateRules", T_REF_RATE_RULE_ARR),
        ],
    },
    InterfaceSpec {
        name: "HudGitGraphRequest",
        fields: &[req("repoPath", T_STR), opt("maxCommits", T_INT)],
    },
    InterfaceSpec {
        name: "HudGitCommitDetailRequest",
        fields: &[req("repoPath", T_STR), req("commitSha", T_STR)],
    },
    InterfaceSpec {
        name: "HudGitBranchDiffDetailRequest",
        fields: &[req("repoPath", T_STR), req("baseRef", T_STR)],
    },
    InterfaceSpec {
        name: "HudGitParentConnection",
        fields: &[
            req("fromLane", T_INT),
            req("toLane", T_INT),
            req("type", Ty::Ref("HudGitParentConnectionKind")),
        ],
    },
    InterfaceSpec {
        name: "HudGitRef",
        fields: &[
            req("kind", Ty::Ref("HudGitRefKind")),
            req("label", T_STR),
            req("isHead", T_BOOL),
        ],
    },
    InterfaceSpec {
        name: "HudGitDiffStatBucket",
        fields: &[
            req("added", T_INT),
            req("deleted", T_INT),
            req("files", T_INT),
        ],
    },
    InterfaceSpec {
        name: "HudGitDiffStats",
        fields: &[
            req("code", Ty::Ref("HudGitDiffStatBucket")),
            req("test", Ty::Ref("HudGitDiffStatBucket")),
            req("total", Ty::Ref("HudGitDiffStatBucket")),
        ],
    },
    InterfaceSpec {
        name: "HudGitWorkingTreeStatus",
        fields: &[
            req("clean", T_BOOL),
            req("total", T_INT),
            req("staged", T_INT),
            req("modified", T_INT),
            req("untracked", T_INT),
        ],
    },
    InterfaceSpec {
        name: "HudGitBranchDiffSummary",
        fields: &[
            req("baseRef", T_STR),
            req("kind", T_STR),
            req("diffStats", T_REF_DIFF_STATS),
        ],
    },
    InterfaceSpec {
        name: "HudGitCommitNode",
        fields: &[
            req("hash", T_STR),
            req("shortHash", T_STR),
            req("parents", T_STR_ARR),
            req("refs", T_REF_GIT_REF_ARR),
            req("author", T_STR),
            req("relTime", T_STR),
            req("timestamp", T_INT),
            req("subject", T_STR),
            req("diffStats", T_REF_DIFF_STATS_NULL),
            req("lane", T_INT),
            req("incomingLanes", T_INT_ARR),
            req("passThroughLanes", T_INT_ARR),
            req("parentConnections", T_REF_GIT_CONN_ARR),
        ],
    },
    InterfaceSpec {
        name: "HudGitGraphResponse",
        fields: &[
            req("ok", T_BOOL),
            opt("repoPath", T_STR),
            opt("projectTitle", T_STR),
            opt("currentBranch", T_STR),
            opt("workingTree", Ty::Ref("HudGitWorkingTreeStatus")),
            req("branchDiff", T_REF_BRANCH_DIFF_NULL),
            opt("statsDegraded", T_BOOL),
            req("maxLanes", T_INT),
            req("commits", T_REF_GIT_COMMIT_ARR),
            opt("error", T_STR),
        ],
    },
    InterfaceSpec {
        name: "HudGitDiffFile",
        fields: &[
            req("added", T_INT_NULL),
            req("deleted", T_INT_NULL),
            req("path", T_STR),
            req("category", Ty::Ref("HudGitFileCategory")),
            req("insightCount", T_INT),
        ],
    },
    InterfaceSpec {
        name: "HudGitInsightLocation",
        fields: &[
            req("file", T_STR),
            req("line", T_INT_NULL),
            req("snippet", T_STR),
        ],
    },
    InterfaceSpec {
        name: "HudGitDiffInsight",
        fields: &[
            req("id", T_STR),
            req("category", T_STR),
            req("severity", T_STR),
            req("titleZh", T_STR),
            req("titleEn", T_STR),
            req("detailZh", T_STR),
            req("detailEn", T_STR),
            req("count", T_INT),
            req("locations", T_REF_GIT_LOC_ARR),
        ],
    },
    InterfaceSpec {
        name: "HudGitCommitDetailResponse",
        fields: &[
            req("ok", T_BOOL),
            opt("hash", T_STR),
            opt("shortHash", T_STR),
            opt("isBranchDiff", T_BOOL),
            opt("baseRef", T_STR),
            opt("subject", T_STR),
            opt("body", T_STR),
            opt("message", T_STR),
            opt("author", T_STR),
            opt("authorName", T_STR),
            opt("authorEmail", T_STR),
            opt("date", T_STR),
            opt("authorDate", T_STR),
            req("files", T_REF_GIT_FILE_ARR),
            opt("stats", T_REF_DIFF_STATS),
            opt("diffStats", T_REF_DIFF_STATS),
            req("insights", T_REF_GIT_INSIGHT_ARR),
            req("diff", T_STR),
            req("patch", T_STR),
            opt("diffUnavailable", T_BOOL),
            opt("insightsUnavailable", T_BOOL),
            opt("patchError", T_STR),
            opt("error", T_STR),
        ],
    },
    InterfaceSpec {
        name: "HudExternalQuotaRequest",
        fields: &[
            req("force", T_BOOL),
            req("manualAgyProbe", T_BOOL),
            opt("environmentId", T_STR),
            opt("observedEnvId", T_STR),
            req("skipLocalAgy", T_BOOL),
            req("hasNativeAgyQuota", T_BOOL),
        ],
    },
    InterfaceSpec {
        name: "HudQuotaWindow",
        fields: &[
            req("id", T_STR),
            req("kind", T_STR),
            req("label", T_STR),
            req("usedPercent", T_NUM),
            opt("windowDurationMins", T_INT),
            opt("resetsAt", T_STR),
        ],
    },
    InterfaceSpec {
        name: "HudQuotaUsageLimits",
        fields: &[
            opt("source", T_STR),
            opt("checkedAt", T_STR),
            req("windows", T_REF_QUOTA_WIN_ARR),
        ],
    },
    InterfaceSpec {
        name: "HudSingleProviderQuota",
        fields: &[
            req("instanceId", T_STR),
            req("driver", T_STR),
            req("displayName", T_STR),
            opt("planName", T_STR),
            req("usageLimits", Ty::Ref("HudQuotaUsageLimits")),
        ],
    },
    InterfaceSpec {
        name: "HudExternalQuotaResponse",
        fields: &[
            req("ok", T_BOOL),
            req("providers", T_REF_QUOTA_PROV_ARR),
            req("t3EnvironmentId", T_STR),
            req("agyManualOnly", T_BOOL),
            opt("agySkippedRemote", T_BOOL),
            opt("agySkippedNative", T_BOOL),
            opt("agyCanProbe", T_BOOL),
            opt("agyCooldownUntil", T_INT),
            opt("agyLatched", T_BOOL),
        ],
    },
    InterfaceSpec {
        name: "HudPlanStep",
        fields: &[
            req("id", T_STR),
            req("text", T_STR),
            req("status", Ty::Ref("HudPlanStepStatus")),
            opt("note", T_STR),
            opt("durationMs", T_INT),
        ],
    },
    InterfaceSpec {
        name: "HudPlanProgress",
        fields: &[
            req("completed", T_INT),
            req("inProgress", T_INT),
            req("pending", T_INT),
            req("total", T_INT),
            req("label", T_STR),
            req("percent", T_INT),
        ],
    },
    InterfaceSpec {
        name: "HudBoardSubagentSummary",
        fields: &[
            req("threadId", T_STR),
            req("title", T_STR),
            req("status", Ty::Ref("HudPlanStepStatus")),
            req("rawStatus", T_STR),
            req("providerInstanceId", T_STR),
            req("model", T_STR),
            req("createdAt", T_STR),
            req("updatedAt", T_STR),
            req("elapsedSec", T_INT),
        ],
    },
    InterfaceSpec {
        name: "HudArtifactEntityEntry",
        fields: &[
            req("path", T_STR),
            req("dev", T_INT),
            req("ino", T_INT),
            req("directory", T_BOOL),
        ],
    },
    InterfaceSpec {
        name: "HudArtifactIdentity",
        fields: &[
            req("anchor", T_STR),
            req("root", T_STR),
            req("realRoot", T_STR),
            req("entries", T_REF_ARTIFACT_ENT_ARR),
        ],
    },
    InterfaceSpec {
        name: "HudBoardArtifact",
        fields: &[
            req("name", T_STR),
            req("path", T_STR),
            req("summary", T_STR),
            req("updatedAt", T_STR),
            req("sizeBytes", T_INT_NULL),
            req("isDirectory", T_BOOL),
            req("ext", T_STR),
            opt("accessIdentity", Ty::Ref("HudArtifactIdentity")),
        ],
    },
    InterfaceSpec {
        name: "HudBoardGetRequest",
        fields: &[
            opt("environmentId", T_STR),
            opt("threadId", T_STR),
            opt("projectRoot", T_STR),
            req("strictThreadMatch", T_BOOL),
            req("excludeSubagentInference", T_BOOL),
        ],
    },
    InterfaceSpec {
        name: "HudBoardSnapshot",
        fields: &[
            req("ok", T_BOOL),
            req("threadId", T_STR),
            req("projectRoot", T_STR),
            req("title", T_STR),
            req("background", T_STR),
            req("steps", T_REF_PLAN_STEP_ARR),
            req("planMarkdown", T_STR),
            req("planStatus", T_STR),
            req("planReadError", T_STR),
            req("progressKnown", T_BOOL),
            opt("emptyPlanReason", T_STR),
            req("subagents", T_REF_BOARD_SUB_ARR),
            req("artifacts", T_REF_ARTIFACT_ARR),
            opt("artifactScopeError", T_STR),
            req("source", T_STR),
            req("planRevision", T_STR),
            req("progress", Ty::Ref("HudPlanProgress")),
            req("updatedAt", T_STR),
        ],
    },
    InterfaceSpec {
        name: "HudArtifactAccessRequest",
        fields: &[
            req("path", T_STR),
            req("projectRoot", T_STR),
            req("threadId", T_STR),
            opt("operation", T_STR),
        ],
    },
    InterfaceSpec {
        name: "HudArtifactOpenWithRequest",
        fields: &[
            req("path", T_STR),
            req("projectRoot", T_STR),
            req("threadId", T_STR),
            opt("operation", T_STR),
            opt("appPath", T_STR),
            opt("chooseApp", T_BOOL),
        ],
    },
    InterfaceSpec {
        name: "HudArtifactApp",
        fields: &[
            req("name", T_STR),
            req("path", T_STR),
            req("isDefault", T_BOOL),
        ],
    },
    InterfaceSpec {
        name: "HudArtifactListAppsResponse",
        fields: &[
            req("ok", T_BOOL),
            req("kind", T_STR),
            req("path", T_STR),
            req("isExecutable", T_BOOL),
            req("apps", T_REF_ARTIFACT_APP_ARR),
        ],
    },
    InterfaceSpec {
        name: "HudArtifactOpenResponse",
        fields: &[
            req("ok", T_BOOL),
            req("kind", T_STR),
            req("path", T_STR),
            opt("name", T_STR),
            opt("content", T_STR),
            opt("reason", T_STR),
            opt("openedWith", T_STR),
            opt("appPath", T_STR),
            opt("appName", T_STR),
        ],
    },
    InterfaceSpec {
        name: "HudArtifactPreviewResponse",
        fields: &[
            req("ok", T_BOOL),
            req("kind", T_STR),
            req("path", T_STR),
            opt("name", T_STR),
            opt("content", T_STR),
            opt("reason", T_STR),
            opt("openedWith", T_STR),
        ],
    },
];
