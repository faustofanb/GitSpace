//! 设置中心单一元数据索引源：提供分类路由、覆写计数与全局搜索/筛选（`全部 | 已覆写 | 冲突`）。

use super::{PolicyScope, SettingsPage, SettingsSection, policy_layer_from};
use gitspace_domain::discovery::{Layer, Override};

/// 设置页左侧搜索快捷过滤模式。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum SettingsFilterMode {
    /// 展示全部匹配项。
    #[default]
    All,
    /// 仅展示当前作用域层存在显式覆写的策略项。
    Overridden,
    /// 仅展示生效测算存在冲突的策略项。
    Conflicted,
}

/// 单条可搜索设置索引项。
#[derive(Clone, Copy, Debug)]
pub(super) struct SettingsIndexEntry {
    pub(super) section: SettingsSection,
    pub(super) title: &'static str,
    pub(super) key: &'static str,
    pub(super) keywords: &'static str,
    pub(super) desc: &'static str,
    pub(super) is_policy: bool,
}

/// 全部 12 个分类下可供检索的设置条目表。
pub(super) const SETTINGS_INDEX: &[SettingsIndexEntry] = &[
    // 通用与外观
    SettingsIndexEntry {
        section: SettingsSection::Appearance,
        title: "主题与艺术底图浓度",
        key: "appearance.theme_preset",
        keywords: "theme dark light backdrop 诗词 浅色 深色 底图",
        desc: "切换浅色/深色主题、底图浓度与诗词印章装饰。",
        is_policy: false,
    },
    SettingsIndexEntry {
        section: SettingsSection::Appearance,
        title: "通知胶囊与动效",
        key: "appearance.capsule",
        keywords: "capsule toast 通知 胶囊 形状 颜色 时长",
        desc: "调整通知胶囊形状、表面材质、配色与自动收起时长。",
        is_policy: false,
    },
    SettingsIndexEntry {
        section: SettingsSection::Appearance,
        title: "字体与字号",
        key: "appearance.font",
        keywords: "font size weight clarity 字体 字号 清晰度 字重",
        desc: "设置页面与代码字体、字号与清晰度（恢复默认仅重置字体）。",
        is_policy: false,
    },
    SettingsIndexEntry {
        section: SettingsSection::Appearance,
        title: "启动行为与默认首页",
        key: "shell.startup_view_mode",
        keywords: "startup default view home 启动 默认 首页 恢复上次",
        desc: "选择启动时恢复上次视图或始终打开指定默认首页。",
        is_policy: false,
    },
    SettingsIndexEntry {
        section: SettingsSection::Appearance,
        title: "退出时运行中服务处置",
        key: "shell.quit_with_active_sessions",
        keywords: "quit exit stop save 退出 服务 终端 自动恢复",
        desc: "设置退出时存在活跃终端/服务的默认处置方式及自动恢复开关。",
        is_policy: false,
    },
    SettingsIndexEntry {
        section: SettingsSection::Appearance,
        title: "通知时间时区与保留条数",
        key: "shell.notify",
        keywords: "notify local utc max 通知 时间 时区 保留",
        desc: "使用本机时区或 UTC 显示通知时间，调整历史条数上限。",
        is_policy: false,
    },
    SettingsIndexEntry {
        section: SettingsSection::Appearance,
        title: "本机性能预算",
        key: "ui_state.cache_budget_mb",
        keywords: "cache concurrency 性能 缓存 并发",
        desc: "控制只读补丁缓存上限与后台并发读取槽位。",
        is_policy: false,
    },
    // Git 与排版
    SettingsIndexEntry {
        section: SettingsSection::GitPrefs,
        title: "差异忽略空白与上下文行数",
        key: "git.diff_context_lines",
        keywords: "diff context whitespace -w 差异 空白 上下文",
        desc: "持久化默认忽略空白差异并配置差异上下文行数（3/5/10）。",
        is_policy: false,
    },
    SettingsIndexEntry {
        section: SettingsSection::GitPrefs,
        title: "远端传输开关",
        key: "git.transfer",
        keywords: "fetch pull push prune tags autostash follow-tags 远端 拉取 推送 标签 自动储藏",
        desc: "配置 --prune、--tags、变基拉取 --autostash 与 --follow-tags。",
        is_policy: false,
    },
    SettingsIndexEntry {
        section: SettingsSection::GitPrefs,
        title: "提交历史列表与列显隐",
        key: "git.page_size",
        keywords: "history page author date sha 历史 分页 作者 日期",
        desc: "配置单页加载条数、相对时间格式与列显示。",
        is_policy: false,
    },
    SettingsIndexEntry {
        section: SettingsSection::GitPrefs,
        title: "工作区与工作树行为",
        key: "git.pure_mode",
        keywords: "pure git reuse tab auto sync init 纯净 复用 页签 工作树 初始化",
        desc: "设置纯净 Git 模式、复用已有页签及建树默认自动同步初始化文件。",
        is_policy: false,
    },
    // 内置终端
    SettingsIndexEntry {
        section: SettingsSection::TerminalPrefs,
        title: "Shell 路径与登录模式",
        key: "terminal.shell_path",
        keywords: "shell zsh bash login -l 终端",
        desc: "配置默认 Shell 程序路径与是否以登录 Shell 启动。",
        is_policy: false,
    },
    SettingsIndexEntry {
        section: SettingsSection::TerminalPrefs,
        title: "语言环境与附加环境变量",
        key: "terminal.env",
        keywords: "lang utf8 env ci claudecode 环境变量 语言",
        desc: "配置 LANG、是否清理 CI/CLAUDECODE 及自定义 KEY=VALUE。",
        is_policy: false,
    },
    SettingsIndexEntry {
        section: SettingsSection::TerminalPrefs,
        title: "回滚行数、独立字体与行高",
        key: "terminal.scrollback_lines",
        keywords: "scrollback font size line height 回滚 字体 字号 行高",
        desc: "设置 PTY 历史回滚行数、独立终端字体字号与行高倍率。",
        is_policy: false,
    },
    SettingsIndexEntry {
        section: SettingsSection::TerminalPrefs,
        title: "默认不换行与虚拟列宽",
        key: "terminal.nowrap",
        keywords: "nowrap wrap cols 换行 横滚 列宽",
        desc: "配置新建工作区默认不换行模式及 PTY 虚拟列宽。",
        is_policy: false,
    },
    SettingsIndexEntry {
        section: SettingsSection::TerminalPrefs,
        title: "Option-as-Meta 与拖选即复制",
        key: "terminal.interaction",
        keywords: "alt option meta copy select 按键 复制",
        desc: "控制 Alt/Option 是否发送 ESC 前缀以及拖选结束是否自动复制。",
        is_policy: false,
    },
    // 外部软件与打开方式
    SettingsIndexEntry {
        section: SettingsSection::ExternalApps,
        title: "全局默认终端与编辑器",
        key: "external.defaults",
        keywords: "editor ide terminal vscode cursor 编辑器 终端 打开方式",
        desc: "设置全局默认打开仓库使用的终端与 IDE，支持自定义软件编辑。",
        is_policy: false,
    },
    SettingsIndexEntry {
        section: SettingsSection::ExternalApps,
        title: "默认编辑器（策略）",
        key: "open.editor",
        keywords: "open editor ide 单仓 编辑器",
        desc: "按全局/工作区/单仓策略覆写仓库默认编辑器。",
        is_policy: true,
    },
    SettingsIndexEntry {
        section: SettingsSection::ExternalApps,
        title: "默认终端（策略）",
        key: "open.terminal",
        keywords: "open terminal 单仓 终端",
        desc: "按全局/工作区/单仓策略覆写仓库默认终端。",
        is_policy: true,
    },
    // 第三方 AI Agent
    SettingsIndexEntry {
        section: SettingsSection::AiAgents,
        title: "默认 AI Agent 与档案管理",
        key: "ai.agents",
        keywords: "claude codex gemini openai api key timeout temperature max_tokens reasoning",
        desc: "配置默认 CLI/API Agent，支持脱敏密钥与原地编辑高级参数。",
        is_policy: false,
    },
    SettingsIndexEntry {
        section: SettingsSection::AiAgents,
        title: "默认提交说明模板与提示词",
        key: "ai.default_commit_template",
        keywords: "commit prompt template 提交 模板 提示词",
        desc: "持久化默认提交说明模板预设与自定义生成提示词。",
        is_policy: false,
    },
    // 快捷键
    SettingsIndexEntry {
        section: SettingsSection::Shortcuts,
        title: "自定义快捷键与冲突校验",
        key: "ui_state.custom_shortcuts",
        keywords: "shortcut keybind 快捷键 冲突",
        desc: "修改窗口、Git 与文档视图快捷键并校验固定导航键冲突。",
        is_policy: false,
    },
    // 发现与提供方
    SettingsIndexEntry {
        section: SettingsSection::Workspace,
        title: "扫描排除目录与提供方",
        key: "scan.exclude",
        keywords: "discovery provider priority exclude 扫描 排除 提供方 预设",
        desc: "管理仓库发现排除目录、自定义提供方优先级与场景预设。",
        is_policy: false,
    },
    // 分支与工作树
    SettingsIndexEntry {
        section: SettingsSection::Worktrees,
        title: "模板放置方式",
        key: "template.placement",
        keywords: "placement fixed ref_only primary upstream 模板 挂载",
        desc: "控制分支模板放置策略（仅引用/固定树/主目录/直取）。",
        is_policy: true,
    },
    SettingsIndexEntry {
        section: SettingsSection::Worktrees,
        title: "固定模板目录",
        key: "template.path",
        keywords: "template path 固定 模板 路径",
        desc: "固定模板工作树相对工作区根的路径模板。",
        is_policy: true,
    },
    SettingsIndexEntry {
        section: SettingsSection::Worktrees,
        title: "默认工作目录",
        key: "checkout.default",
        keywords: "checkout default primary template 默认 检出 工作目录",
        desc: "打开仓库或执行命令时默认选中的工作目录。",
        is_policy: true,
    },
    SettingsIndexEntry {
        section: SettingsSection::Worktrees,
        title: "建树自动同步初始化文件",
        key: "worktree.auto_sync_init_files",
        keywords: "auto sync init copy link env 自动 同步 初始化 配置",
        desc: "控制新建/迁移工作树时是否自动同步 init.copy / init.link。",
        is_policy: true,
    },
    SettingsIndexEntry {
        section: SettingsSection::Worktrees,
        title: "上游同步时机",
        key: "sync.when",
        keywords: "sync when before_create notify 同步 时机",
        desc: "建树前自动同步、仅提醒或逐仓手动选择。",
        is_policy: true,
    },
    SettingsIndexEntry {
        section: SettingsSection::Worktrees,
        title: "上游同步方式",
        key: "sync.method",
        keywords: "sync method merge ff rebase 同步 方式",
        desc: "同步上游模板采用的合流策略。",
        is_policy: true,
    },
    SettingsIndexEntry {
        section: SettingsSection::Worktrees,
        title: "构建生成文件防噪",
        key: "git.generated_files",
        keywords: "generated files auto-imports manifest 生成文件 防噪",
        desc: "匹配构建生成的噪音文件模式列表。",
        is_policy: true,
    },
    SettingsIndexEntry {
        section: SettingsSection::Worktrees,
        title: "任务工作树路径",
        key: "task.path",
        keywords: "task path worktree 任务 路径",
        desc: "支持 {id} {round} {slug} {repo} {date} 占位符。",
        is_policy: true,
    },
    SettingsIndexEntry {
        section: SettingsSection::Worktrees,
        title: "任务分支名模板",
        key: "task.branch",
        keywords: "task branch feature 分支 模板",
        desc: "隔离任务树的新分支命名模板。",
        is_policy: true,
    },
    SettingsIndexEntry {
        section: SettingsSection::Worktrees,
        title: "需求简述风格",
        key: "task.slug_style",
        keywords: "slug style zh ascii 简述 风格",
        desc: "决定 {slug} 沿用文档简称、简短中文或英文短标。",
        is_policy: true,
    },
    SettingsIndexEntry {
        section: SettingsSection::Worktrees,
        title: "简述最大字数",
        key: "task.slug_max_chars",
        keywords: "slug max chars 字数 长度",
        desc: "限制 {slug} 字符数（4–32 字）。",
        is_policy: true,
    },
    SettingsIndexEntry {
        section: SettingsSection::Worktrees,
        title: "上游基准分支",
        key: "role.upstream",
        keywords: "role upstream 上游 分支",
        desc: "指定仓库默认上游基准分支。",
        is_policy: true,
    },
    SettingsIndexEntry {
        section: SettingsSection::Worktrees,
        title: "模板分支角色",
        key: "role.template",
        keywords: "role template 模板 分支",
        desc: "指定仓库模板分支名称。",
        is_policy: true,
    },
    SettingsIndexEntry {
        section: SettingsSection::Worktrees,
        title: "模板派生来源",
        key: "base.template",
        keywords: "base template 派生 基线",
        desc: "默认派生来源（如 upstream）。",
        is_policy: true,
    },
    SettingsIndexEntry {
        section: SettingsSection::Worktrees,
        title: "建树复制白名单",
        key: "init.copy",
        keywords: "init copy env 初始化 复制 白名单",
        desc: "建树时从主检出复制的已忽略文件列表。",
        is_policy: true,
    },
    SettingsIndexEntry {
        section: SettingsSection::Worktrees,
        title: "建树软链白名单",
        key: "init.link",
        keywords: "init link symlink 初始化 软链 白名单",
        desc: "建树时创建符号链接指向主检出的已忽略文件列表。",
        is_policy: true,
    },
    SettingsIndexEntry {
        section: SettingsSection::Worktrees,
        title: "依赖安装命令",
        key: "installer",
        keywords: "installer pnpm npm cargo maven 安装 依赖",
        desc: "受管任务树执行的依赖安装命令参数列表。",
        is_policy: true,
    },
    SettingsIndexEntry {
        section: SettingsSection::Worktrees,
        title: "自定义初始化命令",
        key: "init.command",
        keywords: "init command 初始化 命令",
        desc: "依赖安装前可选执行的结构化初始化命令。",
        is_policy: true,
    },
    // 文档与知识库
    SettingsIndexEntry {
        section: SettingsSection::Documents,
        title: "文档库位置与结构命名",
        key: "documents.layout",
        keywords: "vault root requirements knowledge prefix folder 文档 路径 目录 前缀",
        desc: "配置文档根路径、需求/知识子目录、模板与排除隐藏目录。",
        is_policy: false,
    },
    SettingsIndexEntry {
        section: SettingsSection::Documents,
        title: "文档正文模板",
        key: "documents.templates",
        keywords: "requirement_template knowledge_template 正文 模板",
        desc: "配置新建需求与知识文档的默认正文模板。",
        is_policy: false,
    },
    SettingsIndexEntry {
        section: SettingsSection::Documents,
        title: "阅读、自动保存与工作台默认",
        key: "documents.autosave",
        keywords: "autosave view mode grouping workbench board 自动保存 视图 分组 看板",
        desc: "配置文档默认视图/分组/右侧栏、自动暂存开关间隔与需求工作台默认布局。",
        is_policy: false,
    },
    // 工作流与交付
    SettingsIndexEntry {
        section: SettingsSection::Delivery,
        title: "默认需求工作流模式",
        key: "workflow.mode",
        keywords: "workflow mode lite lightweight standard strict 轻量 受管 工作流 模式 升级",
        desc: "控制新需求默认创建为轻量跟踪还是受管研发（默认轻量优先，支持按工作量升级）。",
        is_policy: true,
    },
    SettingsIndexEntry {
        section: SettingsSection::Delivery,
        title: "需求立项必须人工审核",
        key: "workflow.require_manual_project_approval",
        keywords: "approval project manual 审核 立项 人工",
        desc: "仅支持全局默认层或工作区层设置。",
        is_policy: true,
    },
    SettingsIndexEntry {
        section: SettingsSection::Delivery,
        title: "发布目标分支",
        key: "delivery.targets",
        keywords: "delivery targets 发布 目标 分支",
        desc: "交付时允许发布的目标分支列表。",
        is_policy: true,
    },
    SettingsIndexEntry {
        section: SettingsSection::Delivery,
        title: "交付前置要求",
        key: "delivery.requires",
        keywords: "delivery requires gate 交付 前置 门禁",
        desc: "交付前须满足的任务/流水线/产物/健康检查标识列表。",
        is_policy: true,
    },
    SettingsIndexEntry {
        section: SettingsSection::Delivery,
        title: "目标交付环境",
        key: "delivery.environment",
        keywords: "delivery environment env 环境",
        desc: "交付关联的目标环境标识。",
        is_policy: true,
    },
    SettingsIndexEntry {
        section: SettingsSection::Delivery,
        title: "业务提交消息模板",
        key: "delivery.business",
        keywords: "delivery business commit template 业务 提交 模板",
        desc: "业务轨道提交消息格式模板。",
        is_policy: true,
    },
    SettingsIndexEntry {
        section: SettingsSection::Delivery,
        title: "测试提交类别",
        key: "delivery.test_type",
        keywords: "delivery test type 测试 提交 类型",
        desc: "测试轨道提交使用的前缀类型。",
        is_policy: true,
    },
    SettingsIndexEntry {
        section: SettingsSection::Delivery,
        title: "测试提交说明标识",
        key: "delivery.test_body",
        keywords: "delivery test body 测试 标识",
        desc: "测试轨道提交正文标记。",
        is_policy: true,
    },
    SettingsIndexEntry {
        section: SettingsSection::Delivery,
        title: "测试文件路径匹配",
        key: "delivery.tests",
        keywords: "delivery tests glob 测试 路径",
        desc: "识别测试轨变更的文件路径或 glob 列表。",
        is_policy: true,
    },
    SettingsIndexEntry {
        section: SettingsSection::Delivery,
        title: "禁止提交的私有文件",
        key: "delivery.private",
        keywords: "delivery private secret env 私有 文件 排除",
        desc: "交付前拦截提交的敏感或私有文件模式列表。",
        is_policy: true,
    },
    SettingsIndexEntry {
        section: SettingsSection::Delivery,
        title: "验收门禁模式",
        key: "delivery.validation",
        keywords: "delivery validation both test manual 验收 门禁",
        desc: "双检、仅测试或仅人工。",
        is_policy: true,
    },
    SettingsIndexEntry {
        section: SettingsSection::Delivery,
        title: "结案后工作树处置",
        key: "delivery.cleanup",
        keywords: "delivery cleanup remove keep 结案 清理 工作树",
        desc: "按次选择、保留或自动移除已交付工作树。",
        is_policy: true,
    },
    // MCP 与权限
    SettingsIndexEntry {
        section: SettingsSection::Mcp,
        title: "MCP 导出默认作用域模式",
        key: "mcp.export_scope_mode",
        keywords: "mcp export scope pinned cwd multi 导出 作用域 隔离",
        desc: "控制复制/导出 MCP 配置时采用锁定本区、按目录隔离或多工作区。",
        is_policy: false,
    },
    SettingsIndexEntry {
        section: SettingsSection::Mcp,
        title: "审计保留天数",
        key: "mcp.audit_days",
        keywords: "mcp audit days 审计 保留 天数",
        desc: "本机 MCP 调用审计日志留存周期（1–365 天）。",
        is_policy: true,
    },
    SettingsIndexEntry {
        section: SettingsSection::Mcp,
        title: "会话超时（分钟）",
        key: "mcp.timeout_minutes",
        keywords: "mcp timeout minutes 超时 分钟",
        desc: "临时 MCP 会话及套接字读取超时（5–480 分钟）。",
        is_policy: true,
    },
    SettingsIndexEntry {
        section: SettingsSection::Mcp,
        title: "审阅快照上限",
        key: "review.snapshot_bytes",
        keywords: "review snapshot bytes 快照 上限 字节",
        desc: "单次审阅共享快照最大字节数（最高 1 MiB）。",
        is_policy: true,
    },
    SettingsIndexEntry {
        section: SettingsSection::Mcp,
        title: "工作区 AI 协作提示词",
        key: "mcp.prompt",
        keywords: "mcp prompt 提示词 协作",
        desc: "注入 workspace_overview 返回体 workspace_prompt 字段（≤ 2048 字节）。",
        is_policy: true,
    },
    SettingsIndexEntry {
        section: SettingsSection::Mcp,
        title: "允许调用的 MCP 工具",
        key: "mcp.tools",
        keywords: "mcp tools 工具 白名单",
        desc: "限制外部客户端可见的 MCP 工具集合。",
        is_policy: true,
    },
    SettingsIndexEntry {
        section: SettingsSection::Mcp,
        title: "能力权限上限",
        key: "permissions",
        keywords: "permissions 权限 收窄",
        desc: "逐层收窄工作区与单仓可执行操作权限。",
        is_policy: true,
    },
    SettingsIndexEntry {
        section: SettingsSection::Mcp,
        title: "单仓 Git 动作白名单",
        key: "git.actions",
        keywords: "git actions 白名单 动作",
        desc: "限制单仓可执行 Git 操作集合。",
        is_policy: true,
    },
    // 运维与 CI/CD
    SettingsIndexEntry {
        section: SettingsSection::Automation,
        title: "命令校验严格度",
        key: "ops.command_policy",
        keywords: "ops command policy strict dev unrestricted 校验 严格 自由",
        desc: "控制仓库命令与脚本的安全校验模式。",
        is_policy: true,
    },
    SettingsIndexEntry {
        section: SettingsSection::Automation,
        title: "MCP 新增命令须先激活策略",
        key: "ops.require_command_activation",
        keywords: "ops activation mcp 激活 策略",
        desc: "仅支持全局默认层或工作区层设置。",
        is_policy: true,
    },
    SettingsIndexEntry {
        section: SettingsSection::Automation,
        title: "额外允许的可执行文件",
        key: "ops.allowed_executables",
        keywords: "ops allowed executables 白名单 可执行",
        desc: "在当前校验模式下额外放行的可执行文件名列表。",
        is_policy: true,
    },
    SettingsIndexEntry {
        section: SettingsSection::Automation,
        title: "运维运行资源与超时偏好",
        key: "ops.runtime_prefs",
        keywords: "timeout heap node jvm vm pressure log 超时 堆内存 压力 日志",
        desc: "配置默认命令超时、Node/JVM 堆上限、内存压力保护与日志缓冲行数。",
        is_policy: false,
    },
    SettingsIndexEntry {
        section: SettingsSection::Automation,
        title: "任务、服务、终端与依赖探针",
        key: "job.service.terminal.needs.port.probe.endpoint",
        keywords: "job service terminal pipeline needs port probe endpoint 任务 服务 终端 探针 端口 依赖",
        desc: "原地增删改构建任务、本地服务、终端命令、流水线与依赖/端口/探针/端点。",
        is_policy: false,
    },
];

