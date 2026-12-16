# Retired Architectures & Removed Modules

> 以下模块、RPC、UI 与存储结构已在现行架构中彻底退役。在旧记忆、旧聊天或历史文档中遇到时，**严禁按旧方案续写或重新引入**。

| 已退役模块 / 方案 | 退役阶段 | 现行替代方案 | 源码现状 |
|---|---|---|---|
| **AGY 下一条提示词预测**（`prompt_suggest*`、`prompt-suggestion.ts`、`promptSuggestion:*` RPC） | `v1.6.2` | 已彻底下线（热重载自动清理 `#t3-hud-prompt-ghost`） | `rust/crates/t3-daemon/src/prompt_suggest*` 与 `hud-ui/src/renderer/prompt-suggestion.ts` 已删除，`promptSuggestion:*` 返回 `UNKNOWN_ACTION` |
| **右侧栏旧「交付物」面板**（`artifact-dock.ts`、`#t3-hub-artifact-dock`） | `v1.6.2` | 右侧栏跨隧道「工作状态」面板 `hud-ui/src/drawer/work-status.ts`（`#t3-hub-work-status`） | `hud-ui/src/drawer/artifact-dock.ts` 已删除，热重载自动清理旧节点 |
| **AutoDream 调度器与模型自动运行**（`src/memory-vault.cjs`、`runDreamAgentCli`） | 轻量化重构 | 自动 Dream 禁用；`memory:dream:run` 被 `DREAM_DISABLED` 拒绝 | `src/memory-vault.cjs` 及前端 Dream 控制页已删除 |
| **旧 Hub 多标签管理页**（v2 7-Tab、host settings / skills / MCP Router `mcpModes` / Hook 列表 / `plugins:setScope` / 悬浮侧边手柄） | 轻量化重构 | 顶栏精简记忆入口 + 轻量三页设置（`general` / `resources` / `plugins`）+ T3 原生路由 | 旧管理页、JS `toggleServerForAgent`/`listHooks`/`listMcpServers` 已删除 |
| **旧 Hub 自管多代理编排路由** | 轻量化重构 | T3 原生路由与全局规则 | Hub 不再管理宿主编排配置 |
| **Memory v2 多表可写 `memories` 主表** | `M2-B` (`84e26d0`) | 单一 STRICT `records` 表（`engineering_version=3`、lexical v4、迁移前 `VACUUM INTO` 回执） | `memories` 仅保留为只读兼容视图，严禁作为可写主表 |
| **独立 Node Daemon 主路径** | Rust 单轨化 | 单一 Rust 二进制 `t3-hub`（`rust/crates/*`） | 仅保留轻量 Electron/CDP CJS 桥 `src/*.cjs` |
| **移动端 / 窄屏抽屉布局（390px 等）** | 桌面端交付约束 | 仅交付 macOS 桌面端布局 | 禁止引入移动端断点或设备模拟残留 |
