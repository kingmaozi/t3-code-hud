# t3-companion · V3 接口

从 crate 根导入类型。下文的 `Result<T>` 是 `std::result::Result<T, t3_companion::Error>`，`Path` 来自 `std::path`，`Value` 来自 `serde_json`。生命周期观察器位于 `t3_companion::sync::Lifecycle`。

## 数据边界

- 宿主验证项目路径、slug、环境、工作树、线程和用户操作。按项目打开 Store，按四维 ScopeKey 分隔数据和 SessionVault。仅环境 ID 为 `local` 时允许读本机投影。不要把模型提供的 actor、路径或 scope 作为身份依据。
- `Incoming` 只供可信宿主写入。正文与附件文件名会先通过脱敏。直接写入如返回 `Error::Blocked`，或同步报告的 `blocked > 0`，必须跳过本轮外发。内存中的原值和随机 HMAC 密钥随会话对象销毁，不可依赖跨进程还原。外部 diff 须先经过当前会话的 redact 再拼入提示。
- 写入和撤销使用宿主原始消息 ID。空白 ID 无效，超过 512 字节、字符不合规、命中敏感规则或以 `cid_` 开头时，内部 ID 为 `cid_` 加 SHA-256 前 32 个十六进制字符。摘要输入依次为规范化四维作用域、一个零字节、原始 ID。证据查询和引用一律使用返回的内部 ID。含映射 ID 的流式消息收尾时重读本线程投影。首次打开旧镜像只清同步游标，保留台账、遗忘规则和习惯，下一次同步重新分类。
- 消息区分 `human`、`main_assistant`、`subagent_callback`、`companion_auto` 与 `system`。监控通知和委派回报归入回调。旧 `AgentCallback` 按角色兼容读取。投影可关联 run 时排除 rolled_back、queued、cancelled 和 canceled 轮次。
- 远端投影使用正整数 `sequence`、`threadId`、`messages`，可附 `environmentId/projectId/worktreeId`。仅 `full: true` 表示缺席即删除。消息含 `messageId/role/text/createdAt`，可附 `version/streaming/createdBy/delegatedCompletion/attachments`，删除用 `deleted: true`。时间为 ISO 时间戳或正整数毫秒。状态使用 `waitingUser/interrupted/running/activeSubagent`。每次 observe 必须传入新同步结果及已核查到的事件序号，不能用台账 revision 代替序号。
- `source_span` 是脱敏正文的 UTF-8 字节半开区间。分析不再自动提取或写入 claims。confirm 仅供宿主收到明确用户确认后调用。证据依赖使用 claim ID。Prompt 预算按 Unicode 字符数计算，ConstraintOverflow 必须停止自动判断。Precheck 的序列化结果上限是 400 字节。around 的 offset 与 max_bytes 仅计算正文，M2 还需校验完整响应大小。
- 叶节点按 16 次人类发话组装，每 6 个节点合并一层。对 pending 返回的节点只填 summary_text，保持其余字段不变。expand 校验按序序列化的 Message 数组 SHA-256，返回脱敏后的逐字记录。
- `PRESETS: [ModelPreset; 5]`，默认 `CompanionModelConfig::default()` 选择 Muse Code 的 muse-ember-1.1、max，所有预设禁用 API Key 回退。M2 负责执行路由、费用和 MCP 隔离策略。小人不读写 Memory Vault。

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

**作用域 S** 为本地 `{threadId:string,environmentId?:string,projectId?:string,projectRoot?:string,worktreeId?:string,projectSlug?:string}`。环境 ID 提供时用实际 Connect ID。网关核对本机投影和工作树，重写内部身份和投影库路径。远端 S 必须给 `{environmentId,projectId,worktreeId,threadId}` 四个非空字符串，不传本地路径，依赖投影的操作须先上报投影。远端永远不读本机消息、Git 或 Memory。所有客户端提供的 `memoryEnabled` 都由主进程覆盖。表中 S + 对象表示合并到同一层。