/// 将任意策略键准确路由到对应的设置分类（修复旧版 `git.generated_files` / `installer` / `open.*` 错位）。
pub(super) fn section_for_policy_key(key: &str) -> SettingsSection {
    if key.starts_with("job.")
        || key.starts_with("service.")
        || key.starts_with("terminal.")
        || key.starts_with("port.")
        || key.starts_with("probe.")
        || key.starts_with("endpoint.")
        || key.starts_with("needs.")
        || key.starts_with("pipeline.")
        || key.starts_with("ops.")
        || key.starts_with("cicd.")
    {
        SettingsSection::Automation
    } else if key.starts_with("mcp.")
        || key.starts_with("review.")
        || matches!(key, "permissions" | "git.actions")
    {
        SettingsSection::Mcp
    } else if key.starts_with("delivery.") || key.starts_with("workflow.") {
        SettingsSection::Delivery
    } else if key.starts_with("open.") {
        SettingsSection::ExternalApps
    } else if key.starts_with("tool.") {
        SettingsSection::Workspace
    } else {
        // 含 template.* / checkout.default / worktree.* / sync.* / task.* / role.* / base.* /
        // init.* / installer / git.generated_files / branch.pattern.*
        SettingsSection::Worktrees
    }
}

/// 判断某策略键是否属于指定设置分类。
pub(super) fn key_belongs_to_section(key: &str, section: SettingsSection) -> bool {
    section_for_policy_key(key) == section
}

