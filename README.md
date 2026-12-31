<div align="center">

# GitSpace

**面向个人多仓研发的原生桌面工作台**

以需求为默认首页，在同一窗口内完成工作区隔离、多仓 Git 审阅、隔离工作树、CI/CD v2 交付、知识库与双模 MCP 协作。

![Version](https://img.shields.io/badge/version-1.0.0-blue)
![Rust](https://img.shields.io/badge/rust-1.100.1%20%7C%20edition%202024-orange)
![UI](https://img.shields.io/badge/UI-GPUI%20%26%20gpui--kit-teal)
![MCP](https://img.shields.io/badge/MCP-42%20tools%20%7C%205%20guides-purple)
![Platform](https://img.shields.io/badge/platform-macOS%20Apple%20Silicon-lightgrey)
![License](https://img.shields.io/badge/license-MIT%20OR%20Apache--2.0-green)

[核心特性](#核心特性) · [系统架构](#系统架构) · [快速开始](#快速开始) · [MCP 接入](#mcp-接入与-ai-协作) · [配置与数据](#四级自动配置与数据目录) · [文档导航](#文档导航) · [开发与验证](#开发与验证) · [许可证](#许可证)

</div>

> [!NOTE]
> 当前仅在 **Apple Silicon macOS**（Rust `1.100.1`、`gpui-kit = 1.0.0`）完成实机开发与编译验证；Windows 与 Linux 尚未实测。完整产品边界与验证状态见 [实施与验收](docs/03-实施与验收.md)。

---

## 为什么是 GitSpace

多仓库并行开发时，开发者常常在需求文档、多个 Git 客户端、终端、构建脚本与外部 AI 会话之间反复切换，极易发生**串仓、误覆盖、忘记哪条发布线已合入**等问题。GitSpace 围绕五条工程原则设计：

- **需求优先**：打开应用即进入需求工作台，在同一页串起 `规格 → 计划 → 执行 → 核验与证据 → 验收与交付`，减少跨页反复选仓。
- **严格工作区隔离**：每个客户/项目目录是独立隔离域，多工作区 TAB 可共存于同一窗口，但数据、索引、搜索、审批与异步结果绝不跨区串用。
- **先预检，后执行**：Git 写操作、建树、同步、本地运维、CI/CD 部署与策略启用都先生成绑定身份与版本的计划，执行前后复核磁盘实况。
- **人机权限分明**：任务由外部 AI 客户端发起，GitSpace 提供上下文、受控工具与脱敏审计；AI 不可自批、不可核销自己回应的批注、不可代签人工验收。
- **原生低占用**：基于 Rust Workspace 与 GPUI 原生渲染，零 Electron 运行时；按 16GB 内存预算设计重任务单槽串行、SQLite FTS5 增量索引与虚拟列表。

## 核心特性

| 领域 | 关键能力 |
| --- | --- |
| **需求工作台** | 默认平静三栏（左队列 + 中五层工作面 + 右可折检视器），一键切换五列状态看板（`待分诊 / 已立项 / 进行中 / 验收中 / 已完成`，共用 `WorkBucket` 去重口径，禁止拖拽绕过门禁）；支持受管立项（含可配置 `workflow.require_manual_project_approval`）、多仓分工、工作树按需建树与失效/分支残留恢复、双阶段外部工作树认领与安全清理、`原始需求.md` 只追加归档、`assets/` 附件、业务版本追踪（`spec_versions`）、三层滚动 `handoff.md`、外部结案与多目标交付矩阵。 |
| **多仓 Git 工作台** | 顶部 `提交历史 / 工作区变更 / 仓库文件` 三态切换；多泳道增量提交图（上限 128 泳道 + 过滤虚线连通 + `path:` / `diff:` 检索）；`File → Hunk → Line` 三级对称暂存/取消暂存/丢弃；零依赖语法高亮与可配置差异标记（颜色 + `+-`）；全模式 Blame（工作区/索引/HEAD）与 `--follow` 文件历史；真三方冲突工作台（Base / Ours / Theirs）；首父链可视化交互式变基编排；变更行持久批注与 Markdown 导出；影子库 AI 编码检查点（`checkpoints`）；内置单仓异步终端。 |
| **运维与 CI/CD v2** | 默认「仓库命令」模式自动探测 Maven / Gradle / pnpm / npm / Cargo / Go 装配命令，叠加 `policy.json` 覆写与 `ops.command_policy` 三档策略（`strict` / `dev` / `unrestricted`，`dev` 档移除原始 Shell/包装器，全局→工作区→仓单调收紧，`ops.allowed_executables` 白名单与 AI 临时命令来源管理），支持 `sanitized_host_env()` 环境清洗、有界 `LiveLogBuffer` 实时流式日志与 `路径:行号` 只读源码跳转；本地/远端一体化 **CI/CD v2 DAG 编排引擎**（v1 执行器已退役），支持 `${{ ... }}` 表达式、步骤组捕获/挂载/升级、外部 `0600` `.conf` 凭据同步与全局脱敏、原生 SSH/SCP/sudo 原子落盘与部署、部分恢复计划、内置 Bash 脚本编辑器与交互式登录 Shell + `mise` 工具链环境装配；受管服务、端口探针与 macOS PTY 终端。 |
| **知识库与文档中心** | 语义四组默认侧栏树（知识库 / 需求文档 / 挂载目录 / 项目与架构只读，可切物理树或平铺，自动识别 `.gitspace-vault` 与已有 `knowledge/`）；纯领域 `markdown_ast` 两阶段编译（GFM 表格、可折叠 Callout、双链悬停预览、失效波浪线、安全本地图片与剪贴板粘贴落盘 `assets/`）；`阅读 \| 分屏 \| 源码` 三态与 2 秒静默分离草稿（`editor-drafts.json`）；块级三方冲突裁决；右侧四页签（大纲 / 属性安全编辑 / 关联与 1-hop、2-hop Canvas 局部图谱 / 体检与一键修复）；`⌘P` 快速切换器；SQLite FTS5 v2 多字段 BM25 章节切片索引。 |
| **双模 MCP 与 AI 协作** | 提供 `--mcp-workspace` 常驻工作区模式（**42 项工具** + **5 套内置指引**）与 `--mcp-stdio <session_id>` 单工作树审阅协作模式（私有 Unix 套接字 + 一次性单行修改审批 + 脱敏审计）；内置第三方 AI Agent 管理（CLI / OpenAI Chat / OpenAI Responses / Anthropic Messages），自动继承交互式登录 Shell 与 `mise` 环境，支持只读导入本机 `~/.codex` 与 `~/.claude` 配置，驱动流式提交说明生成与按需提交前自检。 |
| **四级自动配置** | 借鉴条件装配与默认实现退让机制，按 `预设 < 工作区 < 单仓 < 单需求` 四层差量合成，支持显式禁用、清空与恢复继承；内置 4 套策略包（`general` / `fixed` / `git_flow` / `trunk_based`）与 4 套开箱场景预设；设置页将「文档与知识库」与「工作流与交付」彻底拆分并支持原地热重载。 |
| **空间外壳与主题** | 多工作区 TAB（拖拽排序、延迟加载、关闭不删数据）、`⌘K` 悬浮命令中心、`⌘0` 多仓空间总览墙、通知胶囊；统一参考 [GeeTree](https://github.com/cmzy/geetree) 视觉规范，内置 12 套东方诗词明暗成对主题（支持 4 种表面材质及外部 JSON 扩展）与 19 项可重绑快捷键。 |

> [!TIP]
> GitSpace 已全面移除 CodeGraph CLI 适配与 `codegraph` MCP 工具（历史配置中遗留项会被静默忽略以免阻断）。代码调用链与影响面调查统一采用 `rg` / `git grep`、真实工作树源码阅读、Git 历史/差异与知识库全文检索。

## 系统架构

GitSpace 采用清晰的 **5-Crate 分层架构**，依赖严格由外向内。桌面端与 MCP 共用相同的领域规则、应用用例、版本校验与权限边界。

```mermaid
flowchart TB
    subgraph Entry["入口与交互适配器"]
        Desktop["gitspace-desktop (GPUI / gpui-kit 原生窗口)"]
        McpCli["MCP stdio (--mcp-workspace / --mcp-stdio)"]
    end

    subgraph Core["核心用例与领域层"]
        App["gitspace-application (用例编排 / 端口 / MCP 协议)"]
        Domain["gitspace-domain (纯领域模型 / AST / 策略 / DAG)"]
    end

    subgraph Adapters["本机适配器层"]
        Workspace["gitspace-workspace (登记 / 锁 / 文档索引 / CI/CD v2 / AI)"]
        Git["gitspace-git (系统 Git 封装 / 取消令牌 / 影子检查点)"]
    end

    subgraph External["外部系统与存储"]
        SysGit["System Git & 工作树"]
        Sqlite["SQLite FTS5 v2 & 私有状态"]
        Runtime["SSH / HTTP / PTY / 外部工具链"]
    end

    Desktop --> App
    Desktop --> Workspace
    McpCli --> Workspace
    Workspace --> App
    Workspace --> Git
    App --> Domain
    Git --> Domain
    Git --> SysGit
    Workspace --> Sqlite
    Workspace --> Runtime
```

### 源码地图

| Crate | 入口 | 核心职责 |
| --- | --- | --- |
| `gitspace-domain` | [crates/domain/src/lib.rs](crates/domain/src/lib.rs) | 零 GPUI、零 I/O 纯领域层：工作区/仓库/检出身份、发现规则、四级策略（`Pack`）、文档结构与 `markdown_ast`、生命周期/漂移/查询、业务版本、检查点、历史/动作、任务树与简称校验、审阅与交付门禁（DoD）、CI/CD v2 模型/DAG/表达式/YAML、任务/服务/远端契约。 |
| `gitspace-application` | [crates/application/src/lib.rs](crates/application/src/lib.rs) | 用例编排与端口契约：登记预览与确认、策略复核、文档条件保存与图谱、需求立项（含可配置自动立项）与概览投影、建树/认领/清理/失效恢复、审阅与交付（含外部结案）、重开与关系、检查点、业务版本、三层交接、本地运维/服务/远端对账、双模 MCP 协议（`mcp.rs` & `mcp/workspace.rs`）。 |
| `gitspace-git` | [crates/git/src/lib.rs](crates/git/src/lib.rs) | 受控系统 Git 子进程封装：固定参数、禁可选锁/钩子/惰性拉取、协作取消令牌、历史/多泳道/Blame/`--follow`、工作树创建/同步/恢复、局部索引暂存、提交与优选、单仓动作、影子库检查点、CI/CD Git 操作。 |
| `gitspace-workspace` | [crates/workspace/src/lib.rs](crates/workspace/src/lib.rs) | 本机持久化与运行时适配器：隔离登记与并发锁、4 套场景预设、文档监听与 SQLite FTS5 v2 索引、通用目录监听器 `DirChangeWatcher`、`repo_ops` 运维命令共享模块、CI/CD v2 唯一执行引擎、`0600` `.conf` 同步与全局脱敏、Bash 解析与工具链/`mise` 装配、第三方 AI Agent、双模 MCP 传输与 fail-closed 脱敏审计。 |
| `gitspace-desktop` | [crates/desktop/src/main.rs](crates/desktop/src/main.rs) | 原生桌面入口与 CLI 路由：多工作区 TAB、`AppShell`、五大一级视图（需求 / Git / 运维 / 文档 / MCP）、12 套内置成对主题目录（`themes/`）、三栏设置中心、空间交互层（命令中心 / 总览墙 / 通知胶囊）、4 种表面材质与 19 项可重绑快捷键。 |

## 快速开始

### 环境要求

- **操作系统**：Apple Silicon macOS（当前实测环境；其他平台尚未验证）
- **工具链**：`Git`、`rustup`、系统原生编译工具（Rust 版本由 [rust-toolchain.toml](rust-toolchain.toml) 固定为 `1.100.1`，依赖由 `Cargo.lock` 锁定）

### 构建与运行

在包含 `Cargo.toml` 的仓库根目录执行（16GB 内存环境下建议单作业串行执行）：

```sh
# 1. 克隆仓库
git clone https://github.com/faustofanb/GitSpace.git
cd GitSpace

# 2. 最小桌面编译检查（依赖已缓存时可在子命令前加 --offline）
cargo check-desktop

# 3. 运行四个非 UI 核心库的单元测试
cargo test-core

# 4. 启动原生桌面应用
cargo desktop
```

若当前环境未加载 [.cargo/config.toml](.cargo/config.toml) 中的 Cargo 别名，可使用等价命令：

```sh
cargo run --locked -p gitspace-desktop --bin gitspace
```

### 首次上手 4 步

1. **登记工作区**：点击「选择目录…」或按 `⌘O`，选择一个项目根目录。扫描仅做只读枚举且**零预选**（根目录自身有 Git 也须手动勾选）。勾选独立仓库后确认登记；多工作区可通过顶栏 `+` 或 `⌘T` 快速切换。
2. **预览并启用策略**：在设置页选择 4 套开箱场景预设之一，或在 `<workspace>/.gitspace-local/<workspace_uid>/policy.json` 写入四级差量规则，预览生效来源与受影响计划后再确认启用。
3. **建立需求与工作树**：在「需求」首页新建需求（默认会关联或引导初始化 `.gitspace-vault` / 已有 `knowledge/`），按需为确需改动的仓库创建隔离工作树。
4. **审阅、核验与交付**：在需求页内完成三侧差异审阅、批注打回与人工核销、机器核验与人工验收记录、双轨提交与多目标优选矩阵核对，最后确认清理或保留工作树。

### Release 本地打包

```sh
cargo build --locked --release -j 1 -p gitspace-desktop --bin gitspace
```

> [!IMPORTANT]
> `dist/GitSpace.app` 属于本地构建产物（已列入 `.gitignore`），**不要直接提交入 Git 历史**。如需发布至 GitHub Releases，请先保留签名打包为 `.zip`：
> ```sh
> ditto -c -k --sequesterRsrc --keepParent dist/GitSpace.app dist/GitSpace-v1.0.0-macos-arm64.zip
> ```

<details>
<summary><strong>常用快捷键速查（共 19 项可在设置页重绑）</strong></summary>

| 快捷键 | 功能 |
| --- | --- |
| `⌘K` | 打开全局悬浮命令中心 |
| `⌘0` | 切换多仓空间总览卡片墙 |
| `⌘T` / `⌘W` | 快速切换或打开工作区 / 关闭当前工作区标签 |
| `⌘O` / `⌘,` | 选择目录登记新工作区 / 打开设置页面 |
| `⌘B` / `⌘⇧D` | 收起或展开当前侧栏 / 详情面板 |
| `⌘P` | 定位当前变更文件 / 文档快速切换器（`@` 标题 / `#` 标签） |
| `⌘F` / `⌘R` | 搜索当前视图 / 刷新当前视图与 Git 状态 |
| `⌘⇧K` | 查找 Git 命令 |
| `⌘⇧L` | 切换浅色 / 深色主题 |
| `⌘E` / `⌘⇧E` | 切换阅读与分屏模式 / 循环切换阅读、分屏、源码三态 |
| `⌘S` / `⌘N` | 显式保存当前文档到磁盘 / 新建知识文档 |
| `⌘[` / `⌘]` | 文档阅读历史后退 / 前进 |

</details>

## MCP 接入与 AI 协作

`gitspace` 二进制支持两种隔离的 MCP stdio 模式，桌面端不再覆写用户级客户端配置，而是在「MCP」视图中导出配置到项目私有目录（`mcp-workspace.json` / `mcp-workspace.toml`）：

| 模式 | 启动参数 | 作用范围 | 典型用途 |
| --- | --- | --- | --- |
| **工作区常驻模式**（推荐） | `--mcp-workspace`（未指定 `--workspace-key` 时按 `cwd → MCP roots → 首次 workspace 参数自动锁区 → tabs.json 活动页签` 依次隔离绑定，会话钉死后拒绝 `roots/list_changed` 跨区跳转；可选 `--workspace-key <uuid\|path>` 钉选单区，或 `--allow-multi-workspace` 显式放开多区——若宿主客户端跨工作区/跨对话复用单一全局常驻 MCP 进程，请在设置中选择「多工作区」导出并重启 MCP 服务；无参数 `--mcp-stdio` 等价） | 默认单区自动隔离（桌面导出配置默认钉选当前工作区，可切全局自动隔离或多工作区） | 需求立项与流转、业务版本追踪、滚动交接、编码检查点、文档读写/检索、工作树与只读 Git、受控运维命令（三档策略与白名单校验）、CI/CD v2 诊断与配置维护 |
| **单工作树审阅协作模式** | `--mcp-stdio <session_id>` | 单一需求轮次与受管任务树（私有 Unix 套接字 + `0600` 短期令牌） | 读取审阅差异、回应打回批注、提交需人工一次性批准的单行修改提案 |

### 客户端配置示例（`--mcp-workspace`）

将 `<path-to-gitspace>` 替换为本机编译得到的二进制路径，按需设置 `GITSPACE_PROJECT_ROOT` 指向 GitSpace 工程根（若使用本仓 `dist/GitSpace.app` 或源码构建目录则自动定位）：

```json
{
  "mcpServers": {
    "gitspace": {
      "command": "<path-to-gitspace>",
      "args": ["--mcp-workspace"]
    }
  }
}
```

> [!WARNING]
> 单工作树审阅协作模式导出的 `mcp-session.*` 包含短期授权凭据（1 小时有效），**禁止提交到仓库或分享给他人**。

<details>
<summary><strong>工作区级 MCP 全部 42 项工具与 5 套内置指引</strong></summary>

**内置指引（通过 `workflow_guide_get` 读取，无需客户端另装 Skill）**

- `gitspace-requirement-intake`（默认）：需求原文归档、立项与交付
- `gitspace-handoff`：三层滚动交接 `handoff.md`
- `gitspace-ops-commands`：仓库命令复用、临时标记与清理
- `gitspace-multi-repo-sync`：多仓分支/脏状态核对
- `gitspace-cicd-triage`：CI/CD v2 故障排查与恢复诊断

**工具清单（共 42 项）**

| 分组 | 工具 |
| --- | --- |
| 工作区与指引（4） | `workflow_guide_get`, `workspace_list`, `workspace_overview`, `workspace_refresh` |
| 需求全生命周期（8） | `requirement_list`, `requirement_get`, `requirement_create`, `requirement_set_state`, `requirement_start`, `requirement_set_tags`, `requirement_plan_draft`, `requirement_asset_attach` |
| 业务版本与交接（4） | `requirement_version_history`, `requirement_version_record`, `requirement_handoff_get`, `requirement_handoff_compact` |
| AI 编码检查点（3） | `checkpoint_create`, `checkpoint_list`, `checkpoint_diff` |
| 文档与知识库（6） | `doc_config_get`, `doc_search`, `doc_read`, `doc_upsert`, `requirement_doc_list`, `requirement_doc_upsert` |
| Git 与工作树（6） | `worktree_list`, `worktree_create`, `repo_status`, `git_sync_status`, `git_diff_summary`, `git_log_recent` |
| 仓库运维命令（4） | `ops_command_list`, `ops_command_upsert`, `ops_command_set_state`, `ops_command_run` |
| CI/CD v2 交付（7） | `cicd_status`, `cicd_execution_plan`, `cicd_change_plan`, `cicd_change_apply`, `cicd_run_get`, `cicd_run_logs`, `cicd_resume_plan` |

</details>

## 四级自动配置与数据目录

### 本地存储边界

```text
<gitspace-project-root>/.gitspace-local/
├── index.json                  # 全局工作区切换索引、活动区与偏好
└── global-policy.json          # 可选全局策略默认层（如自动立项开关）

<workspace-root>/.gitspace-local/<workspace_uid>/
├── discovery.json              # 可选仓库发现与工具链候选差量
├── policy.json                 # 可选四级策略草稿（启用后生成不可变快照与审计）
├── document-settings.json      # 文档库根、布局、排除目录与额外挂载目录
├── documents-index.sqlite3     # 可重建 SQLite FTS5 v2 索引投影
├── editor-drafts.json          # 文档与受管源码 2 秒静默分离草稿
├── git-annotations.json        # 变更行级持久批注
├── work-drafts.json            # 需求表单草稿
├── mcp-audit.json              # 脱敏 MCP 调用审计
├── decisions/                  # 立项、结案与审批独立收据
└── recovery/                   # 写入前恢复前像

<workspace-root>/.gitspace-vault/   # 新工作区默认文档库（存在 knowledge/ 时自动关联）
```

> [!NOTE]
> 独立安装或使用外置构建目录时，请在启动桌面端与 MCP 前设置 `GITSPACE_PROJECT_ROOT` 指向同一非用户主目录的项目根绝对路径（需已忽略 `.gitspace-local/`）。

### 最小策略差量示例（`policy.json`）

所有可变业务规则按 `预设 < 工作区 < 单仓 < 单需求` 合成，缺项继承、自定义实现命中时默认实现退让，支持 `use`、`set`、`disable`、`clear`、`inherit`。以下示例启用 `fixed` 预设包，仅将 `web` 仓的同步时机改为仅提醒：

```json
{
  "schema_version": 1,
  "pack": "fixed",
  "workspace": {
    "permissions": { "set": ["mount", "sync", "install"] }
  },
  "repositories": {
    "web": {
      "sync.when": { "set": ["notify_only"] }
    }
  }
}
```

完整字段说明、发现配置与预设包（`general` / `fixed` / `git_flow` / `trunk_based`）见 [架构与交互设计](docs/02-架构与交互设计.md#312-策略配置policyjson)。

## 文档导航

| 文档 | 内容 |
| --- | --- |
| [需求规格](docs/01-需求规格.md) | 产品边界、`R01`–`R16` 需求矩阵、默认八步流转与配置边界 |
| [架构与交互设计](docs/02-架构与交互设计.md) | 5-Crate 分层、并发锁、身份与文档模型、四级策略、工作树、双模 MCP、CI/CD v2 与 GeeTree 视觉规范 |
| [CI/CD 交付与恢复](docs/CI-CD交付与恢复.md) | CI/CD v2 配置、步骤组、SSH 模式、部分恢复与 MCP 维护实例 |
| [实施与验收](docs/03-实施与验收.md) | 阶段工作包、`A01`–`A26` 验收用例、历次验证记录与未覆盖范围 |
| [项目规范](docs/04-项目规范.md) | 自动配置六条件、Rust Lint 与错误处理、并发恢复、AI 边界与合入自检 |
| [问题清单与优化路线](docs/06-问题清单与优化路线.md) | 已交付演进里程碑、历史设计问题归档、已知边界与后续 Roadmap |
| [AI 提示词](docs/05-AI提示词.md) | 研发、审查与外部 AI 协作提示词模板 |
| [仓库协作约定](AGENTS.md) | 本仓分支、工作位置、实现边界与最小验证命令 |
| [安全策略](SECURITY.md) | 支持版本、信任边界安全模型与私密漏洞报告指引 |
| [贡献指南](CONTRIBUTING.md) | 环境要求、分层约束、验证命令、脱敏检查与双协议说明 |
| [变更日志](CHANGELOG.md) | `v1.0.0` 基线及 `[Unreleased]` 质量与安全加固记录 |
| [CI 工作流](.github/workflows/ci.yml) | 自动化格式、Clippy（全目标）、核心库单测与桌面端单测门禁（隔离集成/压测在本地执行） |

## 开发与验证

### 静态红线

[Cargo.toml](Cargo.toml) 在 Workspace 级别启用了严格静态检查：

- `unsafe_code = "forbid"` — 禁止 `unsafe`
- `missing_docs = "deny"` — 公共项必须编写中文文档注释说明用途、副作用与失败条件
- `clippy::unwrap_used = "deny"` / `clippy::expect_used = "deny"` — 可恢复路径禁止 panic，统一返回结构化错误
- **公开仓脱敏**：严禁提交私人客户名、本机绝对路径、内网地址、公司邮箱或明文密钥

### 常用验证命令（串行单作业）

```sh
# 1. 格式检查（按修改包范围指定 -p）
cargo fmt -p gitspace-domain -p gitspace-application -p gitspace-git -p gitspace-workspace -p gitspace-desktop -- --check

# 2. 全仓 Clippy（警告视为错误，覆盖全部目标含测试）
cargo clippy --locked --workspace --all-targets --no-deps -j 1 -- -D warnings

# 3. 桌面编译检查与核心库单测
cargo check-desktop
cargo test-core

# 4. 桌面端单元测试
cargo test --locked -j 1 -p gitspace-desktop --bin gitspace

# 5. 隔离集成与压测套件
cargo test --locked -j 1 -p gitspace-workspace --test registration -- --test-threads=1
cargo test --locked -j 1 -p gitspace-workspace --test perf_stress -- --test-threads=1
```

## 许可证

本项目采用双许可证授权，任选其一：

- [MIT License](LICENSE-MIT)
- [Apache License, Version 2.0](LICENSE-APACHE)

## 技术栈与致谢

- **核心底座**：Rust `2024` Edition、[gpui-kit](https://github.com/longbridge/gpui-kit)（GPUI）、`serde` / `serde-saphyr`、`rusqlite`（bundled FTS5）、`similar`、`notify`、`alacritty_terminal`、`portable-pty`、`icu_normalizer`、`sha2`、`uuid`、`jiff`、`markdown`
- **设计与算法参考**：
  - [GeeTree](https://github.com/cmzy/geetree) — 全局视觉层次、窄导轨与紧凑列表/详情交互基准
  - [Zed](https://github.com/zed-industries/zed) — 编辑、终端与键盘操作体验参考
  - [GitComet](https://github.com/Auto-Explore/GitComet) — 差异/局部补丁、历史泳道与三方合并算法评估参考