| action | payload | 成功结果（省略 ok） |
| --- | --- | --- |
| `companion:status` | `{}` | `{pid,backend,modelId,route,memoryEnabled,protocolVersion:3,schemaVersion:3,features:{privateMemory:true,grill:true,executionPermit:true}}` |
| `companion:models:list` | `{}` | `{models:[{backend,modelId,effort,default:boolean}]}`，11 个预设，独立于 M1 的 5 个回放预设 |
| `companion:config:get` | `{}` | `{config:Settings}` |
| `companion:config:set` | `{config:Partial<Settings>}` | `{config:Settings}`，redaction、supervision 和 advisor 按字段合并，数组整体替换，切换底座同时传对应 modelId |
| `companion:redaction:test` | `{text:string}` | `{outcome:{Masked:{text,kinds:string[]}}}` 或 `{outcome:{Blocked:{kinds:string[]}}}`，独立临时会话 |
| `companion:probe` | S | `{elapsedMs,usage,route}`，一次固定合成请求，仅用户明确试跑时调用 |
| `companion:thread:state` | S | `{protocolVersion:3,sessionRevision,generation,modelOverride,workingState,lockedConstraints,tabSuggestion,strategySummary,grill,pendingL2,authGeneration,sync:SyncReport|null,analyzedThrough,revision,supervising,rounds,muted,workspaceSummary,advisorHint:null,observations:ObservationRecord[],ctoMode,lastMessageAtMs}`，sync.sequence 是已提交的同步序号，analyzedThrough 初始为 0，仅有效 verdict 或空输入 director 巡检推进，证据不足时保持原值。`workingState` 返回当前会话工作态 5 个自由文本字段（`goal/decisions/constraints/openQuestion/nextStep`），`lockedConstraints` 返回宿主锁定红线列表，二者均经当前作用域 `SessionVault` 字段级脱敏清洗（不改写 `message_id`/`version`/`content_hash` 等技术字段，本地活会话仅恢复允许展示的业务词，绝不泄露密钥/PII）。`tabSuggestion` 为 `{sequence:number,text:string}|null`，仅当持久化内部建议存在、非空、`last_sequence == sync.sequence` 且 `sync.state` 不为 `running`/`waiting_user` 时返回，绝不污染 `observations` 且永不注入 L2 执行上下文。`advisorHint` 因旧自动雷达退役恒为 `null`；`observations` 返回当前作用域非内部观察记录（按 `last_sequence DESC` 排序，供第 3 层零红点记忆本展示）。ctoMode 为本地项目模式，远端为 null。lastMessageAtMs 为当前作用域未删除且已结束流式传输消息的最大创建时间（由复合索引 `idx_companion_messages_scope_created` 覆盖寻址），缺省为 null |
| `companion:thread:reportRemoteProjection` | S + `{projection:{threadId,sequence,messages,full?,waitingUser?,interrupted?,running?,activeSubagent?}}` | 同 thread:state，消息及删除语义见 M1；同步时在 `BEGIN IMMEDIATE` 事务内核对 `pendingAttempt`（`claimed|sent_unknown|confirmed`），匹配 L2 摘要的回流用户消息强制标记为 `Actor::CompanionAuto`，不重置 `sentRounds` |
| `companion:analyze` | S + `{protocolVersion?:3,requestId?:string,intent?:string,baseRevision?:number,mode?,text?,diffs?,automatic?:boolean}` | `{analysis:Final,executionDraft:string|null,supervision:AdjudicationOutcome|null,sessionRevision,revision,rounds,grill,replayed?}`。默认 verdict。可选 director、ask、translate_question、rewrite_prompt、predict_next。`intent` 允许省略或 `"btw" \| "grill" \| "armory:first" \| "armory:100x" \| "armory:cut50" \| "armory:hunt" \| "armory:redteam" \| "armory:immune"` 等合法 id（兵器库仅限人工模式，绝不进 L2）。`executionDraft` 仅由 Rust 服务端按 3 个白名单 `execution_intent` 确定性渲染（与前端 `l2-permit.ts` 逐字节一致），模型绝不允许自吐 `execution_draft`。`supervision` 为 Rust 阶段 3 防误报 7 症状裁决与里程碑大招轻推结果（L2 执行模式为 `null`）。人工请求在历史保留期内按作用域和 requestId 重放，不重复推理或写入。baseRevision 校验会话版本 |
| `companion:rewrite` | S + `{text:string,requestId?,baseRevision?,protocolVersion?:3,diffs?}` | 同 analyze，强制 rewrite_prompt |
| `companion:tab:predict` | S | `{cached?:boolean,pending?:boolean,stale?:boolean,skipped?:string,tabSuggestion:{sequence:number,text:string}\|null}`。极速双轨 Tab 预测通道（独立单飞槽，45s RPC 截止时间，Muse 用 `effort="minimal"` + `--no-session-log`，Claude/Codex 用 `effort="low"` 与极简单字段 Schema）：不要求 `supervising`，跳过 `muted`/`running`/`waiting_user`，命中同序缓存 0 LLM 返回 `cached:true`，同序并发去重返回 `pending:true`；`companion:cancel` 与 `supervise:stop` 不中断在途预测，落盘后切回由 `thread:state` 0ms 读回；仅在新 `sequence`、`chat:clear`、`dismissTabSuggestion`、安全/脱敏策略收紧或加入 `mutedThreads` 时取消，绝不写 `executionDraft` 或推进 `analyzedThrough` |
| `companion:chat:history` | S + `{limit?:integer,allThreads?:boolean}` | `{turns:ChatTurn[],total:number}`。默认 40 条，限制在 1～100 条，取最新记录按 id 升序返回，total 是截取前的总条数。默认仅当前会话。仅本机允许 `allThreads:true` 查看同项目所有会话，远端请求该选项返回 `INVALID_PARAMS` |
| `companion:chat:clear` | S | `{cleared:number}`。仅删除当前会话的助手聊天记录，返回删除条数。推进 generation，保留锁定约束、工作态、发送计数、模型和主聊天镜像 |
| `companion:cancel` | S | `{cancelled:true}`，同作用域在途和排队调用失效 |
| `companion:ledger:list` | S | `{revision:number,claims:Claim[]}` |
| `companion:ledger:confirm` | S + `{baseRevision:number,id:string}` | `{revision}`，仅在用户明确确认后调用，不写交接本 |
| `companion:ledger:forget` | S + `{id:string}` 或 `{term:string}` | `{revision}`，撤销指定条目及依赖，或添加遗忘规则 |
| `companion:evidence:read` | S + `{messageId,around?:number,offset?:number}` 或 S + `{nodeId}` | `{messages:Message[],truncated:boolean}`，around 上限 5，offset 按 UTF-8 字节计 |
| `companion:redaction:stats` | S | `{messages:number,blocked:number}`，当前镜像消息数和阻断版本数 |
| `companion:supervise:start` | S + `{level?:"l1"\|"l2",auto?:boolean}` | `{supervising,supervisionLevel:"off"\|"l1"\|"l2",manualStopped:boolean,sessionRevision,authGeneration,maxRounds,l2AutoSendExperimental}`，省略 `level` 故障闭合默认 `"l1"`；`level:"l2"` 须全局 `l2AutoSendExperimental:true`；`auto:true` 遇持久化 `manualStopped:true` 拒启保持 `"off"`；仅等级变化时同事务推进版本号，`auto:false` 清除 `manualStopped` |
| `companion:supervise:stop` | S + `{level?:"l1"\|"l2",auto?:boolean}` | `{supervising,supervisionLevel:"off"\|"l1"\|"l2",manualStopped:boolean,sessionRevision,authGeneration,maxRounds,l2AutoSendExperimental}`，`level:"l1"` 对当前 `"l2"` 槽位完整 no-op（不取消在途任务/顾问、不降级）；`auto:false` 同事务置 `manualStopped:true`，`auto:true` 释放槽位不改 `manualStopped`。保留已确认发送计数 |
| `companion:strategy:get` | S | `{revision,mode,items,preferences,ephemeral}`，本地按项目共享，远端按会话留在内存 |
| `companion:strategy:apply` | S + `{baseRevision,op,...}` | 更新后返回战略卡。packHandoff 只返回 `{revision,handoffPackage}` |
| `companion:session:apply` | S + `{baseRevision,op,...}` | `{sessionRevision,modelOverride,pendingL2,rounds,grill}` |
| `companion:grill:apply` | S + `{baseRevision,op,grillRevision?,projectBaseRevision?,reframe?,question?,decision?,spec?,value?,questionId?,choiceId?,label?,customText?,approvalId?,approvedSpecDigest?}` | 非拍板操作返回同 `session:apply`（含规范化 `grill`）；`approve` 返回 `{idempotentReplay,sessionRevision,approvedRevision,approvedSpecDigest,approvalId,handoffPackage,grill,strategyCard}` |