/// 统计某分类在当前三层作用域下有多少显式覆写项。
pub(super) fn section_override_count(page: &SettingsPage, section: SettingsSection) -> usize {
    let layer: Option<&Layer> = policy_layer_from(&page.global_policy, &page.policy, &page.scope);
    match section {
        SettingsSection::Workspace => {
            usize::from(page.discovery.workspace.contains_key("scan.exclude"))
                + page.discovery.providers.len()
        }
        SettingsSection::ExternalApps => {
            layer.map_or(0, |l| l.keys().filter(|k| k.starts_with("open.")).count())
        }
        SettingsSection::Worktrees
        | SettingsSection::Delivery
        | SettingsSection::Mcp
        | SettingsSection::Automation => layer.map_or(0, |l| {
            l.keys()
                .filter(|k| key_belongs_to_section(k, section))
                .count()
        }),
        _ => 0,
    }
}

/// 判断某策略键在最新生效预览中是否存在任一仓库冲突。
pub(super) fn policy_key_conflicted(page: &SettingsPage, key: &str) -> bool {
    page.preview.as_ref().is_some_and(|plan| {
        plan.repositories().iter().any(|row| {
            let repo_match = match &page.scope {
                PolicyScope::Repo(r) => row.checkout.relative_path.to_str() == Some(r.as_str()),
                _ => true,
            };
            repo_match
                && row
                    .proposed
                    .fields
                    .get(key)
                    .is_some_and(|f| f.conflict.is_some())
        })
    })
}

