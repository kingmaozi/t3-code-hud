# t3-companion · M9A 接口

从 crate 根导入类型。下文的 `Result<T>` 是 `std::result::Result<T, t3_companion::Error>`，`Path` 来自 `std::path`，`Value` 来自 `serde_json`。生命周期观察器位于 `t3_companion::sync::Lifecycle`。

## 数据边界

- 宿主验证项目路径、slug、环境、工作树、线程和用户操作。按项目打开 Store，按四维 ScopeKey 分隔数据和 SessionVault。仅环境 ID 为 `local` 时允许读本机投影。不要把模型提供的 actor、路径或 scope 作为身份依据。
- `Incoming` 只供可信宿主写入。正文与附件文件名会先通过脱敏。直接写入如返回 `Error::Blocked`，或同步报告的 `blocked > 0`，必须跳过本轮外发。内存中的原值和随机 HMAC 密钥随会话对象销毁，不可依赖跨进程还原。L2 项目微索引、项目检索结果和外部 diff 均须先经过当前会话的 redact 再拼入提示。
- 写入和撤销使用宿主原始消息 ID。空白 ID 无效，超过 512 字节、字符不合规、命中敏感规则或以 `cid_` 开头时，内部 ID 为 `cid_` 加 SHA-256 前 32 个十六进制字符。摘要输入依次为规范化四维作用域、一个零字节、原始 ID。证据查询和引用一律使用返回的内部 ID。含映射 ID 的流式消息收尾时重读本线程投影。首次打开旧镜像只清同步游标，保留台账、遗忘规则和习惯，下一次同步重新分类。
- 消息区分 `human`、`main_assistant`、`subagent_callback`、`companion_auto` 与 `system`。监控通知和委派回报归入回调。旧 `AgentCallback` 按角色兼容读取。投影可关联 run 时排除 rolled_back、queued、cancelled 和 canceled 轮次。
- 远端投影使用正整数 `sequence`、`threadId`、`messages`，可附 `environmentId/projectId/worktreeId`。仅 `full: true` 表示缺席即删除。消息含 `messageId/role/text/createdAt`，可附 `version/streaming/createdBy/delegatedCompletion/attachments`，删除用 `deleted: true`。时间为 ISO 时间戳或正整数毫秒。状态使用 `waitingUser/interrupted/running/activeSubagent`。每次 observe 必须传入新同步结果及已核查到的事件序号，不能用台账 revision 代替序号。
- `source_span` 是脱敏正文的 UTF-8 字节半开区间。模型生成的待确认项只能通过 append 进入。confirm 仅供宿主收到明确用户确认后调用。证据依赖使用 claim ID。Prompt 预算按 Unicode 字符数计算，ConstraintOverflow 必须停止自动判断。Precheck 的序列化结果上限是 400 字节。around 的 offset 与 max_bytes 仅计算正文，M2 还需校验完整响应大小。
- 叶节点按 16 次人类发话组装，每 6 个节点合并一层。对 pending 返回的节点只填 summary_text，保持其余字段不变。expand 校验按序序列化的 Message 数组 SHA-256，返回脱敏后的逐字记录。
- `PRESETS: [ModelPreset; 5]`，默认 `CompanionModelConfig::default()` 选择 Muse Code 的 muse-ember-1.1、max，所有预设禁用 API Key 回退。M2 负责执行路由、费用和 MCP 隔离策略。ProjectMemory::search 返回 (id, title, content)。

## 公共函数签名

### Claim

```rust
pub fn anchor(scope: &ScopeKey, source: &Message, id: &str, kind: Kind, polarity: Polarity, quote: &str) -> Result<Self>
```

### Store

