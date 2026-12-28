//! 应用与工作区设置中心。采用原生三栏布局（分类导航 + 分组卡片表单 + 实时生效预览与来源追溯），
//! 支持偏好设置即时持久化、四级自动配置差量覆盖、JSON 原文双向同步与模板路径实时试算。

mod appearance;
mod external_ai;
mod git_prefs;
mod mcp_automation;
mod workspace_policy;

use super::*;
use crate::preview::git::DEFAULT_REF_GROUPS;
use gitspace_application::{
    documents::DocumentStore,
    policy::{confirm_policy, preview_policy},
};
use gitspace_domain::{
    discovery::{DiscoveryConfig, Layer, Override, Provider},
    documents::{
        DEFAULT_EXCLUDE_DIRS, DEFAULT_SCRIPT_EXTENSIONS, EXTRA_SCRIPT_EXTENSION_PRESETS,
        ExtraDocDir, SessionDocSlot,
    },
    history::GitAction,
    policy::{Operation, Pack, Policy},
};
use gitspace_workspace::{DocSettingsDraft, IndexStats, VaultStatus};
use gpui_kit::component::{
    checkbox::Checkbox,
    input::{Editor, EditorState, Input, InputEvent, InputState, Textarea, TextareaState},
    resizable::{ResizableState, h_resizable, resizable_panel},
    switch::Switch,
};
use std::collections::BTreeSet;

/// 设置左侧分类（分为「偏好设置」与「工作区自动配置」两组）。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum SettingsSection {
    #[default]
    Appearance,
    GitPrefs,
    ExternalApps,
    AiAgents,
    Shortcuts,
    Workspace,
    Worktrees,
    Documents,
    Delivery,
    Mcp,
    Automation,
}

impl SettingsSection {
    fn pref_items() -> &'static [(Self, &'static str, &'static str)] {
        &[
            (Self::Appearance, "通用与外观", "sliders-horizontal"),
            (Self::GitPrefs, "Git 与排版", "git-graph"),
            (Self::ExternalApps, "外部软件与终端", "app-window"),
            (Self::AiAgents, "第三方 AI Agent", "bot"),
            (Self::Shortcuts, "快捷键", "command"),
        ]
    }

    fn policy_items() -> &'static [(Self, &'static str, &'static str)] {
        &[
            (Self::Workspace, "发现与提供方", "folder-git-2"),
            (Self::Worktrees, "分支与工作树", "git-branch"),
            (Self::Documents, "文档与知识库", "book-open"),
            (Self::Delivery, "工作流与交付", "git-pull-request"),
            (Self::Mcp, "MCP 与权限", "shield-check"),
            (Self::Automation, "运维与 CI/CD", "cpu"),
        ]
    }

    fn title(self) -> &'static str {
        match self {
            Self::Appearance => "通用与外观",
            Self::GitPrefs => "Git 与排版",
            Self::ExternalApps => "外部软件与终端",
            Self::AiAgents => "第三方 AI Agent",
            Self::Shortcuts => "快捷键",
            Self::Workspace => "发现与提供方",
            Self::Worktrees => "分支与工作树",
            Self::Documents => "文档与知识库",
            Self::Delivery => "工作流与交付",
            Self::Mcp => "MCP 与权限",
            Self::Automation => "运维与 CI/CD",
        }
    }

    fn subtitle(self) -> &'static str {
        match self {
            Self::Appearance => "主题、启动默认视图与本机性能预算，修改后即时生效。",
            Self::GitPrefs => "差异展示、提交历史列、引用栏分组与排序偏好。",
            Self::ExternalApps => {
                "配置全局默认终端与编辑器、自定义第三方软件，并按仓库覆盖打开方式。"
            }
            Self::AiAgents => {
                "配置本机 CLI Agent（Claude/Codex/Gemini 等）或 OpenAI 兼容接口，供 AI 生成提交说明等能力调用。"
            }
            Self::Shortcuts => "窗口、工作区标签与 Git 操作常用快捷键。",
            Self::Workspace => "仓库扫描排除目录与自定义自动装配提供方。",
            Self::Worktrees => "预设包、模板挂载方式、任务分支与工作树命名规则。",
            Self::Documents => "文档库位置、目录结构、挂载目录、脚本支持与本地索引维护。",
            Self::Delivery => "研发工作流模式、分轨提交消息模板、验收门禁与结案清理规则。",
            Self::Mcp => "MCP 可用工具、会话参数、能力权限上限与单仓 Git 动作白名单。",
            Self::Automation => "构建检查任务、本地服务、终端与 CI/CD 流水线适配器。",
        }
    }

    fn has_raw(self) -> bool {
        matches!(
            self,
            Self::Workspace
                | Self::Worktrees
                | Self::Documents
                | Self::Delivery
                | Self::Mcp
                | Self::Automation
        )
    }

    fn shows_inspector(self) -> bool {
        self.has_raw()
    }
}

/// 表单内复用的轻量输入框组，避免渲染线程重建实体。
struct FormInputs {
    exclude_dir: Entity<InputState>,
    prov_id: Entity<InputState>,
    prov_field: Entity<InputState>,
    prov_req: Entity<InputState>,
    prov_val: Entity<InputState>,
    field_text: Entity<InputState>,
    active_key: String,
    active_as_list: bool,
    gen_file_input: Entity<InputState>,
    doc_root: Entity<InputState>,
    doc_req: Entity<InputState>,
    doc_know: Entity<InputState>,
    doc_primary: Entity<InputState>,
    doc_review: Entity<InputState>,
    doc_prefix: Entity<InputState>,
    doc_folder: Entity<InputState>,
    doc_archive: Entity<InputState>,
    doc_session_width: Entity<InputState>,
    doc_session_start: Entity<InputState>,
    doc_session_sep: Entity<InputState>,
    doc_slot_name: Entity<InputState>,
    doc_slot_ext: Entity<InputState>,
    doc_project_dirs: Entity<InputState>,
    doc_exclude_dirs: Entity<InputState>,
    doc_hidden_dirs: Entity<InputState>,
    doc_extra_label: Entity<InputState>,
    doc_extra_path: Entity<InputState>,
    doc_script_exts: Entity<InputState>,
    auto_id: Entity<InputState>,
    auto_args: Entity<InputState>,
    ops_global_allow_exec: Entity<InputState>,
    ops_allow_exec: Entity<InputState>,
    app_args: Entity<InputState>,
    ai_cli_args: Entity<InputState>,
    ai_api_name: Entity<InputState>,
    ai_api_url: Entity<InputState>,
    ai_api_model: Entity<InputState>,
    ai_api_key_env: Entity<InputState>,
    ai_api_key_raw: Entity<InputState>,
    ai_commit_prompt: Entity<TextareaState>,
    ui_font: Entity<InputState>,
    code_font: Entity<InputState>,
    capsule_hex: Entity<InputState>,
}

impl FormInputs {
    fn new(w: &mut Window, cx: &mut Context<WorkspacePreview>) -> Self {
        Self {
            exclude_dir: cx.new(|cx| InputState::new(w, cx).placeholder("目录名，如 cache")),
            prov_id: cx.new(|cx| InputState::new(w, cx).placeholder("提供方 ID，如 team-node")),
            prov_field: cx.new(|cx| InputState::new(w, cx).placeholder("字段，如 tool.node")),
            prov_req: cx.new(|cx| InputState::new(w, cx).placeholder("条件文件，逗号分隔")),
            prov_val: cx.new(|cx| InputState::new(w, cx).placeholder("取值，逗号分隔")),
            field_text: cx
                .new(|cx| InputState::new(w, cx).placeholder("输入取值（列表用逗号分隔）")),
            active_key: String::new(),
            active_as_list: false,
            gen_file_input: cx.new(|cx| {
                InputState::new(w, cx).placeholder("相对路径或 glob，如 src/auto-imports.d.ts")
            }),
            doc_root: cx
                .new(|cx| InputState::new(w, cx).placeholder("留空默认 <工作区>/.gitspace-vault")),
            doc_req: cx.new(|cx| InputState::new(w, cx).default_value("需求")),
            doc_know: cx.new(|cx| InputState::new(w, cx).default_value("知识")),
            doc_primary: cx.new(|cx| InputState::new(w, cx).default_value("需求.md")),
            doc_review: cx.new(|cx| InputState::new(w, cx).default_value("review-notes.md")),
            doc_prefix: cx.new(|cx| InputState::new(w, cx).placeholder("如 REQ")),
            doc_folder: cx.new(|cx| InputState::new(w, cx).placeholder("默认 {id}__{slug}")),
            doc_archive: cx.new(|cx| InputState::new(w, cx).placeholder("默认 归档")),
            doc_session_width: cx.new(|cx| InputState::new(w, cx).default_value("2")),
            doc_session_start: cx.new(|cx| InputState::new(w, cx).default_value("1")),
            doc_session_sep: cx.new(|cx| InputState::new(w, cx).default_value("-")),
            doc_slot_name: cx.new(|cx| InputState::new(w, cx).placeholder("名称，如 调研分析")),
            doc_slot_ext: cx.new(|cx| InputState::new(w, cx).placeholder("md/sql")),
            doc_project_dirs: cx
                .new(|cx| InputState::new(w, cx).placeholder("如 docs, architecture")),
            doc_exclude_dirs: cx.new(|cx| InputState::new(w, cx).placeholder("如 .obsidian, tmp")),
            doc_hidden_dirs: cx
                .new(|cx| InputState::new(w, cx).placeholder("默认隐藏目录，逗号分隔")),
            doc_extra_label: cx.new(|cx| InputState::new(w, cx).placeholder("显示名，如 SQL 脚本")),
            doc_extra_path: cx.new(|cx| InputState::new(w, cx).placeholder("相对路径或绝对路径")),
            doc_script_exts: cx.new(|cx| {
                InputState::new(w, cx).placeholder("留空使用默认：sql, sh, py, yaml, toml, http")
            }),
            auto_id: cx.new(|cx| InputState::new(w, cx).placeholder("标识，如 build 或 ci")),
            auto_args: cx.new(|cx| {
                InputState::new(w, cx).placeholder("参数，空格分隔（如 test cargo test）")
            }),
            ops_global_allow_exec: cx.new(|cx| {
                InputState::new(w, cx)
                    .placeholder("全局额外允许的可执行文件名，支持逗号或空格分隔（如 rtk, jq）")
            }),
            ops_allow_exec: cx.new(|cx| {
                InputState::new(w, cx).placeholder(
                    "当前作用域额外允许的可执行文件名，支持逗号或空格分隔（如 rtk, jq）",
                )
            }),
            app_args: cx.new(|cx| {
                InputState::new(w, cx).placeholder("可选参数模板（支持 {dir} {repo} {branch}）")
            }),
            ai_cli_args: cx.new(|cx| {
                InputState::new(w, cx).placeholder("可选参数模板（支持 {prompt}，留空自动推断）")
            }),
            ai_api_name: cx.new(|cx| InputState::new(w, cx).placeholder("名称，如 DeepSeek")),
            ai_api_url: cx.new(|cx| {
                InputState::new(w, cx).placeholder("Base URL，如 https://api.openai.com/v1")
            }),
            ai_api_model: cx.new(|cx| InputState::new(w, cx).placeholder("模型名，如 gpt-4o-mini")),
            ai_api_key_env: cx.new(|cx| {
                InputState::new(w, cx).placeholder("推荐：环境变量名，如 OPENAI_API_KEY")
            }),
            ai_api_key_raw: cx
                .new(|cx| InputState::new(w, cx).placeholder("或直接填入 API Key（0600 落盘）")),
            ai_commit_prompt: cx.new(|cx| {
                TextareaState::new(w, cx)
                    .rows(5)
                    .default_value(gitspace_workspace::default_commit_prompt())
            }),
            ui_font: cx.new(|cx| InputState::new(w, cx).placeholder("留空使用系统默认字体")),
            code_font: cx
                .new(|cx| InputState::new(w, cx).placeholder("留空使用默认等宽字体 Menlo")),
            capsule_hex: cx.new(|cx| InputState::new(w, cx).placeholder("#6366f1")),
        }
    }

    fn sync_docs(&self, d: &DocSettingsDraft, w: &mut Window, cx: &mut Context<WorkspacePreview>) {
        let root = d.root.clone().unwrap_or_default();
        self.doc_root.update(cx, |s, cx| s.set_value(root, w, cx));
        self.doc_req.update(cx, |s, cx| {
            s.set_value(d.layout.requirements.clone(), w, cx)
        });
        self.doc_know
            .update(cx, |s, cx| s.set_value(d.layout.knowledge.clone(), w, cx));
        self.doc_primary
            .update(cx, |s, cx| s.set_value(d.layout.primary.clone(), w, cx));
        self.doc_review
            .update(cx, |s, cx| s.set_value(d.layout.review.clone(), w, cx));
        self.doc_prefix
            .update(cx, |s, cx| s.set_value(d.layout.id_prefix.clone(), w, cx));
        self.doc_folder.update(cx, |s, cx| {
            s.set_value(d.layout.folder_pattern.clone(), w, cx)
        });
        self.doc_archive
            .update(cx, |s, cx| s.set_value(d.layout.archive_dir.clone(), w, cx));
        self.doc_session_width.update(cx, |s, cx| {
            s.set_value(d.layout.session_docs.number_width.to_string(), w, cx)
        });
        self.doc_session_start.update(cx, |s, cx| {
            s.set_value(d.layout.session_docs.start_index.to_string(), w, cx)
        });
        self.doc_session_sep.update(cx, |s, cx| {
            s.set_value(d.layout.session_docs.separator.clone(), w, cx)
        });
        self.doc_project_dirs.update(cx, |s, cx| {
            s.set_value(d.layout.project_dirs.join(", "), w, cx)
        });
        self.doc_exclude_dirs.update(cx, |s, cx| {
            s.set_value(d.layout.exclude_dirs.join(", "), w, cx)
        });
        self.doc_hidden_dirs.update(cx, |s, cx| {
            s.set_value(d.layout.hidden_dirs.join(", "), w, cx)
        });
        self.doc_script_exts.update(cx, |s, cx| {
            s.set_value(d.layout.script_extensions.join(", "), w, cx)
        });
    }
}

/// 单工作区设置页状态。配置文件编辑仅针对当前工作区，绝不跨区写入。
pub(super) struct SettingsPage {
    section: SettingsSection,
    panes: Entity<ResizableState>,
    raw_mode: bool,
    show_inspector: bool,
    /// `None` 表示工作区层，`Some(rel_path)` 表示单仓覆盖层。
    scope_repo: Option<String>,
    discovery: DiscoveryConfig,
    pub(super) policy: Policy,
    pub(super) policy_baseline: Option<Policy>,
    pub(super) global_policy: Layer,
    pub(super) global_policy_fp: Option<gitspace_application::policy::Fingerprint>,
    pub(super) global_policy_error: Option<String>,
    pub(super) global_save_seq: u64,
    pub(super) effective_manual_approval: (bool, String),
    pub(super) effective_ops_command_policy: (gitspace_domain::jobs::CommandPolicy, String),
    pub(super) effective_ops_require_activation: (bool, String),
    docs: DocSettingsDraft,
    doc_index_stats: Option<IndexStats>,
    external_apps: gitspace_workspace::ExternalAppsConfig,
    /// 后台异步探测缓存的可用外部软件列表（避免 `render()` 内执行数十次 `stat()`）。
    cached_available_apps: Vec<gitspace_workspace::ExternalApp>,
    /// 后台异步解析的各仓库打开方式缓存。
    cached_repo_openers: BTreeMap<String, gitspace_workspace::ResolvedOpeners>,
    probing_apps: bool,
    ai_agents: gitspace_workspace::AiAgentsConfig,
    /// 后台异步探测缓存的可用 AI Agent 列表（避免 `render()` 内触发 `mdfind`/登录 Shell）。
    cached_available_agents: Vec<gitspace_workspace::AiAgentProfile>,
    probing_agents: bool,
    appearance: gitspace_workspace::AppearanceConfig,
    installed_fonts: Arc<Vec<String>>,
    ai_api_kind: gitspace_workspace::AiAgentKind,
    ai_testing: bool,
    preview: Option<PolicyPlan>,
    preview_loading: bool,
    repo_branches: BTreeMap<String, Vec<String>>,
    repo_checkouts: BTreeMap<String, Vec<gitspace_workspace::CheckoutOption>>,
    discovery_editor: Entity<EditorState>,
    policy_editor: Entity<EditorState>,
    documents_editor: Entity<EditorState>,
    inputs: FormInputs,
    _field_text_sub: Subscription,
    loaded: bool,
    notice: Option<(String, bool)>,
}