/// 按关键词与筛选模式检索全部设置索引项（大小写不敏感子串匹配标题、键、关键词与说明）。
pub(super) fn search_entries(
    query: &str,
    filter: SettingsFilterMode,
    page: &SettingsPage,
) -> Vec<&'static SettingsIndexEntry> {
    let q = query.trim().to_ascii_lowercase();
    let layer = policy_layer_from(&page.global_policy, &page.policy, &page.scope);
    let prefix_overridden = |key: &str| -> bool {
        let prefix = key.trim_end_matches('*');
        if !key.ends_with('*') && !key.ends_with('.') {
            return false;
        }
        layer.is_some_and(|l| {
            l.iter()
                .any(|(k, ov)| k.starts_with(prefix) && !matches!(ov, Override::Inherit))
        })
    };
    let prefix_conflicted = |key: &str| -> bool {
        let prefix = key.trim_end_matches('*');
        if !key.ends_with('*') && !key.ends_with('.') {
            return false;
        }
        page.preview.as_ref().is_some_and(|plan| {
            plan.repositories().iter().any(|row| {
                let repo_match = match &page.scope {
                    PolicyScope::Repo(r) => row.checkout.relative_path.to_str() == Some(r.as_str()),
                    _ => true,
                };
                repo_match
                    && row
                        .proposed
                        .fields
                        .iter()
                        .any(|(k, f)| k.starts_with(prefix) && f.conflict.is_some())
            })
        })
    };
    SETTINGS_INDEX
        .iter()
        .filter(|e| {
            match filter {
                SettingsFilterMode::All => {}
                SettingsFilterMode::Overridden => {
                    let is_dynamic = e.key.ends_with('*') || e.key.ends_with('.');
                    if !e.is_policy && !is_dynamic {
                        return false;
                    }
                    let is_ov = if is_dynamic {
                        prefix_overridden(e.key)
                    } else {
                        layer
                            .and_then(|l| l.get(e.key))
                            .is_some_and(|ov| !matches!(ov, Override::Inherit))
                    };
                    if !is_ov {
                        return false;
                    }
                }
                SettingsFilterMode::Conflicted => {
                    let is_dynamic = e.key.ends_with('*') || e.key.ends_with('.');
                    if !e.is_policy && !is_dynamic {
                        return false;
                    }
                    let hit = if is_dynamic {
                        prefix_conflicted(e.key)
                    } else {
                        policy_key_conflicted(page, e.key)
                    };
                    if !hit {
                        return false;
                    }
                }
            }
            if q.is_empty() {
                return true;
            }
            e.title.to_ascii_lowercase().contains(&q)
                || e.key.to_ascii_lowercase().contains(&q)
                || e.keywords.to_ascii_lowercase().contains(&q)
                || e.desc.to_ascii_lowercase().contains(&q)
                || e.section.title().to_ascii_lowercase().contains(&q)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn section_routing_fixes_previously_misrouted_keys() {
        assert_eq!(
            section_for_policy_key("git.generated_files"),
            SettingsSection::Worktrees
        );
        assert_eq!(
            section_for_policy_key("installer"),
            SettingsSection::Worktrees
        );
        assert_eq!(
            section_for_policy_key("checkout.default"),
            SettingsSection::Worktrees
        );
        assert_eq!(
            section_for_policy_key("worktree.auto_sync_init_files"),
            SettingsSection::Worktrees
        );
        assert_eq!(
            section_for_policy_key("open.editor"),
            SettingsSection::ExternalApps
        );
        assert_eq!(
            section_for_policy_key("open.terminal"),
            SettingsSection::ExternalApps
        );
        assert_eq!(
            section_for_policy_key("delivery.requires"),
            SettingsSection::Delivery
        );
        assert_eq!(section_for_policy_key("mcp.prompt"), SettingsSection::Mcp);
        assert_eq!(
            section_for_policy_key("ops.command_policy"),
            SettingsSection::Automation
        );
        assert_eq!(
            section_for_policy_key("needs.build"),
            SettingsSection::Automation
        );
        assert_eq!(
            section_for_policy_key("port.dev"),
            SettingsSection::Automation
        );
        assert_eq!(
            section_for_policy_key("probe.dev"),
            SettingsSection::Automation
        );
        assert_eq!(
            section_for_policy_key("endpoint.dev"),
            SettingsSection::Automation
        );
    }
}
