# GitSpace 架构与设计文档

## 1. 设计目标与边界

GitSpace 面向 **多项目 × 5–10 子仓 × 跨仓任务工作树 × 200+ 需求分支 × AI 大代码量人工终审** 的日常工作流，基于 [GitComet](https://github.com/Auto-Explore/GitComet)（Rust + GPUI，AGPL-3.0）二次演进，仅专注 macOS 个人本机使用并严守 16GB 内存预算。

- **多仓聚合**：直接读取 `praxis.toml`（`schema_version = 3`），以「项目（`aotu`/`haomei`/`mom`/`zhian`）→ 活跃 `REQ` 任务 → 子仓工作树」取代平铺标签页。
- **三层分支治理**：固定置顶「生产发布分支（`release_branches`）」「上游模板分支（`template_branches`）」「本地开发模板分支（`default_branch` / `.worktrees/.templates/<repo_id>`）」；自动隐藏非本客户远端分支（如 60+ 跨客户 PDA/PAD 分支）与已合并可清理的 `praxis/*` 分支。
- **AI 大代码量审阅工作台**：同一 `REQ` 跨仓变更按风险分级（P0 Flyway SQL / P1 事务锁并发 / P2 接口契约 / P3 业务 / P4 测试默认折叠 / P5 噪声默认折叠）；自动排除 `local_files`；复用 GitComet 原生 `DiffPane`（Tree-sitter + Difftastic + 虚拟滚动）；持久化 `Reviewed` 勾选（带内容指纹防 AI 返工漏审）与行间批注。
- **AI 每轮修改记录（零污染影子树）**：使用临时 `GIT_INDEX_FILE` + `git write-tree` + `git commit-tree` 写入私有引用 `refs/gitspace/turns/<req>/turn-NNNN` 与本地 SQLite，绝不触碰真实 `HEAD`、`.git/index` 或 `git status`。
- **本地 MCP 服务与安全闸门**：`gitspace-mcp`（及 `gitspace mcp` 子命令）按启用状态提供工具供 DSH / Codex / Claude Code / Praxis 调用；**硬禁止暴露 `git commit`、`git push`、`git reset --hard` 或丢弃改动**。
- **重型操作外置兜底**：三方冲突解决直接复用 GitComet 内置冲突解决器；复杂交互式 Rebase 一键唤起 Fork / IntelliJ IDEA。

## 代码和文档索引的边界

代码索引暂只用独立 CodeGraph，客户端把实际仓库路径传给独立服务。内置 `gitspace.codegraph` 插件默认关闭，桌面端不自动读取或构建图谱。MCP 同时过滤和拦截图谱工具、`explore_feature_flow`、`gitspace://project_overview` 和 `knowledge_generate_portrait`。此前显式启用的设置优先，现阶段应保持关闭。依据与候选引擎见 [[代码索引选型]]。

文档索引由 `gitspace-knowledge` 单独维护。已有库第一次列出或检索时按新版本增量补扫。目录扫描失败时保留上次完整索引。保存单篇仅替换该文件的元数据和全文记录。需求文档沿用 `knowledge_upsert_doc`，再按需求编号与相对路径更新工作流关联。文件写入、全文索引和需求登记跨存储，关联失败可用相同内容重试。详见 [[项目文档规范]]。

## 2. 模块分层

```text
GitSpace/
├── Cargo.toml                       # 轻量核心 workspace（无 GPUI，2 秒编译测试）
├── crates/
│   ├── gitspace-workspace/          # praxis.toml、扫描聚合、分支分类、模板同步、发布矩阵、体检清理
│   ├── gitspace-turns/              # 影子树 write-tree 快照、SQLite 轮次库、增量 Diff、安全单轮回滚
│   ├── gitspace-review/             # 跨仓聚合 Diff、风险分级、符号大纲、Reviewed 指纹、行间批注
│   ├── gitspace-mcp/                # 本地 MCP JSON-RPC 2.0 服务端（独立二进制 gitspace-mcp）
│   ├── gitspace-ext/                # GitComet 编译期 GPUI 扩展（侧栏/AI Review/Release Matrix/AI 轮次面板）
│   └── gitspace-app/                # macOS 桌面二进制 gitspace（支持 GUI + `gitspace mcp`）
├── upstream/gitcomet/               # GitComet 底座（gpui-ce / gix / tree-sitter / difftastic / conflict-resolver）
└── scripts/                         # build-desktop.sh / run-desktop.sh / run-mcp.sh
```

## 3. 共享 SQLite 数据模型

GUI 与 MCP 共用 `~/Library/Application Support/GitSpace/gitspace.db`（WAL 模式）：

- `turns (id, workspace_id, req_id, turn_number, source, agent_name, summary, resolved_annotations_json, created_at)`
- `turn_repos (turn_id, repo_id, worktree_path, branch, head_oid, snapshot_commit_oid, tree_oid, files_changed, insertions, deletions)`
- `reviewed_files (workspace_id, req_id, repo_id, file_path, diff_fingerprint, reviewed_at)`
- `review_annotations (id, workspace_id, req_id, repo_id, file_path, line_start, line_end, side, severity, body, code_snippet, status, addressed_note, addressed_in_turn, created_at, updated_at)`

## 4. 并发与 16GB 内存策略

- **公共 `.git` 串行锁**：`gitspace-workspace::git_cmd` 以 canonical `--git-common-dir` 为键做进程内互斥，避免同一仓库多个 linked worktree 并发写操作触发 `.git/index.lock` 竞争。
- **按需懒加载**：仅当前打开窗口所属工作空间触发扫描，未打开的其余项目不常驻对象缓存与 FSEvents 监听。
- **构建限核**：`scripts/build-desktop.sh` 默认 `CARGO_BUILD_JOBS=3`，构建前自动打印 `memory_pressure`。