/// 全部受策略控制的 17 项权限及其中文分组。
const PERMISSION_GROUPS: &[(&str, &[(Operation, &str)])] = &[
    (
        "工作树与 Git",
        &[
            (Operation::Mount, "挂载工作树"),
            (Operation::Sync, "同步模板"),
            (Operation::Rebase, "变基改写"),
            (Operation::SingleGit, "单仓写操作"),
            (Operation::Reorder, "重排/修补未推送"),
        ],
    ),
    (
        "构建与运行",
        &[
            (Operation::Install, "依赖安装"),
            (Operation::Compile, "最小编译"),
            (Operation::Check, "静态检查"),
            (Operation::Test, "执行测试"),
            (Operation::Package, "产物打包"),
            (Operation::Service, "本地服务"),
            (Operation::Terminal, "交互终端"),
        ],
    ),
    (
        "MCP 与远端 CI/CD",
        &[
            (Operation::McpRead, "MCP 读取"),
            (Operation::McpReply, "回应批注"),
            (Operation::McpEdit, "提案编辑"),
            (Operation::Pipeline, "流水线查询"),
            (Operation::Trigger, "流水线触发"),
        ],
    ),
];

/// MCP 工具全集与中文名。
const MCP_TOOLS: &[(&str, &str)] = &[
    ("request", "需求正文"),
    ("policy", "生效策略"),
    ("review", "审阅清单"),
    ("diff", "文件差异"),
    ("reply", "回应批注"),
    ("propose", "编辑提案"),
    ("proposal_status", "提案状态"),
    ("cancel", "取消提案"),
];

/// 单仓 Git 动作按领域分组，避免纯黑胶囊墙。
const GIT_ACTION_GROUPS: &[(&str, &[GitAction])] = &[
    (
        "暂存与提交",
        &[
            GitAction::Stage,
            GitAction::Unstage,
            GitAction::StageAll,
            GitAction::UnstageAll,
            GitAction::DiscardFile,
            GitAction::CommitIndex,
            GitAction::AmendCommit,
        ],
    ),
    (
        "分支与合并",
        &[
            GitAction::NewBranch,
            GitAction::Switch,
            GitAction::DeleteBranch,
            GitAction::Merge,
            GitAction::Rebase,
        ],
    ),
    (
        "远端同步",
        &[GitAction::Fetch, GitAction::Pull, GitAction::Push],
    ),
    (
        "历史改写",
        &[
            GitAction::Pick,
            GitAction::Revert,
            GitAction::DropCommit,
            GitAction::ResetSoft,
            GitAction::ResetMixed,
            GitAction::ResetHard,
        ],
    ),
    (
        "储藏与标签",
        &[
            GitAction::SaveStash,
            GitAction::ApplyStash,
            GitAction::PopStash,
            GitAction::DropStash,
            GitAction::CreateTag,
            GitAction::DeleteTag,
        ],
    ),
    (
        "工作树管理",
        &[
            GitAction::WorktreeAdd,
            GitAction::WorktreeRemove,
            GitAction::WorktreePrune,
        ],
    ),
];

/// 内置默认值查询，使表单在未覆写时仍明确展示实际生效值。
fn default_display_value(key: &str, pack: Pack) -> &'static str {
    match key {
        "mcp.audit_days" => "30 天",
        "mcp.timeout_minutes" => "60 分钟",
        "mcp.prompt" => "（未设定）",
        "review.snapshot_bytes" => "524288 字节",
        "task.path" => ".worktree/{id}--{round}/{repo}",
        "task.branch" => match pack {
            Pack::GitFlow => "feature/{id}--{round}",
            Pack::TrunkBased => "feat/{id}--{round}",
            _ => "task/{id}--{round}",
        },
        "task.slug_style" => "doc_slug",
        "task.slug_max_chars" => "12",
        "template.path" => match pack {
            Pack::Fixed => ".worktrees/.templates/{repo}",
            _ => "（未启用固定目录）",
        },
        "checkout.default" => "（自动 · 默认主检出）",
        "git.generated_files" => "（未配置）",
        "role.upstream" => match pack {
            Pack::GitFlow => "develop",
            Pack::TrunkBased => "main",
            _ => "（自动检测）",
        },
        "role.template" => "（未指定）",
        "base.template" => "upstream",
        "delivery.business" => "{id} {summary}",
        "delivery.test_type" => "test",
        "delivery.test_body" => "测试代码",
        "delivery.validation" => "both",
        "delivery.cleanup" => "retain_or_remove",
        "delivery.tests" => "test, tests, *Test.java, *_test.rs…",
        "delivery.private" => ".env, *.pem, *.key, *.local…",
        "delivery.targets" => "（逐仓选择）",
        "workflow.mode" => "standard",
        "init.copy" | "init.link" | "installer" => "（无）",
        "branch.pattern.feature" => "feature/*",
        "branch.pattern.release" => "release/*",
        "branch.pattern.hotfix" => "hotfix/*",
        _ => "（默认）",
    }
}

/// 解析逗号分隔的输入列表。
fn split_csv(raw: &str) -> Vec<String> {
    raw.split([',', '，'])
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .collect()
}

/// 统一解析 `template.placement` 覆盖值为分段控件下标（同时兼容 `Override::Use` 与 `Override::Set`）。
pub(super) fn policy_placement_index(ov: Option<&Override>) -> Option<usize> {
    match ov {
        Some(Override::Use(u)) => ["reference", "fixed", "primary", "direct"]
            .iter()
            .position(|&v| v == u.as_str()),
        Some(Override::Set(list)) => list.first().and_then(|s| {
            ["ref_only", "fixed_tree", "main_checkout", "upstream"]
                .iter()
                .position(|&v| v == s.as_str())
        }),
        _ => None,
    }
}

/// 按作用域读取可写 `Layer`。
fn policy_layer_mut<'a>(policy: &'a mut Policy, scope: &Option<String>) -> &'a mut Layer {
    match scope {
        None => &mut policy.workspace,
        Some(repo) => policy.repositories.entry(repo.clone()).or_default(),
    }
}

/// 按作用域只读访问 `Layer`。
fn policy_layer<'a>(policy: &'a Policy, scope: &Option<String>) -> Option<&'a Layer> {
    match scope {
        None => Some(&policy.workspace),
        Some(repo) => policy.repositories.get(repo),
    }
}

/// 读取某策略键在当前作用域以及上级层（工作区 / 预设）的解析值字符串。
fn resolve_effective_raw(policy: &Policy, scope: &Option<String>, key: &str) -> String {
    let from_layer = |l: &Layer| match l.get(key) {
        Some(Override::Set(v)) if !v.is_empty() => Some(v.join(", ")),
        Some(Override::Set(_)) | Some(Override::Clear) => Some(String::new()),
        Some(Override::Use(u)) => Some(u.clone()),
        Some(Override::Disable) => Some("（已禁用）".into()),
        _ => None,
    };
    if let Some(repo) = scope
        && let Some(l) = policy.repositories.get(repo)
        && let Some(v) = from_layer(l)
    {
        return v;
    }
    if let Some(v) = from_layer(&policy.workspace) {
        return v;
    }
    match (policy.pack, key) {
        (Pack::Fixed, "template.path") => ".worktrees/.templates/{repo}".into(),
        (Pack::GitFlow, "task.branch") => "feature/{id}--{round}".into(),
        (Pack::TrunkBased, "task.branch") => "feat/{id}--{round}".into(),
        (Pack::GitFlow, "role.upstream") => "develop".into(),
        (Pack::TrunkBased, "role.upstream") => "main".into(),
        (_, "task.path") => ".worktree/{id}--{round}/{repo}".into(),
        (_, "task.branch") => "task/{id}--{round}".into(),
        _ => default_display_value(key, policy.pack).into(),
    }
}

/// 来源徽章：仅对显式覆盖/禁用/清空展示彩色强调，继承保持安静中性。
fn override_badge(layer: Option<&Layer>, key: &str, cx: &App) -> AnyElement {
    match layer.and_then(|l| l.get(key)) {
        None | Some(Override::Inherit) => {
            shell::badge("继承", shell::Tone::Neutral, cx).into_any_element()
        }
        Some(Override::Disable) => {
            shell::badge("已禁用", shell::Tone::Danger, cx).into_any_element()
        }
        Some(Override::Clear) => {
            shell::badge("已清空", shell::Tone::Warning, cx).into_any_element()
        }
        Some(Override::Use(id)) => {
            shell::badge(format!("实现:{id}"), shell::Tone::Primary, cx).into_any_element()
        }
        Some(Override::Set(_)) => {
            shell::badge("已覆盖", shell::Tone::Success, cx).into_any_element()
        }
    }
}

/// 统计某分类在当前作用域层有多少显式覆写项。
fn section_override_count(page: &SettingsPage, section: SettingsSection) -> usize {
    let layer = policy_layer(&page.policy, &page.scope_repo);
    match section {
        SettingsSection::Workspace => {
            usize::from(page.discovery.workspace.contains_key("scan.exclude"))
                + page.discovery.providers.len()
        }
        SettingsSection::Worktrees => layer.map_or(0, |l| {
            l.keys()
                .filter(|k| {
                    k.starts_with("template.")
                        || k.starts_with("sync.")
                        || k.starts_with("task.")
                        || k.starts_with("role.")
                        || k.starts_with("base.")
                        || k.starts_with("init.")
                        || k.starts_with("branch.pattern.")
                        || *k == "installer"
                })
                .count()
        }),
        SettingsSection::Documents => 0,
        SettingsSection::Delivery => layer.map_or(0, |l| {
            l.keys()
                .filter(|k| k.starts_with("delivery.") || k.starts_with("workflow."))
                .count()
        }),
        SettingsSection::Mcp => layer.map_or(0, |l| {
            l.keys()
                .filter(|k| {
                    k.starts_with("mcp.")
                        || k.starts_with("review.")
                        || *k == "permissions"
                        || *k == "git.actions"
                })
                .count()
        }),
        SettingsSection::Automation => layer.map_or(0, |l| {
            l.keys()
                .filter(|k| {
                    k.starts_with("job.")
                        || k.starts_with("service.")
                        || k.starts_with("terminal.")
                        || k.starts_with("pipeline.")
                })
                .count()
        }),
        _ => 0,
    }
}

/// 按当前主题 4 种表面材质渲染的圆角分组卡片（`Lacquer` 釉线、`Engraved` 碑标与硬切角饰、`Mist` 呼吸半透）。
fn card(
    title: impl Into<SharedString>,
    desc: Option<&str>,
    action: Option<AnyElement>,
    cx: &App,
) -> Div {
    let t = cx.theme();
    let style = crate::themes::active_style(cx);
    let ornaments = crate::themes::ornaments_enabled(cx);
    let is_lacquer = style.surface == crate::themes::ThemeSurfaceStyle::Lacquer;
    let is_engraved = style.surface == crate::themes::ThemeSurfaceStyle::Engraved;
    let mut head = h_flex()
        .px_4()
        .py_3()
        .gap_3()
        .items_center()
        .border_b_1()
        .border_color(t.border.opacity(if is_engraved { 0.90 } else { 0.65 }))
        .bg(shell::card_header_bg(cx))
        .child(
            v_flex()
                .flex_1()
                .min_w_0()
                .gap(px(3.))
                .child(
                    h_flex()
                        .gap_2()
                        .items_center()
                        .when(is_engraved && ornaments, |row| {
                            row.child(
                                div()
                                    .w(px(3.))
                                    .h(px(14.))
                                    .flex_shrink_0()
                                    .rounded(px(1.))
                                    .bg(t.primary),
                            )
                        })
                        .child(
                            div()
                                .text_sm()
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(t.foreground)
                                .child(title.into()),
                        ),
                )
                .when_some(desc, |v, text| {
                    v.child(
                        div()
                            .text_xs()
                            .line_height(px(17.))
                            .text_color(t.muted_foreground)
                            .child(text.to_owned()),
                    )
                }),
        );
    if let Some(el) = action {
        head = head.child(h_flex().flex_shrink_0().items_center().child(el));
    }
    v_flex()
        .relative()
        .w_full()
        .flex_shrink_0()
        .overflow_hidden()
        .rounded(px(9.))
        .border_1()
        .border_color(crate::themes::elevated_border(cx))
        .bg(shell::card_surface_bg(cx))
        .when(is_lacquer && ornaments, |c| {
            c.child(
                div().w_full().px_3().pt(px(1.)).flex_shrink_0().child(
                    div()
                        .w_full()
                        .h(px(2.))
                        .rounded_full()
                        .bg(t.primary.opacity(0.85)),
                ),
            )
        })
        .when(is_engraved && ornaments, |c| {
            c.child(shell::corner_ornaments(t.primary))
        })
        .child(head)
}

/// 卡片内单行设置项（带底分隔线与舒适留白）。
fn card_row(
    title: impl Into<SharedString>,
    desc: impl Into<SharedString>,
    control: impl IntoElement,
    last: bool,
    cx: &App,
) -> Div {
    h_flex()
        .w_full()
        .py_2p5()
        .px_4()
        .gap_4()
        .items_center()
        .when(!last, |r| {
            r.border_b_1().border_color(cx.theme().border.opacity(0.55))
        })
        .child(
            v_flex()
                .flex_1()
                .min_w_0()
                .gap(px(2.))
                .child(
                    div()
                        .text_sm()
                        .font_weight(FontWeight::MEDIUM)
                        .child(title.into()),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child(desc.into()),
                ),
        )
        .child(
            h_flex()
                .flex_shrink_0()
                .gap_1()
                .items_center()
                .child(control),
        )
}

/// 构建居中内容容器（底层铺设当前主题高通透水墨画卷，上层为透明滚动区）。
fn scroll_column(id: &'static str, inner: Vec<AnyElement>, cx: &App) -> Div {
    let t = cx.theme();
    let mut col = v_flex().w_full().max_w(px(780.)).mx_auto().p_5().gap_4();
    for el in inner {
        col = col.child(el);
    }
    let backdrop = shell::backdrop_layer_for_preset(
        crate::themes::active_preset(cx),
        crate::ui::prefs::backdrop_intensity(cx) * 2.15,
        t.background,
        0.25,
        0.0,
    );
    div()
        .relative()
        .flex_1()
        .min_h_0()
        .min_w_0()
        .overflow_hidden()
        .bg(t.background)
        .when_some(backdrop, |wrap, art| wrap.child(art))
        .child(
            div()
                .id(id)
                .relative()
                .size_full()
                .overflow_y_scroll()
                .child(col),
        )
}

/// 将规则 Checkbox 网格渲染进容器。
fn checkbox_grid(items: Vec<AnyElement>, cols: usize) -> Div {
    let mut grid = v_flex().w_full().px_4().py_3().gap_2p5();
    let mut iter = items.into_iter().peekable();
    while iter.peek().is_some() {
        let mut row = h_flex().w_full().gap_3().items_center();
        for _ in 0..cols {
            let cell = div().flex_1().min_w_0();
            row = row.child(match iter.next() {
                Some(el) => cell.child(el),
                None => cell,
            });
        }
        grid = grid.child(row);
    }
    grid
}

