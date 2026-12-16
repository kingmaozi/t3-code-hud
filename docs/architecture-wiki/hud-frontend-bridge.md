# HUD Frontend & Electron/CDP Bridge Architecture

- **TypeScript Source**: `hud-ui/src/renderer/` & `hud-ui/src/drawer/`
- **Build & Drift Contract**: `hud-ui/build.mjs` → `src/renderer-ui.js` & `src/hub-drawer-ui.js`（CI 与提交前必过 `pnpm --dir hud-ui run check && npm run check:drift`）
- **Host / Bridge CJS**: `src/hud-cdp-host.cjs`, `src/hub-bridge.cjs`, `src/rust-daemon-bridge.cjs`, `src/bootstrap.cjs`

## 1. 宿主注入与零重启热重载
- 通过 `hud-cdp-host.cjs` 挂载到运行中的 T3 Code 桌面窗口；`~/.t3/bin/t3-hud reload` 负责热注入更新后的 `renderer-base.js`（源 `src/renderer-ui.js`）与 `hub-drawer-ui.js`，**不重启 T3 Code 主进程**。
- `hub-bridge.cjs` + `rust-daemon-bridge.cjs` 除代理 `/hub-rpc` 外，流式代理 `GET /events` SSE 并在 `/reload` 或上游异常时双向清理上下游连接。

## 2. Renderer 核心模块 (`hud-ui/src/renderer/`)
- **SSE 与帧预算** (`sse-events.ts`, `speed-streamer.ts`, `index.ts`)：前端通过 `fetch + ReadableStream` 消费 `/events`（内存注入 token，不暴露 URL），MutationObserver 经 `rAF` 节流合并；`isHiddenStreamNode` 使用 `checkVisibility` + `WeakMap` 记忆化。
- **WebSocket 远端 RPC (`ws-rpc.ts`, v8)**：跟踪 T3 Connect WebSocket 连接支撑远端计划/遥测/Git RPC；热重载升级时同步承接旧版释放的已打开 socket（零 Ping 连续性），最终 `dispose` 严格还原原生 `WebSocket` 与 `WebSocket.prototype.send`，并保留存活旧外部传输回退。
- **顶部额度环** (`quota-compute.ts`, `quota-popover.ts`, `quota-external.ts`, `styles-core.ts`)：
  - 存在月额度时渲染 **3 圈同心环**（外月 / 中周 / 内短窗），无月额度保持 2 圈/1 圈。
  - **仅实际运行/消耗中平台**（`data-hud-quota-running="true"`）激活：**仅最外圈加粗**（`.quota-outer-arc`）、磨玻璃框与呼吸动效（尊重 `prefers-reduced-motion`）；空闲环保持无框细环静止。
  - 运行态归属铁律：子代理绝不回退套用空闲主模型 `activeModelRaw`；Fiber 提取完整读取 `modelSelection.{provider,instanceId,providerInstanceId,driver}`；未知空 `environmentId` fail-closed 不放开跨环境扫描。

## 3. Drawer 与右侧栏 (`hud-ui/src/drawer/`)
- **跨隧道「工作状态」** (`work-status.ts`, `styles.ts`)：挂载在右侧栏原交付物槽位（无外边距、无嵌套边框，与上方原生块齐平），聚合所有已连接本机 + 远端顶层会话（`失败 > 等待中 > 工作中 > 已完成未读`），并对运行中与等待中会话提供秒级实时计时。
  - 采样铁律：仅读 React 已提交树，合并线程数组、单个 `memoizedProps.thread` 与已渲染侧栏 DOM 行按 `environmentId:id` 去重；未读读 `latestRun.completedAt`，运行态复用 `isOwnRunning`。
- **当前会话计划胶囊** (`plan-board.ts`, `plan-layout.ts`)：仅展示当前主会话计划，严格跟随当前 Connect 环境，远端不回退本地。
- **设置面板与更新器** (`settings-panel.ts`, `hud-updater.ts`)：桌面端单色契约（禁止字面量 `#2563eb`，`tests/hub-v3-frontend-contract-xss.test.cjs` 守护），支持 R2 签名热更与状态广播。
