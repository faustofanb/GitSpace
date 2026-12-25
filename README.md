---
title: GitSpace 项目入口
tags: [GitSpace, engineering]
---

# GitSpace

GitSpace 是面向个人的原生多仓研发工作台。以需求为首页，开发者在同一页完成选仓、审阅、返工、验收和逐目标优选。外部 AI 客户端负责发起任务，GitSpace 通过 MCP 提供上下文、工具和审批。

**当前正式封版基线为 `v1.0.0`（持续演进至 `REQ-20261222-010` / `REQ-20261222-011`）。** 从需求首页选择客户目录，预览根及直属子仓、分支、工具候选、规则来源和占用。只有勾选并确认，才会保存本机登记。下次启动恢复最近工作区。登记不导入旧资料。

- **需求工作台（五层交付语义与五桶队列一致性）** 采用 `规格（Spec）→ 计划（Plan）→ 执行（Execution）→ 核验与证据（Verification）→ 验收与交付（Acceptance）` 五层视图；默认保留平静三栏（左队列 + 中五层工作面 + 右可折检视器），工具栏支持一键切换五列状态看板（`待分诊 / 已立项 / 进行中 / 验收中 / 已完成`，与列表筛选、分组、总览、底栏及 MCP `only_triage` 共用 `WorkBucket` 与 `RequirementCounts` 去重统计口径，附着立项/结案草案不重复计入需求总数，禁止拖拽绕过门禁）；支持受管工作树就绪后经正式 `Event::Start` 自动推进 `new → active`、`requirement_start` 历史异常预览纠正、多维筛选、键盘导航、`⌘K` 直达、`需求.md` 正文与 `handoff.md` 五段轻量内联编辑、`原始需求.md` 与 `assets/` 挂接、双阶段外部工作树认领/安全清理桥接、以及机器核验与人工验收解耦的证据中心与多目标交付矩阵。
- **文档库与性能** 支持语义四组侧栏树（知识库 / 需求文档 / 挂载目录 / 项目与架构只读，可切物理树或平铺，折叠与偏好持久化至 `ui-state.json`）、纯领域 `markdown_ast` 两阶段编译与悬停双链预览、GFM 表格/可折叠 Callout/安全本地图片（剪贴板粘贴落盘 `assets/`）、脚本 `uniform_list` 虚拟滚动与 Markdown 预编译块缓存、`阅读 | 分屏 | 源码` 三态与 2 秒静默分离草稿（`editor-drafts.json`）、块级三方冲突裁决、右侧四页签信息面板（大纲 / 属性 / 关联含 1-hop/2-hop 局部图谱 / 体检与一键修复）、`⌘P` 快速切换器、SQLite FTS5 v2 多字段 BM25 加权与章节切片索引、可配置 `exclude_dirs` 与 `FileStamp` 零重读复用，以及设置页「文档与知识库」/「工作流与交付」拆分与原地热重载。
- **Git 与高级交互** 支持主仓与关联工作树交互式变基编排（实时汇总与非法计划拦截）、二路/diff3 冲突编辑器（剩余计数、批量采纳与环绕定位）、工作区变更快捷联动栏与快捷命令管理下拉、快速暂存原地刷新、美化 Blame 边栏与可配置增删行标记（颜色 + `+-` 号 / 仅颜色 / 仅 `+-` 号）、变更行级持久批注与 Markdown 导出，以及升级后的单仓内置终端（回车执行、命令历史、中止、高度切换、自动继承交互式 Shell 与 `mise` 工具链）。
- **工作区级 MCP 与 CI/CD** 提供 `--mcp-workspace` 常驻工具（通过 `tools/list` 发现，客户端配置仅导出到项目私有目录，含运维命令、Git 只读/工作树桥接、[CI/CD 运行回执、恢复计划与配置维护](docs/CI-CD交付与恢复.md)、会话/脚本文档工具；文档工具 v2 支持 FTS5 BM25 章节切片检索、章节/行号切片读取、`expected_version` CAS 保护、`WritePolicy` 写边界校验及携带变更路径的刷新信号）、受控审批边界、运维仓库命令下拉选择器与实时流式日志、第三方 AI Agent（自动继承交互式登录 Shell 与 `mise` 工具链环境，支持 CLI / OpenAI Chat / OpenAI Responses / Anthropic Messages 与本机 `~/.codex`、`~/.claude` 只读配置导入），以及完整本地/远端 Release CI/CD 引擎（外部 `0600` `.conf` 同步、原生 SSH/SCP/sudo、内置 Bash 脚本编辑器、交互式登录 Shell + `mise` 环境装配）。