```rust
pub fn precheck(&self, scope: &ScopeKey, query: &str, window: &[&str]) -> Result<Vec<Pointer>>
pub fn render_prompt(&self, scope: &ScopeKey, budget: usize) -> Result<String>
pub fn open_default(slug: &str, config: Config) -> Result<Self>
pub fn open(path: &Path, config: Config) -> Result<Self>
pub fn in_memory(config: Config) -> Result<Self>
pub fn session(&mut self, scope: &ScopeKey) -> Result<&mut SessionVault>
pub fn list_chat_turns(&mut self, scope: &ScopeKey, limit: usize, all_threads: bool) -> Result<(Vec<store::ChatTurn>, usize)>
pub fn clear_chat_turns(&mut self, scope: &ScopeKey) -> Result<usize>
pub fn recent_chat_history(&self, scope: &ScopeKey, limit: usize) -> Result<Vec<(String, String)>>
pub fn message(&self, scope: &ScopeKey, id: &str) -> Result<Option<Message>>
pub fn upsert_redacted_message(&mut self, scope: &ScopeKey, input: &Incoming) -> Result<bool>
pub fn revoke_by_source_message(&mut self, scope: &ScopeKey, id: &str) -> Result<()>
pub fn add_forgotten_rule(&mut self, scope: &ScopeKey, term: &str) -> Result<()>
pub fn search_messages_fts(&self, scope: &ScopeKey, query: &str, limit: usize) -> Result<Vec<Message>>
pub fn read_message_around(&self, scope: &ScopeKey, id: &str, around: usize, mut offset: usize, mut max_bytes: usize) -> Result<Vec<Message>>
pub fn revision(&self, scope: &ScopeKey) -> Result<i64>
pub fn claims(&self, scope: &ScopeKey) -> Result<Vec<Claim>>
pub fn revoke_claim(&mut self, scope: &ScopeKey, id: &str) -> Result<i64>
pub fn append_ledger_delta_cas(&mut self, scope: &ScopeKey, base_revision: i64, ops: &[Claim]) -> Result<i64>
pub fn confirm_claim_cas(&mut self, scope: &ScopeKey, base_revision: i64, id: &str) -> Result<i64>
pub fn pending_summaries(&self, scope: &ScopeKey, level: u32) -> Result<Vec<SummaryNode>>
pub fn summary_roots(&self, scope: &ScopeKey) -> Result<Vec<SummaryNode>>
pub fn insert_summary_node(&mut self, node: &SummaryNode) -> Result<()>
pub fn expand_summary_node(&self, scope: &ScopeKey, id: &str) -> Result<Vec<Message>>
pub fn expand_node(&self, scope: &ScopeKey, id: &str) -> Result<Vec<Message>>
pub fn sync_local(&mut self, scope: &ScopeKey, path: &Path) -> Result<SyncReport>
pub fn ingest_remote_projection(&mut self, scope: &ScopeKey, json: &Value) -> Result<SyncReport>
```

### ProjectMemory

```rust
pub fn micro_index(&self) -> Result<String>
pub fn search(&self, query: &str, limit: u32) -> Result<Vec<(String, String, String)>>
```

### 自由函数

```rust
pub fn strip_media_payloads(text: &str) -> String
```

### SessionVault

```rust
pub fn new(config: Config) -> Result<Self>
pub fn with_key(config: Config, key: [u8; 32]) -> Result<Self>
pub fn restore_for_ui(&self, text: &str) -> String
pub fn redact(&mut self, input: &str) -> RedactionOutcome
```

### Lifecycle

```rust
pub fn observe(&mut self, scope: &ScopeKey, report: &SyncReport, ledger_through: i64) -> TurnLifecycleState
```

### ScopeKey

```rust
pub fn new(environment: &str, project: &str, worktree: &str, thread: &str) -> Result<Self>
pub fn canonical(&self) -> Result<String>
```

### Incoming

```rust
pub fn human(id: &str, created_at_ms: i64, text: &str) -> Self
```

### ModelPreset

```rust
pub fn config(self) -> CompanionModelConfig
```


## M2 网关契约（供 M3）

前端调用 `hubCall(action, payload)`，直接取结果对象。每个下表成功结果另有 `ok:true`。错误为 `{ok:false,code?:string,error?:string,pluginId?:string}`，其中主机项目解析失败可能只有 `error`。模型证据不足是成功响应，由 `analysis.verdict` 判断。插件 ID 为 `t3-hub-companion`，通过现有 `hubPlugins:install {id}` 和 `hubPlugins:setEnabled {id,enabled}` 管理。未安装或禁用时全部接口返回 `PLUGIN_DISABLED`，状态表损坏返回 `PLUGIN_STATE_CORRUPT`。

