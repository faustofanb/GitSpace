//! 应用与工作区设置中心。采用原生三栏布局（分类导航 + 分组卡片表单 + 实时生效预览与来源追溯），
//! 支持偏好设置即时持久化、四级自动配置差量覆盖、JSON 原文双向同步与模板路径实时试算。

use super::*;
use crate::preview::git::DEFAULT_REF_GROUPS;
use gitspace_application::{documents::DocumentStore, policy::preview_policy};
use gitspace_domain::{
    discovery::{DiscoveryConfig, Layer, Override, Provider},
    documents::{DEFAULT_SCRIPT_EXTENSIONS, ExtraDocDir, SessionDocSlot},
    history::GitAction,
    policy::{Operation, Pack, Policy},
};
use gitspace_workspace::DocSettingsDraft;
use gpui_kit::component::{
    checkbox::Checkbox,
    input::{Editor, EditorState, Input, InputState, Textarea, TextareaState},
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
            (Self::Documents, "需求文档与交付", "book-open"),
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
            Self::Documents => "需求文档与交付",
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
            Self::Documents => "文档库位置、需求编号与目录模板、分轨交付规则。",
            Self::Mcp => "MCP 可用工具、会话参数、能力权限上限与单仓 Git 动作白名单。",
            Self::Automation => "构建检查任务、本地服务、终端与 CI/CD 流水线适配器。",
        }
    }

    fn has_raw(self) -> bool {
        matches!(
            self,
            Self::Workspace | Self::Worktrees | Self::Documents | Self::Mcp | Self::Automation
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
                InputState::new(w, cx).placeholder("留空使用默认：sql, sh, py, json, yaml...")
            }),
            auto_id: cx.new(|cx| InputState::new(w, cx).placeholder("标识，如 build 或 ci")),
            auto_args: cx.new(|cx| {
                InputState::new(w, cx).placeholder("参数，空格分隔（如 test cargo test）")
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
    policy: Policy,
    policy_baseline: Option<Policy>,
    docs: DocSettingsDraft,
    external_apps: gitspace_workspace::ExternalAppsConfig,
    ai_agents: gitspace_workspace::AiAgentsConfig,
    appearance: gitspace_workspace::AppearanceConfig,
    installed_fonts: Arc<Vec<String>>,
    ai_api_kind: gitspace_workspace::AiAgentKind,
    ai_testing: bool,
    preview: Option<PolicyPlan>,
    preview_loading: bool,
    discovery_editor: Entity<EditorState>,
    policy_editor: Entity<EditorState>,
    documents_editor: Entity<EditorState>,
    inputs: FormInputs,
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
    ("codegraph", "代码图谱"),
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
        SettingsSection::Documents => layer.map_or(0, |l| {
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

/// macOS / GeeTree 风格白底圆角分组卡片。
fn card(
    title: impl Into<SharedString>,
    desc: Option<&str>,
    action: Option<AnyElement>,
    cx: &App,
) -> Div {
    let mut head = h_flex()
        .px_4()
        .py_2p5()
        .gap_2()
        .items_center()
        .border_b_1()
        .border_color(cx.theme().border.opacity(0.65))
        .child(
            v_flex()
                .flex_1()
                .min_w_0()
                .gap(px(2.))
                .child(
                    div()
                        .text_sm()
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(title.into()),
                )
                .when_some(desc, |v, text| {
                    v.child(
                        div()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child(text.to_owned()),
                    )
                }),
        );
    if let Some(el) = action {
        head = head.child(el);
    }
    v_flex()
        .w_full()
        .flex_shrink_0()
        .overflow_hidden()
        .rounded(px(9.))
        .border_1()
        .border_color(cx.theme().border)
        .bg(shell::elevated_bg(cx))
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

/// 构建居中内容容器（内部使用，返回外层滚动槽和内层容器）。
fn scroll_column(id: &'static str, inner: Vec<AnyElement>, cx: &App) -> Stateful<Div> {
    let mut col = v_flex().w_full().max_w(px(780.)).mx_auto().p_5().gap_4();
    for el in inner {
        col = col.child(el);
    }
    div()
        .id(id)
        .flex_1()
        .min_h_0()
        .min_w_0()
        .bg(cx.theme().muted.opacity(0.18))
        .overflow_y_scroll()
        .child(col)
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
            let mut installed_fonts = cx.text_system().all_font_names();
            installed_fonts.sort_unstable();
            installed_fonts.dedup();
            self.settings = Some(SettingsPage {
                section,
                panes,
                raw_mode: false,
                show_inspector: true,
                scope_repo: None,
                discovery: DiscoveryConfig::default(),
                policy: Policy::default(),
                policy_baseline: None,
                docs: DocSettingsDraft::default(),
                external_apps: self
                    .workspace_db()
                    .ok()
                    .and_then(|db| db.load_external_apps().ok())
                    .unwrap_or_default(),
                ai_agents: self
                    .workspace_db()
                    .ok()
                    .and_then(|db| db.load_ai_agents().ok())
                    .unwrap_or_default(),
                appearance,
                installed_fonts: Arc::new(installed_fonts),
                ai_api_kind: gitspace_workspace::AiAgentKind::OpenAiCompat,
                ai_testing: false,
                preview: None,
                preview_loading: false,
                discovery_editor,
                policy_editor,
                documents_editor,
                inputs,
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
        self.load_settings_files(w, cx);
        self.refresh_settings_preview(w, cx);
        self.focus_if_active(w, cx);
        cx.notify();
    }

    /// 静默在后台计算当前工作区生效策略快照，仅刷新设置页右侧「生效预览」面板，不跳离设置页。
    fn refresh_settings_preview(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let Ok(db) = self.workspace_db() else { return };
        let catalog = self.session.catalog.clone();
        if let Some(s) = &mut self.settings {
            s.preview_loading = true;
        }
        let task = cx.background_spawn(async move {
            let reader = LocalWorkspace::new(db.clone(), catalog.clone());
            preview_policy(&db, &reader, &catalog, Source::Active)
        });
        cx.spawn_in(w, async move |owner, cx| {
            let res = task.await;
            let _ = cx.update(|_, cx| {
                let _ = owner.update(cx, |v, cx| {
                    if let Some(s) = &mut v.settings {
                        s.preview_loading = false;
                        if let Ok(plan) = res {
                            s.preview = Some(plan);
                        }
                        cx.notify();
                    }
                });
            });
        })
        .detach();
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

    /// 异步读取本区 `discovery.json`、`policy.json`、`documents.json` 并解析为表单对象。
    fn load_settings_files(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let Some(key) = self.workspace_key() else {
            return;
        };
        let Ok(db) = self.workspace_db() else { return };
        let task = cx.background_spawn(async move {
            let discovery = db.read_discovery_text(key)?;
            let policy = db.read_policy_draft_text(key)?;
            let documents = db.read_documents_settings_text(key)?;
            Ok::<_, io::Error>((discovery, policy, documents))
        });
        cx.spawn_in(w, async move |owner, cx| {
            let result = task.await;
            let _ = cx.update(|w, cx| {
                let _ = owner.update(cx, |v, cx| {
                    if let Some(page) = &mut v.settings {
                        match result {
                            Ok((d, p, doc)) => {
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
        if let Some(page) = &mut self.settings
            && !page.raw_mode
        {
            if target == "documents" {
                let root = page.inputs.doc_root.read(cx).value().trim().to_owned();
                page.docs.root = (!root.is_empty()).then_some(root);
                page.docs.layout.requirements =
                    page.inputs.doc_req.read(cx).value().trim().to_owned();
                page.docs.layout.knowledge =
                    page.inputs.doc_know.read(cx).value().trim().to_owned();
                page.docs.layout.primary =
                    page.inputs.doc_primary.read(cx).value().trim().to_owned();
                page.docs.layout.review = page.inputs.doc_review.read(cx).value().trim().to_owned();
                page.docs.layout.id_prefix =
                    page.inputs.doc_prefix.read(cx).value().trim().to_owned();
                page.docs.layout.folder_pattern =
                    page.inputs.doc_folder.read(cx).value().trim().to_owned();
                page.docs.layout.archive_dir =
                    page.inputs.doc_archive.read(cx).value().trim().to_owned();
                let split_csv = |s: &str| -> Vec<String> {
                    s.split([',', '，'])
                        .map(str::trim)
                        .filter(|v| !v.is_empty())
                        .map(str::to_owned)
                        .collect()
                };
                if let Ok(width) = page
                    .inputs
                    .doc_session_width
                    .read(cx)
                    .value()
                    .trim()
                    .parse::<u8>()
                {
                    page.docs.layout.session_docs.number_width = width;
                }
                if let Ok(start) = page
                    .inputs
                    .doc_session_start
                    .read(cx)
                    .value()
                    .trim()
                    .parse::<u16>()
                {
                    page.docs.layout.session_docs.start_index = start;
                }
                page.docs.layout.session_docs.separator =
                    page.inputs.doc_session_sep.read(cx).value().to_string();
                page.docs.layout.project_dirs =
                    split_csv(&page.inputs.doc_project_dirs.read(cx).value());
                page.docs.layout.exclude_dirs =
                    split_csv(&page.inputs.doc_exclude_dirs.read(cx).value());
                page.docs.layout.hidden_dirs =
                    split_csv(&page.inputs.doc_hidden_dirs.read(cx).value());
                page.docs.layout.script_extensions =
                    split_csv(&page.inputs.doc_script_exts.read(cx).value())
                        .into_iter()
                        .map(|e| e.trim_start_matches('.').to_ascii_lowercase())
                        .filter(|e| !e.is_empty())
                        .collect();
                if let Err(e) = page.docs.layout.validate() {
                    page.notice = Some((format!("文档布局校验失败 · {e}"), true));
                    cx.notify();
                    return;
                }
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
        let task = cx.background_spawn(async move {
            match target {
                "discovery" => {
                    db.save_discovery_text(key, &raw)?;
                    Ok::<_, io::Error>("发现配置已保存，重新扫描仓库后生效。")
                }
                "policy" => {
                    db.save_policy_draft_text(key, &raw)?;
                    Ok("策略草稿已保存，请核对生效来源后确认启用。")
                }
                "documents" => {
                    db.save_documents_settings_text(key, &raw)?;
                    Ok("文档库设置已保存。")
                }
                _ => Ok(""),
            }
        });
        cx.spawn_in(w, async move |owner, cx| {
            let result = task.await;
            let _ = cx.update(|w, cx| {
                let _ = owner.update(cx, |v, cx| {
                    match result {
                        Ok(msg) => {
                            if target == "documents" {
                                v.desk = None;
                                v.board = None;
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
        let mut wrap = shell::segmented_wrap(cx).flex_wrap();
        wrap = wrap.child(
            shell::segmented_item("scope-ws", page.scope_repo.is_none(), cx)
                .child("工作区默认")
                .when(ws_count > 0, |e| {
                    e.child(
                        div()
                            .text_size(px(10.))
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
                                .text_size(px(10.))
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
        h_flex()
            .w_full()
            .flex_shrink_0()
            .items_center()
            .gap_2()
            .flex_wrap()
            .child(
                div()
                    .text_xs()
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(cx.theme().muted_foreground)
                    .child("编辑层级"),
            )
            .child(wrap)
            .child(div().flex_1())
            .child(
                div()
                    .text_size(px(11.))
                    .text_color(cx.theme().muted_foreground)
                    .child(if page.scope_repo.is_some() {
                        "单仓差量覆写 · 权限只能收窄"
                    } else {
                        "作用于本区全部未单独覆写的仓"
                    }),
            )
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
                    .text_size(px(10.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(cx.theme().muted_foreground)
                    .child(group_title),
            );
            for &(section, label, glyph) in items {
                let active = page.section == section;
                let ov_count = section_override_count(page, section);
                nav_list = nav_list.child(
                    shell::row(("set-nav", section as usize), active, false, cx)
                        .h(px(32.))
                        .child(shell::icon(glyph).size(px(14.)).text_color(if active {
                            cx.theme().foreground
                        } else {
                            cx.theme().muted_foreground
                        }))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_size(px(12.))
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
        if task_path_tpl.starts_with('/') || task_path_tpl.contains("..") {
            warnings.push("任务工作树路径含绝对路径或 `..`，保存时将被拒绝。");
        }
        if !doc_folder.contains("{id}") {
            warnings.push("文档目录模板缺少 `{id}` 占位符，无法唯一定位需求。");
        }
        if !doc_primary.ends_with(".md") {
            warnings.push("需求主文件名必须以 `.md` 结尾。");
        }

        let kv_item = |label: &'static str, val: String, mono: bool| {
            v_flex()
                .px_3()
                .py_1p5()
                .gap(px(2.))
                .child(
                    div()
                        .text_size(px(10.))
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
                        .text_size(px(11.))
                        .when(mono, |d| d.font_family(cx.theme().mono_font_family.clone()))
                        .whitespace_normal()
                        .child(val),
                )
        };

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
            "路径与命名实时试算",
            Some("基于示例 REQ-001 · 第 1 轮"),
            None,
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
                                        .text_size(px(10.))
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
                    .child(div().flex_1().whitespace_normal().child(w)),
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
    fn save_and_apply_appearance(
        &mut self,
        next: gitspace_workspace::AppearanceConfig,
        sync_inputs: bool,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let clean = next.normalized();
        if let Ok(db) = self.workspace_db()
            && let Err(e) = db.save_appearance(&clean)
        {
            self.error = Some(format!("保存字体配置失败 · {e}"));
            cx.notify();
            return;
        }
        let font_changed = self.settings.as_ref().is_none_or(|page| {
            page.appearance.ui_font_family != clean.ui_font_family
                || page.appearance.code_font_family != clean.code_font_family
                || page.appearance.ui_font_size != clean.ui_font_size
                || page.appearance.code_font_size != clean.code_font_size
        });
        if let Some(page) = &mut self.settings {
            page.appearance = clean.clone();
            if sync_inputs {
                let ui = clean.ui_font_family.clone();
                let code = clean.code_font_family.clone();
                let hex = clean.capsule_custom_hex.clone();
                page.inputs
                    .ui_font
                    .update(cx, |s, cx| s.set_value(ui, w, cx));
                page.inputs
                    .code_font
                    .update(cx, |s, cx| s.set_value(code, w, cx));
                page.inputs
                    .capsule_hex
                    .update(cx, |s, cx| s.set_value(hex, w, cx));
            }
        }
        self.error = None;
        self.receipt = Some(if font_changed {
            format!(
                "已更新字体 · 页面 {}px / 代码 {}px",
                clean.ui_font_size, clean.code_font_size
            )
        } else {
            "已更新外观与通知胶囊设置".to_owned()
        });
        Self::apply_appearance(&clean, Some(w), cx);
        cx.notify();
    }

    /// 通用与外观设置（原生 Switch + 分段控件 + 分组白底卡片 + 字体与字号定制）。
    fn settings_appearance(&self, cx: &Context<Self>) -> Stateful<Div> {
        let cur_view = self.ui_state.default_view.clone();
        let cur_mb = self.ui_state.cache_budget_mb;
        let cur_c = self.ui_state.read_concurrency;
        let app_cfg = self
            .settings
            .as_ref()
            .map(|s| s.appearance.clone())
            .unwrap_or_default();
        let installed_fonts = self
            .settings
            .as_ref()
            .map(|s| s.installed_fonts.clone())
            .unwrap_or_default();
        let ui_font_input = self.settings.as_ref().map(|s| s.inputs.ui_font.clone());
        let code_font_input = self.settings.as_ref().map(|s| s.inputs.code_font.clone());
        let capsule_hex_input = self.settings.as_ref().map(|s| s.inputs.capsule_hex.clone());

        let active_preset_id = crate::themes::active_preset_id();
        let build_theme_group = |mode: ThemeMode, title: String, cx: &Context<Self>| -> Div {
            let mut grid = h_flex().w_full().flex_wrap().gap_2();
            for preset in crate::themes::all_presets()
                .iter()
                .filter(|p| p.mode == mode)
            {
                let selected = active_preset_id == preset.id;
                let preset_id = preset.id.to_owned();
                let c_theme = app_cfg.clone();
                let border_c = if selected {
                    cx.theme().list_active_border
                } else {
                    cx.theme().border
                };
                grid = grid.child(
                    v_flex()
                        .id(SharedString::from(format!("theme-preset-{}", preset.id)))
                        .w(px(148.))
                        .p_2()
                        .gap_1p5()
                        .rounded(px(8.))
                        .border_1()
                        .border_color(border_c)
                        .bg(if selected {
                            cx.theme().list_active
                        } else {
                            cx.theme().background
                        })
                        .cursor_pointer()
                        .hover(|s| s.border_color(cx.theme().list_active_border.opacity(0.75)))
                        .on_click(cx.listener(move |v, _, w, cx| {
                            let mut next = c_theme.clone();
                            next.theme_preset = preset_id.clone();
                            v.save_and_apply_appearance(next, false, w, cx);
                        }))
                        .child(
                            h_flex()
                                .w_full()
                                .h(px(28.))
                                .rounded(px(5.))
                                .overflow_hidden()
                                .border_1()
                                .border_color(rgb(preset.border))
                                .child(div().w(px(14.)).h_full().bg(rgb(preset.sidebar)))
                                .child(
                                    h_flex()
                                        .flex_1()
                                        .h_full()
                                        .px_1p5()
                                        .gap_1()
                                        .items_center()
                                        .bg(rgb(preset.bg))
                                        .child(
                                            div()
                                                .flex_1()
                                                .h(px(6.))
                                                .rounded_full()
                                                .bg(rgb(preset.muted)),
                                        )
                                        .child(
                                            div()
                                                .size(px(10.))
                                                .rounded_full()
                                                .bg(rgb(preset.accent)),
                                        ),
                                ),
                        )
                        .child(
                            h_flex()
                                .w_full()
                                .gap_1()
                                .items_center()
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .truncate()
                                        .text_xs()
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(cx.theme().foreground)
                                        .child(preset.name),
                                )
                                .when(selected, |r| {
                                    r.child(
                                        shell::icon("check")
                                            .size(px(12.))
                                            .flex_shrink_0()
                                            .text_color(cx.theme().list_active_border),
                                    )
                                }),
                        )
                        .child(
                            div()
                                .w_full()
                                .truncate()
                                .text_size(px(10.5))
                                .text_color(cx.theme().muted_foreground)
                                .child(preset.subtitle),
                        ),
                );
            }
            v_flex()
                .w_full()
                .gap_1p5()
                .child(
                    div()
                        .text_size(px(11.))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(cx.theme().muted_foreground)
                        .child(title),
                )
                .child(grid)
        };
        let total_themes = crate::themes::all_presets().len();
        let light_themes = crate::themes::all_presets()
            .iter()
            .filter(|p| p.mode == ThemeMode::Light)
            .count();
        let dark_themes = total_themes.saturating_sub(light_themes);
        let theme_card = card(
            "外观与主题",
            Some(&format!(
                "纯实色清晰界面（已移除毛玻璃透明效果），支持 {total_themes} 套常见浅色与深色主题，全部工作区同步生效。"
            )),
            None,
            cx,
        )
        .child(
            v_flex()
                .w_full()
                .px_4()
                .py_3()
                .gap_3()
                .border_b_1()
                .border_color(cx.theme().border.opacity(0.65))
                .child(build_theme_group(
                    ThemeMode::Light,
                    format!("浅色主题 ({light_themes})"),
                    cx,
                ))
                .child(build_theme_group(
                    ThemeMode::Dark,
                    format!("深色主题 ({dark_themes})"),
                    cx,
                )),
        )
        .child(card_row(
            "默认首页",
            "打开或恢复工作区时优先进入的一级视图。",
            {
                let mut seg = shell::segmented_wrap(cx);
                for (k, label) in [
                    ("overview", "总览"),
                    ("work", "需求"),
                    ("git", "Git"),
                    ("ops", "运维"),
                    ("documents", "文档"),
                    ("mcp", "MCP"),
                ] {
                    let key = k.to_owned();
                    seg = seg.child(
                        shell::segmented_item(
                            SharedString::from(format!("dv-{k}")),
                            cur_view == k,
                            cx,
                        )
                        .child(label)
                        .on_click(cx.listener(
                            move |v, _, _, cx| {
                                v.ui_state.default_view = key.clone();
                                v.persist_ui_state(cx);
                                cx.notify();
                            },
                        )),
                    );
                }
                seg
            },
            true,
            cx,
        ));

        let capsule_card = card(
            "通知胶囊与动效",
            Some("全应用所有消息、回执与告警均通过右上角信息胶囊与下拉通知中心呈现，不弹出打断式弹窗。"),
            None,
            cx,
        )
        .child(card_row(
            "胶囊形状",
            "在经典圆润药丸胶囊与利落圆角方形胶囊之间切换。",
            {
                let mut seg = shell::segmented_wrap(cx);
                for (val, lbl) in [("pill", "圆形胶囊"), ("square", "方形胶囊")] {
                    let c = app_cfg.clone();
                    let v_str = val.to_owned();
                    seg = seg.child(
                        shell::segmented_item(
                            SharedString::from(format!("cap-shape-{val}")),
                            app_cfg.capsule_shape == val,
                            cx,
                        )
                        .child(lbl)
                        .on_click(cx.listener(move |v, _, w, cx| {
                            let mut next = c.clone();
                            next.capsule_shape = v_str.clone();
                            v.save_and_apply_appearance(next, false, w, cx);
                        })),
                    );
                }
                seg
            },
            false,
            cx,
        ))
        .child(card_row(
            "表面材质",
            "调整胶囊底色与描边的对比强度。",
            {
                let mut seg = shell::segmented_wrap(cx);
                for (val, lbl) in [
                    ("subtle", "简洁浅底"),
                    ("tinted", "柔和着色"),
                    ("solid", "高对比实色"),
                ] {
                    let c = app_cfg.clone();
                    let v_str = val.to_owned();
                    seg = seg.child(
                        shell::segmented_item(
                            SharedString::from(format!("cap-surface-{val}")),
                            app_cfg.capsule_surface == val,
                            cx,
                        )
                        .child(lbl)
                        .on_click(cx.listener(move |v, _, w, cx| {
                            let mut next = c.clone();
                            next.capsule_surface = v_str.clone();
                            v.save_and_apply_appearance(next, false, w, cx);
                        })),
                    );
                }
                seg
            },
            false,
            cx,
        ))
        .child(card_row(
            "胶囊主题色",
            "选择预设配色或填写自定义 #RRGGBB 十六进制色值。",
            {
                let mut row = h_flex().gap_1p5().flex_wrap().items_center();
                for (key, lbl, swatch_rgb) in [
                    ("auto", "自动", None),
                    ("obsidian", "曜石", Some(0x18181b)),
                    ("ocean", "海洋", Some(0x0284c7)),
                    ("violet", "紫罗兰", Some(0x7c3aed)),
                    ("emerald", "翠绿", Some(0x059669)),
                    ("amber", "琥珀", Some(0xd97706)),
                    ("rose", "玫瑰", Some(0xe11d48)),
                ] {
                    let active = app_cfg.capsule_color == key;
                    let c = app_cfg.clone();
                    let k_str = key.to_owned();
                    row = row.child(
                        h_flex()
                            .id(SharedString::from(format!("cap-color-{key}")))
                            .h(px(24.))
                            .px_2()
                            .gap_1()
                            .items_center()
                            .rounded_full()
                            .border_1()
                            .border_color(if active {
                                cx.theme().primary
                            } else {
                                cx.theme().border.opacity(0.8)
                            })
                            .bg(if active {
                                cx.theme().primary.opacity(0.12)
                            } else {
                                shell::elevated_bg(cx)
                            })
                            .text_xs()
                            .cursor_pointer()
                            .when_some(swatch_rgb, |el, hex| {
                                el.child(div().size(px(10.)).rounded_full().bg(rgb(hex)))
                            })
                            .child(lbl)
                            .on_click(cx.listener(move |v, _, w, cx| {
                                let mut next = c.clone();
                                next.capsule_color = k_str.clone();
                                v.save_and_apply_appearance(next, false, w, cx);
                            })),
                    );
                }
                if let Some(hex_in) = &capsule_hex_input {
                    let c_hex = app_cfg.clone();
                    let hi = hex_in.clone();
                    row = row
                        .child(div().w(px(92.)).child(Input::new(hex_in).xsmall()))
                        .child(
                            Button::new("cap-color-apply-hex")
                                .xsmall()
                                .outline()
                                .label("应用")
                                .on_click(cx.listener(move |v, _, w, cx| {
                                    let val = hi.read(cx).value().trim().to_owned();
                                    let mut next = c_hex.clone();
                                    if shell::parse_hex_rgb(&val).is_some() {
                                        next.capsule_color = "custom".into();
                                        next.capsule_custom_hex = if val.starts_with('#') {
                                            val
                                        } else {
                                            format!("#{val}")
                                        };
                                        v.save_and_apply_appearance(next, true, w, cx);
                                    } else {
                                        cx.emit(WorkspaceEvent::Notify {
                                            level: spatial::NotifyLevel::Warning,
                                            title: "色值格式无效".into(),
                                            message: "请输入 6 位十六进制颜色，例如 #6366f1。"
                                                .into(),
                                            action: spatial::NotifyAction::None,
                                        });
                                    }
                                })),
                        );
                }
                row
            },
            false,
            cx,
        ))
        .child(card_row(
            "默认宽度",
            "调节顶栏右上角胶囊空闲态宽度，播报消息时自动弹簧展宽。",
            {
                let mut seg = shell::segmented_wrap(cx);
                for (val, lbl) in [
                    ("compact", "紧凑"),
                    ("standard", "标准"),
                    ("wide", "宽幅"),
                ] {
                    let c = app_cfg.clone();
                    let v_str = val.to_owned();
                    seg = seg.child(
                        shell::segmented_item(
                            SharedString::from(format!("island-w-{val}")),
                            app_cfg.island_width == val,
                            cx,
                        )
                        .child(lbl)
                        .on_click(cx.listener(move |v, _, w, cx| {
                            let mut next = c.clone();
                            next.island_width = v_str.clone();
                            v.save_and_apply_appearance(next, false, w, cx);
                        })),
                    );
                }
                seg
            },
            false,
            cx,
        ))
        .child(card_row(
            "播报自动收起时长",
            "高亮提示在胶囊内停留的秒数，设为「常驻」需手动展开或关闭。",
            {
                let mut seg = shell::segmented_wrap(cx);
                for (secs, lbl) in [(3u8, "3 秒"), (5, "5 秒"), (8, "8 秒"), (0, "常驻")] {
                    let c = app_cfg.clone();
                    seg = seg.child(
                        shell::segmented_item(
                            SharedString::from(format!("cap-dur-{secs}")),
                            app_cfg.capsule_duration_secs == secs,
                            cx,
                        )
                        .child(lbl)
                        .on_click(cx.listener(move |v, _, w, cx| {
                            let mut next = c.clone();
                            next.capsule_duration_secs = secs;
                            v.save_and_apply_appearance(next, false, w, cx);
                        })),
                    );
                }
                seg
            },
            false,
            cx,
        ))
        .child(card_row(
            "动效预览",
            "立即在右上角信息胶囊触发不同语义级别的播报动画。",
            h_flex()
                .gap_1p5()
                .items_center()
                .child(
                    Button::new("cap-test-ok")
                        .xsmall()
                        .outline()
                        .label("测试成功")
                        .on_click(cx.listener(|_, _, _, cx| {
                            cx.emit(WorkspaceEvent::Notify {
                                level: spatial::NotifyLevel::Success,
                                title: "测试成功".into(),
                                message: "右上角信息胶囊已切换为当前配置的外观与弹簧动画。".into(),
                                action: spatial::NotifyAction::None,
                            });
                        })),
                )
                .child(
                    Button::new("cap-test-warn")
                        .xsmall()
                        .outline()
                        .label("测试警告")
                        .on_click(cx.listener(|_, _, _, cx| {
                            cx.emit(WorkspaceEvent::Notify {
                                level: spatial::NotifyLevel::Warning,
                                title: "测试警告".into(),
                                message: "点击胶囊可展开完整详情、复制全文或查看实时活动。".into(),
                                action: spatial::NotifyAction::None,
                            });
                        })),
                )
                .child(
                    Button::new("cap-test-err")
                        .xsmall()
                        .outline()
                        .label("测试错误")
                        .on_click(cx.listener(|_, _, _, cx| {
                            cx.emit(WorkspaceEvent::Notify {
                                level: spatial::NotifyLevel::Error,
                                title: "测试错误".into(),
                                message: "示例异常消息：非阻塞提示不会再弹出打断操作的消息窗口。"
                                    .into(),
                                action: spatial::NotifyAction::OpenCicd,
                            });
                        })),
                ),
            true,
            cx,
        ));

        let perf_card = card(
            "本机性能预算",
            Some("适配当前机器内存与磁盘 I/O，立即生效。"),
            None,
            cx,
        )
        .child(card_row(
            "补丁缓存上限",
            "单个工作区只读差异内存缓存额度，超出自动 LRU 淘汰。",
            {
                let mut seg = shell::segmented_wrap(cx);
                for mb in [8usize, 12, 24, 48] {
                    seg = seg.child(
                        shell::segmented_item(
                            SharedString::from(format!("cb-{mb}")),
                            cur_mb == mb,
                            cx,
                        )
                        .child(format!("{mb} MB"))
                        .on_click(cx.listener(move |v, _, _, cx| {
                            v.ui_state.cache_budget_mb = mb;
                            v.persist_ui_state(cx);
                            cx.notify();
                        })),
                    );
                }
                seg
            },
            false,
            cx,
        ))
        .child(card_row(
            "后台读取并发",
            "限制同时执行的只读 Git 与文件读取任务槽位。",
            {
                let mut seg = shell::segmented_wrap(cx);
                for c in [2usize, 3, 4] {
                    seg = seg.child(
                        shell::segmented_item(
                            SharedString::from(format!("cc-{c}")),
                            cur_c == c,
                            cx,
                        )
                        .child(format!("{c} 路"))
                        .on_click(cx.listener(move |v, _, _, cx| {
                            v.ui_state.read_concurrency = c;
                            v.persist_ui_state(cx);
                            cx.notify();
                        })),
                    );
                }
                seg
            },
            true,
            cx,
        ));

        let ui_default_label = if cfg!(target_os = "macos") {
            "系统默认 (PingFang SC)"
        } else {
            "系统默认"
        };
        let ui_font_cur = if app_cfg.ui_font_family.is_empty() {
            ui_default_label.to_owned()
        } else {
            app_cfg.ui_font_family.clone()
        };
        let code_font_cur = if app_cfg.code_font_family.is_empty() {
            "Menlo（默认）".to_owned()
        } else {
            app_cfg.code_font_family.clone()
        };
        let ui_presets: Vec<&'static str> = [
            "PingFang SC",
            "Hiragino Sans GB",
            "SF Pro",
            "Helvetica Neue",
            "Noto Sans SC",
        ]
        .into_iter()
        .filter(|name| installed_fonts.iter().any(|f| f.eq_ignore_ascii_case(name)))
        .collect();
        let code_presets: Vec<&'static str> = [
            "JetBrains Mono",
            "Fira Code",
            "Cascadia Code",
            "SF Mono",
            "Menlo",
            "Monaco",
            "Hack",
            "Source Code Pro",
            "Maple Mono",
            "Sarasa Mono SC",
            "MesloLGS NF",
        ]
        .into_iter()
        .filter(|name| installed_fonts.iter().any(|f| f.eq_ignore_ascii_case(name)))
        .collect();
        let best_mono = ["JetBrains Mono", "SF Mono", "Fira Code", "Menlo"]
            .into_iter()
            .find(|name| installed_fonts.iter().any(|f| f.eq_ignore_ascii_case(name)))
            .unwrap_or("Menlo")
            .to_owned();
        let best_ui = if cfg!(target_os = "macos") {
            "PingFang SC"
        } else {
            ""
        };
        let display_presets: Vec<(&str, &str, u16, u16, &str, &str)> = vec![
            (
                "clarity-balanced",
                "清晰平衡（推荐）",
                14,
                13,
                "crisp",
                "normal",
            ),
            ("clarity-external", "外接屏抗发虚", 14, 13, "high", "medium"),
            ("clarity-compact", "紧凑高密度", 13, 12, "crisp", "normal"),
            ("clarity-large", "大字护眼", 15, 14, "high", "normal"),
        ];
        let owner_font = cx.weak_entity();
        let cfg_ui_menu = app_cfg.clone();
        let cfg_code_menu = app_cfg.clone();
        let fonts_ui = installed_fonts.clone();
        let fonts_code = installed_fonts;
        let cfg_ui_apply = app_cfg.clone();
        let cfg_code_apply = app_cfg.clone();
        let ui_in_apply = ui_font_input.clone();
        let code_in_apply = code_font_input.clone();
        let ui_sz = app_cfg.ui_font_size;
        let code_sz = app_cfg.code_font_size;
        let cur_clarity = app_cfg.text_clarity.clone();
        let cur_weight = app_cfg.ui_font_weight.clone();
        let cur_theme_preset = app_cfg.theme_preset.clone();
        let cur_island_width = app_cfg.island_width.clone();
        let cur_cap_shape = app_cfg.capsule_shape.clone();
        let cur_cap_color = app_cfg.capsule_color.clone();
        let cur_cap_hex = app_cfg.capsule_custom_hex.clone();
        let cur_cap_surface = app_cfg.capsule_surface.clone();
        let cur_cap_dur = app_cfg.capsule_duration_secs;
        let cfg_ui_dec = app_cfg.clone();
        let cfg_ui_inc = app_cfg.clone();
        let cfg_code_dec = app_cfg.clone();
        let cfg_code_inc = app_cfg.clone();

        let font_card = card(
            "字体与字号",
            Some("全局应用于全部工作区：支持清晰显示预设、对比度与字重增强，代码字体同步作用于差异、预览、文档与终端。"),
            Some(
                Button::new("font-reset-default")
                    .xsmall()
                    .ghost()
                    .icon(shell::icon("rotate-ccw").size(px(12.)))
                    .label("恢复默认")
                    .on_click(cx.listener(|v, _, w, cx| {
                        v.save_and_apply_appearance(
                            gitspace_workspace::AppearanceConfig::default(),
                            true,
                            w,
                            cx,
                        );
                    }))
                    .into_any_element(),
            ),
            cx,
        )
        .child(card_row(
            "清晰显示预设",
            "一键切换字号、字体、文字对比度与字重组合（外接 1080P/2K 屏推荐「外接屏抗发虚」）。",
            {
                let mut row = h_flex().gap_1p5().flex_wrap().items_center();
                for (pid, label, u_sz, c_sz, clarity, weight) in display_presets {
                    let is_active = app_cfg.ui_font_size == u_sz
                        && app_cfg.code_font_size == c_sz
                        && app_cfg.text_clarity == clarity
                        && app_cfg.ui_font_weight == weight;
                    let ui_fam = best_ui.to_owned();
                    let code_fam = best_mono.clone();
                    let cl = clarity.to_owned();
                    let wt = weight.to_owned();
                    let tp = cur_theme_preset.clone();
                    let iw = cur_island_width.clone();
                    let cs = cur_cap_shape.clone();
                    let cc = cur_cap_color.clone();
                    let ch = cur_cap_hex.clone();
                    let csf = cur_cap_surface.clone();
                    row = row.child(
                        Button::new(pid)
                            .xsmall()
                            .when(is_active, |b| b.primary())
                            .when(!is_active, |b| b.outline())
                            .label(label)
                            .on_click(cx.listener(move |v, _, w, cx| {
                                let next = gitspace_workspace::AppearanceConfig {
                                    schema_version: 1,
                                    ui_font_family: ui_fam.clone(),
                                    ui_font_size: u_sz,
                                    code_font_family: code_fam.clone(),
                                    code_font_size: c_sz,
                                    text_clarity: cl.clone(),
                                    ui_font_weight: wt.clone(),
                                    theme_preset: tp.clone(),
                                    island_width: iw.clone(),
                                    capsule_shape: cs.clone(),
                                    capsule_color: cc.clone(),
                                    capsule_custom_hex: ch.clone(),
                                    capsule_surface: csf.clone(),
                                    capsule_duration_secs: cur_cap_dur,
                                };
                                v.save_and_apply_appearance(next, true, w, cx);
                            })),
                    );
                }
                row
            },
            false,
            cx,
        ))
        .child(card_row(
            "文字清晰度",
            "加深正文、次要说明与分割线对比度，改善浅灰字发虚或看不清的问题。",
            {
                let mut seg = shell::segmented_wrap(cx);
                for (val, lbl) in [
                    ("standard", "标准"),
                    ("crisp", "清晰锐利"),
                    ("high", "高对比"),
                ] {
                    let c = app_cfg.clone();
                    let v_str = val.to_owned();
                    seg = seg.child(
                        shell::segmented_item(
                            SharedString::from(format!("clarity-{val}")),
                            cur_clarity == val,
                            cx,
                        )
                        .child(lbl)
                        .on_click(cx.listener(move |v, _, w, cx| {
                            let mut next = c.clone();
                            next.text_clarity = v_str.clone();
                            v.save_and_apply_appearance(next, false, w, cx);
                        })),
                    );
                }
                seg
            },
            false,
            cx,
        ))
        .child(card_row(
            "页面字重",
            "中等加粗可提升 1080P/2K 非视网膜外接显示器上的笔画锐利度。",
            {
                let mut seg = shell::segmented_wrap(cx);
                for (val, lbl) in [("normal", "标准"), ("medium", "中等加粗")] {
                    let c = app_cfg.clone();
                    let v_str = val.to_owned();
                    seg = seg.child(
                        shell::segmented_item(
                            SharedString::from(format!("ui-wt-{val}")),
                            cur_weight == val,
                            cx,
                        )
                        .child(lbl)
                        .on_click(cx.listener(move |v, _, w, cx| {
                            let mut next = c.clone();
                            next.ui_font_weight = v_str.clone();
                            v.save_and_apply_appearance(next, false, w, cx);
                        })),
                    );
                }
                seg
            },
            false,
            cx,
        ))
        .child(card_row(
            "页面字体",
            "支持下拉选择本机已安装字体，或在右侧输入自定义字体族名后点击应用。",
            h_flex()
                .gap_1p5()
                .items_center()
                .when_some(ui_font_input.clone(), |row, input| {
                    row.child(div().w(px(180.)).child(Input::new(&input).xsmall()))
                })
                .child(
                    Button::new("ui-font-apply")
                        .xsmall()
                        .outline()
                        .label("应用")
                        .on_click(cx.listener(move |v, _, w, cx| {
                            if let Some(inp) = &ui_in_apply {
                                let mut next = cfg_ui_apply.clone();
                                next.ui_font_family = inp.read(cx).value().trim().to_owned();
                                v.save_and_apply_appearance(next, true, w, cx);
                            }
                        })),
                )
                .child(
                    Button::new("ui-font-pick")
                        .xsmall()
                        .outline()
                        .label(ui_font_cur)
                        .child(shell::icon("chevron-down").size(px(12.)))
                        .dropdown_menu(move |mut menu, _, _| {
                            let o_def = owner_font.clone();
                            let c_def = cfg_ui_menu.clone();
                            menu = menu.item(
                                PopupMenuItem::new(ui_default_label)
                                    .checked(c_def.ui_font_family.is_empty())
                                    .on_click(move |_, w, cx| {
                                        let mut next = c_def.clone();
                                        next.ui_font_family.clear();
                                        let _ = o_def.update(cx, |v, cx| {
                                            v.save_and_apply_appearance(next, true, w, cx);
                                        });
                                    }),
                            );
                            if !ui_presets.is_empty() {
                                menu = menu.separator();
                                for name in &ui_presets {
                                    let o = owner_font.clone();
                                    let c = cfg_ui_menu.clone();
                                    let nm = (*name).to_owned();
                                    let is_cur = c.ui_font_family.eq_ignore_ascii_case(&nm);
                                    menu = menu.item(
                                        PopupMenuItem::new(nm.clone())
                                            .checked(is_cur)
                                            .on_click(move |_, w, cx| {
                                                let mut next = c.clone();
                                                next.ui_font_family = nm.clone();
                                                let _ = o.update(cx, |v, cx| {
                                                    v.save_and_apply_appearance(next, true, w, cx);
                                                });
                                            }),
                                    );
                                }
                            }
                            if !fonts_ui.is_empty() {
                                menu = menu.separator();
                                for name in fonts_ui.iter() {
                                    let o = owner_font.clone();
                                    let c = cfg_ui_menu.clone();
                                    let nm = name.clone();
                                    let is_cur = c.ui_font_family.eq_ignore_ascii_case(&nm);
                                    menu = menu.item(
                                        PopupMenuItem::new(nm.clone())
                                            .checked(is_cur)
                                            .on_click(move |_, w, cx| {
                                                let mut next = c.clone();
                                                next.ui_font_family = nm.clone();
                                                let _ = o.update(cx, |v, cx| {
                                                    v.save_and_apply_appearance(next, true, w, cx);
                                                });
                                            }),
                                    );
                                }
                            }
                            menu.scrollable(true).max_h(px(340.))
                        }),
                ),
            false,
            cx,
        ))
        .child(card_row(
            "页面字号",
            "范围 11–18 px，调整后实时同步窗口文字与根 rem 比例。",
            h_flex()
                .gap_2()
                .items_center()
                .child(
                    h_flex()
                        .gap_1()
                        .items_center()
                        .child(
                            Button::new("ui-size-dec")
                                .xsmall()
                                .outline()
                                .icon(shell::icon("minus").size(px(12.)))
                                .disabled(ui_sz <= 11)
                                .on_click(cx.listener(move |v, _, w, cx| {
                                    let mut next = cfg_ui_dec.clone();
                                    next.ui_font_size = next.ui_font_size.saturating_sub(1).clamp(11, 18);
                                    v.save_and_apply_appearance(next, false, w, cx);
                                })),
                        )
                        .child(
                            div()
                                .min_w(px(46.))
                                .text_center()
                                .font_family(cx.theme().mono_font_family.clone())
                                .text_xs()
                                .child(format!("{ui_sz} px")),
                        )
                        .child(
                            Button::new("ui-size-inc")
                                .xsmall()
                                .outline()
                                .icon(shell::icon("plus").size(px(12.)))
                                .disabled(ui_sz >= 18)
                                .on_click(cx.listener(move |v, _, w, cx| {
                                    let mut next = cfg_ui_inc.clone();
                                    next.ui_font_size = next.ui_font_size.saturating_add(1).clamp(11, 18);
                                    v.save_and_apply_appearance(next, false, w, cx);
                                })),
                        ),
                )
                .child({
                    let mut seg = shell::segmented_wrap(cx);
                    for sz in [12u16, 13, 14, 15, 16] {
                        let c = app_cfg.clone();
                        seg = seg.child(
                            shell::segmented_item(
                                SharedString::from(format!("ui-sz-{sz}")),
                                ui_sz == sz,
                                cx,
                            )
                            .child(format!("{sz}"))
                            .on_click(cx.listener(move |v, _, w, cx| {
                                let mut next = c.clone();
                                next.ui_font_size = sz;
                                v.save_and_apply_appearance(next, false, w, cx);
                            })),
                        );
                    }
                    seg
                }),
            false,
            cx,
        ))
        .child(card_row(
            "代码字体",
            "推荐编程等宽字体（如 JetBrains Mono、Fira Code、Menlo、SF Mono）。",
            {
                let owner_cf = cx.weak_entity();
                h_flex()
                    .gap_1p5()
                    .items_center()
                    .when_some(code_font_input.clone(), |row, input| {
                        row.child(div().w(px(180.)).child(Input::new(&input).xsmall()))
                    })
                    .child(
                        Button::new("code-font-apply")
                            .xsmall()
                            .outline()
                            .label("应用")
                            .on_click(cx.listener(move |v, _, w, cx| {
                                if let Some(inp) = &code_in_apply {
                                    let mut next = cfg_code_apply.clone();
                                    next.code_font_family = inp.read(cx).value().trim().to_owned();
                                    v.save_and_apply_appearance(next, true, w, cx);
                                }
                            })),
                    )
                    .child(
                        Button::new("code-font-pick")
                            .xsmall()
                            .outline()
                            .label(code_font_cur)
                            .child(shell::icon("chevron-down").size(px(12.)))
                            .dropdown_menu(move |mut menu, _, _| {
                                let o_def = owner_cf.clone();
                                let c_def = cfg_code_menu.clone();
                                menu = menu.item(
                                    PopupMenuItem::new("系统默认 (Menlo)")
                                        .checked(c_def.code_font_family.is_empty())
                                        .on_click(move |_, w, cx| {
                                            let mut next = c_def.clone();
                                            next.code_font_family.clear();
                                            let _ = o_def.update(cx, |v, cx| {
                                                v.save_and_apply_appearance(next, true, w, cx);
                                            });
                                        }),
                                );
                                if !code_presets.is_empty() {
                                    menu = menu.separator();
                                    for name in &code_presets {
                                        let o = owner_cf.clone();
                                        let c = cfg_code_menu.clone();
                                        let nm = (*name).to_owned();
                                        let is_cur = c.code_font_family.eq_ignore_ascii_case(&nm);
                                        menu = menu.item(
                                            PopupMenuItem::new(nm.clone())
                                                .checked(is_cur)
                                                .on_click(move |_, w, cx| {
                                                    let mut next = c.clone();
                                                    next.code_font_family = nm.clone();
                                                    let _ = o.update(cx, |v, cx| {
                                                        v.save_and_apply_appearance(
                                                            next, true, w, cx,
                                                        );
                                                    });
                                                }),
                                        );
                                    }
                                }
                                if !fonts_code.is_empty() {
                                    menu = menu.separator();
                                    for name in fonts_code.iter() {
                                        let o = owner_cf.clone();
                                        let c = cfg_code_menu.clone();
                                        let nm = name.clone();
                                        let is_cur = c.code_font_family.eq_ignore_ascii_case(&nm);
                                        menu = menu.item(
                                            PopupMenuItem::new(nm.clone())
                                                .checked(is_cur)
                                                .on_click(move |_, w, cx| {
                                                    let mut next = c.clone();
                                                    next.code_font_family = nm.clone();
                                                    let _ = o.update(cx, |v, cx| {
                                                        v.save_and_apply_appearance(
                                                            next, true, w, cx,
                                                        );
                                                    });
                                                }),
                                        );
                                    }
                                }
                                menu.scrollable(true).max_h(px(340.))
                            }),
                    )
            },
            false,
            cx,
        ))
        .child(card_row(
            "代码字号",
            "范围 10–20 px，实时作用于差异视图、文件预览、文档代码与内置终端。",
            h_flex()
                .gap_2()
                .items_center()
                .child(
                    h_flex()
                        .gap_1()
                        .items_center()
                        .child(
                            Button::new("code-size-dec")
                                .xsmall()
                                .outline()
                                .icon(shell::icon("minus").size(px(12.)))
                                .disabled(code_sz <= 10)
                                .on_click(cx.listener(move |v, _, w, cx| {
                                    let mut next = cfg_code_dec.clone();
                                    next.code_font_size = next.code_font_size.saturating_sub(1).clamp(10, 20);
                                    v.save_and_apply_appearance(next, false, w, cx);
                                })),
                        )
                        .child(
                            div()
                                .min_w(px(46.))
                                .text_center()
                                .font_family(cx.theme().mono_font_family.clone())
                                .text_xs()
                                .child(format!("{code_sz} px")),
                        )
                        .child(
                            Button::new("code-size-inc")
                                .xsmall()
                                .outline()
                                .icon(shell::icon("plus").size(px(12.)))
                                .disabled(code_sz >= 20)
                                .on_click(cx.listener(move |v, _, w, cx| {
                                    let mut next = cfg_code_inc.clone();
                                    next.code_font_size = next.code_font_size.saturating_add(1).clamp(10, 20);
                                    v.save_and_apply_appearance(next, false, w, cx);
                                })),
                        ),
                )
                .child({
                    let mut seg = shell::segmented_wrap(cx);
                    for sz in [11u16, 12, 13, 14, 15, 16] {
                        let c = app_cfg.clone();
                        seg = seg.child(
                            shell::segmented_item(
                                SharedString::from(format!("code-sz-{sz}")),
                                code_sz == sz,
                                cx,
                            )
                            .child(format!("{sz}"))
                            .on_click(cx.listener(move |v, _, w, cx| {
                                let mut next = c.clone();
                                next.code_font_size = sz;
                                v.save_and_apply_appearance(next, false, w, cx);
                            })),
                        );
                    }
                    seg
                }),
            false,
            cx,
        ))
        .child(
            v_flex()
                .px_4()
                .py_3()
                .gap_2()
                .bg(cx.theme().muted.opacity(0.32))
                .child(
                    v_flex()
                        .gap_1()
                        .child(
                            div()
                                .font_family(cx.theme().font_family.clone())
                                .text_size(cx.theme().font_size)
                                .font_weight(WorkspacePreview::current_ui_font_weight())
                                .text_color(cx.theme().foreground)
                                .child("界面正文预览：变更文件清晰区分新增与修改，文字边缘锐利易读。"),
                        )
                        .child(
                            div()
                                .font_family(cx.theme().font_family.clone())
                                .text_xs()
                                .font_weight(WorkspacePreview::current_ui_font_weight())
                                .text_color(cx.theme().muted_foreground)
                                .child("次要说明预览：当前文字清晰度与对比度会同步作用于分支名、路径、状态栏与卡片元信息。"),
                        ),
                )
                .child(
                    v_flex()
                        .px_3()
                        .py_2()
                        .gap(px(2.))
                        .rounded(px(6.))
                        .border_1()
                        .border_color(cx.theme().border)
                        .bg(shell::elevated_bg(cx))
                        .font_family(cx.theme().mono_font_family.clone())
                        .text_size(cx.theme().mono_font_size)
                        .child(
                            h_flex()
                                .gap_3()
                                .child(
                                    div()
                                        .w(px(20.))
                                        .text_right()
                                        .text_color(cx.theme().muted_foreground)
                                        .child("1"),
                                )
                                .child("pub fn copy_selection(text: &str) -> usize {"),
                        )
                        .child(
                            h_flex()
                                .gap_3()
                                .bg(cx.theme().success.opacity(0.12))
                                .child(
                                    div()
                                        .w(px(20.))
                                        .text_right()
                                        .text_color(cx.theme().success)
                                        .child("+"),
                                )
                                .child("    let chars = text.chars().count(); // 0123456789 Il1 O0"),
                        )
                        .child(
                            h_flex()
                                .gap_3()
                                .child(
                                    div()
                                        .w(px(20.))
                                        .text_right()
                                        .text_color(cx.theme().muted_foreground)
                                        .child("3"),
                                )
                                .child("    chars"),
                        ),
                ),
        );

        scroll_column(
            "settings-appearance",
            vec![
                theme_card.into_any_element(),
                capsule_card.into_any_element(),
                font_card.into_any_element(),
                perf_card.into_any_element(),
            ],
            cx,
        )
    }

    /// Git 与排版设置（原生 Switch + Checkbox 网格 + 分段控件）。
    fn settings_git_prefs(&self, cx: &Context<Self>) -> Stateful<Div> {
        let bottom = self.ui_state.git_detail_bottom;
        let split = self.ui_state.git_split.unwrap_or(true);
        let wrap = self.ui_state.git_wrap.unwrap_or(true);
        let full = self.ui_state.git_full.unwrap_or(false);
        let tree_mode = self.ui_state.git_file_tree;
        let syntax_on = self.ui_state.git_syntax_highlight;
        let marker =
            super::git::diff::DiffMarkerStyle::from_key(&self.ui_state.git_diff_marker_style);
        let show_author = self.ui_state.git_show_author;
        let show_date = self.ui_state.git_show_date;
        let show_sha = self.ui_state.git_show_sha;
        let refs_visible = self.ui_state.git_refs_visible.unwrap_or(true);
        let wrap_wt = self.ui_state.git_worktree_wrap;
        let rel_time = self.ui_state.git_relative_time;
        let tab_w = self.ui_state.git_tab_width;
        let page_size = self.ui_state.git_page_size;
        let sort = self.ui_state.git_ref_sort.clone();
        let hidden = self.ui_state.git_ref_hidden.clone();

        let diff_card = card("差异与文件展示", None, None, cx)
            .child(card_row(
                "历史详情停靠位置",
                "仅作用于提交历史视图；「工作区变更」始终保持全高双栏。",
                shell::segmented_wrap(cx)
                    .child(
                        shell::segmented_item("set-dock-right", !bottom, cx)
                            .child("右侧")
                            .on_click(cx.listener(|v, _, _, cx| {
                                v.ui_state.git_detail_bottom = false;
                                if let Some(p) = &mut v.git {
                                    p.layout.bottom = false;
                                }
                                v.persist_ui_state(cx);
                                cx.notify();
                            })),
                    )
                    .child(
                        shell::segmented_item("set-dock-bottom", bottom, cx)
                            .child("下方")
                            .on_click(cx.listener(|v, _, _, cx| {
                                v.ui_state.git_detail_bottom = true;
                                if let Some(p) = &mut v.git {
                                    p.layout.bottom = true;
                                }
                                v.persist_ui_state(cx);
                                cx.notify();
                            })),
                    ),
                false,
                cx,
            ))
            .child(card_row(
                "差异比较方式",
                "左右并排对比或单列统一视图。",
                shell::segmented_wrap(cx)
                    .child(
                        shell::segmented_item("set-diff-split", split, cx)
                            .child("左右对比")
                            .on_click(cx.listener(|v, _, _, cx| {
                                v.ui_state.git_split = Some(true);
                                if let Some(p) = &mut v.git {
                                    p.layout.split = Some(true);
                                }
                                v.persist_ui_state(cx);
                                cx.notify();
                            })),
                    )
                    .child(
                        shell::segmented_item("set-diff-unified", !split, cx)
                            .child("统一视图")
                            .on_click(cx.listener(|v, _, _, cx| {
                                v.ui_state.git_split = Some(false);
                                if let Some(p) = &mut v.git {
                                    p.layout.split = Some(false);
                                }
                                v.persist_ui_state(cx);
                                cx.notify();
                            })),
                    ),
                false,
                cx,
            ))
            .child(card_row(
                "修改行标记方式",
                "选择使用行背景色、+- 符号或两者同时标示增删行。",
                {
                    use super::git::diff::DiffMarkerStyle;
                    let mut seg = shell::segmented_wrap(cx);
                    for (id, opt) in [
                        ("set-diff-marker-both", DiffMarkerStyle::Both),
                        ("set-diff-marker-color", DiffMarkerStyle::ColorOnly),
                        ("set-diff-marker-sign", DiffMarkerStyle::SignOnly),
                    ] {
                        seg = seg.child(
                            shell::segmented_item(id, marker == opt, cx)
                                .child(opt.label())
                                .on_click(cx.listener(move |v, _, _, cx| {
                                    v.ui_state.git_diff_marker_style = opt.as_key().into();
                                    v.persist_ui_state(cx);
                                    cx.notify();
                                })),
                        );
                    }
                    seg
                },
                false,
                cx,
            ))
            .child(card_row(
                "文件清单形式",
                "应用于变更文件、提交文件与仓库全部文件。",
                shell::segmented_wrap(cx)
                    .child(
                        shell::segmented_item("set-file-tree", tree_mode, cx)
                            .child("目录树")
                            .on_click(cx.listener(|v, _, _, cx| {
                                v.ui_state.git_file_tree = true;
                                if let Some(p) = &mut v.git {
                                    p.file_tree_mode = true;
                                }
                                v.persist_ui_state(cx);
                                cx.notify();
                            })),
                    )
                    .child(
                        shell::segmented_item("set-file-flat", !tree_mode, cx)
                            .child("平铺列表")
                            .on_click(cx.listener(|v, _, _, cx| {
                                v.ui_state.git_file_tree = false;
                                if let Some(p) = &mut v.git {
                                    p.file_tree_mode = false;
                                }
                                v.persist_ui_state(cx);
                                cx.notify();
                            })),
                    ),
                false,
                cx,
            ))
            .child(card_row(
                "Tab 展开宽度",
                "差异与代码预览中制表符占用的空格数。",
                {
                    let mut seg = shell::segmented_wrap(cx);
                    for n in [2u8, 4, 8] {
                        seg = seg.child(
                            shell::segmented_item(
                                SharedString::from(format!("tabw-{n}")),
                                tab_w == n,
                                cx,
                            )
                            .child(format!("{n} 空格"))
                            .on_click(cx.listener(
                                move |v, _, _, cx| {
                                    v.ui_state.git_tab_width = n;
                                    v.persist_ui_state(cx);
                                    cx.notify();
                                },
                            )),
                        );
                    }
                    seg
                },
                false,
                cx,
            ))
            .child(card_row(
                "代码语法高亮",
                "为差异比较和文件预览启用多语言词法高亮。",
                Switch::new("sw-syntax")
                    .checked(syntax_on)
                    .on_change(cx.listener(|v, on: &bool, _, cx| {
                        v.ui_state.git_syntax_highlight = *on;
                        v.persist_ui_state(cx);
                        cx.notify();
                    })),
                false,
                cx,
            ))
            .child(card_row(
                "差异自动换行",
                "关闭后改为水平滚动保持长代码单行对齐。",
                Switch::new("sw-wrap").checked(wrap).on_change(cx.listener(
                    |v, on: &bool, _, cx| {
                        v.ui_state.git_wrap = Some(*on);
                        if let Some(p) = &mut v.git {
                            p.layout.wrap = *on;
                        }
                        v.persist_ui_state(cx);
                        cx.notify();
                    },
                )),
                false,
                cx,
            ))
            .child(card_row(
                "默认展开全部上下文",
                "关闭时自动折叠未修改行，聚焦实际变更块。",
                Switch::new("sw-full").checked(full).on_change(cx.listener(
                    |v, on: &bool, _, cx| {
                        v.ui_state.git_full = Some(*on);
                        if let Some(p) = &mut v.git {
                            p.layout.full = *on;
                        }
                        v.persist_ui_state(cx);
                        cx.notify();
                    },
                )),
                true,
                cx,
            ));

        let hist_card = card("提交历史列表", None, None, cx)
            .child(card_row(
                "单页增量加载条数",
                "接近列表底部时按此步长自动预取下一页提交。",
                {
                    let mut seg = shell::segmented_wrap(cx);
                    for n in [100usize, 200, 500] {
                        seg = seg.child(
                            shell::segmented_item(
                                SharedString::from(format!("pgsz-{n}")),
                                page_size == n,
                                cx,
                            )
                            .child(format!("{n} 条"))
                            .on_click(cx.listener(
                                move |v, _, _, cx| {
                                    v.ui_state.git_page_size = n;
                                    v.persist_ui_state(cx);
                                    cx.notify();
                                },
                            )),
                        );
                    }
                    seg
                },
                false,
                cx,
            ))
            .child(card_row(
                "相对时间格式",
                "开启后显示「今天 / 3 天前」，关闭显示绝对日期。",
                Switch::new("sw-rel-time")
                    .checked(rel_time)
                    .on_change(cx.listener(|v, on: &bool, _, cx| {
                        v.ui_state.git_relative_time = *on;
                        v.persist_ui_state(cx);
                        cx.notify();
                    })),
                false,
                cx,
            ))
            .child(checkbox_grid(
                vec![
                    Checkbox::new("col-author")
                        .small()
                        .checked(show_author)
                        .label("显示作者列")
                        .on_change(cx.listener(|v, on: &bool, _, cx| {
                            v.ui_state.git_show_author = *on;
                            v.persist_ui_state(cx);
                            cx.notify();
                        }))
                        .into_any_element(),
                    Checkbox::new("col-date")
                        .small()
                        .checked(show_date)
                        .label("显示日期列")
                        .on_change(cx.listener(|v, on: &bool, _, cx| {
                            v.ui_state.git_show_date = *on;
                            v.persist_ui_state(cx);
                            cx.notify();
                        }))
                        .into_any_element(),
                    Checkbox::new("col-sha")
                        .small()
                        .checked(show_sha)
                        .label("显示提交号列")
                        .on_change(cx.listener(|v, on: &bool, _, cx| {
                            v.ui_state.git_show_sha = *on;
                            v.persist_ui_state(cx);
                            cx.notify();
                        }))
                        .into_any_element(),
                ],
                3,
            ));

        let ref_checks: Vec<AnyElement> = DEFAULT_REF_GROUPS
            .iter()
            .enumerate()
            .map(|(idx, (key, label))| {
                let k = (*key).to_owned();
                let visible = !hidden.contains(&k);
                Checkbox::new(SharedString::from(format!("set-grp-{idx}")))
                    .small()
                    .checked(visible)
                    .label(*label)
                    .on_change(cx.listener(move |v, on: &bool, w, cx| {
                        v.ui_state.git_ref_hidden.retain(|x| x != &k);
                        if !*on {
                            v.ui_state.git_ref_hidden.push(k.clone());
                        }
                        v.persist_ui_state(cx);
                        v.rebuild_ref_tree(w, cx);
                        cx.notify();
                    }))
                    .into_any_element()
            })
            .collect();

        let ref_card = card(
            "左侧引用栏",
            Some("也可在引用栏标题处拖拽分组顺序。"),
            Some(
                Button::new("set-ref-reset")
                    .xsmall()
                    .ghost()
                    .label("恢复默认")
                    .on_click(cx.listener(|v, _, w, cx| {
                        v.ui_state.git_ref_order.clear();
                        v.ui_state.git_ref_hidden.clear();
                        v.ui_state.git_ref_sort.clear();
                        v.ui_state.git_worktree_wrap = true;
                        v.persist_ui_state(cx);
                        v.rebuild_ref_tree(w, cx);
                        cx.notify();
                    }))
                    .into_any_element(),
            ),
            cx,
        )
        .child(card_row(
            "显示引用栏",
            "隐藏后将更多水平空间留给提交历史和差异。",
            Switch::new("sw-refs")
                .checked(refs_visible)
                .on_change(cx.listener(|v, on: &bool, _, cx| {
                    v.ui_state.git_refs_visible = Some(*on);
                    if let Some(p) = &mut v.git {
                        p.layout.refs = Some(*on);
                    }
                    v.persist_ui_state(cx);
                    cx.notify();
                })),
            false,
            cx,
        ))
        .child(card_row(
            "工作树长名称换行",
            "避免长任务编号与中文标题被截断。",
            Switch::new("sw-wt-wrap")
                .checked(wrap_wt)
                .on_change(cx.listener(|v, on: &bool, _, cx| {
                    v.ui_state.git_worktree_wrap = *on;
                    v.persist_ui_state(cx);
                    cx.notify();
                })),
            false,
            cx,
        ))
        .child(card_row(
            "主仓/工作树切换复用已有页签",
            "开启时切回主仓或打开工作树优先跳转已打开的标签页；关闭则总是新开。",
            Switch::new("sw-git-reuse-tab")
                .checked(self.ui_state.git_reuse_tab)
                .on_change(cx.listener(|v, on: &bool, _, cx| {
                    v.ui_state.git_reuse_tab = *on;
                    v.persist_ui_state(cx);
                    cx.notify();
                })),
            false,
            cx,
        ))
        .child(card_row(
            "分支排序方式",
            "控制本地/远端/标签分支同级顺序。",
            shell::segmented_wrap(cx)
                .child(
                    shell::segmented_item("set-sort-asc", sort.is_empty(), cx)
                        .child("名称升序")
                        .on_click(cx.listener(|v, _, w, cx| {
                            v.ui_state.git_ref_sort.clear();
                            v.persist_ui_state(cx);
                            v.rebuild_ref_tree(w, cx);
                            cx.notify();
                        })),
                )
                .child(
                    shell::segmented_item("set-sort-head", sort == "current_first", cx)
                        .child("当前置顶")
                        .on_click(cx.listener(|v, _, w, cx| {
                            v.ui_state.git_ref_sort = "current_first".into();
                            v.persist_ui_state(cx);
                            v.rebuild_ref_tree(w, cx);
                            cx.notify();
                        })),
                )
                .child(
                    shell::segmented_item("set-sort-desc", sort == "name_desc", cx)
                        .child("名称降序")
                        .on_click(cx.listener(|v, _, w, cx| {
                            v.ui_state.git_ref_sort = "name_desc".into();
                            v.persist_ui_state(cx);
                            v.rebuild_ref_tree(w, cx);
                            cx.notify();
                        })),
                ),
            false,
            cx,
        ))
        .child(
            div()
                .px_4()
                .pt_2p5()
                .text_xs()
                .font_weight(FontWeight::MEDIUM)
                .text_color(cx.theme().muted_foreground)
                .child("显示分组"),
        )
        .child(checkbox_grid(ref_checks, 3))
        .child({
            let ws_rules = self.ui_state.git_workspace_hidden_ref_rules.clone();
            let mut row = v_flex()
                .px_4()
                .py_2p5()
                .gap_1p5()
                .border_t_1()
                .border_color(cx.theme().border.opacity(0.45));
            let mut head_row = h_flex().items_center().justify_between().gap_2();
            head_row = head_row.child(
                div()
                    .text_xs()
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(cx.theme().muted_foreground)
                    .child(format!("工作区继承的隐藏分支规则（{}）", ws_rules.len())),
            );
            if !ws_rules.is_empty() {
                head_row = head_row.child(
                    Button::new("set-ws-hidden-clear")
                        .xsmall()
                        .ghost()
                        .label("清空全部")
                        .on_click(cx.listener(|v, _, w, cx| {
                            v.clear_workspace_hidden_ref_rules(w, cx);
                            cx.notify();
                        })),
                );
            }
            row = row.child(head_row);
            if ws_rules.is_empty() {
                row = row.child(
                    div()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child("暂无全局隐藏规则；可在 Git 引用栏菜单中将当前隐藏规则保存为工作区默认。"),
                );
            } else {
                let mut chips = h_flex().flex_wrap().gap_1p5();
                for (idx, rule) in ws_rules.into_iter().enumerate() {
                    let r_rm = rule.clone();
                    chips = chips.child(
                        h_flex()
                            .items_center()
                            .gap_1()
                            .px_2()
                            .h(px(22.))
                            .rounded(px(6.))
                            .bg(cx.theme().muted.opacity(0.55))
                            .text_xs()
                            .child(div().max_w(px(220.)).truncate().child(rule))
                            .child(
                                Button::new(SharedString::from(format!("ws-hide-rm-{idx}")))
                                    .xsmall()
                                    .ghost()
                                    .icon(shell::icon("x").size(px(11.)))
                                    .on_click(cx.listener(move |v, _, w, cx| {
                                        v.toggle_workspace_hidden_ref_rule(r_rm.clone(), w, cx);
                                    })),
                            ),
                    );
                }
                row = row.child(chips);
            }
            row
        });

        let pull_all_branches = self.ui_state.git_pull_all_branches;
        let remote_sync_card = card("远端同步", None, None, cx).child(card_row(
            "拉取与获取分支范围",
            "控制点击「拉取」或「获取」时仅同步当前检出分支对应的远端分支，还是拉取该远端全部远程分支（合并仍仅作用于当前检出分支）。",
            shell::segmented_wrap(cx)
                .child(
                    shell::segmented_item("set-pull-current", !pull_all_branches, cx)
                        .child("仅当前检出分支")
                        .on_click(cx.listener(|v, _, _, cx| {
                            v.ui_state.git_pull_all_branches = false;
                            v.persist_ui_state(cx);
                            cx.notify();
                        })),
                )
                .child(
                    shell::segmented_item("set-pull-all", pull_all_branches, cx)
                        .child("全部远端分支")
                        .on_click(cx.listener(|v, _, _, cx| {
                            v.ui_state.git_pull_all_branches = true;
                            v.persist_ui_state(cx);
                            cx.notify();
                        })),
                ),
            true,
            cx,
        ));

        scroll_column(
            "settings-git-prefs",
            vec![
                diff_card.into_any_element(),
                remote_sync_card.into_any_element(),
                hist_card.into_any_element(),
                ref_card.into_any_element(),
            ],
            cx,
        )
    }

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
        let layer = policy_layer(&page.policy, &page.scope_repo);
        let entry = layer.and_then(|l| l.get(key));
        let is_overridden = entry.is_some_and(|v| !matches!(v, Override::Inherit));
        let effective = resolve_effective_raw(&page.policy, &page.scope_repo, key);
        let editing = page.inputs.active_key == key;
        let badge = override_badge(layer, key, cx);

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
                                .items_center()
                                .child(div().text_sm().font_weight(FontWeight::MEDIUM).child(title))
                                .child(badge),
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
                        .text_size(px(11.))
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
                        .child(
                            Button::new(SharedString::from(format!("edit-{key}")))
                                .xsmall()
                                .outline()
                                .label(if editing { "收起" } else { "修改" })
                                .on_click(cx.listener(move |v, _, w, cx| {
                                    if let Some(s) = &mut v.settings {
                                        if s.inputs.active_key == key {
                                            s.inputs.active_key.clear();
                                        } else {
                                            s.inputs.active_key = key.into();
                                            let seed = match policy_layer(&s.policy, &s.scope_repo)
                                                .and_then(|l| l.get(key))
                                            {
                                                Some(Override::Set(list)) => list.join(", "),
                                                _ => String::new(),
                                            };
                                            s.inputs
                                                .field_text
                                                .update(cx, |i, cx| i.set_value(seed, w, cx));
                                        }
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
                    .label("保存并核对启用")
                    .on_click(cx.listener(|v, _, w, cx| {
                        v.save_config_file("policy", true, w, cx);
                    })),
            )
    }

    /// 结构化发现配置卡片视图。
    /// 后台只读扫描本区所有已登记仓库清单与本地分支，一键生成并写入发现配置、策略草稿与本地 CI/CD 配置。
    fn apply_preset_profile(
        &mut self,
        kind: gitspace_workspace::PresetProfile,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(key) = self.workspace_key() else {
            return;
        };
        let Ok(db) = self.workspace_db() else { return };
        let catalog = self.session.catalog.clone();
        let Some(prof) = self.session.profile.clone() else {
            return;
        };
        if let Some(s) = &mut self.settings {
            s.notice = Some((
                format!("正在按当前仓库自动生成「{}」…", kind.title()),
                false,
            ));
            cx.notify();
        }
        let task = cx.background_spawn(async move {
            let port = LocalWorkspace::new(db.clone(), catalog);
            let mut repos = Vec::new();
            for co in &prof.repositories {
                let rel = co.relative_path.display().to_string();
                let abs = prof.workspace.root.path.join(&co.relative_path);
                let head_branch = port
                    .repo_checkout_options(co)
                    .ok()
                    .and_then(|list| list.into_iter().find(|c| c.is_primary).map(|c| c.branch))
                    .filter(|b| !b.starts_with("游离 "));
                let branches = port.repo_local_branches(co).unwrap_or_default();
                repos.push((rel, abs, head_branch, branches));
            }
            let generated = gitspace_workspace::generate_workspace_preset(
                kind,
                &prof.workspace.root.path,
                &repos,
            );
            let disc_text = LocalRegistry::format_discovery(&generated.discovery);
            let pol_text = LocalRegistry::format_policy(&generated.policy);
            db.save_discovery_text(key, &disc_text)?;
            db.save_policy_draft_text(key, &pol_text)?;
            db.save_cicd_config(key, &generated.cicd)?;
            let mut summary = generated.summary.clone();
            let mut bound_docs = None;
            let knowledge_dir = prof.workspace.root.path.join("knowledge");
            if knowledge_dir.is_dir()
                && knowledge_dir.canonicalize().ok().as_deref() == Some(knowledge_dir.as_path())
            {
                let layout = gitspace_domain::documents::Layout {
                    id_prefix: "REQ".into(),
                    ..gitspace_domain::documents::Layout::default()
                };
                if let Ok(_vault) =
                    db.bind_existing_vault(&prof.workspace, knowledge_dir.clone(), layout.clone())
                {
                    let doc_text = db.read_documents_settings_text(key).ok();
                    let draft = DocSettingsDraft {
                        schema_version: 1,
                        root: Some(knowledge_dir.display().to_string()),
                        layout,
                    };
                    bound_docs = Some((draft, doc_text));
                    summary.push_str(" · 已自动关联文档库 knowledge");
                }
            }
            Ok::<_, io::Error>((generated, disc_text, pol_text, summary, bound_docs))
        });
        cx.spawn_in(w, async move |owner, cx| {
            let res = task.await;
            let _ = cx.update(|w, cx| {
                let _ = owner.update(cx, |v, cx| {
                    match res {
                        Ok((generated, disc_text, pol_text, summary, bound_docs)) => {
                            if let Some((draft, doc_text)) = bound_docs {
                                // 清空旧会话缓存，切到「需求」或「文档」立即按新绑定载入。
                                v.board = None;
                                v.desk = None;
                                if let Some(page) = &mut v.settings {
                                    page.docs = draft;
                                    page.inputs.sync_docs(&page.docs, w, cx);
                                    if let Some(raw) = doc_text {
                                        page.documents_editor
                                            .update(cx, |s, cx| s.set_value(raw, w, cx));
                                    }
                                }
                            }
                            if let Some(page) = &mut v.settings {
                                page.discovery = generated.discovery;
                                page.policy = generated.policy;
                                page.policy_baseline = Some(page.policy.clone());
                                page.discovery_editor
                                    .update(cx, |s, cx| s.set_value(disc_text, w, cx));
                                page.policy_editor
                                    .update(cx, |s, cx| s.set_value(pol_text, w, cx));
                                page.notice = Some((summary.clone(), false));
                            }
                            v.receipt = Some(summary);
                            v.refresh_settings_preview(w, cx);
                        }
                        Err(e) => {
                            if let Some(page) = &mut v.settings {
                                page.notice = Some((format!("套用预设失败 · {e}"), true));
                            }
                        }
                    }
                    cx.notify();
                });
            });
        })
        .detach();
    }

    fn settings_workspace(&self, page: &SettingsPage, cx: &Context<Self>) -> Div {
        let excludes: Vec<String> = match page.discovery.workspace.get("scan.exclude") {
            Some(Override::Set(list)) => list.clone(),
            _ => vec![
                "node_modules".into(),
                "target".into(),
                "dist".into(),
                "vendor".into(),
                "build".into(),
                "__pycache__".into(),
            ],
        };
        let repo_count = self
            .session
            .profile
            .as_ref()
            .map_or(0, |p| p.repositories.len());
        let ws_card = card(
            format!("当前工作区 · 已登记 {repo_count} 仓"),
            None,
            Some(
                Button::new("set-rescan")
                    .small()
                    .outline()
                    .icon(shell::icon("refresh-cw").size(px(13.)))
                    .label("重新扫描")
                    .on_click(cx.listener(|v, _, w, cx| {
                        if let Some(p) = &v.session.profile {
                            v.scan(p.workspace.root.path.clone(), w, cx);
                        }
                    }))
                    .into_any_element(),
            ),
            cx,
        )
        .child(
            div()
                .px_4()
                .py_2p5()
                .font_family(cx.theme().mono_font_family.clone())
                .text_xs()
                .text_color(cx.theme().muted_foreground)
                .child(
                    self.session
                        .profile
                        .as_ref()
                        .map(|p| p.workspace.root.path.display().to_string())
                        .unwrap_or_else(|| "未打开工作区".into()),
                ),
        );

        let mut excl_chips = h_flex().gap_1p5().flex_wrap();
        for (i, dir_name) in excludes.iter().enumerate() {
            let rm = dir_name.clone();
            excl_chips = excl_chips.child(
                Button::new(("rm-excl", i))
                    .xsmall()
                    .outline()
                    .rounded(px(6.))
                    .label(dir_name.clone())
                    .icon(shell::icon("x").size(px(11.)))
                    .on_click(cx.listener(move |v, _, w, cx| {
                        if let Some(s) = &mut v.settings {
                            let mut list = match s.discovery.workspace.get("scan.exclude") {
                                Some(Override::Set(l)) => l.clone(),
                                _ => vec![
                                    "node_modules".into(),
                                    "target".into(),
                                    "dist".into(),
                                    "vendor".into(),
                                    "build".into(),
                                    "__pycache__".into(),
                                ],
                            };
                            list.retain(|x| x != &rm);
                            s.discovery
                                .workspace
                                .insert("scan.exclude".into(), Override::Set(list));
                            Self::sync_editors_from_models(s, w, cx);
                            cx.notify();
                        }
                    })),
            );
        }
        let excl_card = card(
            "扫描排除目录",
            Some("跳过依赖产物目录以加速仓库发现（scan.exclude）。"),
            Some(
                Button::new("reset-excl")
                    .xsmall()
                    .ghost()
                    .label("恢复默认")
                    .on_click(cx.listener(|v, _, w, cx| {
                        if let Some(s) = &mut v.settings {
                            s.discovery.workspace.remove("scan.exclude");
                            Self::sync_editors_from_models(s, w, cx);
                            cx.notify();
                        }
                    }))
                    .into_any_element(),
            ),
            cx,
        )
        .child(div().px_4().py_3().child(excl_chips))
        .child(
            h_flex()
                .px_4()
                .pb_3()
                .gap_2()
                .child(
                    div()
                        .flex_1()
                        .child(Input::new(&page.inputs.exclude_dir).small()),
                )
                .child(
                    Button::new("add-excl")
                        .small()
                        .outline()
                        .label("添加目录")
                        .on_click(cx.listener(|v, _, w, cx| {
                            if let Some(s) = &mut v.settings {
                                let name = s.inputs.exclude_dir.read(cx).value().trim().to_owned();
                                if !name.is_empty() {
                                    let mut list = match s.discovery.workspace.get("scan.exclude") {
                                        Some(Override::Set(l)) => l.clone(),
                                        _ => vec![
                                            "node_modules".into(),
                                            "target".into(),
                                            "dist".into(),
                                            "vendor".into(),
                                            "build".into(),
                                            "__pycache__".into(),
                                        ],
                                    };
                                    if !list.contains(&name) {
                                        list.push(name);
                                    }
                                    s.discovery
                                        .workspace
                                        .insert("scan.exclude".into(), Override::Set(list));
                                    s.inputs
                                        .exclude_dir
                                        .update(cx, |i, cx| i.set_value("", w, cx));
                                    Self::sync_editors_from_models(s, w, cx);
                                    cx.notify();
                                }
                            }
                        })),
                ),
        );

        let mut prov_card = card(
            "自定义自动装配提供方",
            Some("命中条件文件后，自定义提供方将自动接管并让默认实现退让。"),
            None,
            cx,
        );
        if page.discovery.providers.is_empty() {
            prov_card = prov_card.child(
                div()
                    .px_4()
                    .py_3()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child("暂无自定义提供方；当前使用内置规则自动识别仓库工具链。"),
            );
        } else {
            for (i, p) in page.discovery.providers.iter().enumerate() {
                prov_card = prov_card.child(card_row(
                    format!("{}  ·  {}", p.id, p.field),
                    format!(
                        "条件：{} · 优先级 {} · 值：{}",
                        if p.requires.is_empty() {
                            "无".into()
                        } else {
                            p.requires.join(", ")
                        },
                        p.priority,
                        p.values.join(", ")
                    ),
                    Button::new(("rm-prov", i))
                        .xsmall()
                        .ghost()
                        .icon(shell::icon("trash").size(px(13.)))
                        .on_click(cx.listener(move |v, _, w, cx| {
                            if let Some(s) = &mut v.settings
                                && i < s.discovery.providers.len()
                            {
                                s.discovery.providers.remove(i);
                                Self::sync_editors_from_models(s, w, cx);
                                cx.notify();
                            }
                        })),
                    false,
                    cx,
                ));
            }
        }
        prov_card = prov_card.child(
            v_flex()
                .px_4()
                .py_3()
                .gap_2()
                .bg(cx.theme().muted.opacity(0.2))
                .child(
                    h_flex()
                        .gap_2()
                        .child(
                            div()
                                .flex_1()
                                .child(Input::new(&page.inputs.prov_id).small()),
                        )
                        .child(
                            div()
                                .flex_1()
                                .child(Input::new(&page.inputs.prov_field).small()),
                        ),
                )
                .child(
                    h_flex()
                        .gap_2()
                        .child(
                            div()
                                .flex_1()
                                .child(Input::new(&page.inputs.prov_req).small()),
                        )
                        .child(
                            div()
                                .flex_1()
                                .child(Input::new(&page.inputs.prov_val).small()),
                        )
                        .child(
                            Button::new("add-prov")
                                .small()
                                .outline()
                                .label("新增")
                                .on_click(cx.listener(|v, _, w, cx| {
                                    if let Some(s) = &mut v.settings {
                                        let id =
                                            s.inputs.prov_id.read(cx).value().trim().to_owned();
                                        let field =
                                            s.inputs.prov_field.read(cx).value().trim().to_owned();
                                        let requires =
                                            split_csv(&s.inputs.prov_req.read(cx).value());
                                        let values = split_csv(&s.inputs.prov_val.read(cx).value());
                                        if !id.is_empty() && !field.is_empty() && !values.is_empty()
                                        {
                                            s.discovery.providers.push(Provider {
                                                id,
                                                field,
                                                requires,
                                                priority: 10,
                                                values,
                                            });
                                            for inp in [
                                                &s.inputs.prov_id,
                                                &s.inputs.prov_field,
                                                &s.inputs.prov_req,
                                                &s.inputs.prov_val,
                                            ] {
                                                inp.update(cx, |i, cx| i.set_value("", w, cx));
                                            }
                                            Self::sync_editors_from_models(s, w, cx);
                                            cx.notify();
                                        }
                                    }
                                })),
                        ),
                ),
        );

        let mut presets_grid = v_flex().p_3().gap_2();
        let all_presets = gitspace_workspace::PresetProfile::ALL;
        for chunk in all_presets.chunks(2) {
            let mut row = h_flex().w_full().gap_2().items_stretch();
            for pk in chunk.iter().copied() {
                let badge = pk.badge();
                let is_rec = pk == gitspace_workspace::PresetProfile::FullstackFixedTemplate;
                row = row.child(
                    v_flex()
                        .flex_1()
                        .min_w_0()
                        .p_3()
                        .gap_1p5()
                        .rounded(px(8.))
                        .border_1()
                        .border_color(if is_rec {
                            cx.theme().primary.opacity(0.45)
                        } else {
                            cx.theme().border
                        })
                        .bg(if is_rec {
                            cx.theme().primary.opacity(0.03)
                        } else {
                            cx.theme().muted.opacity(0.18)
                        })
                        .child(
                            h_flex()
                                .gap_1p5()
                                .items_center()
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .text_xs()
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .child(pk.title()),
                                )
                                .when_some(badge, |h, b| {
                                    h.child(shell::badge(
                                        b,
                                        if is_rec {
                                            shell::Tone::Primary
                                        } else {
                                            shell::Tone::Neutral
                                        },
                                        cx,
                                    ))
                                }),
                        )
                        .child(
                            div()
                                .flex_1()
                                .text_xs()
                                .line_height(px(17.))
                                .text_color(cx.theme().muted_foreground)
                                .child(pk.desc()),
                        )
                        .child(
                            h_flex().justify_end().pt_1().child(
                                Button::new(("apply-preset", pk as usize))
                                    .xsmall()
                                    .when(is_rec, |b| b.primary())
                                    .when(!is_rec, |b| b.outline())
                                    .label("一键套用")
                                    .on_click(cx.listener(move |v, _, w, cx| {
                                        v.apply_preset_profile(pk, w, cx);
                                    })),
                            ),
                        ),
                );
            }
            presets_grid = presets_grid.child(row);
        }
        let presets_card = card(
            "场景预设 · 一键智能自动装配",
            Some("根据当前已登记仓库的真实技术栈清单与本地分支自动生成发现、策略与 CI/CD 配置，无需手工逐项填写。"),
            None,
            cx,
        )
        .child(presets_grid);

        v_flex()
            .flex_1()
            .min_h_0()
            .child(scroll_column(
                "settings-ws-scroll",
                vec![
                    ws_card.into_any_element(),
                    presets_card.into_any_element(),
                    excl_card.into_any_element(),
                    prov_card.into_any_element(),
                ],
                cx,
            ))
            .child(
                shell::footer_bar(cx)
                    .px_4()
                    .child(
                        div()
                            .flex_1()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child("保存前自动校验结构，不会修改任何业务仓库。"),
                    )
                    .child(
                        Button::new("set-disc-save")
                            .small()
                            .primary()
                            .label("保存发现配置")
                            .on_click(cx.listener(|v, _, w, cx| {
                                v.save_config_file("discovery", false, w, cx);
                            })),
                    ),
            )
    }

    /// 分支角色、模板挂载与任务工作树命名规则。
    fn settings_worktrees(&self, page: &SettingsPage, cx: &Context<Self>) -> Div {
        let pack = page.policy.pack;
        let layer = policy_layer(&page.policy, &page.scope_repo);
        let cur_place = layer.and_then(|l| l.get("template.placement"));
        let cur_when = layer.and_then(|l| l.get("sync.when"));
        let cur_method = layer.and_then(|l| l.get("sync.method"));
        let cur_slug_style = layer.and_then(|l| l.get("task.slug_style"));
        let cur_slug_max = layer.and_then(|l| l.get("task.slug_max_chars"));

        let preset_card = card(
            "预设与模板挂载",
            None,
            Some(
                Button::new("wt-quick-preset")
                    .xsmall()
                    .outline()
                    .icon(shell::icon("rocket").size(px(12.)))
                    .label("一键装配全栈多仓预设")
                    .on_click(cx.listener(|v, _, w, cx| {
                        v.apply_preset_profile(
                            gitspace_workspace::PresetProfile::FullstackFixedTemplate,
                            w,
                            cx,
                        );
                    }))
                    .into_any_element(),
            ),
            cx,
        )
            .child(card_row(
                "基础预设包",
                "提供开箱即用的分支角色与默认命名规则，可按仓差量覆盖。",
                {
                    let mut seg = shell::segmented_wrap(cx);
                    for (pk, id, label) in [
                        (Pack::General, "pack-gen", "通用"),
                        (Pack::Fixed, "pack-fix", "固定模板"),
                        (Pack::GitFlow, "pack-gf", "Git Flow"),
                        (Pack::TrunkBased, "pack-tb", "主干开发"),
                    ] {
                        seg = seg.child(
                            shell::segmented_item(id, pack == pk, cx)
                                .child(label)
                                .on_click(cx.listener(move |v, _, w, cx| {
                                    v.mutate_policy(w, cx, |pol, _| pol.pack = pk);
                                })),
                        );
                    }
                    seg
                },
                false,
                cx,
            ))
            .child(card_row(
                "模板放置方式",
                "选择仅引用、固定模板树、主目录或直取上游。",
                {
                    let mut seg = shell::segmented_wrap(cx);
                    for (val, label) in [
                        ("reference", "仅引用"),
                        ("fixed", "固定树"),
                        ("primary", "主目录"),
                        ("direct", "直取"),
                    ] {
                        let active = matches!(cur_place, Some(Override::Use(u)) if u == val);
                        let u = val.to_owned();
                        seg = seg.child(
                            shell::segmented_item(SharedString::from(format!("wt-pl-{val}")), active, cx)
                                .child(label)
                                .on_click(cx.listener(move |v, _, w, cx| {
                                    v.mutate_policy(w, cx, |pol, scope| {
                                        policy_layer_mut(pol, scope)
                                            .insert("template.placement".into(), Override::Use(u.clone()));
                                    });
                                })),
                        );
                    }
                    h_flex()
                        .gap_1()
                        .child(seg)
                        .when(cur_place.is_some(), |b| {
                            b.child(
                                Button::new("wt-pl-inh")
                                    .xsmall()
                                    .ghost()
                                    .icon(shell::icon("rotate-ccw").size(px(12.)))
                                    .tooltip("恢复继承")
                                    .on_click(cx.listener(|v, _, w, cx| {
                                        v.mutate_policy(w, cx, |pol, scope| {
                                            policy_layer_mut(pol, scope).remove("template.placement");
                                        });
                                    })),
                            )
                        })
                },
                false,
                cx,
            ))
            .child(self.policy_field_row(
                page,
                "template.path",
                "固定模板目录",
                "支持 {repo} 占位符。",
                false,
                false,
                cx,
            ))
            .child(card_row(
                "上游同步时机",
                "何时提示预览并同步上游分支。",
                {
                    let mut seg = shell::segmented_wrap(cx);
                    for (val, label) in [
                        ("before_create", "建树前"),
                        ("notify_only", "仅提醒"),
                        ("per_plan", "逐仓选"),
                    ] {
                        let active = matches!(cur_when, Some(Override::Set(l)) if l.first().map(String::as_str) == Some(val));
                        let u = val.to_owned();
                        seg = seg.child(
                            shell::segmented_item(SharedString::from(format!("wt-when-{val}")), active, cx)
                                .child(label)
                                .on_click(cx.listener(move |v, _, w, cx| {
                                    v.mutate_policy(w, cx, |pol, scope| {
                                        policy_layer_mut(pol, scope)
                                            .insert("sync.when".into(), Override::Set(vec![u.clone()]));
                                    });
                                })),
                        );
                    }
                    seg
                },
                false,
                cx,
            ))
            .child(card_row(
                "上游同步方式",
                "选择合并、仅快进或获准后变基。",
                {
                    let mut seg = shell::segmented_wrap(cx);
                    for (val, label) in [
                        ("merge", "合并"),
                        ("ff_only", "仅快进"),
                        ("rebase", "变基"),
                    ] {
                        let active = matches!(cur_method, Some(Override::Set(l)) if l.first().map(String::as_str) == Some(val));
                        let u = val.to_owned();
                        seg = seg.child(
                            shell::segmented_item(SharedString::from(format!("wt-mth-{val}")), active, cx)
                                .child(label)
                                .on_click(cx.listener(move |v, _, w, cx| {
                                    v.mutate_policy(w, cx, |pol, scope| {
                                        policy_layer_mut(pol, scope)
                                            .insert("sync.method".into(), Override::Set(vec![u.clone()]));
                                    });
                                })),
                        );
                    }
                    seg
                },
                true,
                cx,
            ));

        let naming_card = card(
            "任务分支与工作树命名",
            Some("支持占位符：{repo} {id} {round} {slug} {date}。"),
            None,
            cx,
        )
        .child(self.policy_field_row(page, "task.path", "任务工作树路径", "相对工作区根的安全路径。", false, false, cx))
        .child(self.policy_field_row(page, "task.branch", "任务分支名模板", "新建需求分支的命名格式。", false, false, cx))
        .child(card_row(
            "需求简述风格",
            "配置为「简短中文」时，手填英文也会拒绝并要求调用方重新生成简短中文概述。",
            {
                let mut seg = shell::segmented_wrap(cx);
                for (val, label) in [
                    ("doc_slug", "沿用简称"),
                    ("zh_short", "简短中文"),
                    ("ascii", "英文短标"),
                ] {
                    let active = matches!(cur_slug_style, Some(Override::Set(l)) if l.first().map(String::as_str) == Some(val));
                    let u = val.to_owned();
                    seg = seg.child(
                        shell::segmented_item(
                            SharedString::from(format!("wt-slug-style-{val}")),
                            active,
                            cx,
                        )
                        .child(label)
                        .on_click(cx.listener(move |v, _, w, cx| {
                            v.mutate_policy(w, cx, |pol, scope| {
                                policy_layer_mut(pol, scope)
                                    .insert("task.slug_style".into(), Override::Set(vec![u.clone()]));
                            });
                        })),
                    );
                }
                h_flex()
                    .gap_1()
                    .child(seg)
                    .when(cur_slug_style.is_some(), |b| {
                        b.child(
                            Button::new("wt-slug-style-inh")
                                .xsmall()
                                .ghost()
                                .icon(shell::icon("rotate-ccw").size(px(12.)))
                                .tooltip("恢复继承")
                                .on_click(cx.listener(|v, _, w, cx| {
                                    v.mutate_policy(w, cx, |pol, scope| {
                                        policy_layer_mut(pol, scope).remove("task.slug_style");
                                    });
                                })),
                        )
                    })
            },
            false,
            cx,
        ))
        .child(card_row(
            "简述最大字数",
            "限制工作树与分支名中 {slug} 的字数上限（policy.json 支持 4–32）。",
            {
                let mut seg = shell::segmented_wrap(cx);
                for val in ["8", "10", "12", "16", "24"] {
                    let active = matches!(cur_slug_max, Some(Override::Set(l)) if l.first().map(String::as_str) == Some(val));
                    let u = val.to_owned();
                    seg = seg.child(
                        shell::segmented_item(
                            SharedString::from(format!("wt-slug-max-{val}")),
                            active,
                            cx,
                        )
                        .child(format!("{val} 字"))
                        .on_click(cx.listener(move |v, _, w, cx| {
                            v.mutate_policy(w, cx, |pol, scope| {
                                policy_layer_mut(pol, scope).insert(
                                    "task.slug_max_chars".into(),
                                    Override::Set(vec![u.clone()]),
                                );
                            });
                        })),
                    );
                }
                h_flex()
                    .gap_1()
                    .child(seg)
                    .when(cur_slug_max.is_some(), |b| {
                        b.child(
                            Button::new("wt-slug-max-inh")
                                .xsmall()
                                .ghost()
                                .icon(shell::icon("rotate-ccw").size(px(12.)))
                                .tooltip("恢复继承")
                                .on_click(cx.listener(|v, _, w, cx| {
                                    v.mutate_policy(w, cx, |pol, scope| {
                                        policy_layer_mut(pol, scope).remove("task.slug_max_chars");
                                    });
                                })),
                        )
                    })
            },
            false,
            cx,
        ))
        .child(self.policy_field_row(page, "role.upstream", "上游基准分支", "如 develop 或 main。", false, false, cx))
        .child(self.policy_field_row(page, "role.template", "模板分支角色", "如 local。", false, false, cx))
        .child(self.policy_field_row(page, "base.template", "模板派生来源", "默认为 upstream。", false, false, cx))
        .child(self.policy_field_row(page, "init.copy", "建树复制白名单", "逗号分隔的相对路径。", true, false, cx))
        .child(self.policy_field_row(page, "init.link", "建树软链白名单", "逗号分隔的相对路径。", true, false, cx))
        .child(self.policy_field_row(page, "installer", "依赖安装命令", "逗号分隔程序与参数，如 pnpm, install。", true, true, cx));

        let pattern_card = card(
            "分支角色匹配模式",
            Some("供分支识别与工作流辅助判断。"),
            None,
            cx,
        )
        .child(self.policy_field_row(
            page,
            "branch.pattern.feature",
            "特性分支",
            "如 feature/* 或 feat/*",
            false,
            false,
            cx,
        ))
        .child(self.policy_field_row(
            page,
            "branch.pattern.release",
            "发布分支",
            "如 release/*",
            false,
            false,
            cx,
        ))
        .child(self.policy_field_row(
            page,
            "branch.pattern.hotfix",
            "热修分支",
            "如 hotfix/*",
            false,
            true,
            cx,
        ));

        v_flex()
            .flex_1()
            .min_h_0()
            .child(scroll_column(
                "settings-wt-scroll",
                vec![
                    self.scope_bar(page, cx).into_any_element(),
                    preset_card.into_any_element(),
                    naming_card.into_any_element(),
                    pattern_card.into_any_element(),
                ],
                cx,
            ))
            .child(self.policy_footer(cx))
    }

    /// 需求文档位置、命名、编号规则与分轨交付设置。
    fn settings_documents(&self, page: &SettingsPage, cx: &Context<Self>) -> Div {
        let ready = self.desk.is_some();
        let doc_card = card(
            "文档库位置与命名",
            Some("自定义目录结构与需求编号前缀；自定义根路径须在首次初始化前设置。"),
            Some(
                h_flex()
                    .gap_1p5()
                    .when(ready, |h| {
                        h.child(
                            Button::new("set-rebuild-docs")
                                .xsmall()
                                .outline()
                                .icon(shell::icon("refresh-cw").size(px(12.)))
                                .label("重建索引")
                                .on_click(cx.listener(|v, _, w, cx| {
                                    v.refresh_documents(true, true, w, cx);
                                })),
                        )
                    })
                    .child(
                        Button::new("set-docs-save")
                            .xsmall()
                            .primary()
                            .label("保存文档设置")
                            .on_click(cx.listener(|v, _, w, cx| {
                                v.save_config_file("documents", false, w, cx);
                            })),
                    )
                    .into_any_element(),
            ),
            cx,
        )
        .child(card_row(
            "文档根路径",
            "留空默认 <工作区>/.gitspace-vault；存在 knowledge/ 时自动关联。",
            h_flex()
                .gap_1p5()
                .items_center()
                .child(
                    div()
                        .w(px(230.))
                        .child(Input::new(&page.inputs.doc_root).small()),
                )
                .child(
                    Button::new("pick-existing-vault")
                        .xsmall()
                        .outline()
                        .icon(shell::icon("folder-open").size(px(12.)))
                        .label("选择已有目录…")
                        .on_click(cx.listener(|v, _, w, cx| {
                            v.pick_existing_vault(w, cx);
                        })),
                ),
            false,
            cx,
        ))
        .child(card_row(
            "需求子目录",
            "存放需求主文档。",
            div()
                .w(px(190.))
                .child(Input::new(&page.inputs.doc_req).small()),
            false,
            cx,
        ))
        .child(card_row(
            "知识子目录",
            "存放沉淀知识库。",
            div()
                .w(px(190.))
                .child(Input::new(&page.inputs.doc_know).small()),
            false,
            cx,
        ))
        .child(card_row(
            "需求主文件名",
            "须以 .md 结尾。",
            div()
                .w(px(190.))
                .child(Input::new(&page.inputs.doc_primary).small()),
            false,
            cx,
        ))
        .child(card_row(
            "批注文件名",
            "须以 .md 结尾。",
            div()
                .w(px(190.))
                .child(Input::new(&page.inputs.doc_review).small()),
            false,
            cx,
        ))
        .child(card_row(
            "需求编号前缀",
            "如 REQ 生成 REQ-xxxxxxxx。",
            div()
                .w(px(190.))
                .child(Input::new(&page.inputs.doc_prefix).small()),
            false,
            cx,
        ))
        .child(card_row(
            "目录命名模板",
            "支持 {id} {slug} {year}，须含 {id}。",
            div()
                .w(px(230.))
                .child(Input::new(&page.inputs.doc_folder).small()),
            false,
            cx,
        ))
        .child(card_row(
            "归档子目录",
            "默认「归档」。",
            div()
                .w(px(190.))
                .child(Input::new(&page.inputs.doc_archive).small()),
            false,
            cx,
        ))
        .child(card_row(
            "按月份分目录",
            "开启后新建需求放入 <年份>/<月份>/<需求目录>。",
            Switch::new("sw-doc-month")
                .checked(page.docs.layout.group_by_month)
                .on_change(cx.listener(|v, on: &bool, w, cx| {
                    if let Some(page) = &mut v.settings {
                        page.docs.layout.group_by_month = *on;
                        Self::sync_editors_from_models(page, w, cx);
                    }
                    cx.notify();
                })),
            true,
            cx,
        ));

        let session_cfg = &page.docs.layout.session_docs;
        let mut session_card = card(
            "会话目录与编号文档",
            Some("将每个需求/会话收敛为目录，有价值文档与脚本按数字编号前缀存放。"),
            None,
            cx,
        )
        .child(card_row(
            "启用数字编号约定",
            "通过新建菜单或 MCP 新增会话文档时自动递增编号前缀。",
            Switch::new("sw-session-enabled")
                .checked(session_cfg.enabled)
                .on_change(cx.listener(|v, on: &bool, w, cx| {
                    if let Some(page) = &mut v.settings {
                        page.docs.layout.session_docs.enabled = *on;
                        Self::sync_editors_from_models(page, w, cx);
                    }
                    cx.notify();
                })),
            false,
            cx,
        ))
        .child(card_row(
            "始终显示需求目录",
            "开启后即使只有单篇主记录也保留目录节点，便于一键加子文档。",
            Switch::new("sw-session-always-dir")
                .checked(session_cfg.always_show_folder)
                .on_change(cx.listener(|v, on: &bool, w, cx| {
                    if let Some(page) = &mut v.settings {
                        page.docs.layout.session_docs.always_show_folder = *on;
                        Self::sync_editors_from_models(page, w, cx);
                    }
                    cx.notify();
                })),
            false,
            cx,
        ))
        .child(card_row(
            "编号格式",
            "零填充位数（1–4）、起始序号（0–100）及分隔符（如 01-）。",
            h_flex()
                .gap_1p5()
                .items_center()
                .child(
                    div()
                        .w(px(64.))
                        .child(Input::new(&page.inputs.doc_session_width).small()),
                )
                .child(
                    div()
                        .w(px(64.))
                        .child(Input::new(&page.inputs.doc_session_start).small()),
                )
                .child(
                    div()
                        .w(px(64.))
                        .child(Input::new(&page.inputs.doc_session_sep).small()),
                ),
            false,
            cx,
        ));
        for (idx, slot) in session_cfg.slots.iter().enumerate() {
            let auto_on = slot.auto_create;
            let desc = format!(
                "{} · .{} · {}",
                slot.key,
                slot.extension,
                if auto_on {
                    "新建需求时自动创建"
                } else {
                    "按需创建"
                }
            );
            session_card = session_card.child(card_row(
                slot.name.clone(),
                desc,
                h_flex()
                    .gap_2()
                    .items_center()
                    .child(
                        Switch::new(("sw-slot-auto", idx))
                            .checked(auto_on)
                            .on_change(cx.listener(move |v, on: &bool, w, cx| {
                                if let Some(page) = &mut v.settings
                                    && let Some(s) =
                                        page.docs.layout.session_docs.slots.get_mut(idx)
                                {
                                    s.auto_create = *on;
                                    Self::sync_editors_from_models(page, w, cx);
                                }
                                cx.notify();
                            })),
                    )
                    .child(
                        Button::new(("del-doc-slot", idx))
                            .xsmall()
                            .ghost()
                            .icon(shell::icon("trash").size(px(12.)))
                            .tooltip("移除预设槽位")
                            .on_click(cx.listener(move |v, _, w, cx| {
                                if let Some(page) = &mut v.settings
                                    && idx < page.docs.layout.session_docs.slots.len()
                                {
                                    page.docs.layout.session_docs.slots.remove(idx);
                                    Self::sync_editors_from_models(page, w, cx);
                                }
                                cx.notify();
                            })),
                    ),
                false,
                cx,
            ));
        }
        session_card = session_card.child(card_row(
            "添加预设槽位",
            "如「调研分析 / md」或「存量清理 / sql」。",
            h_flex()
                .gap_1p5()
                .items_center()
                .child(
                    div()
                        .w(px(160.))
                        .child(Input::new(&page.inputs.doc_slot_name).small()),
                )
                .child(
                    div()
                        .w(px(76.))
                        .child(Input::new(&page.inputs.doc_slot_ext).small()),
                )
                .child(
                    Button::new("add-doc-slot")
                        .xsmall()
                        .outline()
                        .icon(shell::icon("plus").size(px(12.)))
                        .label("添加")
                        .on_click(cx.listener(|v, _, w, cx| {
                            if let Some(page) = &mut v.settings {
                                let name =
                                    page.inputs.doc_slot_name.read(cx).value().trim().to_owned();
                                let ext_raw = page
                                    .inputs
                                    .doc_slot_ext
                                    .read(cx)
                                    .value()
                                    .trim()
                                    .trim_start_matches('.')
                                    .to_ascii_lowercase();
                                let ext = if ext_raw.is_empty() {
                                    "md".to_owned()
                                } else {
                                    ext_raw
                                };
                                if name.is_empty() {
                                    page.notice = Some(("槽位名称不能为空。".into(), true));
                                } else {
                                    let mut idx = page.docs.layout.session_docs.slots.len() + 1;
                                    let mut key = format!("slot_{idx}");
                                    while page
                                        .docs
                                        .layout
                                        .session_docs
                                        .slots
                                        .iter()
                                        .any(|s| s.key == key)
                                    {
                                        idx += 1;
                                        key = format!("slot_{idx}");
                                    }
                                    page.docs.layout.session_docs.slots.push(SessionDocSlot {
                                        key,
                                        name,
                                        extension: ext,
                                        seq: None,
                                        auto_create: false,
                                        template: String::new(),
                                    });
                                    page.inputs
                                        .doc_slot_name
                                        .update(cx, |s, cx| s.set_value("", w, cx));
                                    page.inputs
                                        .doc_slot_ext
                                        .update(cx, |s, cx| s.set_value("", w, cx));
                                    Self::sync_editors_from_models(page, w, cx);
                                    page.notice = None;
                                }
                            }
                            cx.notify();
                        })),
                ),
            true,
            cx,
        ));

        let mut dirs_card = card(
            "目录显示、隐藏与额外目录",
            Some("灵活控制项目文档、默认隐藏与完全排除目录，以及额外挂载的文档/脚本目录。"),
            Some(
                Button::new("pick-extra-doc-dir")
                    .xsmall()
                    .outline()
                    .icon(shell::icon("folder-plus").size(px(12.)))
                    .label("选择目录加入…")
                    .on_click(cx.listener(|v, _, w, cx| {
                        v.pick_extra_doc_dir(w, cx);
                    }))
                    .into_any_element(),
            ),
            cx,
        )
        .child(card_row(
            "显示项目文档",
            "自动扫描工作区根与配置的 docs 等目录（只读）。",
            Switch::new("sw-show-project-docs")
                .checked(page.docs.layout.show_project_docs)
                .on_change(cx.listener(|v, on: &bool, w, cx| {
                    if let Some(page) = &mut v.settings {
                        page.docs.layout.show_project_docs = *on;
                        Self::sync_editors_from_models(page, w, cx);
                    }
                    cx.notify();
                })),
            false,
            cx,
        ))
        .child(card_row(
            "项目只读目录",
            "逗号分隔相对工作区根的目录名。",
            div()
                .w(px(230.))
                .child(Input::new(&page.inputs.doc_project_dirs).small()),
            false,
            cx,
        ))
        .child(card_row(
            "完全排除目录",
            "不扫描、不建索引，支持逗号分隔相对路径。",
            div()
                .w(px(230.))
                .child(Input::new(&page.inputs.doc_exclude_dirs).small()),
            false,
            cx,
        ))
        .child(card_row(
            "默认隐藏目录",
            "仍参与索引与搜索，可在文档侧栏点击「眼睛」临时显示。",
            div()
                .w(px(230.))
                .child(Input::new(&page.inputs.doc_hidden_dirs).small()),
            false,
            cx,
        ));
        for (idx, extra) in page.docs.layout.extra_dirs.iter().enumerate() {
            let desc = format!(
                "{} · {} · {}",
                extra.id,
                extra.path,
                if extra.writable {
                    "可编辑"
                } else {
                    "只读"
                }
            );
            dirs_card = dirs_card.child(card_row(
                extra.label.clone(),
                desc,
                h_flex()
                    .gap_2()
                    .items_center()
                    .child(
                        div()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child("显示"),
                    )
                    .child(
                        Switch::new(("sw-extra-vis", idx))
                            .checked(extra.visible)
                            .on_change(cx.listener(move |v, on: &bool, w, cx| {
                                if let Some(page) = &mut v.settings
                                    && let Some(e) = page.docs.layout.extra_dirs.get_mut(idx)
                                {
                                    e.visible = *on;
                                    Self::sync_editors_from_models(page, w, cx);
                                }
                                cx.notify();
                            })),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child("可写"),
                    )
                    .child(
                        Switch::new(("sw-extra-rw", idx))
                            .checked(extra.writable)
                            .on_change(cx.listener(move |v, on: &bool, w, cx| {
                                if let Some(page) = &mut v.settings
                                    && let Some(e) = page.docs.layout.extra_dirs.get_mut(idx)
                                {
                                    e.writable = *on;
                                    Self::sync_editors_from_models(page, w, cx);
                                }
                                cx.notify();
                            })),
                    )
                    .child(
                        Button::new(("del-extra-dir", idx))
                            .xsmall()
                            .ghost()
                            .icon(shell::icon("trash").size(px(12.)))
                            .tooltip("移除额外目录")
                            .on_click(cx.listener(move |v, _, w, cx| {
                                if let Some(page) = &mut v.settings
                                    && idx < page.docs.layout.extra_dirs.len()
                                {
                                    page.docs.layout.extra_dirs.remove(idx);
                                    Self::sync_editors_from_models(page, w, cx);
                                }
                                cx.notify();
                            })),
                    ),
                false,
                cx,
            ));
        }
        dirs_card = dirs_card.child(card_row(
            "手动加入额外目录",
            "填写显示名与路径（支持相对工作区根或绝对路径）。",
            h_flex()
                .gap_1p5()
                .items_center()
                .child(
                    div()
                        .w(px(110.))
                        .child(Input::new(&page.inputs.doc_extra_label).small()),
                )
                .child(
                    div()
                        .w(px(190.))
                        .child(Input::new(&page.inputs.doc_extra_path).small()),
                )
                .child(
                    Button::new("add-extra-dir")
                        .xsmall()
                        .outline()
                        .icon(shell::icon("plus").size(px(12.)))
                        .label("添加")
                        .on_click(cx.listener(|v, _, w, cx| {
                            if let Some(page) = &mut v.settings {
                                let label = page
                                    .inputs
                                    .doc_extra_label
                                    .read(cx)
                                    .value()
                                    .trim()
                                    .to_owned();
                                let path = page
                                    .inputs
                                    .doc_extra_path
                                    .read(cx)
                                    .value()
                                    .trim()
                                    .to_owned();
                                if path.is_empty() {
                                    page.notice = Some(("额外目录路径不能为空。".into(), true));
                                } else {
                                    let mut idx = page.docs.layout.extra_dirs.len() + 1;
                                    let mut slug_id = format!("dir_{idx}");
                                    while page
                                        .docs
                                        .layout
                                        .extra_dirs
                                        .iter()
                                        .any(|e| e.id == slug_id)
                                    {
                                        idx += 1;
                                        slug_id = format!("dir_{idx}");
                                    }
                                    let display_label = if label.is_empty() {
                                        Path::new(&path)
                                            .file_name()
                                            .and_then(|s| s.to_str())
                                            .unwrap_or("额外目录")
                                            .to_owned()
                                    } else {
                                        label
                                    };
                                    page.docs.layout.extra_dirs.push(ExtraDocDir {
                                        id: slug_id,
                                        label: display_label,
                                        path,
                                        writable: false,
                                        visible: true,
                                        extensions: Vec::new(),
                                    });
                                    page.inputs
                                        .doc_extra_label
                                        .update(cx, |s, cx| s.set_value("", w, cx));
                                    page.inputs
                                        .doc_extra_path
                                        .update(cx, |s, cx| s.set_value("", w, cx));
                                    Self::sync_editors_from_models(page, w, cx);
                                    page.notice = None;
                                }
                            }
                            cx.notify();
                        })),
                ),
            true,
            cx,
        ));

        let script_hint = format!("默认支持 {}。", DEFAULT_SCRIPT_EXTENSIONS.join(", "));
        let script_card = card(
            "脚本文档支持",
            Some("将 SQL、Shell、Python 与配置文本作为文档索引、高亮预览并支持双链关联。"),
            None,
            cx,
        )
        .child(card_row(
            "启用脚本文档",
            "关闭后仅索引和展示 Markdown 文档。",
            Switch::new("sw-script-docs")
                .checked(page.docs.layout.enable_script_docs)
                .on_change(cx.listener(|v, on: &bool, w, cx| {
                    if let Some(page) = &mut v.settings {
                        page.docs.layout.enable_script_docs = *on;
                        Self::sync_editors_from_models(page, w, cx);
                    }
                    cx.notify();
                })),
            false,
            cx,
        ))
        .child(card_row(
            "允许的扩展名",
            script_hint,
            div()
                .w(px(260.))
                .child(Input::new(&page.inputs.doc_script_exts).small()),
            true,
            cx,
        ));

        let delivery_card = card(
            "分轨提交与交付规则",
            Some("隶属策略草稿，保存后核对生效。"),
            None,
            cx,
        )
        .child(self.policy_field_row(
            page,
            "workflow.mode",
            "研发工作流模式",
            "standard / lite / strict。",
            false,
            false,
            cx,
        ))
        .child(self.policy_field_row(
            page,
            "delivery.targets",
            "发布目标分支",
            "逗号分隔的默认目标分支短名。",
            true,
            false,
            cx,
        ))
        .child(self.policy_field_row(
            page,
            "delivery.business",
            "业务提交消息模板",
            "如 {id} {summary}。",
            false,
            false,
            cx,
        ))
        .child(self.policy_field_row(
            page,
            "delivery.test_type",
            "测试提交类别",
            "默认 test。",
            false,
            false,
            cx,
        ))
        .child(self.policy_field_row(
            page,
            "delivery.test_body",
            "测试提交说明标识",
            "默认「测试代码」。",
            false,
            false,
            cx,
        ))
        .child(self.policy_field_row(
            page,
            "delivery.tests",
            "测试文件路径匹配",
            "用于区分测试轨与业务轨。",
            true,
            false,
            cx,
        ))
        .child(self.policy_field_row(
            page,
            "delivery.private",
            "禁止提交的私有文件",
            "命中时拦截提交。",
            true,
            false,
            cx,
        ))
        .child(self.policy_field_row(
            page,
            "delivery.validation",
            "验收门禁模式",
            "both / tests / human。",
            false,
            false,
            cx,
        ))
        .child(self.policy_field_row(
            page,
            "delivery.cleanup",
            "结案后工作树处置",
            "默认 retain_or_remove。",
            false,
            true,
            cx,
        ));

        v_flex()
            .flex_1()
            .min_h_0()
            .child(scroll_column(
                "settings-doc-scroll",
                vec![
                    doc_card.into_any_element(),
                    session_card.into_any_element(),
                    dirs_card.into_any_element(),
                    script_card.into_any_element(),
                    self.scope_bar(page, cx).into_any_element(),
                    delivery_card.into_any_element(),
                ],
                cx,
            ))
            .child(self.policy_footer(cx))
    }

    /// MCP 工具开关、会话参数、能力权限上限与单仓 Git 动作白名单（全部采用规整 3 列 Checkbox 网格）。
    fn settings_mcp(&self, page: &SettingsPage, cx: &Context<Self>) -> Div {
        let layer = policy_layer(&page.policy, &page.scope_repo);
        let cur_tools: Option<BTreeSet<String>> = match layer.and_then(|l| l.get("mcp.tools")) {
            Some(Override::Set(list)) => Some(list.iter().cloned().collect()),
            Some(Override::Clear | Override::Disable) => Some(BTreeSet::new()),
            _ => None,
        };
        let cur_perms: Option<BTreeSet<String>> = match layer.and_then(|l| l.get("permissions")) {
            Some(Override::Set(list)) => Some(list.iter().cloned().collect()),
            Some(Override::Clear | Override::Disable) => Some(BTreeSet::new()),
            _ => None,
        };
        let cur_actions: Option<BTreeSet<String>> = match layer.and_then(|l| l.get("git.actions")) {
            Some(Override::Set(list)) => Some(list.iter().cloned().collect()),
            Some(Override::Clear | Override::Disable) => Some(BTreeSet::new()),
            _ => None,
        };

        let conn_card = card(
            "本机 MCP 连接与会话参数",
            Some("工作区权限只能逐层收窄，不可隐式放宽。"),
            Some(
                h_flex()
                    .gap_1p5()
                    .child(
                        Button::new("copy-mcp-tpl")
                            .xsmall()
                            .ghost()
                            .icon(shell::icon("copy").size(px(12.)))
                            .label("复制模板")
                            .on_click(cx.listener(|v, _, _, cx| {
                                let snippet = r#"{"mcpServers":{"gitspace":{"command":"/path/to/gitspace","args":["--mcp-stdio","<SESSION_ID>"],"env":{"GITSPACE_MCP_TOKEN":"<TOKEN>"}}}}"#;
                                cx.write_to_clipboard(ClipboardItem::new_string(snippet.into()));
                                if let Some(s) = &mut v.settings {
                                    s.notice = Some(("已复制 MCP 客户端接入模板，实际令牌请前往 MCP 视图复制。".into(), false));
                                    cx.notify();
                                }
                            })),
                    )
                    .child(
                        Button::new("goto-mcp-view")
                            .xsmall()
                            .outline()
                            .label("前往 MCP")
                            .on_click(cx.listener(|v, _, w, cx| v.open_mcp(w, cx))),
                    )
                    .into_any_element(),
            ),
            cx,
        )
        .child(self.policy_field_row(page, "mcp.audit_days", "审计保留天数", "本机 MCP 调用审计日志留存周期。", false, false, cx))
        .child(self.policy_field_row(page, "mcp.timeout_minutes", "会话超时（分钟）", "范围 5–480 分钟，到期自动失效。", false, false, cx))
        .child(self.policy_field_row(page, "review.snapshot_bytes", "审阅快照上限", "单次审阅快照最大字节数。", false, false, cx))
        .child(self.policy_field_row(page, "mcp.prompt", "工作区 AI 协作提示词", "随策略留痕，不超过 2048 字节。", false, true, cx));

        let tool_checks: Vec<AnyElement> = MCP_TOOLS
            .iter()
            .map(|&(t_key, t_label)| {
                let k = t_key.to_owned();
                let on = cur_tools.as_ref().is_none_or(|s| s.contains(&k));
                Checkbox::new(SharedString::from(format!("mcpt-{t_key}")))
                    .small()
                    .checked(on)
                    .label(t_label)
                    .on_change(cx.listener(move |v, checked: &bool, w, cx| {
                        let want = *checked;
                        v.mutate_policy(w, cx, |pol, scope| {
                            let l = policy_layer_mut(pol, scope);
                            let mut set: BTreeSet<String> = match l.get("mcp.tools") {
                                Some(Override::Set(list)) => list.iter().cloned().collect(),
                                Some(Override::Clear | Override::Disable) => BTreeSet::new(),
                                _ => MCP_TOOLS.iter().map(|(x, _)| (*x).to_owned()).collect(),
                            };
                            if want {
                                set.insert(k.clone());
                            } else {
                                set.remove(&k);
                            }
                            l.insert("mcp.tools".into(), Override::Set(set.into_iter().collect()));
                        });
                    }))
                    .into_any_element()
            })
            .collect();
        let tools_card = card(
            "允许调用的 MCP 工具",
            Some("仅勾选的工具对外暴露（mcp.tools）。"),
            Some(
                h_flex()
                    .gap_1()
                    .child(
                        Button::new("mcpt-all")
                            .xsmall()
                            .ghost()
                            .label("全选")
                            .on_click(cx.listener(|v, _, w, cx| {
                                v.mutate_policy(w, cx, |pol, scope| {
                                    policy_layer_mut(pol, scope).insert(
                                        "mcp.tools".into(),
                                        Override::Set(
                                            MCP_TOOLS
                                                .iter()
                                                .map(|(x, _)| (*x).to_owned())
                                                .collect(),
                                        ),
                                    );
                                });
                            })),
                    )
                    .child(
                        Button::new("mcpt-none")
                            .xsmall()
                            .ghost()
                            .label("全禁")
                            .on_click(cx.listener(|v, _, w, cx| {
                                v.mutate_policy(w, cx, |pol, scope| {
                                    policy_layer_mut(pol, scope)
                                        .insert("mcp.tools".into(), Override::Clear);
                                });
                            })),
                    )
                    .child(
                        Button::new("mcpt-reset")
                            .xsmall()
                            .ghost()
                            .label("继承")
                            .on_click(cx.listener(|v, _, w, cx| {
                                v.mutate_policy(w, cx, |pol, scope| {
                                    policy_layer_mut(pol, scope).remove("mcp.tools");
                                });
                            })),
                    )
                    .into_any_element(),
            ),
            cx,
        )
        .child(checkbox_grid(tool_checks, 3));

        let mut perms_card = card(
            "能力权限上限",
            Some("控制本层及下级允许执行的操作域（permissions）。"),
            Some(
                Button::new("reset-perms")
                    .xsmall()
                    .ghost()
                    .label("恢复继承")
                    .on_click(cx.listener(|v, _, w, cx| {
                        v.mutate_policy(w, cx, |pol, scope| {
                            policy_layer_mut(pol, scope).remove("permissions");
                        });
                    }))
                    .into_any_element(),
            ),
            cx,
        );
        for (gi, (group_name, ops)) in PERMISSION_GROUPS.iter().enumerate() {
            let checks: Vec<AnyElement> = ops
                .iter()
                .map(|&(op, label)| {
                    let k = op.key().to_owned();
                    let on = cur_perms.as_ref().is_none_or(|s| s.contains(&k));
                    Checkbox::new(SharedString::from(format!("perm-{k}")))
                        .small()
                        .checked(on)
                        .label(label)
                        .on_change(cx.listener(move |v, checked: &bool, w, cx| {
                            let want = *checked;
                            v.mutate_policy(w, cx, |pol, scope| {
                                let l = policy_layer_mut(pol, scope);
                                let mut set: BTreeSet<String> = match l.get("permissions") {
                                    Some(Override::Set(list)) => list.iter().cloned().collect(),
                                    Some(Override::Clear | Override::Disable) => BTreeSet::new(),
                                    _ => PERMISSION_GROUPS
                                        .iter()
                                        .flat_map(|(_, items)| {
                                            items.iter().map(|(o, _)| o.key().to_owned())
                                        })
                                        .collect(),
                                };
                                if want {
                                    set.insert(k.clone());
                                } else {
                                    set.remove(&k);
                                }
                                l.insert(
                                    "permissions".into(),
                                    Override::Set(set.into_iter().collect()),
                                );
                            });
                        }))
                        .into_any_element()
                })
                .collect();
            perms_card = perms_card.child(
                v_flex()
                    .when(gi > 0, |e| {
                        e.border_t_1().border_color(cx.theme().border.opacity(0.5))
                    })
                    .child(
                        div()
                            .px_4()
                            .pt_2p5()
                            .text_xs()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(cx.theme().muted_foreground)
                            .child(*group_name),
                    )
                    .child(checkbox_grid(checks, 3)),
            );
        }

        let mut git_card = card(
            "单仓 Git 动作白名单",
            Some("逐项控制主检出可发起的受控 Git 动作（git.actions）。"),
            Some(
                Button::new("reset-git-actions")
                    .xsmall()
                    .ghost()
                    .label("恢复继承")
                    .on_click(cx.listener(|v, _, w, cx| {
                        v.mutate_policy(w, cx, |pol, scope| {
                            policy_layer_mut(pol, scope).remove("git.actions");
                        });
                    }))
                    .into_any_element(),
            ),
            cx,
        );
        for (gi, (group_name, actions)) in GIT_ACTION_GROUPS.iter().enumerate() {
            let checks: Vec<AnyElement> = actions
                .iter()
                .map(|&action| {
                    let k = action.key().to_owned();
                    let on = cur_actions.as_ref().is_none_or(|s| s.contains(&k));
                    Checkbox::new(SharedString::from(format!("gact-{k}")))
                        .small()
                        .checked(on)
                        .label(action.label())
                        .on_change(cx.listener(move |v, checked: &bool, w, cx| {
                            let want = *checked;
                            v.mutate_policy(w, cx, |pol, scope| {
                                let l = policy_layer_mut(pol, scope);
                                let mut set: BTreeSet<String> = match l.get("git.actions") {
                                    Some(Override::Set(list)) => list.iter().cloned().collect(),
                                    Some(Override::Clear | Override::Disable) => BTreeSet::new(),
                                    _ => {
                                        GitAction::ALL.iter().map(|a| a.key().to_owned()).collect()
                                    }
                                };
                                if want {
                                    set.insert(k.clone());
                                } else {
                                    set.remove(&k);
                                }
                                l.insert(
                                    "git.actions".into(),
                                    Override::Set(set.into_iter().collect()),
                                );
                            });
                        }))
                        .into_any_element()
                })
                .collect();
            git_card = git_card.child(
                v_flex()
                    .when(gi > 0, |e| {
                        e.border_t_1().border_color(cx.theme().border.opacity(0.5))
                    })
                    .child(
                        div()
                            .px_4()
                            .pt_2p5()
                            .text_xs()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(cx.theme().muted_foreground)
                            .child(*group_name),
                    )
                    .child(checkbox_grid(checks, 3)),
            );
        }

        v_flex()
            .flex_1()
            .min_h_0()
            .child(scroll_column(
                "settings-mcp-scroll",
                vec![
                    self.scope_bar(page, cx).into_any_element(),
                    conn_card.into_any_element(),
                    tools_card.into_any_element(),
                    perms_card.into_any_element(),
                    git_card.into_any_element(),
                ],
                cx,
            ))
            .child(self.policy_footer(cx))
    }

    /// 运维任务、本地服务/终端与 CI/CD 流水线适配器配置。
    fn settings_automation(&self, page: &SettingsPage, cx: &Context<Self>) -> Div {
        let layer = policy_layer(&page.policy, &page.scope_repo);
        let mut jobs = vec![];
        let mut services = vec![];
        let mut pipelines = vec![];
        if let Some(l) = layer {
            for (k, v) in l {
                let text = match v {
                    Override::Set(list) => list.join(" "),
                    Override::Disable => "已禁用".into(),
                    Override::Clear => "已清空".into(),
                    Override::Use(u) => format!("实现:{u}"),
                    Override::Inherit => "继承".into(),
                };
                if k.starts_with("job.") {
                    jobs.push((k.clone(), text));
                } else if k.starts_with("service.") || k.starts_with("terminal.") {
                    services.push((k.clone(), text));
                } else if k.starts_with("pipeline.") {
                    pipelines.push((k.clone(), text));
                }
            }
        }
        let build_list_card = |title: &'static str,
                               desc: &'static str,
                               items: Vec<(String, String)>,
                               empty: &'static str,
                               tag: &'static str,
                               extra: Option<AnyElement>| {
            let mut c = card(title, Some(desc), extra, cx);
            if items.is_empty() {
                c = c.child(
                    div()
                        .px_4()
                        .py_3()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child(empty),
                );
            } else {
                let len = items.len();
                for (i, (k, val)) in items.into_iter().enumerate() {
                    let rm_key = k.clone();
                    c = c.child(card_row(
                        k,
                        val,
                        Button::new(SharedString::from(format!("rm-{tag}-{i}")))
                            .xsmall()
                            .ghost()
                            .icon(shell::icon("trash").size(px(13.)))
                            .on_click(cx.listener(move |v, _, w, cx| {
                                let k = rm_key.clone();
                                v.mutate_policy(w, cx, |pol, scope| {
                                    policy_layer_mut(pol, scope).remove(&k);
                                });
                            })),
                        i + 1 == len,
                        cx,
                    ));
                }
            }
            c
        };

        let jobs_card = build_list_card(
            "构建与检查任务（job.*）",
            "格式：<compile|check|test|package> <程序> <参数…>",
            jobs,
            "暂无任务配置，可从下方一键填入技术栈模板。",
            "job",
            Some(
                Button::new("goto-ops-view")
                    .xsmall()
                    .outline()
                    .label("前往运维")
                    .on_click(cx.listener(|v, _, w, cx| v.open_ops(w, cx)))
                    .into_any_element(),
            ),
        );
        let svc_card = build_list_card(
            "本地服务与终端（service.* / terminal.*）",
            "格式：<程序> <参数…>",
            services,
            "暂无本地服务或终端配置。",
            "svc",
            None,
        );
        let pipe_card = build_list_card(
            "CI/CD 远端流水线（pipeline.*）",
            "格式：<外置CLI> <项目名> <流水线名> <read|trigger>",
            pipelines,
            "暂无流水线适配器，可从下方一键填入模板。",
            "pipe",
            None,
        );

        let tpl_card = card("快速模板与新增", None, None, cx)
            .child(card_row(
                "构建任务模板",
                "按技术栈一键添加 compile / check / test 条目。",
                h_flex()
                    .gap_1()
                    .flex_wrap()
                    .child(
                        Button::new("tpl-rust")
                            .xsmall()
                            .outline()
                            .label("Rust")
                            .on_click(cx.listener(|v, _, w, cx| {
                                v.mutate_policy(w, cx, |pol, scope| {
                                    let l = policy_layer_mut(pol, scope);
                                    l.insert(
                                        "job.build".into(),
                                        Override::Set(
                                            ["compile", "cargo", "check"]
                                                .into_iter()
                                                .map(str::to_owned)
                                                .collect(),
                                        ),
                                    );
                                    l.insert(
                                        "job.test".into(),
                                        Override::Set(
                                            ["test", "cargo", "test"]
                                                .into_iter()
                                                .map(str::to_owned)
                                                .collect(),
                                        ),
                                    );
                                });
                            })),
                    )
                    .child(
                        Button::new("tpl-mvn")
                            .xsmall()
                            .outline()
                            .label("Maven")
                            .on_click(cx.listener(|v, _, w, cx| {
                                v.mutate_policy(w, cx, |pol, scope| {
                                    let l = policy_layer_mut(pol, scope);
                                    l.insert(
                                        "job.compile".into(),
                                        Override::Set(
                                            ["compile", "mvn", "-DskipTests", "compile"]
                                                .into_iter()
                                                .map(str::to_owned)
                                                .collect(),
                                        ),
                                    );
                                    l.insert(
                                        "job.test".into(),
                                        Override::Set(
                                            ["test", "mvn", "test"]
                                                .into_iter()
                                                .map(str::to_owned)
                                                .collect(),
                                        ),
                                    );
                                });
                            })),
                    )
                    .child(
                        Button::new("tpl-pnpm")
                            .xsmall()
                            .outline()
                            .label("pnpm")
                            .on_click(cx.listener(|v, _, w, cx| {
                                v.mutate_policy(w, cx, |pol, scope| {
                                    let l = policy_layer_mut(pol, scope);
                                    l.insert(
                                        "job.build".into(),
                                        Override::Set(
                                            ["compile", "pnpm", "build"]
                                                .into_iter()
                                                .map(str::to_owned)
                                                .collect(),
                                        ),
                                    );
                                    l.insert(
                                        "job.lint".into(),
                                        Override::Set(
                                            ["check", "pnpm", "lint"]
                                                .into_iter()
                                                .map(str::to_owned)
                                                .collect(),
                                        ),
                                    );
                                });
                            })),
                    )
                    .child(
                        Button::new("tpl-go")
                            .xsmall()
                            .outline()
                            .label("Go")
                            .on_click(cx.listener(|v, _, w, cx| {
                                v.mutate_policy(w, cx, |pol, scope| {
                                    let l = policy_layer_mut(pol, scope);
                                    l.insert(
                                        "job.build".into(),
                                        Override::Set(
                                            ["compile", "go", "build", "./..."]
                                                .into_iter()
                                                .map(str::to_owned)
                                                .collect(),
                                        ),
                                    );
                                    l.insert(
                                        "job.test".into(),
                                        Override::Set(
                                            ["test", "go", "test", "./..."]
                                                .into_iter()
                                                .map(str::to_owned)
                                                .collect(),
                                        ),
                                    );
                                });
                            })),
                    ),
                false,
                cx,
            ))
            .child(card_row(
                "CI/CD 适配器模板",
                "生成外部 CLI 占位条目，保存后替换为真实命令。",
                h_flex()
                    .gap_1()
                    .flex_wrap()
                    .child(
                        Button::new("ci-gh")
                            .xsmall()
                            .outline()
                            .label("GitHub")
                            .on_click(cx.listener(|v, _, w, cx| {
                                v.mutate_policy(w, cx, |pol, scope| {
                                    policy_layer_mut(pol, scope).insert(
                                        "pipeline.github".into(),
                                        Override::Set(
                                            ["gh-gitspace-adapter", "owner/repo", "ci.yml", "read"]
                                                .into_iter()
                                                .map(str::to_owned)
                                                .collect(),
                                        ),
                                    );
                                });
                            })),
                    )
                    .child(
                        Button::new("ci-gl")
                            .xsmall()
                            .outline()
                            .label("GitLab")
                            .on_click(cx.listener(|v, _, w, cx| {
                                v.mutate_policy(w, cx, |pol, scope| {
                                    policy_layer_mut(pol, scope).insert(
                                        "pipeline.gitlab".into(),
                                        Override::Set(
                                            [
                                                "gl-gitspace-adapter",
                                                "group/project",
                                                "main",
                                                "read",
                                            ]
                                            .into_iter()
                                            .map(str::to_owned)
                                            .collect(),
                                        ),
                                    );
                                });
                            })),
                    )
                    .child(
                        Button::new("ci-yx")
                            .xsmall()
                            .outline()
                            .label("阿里云效")
                            .on_click(cx.listener(|v, _, w, cx| {
                                v.mutate_policy(w, cx, |pol, scope| {
                                    policy_layer_mut(pol, scope).insert(
                                        "pipeline.yunxiao".into(),
                                        Override::Set(
                                            [
                                                "yx-gitspace-adapter",
                                                "project-id",
                                                "pipeline-id",
                                                "read",
                                            ]
                                            .into_iter()
                                            .map(str::to_owned)
                                            .collect(),
                                        ),
                                    );
                                });
                            })),
                    ),
                false,
                cx,
            ))
            .child(
                h_flex()
                    .px_4()
                    .py_3()
                    .gap_2()
                    .flex_wrap()
                    .child(
                        div()
                            .w(px(140.))
                            .child(Input::new(&page.inputs.auto_id).small()),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(200.))
                            .child(Input::new(&page.inputs.auto_args).small()),
                    )
                    .child(
                        Button::new("add-auto-job")
                            .small()
                            .outline()
                            .label("+ 任务")
                            .on_click(
                                cx.listener(|v, _, w, cx| v.add_automation_item("job.", w, cx)),
                            ),
                    )
                    .child(
                        Button::new("add-auto-svc")
                            .small()
                            .outline()
                            .label("+ 服务")
                            .on_click(
                                cx.listener(|v, _, w, cx| v.add_automation_item("service.", w, cx)),
                            ),
                    )
                    .child(
                        Button::new("add-auto-pipe")
                            .small()
                            .outline()
                            .label("+ 流水线")
                            .on_click(
                                cx.listener(|v, _, w, cx| {
                                    v.add_automation_item("pipeline.", w, cx)
                                }),
                            ),
                    ),
            );

        let cicd_res_card = {
            let (jobs, up_jobs, node_mb, jvm_mb, pull_def, fail_fast, dirty_pol) = self
                .ops
                .as_ref()
                .map(|o| {
                    let c = &o.cicd.config;
                    (
                        c.resources.build_jobs.clamp(1, 8),
                        c.resources.upload_jobs.clamp(1, 6),
                        c.resources.node_heap_mb,
                        c.resources.jvm_heap_mb,
                        c.pull_before_primary_build,
                        c.fail_fast,
                        c.dirty_branch_policy,
                    )
                })
                .unwrap_or((
                    1,
                    2,
                    4096,
                    2048,
                    false,
                    true,
                    gitspace_workspace::DirtyBranchPolicy::Fail,
                ));
            card(
                "CI/CD 资源与构建默认策略",
                Some("控制本机构建/上传并发上限、内存预算及主检出分支构建前是否自动拉取最新代码。"),
                Some(
                    Button::new("set-edit-cicd-res")
                        .xsmall()
                        .outline()
                        .icon(shell::icon("cpu").size(px(12.)))
                        .label("调整资源预算")
                        .on_click(cx.listener(|v, _, w, cx| {
                            if v.ops.is_some() {
                                v.edit_cicd_resources(w, cx);
                            } else {
                                v.open_ops_cicd(w, cx);
                            }
                        }))
                        .into_any_element(),
                ),
                cx,
            )
            .child(card_row(
                "当前预算快照",
                format!(
                    "构建并发 {jobs} · 上传并发 {up_jobs} · Node 堆 {}G · JVM 堆 {}G",
                    node_mb / 1024,
                    jvm_mb / 1024
                ),
                shell::badge(
                    if self.ops.is_some() {
                        "已载入"
                    } else {
                        "进入运维后生效"
                    },
                    if self.ops.is_some() {
                        shell::Tone::Success
                    } else {
                        shell::Tone::Neutral
                    },
                    cx,
                ),
                false,
                cx,
            ))
            .child(card_row(
                "主检出构建前自动拉取远端",
                "仅对干净工作区或已配置「丢弃变更继续」的目标生效。",
                Switch::new("set-cicd-pull-before-build")
                    .checked(pull_def)
                    .disabled(self.ops.is_none())
                    .on_click(cx.listener(|v, checked: &bool, _, cx| {
                        if let Some(ops) = &mut v.ops {
                            ops.cicd.config.pull_before_primary_build = *checked;
                        }
                        v.persist_cicd_config("已更新主检出构建前拉取策略", cx);
                    })),
                false,
                cx,
            ))
            .child(card_row(
                "原子整体构建（失败即全停）",
                "选中目标视为一体：任一目标失败立即中止其余在途与队列目标。",
                Switch::new("set-cicd-fail-fast")
                    .checked(fail_fast)
                    .disabled(self.ops.is_none())
                    .on_click(cx.listener(|v, checked: &bool, _, cx| {
                        if let Some(ops) = &mut v.ops {
                            ops.cicd.config.fail_fast = *checked;
                        }
                        v.persist_cicd_config("已更新原子构建策略", cx);
                    })),
                false,
                cx,
            ))
            .child(card_row(
                "构建分支未提交变更处理",
                "可全局配置直接失败、丢弃变更继续或保留按磁盘构建（单仓可覆写）。",
                {
                    let mut seg = shell::segmented_wrap(cx);
                    for (pol, id, lbl) in [
                        (
                            gitspace_workspace::DirtyBranchPolicy::Fail,
                            "set-cicd-dirty-fail",
                            "直接失败",
                        ),
                        (
                            gitspace_workspace::DirtyBranchPolicy::DiscardAndContinue,
                            "set-cicd-dirty-discard",
                            "丢弃继续",
                        ),
                        (
                            gitspace_workspace::DirtyBranchPolicy::KeepAndBuild,
                            "set-cicd-dirty-keep",
                            "保留构建",
                        ),
                    ] {
                        let enabled = self.ops.is_some();
                        seg = seg.child(
                            shell::segmented_item(id, dirty_pol == pol, cx)
                                .when(!enabled, |el| el.opacity(0.5))
                                .child(lbl)
                                .when(enabled, |el| {
                                    el.on_click(cx.listener(move |v, _, _, cx| {
                                        if let Some(ops) = &mut v.ops {
                                            ops.cicd.config.dirty_branch_policy = pol;
                                        }
                                        v.persist_cicd_config("已更新脏分支构建策略", cx);
                                    }))
                                }),
                        );
                    }
                    seg
                },
                true,
                cx,
            ))
        };

        let env_mgr_card = {
            let mut c = card(
                "部署环境与 SSH 服务器管理",
                Some("统一管理测试/正式环境连接信息、0600 外部凭据文件校验与快捷运维台入口。"),
                Some(
                    Button::new("set-env-open-cicd")
                        .xsmall()
                        .ghost()
                        .label("前往 CI/CD →")
                        .on_click(cx.listener(|v, _, w, cx| v.open_ops_cicd(w, cx)))
                        .into_any_element(),
                ),
                cx,
            );
            if let Some(ops) = &self.ops {
                let envs = &ops.cicd.config.environments;
                let total = envs.len();
                for (ei, env) in envs.iter().enumerate() {
                    let pv = ops.cicd.env_previews.get(ei).and_then(|x| x.as_ref());
                    let desc = if let Some(pv) = pv {
                        format!(
                            "{}@{}:{} · {} · {}",
                            pv.server.user.trim(),
                            pv.server.host.trim(),
                            pv.server.port,
                            pv.server.auth_mode.label(),
                            if pv.conf_is_0600 {
                                "0600"
                            } else {
                                "权限待核"
                            }
                        )
                    } else if let Some(ls) = env.deploy_script.as_deref() {
                        format!("本地脚本：{ls}")
                    } else {
                        "尚未配置服务器 SSH 或本地发布脚本".into()
                    };
                    c = c.child(card_row(
                        format!(
                            "{}{}",
                            env.name,
                            if env.production { "（正式）" } else { "" }
                        ),
                        desc,
                        h_flex()
                            .gap_1p5()
                            .child(
                                Button::new(("set-env-ops", ei))
                                    .xsmall()
                                    .ghost()
                                    .label("运维台")
                                    .disabled(pv.is_none())
                                    .on_click(cx.listener(move |v, _, _, cx| {
                                        if let Some(ops) = &mut v.ops {
                                            ops.cicd.active_env = ei;
                                        }
                                        cx.emit(WorkspaceEvent::OpenRightDrawer(
                                            spatial::DrawerKind::RemoteOps,
                                        ));
                                    })),
                            )
                            .child(
                                Button::new(("set-env-edit", ei))
                                    .xsmall()
                                    .outline()
                                    .label("编辑")
                                    .on_click(cx.listener(move |v, _, w, cx| {
                                        v.edit_cicd_env_at(ei, w, cx);
                                    })),
                            ),
                        ei + 1 == total,
                        cx,
                    ));
                }
            } else {
                c = c.child(
                    div()
                        .px_4()
                        .py_3()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child("打开一次「运维 → CI/CD」后即可在此直接编辑全部环境与服务器配置。"),
                );
            }
            c
        };

        let remote_tpl_card = {
            let tpl = self
                .ops
                .as_ref()
                .and_then(|o| o.cicd.current_env())
                .and_then(|e| e.server.as_ref())
                .map(|s| s.remote_ops.clone());
            let env_label = self
                .ops
                .as_ref()
                .and_then(|o| o.cicd.current_env())
                .map(|e| e.name.clone())
                .unwrap_or_else(|| "当前环境".into());
            let mut c = card(
                "远端运维命令模板",
                Some("查看当前环境快捷运维命令覆写（留空则自动按远端部署脚本标准子命令拼接）。"),
                Some(
                    h_flex()
                        .gap_1p5()
                        .child(
                            Button::new("set-tpl-edit-cmds")
                                .xsmall()
                                .primary()
                                .label("编辑模板")
                                .disabled(self.ops.is_none())
                                .on_click(cx.listener(|v, _, w, cx| {
                                    v.open_remote_ops_templates_dialog(w, cx);
                                })),
                        )
                        .child(
                            Button::new("set-tpl-edit-env")
                                .xsmall()
                                .outline()
                                .label("编辑环境与 SSH")
                                .disabled(self.ops.is_none())
                                .on_click(cx.listener(|v, _, w, cx| v.edit_cicd_env(w, cx))),
                        )
                        .into_any_element(),
                ),
                cx,
            );
            if let Some(tpl) = tpl {
                let rows = [
                    ("状态查询 (status_cmd)", tpl.status_cmd),
                    ("备份列表 (list_backups_cmd)", tpl.list_backups_cmd),
                    ("版本回滚 (rollback_cmd)", tpl.rollback_cmd),
                    ("服务日志 (service_logs_cmd)", tpl.service_logs_cmd),
                ];
                for (ri, (label, val)) in rows.into_iter().enumerate() {
                    c = c.child(card_row(
                        label,
                        val.filter(|s| !s.trim().is_empty())
                            .unwrap_or_else(|| format!("默认调用 {env_label} 部署脚本标准子命令")),
                        shell::badge("只读摘要", shell::Tone::Neutral, cx),
                        ri == 3,
                        cx,
                    ));
                }
            } else {
                c = c.child(
                    div()
                        .px_4()
                        .py_3()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child(
                            "当前环境尚未配置原生 SSH 服务器模板，点击「编辑环境与模板」完成配置。",
                        ),
                );
            }
            c
        };

        let stack_filter_card = card(
            "仓库命令技术栈过滤与快捷任务",
            Some("工作区级命令（如 pnpm / mvn / cargo / go）会按仓库实际探测到的清单文件自动过滤，避免后端仓显示前端命令。"),
            None,
            cx,
        )
        .child(card_row(
            "自动过滤规则",
            "按 pom.xml / package.json / Cargo.toml / go.mod 匹配；单仓显式覆写始终保留。",
            Button::new("set-open-repo-ops")
                .xsmall()
                .outline()
                .label("前往仓库命令")
                .on_click(cx.listener(|v, _, w, cx| v.open_ops(w, cx))),
            true,
            cx,
        ));

        let toolchain_card = {
            let script_count = self
                .ops
                .as_ref()
                .map(|o| o.cicd.bash_scripts.len())
                .unwrap_or(0);
            card(
                "工具链与外部部署脚本",
                Some("检查登录 Shell / mise 运行时版本，并统一管理工作区外置 Bash 部署脚本。"),
                None,
                cx,
            )
            .child(card_row(
                "工具链与 mise 环境",
                "排查 Node / Java / Maven / Rust / Python 可执行文件与版本。",
                Button::new("set-open-toolchain")
                    .xsmall()
                    .outline()
                    .icon(shell::icon("wrench").size(px(12.)))
                    .label("工具链检测")
                    .disabled(self.ops.is_none())
                    .on_click(cx.listener(|v, _, w, cx| v.open_toolchain_dialog(w, cx))),
                false,
                cx,
            ))
            .child(card_row(
                "外部 Bash 部署脚本",
                format!("当前已静态发现 {script_count} 个受控部署脚本。"),
                h_flex()
                    .gap_1p5()
                    .child(
                        Button::new("set-open-bash-scripts")
                            .xsmall()
                            .outline()
                            .icon(shell::icon("square-terminal").size(px(12.)))
                            .label("管理脚本")
                            .disabled(self.ops.is_none())
                            .on_click(cx.listener(|v, _, w, cx| {
                                v.open_bash_scripts_dialog(w, cx);
                            })),
                    )
                    .child(
                        Button::new("set-open-cicd")
                            .xsmall()
                            .primary()
                            .icon(shell::icon("rocket").size(px(12.)))
                            .label("前往运维 CI/CD")
                            .on_click(cx.listener(|v, _, w, cx| v.open_ops_cicd(w, cx))),
                    ),
                true,
                cx,
            ))
        };

        v_flex()
            .flex_1()
            .min_h_0()
            .child(scroll_column(
                "settings-auto-scroll",
                vec![
                    self.scope_bar(page, cx).into_any_element(),
                    jobs_card.into_any_element(),
                    svc_card.into_any_element(),
                    pipe_card.into_any_element(),
                    tpl_card.into_any_element(),
                    cicd_res_card.into_any_element(),
                    env_mgr_card.into_any_element(),
                    remote_tpl_card.into_any_element(),
                    stack_filter_card.into_any_element(),
                    toolchain_card.into_any_element(),
                ],
                cx,
            ))
            .child(self.policy_footer(cx))
    }

    /// 弹出当前环境「远端运维命令模板」快捷编辑弹窗，直接持久化至 `cicd-config.json`。
    fn open_remote_ops_templates_dialog(&self, w: &mut Window, cx: &mut Context<Self>) {
        let Some((env_idx, env_name, tpl)) = self.ops.as_ref().and_then(|o| {
            let idx = o.cicd.active_env;
            let e = o.cicd.config.environments.get(idx)?;
            let tpl = e
                .server
                .as_ref()
                .map(|s| s.remote_ops.clone())
                .unwrap_or_default();
            Some((idx, e.name.clone(), tpl))
        }) else {
            return;
        };
        let has_server = self
            .ops
            .as_ref()
            .and_then(|o| o.cicd.config.environments.get(env_idx))
            .is_some_and(|e| e.server.is_some());
        if !has_server {
            self.edit_cicd_env_at(env_idx, w, cx);
            return;
        }
        let status_in = cx.new(|cx| {
            InputState::new(w, cx)
                .default_value(tpl.status_cmd.unwrap_or_default())
                .placeholder("留空默认调用远端脚本 status 子命令")
        });
        let backups_in = cx.new(|cx| {
            InputState::new(w, cx)
                .default_value(tpl.list_backups_cmd.unwrap_or_default())
                .placeholder("留空默认调用远端脚本 list-backups 子命令")
        });
        let rollback_in = cx.new(|cx| {
            InputState::new(w, cx)
                .default_value(tpl.rollback_cmd.unwrap_or_default())
                .placeholder("支持 {version} 占位符；留空默认调用 rollback 子命令")
        });
        let logs_in = cx.new(|cx| {
            InputState::new(w, cx)
                .default_value(tpl.service_logs_cmd.unwrap_or_default())
                .placeholder("留空默认调用远端脚本 service logs 子命令")
        });
        let owner = cx.weak_entity();
        w.open_alert_dialog(cx, move |dialog, _, _| {
            let o_save = owner.clone();
            let (s_i, b_i, r_i, l_i) = (
                status_in.clone(),
                backups_in.clone(),
                rollback_in.clone(),
                logs_in.clone(),
            );
            let field = |label: &'static str, input: &Entity<InputState>| {
                v_flex()
                    .gap_1()
                    .child(div().text_xs().child(label))
                    .child(Input::new(input).small())
            };
            dialog
                .title(format!("编辑远端运维命令模板 · {env_name}"))
                .description("留空项将自动按环境远端部署脚本的标准子命令拼接；保存后立即生效。")
                .width(px(600.))
                .child(
                    v_flex()
                        .gap_2p5()
                        .child(field("状态查询 (status_cmd)", &status_in))
                        .child(field("备份列表 (list_backups_cmd)", &backups_in))
                        .child(field("版本回滚 (rollback_cmd)", &rollback_in))
                        .child(field("服务日志 (service_logs_cmd)", &logs_in)),
                )
                .footer(
                    DialogFooter::new()
                        .child(
                            Button::new("tpl-dlg-cancel")
                                .small()
                                .label("取消")
                                .on_click(|_, w, cx| w.close_dialog(cx)),
                        )
                        .child(
                            Button::new("tpl-dlg-save")
                                .small()
                                .primary()
                                .label("保存模板")
                                .on_click(move |_, w, cx| {
                                    let opt = |raw: &Entity<InputState>, cx: &App| {
                                        let v = raw.read(cx).value().trim().to_owned();
                                        (!v.is_empty()).then_some(v)
                                    };
                                    let next_tpl = gitspace_workspace::RemoteOpsTemplates {
                                        status_cmd: opt(&s_i, cx),
                                        list_backups_cmd: opt(&b_i, cx),
                                        rollback_cmd: opt(&r_i, cx),
                                        service_logs_cmd: opt(&l_i, cx),
                                    };
                                    w.close_dialog(cx);
                                    let _ = o_save.update(cx, |v, cx| {
                                        if let Some(ops) = &mut v.ops
                                            && let Some(env) =
                                                ops.cicd.config.environments.get_mut(env_idx)
                                            && let Some(srv) = env.server.as_mut()
                                        {
                                            srv.remote_ops = next_tpl;
                                        }
                                        v.persist_cicd_config("已保存远端运维命令模板", cx);
                                    });
                                }),
                        ),
                )
        });
    }

    /// 添加 `job.*` / `service.*` / `pipeline.*` 结构化条目并同步到 JSON 草稿。
    fn add_automation_item(
        &mut self,
        prefix: &'static str,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(page) = &self.settings else { return };
        let id = page.inputs.auto_id.read(cx).value().trim().to_owned();
        let args: Vec<String> = page
            .inputs
            .auto_args
            .read(cx)
            .value()
            .split_whitespace()
            .map(str::to_owned)
            .collect();
        if id.is_empty() || args.is_empty() {
            if let Some(s) = &mut self.settings {
                s.notice = Some(("请填写条目标识与至少一个命令参数。".into(), true));
                cx.notify();
            }
            return;
        }
        let key = format!("{prefix}{id}");
        self.mutate_policy(w, cx, |pol, scope| {
            policy_layer_mut(pol, scope).insert(key, Override::Set(args));
        });
        if let Some(s) = &mut self.settings {
            s.inputs.auto_id.update(cx, |i, cx| i.set_value("", w, cx));
            s.inputs
                .auto_args
                .update(cx, |i, cx| i.set_value("", w, cx));
        }
    }

    /// 唤起系统原生文件选择器选取第三方软件（`.app` 包或可执行文件），自动推断名称与分类并立即添加。
    fn pick_external_app(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if w.has_active_dialog(cx) {
            return;
        }
        let picker = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: true,
            multiple: false,
            prompt: Some("选取第三方软件".into()),
        });
        cx.spawn_in(w, async move |owner, cx| {
            let result = picker.await;
            let _ = cx.update(|w, cx| {
                let _ = owner.update(cx, |v, cx| match result {
                    Ok(Ok(Some(paths))) => {
                        if let Some(path) = paths.into_iter().next() {
                            let mut entry = gitspace_workspace::infer_app_from_path(&path);
                            if let Some(s) = &mut v.settings {
                                let custom_args: Vec<String> = s
                                    .inputs
                                    .app_args
                                    .read(cx)
                                    .value()
                                    .split_whitespace()
                                    .map(str::to_owned)
                                    .collect();
                                if !custom_args.is_empty() {
                                    entry.args = custom_args;
                                }
                                let added_name = entry.name.clone();
                                if let Some(pos) =
                                    s.external_apps.apps.iter().position(|a| a.id == entry.id)
                                {
                                    s.external_apps.apps[pos] = entry;
                                } else {
                                    s.external_apps.apps.push(entry);
                                }
                                s.inputs.app_args.update(cx, |i, cx| i.set_value("", w, cx));
                                v.save_external_apps_cfg(
                                    &format!("已添加第三方软件 · {added_name}"),
                                    cx,
                                );
                            }
                        }
                    }
                    Ok(Ok(None)) => {}
                    Ok(Err(e)) => {
                        if let Some(s) = &mut v.settings {
                            s.notice = Some((format!("无法选取软件 · {e}"), true));
                            cx.notify();
                        }
                    }
                    Err(_) => {}
                });
            });
        })
        .detach();
    }

    /// 保存全局第三方软件与终端偏好，立即生效并提示状态。
    fn save_external_apps_cfg(&mut self, msg: &str, cx: &mut Context<Self>) {
        let db = self.workspace_db();
        let Some(page) = &mut self.settings else {
            return;
        };
        let cfg = page.external_apps.clone();
        match db.and_then(|d| d.save_external_apps(&cfg).map_err(|e| e.to_string())) {
            Ok(()) => {
                page.notice = Some((msg.to_owned(), false));
            }
            Err(e) => {
                page.notice = Some((format!("保存外部软件配置失败 · {e}"), true));
            }
        }
        cx.notify();
    }

    /// 外部软件与终端设置视图：全局默认、自动探测与自定义软件管理、以及按仓库覆写。
    fn settings_external_apps(&self, page: &SettingsPage, cx: &Context<Self>) -> Div {
        use gitspace_workspace::{
            ExternalApp, ExternalAppKind, merge_available_apps, resolve_repo_openers,
        };
        let available = merge_available_apps(&page.external_apps);
        let terminals: Vec<&ExternalApp> = available
            .iter()
            .filter(|a| a.kind == ExternalAppKind::Terminal)
            .collect();
        let editors: Vec<&ExternalApp> = available
            .iter()
            .filter(|a| a.kind == ExternalAppKind::Editor)
            .collect();

        // 1. 全局默认打开偏好卡片
        let mut term_pills = h_flex().gap_1p5().flex_wrap().items_center();
        let def_term = page.external_apps.default_terminal.as_deref();
        for (idx, app) in terminals.iter().enumerate() {
            let active = def_term == Some(app.id.as_str()) || (def_term.is_none() && idx == 0);
            let aid = app.id.clone();
            term_pills = term_pills.child(
                Button::new(("ext-def-term", idx))
                    .xsmall()
                    .rounded(px(14.))
                    .label(app.name.clone())
                    .when(active, |b| b.primary())
                    .when(!active, |b| b.outline())
                    .on_click(cx.listener(move |v, _, _, cx| {
                        if let Some(s) = &mut v.settings {
                            s.external_apps.default_terminal = Some(aid.clone());
                        }
                        v.save_external_apps_cfg("已更新全局默认终端", cx);
                    })),
            );
        }
        let mut ed_pills = h_flex().gap_1p5().flex_wrap().items_center();
        let def_ed = page.external_apps.default_editor.as_deref();
        for (idx, app) in editors.iter().enumerate() {
            let active = def_ed == Some(app.id.as_str()) || (def_ed.is_none() && idx == 0);
            let aid = app.id.clone();
            ed_pills = ed_pills.child(
                Button::new(("ext-def-ed", idx))
                    .xsmall()
                    .rounded(px(14.))
                    .label(app.name.clone())
                    .when(active, |b| b.primary())
                    .when(!active, |b| b.outline())
                    .on_click(cx.listener(move |v, _, _, cx| {
                        if let Some(s) = &mut v.settings {
                            s.external_apps.default_editor = Some(aid.clone());
                        }
                        v.save_external_apps_cfg("已更新全局默认编辑器", cx);
                    })),
            );
        }
        let defaults_card = card(
            "全局默认打开方式",
            Some("未单独覆盖的仓库将默认继承以下选择；编辑器未指定时还会按仓库技术栈自动推荐对应 IDE。"),
            None,
            cx,
        )
        .child(card_row(
            "默认终端",
            "用于 Git、运维与需求工作树的「在终端打开」。",
            term_pills,
            false,
            cx,
        ))
        .child(card_row(
            "默认编辑器 / IDE",
            "作为未命中专项 IDE 规则时的通用回退。",
            ed_pills,
            true,
            cx,
        ));

        // 2. 已识别与自定义软件卡片
        let mut apps_card = card(
            "已识别与自定义软件",
            Some(
                "只读探测系统 /Applications 中已安装软件；可添加任意第三方终端、IDE 或自定义可执行命令（结构化传参，不拼接 shell）。",
            ),
            None,
            cx,
        );
        for (idx, app) in available.iter().enumerate() {
            let kind_badge = shell::badge(
                app.kind.label(),
                if app.kind == ExternalAppKind::Terminal {
                    shell::Tone::Warning
                } else if app.kind == ExternalAppKind::Editor {
                    shell::Tone::Primary
                } else {
                    shell::Tone::Neutral
                },
                cx,
            );
            let origin_badge = shell::badge(
                if app.custom { "自定义" } else { "已探测" },
                if app.custom {
                    shell::Tone::Success
                } else {
                    shell::Tone::Neutral
                },
                cx,
            );
            let mut right = h_flex()
                .gap_1p5()
                .items_center()
                .child(kind_badge)
                .child(origin_badge);
            if app.custom {
                let del_id = app.id.clone();
                right = right.child(
                    Button::new(("ext-del", idx))
                        .xsmall()
                        .ghost()
                        .icon(shell::icon("trash").size(px(12.)))
                        .tooltip("移除自定义软件")
                        .on_click(cx.listener(move |v, _, _, cx| {
                            if let Some(s) = &mut v.settings {
                                s.external_apps.apps.retain(|a| a.id != del_id);
                                if s.external_apps.default_terminal.as_deref()
                                    == Some(del_id.as_str())
                                {
                                    s.external_apps.default_terminal = None;
                                }
                                if s.external_apps.default_editor.as_deref()
                                    == Some(del_id.as_str())
                                {
                                    s.external_apps.default_editor = None;
                                }
                            }
                            v.save_external_apps_cfg("已移除自定义软件", cx);
                        })),
                );
            }
            apps_card = apps_card.child(card_row(
                app.name.clone(),
                app.target.clone(),
                right,
                false,
                cx,
            ));
        }
        apps_card = apps_card.child(
            h_flex()
                .w_full()
                .px_4()
                .py_3()
                .gap_2p5()
                .items_center()
                .child(
                    Button::new("ext-pick-app-btn")
                        .small()
                        .primary()
                        .icon(shell::icon("folder-open").size(px(13.)))
                        .label("选择软件…")
                        .on_click(cx.listener(|v, _, w, cx| v.pick_external_app(w, cx))),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .child(Input::new(&page.inputs.app_args).small()),
                )
                .child(
                    div()
                        .flex_shrink_0()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child("选 .app 或程序即可自动识别"),
                ),
        );

        // 3. 各仓库打开方式自动装配与单仓覆写卡片
        let mut repos_card = card(
            "各仓库打开方式覆盖",
            Some(
                "按仓库写入 policy.json 的 open.editor / open.terminal，点击底部「保存并预览」后生效。",
            ),
            None,
            cx,
        );
        if let Some(prof) = &self.session.profile
            && !prof.repositories.is_empty()
        {
            let total = prof.repositories.len();
            for (idx, repo) in prof.repositories.iter().enumerate() {
                let rel = repo.relative_path.display().to_string();
                let features = self.detected_features_for(&rel);
                let resolved =
                    resolve_repo_openers(&page.external_apps, Some(&page.policy), &rel, &features);
                let ed_name = resolved
                    .editor
                    .as_ref()
                    .map(|a| a.name.as_str())
                    .unwrap_or("未配置");
                let tm_name = resolved
                    .terminal
                    .as_ref()
                    .map(|a| a.name.as_str())
                    .unwrap_or("未配置");
                let owner = cx.weak_entity();
                let rel_ed = rel.clone();
                let ed_list = available.clone();
                let ed_btn = Button::new(("ext-repo-ed", idx))
                    .xsmall()
                    .outline()
                    .icon(shell::icon("code").size(px(12.)))
                    .label(ed_name.to_owned())
                    .dropdown_menu(move |mut menu, _, _| {
                        let o_inh = owner.clone();
                        let r_inh = rel_ed.clone();
                        menu = menu.item(PopupMenuItem::new("恢复自动装配 / 继承").on_click(
                            move |_, w, cx| {
                                let _ = o_inh.update(cx, |v, cx| {
                                    v.mutate_policy(w, cx, |pol, _| {
                                        if let Some(layer) = pol.repositories.get_mut(&r_inh) {
                                            layer.remove("open.editor");
                                        }
                                    });
                                });
                            },
                        ));
                        menu = menu.separator();
                        for app in &ed_list {
                            let (o, r, aid) = (owner.clone(), rel_ed.clone(), app.id.clone());
                            menu = menu.item(PopupMenuItem::new(app.name.clone()).on_click(
                                move |_, w, cx| {
                                    let _ = o.update(cx, |v, cx| {
                                        v.mutate_policy(w, cx, |pol, _| {
                                            pol.repositories.entry(r.clone()).or_default().insert(
                                                "open.editor".into(),
                                                Override::Set(vec![aid.clone()]),
                                            );
                                        });
                                    });
                                },
                            ));
                        }
                        menu
                    });
                let owner_t = cx.weak_entity();
                let rel_t = rel.clone();
                let tm_list = available.clone();
                let tm_btn = Button::new(("ext-repo-tm", idx))
                    .xsmall()
                    .outline()
                    .icon(shell::icon("square-terminal").size(px(12.)))
                    .label(tm_name.to_owned())
                    .dropdown_menu(move |mut menu, _, _| {
                        let o_inh = owner_t.clone();
                        let r_inh = rel_t.clone();
                        menu = menu.item(PopupMenuItem::new("恢复继承全局默认").on_click(
                            move |_, w, cx| {
                                let _ = o_inh.update(cx, |v, cx| {
                                    v.mutate_policy(w, cx, |pol, _| {
                                        if let Some(layer) = pol.repositories.get_mut(&r_inh) {
                                            layer.remove("open.terminal");
                                        }
                                    });
                                });
                            },
                        ));
                        menu = menu.separator();
                        for app in &tm_list {
                            let (o, r, aid) = (owner_t.clone(), rel_t.clone(), app.id.clone());
                            menu = menu.item(PopupMenuItem::new(app.name.clone()).on_click(
                                move |_, w, cx| {
                                    let _ = o.update(cx, |v, cx| {
                                        v.mutate_policy(w, cx, |pol, _| {
                                            pol.repositories.entry(r.clone()).or_default().insert(
                                                "open.terminal".into(),
                                                Override::Set(vec![aid.clone()]),
                                            );
                                        });
                                    });
                                },
                            ));
                        }
                        menu
                    });
                let repo_label = match self.workspace_root_path() {
                    Some(root) => super::format_repo_key_display(root, &rel),
                    None => rel.clone(),
                };
                repos_card = repos_card.child(card_row(
                    repo_label,
                    format!(
                        "编辑器来源：{} · 终端来源：{}",
                        resolved.editor_source, resolved.terminal_source
                    ),
                    h_flex()
                        .gap_1p5()
                        .items_center()
                        .child(ed_btn)
                        .child(tm_btn),
                    idx + 1 == total,
                    cx,
                ));
            }
        } else {
            repos_card = repos_card.child(
                div()
                    .px_4()
                    .py_3()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child("当前工作区暂无已登记仓库。"),
            );
        }

        v_flex()
            .flex_1()
            .min_h_0()
            .child(scroll_column(
                "settings-external-apps-scroll",
                vec![
                    defaults_card.into_any_element(),
                    apps_card.into_any_element(),
                    repos_card.into_any_element(),
                ],
                cx,
            ))
            .child(self.policy_footer(cx))
    }

    /// 快捷键分组卡片速查表。
    fn settings_shortcuts(&self, cx: &Context<Self>) -> Stateful<Div> {
        let groups: &[(&str, &[(&str, &str)])] = &[
            (
                "工作区与窗口",
                &[
                    ("⌘K", "打开全局悬浮命令中心"),
                    ("⌘0", "切换多仓空间总览卡片墙"),
                    ("⌘B", "收起或展开当前侧栏 / CI/CD 战情态"),
                    ("⌘T", "快速切换或打开工作区"),
                    ("⌘O", "选择目录登记新工作区"),
                    ("⌘W", "关闭当前工作区标签"),
                    ("⌘1–9", "按顺序切换工作区标签"),
                    ("⌃Tab / ⌘⌥→", "切换至下一个工作区"),
                    ("⌃⇧Tab / ⌘⌥←", "切换至上一个工作区"),
                    ("⌘,", "打开设置页面"),
                    ("⌘⇧L", "切换浅色 / 深色主题"),
                ],
            ),
            (
                "Git 视图",
                &[
                    ("⌘⇧K", "查找 Git 命令"),
                    ("⌘P", "定位当前变更文件"),
                    ("⌘F", "搜索提交、作者、分支或提交号"),
                    ("⌘R", "刷新当前视图与 Git 状态"),
                    ("⌘⇧D", "显示或收起详情面板"),
                    ("[ / ]", "切换上一处 / 下一处变更块"),
                    ("Space", "预览暂存或取消暂存当前文件"),
                ],
            ),
        ];
        let mut cards = Vec::new();
        for &(group, rows) in groups {
            let mut c = card(group, None, None, cx);
            let len = rows.len();
            for (i, &(keys, desc)) in rows.iter().enumerate() {
                c = c.child(
                    h_flex()
                        .w_full()
                        .py_2p5()
                        .px_4()
                        .items_center()
                        .justify_between()
                        .when(i + 1 < len, |r| {
                            r.border_b_1().border_color(cx.theme().border.opacity(0.55))
                        })
                        .child(div().text_sm().child(desc))
                        .child(shell::kbd_hint(keys, "", cx)),
                );
            }
            cards.push(c.into_any_element());
        }
        scroll_column("settings-shortcuts", cards, cx)
    }

    /// 弹出原生目录选择器绑定已有文档库目录（如 `<工作区>/knowledge`）。
    fn pick_existing_vault(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let Some(prof) = self.session.profile.clone() else {
            return;
        };
        let Ok(db) = self.workspace_db() else { return };
        let key = prof.workspace.key;
        let layout_seed = self
            .settings
            .as_ref()
            .map(|s| s.docs.layout.clone())
            .unwrap_or_default();
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("选择已有文档库目录（如 knowledge）".into()),
        });
        cx.spawn_in(w, async move |owner, cx| {
            let picked = rx.await;
            let _ = cx.update(|w, cx| {
                let _ = owner.update(cx, |v, cx| match picked {
                    Ok(Ok(Some(paths))) => {
                        let Some(path) = paths.into_iter().next() else {
                            return;
                        };
                        let display = path.display().to_string();
                        let task = cx.background_spawn(async move {
                            let vault =
                                db.bind_existing_vault(&prof.workspace, path, layout_seed)?;
                            let doc_text = db.read_documents_settings_text(key).ok();
                            Ok::<_, io::Error>((
                                vault.root().to_path_buf(),
                                vault.layout().clone(),
                                doc_text,
                            ))
                        });
                        cx.spawn_in(w, async move |owner, cx| {
                            let res = task.await;
                            let _ = cx.update(|w, cx| {
                                let _ = owner.update(cx, |v, cx| {
                                    match res {
                                        Ok((bound_path, layout, doc_text)) => {
                                            v.board = None;
                                            v.desk = None;
                                            let path_str = bound_path.display().to_string();
                                            if let Some(page) = &mut v.settings {
                                                page.docs = DocSettingsDraft {
                                                    schema_version: 1,
                                                    root: Some(path_str.clone()),
                                                    layout,
                                                };
                                                page.inputs.sync_docs(&page.docs, w, cx);
                                                if let Some(raw) = doc_text {
                                                    page.documents_editor.update(cx, |s, cx| {
                                                        s.set_value(raw, w, cx)
                                                    });
                                                }
                                                page.notice = Some((
                                                    format!("已绑定文档库 · {path_str}"),
                                                    false,
                                                ));
                                            }
                                            v.receipt = Some(format!("已绑定文档库 · {display}"));
                                        }
                                        Err(e) => {
                                            if let Some(page) = &mut v.settings {
                                                page.notice =
                                                    Some((format!("绑定文档库失败 · {e}"), true));
                                            }
                                        }
                                    }
                                    cx.notify();
                                });
                            });
                        })
                        .detach();
                    }
                    Ok(Ok(None)) => {}
                    Ok(Err(e)) => {
                        if let Some(s) = &mut v.settings {
                            s.notice = Some((format!("无法打开目录选择框 · {e}"), true));
                            cx.notify();
                        }
                    }
                    Err(_) => {}
                });
            });
        })
        .detach();
    }

    /// 弹出原生目录选择器将本地目录加入 `extra_dirs`（工作区子目录自动转为相对路径）。
    fn pick_extra_doc_dir(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let Some(ws_root) = self
            .session
            .profile
            .as_ref()
            .map(|p| p.workspace.root.path.clone())
        else {
            return;
        };
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("选择要纳入文档库的目录".into()),
        });
        cx.spawn_in(w, async move |owner, cx| {
            let picked = rx.await;
            let _ = cx.update(|w, cx| {
                let _ = owner.update(cx, |v, cx| match picked {
                    Ok(Ok(Some(paths))) => {
                        let Some(path) = paths.into_iter().next() else {
                            return;
                        };
                        let rel_or_abs = path
                            .strip_prefix(&ws_root)
                            .ok()
                            .filter(|p| !p.as_os_str().is_empty())
                            .map(|p| p.to_string_lossy().replace('\\', "/"))
                            .unwrap_or_else(|| path.display().to_string());
                        let label = path
                            .file_name()
                            .and_then(|s| s.to_str())
                            .unwrap_or("额外目录")
                            .to_owned();
                        if let Some(page) = &mut v.settings {
                            let mut n = page.docs.layout.extra_dirs.len() + 1;
                            let mut id = format!("extra_{n}");
                            while page.docs.layout.extra_dirs.iter().any(|e| e.id == id) {
                                n += 1;
                                id = format!("extra_{n}");
                            }
                            page.docs.layout.extra_dirs.push(ExtraDocDir {
                                id,
                                label: label.clone(),
                                path: rel_or_abs.clone(),
                                writable: false,
                                visible: true,
                                extensions: Vec::new(),
                            });
                            Self::sync_editors_from_models(page, w, cx);
                            page.notice = Some((
                                format!("已加入额外目录「{label}」（{rel_or_abs}），请点击「保存文档设置」生效。"),
                                false,
                            ));
                        }
                        cx.notify();
                    }
                    Ok(Ok(None)) => {}
                    Ok(Err(e)) => {
                        if let Some(s) = &mut v.settings {
                            s.notice = Some((format!("无法打开目录选择框 · {e}"), true));
                            cx.notify();
                        }
                    }
                    Err(_) => {}
                });
            });
        })
        .detach();
    }

    /// 持久化第三方 AI Agent 全局配置（Unix `0600`）。
    fn save_ai_agents_cfg(&mut self, msg: &str, cx: &mut Context<Self>) {
        let db = self.workspace_db();
        let Some(page) = &mut self.settings else {
            return;
        };
        let cfg = page.ai_agents.clone();
        match db.and_then(|d| d.save_ai_agents(&cfg).map_err(|e| e.to_string())) {
            Ok(()) => {
                page.notice = Some((msg.to_owned(), false));
            }
            Err(e) => {
                page.notice = Some((format!("保存 AI Agent 配置失败 · {e}"), true));
            }
        }
        cx.notify();
    }

    /// 通过系统文件选择器选取第三方 CLI Agent 可执行文件。
    fn pick_cli_agent(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("选择第三方 AI Agent 可执行程序".into()),
        });
        cx.spawn_in(w, async move |owner, cx| {
            let picked = rx.await;
            let _ = cx.update(|w, cx| {
                let _ = owner.update(cx, |v, cx| match picked {
                    Ok(Ok(Some(paths))) => {
                        if let Some(path) = paths.into_iter().next()
                            && let Some(s) = &mut v.settings
                        {
                            let mut entry = gitspace_workspace::infer_cli_agent_from_path(&path);
                            let custom_args: Vec<String> = s
                                .inputs
                                .ai_cli_args
                                .read(cx)
                                .value()
                                .split_whitespace()
                                .map(str::to_owned)
                                .collect();
                            if !custom_args.is_empty() {
                                entry.pass_via_stdin =
                                    !custom_args.iter().any(|a| a.contains("{prompt}"));
                                entry.args = custom_args;
                            }
                            let added_name = entry.name.clone();
                            if let Some(pos) =
                                s.ai_agents.agents.iter().position(|a| a.id == entry.id)
                            {
                                s.ai_agents.agents[pos] = entry;
                            } else {
                                s.ai_agents.agents.push(entry);
                            }
                            s.inputs
                                .ai_cli_args
                                .update(cx, |i, cx| i.set_value("", w, cx));
                            v.save_ai_agents_cfg(&format!("已添加 CLI Agent · {added_name}"), cx);
                        }
                    }
                    Ok(Ok(None)) => {}
                    Ok(Err(e)) => {
                        if let Some(s) = &mut v.settings {
                            s.notice = Some((format!("无法选取程序 · {e}"), true));
                            cx.notify();
                        }
                    }
                    Err(_) => {}
                });
            });
        })
        .detach();
    }

    /// 异步测试当前默认第三方 AI Agent 连通性。
    fn test_ai_agent(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let Some(page) = &self.settings else {
            return;
        };
        let Some(agent) = gitspace_workspace::resolve_default_agent(&page.ai_agents) else {
            if let Some(s) = &mut self.settings {
                s.notice = Some(("暂无可用 AI Agent，请先添加或选择。".into(), true));
                cx.notify();
            }
            return;
        };
        self.test_ai_agent_profile(agent, w, cx);
    }

    /// 异步测试指定第三方 AI Agent 档案的连通性与耗时。
    fn test_ai_agent_profile(
        &mut self,
        agent: gitspace_workspace::AiAgentProfile,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(page) = &mut self.settings else {
            return;
        };
        if page.ai_testing {
            return;
        }
        let cwd = self
            .session
            .profile
            .as_ref()
            .map(|p| p.workspace.root.path.clone())
            .unwrap_or_else(|| PathBuf::from("."));
        page.ai_testing = true;
        page.notice = Some((format!("正在测试「{}」连通性…", agent.name), false));
        cx.notify();

        let name = agent.name.clone();
        let task = cx.background_spawn(async move {
            let started = std::time::Instant::now();
            let reply = gitspace_workspace::invoke_ai_agent(&agent, "请仅回复 OK", &cwd)?;
            Ok::<_, io::Error>((name, reply, started.elapsed().as_millis()))
        });
        cx.spawn_in(w, async move |owner, cx| {
            let res = task.await;
            let _ = cx.update(|_, cx| {
                let _ = owner.update(cx, |v, cx| {
                    if let Some(s) = &mut v.settings {
                        s.ai_testing = false;
                        match res {
                            Ok((name, reply, ms)) => {
                                let preview: String = reply
                                    .lines()
                                    .next()
                                    .unwrap_or("OK")
                                    .chars()
                                    .take(40)
                                    .collect();
                                s.notice = Some((
                                    format!("「{name}」连通正常（{ms}ms）· 回复：{preview}"),
                                    false,
                                ));
                            }
                            Err(e) => {
                                s.notice = Some((format!("连通性测试失败 · {e}"), true));
                            }
                        }
                        cx.notify();
                    }
                });
            });
        })
        .detach();
    }

    /// 只读导入本机 Codex / Claude 配置中的 API Agent 档案并安全落盘（`0600`）。
    fn import_local_ai_agents(&mut self, cx: &mut Context<Self>) {
        let imported = gitspace_workspace::import_agents_from_local_cli_configs();
        if imported.is_empty() {
            if let Some(s) = &mut self.settings {
                s.notice = Some((
                    "未在 ~/.codex/config.toml 或 ~/.claude/settings.json 中发现可导入的 API 配置。"
                        .into(),
                    false,
                ));
                cx.notify();
            }
            return;
        }
        let count = imported.len();
        let names: Vec<String> = imported.iter().map(|a| a.name.clone()).collect();
        if let Some(s) = &mut self.settings {
            for entry in imported {
                if let Some(pos) = s.ai_agents.agents.iter().position(|a| a.id == entry.id) {
                    s.ai_agents.agents[pos] = entry;
                } else {
                    s.ai_agents.agents.push(entry);
                }
            }
        }
        self.save_ai_agents_cfg(
            &format!(
                "已导入 {count} 个本机配置（0600，未改动原文件）· {}",
                names.join(" / ")
            ),
            cx,
        );
    }

    /// 第三方 AI Agent 设置面板：默认 Agent、本机自动探测与自定义 CLI / OpenAI 兼容 API、提交说明提示词。
    fn settings_ai_agents(&self, page: &SettingsPage, cx: &Context<Self>) -> Div {
        use gitspace_workspace::{AiAgentKind, AiAgentProfile, merge_available_agents};
        let available = merge_available_agents(&page.ai_agents);
        let def_id = page.ai_agents.default_agent.as_deref();

        // 1. 默认 Agent 卡片
        let mut agent_pills = h_flex().gap_1p5().flex_wrap().items_center();
        if available.is_empty() {
            agent_pills = agent_pills.child(
                div()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child("尚未探测到可用 CLI，请在下方添加。"),
            );
        } else {
            for (idx, ag) in available.iter().enumerate() {
                let active = def_id == Some(ag.id.as_str()) || (def_id.is_none() && idx == 0);
                let aid = ag.id.clone();
                let aname = ag.name.clone();
                agent_pills = agent_pills.child(
                    Button::new(("ai-def", idx))
                        .xsmall()
                        .rounded(px(14.))
                        .label(aname.clone())
                        .when(active, |b| b.primary())
                        .when(!active, |b| b.outline())
                        .on_click(cx.listener(move |v, _, _, cx| {
                            if let Some(s) = &mut v.settings {
                                s.ai_agents.default_agent = Some(aid.clone());
                            }
                            v.save_ai_agents_cfg(&format!("已设为默认 Agent · {aname}"), cx);
                        })),
                );
            }
        }
        let defaults_card = card(
            "默认第三方 AI Agent",
            Some("Git 视图「AI 生成」提交说明等能力将优先调用此处选中的 Agent。"),
            Some(
                Button::new("ai-test-conn")
                    .xsmall()
                    .outline()
                    .disabled(page.ai_testing || available.is_empty())
                    .when(!page.ai_testing, |b| {
                        b.icon(shell::icon("check").size(px(12.)))
                    })
                    .when(page.ai_testing, |b| {
                        b.child(gpui_kit::component::spinner::Spinner::new().xsmall())
                    })
                    .label(if page.ai_testing {
                        "测试中…"
                    } else {
                        "测试连通性"
                    })
                    .on_click(cx.listener(|v, _, w, cx| v.test_ai_agent(w, cx)))
                    .into_any_element(),
            ),
            cx,
        )
        .child(card_row(
            "当前默认",
            "自动探测 claude / codex / gemini / opencode / aider。",
            agent_pills,
            true,
            cx,
        ));

        // 2. 已识别与自定义 Agent 列表 + 添加入口
        let mut list_card = card(
            "已识别与自定义 Agent",
            Some(
                "CLI 模式自动继承交互式登录 Shell 与 mise 工具链环境且不经过 shell；API 支持 OpenAI Chat / Responses 与 Anthropic Messages，本机保存强制 0600 权限且绝不回显。",
            ),
            Some(
                Button::new("ai-import-local")
                    .xsmall()
                    .outline()
                    .icon(shell::icon("download").size(px(12.)))
                    .label("导入本机配置")
                    .tooltip(
                        "只读识别 ~/.codex/config.toml 与 ~/.claude/settings.json，绝不修改原文件",
                    )
                    .on_click(cx.listener(|v, _, _, cx| v.import_local_ai_agents(cx)))
                    .into_any_element(),
            ),
            cx,
        );
        for (idx, ag) in available.iter().enumerate() {
            let desc = match ag.kind {
                AiAgentKind::Cli => {
                    if ag.args.is_empty() {
                        ag.command.clone()
                    } else {
                        format!("{} {}", ag.command, ag.args.join(" "))
                    }
                }
                AiAgentKind::OpenAiCompat
                | AiAgentKind::OpenAiResponses
                | AiAgentKind::AnthropicMessages => {
                    let key_info = if !ag.api_key_env.trim().is_empty() {
                        format!("环境变量 {}", ag.api_key_env.trim())
                    } else if !ag.api_key.trim().is_empty() {
                        "本机密钥已配置（0600）".into()
                    } else {
                        "免密钥 / 本地接口".into()
                    };
                    format!("{} · {} · {key_info}", ag.base_url, ag.model)
                }
            };
            let test_profile = ag.clone();
            let mut right = h_flex()
                .gap_1p5()
                .items_center()
                .child(shell::badge(
                    ag.kind.label(),
                    if ag.kind == AiAgentKind::Cli {
                        shell::Tone::Primary
                    } else {
                        shell::Tone::Warning
                    },
                    cx,
                ))
                .child(shell::badge(
                    if ag.custom { "自定义" } else { "已探测" },
                    if ag.custom {
                        shell::Tone::Success
                    } else {
                        shell::Tone::Neutral
                    },
                    cx,
                ))
                .child(
                    Button::new(("ai-test-one", idx))
                        .xsmall()
                        .ghost()
                        .disabled(page.ai_testing)
                        .label("测试")
                        .on_click(cx.listener(move |v, _, w, cx| {
                            v.test_ai_agent_profile(test_profile.clone(), w, cx);
                        })),
                );
            if ag.custom {
                let del_id = ag.id.clone();
                right = right.child(
                    Button::new(("ai-del", idx))
                        .xsmall()
                        .ghost()
                        .icon(shell::icon("trash").size(px(12.)))
                        .tooltip("移除自定义 Agent")
                        .on_click(cx.listener(move |v, _, _, cx| {
                            if let Some(s) = &mut v.settings {
                                s.ai_agents.agents.retain(|a| a.id != del_id);
                                if s.ai_agents.default_agent.as_deref() == Some(del_id.as_str()) {
                                    s.ai_agents.default_agent = None;
                                }
                            }
                            v.save_ai_agents_cfg("已移除自定义 Agent", cx);
                        })),
                );
            }
            list_card = list_card.child(card_row(ag.name.clone(), desc, right, false, cx));
        }

        // 添加自定义 CLI
        list_card = list_card.child(
            h_flex()
                .w_full()
                .px_4()
                .py_3()
                .gap_2()
                .items_center()
                .border_b_1()
                .border_color(cx.theme().border.opacity(0.55))
                .bg(cx.theme().muted.opacity(0.18))
                .child(
                    div()
                        .flex_1()
                        .child(Input::new(&page.inputs.ai_cli_args).small()),
                )
                .child(
                    Button::new("ai-pick-cli")
                        .small()
                        .outline()
                        .icon(shell::icon("folder-open").size(px(13.)))
                        .label("选择程序并添加 CLI Agent…")
                        .on_click(cx.listener(|v, _, w, cx| v.pick_cli_agent(w, cx))),
                ),
        );

        // 添加 HTTP API（OpenAI Chat / Responses / Anthropic Messages）
        let proto_hint = match page.ai_api_kind {
            AiAgentKind::OpenAiCompat => "OpenAI Chat · 自动拼接 /chat/completions",
            AiAgentKind::OpenAiResponses => "OpenAI Responses · 自动拼接 /responses",
            AiAgentKind::AnthropicMessages => "Anthropic Messages · 自动拼接 /v1/messages",
            AiAgentKind::Cli => "",
        };
        let mut proto_pills = h_flex().gap_1p5().items_center();
        for (pi, kind) in [
            AiAgentKind::OpenAiCompat,
            AiAgentKind::OpenAiResponses,
            AiAgentKind::AnthropicMessages,
        ]
        .into_iter()
        .enumerate()
        {
            let active = page.ai_api_kind == kind;
            proto_pills = proto_pills.child(
                Button::new(("ai-proto", pi))
                    .xsmall()
                    .rounded(px(12.))
                    .label(kind.label())
                    .when(active, |b| b.primary())
                    .when(!active, |b| b.outline())
                    .on_click(cx.listener(move |v, _, _, cx| {
                        if let Some(s) = &mut v.settings {
                            s.ai_api_kind = kind;
                            cx.notify();
                        }
                    })),
            );
        }
        list_card = list_card.child(
            v_flex()
                .w_full()
                .px_4()
                .py_3()
                .gap_2()
                .bg(cx.theme().muted.opacity(0.14))
                .child(
                    h_flex()
                        .w_full()
                        .justify_between()
                        .items_center()
                        .gap_2()
                        .child(
                            div()
                                .text_xs()
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(cx.theme().muted_foreground)
                                .child(format!("添加 API Agent（{proto_hint}）")),
                        )
                        .child(proto_pills),
                )
                .child(
                    h_flex()
                        .gap_2()
                        .child(
                            div()
                                .w(px(140.))
                                .child(Input::new(&page.inputs.ai_api_name).small()),
                        )
                        .child(
                            div()
                                .flex_1()
                                .child(Input::new(&page.inputs.ai_api_url).small()),
                        )
                        .child(
                            div()
                                .w(px(160.))
                                .child(Input::new(&page.inputs.ai_api_model).small()),
                        ),
                )
                .child(
                    h_flex()
                        .gap_2()
                        .child(
                            div()
                                .flex_1()
                                .child(Input::new(&page.inputs.ai_api_key_env).small()),
                        )
                        .child(
                            div()
                                .flex_1()
                                .child(Input::new(&page.inputs.ai_api_key_raw).small()),
                        )
                        .child(
                            Button::new("ai-add-api")
                                .small()
                                .primary()
                                .icon(shell::icon("plus").size(px(12.)))
                                .label("添加 API")
                                .on_click(cx.listener(|v, _, w, cx| {
                                    if let Some(s) = &mut v.settings {
                                        let name =
                                            s.inputs.ai_api_name.read(cx).value().trim().to_owned();
                                        let url =
                                            s.inputs.ai_api_url.read(cx).value().trim().to_owned();
                                        let model = s
                                            .inputs
                                            .ai_api_model
                                            .read(cx)
                                            .value()
                                            .trim()
                                            .to_owned();
                                        let key_env = s
                                            .inputs
                                            .ai_api_key_env
                                            .read(cx)
                                            .value()
                                            .trim()
                                            .to_owned();
                                        let key_raw = s
                                            .inputs
                                            .ai_api_key_raw
                                            .read(cx)
                                            .value()
                                            .trim()
                                            .to_owned();
                                        if name.is_empty() || url.is_empty() || model.is_empty() {
                                            s.notice = Some((
                                                "请填写 API 名称、Base URL 与模型名。".into(),
                                                true,
                                            ));
                                            cx.notify();
                                            return;
                                        }
                                        if !(url.starts_with("http://")
                                            || url.starts_with("https://"))
                                        {
                                            s.notice = Some((
                                                "Base URL 须以 http:// 或 https:// 开头。".into(),
                                                true,
                                            ));
                                            cx.notify();
                                            return;
                                        }
                                        let profile = AiAgentProfile {
                                            id: gitspace_workspace::make_agent_id(&name),
                                            name: name.clone(),
                                            kind: s.ai_api_kind,
                                            command: String::new(),
                                            args: Vec::new(),
                                            pass_via_stdin: false,
                                            base_url: url,
                                            model,
                                            api_key_env: key_env,
                                            api_key: key_raw,
                                            extra_env: std::collections::BTreeMap::new(),
                                            timeout_secs: 90,
                                            custom: true,
                                        };
                                        let id = profile.id.clone();
                                        if let Some(pos) =
                                            s.ai_agents.agents.iter().position(|a| a.id == id)
                                        {
                                            s.ai_agents.agents[pos] = profile;
                                        } else {
                                            s.ai_agents.agents.push(profile);
                                        }
                                        s.ai_agents.default_agent.get_or_insert(id);
                                        for inp in [
                                            &s.inputs.ai_api_name,
                                            &s.inputs.ai_api_url,
                                            &s.inputs.ai_api_model,
                                            &s.inputs.ai_api_key_env,
                                            &s.inputs.ai_api_key_raw,
                                        ] {
                                            inp.update(cx, |i, cx| i.set_value("", w, cx));
                                        }
                                        v.save_ai_agents_cfg(
                                            &format!("已添加 API Agent · {name}"),
                                            cx,
                                        );
                                    }
                                })),
                        ),
                ),
        );

        // 3. 提交说明提示词模板卡片
        let prompt_card = card(
            "AI 生成提交说明提示词",
            Some("调用时会自动附上当前分支名、变更文件清单与差异内容（上限 24 KiB）。"),
            Some(
                h_flex()
                    .gap_1p5()
                    .child(
                        Button::new("ai-prompt-reset")
                            .xsmall()
                            .ghost()
                            .label("恢复默认")
                            .on_click(cx.listener(|v, _, w, cx| {
                                let def = gitspace_workspace::default_commit_prompt();
                                if let Some(s) = &mut v.settings {
                                    s.ai_agents.commit_prompt = def.clone();
                                    s.inputs
                                        .ai_commit_prompt
                                        .update(cx, |t, cx| t.set_value(def, w, cx));
                                }
                                v.save_ai_agents_cfg("已恢复默认提交说明提示词", cx);
                            })),
                    )
                    .child(
                        Button::new("ai-prompt-save")
                            .xsmall()
                            .primary()
                            .label("保存提示词")
                            .on_click(cx.listener(|v, _, _, cx| {
                                if let Some(s) = &mut v.settings {
                                    let text = s
                                        .inputs
                                        .ai_commit_prompt
                                        .read(cx)
                                        .value()
                                        .trim()
                                        .to_owned();
                                    s.ai_agents.commit_prompt = if text.is_empty() {
                                        gitspace_workspace::default_commit_prompt()
                                    } else {
                                        text
                                    };
                                }
                                v.save_ai_agents_cfg("已保存提交说明提示词", cx);
                            })),
                    )
                    .into_any_element(),
            ),
            cx,
        )
        .child(
            div().p_4().child(
                Textarea::new(&page.inputs.ai_commit_prompt)
                    .h(px(120.))
                    .w_full(),
            ),
        );

        v_flex().flex_1().min_h_0().child(scroll_column(
            "settings-ai-agents-scroll",
            vec![
                defaults_card.into_any_element(),
                list_card.into_any_element(),
                prompt_card.into_any_element(),
            ],
            cx,
        ))
    }
}
