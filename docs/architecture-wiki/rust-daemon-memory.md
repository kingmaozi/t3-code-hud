# Rust Daemon, Control & Memory Architecture

- **Crates** (`rust/crates/`): `t3-core`, `t3-protocol`, `t3-memory`, `t3-mcp`, `t3-telemetry`, `t3-control`, `t3-plugin-host`, `t3-daemon`, `t3-cli`
- **Entrypoints**: `rust/crates/t3-cli/src/main.rs`, `rust/crates/t3-daemon/src/daemon.rs`, `rust/crates/t3-daemon/src/router.rs`, `rust/crates/t3-memory/src/schema/migration.rs`
- **Embed Service**: `src/embed-server.py`

## 1. Daemon (`t3-daemon`) 与并发模型
- **传输面**：本地回环 HTTP（`http_server.rs`：校验 `Origin` 白名单与常量时间 `X-T3-Hud-Token`，强制 `trusted_local_admin = false`）与 UDS（`uds_server.rs`：绑定 `umask 0077` 并校验 `0600` 权限）。
- **连接隔离**：HTTP 16 槽、SSE 8 槽、UDS 16 槽分离计数，满池拒绝带 100ms 写入超时，避免慢客户端阻塞 accept 线程。
- **EventBus SSE** (`event_bus.rs`)：支持 256 条有界回放、`Last-Event-ID` 断线补发、溢出 `resync` 与优雅 shutdown 唤醒。
- **重 I/O 池与 Deadline** (`router.rs`)：重 I/O RPC 独立限制 6 路并发，超限快速返回 `BUSY` 并计入 `heavyRpcRejected`；Git 图谱等重操作透传 RPC deadline。

## 2. Control & Telemetry (`t3-control`, `t3-telemetry`)
- **配额聚合** (`t3-control/src/quota/aggregator.rs`)：常规与手动刷新均并行拉取，带环境隔离键的 singleflight 合并、独立等待超时与迟到更新广播；AGY 非超时 fail-closed 状态不得误归类为 `DEADLINE_EXCEEDED`。
- **更新器** (`t3-control`)：默认走 R2 签名 `stable` 频道（Ed25519 验签）；未签名 GitHub 更新仅限显式配置空 `updateFeedUrl` 与 `allowUnsignedGithub: true` 的手动操作。
- **共享遥测聚合** (`t3-telemetry`)：由 `SharedTelemetryAggregator` 复用采集与缓存，避免每个 RPC 重复全量扫描日志。

## 3. Memory Vault (`t3-memory`, `t3-mcp`) & Embedding (`src/embed-server.py`)
- **严格项目隔离**：所有读、写、ID 变更、Markdown 同步与向量统计均要求已确认的 `projectRoot`；严禁读写 legacy 全局记忆或猜测最近项目；linked worktree 仅共享 `shared` 记录，`worktree` 私有记录隔离。
- **Schema v3 (`engineering_version = 3`)** (`rust/crates/t3-memory/src/schema/migration.rs`, `rust/crates/t3-memory/src/vault/knowledge.rs`)：
  - 收敛至单一 `STRICT` `records` 表；迁移前强制落盘 `VACUUM INTO` 物理备份回执；保留只读 `memories` 兼容视图与 `memories_pre_records` 备份表。
  - 生命周期支持 `active` / `superseded` / `retired`、`evidenceState`（`verified` / `drifted` / `unverified`）、`anchors`（`path` / `symbol` / `commit` / `testRef`）与 `memory_rollback` 版本回滚。
- **嵌入调度** (`src/embed-server.py`)：在线单条/query 优先队列 + 后台批量分片让行（连跑 4 轮高优后防饿死推进 1 片）+ 动态微批（上限 8 条、默认 6ms 聚合窗）+ 断连取消与热切换隔离；RSS 熔断读取实时 RSS（macOS `mach_task_basic_info` / Linux `/proc/self/statm`），禁用单调峰值 `ru_maxrss`。