**作用域 S** 为本地 `{threadId:string,environmentId?:string,projectId?:string,projectRoot?:string,worktreeId?:string,projectSlug?:string}`。环境 ID 提供时用实际 Connect ID。网关核对本机投影和工作树，重写内部身份、SQLite 和 Vault 路径。远端 S 必须给 `{environmentId,projectId,worktreeId,threadId}` 四个非空字符串，不传本地路径，依赖投影的操作须先上报投影。远端永远不读本机消息、Git 或 Memory。所有客户端提供的 `memoryEnabled` 都由主进程覆盖。表中 S + 对象表示合并到同一层。

| action | payload | 成功结果（省略 ok） |
| --- | --- | --- |
| `companion:status` | `{}` | `{pid,backend,modelId,route,memoryEnabled}` |
| `companion:models:list` | `{}` | `{models:[{backend,modelId,effort,default:boolean}]}`，11 个预设，独立于 M1 的 5 个回放预设 |
| `companion:config:get` | `{}` | `{config:Settings}` |
| `companion:config:set` | `{config:Partial<Settings>}` | `{config:Settings}`，redaction、supervision 和 advisor 按字段合并，数组整体替换，切换底座同时传对应 modelId |
| `companion:redaction:test` | `{text:string}` | `{outcome:{Masked:{text,kinds:string[]}}}` 或 `{outcome:{Blocked:{kinds:string[]}}}`，独立临时会话 |
| `companion:probe` | S | `{elapsedMs,usage,route}`，一次固定合成请求，仅用户明确试跑时调用 |
| `companion:thread:state` | S | `{sync:SyncReport|null,analyzedThrough,revision,supervising,rounds,muted,workspaceSummary,advisorHint,ctoMode,lastMessageAtMs}`，sync.sequence 是已提交的同步序号，analyzedThrough 初始为 0，仅有效 verdict 或空输入 director 巡检推进，证据不足时保持原值。ctoMode 为本地项目模式，远端为 null。lastMessageAtMs 为当前作用域未删除且已结束流式传输消息的最大创建时间，缺省为 null |
| `companion:thread:reportRemoteProjection` | S + `{projection:{threadId,sequence,messages,full?,waitingUser?,interrupted?,running?,activeSubagent?}}` | 同 thread:state，消息及删除语义见 M1 |
| `companion:analyze` | S + `{mode?:"director"\|"verdict"\|"translate_question"\|"rewrite_prompt"\|"ask"\|"predict_next",text?:string,history?:Array<{role:"user"\|"assistant",text:string}>,diffs?:Record<string,string>,automatic?:boolean}` | `{analysis:Final,revision,rounds}`，默认 verdict；ask 必填非空 text、不推进 analyzedThrough、不写台账、远端无投影允许纯文字；predict_next 允许空 text（自动使用默认中文提示）、不推进 analyzedThrough、不写台账、远端无投影时须提供非空 text 否则返回 COMPANION_UNAVAILABLE；history 可选，最多取尾部 6 条（脱敏后单条按 1024 字节截断） |
| `companion:rewrite` | S + `{text:string,history?:Array<{role:"user"\|"assistant",text:string}>,diffs?:Record<string,string>,automatic?:boolean}` | 同 analyze，强制 rewrite_prompt，空输入拒绝 |
| `companion:chat:history` | S + `{limit?:integer,allThreads?:boolean}` | `{turns:ChatTurn[],total:number}`。默认 40 条，限制在 1～100 条，取最新记录按 id 升序返回，total 是截取前的总条数。默认仅当前会话。仅本机允许 `allThreads:true` 查看同项目所有会话，远端请求该选项返回 `INVALID_PARAMS` |
| `companion:chat:clear` | S | `{cleared:number}`。仅删除当前会话的助手聊天记录，返回删除条数。保留其他会话、主聊天消息镜像、要求和台账事件 |
| `companion:cancel` | S | `{cancelled:true}`，同作用域在途和排队调用失效 |
| `companion:ledger:list` | S | `{revision:number,claims:Claim[]}` |
| `companion:ledger:confirm` | S + `{baseRevision:number,id:string}` | 本地 `{revision,brief,markdown}`，远端 `{revision}`。仅用户明确确认后调用，冲突时重拉。本地立即同步已确认规则和漏项，移除被替代的旧条目 |
| `companion:ledger:forget` | S + `{id:string}` 或 `{term:string}`，二选一，`null` 视为未传 | 本地同步刷新交接本并返回 `{revision,brief,markdown}`，远端仅在内存中处理并返回 `{revision}`。`id` 仅撤销指定条目和通过 `evidence_ids` 依赖它的派生项，保留源消息和同消息的独立条目，不添加遗忘规则。`term` 按词遗忘匹配消息、撤销关联证据并持续过滤后续匹配消息。参数冲突、缺失、类型错误或 ID 不存在、已撤销均返回 `INVALID_PARAMS` |
| `companion:evidence:read` | S + `{messageId,around?:number,offset?:number}` 或 S + `{nodeId}` | `{messages:Message[],truncated:boolean}`，around 上限 5，offset 按 UTF-8 字节计 |
| `companion:redaction:stats` | S | `{messages:number,blocked:number}`，当前镜像消息数和阻断版本数 |
| `companion:supervise:start` | S | `{supervising:true,maxRounds,l2AutoSendExperimental}` |
| `companion:supervise:stop` | S | `{supervising:false,maxRounds,l2AutoSendExperimental}`，同时取消分析 |