### 版本和权限

四个新操作均在本机处理，无模型调用。战略卡使用卡片 revision，会话和 Grill 共用 sessionRevision。过期写入返回 `REVISION_CONFLICT`。超限返回 `SIZE_LIMIT_EXCEEDED`，不裁剪红线。

- 战略卡 `add/update` 传 `item:{id?,kind,text}`，更新必须标明 id。kind 取 goal、redline、preference、spec。公开接口手动来源固定为 manual（拒绝外部传入 `grill_approved`），旧确认项为 legacy_confirmed，`grill_approved` 仅由服务端 `companion:grill:apply` `approve` 原子事务写入。整卡最多 64 KiB，单 spec 最多 16 KiB。remove 传 id，setMode 传 stable 或 active 的 mode，setPreferences 传 preferences 对象（严格校验 `sensitivity ∈ {"low","normal","high"}`、`tabLength ∈ {"short","medium","long"}`、`enabledSymptoms` 为合法 7 症状布尔映射，其余自定义字段经字段级脱敏且不破坏协议键名与布尔值），packHandoff 传明确选择的 ids 数组，输出经脱敏校验的大白话交底包，不升 revision、不落库、不进 L2。
- 会话 `setModelOverride` 传 modelId 或 modelOverride 对象，backend 和 effort 如提供必须与内置预设一致。clearModelOverride 恢复默认值。每次分析启动时冻结预设，切换不调用全局设置。addLockedConstraint 按 messageId 从宿主镜像读取已完成的人类原话，可同时校验 version 与 contentHash。持久化绑定原消息版本和摘要，模型不能覆盖或删除。`dismissTabSuggestion` 校验 `baseRevision` 并在 `BEGIN IMMEDIATE` 事务内清除当轮持久化的 `tabSuggestion`（支持按 `Esc` 跨刷新不再复活；`companion:chat:clear` 亦同步清除）。
- `claimL2Attempt` 需要 protocolVersion 为 3、attemptId、sourceSequence、authGeneration 和 64 位十六进制 draftDigest。须已开启监督及 L2、未静音、当前序号匹配且未达上限。reportL2Attempt 传 attemptId 和 state。claimed 可转 sent_unknown 或 confirmed，未知态仅能补确认，阻止并发发送。确认后才增加 rounds，启停监督推进授权代次，保留计数和占用记录。这些操作不发送消息。
- Grill 规范状态 `grill = {step, grillRevision, reframe, currentQuestion, decisions, spec, approvalId, approvedSpecDigest, approvedRevision, handoffPackage}`（向后兼容 Wave 1A 旧行自动补默认值），`step` 取 `idle | reframe | question | review | approved | package_ready`，`spec.digest` 由 Rust 对规范化 SPEC 内容确定性计算 SHA-256（绝不轻信外部摘要），单 SPEC 上限 16 KiB。
  - `companion:grill:apply` 在单事务 `BEGIN IMMEDIATE` 中支持 8 类操作：`start`（`idle|approved|package_ready` 启动）、`reframe`（目标降噪与词汇升维）、`askQuestion`（提问卡片）、`answer`（支持结构化决策与旧 `value` 字符串，校验可选 `grillRevision` 防双击）、`review`（写入结构化或旧 `value` 规格并计算摘要）、`back` / `editDecision`（退回 `question`，可选按 `questionId` 截断后续决策并强制清空 `spec`/`approvalId`/`approvedSpecDigest`/`handoffPackage` 作废旧摘要）、`approve`（优先校验超时重放幂等恢复：`approvalId` 与 `approvedSpecDigest` 匹配已落盘 `package_ready` 且 `baseRevision <= session.revision`、`projectBaseRevision <= card.revision` 时零写库零升版返回 `idempotentReplay: true` 与逐字一致的 `handoffPackage`；正常拍板严格校验 `baseRevision == session.revision`、`projectBaseRevision == card.revision`、可选 `grillRevision` 与 `approvedSpecDigest == spec.digest`，单事务原子写入 `companion_strategy` `source:"grill_approved"` 条目（校验 16 KiB 单条与 64 KiB 整卡上限，绝不静默丢红线）、零 LLM 确定性编译 `#3` `handoffPackage` 并推进 `step="package_ready"`）、`directFastAnswer` / `exit`（切回 `idle` 并清空活跃拍板态）。
  - 模型 `Final.grill` 仅允许键 `{action, reframe, question, spec}` 与 `action ∈ {"reframe","question","spec","direct_fast_answer"}`，解码器与状态机双重硬拒绝 `approve`/`approved`/`package_ready`、`approvalId`/`approvedSpecDigest`/`handoffPackage`/`digest` 等非法字段；人工私聊安全非批准跃迁随 `commit_analysis` 原子持久化，自动巡检与 L2 执行上下文绝不注入或修改 `grill`。

