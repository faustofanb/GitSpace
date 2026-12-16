# GitSpace v2

基于 **[GitComet](https://github.com/Auto-Explore/GitComet)（Rust + GPUI）** 构建的本地优先、双层插件化 **多仓 AI 工程工作区与 Git 客户端**，面向 **多项目 × 多仓 × 多工作树 × 海量需求分支 × AI 大代码量人工审阅 × 知识库与代码图谱** 全链路研发场景。

## 代码索引与项目知识

当前代码索引、查调用和影响面分析统一用 **独立 CodeGraph**。使用 `codegraph` MCP 的 `codegraph_explore`，`projectPath` 指向当前工作树内的单个仓库。跨仓逐仓查询，源码复核接口与表。暂不使用 GitSpace 内置代码索引、派生系统画像或自动概览。详见 [代码索引选型](docs/代码索引选型.md)。

GitSpace 管理需求、工作树、审阅和项目知识。采用 [项目文档规范](docs/项目文档规范.md)，业务行为、跨模块契约或关键决策变化时维护一篇需求说明，长期规则按业务主题复用，文档全文检索与代码索引独立。

## 核心特性

### 1. AI 工作区（v2 四大核心模块，双层插件架构）
- **需求与工作树引擎（`gitspace.workflow`，平滑替代 Praxis）**：
  - 轻量本地 SQLite 账本（`~/.gitspace/workflow/<ws-id>-<hash>.db`），零仓库目录污染、彻底告别上百 MB 臃肿库；自动只读兼容并一键幂等导入历史 `.praxis/workspace.db`。
  - 防冲突自动生成 `REQ-YYYYMMDD-NNN` 需求号，支持跨仓勾选子仓 → 预览目录/分支/风险 → 一键同步模板、创建隔离工作树、复制 `local_files` 并执行初始化脚本，同时支持状态机与人工验收流转。
- **工作树与仓库终端 / 快捷命令执行**：
  - 内置 GitComet 原生 GPU 终端（Alacritty）+ 可配置外部终端（默认自动识别 `cmux` / `Terminal`，支持路径选择）。
  - 按子仓技术栈预置常用编译/启动命令（如 Java `mvn -B -T 4 clean install -DskipTests`、Web/UniApp `pnpm dev` / `pnpm build`），在「AI 工作区」提供内联命令执行栏与预设芯片，并在侧边栏、智能审阅、聚合工作台所有右键菜单中随时一键启动。
- **知识库中心（`gitspace.knowledge`）** 用 SQLite FTS5 检索 `knowledge/` 和 `docs/`。支持中文搜索、分段读取、文档分页、按需求写入和关联，兼容 Obsidian 属性与双链文本。
- **内置代码图谱（`gitspace.codegraph`）** 为实验插件，默认关闭。停用时隐藏相应 MCP 工具、提示和资源，拒绝旧客户端直接调用。原有索引保留。
- **双层插件系统（`gitspace-plugin-api`）**：
  - **Layer 1 内置模块化插件**：`gitspace.workflow`、`gitspace.knowledge`、`gitspace.codegraph`、`gitspace.ai-review`，均可在 UI 与配置中心按需开关。
  - **Layer 2 第三方进程隔离插件**：自动扫描 `~/.gitspace/plugins/*/plugin.toml` 与 `<ws>/.gitspace/plugins/*/plugin.toml`，支持标准 `mcp-stdio`（按 `plugin.<id>.<tool>` 命名空间自动挂载至统一 MCP 网关）与 `hook-cli` 生命周期钩子（含 `fail_closed` 门禁），支持一键生成可运行示例插件并实时探测工具。

### 2. 多仓聚合与跨仓智能审阅
- **多仓聚合与全局快速切换**：自动发现同级聚合工作区（支持 `praxis.toml` 与普通多仓目录），标题栏、`⌥⌘W` 快捷键、底部状态栏、侧边栏与原生访达目录选择器随时 1 键切换。
- **智能跨仓代码审阅（AI Review）**：
  - 支持按需求项 / 工作树目录 / 分支规则聚合跨仓改动（规则可配置），左侧支持 **树形目录结构 + 压缩空目录平展显示** 与目录右键批量标记已审。
  - 复用 GitComet 原生 `DiffPane`（Tree-sitter 语法高亮 + Difftastic 结构化对比 + 行内批注框），选中任意代码行自动展示提交人、提交时间与提交说明。
- **Fork / IDEA 风格 Git 管理与历史条件筛选**：
  - 仓库总览、分支置顶与条件显隐、前缀分组、工作树锁/修剪/清理、标签/远端管理、跨仓多条件提交搜索与发布状态矩阵。
  - 原生提交历史图内置条件筛选条（时间范围、仅我提交、合并提交过滤、路径与提交信息检索）。
- **AI 影子树轮次时间线**：基于隔离 `GIT_INDEX_FILE` + `git write-tree` 记录每轮 AI 增量 Diff 与安全单轮回滚，零污染 `HEAD` 与真实暂存区。

#### 审阅同一需求下的多个仓库

从「智能审阅」左上角选择仓库。文件树、审阅进度、差异和提交区跟随同一仓库，提交草稿按需求和工作树分开保存。

- **未暂存**在上，显示工作区相对索引的修改。**已暂存**在下，显示索引相对 `HEAD` 的修改。部分暂存文件在两栏分别显示，审阅进度只计一次。
- **已审暂存**成功后，按左侧可见顺序跳到本仓下一个未审文件。`J` 和 `K` 按相同顺序切换。点「清除」或在筛选框按 `Esc` 恢复筛选前的目录展开和滚动位置。
- 遇到 `index.lock` 冲突时，单文件暂存和取消暂存会短暂重试。若仍失败，保留原审阅状态。先确认其他 Git 操作已结束，避免删除正在使用的锁。

#### 提交后优选到推送分支

在工作树提交后，点击智能审阅顶部或提交区的「优选到推送分支」。在 Fork 等客户端提交的内容也可点「刷新」重新读取。

1. 核对各仓的任务分支、主仓当前分支、工作目录和远端跟踪分支。目标必须是项目清单中的上游模板或发布分支。未配置两类分支时，仅允许有远端跟踪的主仓分支。固定本地模板受到保护。
2. 勾选待优选的提交，按仓点击「确认优选」。GitSpace 以任务基线或本地模板的分叉点划定范围，跳过已合入或补丁等价的提交，按原提交顺序应用。未提交改动不参与。
3. 若目标有未提交改动、分支发生变化或存在未完成的 Git 操作，先处理再刷新。任务含合并提交时到分支管理中逐条核对。若优选中途冲突，请在对应目标工作树处理，先前成功的提交仍会保留。

优选仅更新本地目标分支，推送由你另行操作。通过审阅区提交时，Git 钩子使用登录环境的命令搜索路径。钩子失败会显示错误并保留提交草稿。

#### 配置和运行联调命令

打开「联调命令」，用「预览各仓」核对工作树、完整命令和终端。只有点击对应的 ▶ 按钮才会执行。先在各仓完成编译安装，再按需启动服务。

| 仓库 | 编译安装 | 运行 |
| --- | --- | --- |
| 含 `lamp-support/lamp-boot-server/pom.xml` 的 Maven 仓库 | `mvn -B -T 4 clean install -DskipTests -Dmaven.test.skip=true` | `java -jar ./lamp-support/lamp-boot-server/target/lamp-boot-server.jar` |
| pnpm Web 或 UniApp | `pnpm install` | `pnpm dev` |

点「配置」修改建议命令，或用「＋ 命令」添加自定义操作。保存后仅此工作空间的此仓库使用该预设。保留「编译安装」或「运行」名称可覆盖同名建议。目录留空时跟随当前需求工作树，相对路径从工作树根目录解析，绝对路径固定到指定目录。

选中内置终端标签，点击工具栏的双向箭头将它移到独立窗口。关闭独立窗口或点击「收回」即可返回原会话。顶部仓库标签可从右键菜单移到新窗口。

### 3. 本地统一 MCP 网关
- 提供工作空间、分支治理、需求、知识库、跨仓审阅、影子树快照和提交前检查。实际工具、提示与资源清单由当前服务返回。
- **硬安全边界**：MCP 永远不暴露 `git commit` / `push` / `reset --hard` / `discard` 等破坏性写操作，代码提交始终由人工在 GUI 确认。

## 架构组成

| Crate / 目录 | 职责 |
|---|---|
| `crates/gitspace-workspace` | 解析 `praxis.toml` 与多仓配置；跨仓 `REQ` 聚合；三层分支治理；Fork/IDEA 风格仓库/分支/工作树/标签/远端管理；终端与命令预设持久化 |
| `crates/gitspace-plugin-api` | 双层插件描述、`plugin.toml` 清单发现、进程隔离 `mcp-stdio` 代理与 `hook-cli` 生命周期钩子调度 |
| `crates/gitspace-workflow` | 轻量 SQLite 需求与跨仓工作树契约引擎（防冲突 `REQ` ID、模板同步、工作树预览与创建、历史 Praxis 兼容与导入） |
| `crates/gitspace-knowledge` | 工作空间 `knowledge/` & `docs/` 增量 SQLite FTS5 + 中文分词检索与 Markdown/Mermaid/SQL 预览 |
| `crates/gitspace-codegraph` | 内置实验图谱，默认关闭。日常索引使用独立 CodeGraph |
| `crates/gitspace-turns` | AI 每轮修改影子树快照引擎（隔离索引、增量 Diff、安全单轮回滚） |
| `crates/gitspace-review` | 跨仓 `REQ` 聚合 Diff、风险分级与静态体检、已审指纹持久化、行间批注与 AI 交接包导出 |
| `crates/gitspace-mcp` | 本地 MCP JSON-RPC 2.0（stdio）统一网关，按启用的插件提供工具、提示和资源 |
| `crates/gitspace-ext` | 基于 `gitcomet-extension-api` 的编译期 GPUI 扩展（智能审阅、聚合工作台、AI 工作区、树形目录、快捷终端命令、配置中心、原创品牌资产） |
| `crates/gitspace-app` | macOS 原生桌面可执行文件 `gitspace`（同二进制支持 `gitspace mcp` 子命令） |
| `patches/` | 针对上游 GitComet 固定提交的精简定制补丁（全中文界面、历史图条件筛选条、选中行提交追溯条） |

## 快速开始

### 1. 初始化上游 GitComet 并应用补丁

```bash
chmod +x scripts/*.sh
./scripts/setup-upstream.sh
```

### 2. 运行全量测试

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
    "codegraph": { "command": "codegraph", "args": ["serve", "--mcp"] },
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