### 聊天历史

- `ChatTurn={id:number,threadId:string,role:"user"|"assistant",text:string,draftPrompt:string|null,verdict:string|null,decisionKind:string|null,refs:string[],createdAtMs:number}`。时间为 Unix 毫秒。用户消息的草稿和判断为 null，引用为空数组。
- 手动分析和改写成功且未取消时，按顺序保存非空用户输入和助手回复。先对全文脱敏，再按 UTF-8 字节截断，保留完整字符和脱敏占位符。用户正文和助手回复各限 16 KiB，草稿限 32 KiB。每个作用域保留最近 200 条消息。本机使用项目 SQLite，远端仅在会话内存中保存，查询和清空无需投影。单会话读取仅在活会话内恢复允许显示的业务词，重开服务或跨会话查询均保留脱敏占位符，密钥始终不还原。
- `companion:chat:history` 单次 JSON 响应预算为 512 KiB，按业务词还原和 JSON 转义后的实际字节数计算。优先保留能放下的最新连续记录，按 id 升序返回。若最新一条就超限，仅裁剪本次返回的正文和草稿，不改写历史。`total` 始终为查询范围内截取前的真实总条数。
- 手动请求省略 `history` 或传入空数组时，用当前会话最近 6 条脱敏消息填入 `chatHistory`。客户端提供非空历史时只用该历史。`automatic:true` 不自动补入历史，也不写入记录。

### 设置和返回值

```json
{
  "backend":"muse-code","modelId":"muse-ember-1.1","effort":"max",
  "blockApiKeyFallback":true,"enforceContributorOff":true,"timeoutSecs":60,
  "skin":"muse-3d","livelyMotion":true,"mutedThreads":[],
  "redaction":{"secrets":true,"personal":true,"kinds":{},"customWords":[],"customRules":[],"allowWords":[],"blockKinds":[]},
  "supervision":{"l2AutoSendExperimental":false,"maxRounds":5},
  "advisor":{"enabled":true,"autoEscalate":true,"cooldownMins":15,"maxAutoPerThread":20,"dirtyFilesThreshold":8,"turnsHygieneThreshold":10,"stalledTurnsThreshold":6,"projectTurnsThreshold":20,"projectSessionsThreshold":4}
}
```

模型必须与底座配对。新配置默认选用 `muse-code` 的 `muse-ember-1.1`，思考档位为 `max`。旧配置中已保存的 `low`、`medium`、`high`、`xhigh`、`max` 均原样加载。

| backend | 预设档位 max | 预设档位 high |
| --- | --- | --- |
| `muse-code` | `muse-ember-1.1`、`muse-ember-1.0`、`muse-wonder-1.0`、`muse-spark-1.3` | — |
| `claude-code` | `muse/muse-ember-1.1[1m]`、`claude-sonnet-5-5`、`claude-opus-5-5` | `claude-haiku-5-5` |
| `codex` | `gpt-6.3-astra`、`gpt-6.2-astra` | `gpt-6.2-sol` |