### 聊天历史

- `ChatTurn={id:number,threadId:string,role:"user"|"assistant",text:string,draftPrompt:string|null,verdict:string|null,decisionKind:string|null,refs:string[],createdAtMs:number}`。时间为 Unix 毫秒。用户消息的草稿和判断为 null，引用为空数组。
- 手动分析和改写成功且未取消时，按顺序保存非空用户输入和助手回复。先对全文脱敏，再按 UTF-8 字节截断，保留完整字符和脱敏占位符。用户正文和助手回复各限 16 KiB，草稿限 32 KiB。每个作用域保留最近 100 轮。本机使用项目 SQLite，远端仅在会话内存中保存，查询和清空无需投影。单会话读取仅在活会话内恢复允许显示的业务词，重开服务或跨会话查询均保留脱敏占位符，密钥始终不还原。
- `companion:chat:history` 单次 JSON 响应预算为 512 KiB，按业务词还原和 JSON 转义后的实际字节数计算。优先保留能放下的最新连续记录，按 id 升序返回。若最新一条就超限，仅裁剪本次返回的正文和草稿，不改写历史。`total` 始终为查询范围内截取前的真实总条数。
- 忽略客户端 history。人工提问从当前作用域读取最近 10 轮完整问答，按时间升序组装 chatHistory，序列化预算 32 KiB，保留首尾、UTF-8 字符和脱敏占位符。另加工作态 goal、decisions、constraints、openQuestion、nextStep，宿主锁定约束和战略卡。自动监工不读取原始私聊，不追加私聊。L2 执行上下文还排除工作态、私有战略卡和台账。
- prepare 在作用域锁内取快照，infer 不持有状态锁或写事务，commit 在 BEGIN IMMEDIATE 中重新核对会话版本、代次和战略卡版本并原子写入。每跳核对取消和投影序号。人工提问可抢占同作用域自动巡检，反向请求被拒。宿主切换作用域时须取消旧作用域。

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

