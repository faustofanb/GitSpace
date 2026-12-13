# GitSpace

基于 **[GitComet](https://github.com/Auto-Explore/GitComet)（Rust + GPUI）** 构建的个人专用多仓聚合 Git 客户端与本地 MCP 服务，面向 **多项目 × 多仓 × 多工作树 × 海量需求分支 × AI 大代码量人工审阅** 场景。

## 核心特性

- **多仓聚合与全局快速切换**：自动发现同级聚合工作区（支持 `praxis.toml` 与普通多仓目录），标题栏、`⌥⌘W` 快捷键、底部状态栏、侧边栏与原生访达目录选择器随时 1 键切换。
- **智能跨仓代码审阅（AI Review）**：
  - 按 Praxis 需求项 / 工作树目录 / 分支规则聚合跨仓改动（规则可配置）。
  - 左侧支持 **树形目录结构 + 压缩空目录平展显示**（类似 IDEA / VS Code）、树形/平铺切换、展开/折叠全部与目录右键批量标记已审。
  - 复用 GitComet 原生 `DiffPane`（Tree-sitter 语法高亮 + Difftastic 结构化对比 + 行内批注框），选中任意代码行自动展示提交人、提交时间与提交说明。
- **Fork / IDEA 风格 Git 管理与历史条件筛选**：
  - 仓库总览、分支置顶与条件显隐、前缀分组、工作树锁/修剪/清理、标签/远端管理、跨仓多条件提交搜索与发布状态矩阵。
  - 原生提交历史图内置条件筛选条（时间范围、仅我提交、合并提交过滤、路径与提交信息检索）。
- **代码图谱（CodeGraph）与本地 MCP（30 工具）**：
  - 多仓增量 SQLite 代码图谱索引（Java / Spring / MyBatis / Vue / TS / UniApp / SQL Flyway），自动打通前后端 REST 契约与 SQL 表关系。
  - 提供 30 个只读/审阅/快照/图谱 MCP 工具、4 个 Prompt 与 5 个 Resource；**硬安全边界禁止 `git commit` / `push` / `reset --hard` / 丢弃改动**。
- **AI 影子树轮次时间线**：基于隔离 `GIT_INDEX_FILE` + `git write-tree` 记录每轮 AI 增量 Diff 与安全单轮回滚，零污染 `HEAD` 与真实暂存区。
- **全中文界面与原创 macOS 图标**：全套中文化配置中心、本机外部编辑器/软件选择与原创蓝宝石棱镜星图 `.icns` / `.app` 打包脚本。

## 架构组成

| Crate / 目录 | 职责 |
|---|---|
| `crates/gitspace-workspace` | 解析 `praxis.toml` 与多仓配置；跨仓 `REQ` 工作树聚合；三层分支治理；Fork/IDEA 风格仓库/分支/工作树/标签/远端管理；安全清理 |
| `crates/gitspace-codegraph` | 多仓增量 SQLite 代码知识图谱索引与符号/调用链/REST/SQL 影响分析 |
| `crates/gitspace-turns` | AI 每轮修改影子树快照引擎（隔离索引、增量 Diff、安全单轮回滚） |
| `crates/gitspace-review` | 跨仓 `REQ` 聚合 Diff、风险分级与静态体检、已审指纹持久化、行间批注与 AI 交接包导出 |
| `crates/gitspace-mcp` | 本地 MCP JSON-RPC 2.0（stdio）服务端（30 安全工具 / 4 Prompts / 5 Resources） |
| `crates/gitspace-ext` | 基于 `gitcomet-extension-api` 的编译期 GPUI 扩展（智能审阅、聚合工作台、树形目录、快捷切换工作区、配置中心、原创品牌资产） |
| `crates/gitspace-app` | macOS 原生桌面可执行文件 `gitspace`（同二进制支持 `gitspace mcp` 子命令） |
| `patches/` | 针对上游 GitComet 固定提交的精简定制补丁（全中文界面、历史图条件筛选条、选中行提交追溯条） |

## 快速开始

### 1. 初始化上游 GitComet 并应用补丁

```bash
chmod +x scripts/*.sh
./scripts/setup-upstream.sh
```

### 2. 运行单元测试

```bash
cargo test --workspace
```

### 3. 构建、打包与启动 macOS 桌面客户端

```bash
./scripts/build-desktop.sh debug        # 或 release
./scripts/package-macos-app.sh debug    # 生成 dist/GitSpace.app
./scripts/run-desktop.sh /path/to/your/workspace
```

### 4. 接入本地 MCP（DSH / Codex / Claude Code / Antigravity）

```json
{
  "mcpServers": {
    "gitspace": {
      "command": "/path/to/GitSpace/scripts/run-mcp.sh",
      "env": {
        "GITSPACE_WORKSPACE_ROOT": "/path/to/your/workspaces"
      }
    }
  }
}
```

GUI 与 MCP 默认共用 `~/Library/Application Support/GitSpace/gitspace.db`（亦可通过 `GITSPACE_DB_PATH` 指定）。

## 许可协议

遵循与上游 [GitComet](https://github.com/Auto-Explore/GitComet) 一致的 **AGPL-3.0-only** 协议。