- timeoutSecs 为每跳 1 至 90 秒，supervision.maxRounds 为 1 至 20，skin 取 muse-3d 或 claude-pixel。Muse 始终关闭 Contributor。配置写入 `<hub_dir>/companion/config.json`，权限 0600，原子替换，更新会撤销旧会话。
- 加载旧配置时，`supervision.maxRounds` 超过 20 的值仅在内存中降至 20，0 仍无效，保存时严格校验 1 至 20。
- secrets 必须为 true。kinds 按 EMAIL、PHONE、ID_CARD、BANK_CARD、PERSON_NAME、PRIVATE_IP 启停。customWords、allowWords、blockKinds 和 mutedThreads 均为字符串数组。customRules 最多 32 条，使用 `{"Prefix":{"prefix":"internal-","action":"Mask"}}` 或 `{"Regex":{"pattern":"ACME[0-9]+","action":"Block"}}`，action 为 Mask、Allow 或 Block。允许词不能放行硬密钥。仅 BIZ_TERM 可在最终 UI 恢复。
- `route={routeKind:"direct_meta_subscription"|"local_proxy"|"anthropic_direct"|"codex_cli",billingNote:string,baseUrl?:string|null,blockApiKeyFallback?:boolean}`。Claude 仅投影代理 origin，去掉路径、查询与片段。路由来自本机设置，不能代替服务商账单。
- `codex_cli` 使用本机 Codex 登录态。默认从子进程环境移除 `OPENAI_API_KEY` 和 `CODEX_API_KEY`，仅在 `blockApiKeyFallback=false` 时保留。CLI 在临时只读工作区运行，忽略用户配置与规则，禁用 Shell、应用、浏览器和网页搜索。提示仅通过 stdin 传入。JSONL 中仅允许 `agent_message` 和 `reasoning` 两类 item，只有已完成的前者可作答，其他类型或缺少类型均阻断。
- `SyncReport={sequence,changed,blocked,state}`。state 为 running、waiting_user、candidate_done、verifying、idle 或 interrupted。本机同步以 NULL 安全的 `event_type IS NOT 'thread.visit-recorded'` 过滤访问记录事件，`event_type` 为 `NULL` 的事件仍正常推进与同步。自动监督由宿主观察投影后以 `automatic=true` 发起，受启用状态与静音限制：`maxRounds` 严格限制 L2 自动托管（`l2AutoSendExperimental=true`）的自动轮数 `rounds`，绝不会因消息回显或同步重置（仅 `companion:supervise:start` 重置归零）；默认 L1 被动只读预测（`l2AutoSendExperimental=false`，仅展示草稿）既不消耗也不受 `maxRounds` 阻断，经由 `analyzedThrough`（`analyzed_through`）/`sequence` 对每个序号最多触发一次。实验开关本身不发送聊天。
- `director` 空输入巡检漏项、跑偏、未实测和过度设计，全部完结无需继续督促时返回 `verdict=complete`、`decision_kind=ready_to_close`（不弹打扰卡、自动托管停止），但若能预测出老板下一句最可能回复的简短大白话（10～40 字），仍可填入 `primary_action.draft_prompt` 供主输入框 Tab 一键补全，仅在确实无合适后续回复时填 `null`；非空输入可在运行中问进度或细化目标。远端无投影仅允许非空 director 输入。director 和 verdict 均可提议台账项。会话助手的 `text` 和项目总管的 `summary`、`nextSuggestion` 按 CTO 向非技术 CEO 口头简报的方式写。先说结论，30 秒内讲清进度、有无跑偏或过度设计、影响与风险，给出 1～2 个拍板选项。正文严禁出现目录、绝对或相对路径、代码文件名、行号、Git 分支名或提交哈希、函数名、字段名、接口名和底层开发黑话。仍可用 `NeedRead` 核实代码、文件与改动，把事实转述成业务大白话。
- 会话助手的 `primary_action.draft_prompt` 和项目总管的 `draftPrompt` 共用单段草稿规范。非空草稿只写一段简洁自然的中文大白话指令，讲清要做什么、预期结果、不要碰什么和怎么验收，让老板一眼看懂并能直接微调。主 AI 自行定位代码并选择验收命令。取消双段格式，不加分段标题，不列命令，不堆砌文件夹路径、文件名、行号、Git 哈希或底层代码黑话。旧格式仍可读取。
- `decision_kind` 为 `fix_gap | verify_risk | correct_drift | ask_decision | propose_next_scope | ready_to_close`。模型返回 NeedRead 时该字段必须为 null。兼容旧 Final，由缺项、证据不足、等待用户、完成且有草稿、完成且无草稿分别推导为补漏、验证、拍板、下一步或收尾。
- `Final={type:"Final",decision_kind:DecisionKind,verdict:"complete"|"missing_items"|"insufficient_evidence"|"waiting_user",text:string,refs:string[],primary_action:{draft_prompt:string}|null,hop?:1|2|3|4,usage?:Usage[]}`。每跳 `Usage={inputTokens,cachedTokens,outputTokens}`。missing_items 和成功改写必须带非空草稿；verdict 的 complete、ask 与 predict_next 模式均允许 primary_action 附带 draft_prompt 或为 null。无效模型输出安全降级为 insufficient_evidence，不提供可发送草稿。refs 须为可见消息 ID 或节点 ID。
- `Message={seq,messageId,version,contentHash,role,actor,streaming,createdAtMs,redactedText,attachmentsMetaJson}`。 `Claim={id,scopeKey,kind,polarity,text,sourceMessageId,sourceVersion,sourceSpan:[start,end],sourceHash,actor,status,supersedesId,expiresAtMs,evidenceIds,revision}`。枚举均用 snake_case，scopeKey 为四维 ID 对象。模型只可提议基于可见人类原文的 claims，宿主补来源、哈希、权限和版本。
- 错误码包括 INVALID_PARAMS、PROJECT_MISMATCH、REVISION_CONFLICT、REDACTION_BLOCKED、CANCELLED、BUSY、DEADLINE_EXCEEDED、COMPANION_UNAVAILABLE。后者可在短暂退避后查询状态，避免自动重放模型调用。