- timeoutSecs 为每跳 1 至 90 秒，supervision.maxRounds 为 1 至 20，skin 取 muse-3d 或 claude-pixel。Muse 始终关闭 Contributor。配置写入 `<hub_dir>/companion/config.json`，权限 0600，原子替换，非安全设置保留会话和在途请求。脱敏策略变化或权限收紧时取消受影响的调用。
- 加载旧配置时，`supervision.maxRounds` 超过 20 的值仅在内存中降至 20，0 仍无效，保存时严格校验 1 至 20。
- secrets 必须为 true。kinds 按 EMAIL、PHONE、ID_CARD、BANK_CARD、PERSON_NAME、PRIVATE_IP 启停。customWords、allowWords、blockKinds 和 mutedThreads 均为字符串数组。customRules 最多 32 条，使用 `{"Prefix":{"prefix":"internal-","action":"Mask"}}` 或 `{"Regex":{"pattern":"ACME[0-9]+","action":"Block"}}`，action 为 Mask、Allow 或 Block。允许词不能放行硬密钥。仅 BIZ_TERM 可在最终 UI 恢复。
- `route={routeKind:"direct_meta_subscription"|"local_proxy"|"anthropic_direct"|"codex_cli",billingNote:string,baseUrl?:string|null,blockApiKeyFallback?:boolean}`。Claude 仅投影代理 origin，去掉路径、查询与片段。路由来自本机设置，不能代替服务商账单。
- `codex_cli` 使用本机 Codex 登录态。默认从子进程环境移除 `OPENAI_API_KEY` 和 `CODEX_API_KEY`，仅在 `blockApiKeyFallback=false` 时保留。CLI 在临时只读工作区运行，忽略用户配置与规则，禁用 Shell、应用、浏览器和网页搜索。提示仅通过 stdin 传入。JSONL 中仅允许 `agent_message` 和 `reasoning` 两类 item，只有已完成的前者可作答，其他类型或缺少类型均阻断。
- `SyncReport={sequence,changed,blocked,state}`。state 为 running、waiting_user、candidate_done、verifying、idle 或 interrupted。本机同步以 NULL 安全的 `event_type IS NOT 'thread.visit-recorded'` 过滤访问记录事件，`event_type` 为 `NULL` 的事件仍正常推进与同步。自动监督由宿主观察投影后以 `automatic:true` 发起。L1 预测和 L2 推理均不计发送次数。只有 confirmed 回执计数，启停、回显和同步均不清零。
- director 空输入做轮末巡检，非空输入讨论当前现场。ask 需要非空 text。远端缺少投影时允许纯文字 ask 和 rewrite，director、predict_next 需要文字或投影。
- V3 Final 使用 `schema_version:3`、verdict、text、refs、decision_kind 和空 requests。可选 `suggested_reply` 只供人工采纳。可选 `execution_intent` 仅在 V3 L2 核验中返回，允许 request_existing_verification、fill_missing_result 或 recheck_public_acceptance，不能与草稿或状态修改同出。旧 primary_action 不进入 L2。
- `decision_kind` 为 `fix_gap | verify_risk | correct_drift | ask_decision | propose_next_scope | ready_to_close`。模型返回 NeedRead 时该字段必须为 null。兼容旧 Final，由缺项、证据不足、等待用户、完成且有草稿、完成且无草稿分别推导为补漏、验证、拍板、下一步或收尾。
- working_delta 只允许工作态的五个字段。strategy_candidate、signal、grill 为可选提议；`signal.kind` 约束为 7 类合法症状（`redline_conflict | scope_bloat | missing_verification | repeat_mistake | root_cause_bypass | jargon_or_vague | active_explore`），并由 Rust 阶段 3 裁决器结合 `companion_strategy.mode`、`preferences`、`forgotten_rules`、`companion_observations` 与工作区 `testEvidence` 做防误报过滤、单轮最多 1 项筛选及按 `last_sequence` 幂等落库（同序号轮询零重复计数，跨轮次 `hit_count >= 2` 标注 `repeatEscalation: true` 并推荐 `#8` `armory:immune`）。`Final.grill` 仅允许非批准动作 `reframe | question | spec | direct_fast_answer` 且禁止携带拍板或摘要字段。`Final` 严禁模型输出 `execution_draft`。NeedRead 只允许请求，禁带写状态、执行意图、草稿或结论。非法枚举、伪造引用和字段冲突降级为 insufficient_evidence，清空可执行输出。
- `Message={seq,messageId,version,contentHash,role,actor,streaming,createdAtMs,redactedText,attachmentsMetaJson}`。 `Claim={id,scopeKey,kind,polarity,text,sourceMessageId,sourceVersion,sourceSpan:[start,end],sourceHash,actor,status,supersedesId,expiresAtMs,evidenceIds,revision}`。枚举均用 snake_case，scopeKey 为四维 ID 对象。模型只可提议基于可见人类原文的 claims，宿主补来源、哈希、权限和版本。
- 错误码包括 INVALID_PARAMS、PROJECT_MISMATCH、REVISION_CONFLICT、REDACTION_BLOCKED、CANCELLED、BUSY、DEADLINE_EXCEEDED、COMPANION_UNAVAILABLE。后者可在短暂退避后查询状态，避免自动重放模型调用。