impl WorkspacePreview {
    /// 打开或切回当前工作区设置页，按需读取三个可选配置文件并后台测算生效策略快照。
    pub(super) fn open_settings(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        self.open_settings_section(SettingsSection::Appearance, w, cx);
    }

    /// 打开设置页并直达指定分类（可选锁定单仓作用域）。
    pub(super) fn open_settings_section_scoped(
        &mut self,
        section: SettingsSection,
        scope_repo: Option<String>,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_settings_section(section, w, cx);
        if let Some(s) = &mut self.settings {
            s.scope_repo = scope_repo;
            cx.notify();
        }
    }

    /// 打开设置页并直达指定分类。
    pub(super) fn open_settings_section(
        &mut self,
        section: SettingsSection,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.settings.is_none() {
            let panes = cx.new(|_| ResizableState::default());
            let discovery_editor = cx.new(|cx| EditorState::new(w, cx).line_number(true));
            let policy_editor = cx.new(|cx| EditorState::new(w, cx).line_number(true));
            let documents_editor = cx.new(|cx| EditorState::new(w, cx).line_number(true));
            let inputs = FormInputs::new(w, cx);
            let field_text_sub =
                cx.subscribe_in(&inputs.field_text, w, |v, _, event: &InputEvent, w, cx| {
                    let active = v
                        .settings
                        .as_ref()
                        .is_some_and(|s| !s.inputs.active_key.is_empty());
                    if !active {
                        return;
                    }
                    match event {
                        InputEvent::PressEnter { .. } => {
                            v.commit_active_policy_field(w, cx);
                            cx.notify();
                        }
                        InputEvent::Blur => {
                            v.commit_active_policy_field_keep_open(w, cx);
                            cx.notify();
                        }
                        _ => {}
                    }
                });
            let appearance = self
                .workspace_db()
                .ok()
                .and_then(|db| db.load_appearance().ok())
                .unwrap_or_default();
            let ui_init = appearance.ui_font_family.clone();
            let code_init = appearance.code_font_family.clone();
            let hex_init = appearance.capsule_custom_hex.clone();
            inputs
                .ui_font
                .update(cx, |s, cx| s.set_value(ui_init, w, cx));
            inputs
                .code_font
                .update(cx, |s, cx| s.set_value(code_init, w, cx));
            inputs
                .capsule_hex
                .update(cx, |s, cx| s.set_value(hex_init, w, cx));
            let installed_fonts = {
                static FONTS: std::sync::OnceLock<Arc<Vec<String>>> = std::sync::OnceLock::new();
                Arc::clone(FONTS.get_or_init(|| {
                    let mut names = cx.text_system().all_font_names();
                    names.sort_unstable();
                    names.dedup();
                    Arc::new(names)
                }))
            };
            self.settings = Some(SettingsPage {
                section,
                panes,
                raw_mode: false,
                show_inspector: true,
                scope_repo: None,
                discovery: DiscoveryConfig::default(),
                policy: Policy::default(),
                policy_baseline: None,
                global_policy: Layer::new(),
                global_policy_fp: None,
                global_policy_error: None,
                global_save_seq: 0,
                effective_manual_approval: (false, "默认".into()),
                effective_ops_command_policy: (
                    gitspace_domain::jobs::CommandPolicy::Strict,
                    "默认".into(),
                ),
                effective_ops_require_activation: (true, "默认".into()),
                docs: DocSettingsDraft::default(),
                doc_index_stats: None,
                external_apps: self
                    .workspace_db()
                    .ok()
                    .and_then(|db| db.load_external_apps().ok())
                    .unwrap_or_default(),
                cached_available_apps: Vec::new(),
                cached_repo_openers: BTreeMap::new(),
                probing_apps: false,
                ai_agents: self
                    .workspace_db()
                    .ok()
                    .and_then(|db| db.load_ai_agents().ok())
                    .unwrap_or_default(),
                cached_available_agents: Vec::new(),
                probing_agents: false,
                appearance,
                installed_fonts,
                ai_api_kind: gitspace_workspace::AiAgentKind::OpenAiCompat,
                ai_testing: false,
                preview: None,
                preview_loading: false,
                repo_branches: BTreeMap::new(),
                repo_checkouts: BTreeMap::new(),
                discovery_editor,
                policy_editor,
                documents_editor,
                inputs,
                _field_text_sub: field_text_sub,
                loaded: false,
                notice: None,
            });
        } else if let Some(s) = &mut self.settings {
            s.section = section;
            s.notice = None;
        }
        self.set_active_view(PrimaryView::Settings, cx);
        if section == SettingsSection::Automation && self.ops.is_none() {
            self.ensure_ops_loaded(w, cx);
        }
        if section == SettingsSection::ExternalApps {
            self.refresh_settings_external_apps_cache(false, w, cx);
        }
        if section == SettingsSection::AiAgents {
            self.refresh_settings_ai_agents_cache(false, w, cx);
        }
        self.load_settings_files(w, cx);
        self.refresh_settings_preview(w, cx);
        self.focus_if_active(w, cx);
        cx.notify();
    }

    /// 异步探测外部软件及各仓库打开方式并回填至 `SettingsPage` 快照。
    pub(super) fn refresh_settings_external_apps_cache(
        &mut self,
        force: bool,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(page) = &mut self.settings else {
            return;
        };
        if page.probing_apps {
            return;
        }
        let cfg = page.external_apps.clone();
        let policy = page.policy.clone();
        let repos: Vec<(String, PathBuf)> = self
            .session
            .profile
            .as_ref()
            .map(|prof| {
                prof.repositories
                    .iter()
                    .map(|r| {
                        (
                            r.relative_path.display().to_string(),
                            prof.workspace.root.path.join(&r.relative_path),
                        )
                    })
                    .collect()
            })
            .unwrap_or_default();
        page.probing_apps = true;
        let task = cx.background_spawn(async move {
            if force {
                gitspace_workspace::invalidate_installed_apps_cache();
            }
            let available = gitspace_workspace::merge_available_apps(&cfg);
            let mut per_repo = BTreeMap::new();
            for (rel, dir) in repos {
                let mut features = Vec::new();
                for name in [
                    "pom.xml",
                    "build.gradle",
                    "build.gradle.kts",
                    "package.json",
                    "pnpm-lock.yaml",
                    "pages.config.ts",
                    "manifest.config.ts",
                    "Cargo.toml",
                    "go.mod",
                ] {
                    if dir.join(name).exists() {
                        features.push(name.to_owned());
                    }
                }
                if dir.join("src/manifest.json").exists() {
                    features.push("uniapp".into());
                }
                per_repo.insert(
                    rel.clone(),
                    gitspace_workspace::resolve_repo_openers(&cfg, Some(&policy), &rel, &features),
                );
            }
            (available, per_repo)
        });
        cx.spawn_in(w, async move |owner, cx| {
            let (available, per_repo) = task.await;
            let _ = cx.update(|_, cx| {
                let _ = owner.update(cx, |v, cx| {
                    if let Some(s) = &mut v.settings {
                        s.probing_apps = false;
                        s.cached_available_apps = available;
                        s.cached_repo_openers = per_repo;
                        cx.notify();
                    }
                });
            });
        })
        .detach();
    }

    /// 异步探测可用第三方 AI Agent CLI 并合并用户自定义档案。
    pub(super) fn refresh_settings_ai_agents_cache(
        &mut self,
        force: bool,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(page) = &mut self.settings else {
            return;
        };
        if page.probing_agents {
            return;
        }
        let cfg = page.ai_agents.clone();
        page.probing_agents = true;
        let task = cx.background_spawn(async move {
            if force {
                gitspace_workspace::invalidate_cli_agents_cache();
            }
            gitspace_workspace::merge_available_agents(&cfg)
        });
        cx.spawn_in(w, async move |owner, cx| {
            let available = task.await;
            let _ = cx.update(|_, cx| {
                let _ = owner.update(cx, |v, cx| {
                    if let Some(s) = &mut v.settings {
                        s.probing_agents = false;
                        let count = available.len();
                        s.cached_available_agents = available;
                        if force {
                            s.notice = Some((
                                format!("已完成本机 AI Agent 重新探测（共 {count} 项）"),
                                false,
                            ));
                        }
                        cx.notify();
                    }
                });
            });
        })
        .detach();
    }

    /// 静默在后台计算当前工作区策略预览并采集各仓本地分支与检出列表（供分支/目录友好下拉复用）。
    pub(super) fn refresh_settings_preview(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let Ok(db) = self.workspace_db() else { return };
        let catalog = self.session.catalog.clone();
        let profile = self.session.profile.clone();
        if let Some(s) = &mut self.settings {
            s.preview_loading = true;
        }
        let task = cx.background_spawn(async move {
            let reader = LocalWorkspace::new(db.clone(), catalog.clone());
            let plan = preview_policy(&db, &reader, &catalog, Source::Active);
            let mut branches_map = BTreeMap::new();
            let mut checkouts_map = BTreeMap::new();
            let mut policy_err: Option<String> = None;
            if let Some(prof) = profile {
                match db.load_effective_policy_checked(prof.workspace.key) {
                    Ok(pol) => {
                        let global = db.load_global_policy_layer().ok();
                        for co in &prof.repositories {
                            let rel = co.relative_path.display().to_string();
                            if let Ok(brs) = reader.repo_local_branches(co) {
                                branches_map.insert(rel.clone(), brs);
                            }
                            let tpl_path =
                                gitspace_domain::policy::resolved_template_path_with_global(
                                    &pol,
                                    global.as_ref(),
                                    &rel,
                                );
                            if let Ok(opts) =
                                reader.repo_checkout_options_with_template(co, tpl_path.as_deref())
                            {
                                checkouts_map.insert(rel, opts);
                            }
                        }
                    }
                    Err(e) => {
                        policy_err = Some(format!("读取生效策略失败：{e}"));
                    }
                }
            }
            (plan, branches_map, checkouts_map, policy_err)
        });
        cx.spawn_in(w, async move |owner, cx| {
            let (res, branches_map, checkouts_map, policy_err) = task.await;
            let _ = cx.update(|_, cx| {
                let _ = owner.update(cx, |v, cx| {
                    if let Some(err) = policy_err {
                        v.error = Some(err);
                    }
                    if let Some(s) = &mut v.settings {
                        s.preview_loading = false;
                        if let Ok(plan) = res {
                            s.preview = Some(plan);
                        }
                        if !branches_map.is_empty() {
                            s.repo_branches = branches_map;
                        }
                        if !checkouts_map.is_empty() {
                            s.repo_checkouts = checkouts_map;
                        }
                        cx.notify();
                    }
                });
            });
        })
        .detach();
    }

    /// 将当前正在编辑的策略行输入框内容提交回内存草稿（切换行或保存前调用，杜绝静默丢稿）。
    fn commit_active_policy_field(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        self.commit_active_policy_field_inner(true, w, cx);
    }

    /// 失焦时仅同步草稿值并保留编辑行展开状态，避免点击「应用 / 清空」前按钮被卸载。
    fn commit_active_policy_field_keep_open(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        self.commit_active_policy_field_inner(false, w, cx);
    }

    /// 提交当前策略行草稿；`clear_active` 为 `false` 时跳过空值覆盖继承的副作用。
    fn commit_active_policy_field_inner(
        &mut self,
        clear_active: bool,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some((key, as_list, raw, has_explicit)) = self.settings.as_ref().and_then(|s| {
            if s.inputs.active_key.is_empty() {
                return None;
            }
            let has_explicit = policy_layer(&s.policy, &s.scope_repo)
                .and_then(|l| l.get(&s.inputs.active_key))
                .is_some();
            Some((
                s.inputs.active_key.clone(),
                s.inputs.active_as_list,
                s.inputs.field_text.read(cx).value().to_string(),
                has_explicit,
            ))
        }) else {
            return;
        };
        let vals = if as_list {
            split_csv(&raw)
        } else {
            let t = raw.trim();
            if t.is_empty() {
                vec![]
            } else {
                vec![t.to_owned()]
            }
        };
        if !clear_active {
            let unchanged = self.settings.as_ref().is_some_and(|s| {
                match policy_layer(&s.policy, &s.scope_repo).and_then(|l| l.get(&key)) {
                    Some(Override::Set(prev)) => prev == &vals,
                    None | Some(Override::Inherit) => vals.is_empty() && !has_explicit,
                    _ => false,
                }
            });
            if unchanged {
                return;
            }
        }
        self.mutate_policy(w, cx, |pol, scope| {
            let ov = if vals.is_empty() {
                Override::Clear
            } else {
                Override::Set(vals)
            };
            policy_layer_mut(pol, scope).insert(key, ov);
        });
        if clear_active && let Some(s) = &mut self.settings {
            s.inputs.active_key.clear();
            s.inputs.active_as_list = false;
        }
    }

    /// 将当前策略草稿写入 `policy.json` 并在设置页内弹出轻量确认框，确认后立即启用并联动刷新 Ops / Git。
    fn save_and_confirm_policy_dialog(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        self.commit_active_policy_field(w, cx);
        let Some(key) = self.workspace_key() else {
            return;
        };
        let Ok(db) = self.workspace_db() else { return };
        if let Some(page) = &mut self.settings
            && !page.raw_mode
        {
            Self::sync_editors_from_models(page, w, cx);
        }
        let Some(raw) = self
            .settings
            .as_ref()
            .map(|p| p.policy_editor.read(cx).value().to_string())
        else {
            return;
        };
        let catalog = self.session.catalog.clone();
        let db_bg = db.clone();
        let task = cx.background_spawn(async move {
            db_bg.save_policy_draft_text(key, &raw)?;
            let reader = LocalWorkspace::new(db_bg.clone(), catalog.clone());
            let plan = preview_policy(&db_bg, &reader, &catalog, Source::Draft)?;
            Ok::<_, io::Error>(plan)
        });
        cx.spawn_in(w, async move |owner, cx| {
            let res = task.await;
            let _ = cx.update(|w, cx| {
                let _ = owner.update(cx, |v, cx| match res {
                    Ok(plan) => v.open_inline_policy_confirm_dialog(plan, w, cx),
                    Err(e) => {
                        if let Some(s) = &mut v.settings {
                            s.notice = Some((format!("保存并校验策略失败 · {e}"), true));
                        }
                        v.error = Some(format!("保存并校验策略失败 · {e}"));
                        cx.notify();
                    }
                });
            });
        })
        .detach();
    }

    /// 供运维「设为默认目录」与 Git「标记为构建生成文件」复用的单仓策略写入与确认入口。
    pub(super) fn update_repo_policy_override(
        &mut self,
        repo_rel: String,
        field: &'static str,
        value: Option<Override>,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(key) = self.workspace_key() else {
            return;
        };
        let Ok(db) = self.workspace_db() else { return };
        let mut pol = match db.load_effective_policy_checked(key) {
            Ok(pol) => pol,
            Err(e) => {
                self.error = Some(format!("读取生效策略失败：{e}"));
                cx.notify();
                return;
            }
        };
        let layer = pol.repositories.entry(repo_rel).or_default();
        match value {
            Some(ov) => {
                layer.insert(field.into(), ov);
            }
            None => {
                layer.remove(field);
            }
        }
        pol.repositories.retain(|_, l| !l.is_empty());
        let raw = LocalRegistry::format_policy(&pol);
        let catalog = self.session.catalog.clone();
        let db_bg = db.clone();
        let task = cx.background_spawn(async move {
            db_bg.save_policy_draft_text(key, &raw)?;
            let reader = LocalWorkspace::new(db_bg.clone(), catalog.clone());
            let plan = preview_policy(&db_bg, &reader, &catalog, Source::Draft)?;
            Ok::<_, io::Error>((pol, plan))
        });
        cx.spawn_in(w, async move |owner, cx| {
            let res = task.await;
            let _ = cx.update(|w, cx| {
                let _ = owner.update(cx, |v, cx| match res {
                    Ok((pol, plan)) => {
                        if let Some(s) = &mut v.settings {
                            s.policy = pol;
                            Self::sync_editors_from_models(s, w, cx);
                        }
                        v.open_inline_policy_confirm_dialog(plan, w, cx);
                    }
                    Err(e) => {
                        v.error = Some(format!("更新策略失败 · {e}"));
                        cx.notify();
                    }
                });
            });
        })
        .detach();
    }