### 进程和 Zero-MCP

`t3-hub companiond --socket <absolute-path> [--hub-dir <absolute-path>] [--watch-pid <positive-pid>] [--ready-json]`。就绪行 `{ok:true,pid,socket,socketPath}`。主守护进程按需启动，UDS 权限 0600，单连接单 JSON 行，上限 1 MiB。内部请求 `{id,action,payload}`，响应 `{id,result}`。前端必须走主守护进程，不能直连此内部端点。

首跳包含硬约束、台账、本地项目交接本摘要（模式、前 16 条规则、前 10 个漏项、最新一条诊断）与 Memory 微索引。独立读取最近 10 条人类发言、6 条主助手回复和 6 条回调，分别放入 `humanTimeline`、`mainReplies`、`subagentSummaries`。人类发言每条最多 2048 字节，主回复最近两条各 8192 字节，其余各 2048 字节，均保留首尾。回调每条最多 400 字节。`liveStreamingPreview` 仅显示正在生成的主回复末尾最多 1024 字节，不可引用。另附工作区、回忆指针、摘要根和 diff 清单。

最多调用四跳，收到 Final 立即结束。前三跳各可请求一次 `{"type":"NeedRead","requests":[...]}`，请求数组含 1 至 4 项。第四跳继续要求回读时降级为证据不足，不启动 MCP。

### M5 本地工作区

仅 `environmentId == "local"` 且宿主核验的 `projectRoot` 是无符号链接的现存绝对目录时启用。远端的 `workspaceSummary` 为 `null`，不采集本机项目、计划、Git、Memory 或投影库。远端投影和台账仅保存在当前队列内存中，队列回收、配置重置或进程退出后须重新上报完整投影。

- `companion:thread:state` 返回 `workspaceSummary: {branch:string|null,headShort:string|null,dirtyFiles:number,planTitle:string|null,planCompleted:number,planTotal:number,siblingThreads:number}|null`。dirtyFiles 统计通过路径过滤的改动，包含未跟踪文件。状态查询不生成 diff 正文。无 Git 时分支和提交为 null。
- `companion:analyze` 和 `companion:rewrite` 的首跳 `workspace` 包含两层、最多 80 项的 tree，合计最多 4096 字节的 docs 摘录，git（最多 60 条状态、8 条提交及 diffStat），plan（只取当前线程，最多 20 条 text/status，进度按完整清单统计），以及 siblingThreads（排除当前、归档、删除和其他项目，最近 8 条，仅 threadId/title/updatedAt/status）。计划来自 Hub task-plans，兄弟会话查询不访问消息表。
- `liveActivity` 仅按本线程索引读取最新运行状态、最近 8 个子代理和 10 条活动，缺列或缺索引时跳过对应数据。标题和活动标签分别限 160 和 120 字节，不传命令输出。`bloatSignals` 列出超过 500 行的改动文本文件（最多 8 个）、自动 diff 增删行数和架构 Wiki 文件名（最多 12 个）。
- 自动 diff 仅含已跟踪改动，每文件最多 16 KiB，二进制或无效 UTF-8 以跳过标记表示。宿主 diffs 优先，同路径覆盖，合并最多 32 项。非 Git 项目仍可分析。所有工作区证据和回读均在本机通过当前会话脱敏，命中阻断即返回 REDACTION_BLOCKED。