### 进程和 Zero-MCP

`t3-hub companiond --socket <absolute-path> [--hub-dir <absolute-path>] [--watch-pid <positive-pid>] [--ready-json]`。就绪行 `{ok:true,pid,socket,socketPath}`。主守护进程按需启动，UDS 权限 0600，单连接单 JSON 行，上限 1 MiB。内部请求 `{id,action,payload}`，响应 `{id,result}`。前端必须走主守护进程，不能直连此内部端点。

首跳根据用途选择私有层。摘要节点保留目标、纠正、未决问题和结果。独立读取最近 10 条人类发言、6 条主助手回复和 6 条回调，分别放入 `humanTimeline`、`mainReplies`、`subagentSummaries`。人类发言每条最多 2048 字节，主回复最近两条各 8192 字节，其余各 2048 字节，均保留首尾。回调每条最多 400 字节。`liveStreamingPreview` 仅显示正在生成的主回复末尾最多 1024 字节，不可引用。另附工作区、回忆指针、摘要根和 diff 清单。

累计截止预算 175 秒，最多调用四跳，收到 Final 立即结束。前三跳各可请求一次 `{"schema_version":3,"type":"NeedRead","requests":[...]}`，请求数组含 1 至 4 项。第四跳继续要求回读时降级为证据不足，不启动 MCP。

