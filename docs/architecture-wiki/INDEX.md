# T3 Hub Architecture Wiki

- **Baseline**: `v1.6.3` (`08e6e60`, `2026-12-16`)
- **Primary Stack**: Rust workspace (`rust/crates/*`, single binary `t3-hub`), TypeScript UI (`hud-ui/src/` → esbuild bundles `src/renderer-ui.js` & `src/hub-drawer-ui.js`), minimal Node CJS Electron/CDP bridge (`src/*.cjs`), local Python embedding server (`src/embed-server.py`).
- **Source of Truth**: 本目录随 Git 分支演进；冲突时一律以源码与测试为准。细粒度踩坑与契约见 T3 Memory Vault（`memory_search`）。

## 子系统地图

| 子系统 | 源码根目录 | 核心职责 | 详细文档 |
|---|---|---|---|
| **Rust Daemon & Control** | `rust/crates/t3-daemon/`, `rust/crates/t3-control/`, `rust/crates/t3-cli/` | HTTP/UDS 守护进程、EventBus SSE 广播、并发单飞配额与 Git/遥测聚合、签名热更新 | [rust-daemon-memory.md](./rust-daemon-memory.md) |
| **Rust Memory & MCP** | `rust/crates/t3-memory/`, `rust/crates/t3-mcp/`, `src/embed-server.py` | 项目隔离 STRICT `records` SQLite 记忆库、混合向量/词法检索、stdio MCP、优先级微批嵌入服务 | [rust-daemon-memory.md](./rust-daemon-memory.md) |
| **HUD Frontend & Bridge** | `hud-ui/src/renderer/`, `hud-ui/src/drawer/`, `src/hub-bridge.cjs`, `src/hud-cdp-host.cjs` | Electron CDP 注入与热重载、SSE 代理桥、顶部 3 圈呼吸额度环、右侧栏跨隧道「工作状态」、当前会话计划胶囊 | [hud-frontend-bridge.md](./hud-frontend-bridge.md) |
| **Retired Architectures** | — | 已彻底退役/禁止复活的模块、RPC 与表结构清单 | [RETIRED.md](./RETIRED.md) |

## 端到端主链路

```mermaid
flowchart LR
  T3["T3 Code Renderer (HUD)"] -->|POST /hub-rpc & GET /events SSE| Bridge["src/hub-bridge.cjs + rust-daemon-bridge.cjs"]
  Bridge -->|HTTP / UDS| Daemon["t3-hub daemon (Rust)"]
  Daemon --> Control["t3-control (Quotas / Git / Updater)"]
  Daemon --> Telemetry["t3-telemetry (Shared Aggregator)"]
  Daemon --> Memory["t3-memory (SQLite STRICT records)"]
  Memory -->|Loopback HTTP| Embed["src/embed-server.py (Priority Micro-Batch)"]
  Agent["Coding Agents (MCP stdio)"] -->|t3_hub MCP| MCP["t3-mcp -> t3-memory"]
```

## 关键验证入口

- Rust 全仓：`cargo fmt --manifest-path rust/Cargo.toml --check && cargo clippy --manifest-path rust/Cargo.toml --workspace --all-targets -- -D warnings && cargo test --manifest-path rust/Cargo.toml --workspace`
- 前端类型/检查/打包与零漂移：`pnpm --dir hud-ui run check && npm run check:drift`
- Node 契约与回归：`npm run test:node`
- Python 嵌入调度回归：`npm run check:python && python3 -m unittest rust/crates/t3-memory/tests/test_embed_identity.py`