| NeedRead 请求 | 范围 |
| --- | --- |
| `{op:"search_messages",query}` | 当前会话消息 |
| `{op:"read_message",id,around?,offset?}` | 已显示的消息 ID |
| `{op:"expand_node",id}` | 已显示的摘要节点 |
| `{op:"read_git_diff",path}` | 首跳 diff 清单内的相对路径，仅访问快照 |
| `{op:"search_project_memory",query}` | 已启用的本机项目 Memory |
| `{op:"read_project_file",path,offset?}` | 仅本机，常规 UTF-8 文本文件最多 2 MiB。先脱敏，再按 UTF-8 字节偏移读取，默认 0，上限 1 MiB |
| `{op:"list_project_dir",path?}` | 仅本机，省略或传空串列根目录。按字典序返回最多 60 个项目相对路径，目录带尾斜杠，传参时去掉尾斜杠 |

文件与目录路径按段校验，拒绝绝对路径、穿越、符号链接、敏感文件和构建目录。非法回读安全降级为 insufficient_evidence。回读按请求顺序返回 `{data:string,truncated:boolean}`，单段序列化不超过 4096 字节，每轮数组不超过 12288 字节，三轮累计最多 36 KiB。

### M7 项目交接与 Gemini.app 外援

以下七项沿用 Companion 插件开关。带 S 的操作只接受已验证的本地作用域，远端在打开小人数据库、读取工作区或调用 CLI 前返回 `INVALID_PARAMS`。

| action | payload | 成功结果（省略 ok） |
| --- | --- | --- |
| `companion:brief:get` | S | `{brief,markdown}`，缺文件返回空交接本，不建目录 |
| `companion:brief:setMode` | S + `{ctoMode:"milestone"\|"explore"}` | `{brief,markdown}`，本地项目内跨线程持久化 |
| `companion:brief:refresh` | S | `{brief,markdown}`，采集真实快照，同步本线程已确认台账，保留其他会话与手写规则 |
| `companion:brief:promote` | S + `{claimId}` 或 `{text,kind?,polarity?}` | `{brief,markdown}`，台账项须来自本线程人类原话。手写默认 goal、require，prohibition 默认 forbid |
| `companion:brief:dismiss` | S + `{id}` | `{brief,markdown}`，移除交接本规则或漏项。不会修改台账，后续刷新会重新同步仍已确认的条目 |
| `companion:advisor:status` | `{}` | `{available,enabled,autoEscalate,reason}`，分别报告 CLI 可用性与本地设置 |
| `companion:advisor:run` | S + `{question?,trigger?,automatic?:boolean}` | `{advice,brief,markdown}`，默认手动，成功才保存诊断。相同 S 的 `companion:cancel` 可中止进程 |

交接本写入 `<hub_dir>/companion/<key>/PROJECT_BRIEF.json`。key 是 UTF-8 紧凑 JSON 数组 `["local",projectId]` 的 SHA-256 十六进制值。通过 SafePathGuard 原子替换，权限 0600。小人不写项目目录、Git 或正式 Memory。写入前逐字段经当前 SessionVault 脱敏，外发前再次检查整段提示，阻断返回 `REDACTION_BLOCKED`。