### M5 本地工作区

仅 `environmentId == "local"` 且宿主核验的 `projectRoot` 是无符号链接的现存绝对目录时启用。远端的 `workspaceSummary` 为 `null`，不采集本机项目、计划、Git、Memory 或投影库。远端投影和台账仅保存在当前队列内存中，队列回收或进程退出后须重新上报完整投影。

- `companion:thread:state` 返回 `workspaceSummary: {branch:string|null,headShort:string|null,dirtyFiles:number,planTitle:string|null,planCompleted:number,planTotal:number,siblingThreads:number}|null`。dirtyFiles 统计通过路径过滤的改动，包含未跟踪文件。状态查询不生成 diff 正文。无 Git 时分支和提交为 null。
- `companion:analyze` 和 `companion:rewrite` 的首跳 `workspace` 包含两层、最多 80 项的 tree，合计最多 4096 字节的 docs 摘录，git（最多 60 条状态、8 条提交及 diffStat），plan（只取当前线程，最多 20 条 text/status，进度按完整清单统计），以及 siblingThreads（排除当前、归档、删除和其他项目，最近 8 条，仅 threadId/title/updatedAt/status）。计划来自 Hub task-plans，兄弟会话查询不访问消息表。
- `liveActivity` 仅按本线程索引读取最新运行状态、最近 8 个子代理和 10 条活动，缺列或缺索引时跳过对应数据。标题和活动标签分别限 160 和 120 字节，不传命令输出。`bloatSignals` 列出超过 500 行的改动文本文件（最多 8 个）、自动 diff 增删行数和架构 Wiki 文件名（最多 12 个）。`testEvidence` 报告 `{hasRecentTestTool:boolean,note:string}`，并明确工具列表缺失测试记录不能作为“未测试”的铁证。
- 自动 diff 仅含已跟踪改动，每文件最多 16 KiB，二进制或无效 UTF-8 以跳过标记表示。宿主 diffs 优先，同路径覆盖，合并最多 32 项。非 Git 项目仍可分析。所有工作区证据和回读均在本机通过当前会话脱敏，命中阻断即返回 REDACTION_BLOCKED。

| NeedRead 请求 | 范围 |
| --- | --- |
| `{op:"search_messages",query}` | 当前会话消息 |
| `{op:"read_message",id,around?,offset?}` | 已显示的消息 ID |
| `{op:"expand_node",id}` | 已显示的摘要节点 |
| `{op:"read_git_diff",path}` | 首跳 diff 清单内的相对路径，仅访问快照 |
| `{op:"read_project_file",path,offset?}` | 仅本机，常规 UTF-8 文本文件最多 2 MiB。先脱敏，再按 UTF-8 字节偏移读取，默认 0，上限 1 MiB |
| `{op:"list_project_dir",path?}` | 仅本机，省略或传空串列根目录。按字典序返回最多 60 个项目相对路径，目录带尾斜杠，传参时去掉尾斜杠 |

文件与目录路径按段校验，拒绝绝对路径、穿越、符号链接、敏感文件和构建目录。非法回读安全降级为 insufficient_evidence。回读按请求顺序返回 `{data:string,truncated:boolean}`，单段序列化不超过 4096 字节，每轮数组不超过 12288 字节，三轮累计最多 36 KiB。