    /// 将当前 Git 仓库的指定相对路径追加进 `git.generated_files` 并进入内联确认流。
    pub(super) fn append_repo_generated_file(
        &mut self,
        rel_path: String,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (Some(key), Some(repo_rel)) = (
            self.workspace_key(),
            self.git
                .as_ref()
                .map(|g| g.query.checkout.relative_path.display().to_string()),
        ) else {
            return;
        };
        let Ok(db) = self.workspace_db() else { return };
        let pol = match db.load_effective_policy_checked(key) {
            Ok(pol) => pol,
            Err(e) => {
                self.error = Some(format!("读取生效策略失败：{e}"));
                cx.notify();
                return;
            }
        };
        let global = db.load_global_policy_layer().ok();
        let mut list = gitspace_domain::policy::resolved_generated_files_with_global(
            &pol,
            global.as_ref(),
            &repo_rel,
        );
        let norm = rel_path.trim().replace('\\', "/");
        if !norm.is_empty() && !list.contains(&norm) {
            list.push(norm);
        }
        self.update_repo_policy_override(
            repo_rel,
            "git.generated_files",
            Some(Override::Set(list)),
            w,
            cx,
        );
    }

    /// 将策略字段键映射到对应的设置分类页签。
    fn section_for_policy_key(key: &str) -> SettingsSection {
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
        } else if key.starts_with("delivery.")
            || key.starts_with("workflow.")
            || key == "git.generated_files"
        {
            SettingsSection::Delivery
        } else if key == "installer" || key.starts_with("open.") || key.starts_with("tool.") {
            SettingsSection::Workspace
        } else {
            SettingsSection::Worktrees
        }
    }

    /// 格式化单条 `Override` 供覆盖预览与冲突明细直观展示。
    fn format_override_preview(ov: Option<&Override>) -> String {
        match ov {
            None | Some(Override::Inherit) => "继承默认".into(),
            Some(Override::Clear) => "清空".into(),
            Some(Override::Disable) => "已禁用".into(),
            Some(Override::Set(vs)) if vs.is_empty() => "（空）".into(),
            Some(Override::Set(vs)) => vs.join(" "),
            Some(Override::Use(provider)) => format!("使用提供方 {provider}"),
        }
    }

    /// 轻量内联策略启用确认弹窗（列出全部冲突明细，支持定位与一键移除冲突项后重新核对）。
    fn open_inline_policy_confirm_dialog(
        &mut self,
        plan: PolicyPlan,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let mut conflict_items: Vec<(String, String, String, String)> = Vec::new();
        let mut conflict_repos: BTreeSet<String> = BTreeSet::new();
        for row in plan.repositories() {
            if !row.proposed.conflicted() {
                continue;
            }
            let repo_rel = row.checkout.relative_path.display().to_string();
            conflict_repos.insert(repo_rel.clone());
            for (k, res) in &row.proposed.fields {
                if let Some(reason) = &res.conflict {
                    let (_, label) = super::policy::policy_field_meta(k);
                    conflict_items.push((repo_rel.clone(), k.clone(), label, reason.clone()));
                }
            }
        }
        let conflicts = conflict_repos.len();
        let removable_keys: Vec<(String, String)> = self
            .settings
            .as_ref()
            .map(|s| {
                let mut pairs = Vec::new();
                for (repo, key, _, _) in &conflict_items {
                    if s.policy
                        .repositories
                        .get(repo)
                        .is_some_and(|l| l.contains_key(key))
                        || s.policy.workspace.contains_key(key)
                    {
                        pairs.push((repo.clone(), key.clone()));
                    }
                }
                pairs
            })
            .unwrap_or_default();
        let has_removable = !removable_keys.is_empty();
        let affected = plan.affected();
        let can_apply = plan.can_apply();
        let desc = if conflicts > 0 {
            format!(
                "检测到 {conflicts} 个仓库共 {} 项策略冲突，请核对下方阻因并修复后再启用。",
                conflict_items.len()
            )
        } else if !can_apply {
            "当前草稿与已生效策略一致，无需重复启用。".to_owned()
        } else {
            format!("影响 {affected} 个仓库 · 仅更新本区策略并写入审计，不执行 Git 或安装命令。")
        };
        let plan_slot = Rc::new(RefCell::new(Some(plan)));
        let owner = cx.weak_entity();
        w.open_alert_dialog(cx, move |dialog, _, cx| {
            let plan_slot = plan_slot.clone();
            let owner = owner.clone();
            let cancel = Button::new("pol-inline-cancel")
                .small()
                .label(if can_apply && conflicts == 0 {
                    "取消"
                } else {
                    "关闭"
                })
                .on_click(|_, w, cx| w.close_dialog(cx));
            let mut footer = DialogFooter::new().child(cancel);
            if conflicts > 0 {
                let o_prev = owner.clone();
                footer = footer.child(
                    Button::new("pol-inline-preview")
                        .small()
                        .outline()
                        .label("在配置预览查看")
                        .on_click(move |_, w, cx| {
                            w.close_dialog(cx);
                            let _ = o_prev.update(cx, |v, cx| {
                                v.load_policy(Source::Draft, w, cx);
                            });
                        }),
                );
                if has_removable {
                    let o_fix = owner.clone();
                    let rm_list = removable_keys.clone();
                    footer = footer.child(
                        Button::new("pol-inline-rm-conflicts")
                            .small()
                            .primary()
                            .label("移除全部冲突项并重新核对")
                            .on_click(move |_, w, cx| {
                                w.close_dialog(cx);
                                let rm_list = rm_list.clone();
                                let _ = o_fix.update(cx, |v, cx| {
                                    let Some(key) = v.workspace_key() else {
                                        return;
                                    };
                                    let Ok(db) = v.workspace_db() else { return };
                                    let Some(s) = &mut v.settings else { return };
                                    for (repo, fk) in &rm_list {
                                        let removed_from_repo = s
                                            .policy
                                            .repositories
                                            .get_mut(repo)
                                            .and_then(|layer| layer.remove(fk))
                                            .is_some();
                                        if !removed_from_repo {
                                            s.policy.workspace.remove(fk);
                                        }
                                    }
                                    s.policy.repositories.retain(|_, l| !l.is_empty());
                                    let raw = LocalRegistry::format_policy(&s.policy);
                                    Self::sync_editors_from_models(s, w, cx);
                                    let next_pol = s.policy.clone();
                                    let catalog = v.session.catalog.clone();
                                    let task = cx.background_spawn(async move {
                                        db.save_policy_draft_text(key, &raw)?;
                                        let reader =
                                            LocalWorkspace::new(db.clone(), catalog.clone());
                                        let next_plan =
                                            preview_policy(&db, &reader, &catalog, Source::Draft)?;
                                        Ok::<_, io::Error>((next_pol, next_plan))
                                    });
                                    cx.spawn_in(w, async move |owner, cx| {
                                        let res = task.await;
                                        let _ = cx.update(|w, cx| {
                                            let _ = owner.update(cx, |v, cx| match res {
                                                Ok((pol, next_plan)) => {
                                                    if let Some(s) = &mut v.settings {
                                                        s.policy = pol;
                                                        Self::sync_editors_from_models(s, w, cx);
                                                    }
                                                    v.open_inline_policy_confirm_dialog(
                                                        next_plan, w, cx,
                                                    );
                                                }
                                                Err(e) => {
                                                    v.error = Some(format!(
                                                        "移除冲突项后重新核对失败 · {e}"
                                                    ));
                                                    cx.notify();
                                                }
                                            });
                                        });
                                    })
                                    .detach();
                                });
                            }),
                    );
                }
            } else if can_apply {
                let o_confirm = owner.clone();
                let confirm = Button::new("pol-inline-confirm")
                    .small()
                    .primary()
                    .label("确认生效")
                    .on_click(move |_, w, cx| {
                        let Some(plan) = plan_slot.borrow_mut().take() else {
                            return;
                        };
                        w.close_dialog(cx);
                        let _ = o_confirm.update(cx, |v, cx| {
                            let catalog = v.session.catalog.clone();
                            v.run("启用工作区策略", None, w, cx, move |db| {
                                let reader = LocalWorkspace::new(db.clone(), catalog);
                                confirm_policy(&db, &reader, plan)
                                    .map(|receipt| Outcome::Applied(Box::new(receipt)))
                            });
                        });
                    });
                footer = footer.child(confirm);
            }
            let mut body = v_flex().w_full().gap_2();
            if conflicts > 0 {
                let mut list = v_flex()
                    .id("pol-conflict-list")
                    .w_full()
                    .max_h(px(280.))
                    .overflow_y_scroll()
                    .rounded(px(7.))
                    .border_1()
                    .border_color(cx.theme().danger.opacity(0.35))
                    .bg(cx.theme().danger.opacity(0.05));
                for (i, (repo_rel, fk, label, reason)) in conflict_items.iter().enumerate() {
                    let o_loc = owner.clone();
                    let loc_repo = repo_rel.clone();
                    let loc_sec = Self::section_for_policy_key(fk);
                    list = list.child(
                        h_flex()
                            .w_full()
                            .px_3()
                            .py_2()
                            .gap_2()
                            .items_start()
                            .when(i > 0, |r| {
                                r.border_t_1().border_color(cx.theme().danger.opacity(0.2))
                            })
                            .child(
                                v_flex()
                                    .flex_1()
                                    .min_w_0()
                                    .gap_1()
                                    .child(
                                        h_flex()
                                            .gap_1p5()
                                            .flex_wrap()
                                            .items_center()
                                            .child(shell::badge(
                                                repo_rel.clone(),
                                                shell::Tone::Danger,
                                                cx,
                                            ))
                                            .child(
                                                div()
                                                    .text_xs()
                                                    .font_weight(FontWeight::MEDIUM)
                                                    .child(label.clone()),
                                            )
                                            .child(
                                                div()
                                                    .font_family(
                                                        cx.theme().mono_font_family.clone(),
                                                    )
                                                    .text_size(
                                                        crate::themes::type_scale(cx).caption,
                                                    )
                                                    .text_color(cx.theme().muted_foreground)
                                                    .child(fk.clone()),
                                            ),
                                    )
                                    .child(
                                        div()
                                            .text_xs()
                                            .text_color(cx.theme().danger)
                                            .whitespace_normal()
                                            .child(reason.clone()),
                                    ),
                            )
                            .child(
                                Button::new(("pol-conflict-loc", i))
                                    .xsmall()
                                    .outline()
                                    .label("去定位")
                                    .on_click(move |_, w, cx| {
                                        w.close_dialog(cx);
                                        let r = loc_repo.clone();
                                        let _ = o_loc.update(cx, |v, cx| {
                                            if let Some(s) = &mut v.settings {
                                                s.scope_repo = Some(r);
                                                s.section = loc_sec;
                                                cx.notify();
                                            }
                                        });
                                    }),
                            ),
                    );
                }
                body = body.child(list);
            }
            dialog
                .width(px(if conflicts > 0 { 620. } else { 460. }))
                .title("确认启用策略草稿")
                .description(desc.clone())
                .when(conflicts > 0, |d| d.child(body))
                .footer(footer)
        });
    }

    /// 将当前结构化配置同步回 JSON 编辑器，保持双模式单一真源。
    fn sync_editors_from_models(page: &SettingsPage, w: &mut Window, cx: &mut Context<Self>) {
        let d = LocalRegistry::format_discovery(&page.discovery);
        let p = LocalRegistry::format_policy(&page.policy);
        let doc = LocalRegistry::format_documents_settings(&page.docs);
        page.discovery_editor
            .update(cx, |s, cx| s.set_value(d, w, cx));
        page.policy_editor.update(cx, |s, cx| s.set_value(p, w, cx));
        page.documents_editor
            .update(cx, |s, cx| s.set_value(doc, w, cx));
    }

    /// 在 JSON 原文切回表单时重新解析，解析失败则停留在原文模式并报错提示。
    fn parse_editors_into_models(&mut self, w: &mut Window, cx: &mut Context<Self>) -> bool {
        let Some(page) = &mut self.settings else {
            return true;
        };
        let d_raw = page.discovery_editor.read(cx).value().to_string();
        let p_raw = page.policy_editor.read(cx).value().to_string();
        let doc_raw = page.documents_editor.read(cx).value().to_string();
        match LocalRegistry::parse_discovery(&d_raw) {
            Ok(cfg) => page.discovery = cfg,
            Err(e) => {
                page.notice = Some((e.to_string(), true));
                return false;
            }
        }
        match LocalRegistry::parse_policy(&p_raw) {
            Ok(pol) => page.policy = pol,
            Err(e) => {
                page.notice = Some((e.to_string(), true));
                return false;
            }
        }
        match LocalRegistry::parse_documents_settings(&doc_raw) {
            Ok(doc) => {
                page.docs = doc;
                page.inputs.sync_docs(&page.docs, w, cx);
            }
            Err(e) => {
                page.notice = Some((e.to_string(), true));
                return false;
            }
        }
        page.notice = None;
        true
    }

    /// 异步更新设置页中缓存的 SQLite 索引统计摘要。
    pub(super) fn set_doc_index_stats(&mut self, stats: IndexStats, cx: &mut Context<Self>) {
        if let Some(page) = &mut self.settings {
            page.doc_index_stats = Some(stats);
            cx.notify();
        }
    }

    /// 将「文档与知识库」表单输入框同步并校验到 `page.docs` 模型。
    fn flush_doc_inputs_to_model(page: &mut SettingsPage, cx: &App) -> Result<(), String> {
        let root = page.inputs.doc_root.read(cx).value().trim().to_owned();
        page.docs.root = (!root.is_empty()).then_some(root);
        page.docs.layout.requirements = page.inputs.doc_req.read(cx).value().trim().to_owned();
        page.docs.layout.knowledge = page.inputs.doc_know.read(cx).value().trim().to_owned();
        page.docs.layout.primary = page.inputs.doc_primary.read(cx).value().trim().to_owned();
        page.docs.layout.review = page.inputs.doc_review.read(cx).value().trim().to_owned();
        page.docs.layout.id_prefix = page.inputs.doc_prefix.read(cx).value().trim().to_owned();
        page.docs.layout.folder_pattern = page.inputs.doc_folder.read(cx).value().trim().to_owned();
        page.docs.layout.archive_dir = page.inputs.doc_archive.read(cx).value().trim().to_owned();
        let split_csv = |s: &str| -> Vec<String> {
            s.split([',', '，'])
                .map(str::trim)
                .filter(|v| !v.is_empty())
                .map(str::to_owned)
                .collect()
        };
        let width_raw = page.inputs.doc_session_width.read(cx).value();
        let width = width_raw
            .trim()
            .parse::<u8>()
            .map_err(|_| "编号位数须为有效整数".to_owned())?;
        page.docs.layout.session_docs.number_width = width;
        let start_raw = page.inputs.doc_session_start.read(cx).value();
        let start = start_raw
            .trim()
            .parse::<u16>()
            .map_err(|_| "起始序号须为有效整数".to_owned())?;
        page.docs.layout.session_docs.start_index = start;
        page.docs.layout.session_docs.separator =
            page.inputs.doc_session_sep.read(cx).value().to_string();
        page.docs.layout.project_dirs = split_csv(&page.inputs.doc_project_dirs.read(cx).value());
        page.docs.layout.exclude_dirs = split_csv(&page.inputs.doc_exclude_dirs.read(cx).value());
        page.docs.layout.hidden_dirs = split_csv(&page.inputs.doc_hidden_dirs.read(cx).value());
        page.docs.layout.script_extensions =
            split_csv(&page.inputs.doc_script_exts.read(cx).value())
                .into_iter()
                .map(|e| e.trim_start_matches('.').to_ascii_lowercase())
                .filter(|e| !e.is_empty())
                .collect();
        page.docs
            .layout
            .validate()
            .map_err(|e| format!("文档布局校验失败 · {e}"))
    }

    /// 异步读取本区 `discovery.json`、`policy.json`、`documents.json` 并解析为表单对象。
    fn load_settings_files(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let Some(key) = self.workspace_key() else {
            return;
        };
        let entry = self.session.profile.as_ref().map(|p| p.workspace.clone());
        let Ok(db) = self.workspace_db() else { return };
        let task = cx.background_spawn(async move {
            let discovery = db.read_discovery_text(key)?;
            let policy = db.read_policy_draft_text(key)?;
            let documents = db.read_documents_settings_text(key)?;
            let global_loaded = db.load_global_policy_layer_with_fingerprint();
            let effective_manual = match db.effective_manual_project_approval(key) {
                Ok(pair) => pair,
                Err(e) => (true, format!("策略异常（已保护）：{e}")),
            };
            let effective_cmd_policy = match db.effective_ops_command_policy(key, ".") {
                Ok(pair) => pair,
                Err(e) => (
                    gitspace_domain::jobs::CommandPolicy::Strict,
                    format!("策略异常：{e}"),
                ),
            };
            let effective_cmd_activation = match db.effective_ops_require_command_activation(key) {
                Ok(pair) => pair,
                Err(e) => (true, format!("策略异常（已保护）：{e}")),
            };
            let idx_stats = match entry {
                Some(entry) => match db.inspect_vault(&entry) {
                    Ok(VaultStatus::Ready(v)) => Some(v.index_stats()),
                    _ => None,
                },
                None => None,
            };
            Ok::<_, io::Error>((
                discovery,
                policy,
                documents,
                global_loaded.map_err(|e| e.to_string()),
                effective_manual,
                effective_cmd_policy,
                effective_cmd_activation,
                idx_stats,
            ))
        });
        cx.spawn_in(w, async move |owner, cx| {
            let result = task.await;
            let _ = cx.update(|w, cx| {
                let _ = owner.update(cx, |v, cx| {
                    if v.workspace_key() != Some(key) {
                        return;
                    }
                    if let Some(page) = &mut v.settings {
                        match result {
                            Ok((
                                d,
                                p,
                                doc,
                                global_loaded,
                                effective_manual,
                                effective_cmd_policy,
                                effective_cmd_activation,
                                idx_stats,
                            )) => {
                                page.doc_index_stats = idx_stats;
                                match global_loaded {
                                    Ok((layer, fp)) => {
                                        page.global_policy = layer;
                                        page.global_policy_fp = Some(fp);
                                        page.global_policy_error = None;
                                    }
                                    Err(err) => {
                                        page.global_policy_error = Some(err.clone());
                                        page.notice = Some((
                                            format!("全局策略文件异常（已保护，禁止覆盖）：{err}"),
                                            true,
                                        ));
                                    }
                                }
                                page.effective_manual_approval = effective_manual.clone();
                                page.effective_ops_command_policy = effective_cmd_policy;
                                page.effective_ops_require_activation = effective_cmd_activation;
                                if let Some(b) = &mut v.board {
                                    b.set_approval_policy(effective_manual.0, effective_manual.1);
                                }
                                page.discovery_editor
                                    .update(cx, |s, cx| s.set_value(d.clone(), w, cx));
                                page.policy_editor
                                    .update(cx, |s, cx| s.set_value(p.clone(), w, cx));
                                page.documents_editor
                                    .update(cx, |s, cx| s.set_value(doc.clone(), w, cx));
                                if let Ok(cfg) = LocalRegistry::parse_discovery(&d) {
                                    page.discovery = cfg;
                                }
                                if let Ok(pol) = LocalRegistry::parse_policy(&p) {
                                    page.policy_baseline = Some(pol.clone());
                                    page.policy = pol;
                                }
                                if let Ok(ds) = LocalRegistry::parse_documents_settings(&doc) {
                                    page.docs = ds;
                                    page.inputs.sync_docs(&page.docs, w, cx);
                                }
                                page.loaded = true;
                            }
                            Err(e) => {
                                page.notice = Some((format!("读取配置失败 · {e}"), true));
                            }
                        }
                        cx.notify();
                    }
                    let (ext, ai) = v
                        .workspace_db()
                        .ok()
                        .map(|db| {
                            (
                                db.load_external_apps().unwrap_or_default(),
                                db.load_ai_agents().unwrap_or_default(),
                            )
                        })
                        .unwrap_or_default();
                    if let Some(page) = &mut v.settings {
                        page.external_apps = ext;
                        let prompt = ai.commit_prompt.clone();
                        page.ai_agents = ai;
                        page.inputs
                            .ai_commit_prompt
                            .update(cx, |s, cx| s.set_value(prompt, w, cx));
                        cx.notify();
                    }
                });
            });
        })
        .detach();
    }

    /// 校验并保存指定配置文件。
    fn save_config_file(
        &mut self,
        target: &'static str,
        preview_after: bool,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(key) = self.workspace_key() else {
            return;
        };
        let Ok(db) = self.workspace_db() else { return };
        let was_raw = self.settings.as_ref().is_some_and(|p| p.raw_mode);
        if !was_raw && target == "policy" {
            self.commit_active_policy_field(w, cx);
        }
        if let Some(page) = &mut self.settings
            && !page.raw_mode
        {
            if target == "documents"
                && let Err(msg) = Self::flush_doc_inputs_to_model(page, cx)
            {
                page.notice = Some((msg, true));
                cx.notify();
                return;
            }
            Self::sync_editors_from_models(page, w, cx);
        }
        let Some(page) = &self.settings else { return };
        let raw = match target {
            "discovery" => page.discovery_editor.read(cx).value().to_string(),
            "policy" => page.policy_editor.read(cx).value().to_string(),
            "documents" => page.documents_editor.read(cx).value().to_string(),
            _ => return,
        };
        let raw_for_sync = raw.clone();
        let db_save = db.clone();
        let task = cx.background_spawn(async move {
            match target {
                "discovery" => {
                    db_save.save_discovery_text(key, &raw)?;
                    Ok::<_, io::Error>("发现配置已保存，重新扫描仓库后生效。")
                }
                "policy" => {
                    db_save.save_policy_draft_text(key, &raw)?;
                    Ok("策略草稿已保存，请核对生效来源后确认启用。")
                }
                "documents" => {
                    db_save.save_documents_settings_text(key, &raw)?;
                    Ok("文档库设置已保存。")
                }
                _ => Ok(""),
            }
        });
        cx.spawn_in(w, async move |owner, cx| {
            let result = task.await;
            let _ = cx.update(|w, cx| {
                let _ = owner.update(cx, |v, cx| {
                    if v.workspace_key() != Some(key) {
                        return;
                    }
                    match result {
                        Ok(msg) => {
                            if was_raw && let Some(page) = &mut v.settings {
                                match target {
                                    "discovery" => {
                                        if let Ok(cfg) =
                                            LocalRegistry::parse_discovery(&raw_for_sync)
                                        {
                                            page.discovery = cfg;
                                        }
                                    }
                                    "policy" => {
                                        if let Ok(pol) = LocalRegistry::parse_policy(&raw_for_sync)
                                        {
                                            page.policy_baseline = Some(pol.clone());
                                            page.policy = pol;
                                        }
                                    }
                                    "documents" => {
                                        if let Ok(ds) =
                                            LocalRegistry::parse_documents_settings(&raw_for_sync)
                                        {
                                            page.docs = ds;
                                            page.inputs.sync_docs(&page.docs, w, cx);
                                        }
                                    }
                                    _ => {}
                                }
                            }
                            if target == "documents" {
                                v.board = None;
                                v.cached_shelf = None;
                                if let Some(entry) =
                                    v.session.profile.as_ref().map(|p| p.workspace.clone())
                                {
                                    let db_bg = db.clone();
                                    let need_desk = v.desk.is_some();
                                    let reload_task = cx.background_spawn(async move {
                                        match db_bg.inspect_vault(&entry)? {
                                            VaultStatus::Ready(vault) => {
                                                let (watcher, warning) = if need_desk {
                                                    match vault.watch() {
                                                        Ok(watch) => (Some(Arc::new(watch)), None),
                                                        Err(e) => (
                                                            None,
                                                            Some(format!(
                                                                "监听不可用，定时校对 · {e}"
                                                            )),
                                                        ),
                                                    }
                                                } else {
                                                    (None, None)
                                                };
                                                let shelf = if need_desk {
                                                    Some(Arc::new(vault.refresh(None, false)?))
                                                } else {
                                                    None
                                                };
                                                let stats = vault.index_stats();
                                                Ok::<_, io::Error>(Some((
                                                    vault, watcher, warning, shelf, stats,
                                                )))
                                            }
                                            VaultStatus::Proposed(_) => Ok(None),
                                        }
                                    });
                                    cx.spawn(async move |owner_bg, cx| {
                                        let reload_res = reload_task.await;
                                        let _ = owner_bg.update(cx, |v, cx| {
                                            if v.workspace_key() != Some(key) {
                                                return;
                                            }
                                            match reload_res {
                                                Ok(Some((
                                                    vault,
                                                    watcher,
                                                    warning,
                                                    shelf,
                                                    stats,
                                                ))) => {
                                                    if let Some(page) = &mut v.settings {
                                                        page.doc_index_stats = Some(stats);
                                                    }
                                                    if let Some(shelf) = shelf
                                                        && v.desk.is_some()
                                                    {
                                                        v.hot_reload_desk_vault(
                                                            vault, watcher, warning, shelf, cx,
                                                        );
                                                    }
                                                }
                                                Ok(None) => {
                                                    if let Some(page) = &mut v.settings {
                                                        page.doc_index_stats = None;
                                                    }
                                                    v.desk = None;
                                                }
                                                Err(e) => {
                                                    let err_msg = format!("重载文档库失败 · {e}");
                                                    if let Some(d) = &mut v.desk {
                                                        d.frozen = Some(err_msg.clone());
                                                    }
                                                    if let Some(page) = &mut v.settings {
                                                        page.notice = Some((err_msg, true));
                                                    }
                                                }
                                            }
                                            cx.notify();
                                        });
                                    })
                                    .detach();
                                }
                            }
                            if let Some(page) = &mut v.settings {
                                page.notice = Some((msg.to_owned(), false));
                            }
                            if preview_after {
                                v.load_policy(Source::Draft, w, cx);
                            } else {
                                v.refresh_settings_preview(w, cx);
                            }
                        }
                        Err(e) => {
                            if let Some(page) = &mut v.settings {
                                page.notice = Some((format!("保存失败 · {e}"), true));
                            }
                        }
                    }
                    cx.notify();
                });
            });
        })
        .detach();
    }

    /// 立即持久化全局默认「需求立项必须人工审核」配置并同步生效策略、需求板、预览及其他打开标签（带 CAS 与防乱序）。
    pub(super) fn save_global_manual_project_approval(
        &mut self,
        value: Option<bool>,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let ov = value.map(|flag| Override::Set(vec![if flag { "true" } else { "false" }.into()]));
        self.save_global_policy_field(
            "workflow.require_manual_project_approval",
            ov,
            "全局默认立项审核",
            w,
            cx,
        );
    }

    /// 通用全局策略字段写入入口（CAS 校验 + 广播 `WorkspaceEvent::GlobalPolicyChanged`）。
    pub(super) fn save_global_policy_field(
        &mut self,
        field: &'static str,
        value: Option<Override>,
        label: &'static str,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(key) = self.workspace_key() else {
            return;
        };
        let Ok(global_db) = self.registry.as_ref().cloned() else {
            return;
        };
        let Some(page) = &mut self.settings else {
            return;
        };
        if !page.loaded {
            page.notice = Some(("正在加载全局策略，请稍候".into(), true));
            cx.notify();
            return;
        }
        let is_corrupt_reset = value.is_none() && page.global_policy_error.is_some();
        if let Some(err) = page.global_policy_error.clone()
            && !is_corrupt_reset
        {
            page.notice = Some((
                format!("全局策略文件异常，已阻止覆盖，请先修复或点击重置按钮：{err}"),
                true,
            ));
            cx.notify();
            return;
        }
        if !is_corrupt_reset && page.global_policy_fp.is_none() {
            page.notice = Some(("全局策略尚未完成校验读取，请刷新设置页后重试".into(), true));
            cx.notify();
            return;
        }
        page.global_save_seq = page.global_save_seq.wrapping_add(1).max(1);
        let req_seq = page.global_save_seq;
        let expected_fp = if is_corrupt_reset {
            None
        } else {
            page.global_policy_fp.clone()
        };
        let mut next = if is_corrupt_reset {
            gitspace_domain::discovery::Layer::new()
        } else {
            page.global_policy.clone()
        };
        match value {
            Some(ov) => {
                next.insert(field.into(), ov);
            }
            None => {
                next.remove(field);
            }
        }
        let next_bg = next.clone();
        let task = cx.background_spawn(async move {
            let new_fp =
                global_db.save_global_policy_layer_checked(&next_bg, expected_fp.as_ref())?;
            let eff_manual = match global_db.effective_manual_project_approval(key) {
                Ok(pair) => pair,
                Err(e) => (true, format!("策略异常（已保护）：{e}")),
            };
            let eff_cmd_policy = match global_db.effective_ops_command_policy(key, ".") {
                Ok(pair) => pair,
                Err(e) => (
                    gitspace_domain::jobs::CommandPolicy::Strict,
                    format!("策略异常：{e}"),
                ),
            };
            let eff_cmd_activation = match global_db.effective_ops_require_command_activation(key) {
                Ok(pair) => pair,
                Err(e) => (true, format!("策略异常（已保护）：{e}")),
            };
            Ok::<_, io::Error>((
                next_bg,
                new_fp,
                eff_manual,
                eff_cmd_policy,
                eff_cmd_activation,
            ))
        });
        cx.spawn_in(w, async move |owner, cx| {
            let res = task.await;
            let _ = cx.update(|w, cx| {
                let _ = owner.update(cx, |v, cx| {
                    // 文件已成功落盘时，即使等待期间切换了工作区也须广播刷新其他打开标签页。
                    if res.is_ok() {
                        cx.emit(WorkspaceEvent::GlobalPolicyChanged);
                    }
                    if v.workspace_key() != Some(key) {
                        return;
                    }
                    let is_latest = v
                        .settings
                        .as_ref()
                        .is_some_and(|p| p.global_save_seq == req_seq);
                    if !is_latest {
                        return;
                    }
                    match res {
                        Ok((saved, new_fp, eff_manual, eff_cmd_policy, eff_cmd_activation)) => {
                            if let Some(page) = &mut v.settings {
                                page.global_policy = saved;
                                page.global_policy_fp = Some(new_fp);
                                page.global_policy_error = None;
                                page.effective_manual_approval = eff_manual.clone();
                                page.effective_ops_command_policy = eff_cmd_policy.clone();
                                page.effective_ops_require_activation = eff_cmd_activation.clone();
                                let detail = match field {
                                    "ops.command_policy" => format!(
                                        "{}（当前工作区生效：{} · 来源：{}）",
                                        label,
                                        eff_cmd_policy.0.label(),
                                        eff_cmd_policy.1
                                    ),
                                    "ops.require_command_activation" => format!(
                                        "{}（当前工作区生效：{} · 来源：{}）",
                                        label,
                                        if eff_cmd_activation.0 {
                                            "须桌面激活"
                                        } else {
                                            "即刻可执行"
                                        },
                                        eff_cmd_activation.1
                                    ),
                                    _ => format!(
                                        "{}已更新（当前工作区生效：{} · 来源：{}）",
                                        label,
                                        if eff_manual.0 { "开启" } else { "关闭" },
                                        eff_manual.1
                                    ),
                                };
                                page.notice = Some((detail, false));
                            }
                            if let Some(b) = &mut v.board {
                                b.set_approval_policy(eff_manual.0, eff_manual.1);
                            }
                            v.refresh_settings_preview(w, cx);
                        }
                        Err(e) => {
                            if let Some(page) = &mut v.settings {
                                page.notice = Some((format!("保存全局策略失败 · {e}"), true));
                            }
                        }
                    }
                    cx.notify();
                });
            });
        })
        .detach();
    }

    /// 修改策略字段后即时同步 JSON 编辑器与右侧实时试算。
    fn mutate_policy(
        &mut self,
        w: &mut Window,
        cx: &mut Context<Self>,
        f: impl FnOnce(&mut Policy, &Option<String>),
    ) {
        let Some(page) = &mut self.settings else {
            return;
        };
        f(&mut page.policy, &page.scope_repo);
        page.policy.repositories.retain(|_, l| !l.is_empty());
        let p = LocalRegistry::format_policy(&page.policy);
        page.policy_editor.update(cx, |s, cx| s.set_value(p, w, cx));
        page.notice = None;
        cx.notify();
    }

    /// 层级切换条（工作区默认 / 已登记单仓），并在仓名后标出当前已覆写项数。
    fn scope_bar(&self, page: &SettingsPage, cx: &Context<Self>) -> Div {
        let repos: Vec<String> = self
            .session
            .profile
            .as_ref()
            .map(|p| {
                p.repositories
                    .iter()
                    .map(|r| r.relative_path.display().to_string())
                    .collect()
            })
            .unwrap_or_default();
        let ws_count = page.policy.workspace.len();
        let total_repo_overrides: usize = page.policy.repositories.values().map(|l| l.len()).sum();
        let shadow_count: usize = page
            .policy
            .repositories
            .values()
            .map(|l| {
                l.keys()
                    .filter(|k| page.policy.workspace.contains_key(*k))
                    .count()
            })
            .sum();
        let mut wrap = shell::segmented_wrap(cx)
            .w_full()
            .flex_shrink_1()
            .min_w_0()
            .flex_wrap();
        wrap = wrap.child(
            shell::segmented_item("scope-ws", page.scope_repo.is_none(), cx)
                .child("工作区默认")
                .when(ws_count > 0, |e| {
                    e.child(
                        div()
                            .text_size(crate::themes::type_scale(cx).micro)
                            .text_color(cx.theme().muted_foreground)
                            .child(ws_count.to_string()),
                    )
                })
                .on_click(cx.listener(|v, _, _, cx| {
                    if let Some(s) = &mut v.settings {
                        s.scope_repo = None;
                        cx.notify();
                    }
                })),
        );
        for (i, repo) in repos.into_iter().enumerate() {
            let active = page.scope_repo.as_deref() == Some(repo.as_str());
            let cnt = page.policy.repositories.get(&repo).map_or(0, |l| l.len());
            let r_set = repo.clone();
            let label = match self.workspace_root_path() {
                Some(root) => super::format_repo_key_display(root, &repo),
                None if repo == "." => "根仓".to_owned(),
                None => repo.clone(),
            };
            wrap = wrap.child(
                shell::segmented_item(SharedString::from(format!("scope-repo-{i}")), active, cx)
                    .child(label)
                    .when(cnt > 0, |e| {
                        e.child(
                            div()
                                .text_size(crate::themes::type_scale(cx).micro)
                                .text_color(cx.theme().primary)
                                .child(cnt.to_string()),
                        )
                    })
                    .on_click(cx.listener(move |v, _, _, cx| {
                        if let Some(s) = &mut v.settings {
                            s.scope_repo = Some(r_set.clone());
                            cx.notify();
                        }
                    })),
            );
        }
        v_flex()
            .w_full()
            .flex_shrink_0()
            .gap_1p5()
            .child(
                h_flex()
                    .w_full()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .text_xs()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(cx.theme().muted_foreground)
                            .child("编辑层级"),
                    )
                    .child(div().flex_1())
                    .child(
                        div()
                            .text_size(crate::themes::type_scale(cx).caption)
                            .text_color(cx.theme().muted_foreground)
                            .child(if page.scope_repo.is_some() {
                                "单仓差量覆写 · 权限只能收窄"
                            } else {
                                "作用于本区全部未单独覆写的仓"
                            }),
                    )
                    .when(
                        page.scope_repo.is_none() && total_repo_overrides > 0,
                        |row| {
                            let btn_label = if shadow_count > 0 {
                                format!("覆盖单仓个性化配置 ({shadow_count})…")
                            } else {
                                format!("管理单仓覆写 ({total_repo_overrides})…")
                            };
                            row.child(
                                Button::new("open-overwrite-repo-overrides")
                                    .xsmall()
                                    .outline()
                                    .label(btn_label)
                                    .on_click(cx.listener(|v, _, w, cx| {
                                        v.open_overwrite_repo_overrides_dialog(w, cx);
                                    })),
                            )
                        },
                    ),
            )
            .child(wrap)
    }

    /// 打开「用工作区默认覆盖单仓个性化配置」弹窗：预览将覆盖的每个仓与字段原值→目标值。
    fn open_overwrite_repo_overrides_dialog(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let Some(page) = &self.settings else { return };
        let cur_section = page.section;
        let policy_snapshot = page.policy.clone();
        let all_repos: BTreeSet<String> = policy_snapshot.repositories.keys().cloned().collect();
        if all_repos.is_empty() {
            return;
        }
        let mode_state = cx.new(|_| {
            let has_shadow = policy_snapshot
                .repositories
                .values()
                .any(|l| l.keys().any(|k| policy_snapshot.workspace.contains_key(k)));
            if has_shadow { 0usize } else { 1usize }
        });
        let selected_repos = cx.new(|_| all_repos);
        let owner = cx.weak_entity();
        w.open_dialog(cx, move |dialog, _, cx| {
            let mode = *mode_state.read(cx);
            let checked = selected_repos.read(cx).clone();
            type OverwriteField = (String, String, String, String);
            let mut per_repo: Vec<(String, Vec<OverwriteField>)> = Vec::new();
            for (repo, layer) in &policy_snapshot.repositories {
                let mut fields = Vec::new();
                for (fk, ov) in layer {
                    let include = match mode {
                        0 => policy_snapshot.workspace.contains_key(fk),
                        1 => Self::section_for_policy_key(fk) == cur_section,
                        _ => true,
                    };
                    if !include {
                        continue;
                    }
                    let (_, label) = super::policy::policy_field_meta(fk);
                    let old_txt = Self::format_override_preview(Some(ov));
                    let new_txt =
                        Self::format_override_preview(policy_snapshot.workspace.get(fk));
                    fields.push((fk.clone(), label, old_txt, new_txt));
                }
                if !fields.is_empty() {
                    per_repo.push((repo.clone(), fields));
                }
            }
            let total_selected_fields: usize = per_repo
                .iter()
                .filter(|(r, _)| checked.contains(r))
                .map(|(_, fs)| fs.len())
                .sum();
            let mode_cb = mode_state.clone();
            let mode_seg = shell::segmented_bar(
                "overwrite-repo-mode",
                &["仅覆盖同名项", "当前分组全部单仓项", "清空全部单仓覆写"],
                mode,
                move |ix, _, cx| {
                    mode_cb.update(cx, |m, cx| {
                        *m = ix;
                        cx.notify();
                    });
                },
            );
            let mut body = v_flex().w_full().gap_3().child(mode_seg);
            if per_repo.is_empty() {
                body = body.child(
                    div()
                        .py_6()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child("当前模式下没有将被覆盖的单仓个性化配置，可切换上方范围。"),
                );
            } else {
                let mut list = v_flex()
                    .id("ow-repo-list")
                    .w_full()
                    .max_h(px(340.))
                    .overflow_y_scroll()
                    .rounded(px(7.))
                    .border_1()
                    .border_color(cx.theme().border)
                    .bg(cx.theme().muted.opacity(0.22));
                for (ri, (repo, fields)) in per_repo.iter().enumerate() {
                    let is_on = checked.contains(repo);
                    let sel_cb = selected_repos.clone();
                    let r_toggle = repo.clone();
                    let mut group = v_flex()
                        .when(ri > 0, |g| {
                            g.border_t_1().border_color(cx.theme().border.opacity(0.7))
                        })
                        .child(
                            h_flex()
                                .px_3()
                                .py_2()
                                .gap_2()
                                .items_center()
                                .bg(cx.theme().background.opacity(0.7))
                                .child(
                                    Checkbox::new(("ow-repo-chk", ri))
                                        .small()
                                        .checked(is_on)
                                        .label(format!("{repo}（将覆盖 {} 项）", fields.len()))
                                        .on_change(move |val: &bool, _, cx| {
                                            sel_cb.update(cx, |set, cx| {
                                                if *val {
                                                    set.insert(r_toggle.clone());
                                                } else {
                                                    set.remove(&r_toggle);
                                                }
                                                cx.notify();
                                            });
                                        }),
                                ),
                        );
                    for (fk, label, old_txt, new_txt) in fields {
                        group = group.child(
                            h_flex()
                                .px_4()
                                .py_1p5()
                                .gap_2()
                                .items_start()
                                .border_t_1()
                                .border_color(cx.theme().border.opacity(0.4))
                                .child(
                                    v_flex()
                                        .flex_1()
                                        .min_w_0()
                                        .gap(px(1.))
                                        .child(
                                            h_flex()
                                                .gap_1p5()
                                                .items_center()
                                                .child(
                                                    div()
                                                        .text_xs()
                                                        .font_weight(FontWeight::MEDIUM)
                                                        .child(label.clone()),
                                                )
                                                .child(
                                                    div()
                                                        .font_family(
                                                            cx.theme().mono_font_family.clone(),
                                                        )
                                                        .text_size(
                                                            crate::themes::type_scale(cx).caption,
                                                        )
                                                        .text_color(cx.theme().muted_foreground)
                                                        .child(fk.clone()),
                                                ),
                                        )
                                        .child(
                                            div()
                                                .text_size(crate::themes::type_scale(cx).caption)
                                                .font_family(cx.theme().mono_font_family.clone())
                                                .whitespace_normal()
                                                .child(format!("{old_txt}  →  {new_txt}")),
                                        ),
                                ),
                        );
                    }
                    list = list.child(group);
                }
                body = body.child(list);
            }
            let pairs_to_remove: Vec<(String, String)> = per_repo
                .iter()
                .filter(|(r, _)| checked.contains(r))
                .flat_map(|(r, fs)| fs.iter().map(|(k, _, _, _)| (r.clone(), k.clone())))
                .collect();
            let repo_cnt = per_repo
                .iter()
                .filter(|(r, _)| checked.contains(r))
                .count();
            let o_apply = owner.clone();
            dialog
                .w(px(620.))
                .title("用工作区默认覆盖单仓个性化配置")
                .child(
                    v_flex()
                        .gap_2()
                        .child(
                            div()
                                .text_xs()
                                .text_color(cx.theme().muted_foreground)
                                .whitespace_normal()
                                .child("覆盖操作将移除所选单仓的对应个性化覆写，使其立即继承工作区默认或上层预设；修改先写入草稿，点击底部「保存并生效」后激活。"),
                        )
                        .child(body),
                )
                .footer(
                    DialogFooter::new()
                        .child(
                            Button::new("ow-cancel")
                                .small()
                                .ghost()
                                .label("取消")
                                .on_click(|_, w, cx| w.close_dialog(cx)),
                        )
                        .child(
                            Button::new("ow-confirm")
                                .small()
                                .primary()
                                .disabled(total_selected_fields == 0)
                                .label(format!("确认覆盖（移除 {total_selected_fields} 项）"))
                                .on_click(move |_, w, cx| {
                                    w.close_dialog(cx);
                                    let pairs = pairs_to_remove.clone();
                                    let _ = o_apply.update(cx, |v, cx| {
                                        if let Some(s) = &mut v.settings {
                                            for (repo, fk) in &pairs {
                                                if let Some(layer) =
                                                    s.policy.repositories.get_mut(repo)
                                                {
                                                    layer.remove(fk);
                                                }
                                            }
                                            s.policy.repositories.retain(|_, l| !l.is_empty());
                                            s.notice = Some((
                                                format!(
                                                    "已移除 {repo_cnt} 个仓库共 {total_selected_fields} 项单仓覆写，请点击「保存并生效」启用。"
                                                ),
                                                false,
                                            ));
                                            Self::sync_editors_from_models(s, w, cx);
                                            cx.notify();
                                        }
                                    });
                                }),
                        ),
                )
        });
    }

    /// 渲染设置页三栏主视图（分类导航 + 居中分组卡片表单 + 右侧实时生效预览与来源追溯）。
    pub(super) fn settings_body(
        &self,
        page: &SettingsPage,
        w: &Window,
        cx: &Context<Self>,
    ) -> AnyElement {
        let mut nav_list = v_flex()
            .id("settings-nav")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .p_2()
            .gap(px(2.));
        for (group_title, items) in [
            ("偏好设置", SettingsSection::pref_items()),
            ("工作区自动配置", SettingsSection::policy_items()),
        ] {
            nav_list = nav_list.child(
                div()
                    .px_2p5()
                    .pt_2p5()
                    .pb_1()
                    .text_size(crate::themes::type_scale(cx).micro)
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(cx.theme().muted_foreground)
                    .child(group_title),
            );
            for &(section, label, glyph) in items {
                let active = page.section == section;
                let ov_count = section_override_count(page, section);
                nav_list = nav_list.child(
                    shell::selectable_row_focused(("set-nav", section as usize), active, true, cx)
                        .h(px(32.))
                        .child(shell::icon(glyph).size(px(14.)).text_color(if active {
                            cx.theme().primary
                        } else {
                            cx.theme().muted_foreground
                        }))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_size(crate::themes::type_scale(cx).compact)
                                .when(active, |e| e.font_weight(FontWeight::MEDIUM))
                                .child(label),
                        )
                        .when(ov_count > 0, |r| r.child(shell::count_badge(ov_count, cx)))
                        .on_click(cx.listener(move |v, _, w, cx| {
                            if let Some(s) = &mut v.settings {
                                s.section = section;
                                s.notice = None;
                            }
                            if section == SettingsSection::Automation && v.ops.is_none() {
                                v.ensure_ops_loaded(w, cx);
                            }
                            if section == SettingsSection::ExternalApps {
                                v.refresh_settings_external_apps_cache(false, w, cx);
                            }
                            if section == SettingsSection::AiAgents {
                                v.refresh_settings_ai_agents_cache(false, w, cx);
                            }
                            cx.notify();
                        })),
                );
            }
        }
        let nav = v_flex()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .h_full()
            .overflow_hidden()
            .bg(shell::sidebar_inner_bg(cx))
            .child(shell::toolbar(cx).child(shell::title("设置")))
            .child(nav_list);

        let show_inspector = page.section.shows_inspector()
            && page.show_inspector
            && !page.raw_mode
            && w.viewport_size().width >= px(1080.);

        let mut header = shell::toolbar(cx).px_4().gap_2().child(
            h_flex()
                .flex_1()
                .min_w_0()
                .gap_2()
                .items_baseline()
                .child(
                    div()
                        .text_sm()
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(page.section.title()),
                )
                .child(
                    div()
                        .min_w_0()
                        .truncate()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child(page.section.subtitle()),
                ),
        );
        if page.section.has_raw() {
            let raw = page.raw_mode;
            header = header
                .child(
                    Button::new("settings-mode-toggle")
                        .xsmall()
                        .outline()
                        .icon(
                            shell::icon(if raw { "sliders-horizontal" } else { "braces" })
                                .size(px(13.)),
                        )
                        .label(if raw { "表单" } else { "JSON" })
                        .on_click(cx.listener(move |v, _, w, cx| {
                            if raw {
                                if v.parse_editors_into_models(w, cx)
                                    && let Some(s) = &mut v.settings
                                {
                                    s.raw_mode = false;
                                }
                            } else if let Some(s) = &mut v.settings {
                                if s.section == SettingsSection::Documents
                                    && let Err(msg) = Self::flush_doc_inputs_to_model(s, cx)
                                {
                                    s.notice = Some((msg, true));
                                    cx.notify();
                                    return;
                                }
                                Self::sync_editors_from_models(s, w, cx);
                                s.raw_mode = true;
                            }
                            cx.notify();
                        })),
                )
                .when(!raw, |h| {
                    h.child(
                        shell::tool(
                            "settings-inspector-toggle",
                            "panel-right",
                            if page.show_inspector {
                                "收起生效预览"
                            } else {
                                "展开生效预览"
                            },
                        )
                        .xsmall()
                        .on_click(cx.listener(|v, _, _, cx| {
                            if let Some(s) = &mut v.settings {
                                s.show_inspector = !s.show_inspector;
                                cx.notify();
                            }
                        })),
                    )
                })
                .child(
                    shell::tool("settings-reload", "refresh-cw", "重新读取配置文件")
                        .xsmall()
                        .on_click(cx.listener(|v, _, w, cx| {
                            v.load_settings_files(w, cx);
                            v.refresh_settings_preview(w, cx);
                        })),
                );
        }

        let content = if page.raw_mode && page.section.has_raw() {
            match page.section {
                SettingsSection::Workspace => self.raw_editor_view(
                    "discovery",
                    "发现配置 JSON",
                    &page.discovery_editor,
                    false,
                    cx,
                ),
                SettingsSection::Documents => self.raw_editor_view(
                    "documents",
                    "文档库配置 JSON",
                    &page.documents_editor,
                    false,
                    cx,
                ),
                _ => self.raw_editor_view(
                    "policy",
                    "策略草稿 JSON（分支/工作树/交付/MCP/运维/CI-CD）",
                    &page.policy_editor,
                    true,
                    cx,
                ),
            }
            .into_any_element()
        } else {
            match page.section {
                SettingsSection::Appearance => self.settings_appearance(cx).into_any_element(),
                SettingsSection::GitPrefs => self.settings_git_prefs(cx).into_any_element(),
                SettingsSection::ExternalApps => {
                    self.settings_external_apps(page, cx).into_any_element()
                }
                SettingsSection::AiAgents => self.settings_ai_agents(page, cx).into_any_element(),
                SettingsSection::Shortcuts => self.settings_shortcuts(cx).into_any_element(),
                SettingsSection::Workspace => self.settings_workspace(page, cx).into_any_element(),
                SettingsSection::Worktrees => self.settings_worktrees(page, cx).into_any_element(),
                SettingsSection::Documents => self.settings_documents(page, cx).into_any_element(),
                SettingsSection::Delivery => self.settings_delivery(page, cx).into_any_element(),
                SettingsSection::Mcp => self.settings_mcp(page, cx).into_any_element(),
                SettingsSection::Automation => {
                    self.settings_automation(page, cx).into_any_element()
                }
            }
        };

        let mut center = shell::pane(cx).child(header);
        if let Some((msg, is_err)) = &page.notice {
            center = center.child(
                h_flex()
                    .px_4()
                    .py_2()
                    .gap_2()
                    .flex_shrink_0()
                    .items_center()
                    .border_b_1()
                    .border_color(cx.theme().border)
                    .bg(if *is_err {
                        cx.theme().danger.opacity(0.08)
                    } else {
                        cx.theme().success.opacity(0.08)
                    })
                    .text_xs()
                    .text_color(if *is_err {
                        cx.theme().danger
                    } else {
                        cx.theme().success
                    })
                    .child(
                        shell::icon(if *is_err {
                            "circle-alert"
                        } else {
                            "circle-check"
                        })
                        .size(px(14.)),
                    )
                    .child(div().flex_1().child(msg.clone())),
            );
        }
        center = center.child(content);

        let group = h_resizable("settings-columns")
            .with_state(&page.panes)
            .child(
                resizable_panel()
                    .size(px(204.))
                    .flex_grow_0()
                    .size_range(px(168.)..px(260.))
                    .child(nav),
            )
            .child(
                resizable_panel()
                    .size_range(px(460.)..Pixels::MAX)
                    .child(center),
            )
            .child(
                resizable_panel()
                    .visible(show_inspector)
                    .size(px(304.))
                    .flex_grow_0()
                    .size_range(px(250.)..px(420.))
                    .child(self.settings_inspector(page, cx)),
            );

        shell::panel(cx)
            .flex_1()
            .w_full()
            .child(group)
            .into_any_element()
    }

    /// 右侧实时「生效预览与来源追溯」面板（对齐架构设计文档 §7.2）。
    fn settings_inspector(&self, page: &SettingsPage, cx: &Context<Self>) -> Div {
        let pack_label = match page.policy.pack {
            Pack::General => "通用预设",
            Pack::Fixed => "固定模板目录",
            Pack::GitFlow => "Git Flow",
            Pack::TrunkBased => "主干开发",
        };
        let ws_ov = page.policy.workspace.len();
        let repo_ov = page
            .scope_repo
            .as_ref()
            .and_then(|r| page.policy.repositories.get(r))
            .map_or(0, |l| l.len());
        let sample_repo = page
            .scope_repo
            .as_deref()
            .or_else(|| {
                self.session
                    .profile
                    .as_ref()
                    .and_then(|p| p.repositories.first())
                    .and_then(|r| r.relative_path.to_str())
            })
            .unwrap_or("app");

        let preview_slug =
            if resolve_effective_raw(&page.policy, &page.scope_repo, "task.slug_style")
                == "zh_short"
            {
                "中文简述"
            } else {
                "demo"
            };
        let sub_tpl = |tpl: &str| {
            tpl.replace("{repo}", sample_repo)
                .replace("{id}", "REQ-001")
                .replace("{round}", "1")
                .replace("{slug}", preview_slug)
                .replace("{date}", "20261220")
                .replace("{year}", "2026")
        };
        let task_path_tpl = resolve_effective_raw(&page.policy, &page.scope_repo, "task.path");
        let task_branch_tpl = resolve_effective_raw(&page.policy, &page.scope_repo, "task.branch");
        let tpl_path = resolve_effective_raw(&page.policy, &page.scope_repo, "template.path");
        let default_co = resolve_effective_raw(&page.policy, &page.scope_repo, "checkout.default");
        let gen_files =
            resolve_effective_raw(&page.policy, &page.scope_repo, "git.generated_files");
        let policy_dirty = page
            .policy_baseline
            .as_ref()
            .is_some_and(|base| base != &page.policy);
        let doc_req = if page.inputs.doc_req.read(cx).value().trim().is_empty() {
            page.docs.layout.requirements.clone()
        } else {
            page.inputs.doc_req.read(cx).value().trim().to_owned()
        };
        let doc_folder = {
            let v = page.inputs.doc_folder.read(cx).value().trim().to_owned();
            if v.is_empty() {
                "{id}__{slug}".into()
            } else {
                v
            }
        };
        let doc_primary = {
            let v = page.inputs.doc_primary.read(cx).value().trim().to_owned();
            if v.is_empty() {
                page.docs.layout.primary.clone()
            } else {
                v
            }
        };

        let mut warnings: Vec<&'static str> = vec![];
        if page.section == SettingsSection::Documents {
            if !doc_folder.contains("{id}") {
                warnings.push("文档目录模板缺少 `{id}` 占位符，无法唯一定位需求。");
            }
            if !doc_primary.ends_with(".md") {
                warnings.push("需求主文件名必须以 `.md` 结尾。");
            }
        } else if task_path_tpl.starts_with('/') || task_path_tpl.contains("..") {
            warnings.push("任务工作树路径含绝对路径或 `..`，保存时将被拒绝。");
        }

        let kv_item = |label: &'static str, val: String, mono: bool| {
            v_flex()
                .px_3()
                .py_1p5()
                .gap(px(2.))
                .child(
                    div()
                        .text_size(crate::themes::type_scale(cx).micro)
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(cx.theme().muted_foreground)
                        .child(label),
                )
                .child(
                    div()
                        .px_2()
                        .py_1()
                        .rounded(px(5.))
                        .bg(cx.theme().muted.opacity(0.45))
                        .text_size(crate::themes::type_scale(cx).caption)
                        .when(mono, |d| d.font_family(cx.theme().mono_font_family.clone()))
                        .whitespace_normal()
                        .child(val),
                )
        };

        if page.section == SettingsSection::Documents {
            let root_label = {
                let raw_root = page.inputs.doc_root.read(cx).value().trim().to_owned();
                if raw_root.is_empty() {
                    page.docs
                        .root
                        .clone()
                        .unwrap_or_else(|| "<工作区>/.gitspace-vault（默认）".into())
                } else {
                    raw_root
                }
            };
            let know_dir = {
                let raw_k = page.inputs.doc_know.read(cx).value().trim().to_owned();
                if raw_k.is_empty() {
                    page.docs.layout.knowledge.clone()
                } else {
                    raw_k
                }
            };
            let doc_preview = card(
                "文档库路径与结构试算",
                Some("仅反映 document-settings.json，独立于 policy.json 策略草稿"),
                None,
                cx,
            )
            .child(
                v_flex()
                    .py_1p5()
                    .child(kv_item("文档库根路径", root_label, true))
                    .child(kv_item(
                        "需求主文档",
                        format!("{doc_req}/2026/{}/{doc_primary}", sub_tpl(&doc_folder)),
                        true,
                    ))
                    .child(kv_item("知识库目录", format!("{know_dir}/"), true))
                    .child(kv_item(
                        "额外挂载目录",
                        format!("{} 个", page.docs.layout.extra_dirs.len()),
                        false,
                    )),
            );
            let idx_preview = card("SQLite FTS5 v2 索引概览", None, None, cx).child(
                if let Some(st) = page.doc_index_stats.as_ref() {
                    v_flex()
                        .py_1p5()
                        .child(kv_item(
                            "索引 Schema",
                            format!("v{}", st.schema_version),
                            false,
                        ))
                        .child(kv_item(
                            "覆盖规模",
                            format!(
                                "{} 篇文档 · {} 个章节 · {} 条引用边",
                                st.doc_count, st.section_count, st.edge_count
                            ),
                            false,
                        ))
                        .child(kv_item(
                            "磁盘占用",
                            format!("{} KB", st.bytes / 1024),
                            false,
                        ))
                } else {
                    v_flex().p_3().child(
                        div()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child("打开「文档」视图后可读取实时索引统计。"),
                    )
                },
            );
            let mut body = v_flex()
                .id("settings-doc-inspector-scroll")
                .flex_1()
                .min_h_0()
                .overflow_y_scroll()
                .p_3()
                .gap_3()
                .child(doc_preview)
                .child(idx_preview);
            for w in warnings {
                body = body.child(
                    h_flex()
                        .p_2p5()
                        .gap_2()
                        .items_start()
                        .rounded(px(7.))
                        .border_1()
                        .border_color(cx.theme().danger.opacity(0.35))
                        .bg(cx.theme().danger.opacity(0.08))
                        .text_xs()
                        .text_color(cx.theme().danger)
                        .child(shell::icon("circle-alert").size(px(13.)).mt(px(1.)))
                        .child(div().flex_1().min_w_0().whitespace_normal().child(w)),
                );
            }
            return shell::pane(cx)
                .bg(cx.theme().sidebar.opacity(0.65))
                .child(shell::toolbar(cx).child(shell::title("文档库实时预览")))
                .child(body);
        }

        let chain_card = card("继承链与来源", None, None, cx).child(
            v_flex()
                .p_3()
                .gap_1p5()
                .text_xs()
                .child(
                    h_flex()
                        .justify_between()
                        .child(
                            div()
                                .text_color(cx.theme().muted_foreground)
                                .child("1. 基础预设包"),
                        )
                        .child(shell::badge(pack_label, shell::Tone::Primary, cx)),
                )
                .child(
                    h_flex()
                        .justify_between()
                        .child(
                            div()
                                .text_color(cx.theme().muted_foreground)
                                .child("2. 仓特征自动装配"),
                        )
                        .child(shell::badge(
                            format!("{} 个自定义提供方", page.discovery.providers.len()),
                            shell::Tone::Neutral,
                            cx,
                        )),
                )
                .child(
                    h_flex()
                        .justify_between()
                        .child(
                            div()
                                .text_color(cx.theme().muted_foreground)
                                .child("3. 工作区覆盖层"),
                        )
                        .child(shell::badge(
                            format!("{ws_ov} 项"),
                            if ws_ov > 0 {
                                shell::Tone::Success
                            } else {
                                shell::Tone::Neutral
                            },
                            cx,
                        )),
                )
                .child(
                    h_flex()
                        .justify_between()
                        .child(
                            div()
                                .text_color(cx.theme().muted_foreground)
                                .child("4. 当前单仓覆写"),
                        )
                        .child(shell::badge(
                            if page.scope_repo.is_some() {
                                format!("{repo_ov} 项")
                            } else {
                                "未选单仓".into()
                            },
                            if repo_ov > 0 {
                                shell::Tone::Warning
                            } else {
                                shell::Tone::Neutral
                            },
                            cx,
                        )),
                ),
        );

        let preview_card = card(
            "草稿实时预览",
            Some(if policy_dirty {
                "当前有未保存修改 · 基于示例 REQ-001"
            } else {
                "与当前草稿一致 · 基于示例 REQ-001"
            }),
            Some(
                shell::badge(
                    if policy_dirty {
                        "待保存"
                    } else {
                        "已同步"
                    },
                    if policy_dirty {
                        shell::Tone::Warning
                    } else {
                        shell::Tone::Success
                    },
                    cx,
                )
                .into_any_element(),
            ),
            cx,
        )
        .child(
            v_flex()
                .py_1p5()
                .child(kv_item("任务工作树", sub_tpl(&task_path_tpl), true))
                .child(kv_item("任务分支", sub_tpl(&task_branch_tpl), true))
                .when(
                    page.policy.pack == Pack::Fixed || !tpl_path.starts_with('（'),
                    |v| v.child(kv_item("固定模板树", sub_tpl(&tpl_path), true)),
                )
                .child(kv_item("默认工作目录", default_co, true))
                .child(kv_item("构建生成文件", gen_files, true))
                .child(kv_item(
                    "需求文档",
                    format!("{doc_req}/{}/{doc_primary}", sub_tpl(&doc_folder)),
                    true,
                )),
        );

        let mut repos_card = card(
            "仓库生效状态",
            None,
            Some(
                Button::new("insp-recalc")
                    .xsmall()
                    .ghost()
                    .icon(shell::icon("refresh-cw").size(px(12.)))
                    .tooltip("重新测算已生效策略")
                    .on_click(cx.listener(|v, _, w, cx| v.refresh_settings_preview(w, cx)))
                    .into_any_element(),
            ),
            cx,
        );
        if page.preview_loading {
            repos_card = repos_card.child(
                h_flex()
                    .p_3()
                    .gap_2()
                    .items_center()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child(Spinner::new().xsmall())
                    .child("正在测算…"),
            );
        } else if let Some(plan) = &page.preview {
            let mut list = v_flex().py_1();
            for row in plan.repositories() {
                let conflict = row.proposed.conflicted();
                let name = self.repo_display_name(&row.checkout.relative_path);
                let placement = row
                    .proposed
                    .fields
                    .get("template.placement")
                    .and_then(|f| f.values.first())
                    .map(String::as_str)
                    .unwrap_or("—");
                let perms = row.proposed.allowed.len();
                list = list.child(
                    h_flex()
                        .px_3()
                        .py_1p5()
                        .gap_2()
                        .items_center()
                        .border_b_1()
                        .border_color(cx.theme().border.opacity(0.45))
                        .child(
                            v_flex()
                                .flex_1()
                                .min_w_0()
                                .child(
                                    div()
                                        .text_xs()
                                        .font_weight(FontWeight::MEDIUM)
                                        .truncate()
                                        .child(name),
                                )
                                .child(
                                    div()
                                        .text_size(crate::themes::type_scale(cx).micro)
                                        .text_color(cx.theme().muted_foreground)
                                        .child(format!("挂载:{placement} · {perms} 项权限")),
                                ),
                        )
                        .child(shell::badge(
                            if conflict { "冲突" } else { "生效" },
                            if conflict {
                                shell::Tone::Danger
                            } else {
                                shell::Tone::Success
                            },
                            cx,
                        )),
                );
            }
            repos_card = repos_card.child(list);
        } else {
            repos_card = repos_card.child(
                div()
                    .p_3()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child("尚未加载生效策略快照。"),
            );
        }

        let mut body = v_flex()
            .id("settings-inspector-scroll")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .p_3()
            .gap_3()
            .child(chain_card)
            .child(preview_card);
        for w in warnings {
            body = body.child(
                h_flex()
                    .p_2p5()
                    .gap_2()
                    .items_start()
                    .rounded(px(7.))
                    .border_1()
                    .border_color(cx.theme().danger.opacity(0.35))
                    .bg(cx.theme().danger.opacity(0.08))
                    .text_xs()
                    .text_color(cx.theme().danger)
                    .child(shell::icon("circle-alert").size(px(13.)).mt(px(1.)))
                    .child(div().flex_1().min_w_0().whitespace_normal().child(w)),
            );
        }
        body = body.child(repos_card).child(
            Button::new("insp-open-diff")
                .small()
                .outline()
                .w_full()
                .icon(shell::icon("git-compare").size(px(13.)))
                .label("打开全仓策略来源对比")
                .on_click(cx.listener(|v, _, w, cx| v.load_policy(Source::Active, w, cx))),
        );

        shell::pane(cx)
            .bg(cx.theme().sidebar.opacity(0.65))
            .child(shell::toolbar(cx).child(shell::title("生效预览与来源")))
            .child(body)
    }

    /// 通用 JSON 原文编辑视图。
    fn raw_editor_view(
        &self,
        target: &'static str,
        title: &'static str,
        editor: &Entity<EditorState>,
        with_preview: bool,
        cx: &Context<Self>,
    ) -> Div {
        let mut foot = shell::footer_bar(cx).child(
            div()
                .flex_1()
                .text_xs()
                .text_color(cx.theme().muted_foreground)
                .child("保存前自动校验结构；切回「表单」会重新解析当前内容。"),
        );
        if with_preview {
            foot = foot.child(
                Button::new("raw-save-only")
                    .small()
                    .outline()
                    .label("仅保存草稿")
                    .on_click(cx.listener(move |v, _, w, cx| {
                        v.save_config_file(target, false, w, cx);
                    })),
            );
        }
        foot = foot.child(
            Button::new("raw-save-main")
                .small()
                .primary()
                .label(if with_preview {
                    "保存并预览生效来源"
                } else {
                    "保存配置"
                })
                .on_click(cx.listener(move |v, _, w, cx| {
                    v.save_config_file(target, with_preview, w, cx);
                })),
        );
        v_flex()
            .flex_1()
            .min_h_0()
            .child(shell::section_header(title, None, cx))
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .child(Editor::new(editor).h(relative(1.))),
            )
            .child(foot)
    }

    /// 持久化并即时应用全局外观字体与字号配置。
    /// 通用策略文本/列表字段行：清楚呈现来源徽章、真实生效值与行内展开修改。
    #[allow(clippy::too_many_arguments)]
    fn policy_field_row(
        &self,
        page: &SettingsPage,
        key: &'static str,
        title: &'static str,
        desc: &'static str,
        as_list: bool,
        last: bool,
        cx: &Context<Self>,
    ) -> Div {
        self.policy_field_row_with_branches(page, key, title, desc, as_list, last, &[], cx)
    }

    /// 带本地分支快捷下拉的策略字段行：同时保留完整行内手填、`恢复继承` 与 `禁用` 操作。
    #[allow(clippy::too_many_arguments)]
    fn policy_field_row_with_branches(
        &self,
        page: &SettingsPage,
        key: &'static str,
        title: &'static str,
        desc: &'static str,
        as_list: bool,
        last: bool,
        branches: &[String],
        cx: &Context<Self>,
    ) -> Div {
        let layer = policy_layer(&page.policy, &page.scope_repo);
        let entry = layer.and_then(|l| l.get(key));
        let is_overridden = entry.is_some_and(|v| !matches!(v, Override::Inherit));
        let effective = resolve_effective_raw(&page.policy, &page.scope_repo, key);
        let effective_items = if as_list {
            split_csv(&effective)
        } else {
            Vec::new()
        };
        let editing = page.inputs.active_key == key;
        let badge = override_badge(layer, key, cx);
        let shadowed_repos: Vec<String> = if page.scope_repo.is_none() {
            page.policy
                .repositories
                .iter()
                .filter(|(_, l)| l.contains_key(key))
                .map(|(r, _)| r.clone())
                .collect()
        } else {
            Vec::new()
        };
        let shadowed_badge = (!shadowed_repos.is_empty()).then(|| {
            let count = shadowed_repos.len();
            let tip = format!("以下仓库存在单独覆写：\n{}", shadowed_repos.join("\n"));
            div()
                .id(SharedString::from(format!("shadow-tip-{key}")))
                .flex_shrink_0()
                .tooltip(move |w, cx| Tooltip::new(tip.clone()).build(w, cx))
                .child(shell::badge(
                    format!("{count} 仓单独覆写"),
                    shell::Tone::Warning,
                    cx,
                ))
        });
        let branch_btn = (!branches.is_empty()).then(|| {
            let list: Vec<String> = branches.iter().take(40).cloned().collect();
            let owner = cx.weak_entity();
            let selected = effective_items.clone();
            let cur_single = effective.clone();
            Button::new(SharedString::from(format!("br-pick-{key}")))
                .xsmall()
                .outline()
                .label("选分支 ▾")
                .dropdown_menu(move |mut menu, _, _| {
                    for br in &list {
                        let o_b = owner.clone();
                        let b_name = br.clone();
                        let is_selected = if as_list {
                            selected.iter().any(|s| s == br)
                        } else {
                            cur_single == *br
                        };
                        let label = if is_selected {
                            format!("✓ {br}")
                        } else {
                            br.clone()
                        };
                        menu = menu.item(PopupMenuItem::new(label).on_click(move |_, w, cx| {
                            let _ = o_b.update(cx, |v, cx| {
                                v.mutate_policy(w, cx, |pol, scope| {
                                    if as_list {
                                        let cur_raw = resolve_effective_raw(pol, scope, key);
                                        let mut next = split_csv(&cur_raw);
                                        if let Some(pos) = next.iter().position(|x| x == &b_name) {
                                            next.remove(pos);
                                        } else {
                                            next.push(b_name.clone());
                                        }
                                        let ov = if next.is_empty() {
                                            Override::Clear
                                        } else {
                                            Override::Set(next)
                                        };
                                        policy_layer_mut(pol, scope).insert(key.into(), ov);
                                    } else {
                                        policy_layer_mut(pol, scope).insert(
                                            key.into(),
                                            Override::Set(vec![b_name.clone()]),
                                        );
                                    }
                                });
                            });
                        }));
                    }
                    menu.scrollable(true).max_h(px(360.))
                })
        });

        let mut row = v_flex().when(!last, |r| {
            r.border_b_1().border_color(cx.theme().border.opacity(0.55))
        });
        row = row.child(
            h_flex()
                .w_full()
                .py_2p5()
                .px_4()
                .gap_3()
                .items_center()
                .child(
                    v_flex()
                        .flex_1()
                        .min_w_0()
                        .gap(px(2.))
                        .child(
                            h_flex()
                                .gap_1p5()
                                .flex_wrap()
                                .items_center()
                                .child(div().text_sm().font_weight(FontWeight::MEDIUM).child(title))
                                .child(badge)
                                .when_some(shadowed_badge, |r, b| r.child(b)),
                        )
                        .child(
                            div()
                                .text_xs()
                                .text_color(cx.theme().muted_foreground)
                                .child(desc),
                        ),
                )
                .child(
                    div()
                        .max_w(px(210.))
                        .px_2()
                        .py_1()
                        .rounded(px(5.))
                        .bg(cx.theme().muted.opacity(0.45))
                        .font_family(cx.theme().mono_font_family.clone())
                        .text_size(crate::themes::type_scale(cx).caption)
                        .text_color(if is_overridden {
                            cx.theme().foreground
                        } else {
                            cx.theme().muted_foreground
                        })
                        .truncate()
                        .child(if effective.is_empty() {
                            "（空）".into()
                        } else {
                            effective
                        }),
                )
                .child(
                    h_flex()
                        .flex_shrink_0()
                        .gap_1()
                        .when_some(branch_btn, |bar, btn| bar.child(btn))
                        .child(
                            Button::new(SharedString::from(format!("edit-{key}")))
                                .xsmall()
                                .outline()
                                .label(if editing { "收起" } else { "修改" })
                                .on_click(cx.listener(move |v, _, w, cx| {
                                    let already = v
                                        .settings
                                        .as_ref()
                                        .is_some_and(|s| s.inputs.active_key == key);
                                    if already {
                                        v.commit_active_policy_field(w, cx);
                                        cx.notify();
                                        return;
                                    }
                                    // 切换至新编辑行前自动提交上一行尚未点的输入，杜绝静默丢稿。
                                    v.commit_active_policy_field(w, cx);
                                    if let Some(s) = &mut v.settings {
                                        s.inputs.active_key = key.into();
                                        s.inputs.active_as_list = as_list;
                                        let seed = match policy_layer(&s.policy, &s.scope_repo)
                                            .and_then(|l| l.get(key))
                                        {
                                            Some(Override::Set(list)) => list.join(", "),
                                            Some(Override::Use(v)) => v.clone(),
                                            _ => String::new(),
                                        };
                                        s.inputs
                                            .field_text
                                            .update(cx, |i, cx| i.set_value(seed, w, cx));
                                        cx.notify();
                                    }
                                })),
                        )
                        .when(is_overridden, |bar| {
                            bar.child(
                                Button::new(SharedString::from(format!("inh-{key}")))
                                    .xsmall()
                                    .ghost()
                                    .icon(shell::icon("rotate-ccw").size(px(12.)))
                                    .tooltip("恢复继承默认值")
                                    .on_click(cx.listener(move |v, _, w, cx| {
                                        v.mutate_policy(w, cx, |pol, scope| {
                                            policy_layer_mut(pol, scope).remove(key);
                                        });
                                    })),
                            )
                        })
                        .when(!is_overridden, |bar| {
                            bar.child(
                                Button::new(SharedString::from(format!("dis-{key}")))
                                    .xsmall()
                                    .ghost()
                                    .icon(shell::icon("ban").size(px(12.)))
                                    .tooltip("在当前层级显式禁用")
                                    .on_click(cx.listener(move |v, _, w, cx| {
                                        v.mutate_policy(w, cx, |pol, scope| {
                                            policy_layer_mut(pol, scope)
                                                .insert(key.into(), Override::Disable);
                                        });
                                    })),
                            )
                        }),
                ),
        );
        if editing {
            row = row.child(
                h_flex()
                    .px_4()
                    .pb_3()
                    .gap_2()
                    .bg(cx.theme().muted.opacity(0.22))
                    .child(
                        div()
                            .flex_1()
                            .child(Input::new(&page.inputs.field_text).small()),
                    )
                    .child(
                        Button::new(SharedString::from(format!("clr-{key}")))
                            .xsmall()
                            .ghost()
                            .label("清空")
                            .on_click(cx.listener(move |v, _, w, cx| {
                                v.mutate_policy(w, cx, |pol, scope| {
                                    policy_layer_mut(pol, scope)
                                        .insert(key.into(), Override::Clear);
                                });
                                if let Some(s) = &mut v.settings {
                                    s.inputs.active_key.clear();
                                }
                            })),
                    )
                    .child(
                        Button::new(SharedString::from(format!("apply-{key}")))
                            .xsmall()
                            .primary()
                            .label("应用")
                            .on_click(cx.listener(move |v, _, w, cx| {
                                let raw = v
                                    .settings
                                    .as_ref()
                                    .map(|s| s.inputs.field_text.read(cx).value().to_string())
                                    .unwrap_or_default();
                                let vals = if as_list {
                                    split_csv(&raw)
                                } else {
                                    let t = raw.trim();
                                    if t.is_empty() {
                                        vec![]
                                    } else {
                                        vec![t.to_owned()]
                                    }
                                };
                                v.mutate_policy(w, cx, |pol, scope| {
                                    let ov = if vals.is_empty() {
                                        Override::Clear
                                    } else {
                                        Override::Set(vals)
                                    };
                                    policy_layer_mut(pol, scope).insert(key.into(), ov);
                                });
                                if let Some(s) = &mut v.settings {
                                    s.inputs.active_key.clear();
                                }
                            })),
                    ),
            );
        }
        row
    }

    /// 策略底栏。
    fn policy_footer(&self, cx: &Context<Self>) -> Div {
        shell::footer_bar(cx)
            .px_4()
            .child(
                div()
                    .flex_1()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child("修改先写入本区草稿，预览并本人确认后生效。"),
            )
            .child(
                Button::new("set-policy-restore")
                    .small()
                    .ghost()
                    .label("撤销未保存")
                    .on_click(cx.listener(|v, _, w, cx| {
                        if let Some(s) = &mut v.settings
                            && let Some(base) = s.policy_baseline.clone()
                        {
                            s.policy = base;
                            Self::sync_editors_from_models(s, w, cx);
                            s.notice = Some(("已恢复为上次磁盘加载的策略草稿。".into(), false));
                            cx.notify();
                        }
                    })),
            )
            .child(
                Button::new("set-policy-save")
                    .small()
                    .outline()
                    .label("保存草稿")
                    .on_click(cx.listener(|v, _, w, cx| {
                        v.save_config_file("policy", false, w, cx);
                    })),
            )
            .child(
                Button::new("set-policy-preview")
                    .small()
                    .primary()
                    .label("保存并生效")
                    .on_click(cx.listener(|v, _, w, cx| {
                        v.save_and_confirm_policy_dialog(w, cx);
                    })),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::policy_placement_index;
    use gitspace_domain::discovery::Override;

    #[test]
    fn policy_placement_index_handles_use_and_set_forms() {
        assert_eq!(
            policy_placement_index(Some(&Override::Use("reference".into()))),
            Some(0)
        );
        assert_eq!(
            policy_placement_index(Some(&Override::Use("fixed".into()))),
            Some(1)
        );
        assert_eq!(
            policy_placement_index(Some(&Override::Use("primary".into()))),
            Some(2)
        );
        assert_eq!(
            policy_placement_index(Some(&Override::Use("direct".into()))),
            Some(3)
        );
        assert_eq!(
            policy_placement_index(Some(&Override::Set(vec!["fixed_tree".into()]))),
            Some(1)
        );
        assert_eq!(
            policy_placement_index(Some(&Override::Set(vec!["main_checkout".into()]))),
            Some(2)
        );
        assert_eq!(policy_placement_index(Some(&Override::Inherit)), None);
        assert_eq!(
            policy_placement_index(Some(&Override::Use("unknown".into()))),
            None
        );
        assert_eq!(policy_placement_index(None), None);
    }
}