- `brief` 包含 `schemaVersion:1`、`ctoMode`（默认 milestone，explore 主动讨论待定边界）、`updatedAtMs`、`confirmedRules`（最多 40，禁止项优先）、`openGaps`（最多 20，来自已确认的 gap 和 open_question）、`advisorNotes`（最新 3 条，摘要最多 1500 字符）、可空的 `workspaceSnapshot` 以及跨会话水位 `lastAdvisorProjectTurns` 与 `lastAdvisorProjectSessions`（缺省为 0）。快照在 workspaceSummary 基础上添加 recentCommits、tree 和 planSteps。中文 Markdown 最多 6 KiB。
- `advice` 包含 `summary,driftDetected,memoryHygieneNeeded,nextSuggestion,draftPrompt`，后两项可空。建议和草稿只供展示，不触发写库或发送消息。
- `thread:state.advisorHint` 为 `{available,triggerReason,cooldownRemainingSecs,autoRunsUsed,maxAutoPerThread,threadTurns,projectTurns,projectSessions,advisorRunning,nextAdvisorTurnsRemaining}`，远端为 null。只读字段 `advisorRunning` 表示本项目是否有总管任务，`nextAdvisorTurnsRemaining` 表示距离下一次自动梳理还缺的人类发言轮数。轮数已足时为 0，冷却和其他限制独立判断。查询状态不会启动梳理。宿主收到非空 triggerReason 后，传入 `automatic:true` 和该 trigger。服务重新判定条件，拒绝伪造或过期触发。
- 每个项目同时只运行一个总管，重复请求返回 `COMPANION_UNAVAILABLE`。调用总管期间，同一会话可继续分析、改写、读写台账和查询状态。发起会话的取消、停止监督或配置更新会取消在途调用，忽略迟到结果。完成时合并最新交接本，保留并发写入。
- 自动梳理要求开启监督、enabled、autoEscalate、未静音、外援可用、项目空闲、冷却归零且线程自动次数未达上限。项目尚无诊断记录且未建基线时，首个有效人类发言触发一次 `project_bootstrap`。已有基线后，项目活跃会话合计从上次基线新增 `projectTurnsThreshold` 轮（默认 20）才触发 `project_turns_due`。单会话轮数、连续漏项、脏文件、计划停滞和会话数量均不再触发，原配置字段保留兼容。
- 自动调用在启动前占用内存中的项目基线、冷却和线程次数，失败或取消也计次。手动调用记为 `manual`，仍须 enabled，可跳过自动条件。任一成功调用都将启动时的项目轮数与旧水位取较大值写入 `lastAdvisorProjectTurns`，最小为 1，重建服务后沿用。会话数水位只作记录。
- 总管只读采集交接本、工作区快照、超过 500 行的改动文件，以及合计最多 8 KiB 的文档和 Wiki 清单、摘要。文档包括 AGENTS.md、中英文 README、docs/HANDOFF.md、架构 Wiki 的 INDEX.md 和最多 3 篇子文档。会话镜像提供最近 6 条已结束的人类和主 AI 发言与最多 10 条待确认原话，合计最多 4 KiB。仅宿主传入 `memoryEnabled:true` 时，才从绝对路径 `vaultDir`（缺省为 `<hub_dir>/memory`）离线只读获取本项目微索引。相对路径被拒绝，索引不可用时省略内容。全部证据经 Magpie 脱敏或阻断。
- 旧设置自动补默认值。cooldownMins 为 1–240，maxAutoPerThread 为 1–50，dirtyFilesThreshold 为 1–200，turnsHygieneThreshold 为 4–200，stalledTurnsThreshold 为 3–50，projectTurnsThreshold 为 6–500，projectSessionsThreshold 为 2–50。
- 唯一外援程序为 `~/.t3/bin/t3-gemini-review`，隔离测试可用绝对路径环境变量 `T3_GEMINI_REVIEW_BIN`。status 单次最多 2 秒（瞬时启动/超时失败重试 1 次，明确禁用不重试），advise 使用 `--cwd <已核验项目根> --mode plan --brief <脱敏提示>`，Rust 后端超时上限为 1800 秒。退出 11、3、4 分别映射为 `REDACTION_BLOCKED`、`ADVISOR_NEEDS_INTERACTION`、`DEADLINE_EXCEEDED`，其他非零退出返回 `COMPANION_UNAVAILABLE`。

#### t3_hub 只读 MCP

新会话可调用一次 `companion_project_brief({})`，包括 `--memory-only` 模式。所有参数（含 projectRoot、path、projectId）均拒绝。工具只验证进程已绑定的 ProjectBinding，使用启动时从相同项目投影核验的唯一 ID，不读写正式 Memory，不启动外援，不刷新或创建交接本。

返回 `{ok:true,available,projectId,markdown,brief}`。未绑定或绑定失效返回 `{ok:false,error:"project_not_bound"}`。缺文件或已绑定路径没有唯一投影 ID 时，available 为 false、markdown 为空、brief 为 null。损坏或符号链接文件返回 `brief_unavailable`。