### 私有迁移与本地诊断

本地数据库为 `<hub_dir>/companion/<key>/companion.sqlite`，key 是紧凑 JSON 数组 `["local",projectId]` 的 SHA-256。首次打开旧库先以 VACUUM INTO 生成同目录私有备份。原 PROJECT_BRIEF.json 按 SHA-256 原子归档，可从归档续迁。仅导入模式与 confirmedRules，损坏 JSON 不作为可信内容。旧消息按同作用域的相邻问答配对。事务完成才写 user_version=3，高于 3 时拒绝打开。四张 STRICT 表分别保存战略卡、会话、每作用域最多 128 条观察和最近 100 轮问答。

MCP 已退役 `companion_project_brief`。关闭 Memory 不停止 Companion。兼容查询只读未迁移的本地交接本，归档或迁移后返回空结果。下表带 S 的入口限本机。

| action | payload | 成功结果（省略 ok） |
| --- | --- | --- |
| `companion:brief:get` | S | `{brief,markdown}`，缺文件返回空交接本，不建目录 |
| `companion:brief:setMode/refresh/promote/dismiss` | S | 返回 `PROTOCOL_RETIRED`，不写盘 |
| `companion:advisor:status` | `{}` | `{available,enabled,autoEscalate,reason}`，分别报告 CLI 可用性与本地设置 |
| `companion:advisor:run` | S + `{question?,trigger?,automatic?:boolean}` | `{advice,brief,markdown}`，默认手动，诊断内容仅随请求返回。相同 S 的 `companion:cancel` 可中止进程 |

- `advice` 包含 `summary,driftDetected,memoryHygieneNeeded,nextSuggestion,draftPrompt`，后两项可空。建议和草稿只供展示，不触发写库或发送消息。
- `thread:state.advisorHint` 因 V3 Wave 4A 退役旧自动雷达恒为 `null`；传入 `automatic: true` 调用 `companion:advisor:run` 不触发任何模型调用或 CLI 探测，直接返回 `{ok:false,code:"PROTOCOL_RETIRED",retired:true,skipped:true,reason:"auto_advisor_retired"}`。显式手动调用 `companion:advisor:run { automatic: false }`（或省略 `automatic`）完整保留。
- 每个项目同时只运行一个总管，重复请求返回 `COMPANION_UNAVAILABLE`。调用总管期间，同一会话可继续分析、改写、读写台账和查询状态。取消、停止监督或收紧权限时丢弃受影响的在途结果。
- 手动调用记为 `manual`，须 `advisor.enabled=true`。成功后将项目轮次水位保存到私有观察表 `advisor_baseline`（`status='internal'`，不混入对外 `observations` 列表）。原自动雷达配置字段仅保留反序列化与校验兼容。
- 总管只读采集工作区快照、超过 500 行的改动文件，以及合计最多 8 KiB 的文档和 Wiki 清单、摘要。文档包括 AGENTS.md、中英文 README、docs/HANDOFF.md、架构 Wiki 的 INDEX.md 和最多 3 篇子文档。会话镜像提供最近 6 条已结束的人类和主 AI 发言与最多 10 条待确认原话，合计最多 4 KiB。全部证据经脱敏或阻断，不访问 Vault。
- 旧设置自动补默认值。cooldownMins 为 1–240，maxAutoPerThread 为 1–50，dirtyFilesThreshold 为 1–200，turnsHygieneThreshold 为 4–200，stalledTurnsThreshold 为 3–50，projectTurnsThreshold 为 6–500，projectSessionsThreshold 为 2–50。
- 唯一外援程序为 `~/.t3/bin/t3-gemini-review`，隔离测试可用绝对路径环境变量 `T3_GEMINI_REVIEW_BIN`。status 单次最多 2 秒（瞬时启动/超时失败重试 1 次，明确禁用不重试），advise 使用 `--cwd <已核验项目根> --mode plan --brief <脱敏提示>`，Rust 后端超时上限为 1800 秒。退出 11、3、4 分别映射为 `REDACTION_BLOCKED`、`ADVISOR_NEEDS_INTERACTION`、`DEADLINE_EXCEEDED`，其他非零退出返回 `COMPANION_UNAVAILABLE`。