本轮合并最新 `main`（`04adfdf` / `REQ-20261222-011`）并完成 `REQ-20261222-010` 文档库与知识库系统性重构及两轮独立复核修复，已通过全仓 **388 项**单元测试（核心四库 340 项：`domain` 85 + `application` 47 + `git` 42 + `workspace` 166；桌面端 48 项）、全仓 `clippy --workspace --locked --no-deps -j 1 -- -D warnings` 零警告检查与 `cargo check-desktop -j 1`；人工 GUI 交互走查与真实多仓集成压测待另行验收，详见 [实施与验收](docs/03-实施与验收.md#27-文档库与知识库重构req-20261222-0102026-12-22)。

## 从这里开始

|要做的事|入口|
|---|---|
|确认产品边界、真实样本和首版范围|[需求规格](docs/01-需求规格.md)|
|了解模块依赖、自动配置、工作流和 GeeTree 页面规范|[架构与交互设计](docs/02-架构与交互设计.md)|
|按阶段推进并逐项验收|[实施与验收](docs/03-实施与验收.md) · [问题清单与优化路线](docs/06-问题清单与优化路线.md)|
|核对编码、数据、权限及验证约束|[项目规范](docs/04-项目规范.md) · [仓库协作约定](AGENTS.md)|
|交给编码助手接续开发|[AI 提示词](docs/05-AI提示词.md) 中的甲组总提示词和当前工作包|

## 本机使用

在包含本文件与 `Cargo.toml` 的开发工作树根执行。需要 Git、rustup 和系统原生编译工具。工具链版本由 `rust-toolchain.toml` 固定，依赖由 `Cargo.lock` 固定。当前开发环境为 Apple Silicon macOS。其他平台尚未实测。首次构建需要相应工具链与依赖缓存，缺失时按本机配置下载。

```sh
cargo check-desktop
cargo test-core
```

第一条命令仅检查桌面二进制和它依赖的包。第二条只运行四个非 UI 包的库单测。确认没有其他重任务后串行执行。若依赖已缓存，可在 Cargo 的子命令之前传 `--offline`。

**手动启动原生程序**，首次链接时间长于检查。首次启动不创建登记文件。已有登记时恢复当前区的清单、已绑定需求和草稿。核对登记、策略或立项计划时按需读取 Git 实况。

```sh
cargo desktop
```

若运行环境没有载入仓库级别名，等价入口为 `cargo run --locked -p gitspace-desktop --bin gitspace`。本项目不要求从旧仓复制工具链、设置个人绝对路径或运行旧版安装脚本。

> **Release 打包与分发说明**：`dist/GitSpace.app` 属于本地构建产物（已由 `.gitignore` 忽略，**不应直接提交入 Git 历史**，以免二进制体积永久膨胀仓库并触发远端大文件限制）。如需推送至 GitHub 供下载，应保留签名打包为 `.zip`（例如 `ditto -c -k --sequesterRsrc --keepParent dist/GitSpace.app dist/GitSpace-v1.0.0-macos-arm64.zip`）后通过 **GitHub Releases** 作为资产发布。

### 从选择目录到恢复登记

1. 点「选择目录…」或按 `⌘O`，选择一个客户根。首次扫描不预选任何仓，根仓有 Git 时也需手动勾选。点击行查看详情，勾选框仅决定登记范围。
2. 用 `⌘F` 搜仓名、分支或工具，用「可登记」「已选」核对范围。列表获焦后，上下键切行，空格勾选，回车展开详情。点规则文件可只读查看原文。工具候选不代表依赖已经安装。
3. 点「登记 N」，在「确认保存工作区」核对完整根路径、登记和移出清单。点「返回核对」或按 Esc 不写盘。点「确认登记 N 仓」后重新核实所选对象。成功进入空需求首页。修改既有清单时，移出登记只改变新版本中的选择，仓及工作树原地保留。
4. 在顶栏点击 `+` 或按 `⌘T` 快速切换或打开工作区 TAB，可拖拽排序、右键管理或中键/`⌘W` 关闭（不删除登记或数据）。使用 `⌘1–9`、`⌃Tab` / `⌃⇧Tab` 或 `⌘⌥←/→` 切换标签。重复选择已登记目录直接定位已有 TAB，不重复扫描。重启后恢复标签顺序与活动区，非活动标签保持延迟加载。
5. `⌘⇧D` 收放右栏，`⌘⇧L` 切换亮暗主题，`⌘,` 或左导轨底部齿轮打开设置页（外观与 Git 布局、发现配置、策略草稿、文档库与快捷键速查）。新工作区文档库默认目录为 `.gitspace-vault`（保留兼容已有 `.gitspace-v2/vault`）。登记后可从导轨切换需求、Git、运维、文档和 MCP；需求与文档页支持拖动侧栏分隔条。查看 [[03-实施与验收#多工作区 TAB 与异步架构实施记录|本轮实施记录]] 和 [人工走查](docs/03-实施与验收.md)。

### 登记文件与可选配置

桌面端与 MCP 将**各工作区自己的配置、运行历史、批注与缓存**存入 `<工作区根>/.gitspace-local/<workspace_uid>/`。切换工作区只切换引用。登记时创建私有目录和内部忽略文件，工作区根或目录身份有异时停止访问。CI/CD 显式指定的日志和制品目录仍按用户设置生效。

GitSpace 工程的 `.gitspace-local/` 负责全局索引、窗口标签、外观和跨仓互斥锁。仅在登记 GitSpace 自身时，该目录才含 GitSpace 自己的工作区数据。

- 源码编译和本仓 `dist/GitSpace.app` 会从可执行文件向上定位 GitSpace 工程。独立安装或用了外置构建目录时，启动进程前将 `GITSPACE_PROJECT_ROOT` 设为用户目录外已有项目根的绝对路径，确保该项目已忽略 `.gitspace-local/`。桌面和 MCP 应指向同一位置。路径异常时停止访问，不回退到用户目录或请求方的当前目录。
- 升级前保留原数据，退出旧客户端后按原有 `index.json` 中每个登记的根目录与 UUID 分别迁移该区文件。全局索引和全局偏好留在 GitSpace 工程目录。不要把所有客户的子目录复制到同一个项目中。目标有同名数据时先核对版本。重开后检查工作区、配置和历史再清理旧存储。
- 在「MCP」中选择「导出项目配置」，生成 `mcp-workspace.json` 和 `mcp-workspace.toml` 供客户端加载。临时授权使用独立的 `mcp-session.*` 文件，含短期凭据，禁止提交或分享。GitSpace 不再覆写用户级客户端配置。

### 需求接收与代码审阅

工作区 MCP 提供只读工具 `workflow_guide_get({})` 和标准提示词 `gitspace-requirement-intake`。还可传 `topic` 读取 `gitspace-handoff`、`gitspace-multi-repo-sync` 和 `gitspace-cicd-triage`。两种接口共用[仓内指引](skills/gitspace-requirement-intake/SKILL.md)。调用 `requirement_create` 时，将整理稿传给 `body`，原话和截图分别传给 `original_text`、`image_paths`。核对返回的 `archive` 和 `plan`。未传原话时只记录标明来源的首版快照。追加原话和截图用 `requirement_asset_attach`。

研发与只读调查受可配置策略 `workflow.require_manual_project_approval`（全局默认层 `global-policy.json` + 工作区覆盖，**默认 `false`**，可在「设置 → 工作流与交付」实时调整）控制：关闭时，满足条件的 `development` / `investigation` 需求由系统复用正式立项核心自动完成受管立项（记录 `approval_mode: auto_policy`，不伪造人工审批）；缺分工返回 `needs_repos`，开启强制人工审核时返回 `draft_pending_human_confirmation` 并保留桌面端「审核立项草案」流程。受管研发需求仅需为确需改动的仓库按需创建工作树，就绪后自动经正式 `Event::Start` 流转至 `active`（历史已建树未流转需求可通过 `requirement_start` 或桌面端「预览并进入进行中」幂等纠正）。只记事用 `workflow=lightweight`。Git 提交、推送、CI/CD 审批与人工验收门禁始终保持独立授权。

在「Git → 工作区变更」中点「提交说明」折叠或展开。选择「排除测试」可以跳过测试路径，分组按钮只处理匹配项。提交仍以完整索引为准。右下角按钮针对整个文件，行和块的操作仍在右键菜单。选中代码后右键选择「批注选中代码…」，在「全仓批注」搜索正文或路径，在「仓库文件」浏览已载入版本及变更文件。

每区可在其 `<workspace_uid>/discovery.json` 写入发现差量。首页右栏可复制路径，保存后点「核对登记」。未配置时使用通用预设。字段、示例和限制见 [[02-架构与交互设计#3.1.1 当前版本的发现配置|发现配置]]。索引或原身份不符时先核对路径、卷及原文件，再用「重新加载登记」。不要把未知旧目录改作新版数据目录。

### 预览和启用策略

登记后在需求首页点「配置预览」。首次打开使用通用预设，点仓库行可查看实际分支、挂载方案、同步方式、安装器参数、权限上限和逐字段来源。未指定的引用会提示待选。预览和启用均不建树、不改 Git、不安装依赖。

1. 复制列表下方的草稿路径，在本区的 `policy.json` 写入所需差量。最小示例为 `{"schema_version":1,"workspace":{"sync.when":{"set":["notify_only"]}}}`，将本区同步时机改为仅提醒。完整格式见 [[02-架构与交互设计#3.1.2 当前版本的策略配置|策略配置]] 和 [配置示例](docs/02-架构与交互设计.md)。
2. 点「预览草稿」，检查每仓的原值、候选和受影响的计划。修正文件后按 `⌘R`。点「核对启用」再点「确认启用策略」才保存。草稿、仓身份、分支或有效版本变化都会使原计划失效。
3. 回退时点「上一版」核对差异，再确认回退。应用会保留旧版本和草稿。要恢复通用预设也可以把草稿改为 `{"schema_version":1}` 后重新核对并启用。单独删除草稿不会改变生效版本。

### 需求首页

1. 已登记后点「新建」。尚无文档根时先核对并确认新位置。已有初始需求文档可选「补充立项」，保留原文和 ID。
2. 选择「研发」或「只读调查」，填写编号、标题和原始诉求。研发须勾选至少一个登记仓，逐仓写分工。每仓可输入差量，例如 `{"sync.when":{"set":["notify_only"]}}`。调查允许不选仓。
3. 点「暂存并返回」即可切换其他需求。正常关窗时也会先尝试保存需求表单。按 `⌘F` 搜标题或编号，按 `⌘R` 从磁盘核对。已有文档库时用「核对登记」另行扫描仓库。
4. 点「核对计划」，检查正文、路径、分工和逐仓策略来源。点「确认立项」才写主记录。调查完成后选择「填写结论」，如实填入结论、证据及未验证项，核对后「确认调查结案」。研发类不能用此入口结案。

### 任务工作树

1. 打开已确认的研发需求，点「工作树」。从分工仓选择一仓，核对基线的完整对象号、目标分支、路径、工具清单和已执行记录。缺省只提议本地当前分支作为同名基线，不会自动执行。
2. 按策略选择「本次同步」或「沿用原基线」。每次只确认所示的一步。固定树、获取、合流、建树、复制或链接、初始化和安装均有独立边界。命令可能联网或运行仓内脚本，须先核对具体参数与来源。
3. 失败后保留现场，修复本仓再刷新。成功步骤按记录和物理身份复用。若结果未知，禁止重复执行。Git 导轨可选择已核实的任务树或模板浏览。对照 [[02-架构与交互设计#3.4.1 当前版本的任务树|配置与限制]]。

### 单仓 Git

1. 从导轨选「Git」，打开已登记主仓或受管检出位置。默认看提交历史。「切仓」会保留同区已打开的页签，切回时重读检出。受管树只读，「查看主仓」打开同一物理仓的主检出。任务的修改和交付仍回原需求。
2. 左栏可按名称过滤、按目录折叠或定位当前分支。点名称只看一条历史，点眼睛增减分支或整组引用。点左上「已选」恢复所有引用。这里只改变查询范围，多个分支共有的提交仍可见。真正切换分支须从操作菜单另行核对。
3. 历史页支持滚动近底自动增量分页，用 `⌘F` 检索作者、主题、提交号和引用。搜索框左侧可切换为 `path:` 文件路径或 `diff:` 增删行文字，输入后按回车。作者菜单显示各作者的提交数。右键提交或分支可复制对象号、设为比较起点或发起比较。合并提交可切换父对象。
4. 拖动引用、历史、详情之间的竖线调整栏宽，拖动文件清单下沿调整高度。文件清单支持树形与平铺切换及右键菜单（复制路径、查看文件历史、预览暂存/取消暂存）。`⌘⇧D` 收放详情，`⌘P` 按目录或文件名定位当前范围的变更。右栏可放大、切换统一或并排视图、折叠上下文、切换换行。`[` 和 `]` 跳转变更块。点逐行作者图标查看提交右侧版本的行来源，点击作者行可跳回对应提交。
5. 「变更」独立视图按「已暂存」与「未暂存与未跟踪」分组，并内置提交说明输入与行内快捷暂存/取消暂存（单次后台核对双侧差异与索引证据后预检）。「文件」视图支持按目录树浏览与筛选仓库全部文件，并提供只读等宽行号预览。独立主仓可点文件后按空格预览暂存或取消暂存，普通文本可点增删行再点「暂存块」。详情面板支持停靠在右侧或下方。左栏引用分组支持排序、拖拽调序与隐藏，工作树行支持双击打开（外链工作树只读）。未合并时可对照基线、当前侧、对方侧和工作文件，处理冲突须回实际仓。
6. 用 `⌘K` 找命令或从「操作」、右键菜单进入，按需填写参数。预览不联系远端。查看目标、权限来源及阻断项，确认执行可能改写历史、运行钩子、访问远端。先核对 [[02-架构与交互设计#3.1.4 单仓执行|单仓执行限制]]。储藏保留暂存。交互式变基先选基线，核对原序，按从旧到新的编号输入完整新排列，再复核。
7. `⌘R` 重新核对。左栏「最近操作」可悬停查看操作号、目标及前后的引用、索引和工作文件摘要。遇「待核」先查实际仓和远端，避免重做。切分支、合并和快进禁止覆盖忽略文件。

### 审阅与返工

在研发需求的「工作树」选已就绪仓，点「审阅」。左栏按分工切仓，逐项区分基线、暂存和工作文件。点选增删行可多选，方向键移动，空格勾选，回车只预览选行暂存。核对后另行确认。混合变化不开放整文件覆盖。

点行后可批注并打回。用 `⌘⇧D` 停靠讨论，点批注复查返工增量，无法唯一定位时在当前差异中重选文件和行。外部修改后按 `⌘R` 重读，再显式清除失效批准。回应仍待人工核销。限制和前像策略见 [[02-架构与交互设计#4.1.1 当前版本的审阅|审阅实现]]。

### 验收与本地交付

1. 研发需求所有分工仓就绪后，点「验收与交付 → 验收」，核对后确认准备完毕。逐仓审阅，再核对各仓并送验。手工录入验证范围、实际通过用例数及人工验收依据。失败或输入已变时打回实施，再复审送验。
2. 在「分轨提交」检查实际路径与消息。提交和优选可能运行当前仓的钩子，审批前核实路径。签名仓可在外部完成提交，再复查并逐笔说明归属。软撤回只适用于本人确认从未共享的末次本地提交。
3. 在「目标与清理」增加目标或从明确 OID 创建本地分支。确认主目录干净、已自行检出目标后，点击状态数字逐笔处理。冲突可选整侧或采纳外部编辑的文件，复核后继续或中止本次优选。无目标须说明仅本地交付的依据。逐仓确认保留或删树保分支，最后一仓核准后完成。
4. Git 已执行而文档保存失败时重新进入同一需求，核对并仅补写记录。遇结果未知、旧记录不符或检测到外部变化时保留现场。参阅 [[02-架构与交互设计#4.2.1 当前版本的本地交付|交付边界与配置]]。

### 重开与需求关联

已完成的新版研发需求可点「预览重开」。逐仓比较原基线、保留分支、当前配置和测试来源，选择新起点并逐步准备新树。所有仓就绪后点「核对各仓并重开」。保留分支缺失或移动时停止，原轮仍完成。新轮沿用需求 ID，重新验收，只交付从新起点产生的增量。点历史轮次可查原文和验收依据。

业务扩展可另立需求，在新记录点「关联本区需求」选择关联、前置或重开自。动作只改来源文档，反向入口由本区关系索引提供。参阅 [[02-架构与交互设计#4.3 当前版本的重开与关系|重开边界]]。

### 本地运维

1. 从「配置预览」按 [[02-架构与交互设计#6.1 本地任务图|任务定义]] 设置所需任务。未配置的命令不会自动推断。任务授权只覆盖本次核准的命令及依赖。
2. 点「运维」，选择本区或具体研发需求。点任务行核对工作树、参数、前置和来源，预览执行范围。确认时须信任工具和当前代码，脚本可改文件和访问网络。中止后核对当前状态，未知结果先人工对账。
3. 选择运行结果查看统计与诊断。点行列位置只读打开原树源码，关闭返回任务。人工验收前打开本区「开始验收保护」，结束后手动解除。测试命令退出和需求验收分开记录。

### 仓库命令的来源与清理

「运维 → 仓库命令」与 Git 快捷栏、工作区 MCP 共用命令草稿。没有草稿时才读取已启用版本。模板、检出位置和运行审批仍遵循原有规则。

- 右键自定义命令选「删除命令」。同名命令还有继承来源时选「移除覆写」，确认框会说明恢复哪一层。自动识别项可以在本仓禁用。共享配置须单独确认影响范围。
- 勾选任意本仓命令后，可全选当前列表、删除选中、标为临时或转为长期。批量删除前会核对命令是否变化以及依赖、交付门禁、服务和流水线引用。删除保留运行历史和正在运行的进程。
- 「清理 AI 临时」只处理本仓明确标记为 AI 新增且临时的独立命令。长期命令和覆盖自动识别或共享配置的命令不在范围内。历史来源不明的命令可手动勾选处理。
- 客户端调用 `workflow_guide_get(topic="gitspace-ops-commands")` 获取[内置提示词](skills/gitspace-ops-commands/SKILL.md)。先查重，新增时设置 `temporary`、用途和已知需求编号。临时命令默认不占 Git 快捷栏。旧客户端新增独立命令省略用途标记时默认按临时处理，编辑保留原来源和未指定的字段。

### 服务与终端

在「运维 → 服务与终端」按 [[02-架构与交互设计#6.2 服务与终端|进程配置]] 声明受信程序。选择需求，按依赖顺序核对路径、端口、参数与注入地址，逐次批准。服务日志只读。交互程序通过 macOS PTY 接收本人单行输入，点击另一标签旁「分屏」并排查看。切走不关进程，切回或刷新时核对身份，不回放输入。

需要保留验收进度时先点实例的「保留」，本区开始人工验收保护后不再接受启动、代输或停止。停单实例或本轮前先核对排除项。失联实例仅供核查。终端与服务未确认退出时不可删除对应任务树。

### 远端流水线

在「运维 → 流水线」核对本区运行记录。只有按 [[02-架构与交互设计#6.3 远端 CLI 协议|远端 CLI 协议]] 配置受信任适配器后才可连接。查询和触发分别显示实际程序、提交、目标和请求号。未确认不执行。触发结果未知时先按原请求对账，禁止改用其他 ID 重发。流水线通过与产物、部署、健康分别查看。

### 验收证据

在需求的「验收与交付」查看历史测试提交、沿用情况和文件。在当前仓预览本轮任务，核实依赖与实际命令后确认运行。通过后可选「采用收据」，再次核对并确认。另可保留人工验收事实。[[02-架构与交互设计#6.4 按版本核验|验收条件]] 由本仓生效规则决定。提交后，远端各层在当前提交分别核验。

### 外部客户端

从「MCP」选择一条已准备好任务树的分工，默认只读。需要协作者回应或申请改行时显式勾选「允许协作」，点击「开放所选仓」并确认。按 [[02-架构与交互设计#5.3 本机 MCP|本机协议]] 核对权限。仅向受信任的本机客户端复制配置，配置内含一小时有效的秘密，切勿提交、转发或粘贴到聊天。客户端先调用 `scope`，核对目标后用其 digest 调用 `bind`。用返回的 context_id 调用 `request`、`policy`、`review`。按审阅版本和从零开始的变更序号读取 `diff`，按批注号、版本和正文调用 `reply`。回应待人工复审。切区不移交授权。可单独关闭或关闭本区全部。

有待回应的打回批注时，也可在需求的审阅栏点「开放本仓协作」。核对分工、轮次和权限后确认，复制临时配置。只在原仓处理申请，收到回应后按 `⌘R` 复查改动，人工决定是否核销。协作结束点「关闭」。如原授权为只读，先关闭再按需重开。

### 审批与调试

由协作者按 [[02-架构与交互设计#5.5 单次审批与审计|单次审批协议]] 提出返工。本人在原需求审阅栏或原区 MCP 页顶部核对连接、目标、原行、新行和批准摘要，选择拒绝或批准写入。任何改行都不自动暂存、核销或签验。下方审计按操作号关联，缺少结论时先核对文件及批注。

在线调试框接受工具参数，例如 `{"name":"review"}`。点对应连接的「调试」。入口自动填入独立上下文，仅显示状态和脱敏字段。它使用真实权限和处理器，调用回应或申请会产生相应记录。禁止提交测试可用 `{"name":"commit"}` 核对拒绝。真实联调前先核定独立测试范围。

### 源码直接调查（已移除 CodeGraph 依赖）

GitSpace 已全面移除 CodeGraph CLI 适配与 `codegraph` MCP 工具，不再初始化或核对 `.codegraph` 独立索引。代码调用链与影响面调查统一采用 `rg`（缺失时用 `git grep`）、直接阅读真实工作树源码、Git 历史/差异分析、知识库全文检索与跨仓业务链路。

### 本区文档

1. 已登记工作区后，点左侧「文档」。首次进入先核对将要创建的路径、目录、属性和来源。取消不会创建目录。新工作区默认位置为当前客户根下的 `.gitspace-vault`（存在 `knowledge/` 时自动关联，保留兼容已有 `.gitspace-v2/vault`）。它位于客户根内，若根本身是 Git 仓，新增文件可能显示为未跟踪。可以在确认前按 [[02-架构与交互设计#2.4 当前版本的文档实现|文档设置]] 选择独立的新位置，或前往「设置 → 文档与知识库」维护布局、额外挂载目录、脚本支持与索引统计。
2. 点「确认创建」后，侧栏默认按**语义四组**（知识库 / 需求文档 / 挂载目录 / 项目与架构只读）展示，可切换至物理目录树或平铺列表，折叠状态与视图偏好持久化至 `ui-state.json`。支持 `⌘P` 快速切换器（`@` 跳标题、`#` 筛标签）、`⌘B` 收放侧栏、`⌘N` 新建知识文档、`⌘[`/`⌘]` 阅读历史前进后退。
3. 编辑器支持 `阅读 | 分屏 | 源码` 三态切换（`⌘E` 切换分屏、`⌘⇧E` 循环三态），编辑时支持 `[[` 双链及 `#标题` 自动补全、粘贴图片落盘至 `<文档或需求目录>/assets/`；**`⌘S` 显式保存才写回原 Markdown**，2 秒空闲静默自动暂存写入独立的 `editor-drafts.json`，绝不静默污染业务仓或 Git 工作树。
4. 右侧四页签信息面板（`⌘⇧D` 收放）集成**大纲**、**属性**（安全编辑 Frontmatter 非受管字段）、**关联**（上下文反链与 1-hop / 2-hop GPUI Canvas 局部知识图谱）及**体检**（断链、孤立文档、Frontmatter 冲突检测与预览后一键修复）。双链支持悬停预览卡片、失效波浪下划线与点击跳转。
5. 选择已准备任务树的研发需求，点「源码」旁的仓名可多标签编辑受管源码。切区前或正常关窗自动保护草稿，发生外部磁盘修改时先给出非阻塞警示横幅，冲突时弹出**块级三方合并裁决**（逐块选择采纳本地 / 采纳磁盘 / 保留两者），绝不静默覆盖外部改动。归档时支持统一的「沉淀为知识」预览弹窗，确认后持锁复核并仅创建知识页。详见 [[02-架构与交互设计#2.6 受管编辑与归档|编辑边界]]。

## 当前源码地图

|包|现有职责|下一步|
|---|---|---|
|[gitspace-domain](crates/domain/src/lib.rs)|身份、预览、占用与[发现规则](crates/domain/src/discovery.rs)、[模板与同步策略](crates/domain/src/policy.rs)、[文档身份与布局](crates/domain/src/documents.rs)、[结构与健康诊断](crates/domain/src/documents/structure.rs)、[Markdown AST](crates/domain/src/documents/markdown_ast.rs)、[分工与调查](crates/domain/src/documents/work.rs)、[提交图与操作意图](crates/domain/src/history.rs)、[任务树和基线](crates/domain/src/trees.rs)、[行选择与锚点](crates/domain/src/review.rs)、[交付矩阵](crates/domain/src/delivery.rs)、[轮次与关系](crates/domain/src/documents/rounds.rs)、[文本合并](crates/domain/src/editor.rs)、[任务图](crates/domain/src/jobs.rs)、[服务规则](crates/domain/src/services.rs)、[远端契约](crates/domain/src/remote.rs)|验证证据|
|[gitspace-application](crates/application/src/lib.rs)|`WorkspaceReader`、`preview_workspace`、候选对账、确认登记、切换恢复及[策略复核](crates/application/src/policy.rs)、[文档条件保存](crates/application/src/documents.rs)、[需求用例](crates/application/src/work.rs)、[单仓复核](crates/application/src/history.rs)、[任务树计划](crates/application/src/trees.rs)、[审阅与批注](crates/application/src/review.rs)、[交付门禁](crates/application/src/delivery/gate.rs)、[重开计划](crates/application/src/rounds.rs)、[编辑上下文](crates/application/src/editor.rs)、[任务调度](crates/application/src/jobs.rs)、[服务计划](crates/application/src/services.rs)、[运行对账](crates/application/src/remote.rs)、[验收衔接](crates/application/src/validation.rs)、[工具表](crates/application/src/mcp.rs)、[索引范围](crates/application/src/mcp/index.rs)、[单次批准](crates/application/src/mcp/approval.rs)|核验与恢复|
|[gitspace-git](crates/git/src/lib.rs)|本地 HEAD、公共目录、远端名称和工作树注册、[历史和补丁](crates/git/src/history.rs)、[受控建树和同步](crates/git/src/trees.rs)、[候选索引](crates/git/src/review.rs)、[提交与优选](crates/git/src/delivery.rs)、[单仓动作](crates/git/src/actions.rs)|复用现有历史与对象核对|
|[gitspace-workspace](crates/workspace/src/lib.rs)|`LocalWorkspace`、证据白名单、[新版登记](crates/workspace/src/registry.rs)和[配置版本与审计](crates/workspace/src/registry/policy.rs)、[独立文档根与索引](crates/workspace/src/registry/documents.rs)、[草稿与收据](crates/workspace/src/registry/documents/work.rs)、[检出身份复核](crates/workspace/src/history.rs)、[树绑定与逐步收据](crates/workspace/src/registry/trees.rs)、[审阅锁与前像](crates/workspace/src/registry/review.rs)、[交付收据](crates/workspace/src/registry/delivery.rs)、[原件冻结](crates/workspace/src/registry/rounds.rs)、[源码保存与知识归档](crates/workspace/src/registry/editor.rs)、[任务运行](crates/workspace/src/registry/jobs.rs)、[进程归属](crates/workspace/src/registry/services.rs)、[CLI 适配器](crates/workspace/src/registry/remote.rs)、[验证收据](crates/workspace/src/registry/validation.rs)、[本机授权](crates/workspace/src/registry/mcp.rs) 与 [stdio](crates/workspace/src/registry/mcp/transport.rs)、[单仓收据](crates/workspace/src/registry/actions.rs)、[审批](crates/workspace/src/registry/mcp/approval.rs) 与 [审计](crates/workspace/src/registry/mcp/audit.rs)、[三仓与单仓复演](crates/workspace/tests/registration/replay.rs)|隔离验收|
|[gitspace-desktop](crates/desktop/src/main.rs)|[窗口与会话](crates/desktop/src/preview.rs)、[共享控件](crates/desktop/src/shell.rs)、[候选与详情](crates/desktop/src/repositories.rs)、[配置预览](crates/desktop/src/preview/policy.rs)、[文档与反链](crates/desktop/src/preview/documents.rs)、[信息面板](crates/desktop/src/preview/documents/inspector.rs)、[局部图谱](crates/desktop/src/preview/documents/graph.rs)、[快速切换器](crates/desktop/src/preview/documents/switcher.rs)、[需求首页](crates/desktop/src/preview/work.rs)、[单仓 Git](crates/desktop/src/preview/git.rs)、[逐仓建树](crates/desktop/src/preview/work/trees.rs)、[跨树审阅](crates/desktop/src/preview/work/changes.rs)、[验收与交付](crates/desktop/src/preview/work/delivery.rs)、[轮次与关系](crates/desktop/src/preview/work/rounds.rs)、[编辑分屏](crates/desktop/src/preview/documents/code.rs)、[运维视图](crates/desktop/src/preview/ops.rs)、[服务与终端](crates/desktop/src/preview/ops/services.rs)、[流水线](crates/desktop/src/preview/ops/remote.rs)、[MCP](crates/desktop/src/preview/mcp.rs)、[调试与审批](crates/desktop/src/preview/mcp/approval.rs)|人工验收|

仅登记直属独立主仓。已核实仓的 Git 注册提供挂载、锁定和疑似失效证据。单独的 `.git` 文件无法证明归属，只显示间接标记。子目录软链、隐藏目录、裸仓、深层仓及无法无损表示的登记路径不在当前支持范围。扫描不会沿指针探测旧树业务文件、接管、修剪、安装或运行脚本。

## 接下来的目标

先核对 A01、A02、A22 和 V01 的隔离登记与恢复，再按阶段验收其余用例。七项 [隔离集成](crates/workspace/tests/registration.rs) 仅做编译和 lint，运行、全工作区检查和性能测量均须另行授权。A26 由使用者按 [人工走查](docs/03-实施与验收.md) 核对。

真正的需求单页八步、并行任务上下文隔离与逐目标核对分别由 A23、A24、A25 验证。架构图描述目标设计，不能作为已实现功能清单。
