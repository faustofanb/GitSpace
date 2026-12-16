//! Native-styled persistent settings page mounted inside GitComet's Settings window (100% Chinese).
//!
//! Includes:
//! - Interactive local macOS app pickers for Default Text Editor, External Git Tool,
//!   and per-repo-kind editor overrides (`java-maven`, `pnpm-web`, `pnpm-uniapp`),
//! - Configurable Praxis requirement & worktree aggregation rules (mode, DB path, status filter,
//!   branch prefix, ID delimiter, REQ prefix, clean/unbound worktree toggles),
//! - AI Review, Branch Governance, Conditional Cleanup, and Local MCP Integration settings.

mod command_cards;
use std::path::PathBuf;

use gitcomet_extension_api::{HostedAction, HostedMenuItem, SettingsPageContext};
use gitcomet_ui_kit::TextInputChanged;
use gitcomet_ui_kit::backdrop::backdrop_diagnostics;
use gitcomet_ui_kit::components::{
    ControlActivation, ControlInteractionExt, TextInput, TextInputOptions, settings_card,
    settings_card_with_action, settings_info_row, settings_summary_row, settings_toggle_row,
};
use gitcomet_ui_kit::gpui::prelude::*;
use gitcomet_ui_kit::gpui::{
    AnyElement, AsyncApp, Bounds, ClipboardItem, Context, Entity, FontWeight, PathPromptOptions,
    Pixels, SharedString, Subscription, WeakEntity, Window, div, img, px,
};
use gitcomet_ui_kit::theme::with_alpha;
use gitcomet_ui_kit::ui_scale::UiScale;
use gitspace_plugin_api::builtin_plugins;
use gitspace_review::ReviewStore;
use gitspace_turns::TurnStore;
use gitspace_workspace::ai_agent::{
    format_agent_command_line, resolve_agent_executable, validate_agent_launch,
};
use gitspace_workspace::{
    AiAgentLaunchMode, AiAgentProfile, BackdropFit, BackdropFrost, CommandPreset,
    CommandPresetScope, CommandRunTarget, CommitMessagePreset, DefaultDiffLayout,
    DiffHighlightMode, FileListGrouping, GitSpaceSettings, LocalAppCategory, OpenTargetWindowMode,
    TaskAggregationMode, WorkspaceDefaultView, app_display_name, detect_configured_agents,
    praxis_status_label_zh,
};

use crate::design;
use crate::state::{
    GitSpaceState, apply_backdrop_from_settings, gitspace_state, notify_gitspace_changed,
    prompt_pick_backdrop_image, refresh_all_loaded_workspaces,
};

const PRAXIS_STATUS_OPTIONS: &[(&str, &str)] = &[
    ("in_progress", "开发中"),
    ("implemented", "已实现"),
    ("verifying", "验收中"),
    ("investigating", "调查中"),
    ("analyzed", "已分析"),
    ("planned", "已规划"),
    ("ready", "待开发"),
    ("captured", "已登记"),
    ("completed", "已完成"),
];

const REPO_KIND_OVERRIDES: &[(&str, &str)] = &[
    ("java-maven", "Java 后端编辑器"),
    ("pnpm-web", "Web 管理端编辑器"),
    ("pnpm-uniapp", "UniApp 编辑器"),
];

const PRESET_STACK_KINDS: &[(&str, &str)] = &[
    ("default", "通用"),
    ("java-maven", "Java / Maven"),
    ("pnpm-web", "Web 管理端"),
    ("pnpm-uniapp", "UniApp"),
    ("npm-dashboard", "可视化大屏"),
];

/// Focused top-level settings page hosted inside GitComet's Settings window.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GitSpaceSettingsSection {
    /// Aggregate workspace roots, Git path, default/backup editors, external Git & terminal apps.
    WorkspaceApps,
    /// Translucent background image, Gaussian blur, frost level & sidebar/splitter layout.
    BackdropLayout,
    /// GitSpace v2 workflow engine rules & Praxis requirement/worktree aggregation rules.
    WorkflowAggregation,
    /// AI Review diff defaults, file tree compaction, semantic diff & high-risk keywords.
    ReviewAi,
    /// Saved worktree command presets & multi-repo compound run groups.
    CommandsCompound,
    /// Pull policy, multi-customer remote filtering, protected branches & conditional cleanup.
    BranchGovernance,
    /// Modular built-in/external plugin toggles & local MCP protocol integration ledger.
    PluginsMcp,
}

/// Interactive GitSpace settings view persisted to `~/Library/Application Support/GitSpace/config.json`.
pub struct GitSpaceSettingsView {
    section: GitSpaceSettingsSection,
    context: SettingsPageContext,
    state: Entity<GitSpaceState>,
    workspace_root_input: Entity<TextInput>,
    git_bin_input: Entity<TextInput>,
    backdrop_path_input: Entity<TextInput>,
    _backdrop_path_obs: Subscription,
    praxis_db_input: Entity<TextInput>,
    agg_branch_prefix_input: Entity<TextInput>,
    agg_delimiter_input: Entity<TextInput>,
    agg_req_prefix_input: Entity<TextInput>,
    wf_req_prefix_input: Entity<TextInput>,
    wf_branch_prefix_input: Entity<TextInput>,
    wf_delimiter_input: Entity<TextInput>,
    _wf_naming_subs: [Subscription; 3],
    wf_requirement_template: Entity<TextInput>,
    wf_document_template: Entity<TextInput>,
    preset_scope: CommandPresetScope,
    preset_run_target: CommandRunTarget,
    preset_editing: Option<(CommandPresetScope, usize, CommandPreset)>,
    preset_label_input: Entity<TextInput>,
    preset_cmd_input: Entity<TextInput>,
    preset_dir_input: Entity<TextInput>,
    cleanup_prefix_input: Entity<TextInput>,
    protected_branches_input: Entity<TextInput>,
    risk_keywords_input: Entity<TextInput>,
    commit_template_input: Entity<TextInput>,
    req_doc_roots_input: Entity<TextInput>,
    req_doc_exts_input: Entity<TextInput>,
    agent_id_input: Entity<TextInput>,
    agent_name_input: Entity<TextInput>,
    agent_cmd_input: Entity<TextInput>,
    agent_args_input: Entity<TextInput>,
    agent_launch_mode: AiAgentLaunchMode,
    editing_agent_id: Option<String>,
    agent_error: Option<SharedString>,
    agent_preview: Option<SharedString>,
    _agent_input_subs: [Subscription; 4],
    cached_turn_count: usize,
    cached_ann_total: usize,
    cached_ann_open: usize,
    saved_notice: Option<SharedString>,
}

impl GitSpaceSettingsView {
    pub fn new(context: SettingsPageContext, cx: &mut Context<Self>) -> Self {
        Self::new_section(GitSpaceSettingsSection::WorkspaceApps, context, cx)
    }

    /// Seed each section's editors once; other sections' drafts are not part of a save.
    pub fn new_section(
        section: GitSpaceSettingsSection,
        context: SettingsPageContext,
        cx: &mut Context<Self>,
    ) -> Self {
        let state = gitspace_state(cx);
        let (cfg, db_path) = {
            let s = state.read(cx);
            (s.settings.clone(), s.db_path.clone())
        };

        let cached_turn_count = TurnStore::open(&db_path)
            .and_then(|s| s.total_turn_count())
            .unwrap_or(0);
        let (cached_ann_total, cached_ann_open) = ReviewStore::open(&db_path)
            .and_then(|s| s.total_annotation_count())
            .unwrap_or((0, 0));

        let mk_input = |val: String, placeholder: &'static str, cx: &mut Context<Self>| {
            cx.new(|cx| {
                let mut input = TextInput::new_inert(
                    TextInputOptions {
                        placeholder: placeholder.into(),
                        ..TextInputOptions::default()
                    },
                    cx,
                );
                if !val.is_empty() {
                    input.set_text(val, cx);
                }
                input
            })
        };

        let workspace_root_input = mk_input(
            cfg.workspace_roots
                .iter()
                .map(|p| p.to_string_lossy().into_owned())
                .collect::<Vec<_>>()
                .join(", "),
            "多个目录用逗号分隔",
            cx,
        );
        let git_bin_input = mk_input(
            cfg.git_binary.clone(),
            "留空自动检测，优先使用 Homebrew Git",
            cx,
        );
        let backdrop_path_input = mk_input(
            cfg.backdrop.image_path.clone(),
            "本地图片路径，回车应用",
            cx,
        );
        let _backdrop_path_obs = cx.observe(&backdrop_path_input, |this, input, cx| {
            let enter = input.update(cx, |i, _| i.take_enter_pressed());
            if enter {
                this.apply_backdrop_path_input(cx);
            }
        });
        let praxis_db_input = mk_input(
            cfg.aggregation_rule.praxis_db_rel_path.clone(),
            ".praxis/workspace.db",
            cx,
        );
        let agg_branch_prefix_input = mk_input(
            cfg.aggregation_rule.branch_prefix.clone(),
            "praxis/",
            cx,
        );
        let agg_delimiter_input = mk_input(
            cfg.aggregation_rule.id_delimiter.clone(),
            "__",
            cx,
        );
        let agg_req_prefix_input = mk_input(
            cfg.aggregation_rule.req_id_prefix.clone(),
            "REQ-（留空不限前缀）",
            cx,
        );
        let wf_req_prefix_input = mk_input(
            cfg.workflow_rule.req_id_prefix.clone(),
            "REQ-",
            cx,
        );
        let wf_branch_prefix_input = mk_input(
            cfg.workflow_rule.branch_prefix.clone(),
            "留空不加前缀",
            cx,
        );
        let wf_delimiter_input = mk_input(cfg.workflow_rule.slug_delimiter.clone(), "__", cx);
        let _wf_naming_subs = [&wf_req_prefix_input, &wf_branch_prefix_input, &wf_delimiter_input]
            .map(|input| cx.subscribe(input, |_, _, _: &TextInputChanged, cx| cx.notify()));
        let mk_template = |val: &str, placeholder: &'static str, cx: &mut Context<Self>| {
            cx.new(|cx| {
                let mut input = TextInput::new_inert(
                    TextInputOptions {
                        placeholder: placeholder.into(),
                        multiline: true,
                        soft_wrap: true,
                        min_lines: 3,
                        ..TextInputOptions::default()
                    },
                    cx,
                );
                input.set_scrollable(gitcomet_ui_kit::gpui::ScrollHandle::new(), 144.0, cx);
                input.set_text(val.to_owned(), cx);
                input
            })
        };
        let wf_requirement_template = mk_template(
            &cfg.workflow_rule.requirement_template,
            "新建需求时预填到说明，留空则不预填",
            cx,
        );
        let wf_document_template = mk_template(
            &cfg.workflow_rule.document_template,
            "新建知识文档时预填到正文，留空则不预填",
            cx,
        );
        let preset_label_input = mk_input(String::new(), "名称（可选）", cx);
        let preset_cmd_input = mk_input(String::new(), "命令，如 pnpm dev", cx);
        let preset_dir_input = mk_input(String::new(), "留空跟随工作树或仓库，也可填相对或绝对路径", cx);
        let cleanup_prefix_input = mk_input(cfg.cleanup_branch_prefix.clone(), "praxis/", cx);
        let protected_branches_input = mk_input(
            cfg.protected_branches.join(", "),
            "main, master, develop, local",
            cx,
        );
        let risk_keywords_input = mk_input(
            cfg.extra_risk_keywords.join(", "),
            "@Transactional, FOR UPDATE, RLock",
            cx,
        );
        let commit_template_input = mk_template(
            &cfg.commit_message_template,
            "{type}({scope}): {title} [{req_id}]",
            cx,
        );
        let req_doc_roots_input = mk_input(
            cfg.requirement_docs.search_roots.join(", "),
            ".gitspace/artifacts/{req_id}, .praxis/artifacts/{req_id}, 产出物, 生成内容, docs",
            cx,
        );
        let req_doc_exts_input = mk_input(
            cfg.requirement_docs.extensions.join(", "),
            "md, txt, sql, json, yaml, yml, html, pdf",
            cx,
        );
        let agent_id_input = mk_input(String::new(), "留空按命令生成", cx);
        let agent_name_input = mk_input(String::new(), "留空使用 ID", cx);
        let agent_cmd_input = mk_input(String::new(), "程序名或完整路径", cx);
        let agent_args_input = mk_input(String::new(), "可选，含空格的参数用引号包裹", cx);
        let _agent_input_subs = [
            &agent_id_input,
            &agent_name_input,
            &agent_cmd_input,
            &agent_args_input,
        ]
        .map(|input| {
            cx.subscribe(input, |this, _, _: &TextInputChanged, cx| {
                // Never keep a stale check result on screen after the draft changes.
                if this.agent_error.is_some() || this.agent_preview.is_some() {
                    this.agent_error = None;
                    this.agent_preview = None;
                    cx.notify();
                }
            })
        });

        Self {
            section,
            context,
            state,
            workspace_root_input,
            git_bin_input,
            backdrop_path_input,
            _backdrop_path_obs,
            praxis_db_input,
            agg_branch_prefix_input,
            agg_delimiter_input,
            agg_req_prefix_input,
            wf_req_prefix_input,
            wf_branch_prefix_input,
            wf_delimiter_input,
            _wf_naming_subs,
            wf_requirement_template,
            wf_document_template,
            preset_scope: CommandPresetScope::Stack("default".into()),
            preset_run_target: CommandRunTarget::Embedded,
            preset_editing: None,
            preset_label_input,
            preset_cmd_input,
            preset_dir_input,
            cleanup_prefix_input,
            protected_branches_input,
            risk_keywords_input,
            commit_template_input,
            req_doc_roots_input,
            req_doc_exts_input,
            agent_id_input,
            agent_name_input,
            agent_cmd_input,
            agent_args_input,
            agent_launch_mode: AiAgentLaunchMode::InteractiveTerminal,
            editing_agent_id: None,
            agent_error: None,
            agent_preview: None,
            _agent_input_subs,
            cached_turn_count,
            cached_ann_total,
            cached_ann_open,
            saved_notice: None,
        }
    }

    /// Load an existing profile, or reset the form without changing persisted settings.
    fn edit_agent(&mut self, profile: Option<&AiAgentProfile>, cx: &mut Context<Self>) {
        self.editing_agent_id = profile.map(|p| p.id.clone());
        self.agent_launch_mode = profile.map_or(AiAgentLaunchMode::InteractiveTerminal, |p| p.mode);
        self.agent_error = None;
        self.agent_preview = None;
        for (input, text) in [
            (&self.agent_id_input, profile.map(|p| &p.id)),
            (&self.agent_name_input, profile.map(|p| &p.name)),
            (&self.agent_cmd_input, profile.map(|p| &p.command)),
            (&self.agent_args_input, profile.map(|p| &p.args_template)),
        ] {
            input.update(cx, |i, cx| i.set_text(text.cloned().unwrap_or_default(), cx));
        }
        cx.notify();
    }

    /// Build the draft for both checking and saving. The original ID is the persistence key.
    fn agent_draft(&self, cx: &Context<Self>) -> Result<AiAgentProfile, String> {
        let command = self.agent_cmd_input.read(cx).text().trim().to_string();
        let name = self.agent_name_input.read(cx).text().trim().to_string();
        let args_template = self.agent_args_input.read(cx).text().trim().to_string();
        let profiles = &self.state.read(cx).settings.ai_agents;
        let (id, enabled) = if let Some(id) = &self.editing_agent_id {
            // Read the current flag, not the one at the time the form opened.
            let original = profiles.iter().find(|p| &p.id == id).ok_or("此 Agent 已删除，请重新添加")?;
            (id.clone(), original.enabled)
        } else {
            let mut id = self.agent_id_input.read(cx).text().trim().to_string();
            if id.is_empty() {
                id = command.rsplit('/').next().unwrap_or_default().trim_end_matches(".app").to_ascii_lowercase();
            }
            if id.eq_ignore_ascii_case("builtin") {
                return Err("builtin 为内置规则保留，请更换 ID".into());
            }
            if profiles.iter().any(|p| p.id == id) {
                return Err(format!("ID「{id}」已存在，请编辑已有 Agent 或更换 ID"));
            }
            (id, true)
        };
        let profile = AiAgentProfile {
            name: if name.is_empty() { id.clone() } else { name },
            id,
            command,
            args_template,
            mode: self.agent_launch_mode,
            enabled,
        };
        validate_agent_launch(&profile)?;
        if profile.id.is_empty() || profile.id.contains(char::is_control) {
            return Err("请填写有效的 Agent ID".into());
        }
        Ok(profile)
    }

    /// Persist only Agent settings changes; revert their in-memory values on write failure.
    fn update_agents(
        &mut self,
        change: impl FnOnce(&mut GitSpaceSettings),
        cx: &mut Context<Self>,
    ) -> bool {
        let result = self.state.update(cx, |s, cx| {
            let profiles = s.settings.ai_agents.clone();
            let default = s.settings.default_ai_agent_id.clone();
            let polish = s.settings.use_ai_agent_for_commit_msg;
            change(&mut s.settings);
            if let Err(error) = s.save_settings() {
                s.settings.ai_agents = profiles;
                s.settings.default_ai_agent_id = default;
                s.settings.use_ai_agent_for_commit_msg = polish;
                return Err(error);
            }
            cx.notify();
            Ok(())
        });
        self.agent_preview = None;
        self.saved_notice = None;
        self.agent_error = result.err().map(|e| format!("Agent 设置保存失败：{e}").into());
        cx.notify();
        if self.agent_error.is_some() {
            return false;
        }
        notify_gitspace_changed(cx);
        true
    }

    /// Check without running a process, or save the validated draft and reset on success only.
    fn submit_agent(&mut self, preview: bool, cx: &mut Context<Self>) {
        self.agent_preview = None;
        self.agent_error = None;
        self.saved_notice = None;
        let profile = match self.agent_draft(cx) {
            Ok(profile) => profile,
            Err(error) => {
                self.agent_error = Some(error.into());
                cx.notify();
                return;
            }
        };
        if preview {
            let resolved = resolve_agent_executable(&profile.command);
            let detection = if resolved.is_some() { "已找到" } else { "本机未找到，仍可保存" };
            let sample = if profile.mode == AiAgentLaunchMode::DesktopApp {
                format!("用 {} 打开工作树", resolved.as_deref().unwrap_or(&profile.command))
            } else {
                format_agent_command_line(&profile, std::path::Path::new("/工作树"), Some("审阅批注"))
            };
            self.agent_preview = Some(format!("{detection} · 交接示例：{sample}").into());
            cx.notify();
        } else {
            let notice = format!("已保存 Agent：{}", profile.name);
            if self.update_agents(|cfg| cfg.upsert_ai_agent(profile), cx) {
                self.edit_agent(None, cx);
                self.saved_notice = Some(notice.into());
            }
        }
    }

    fn apply_backdrop_path_input(&mut self, cx: &mut Context<Self>) {
        let raw_path = self
            .backdrop_path_input
            .read(cx)
            .text()
            .trim()
            .to_string();
        let res = self.state.update(cx, |s, cx| {
            s.settings.backdrop.image_path = raw_path.clone();
            if !raw_path.is_empty() {
                s.settings.backdrop.use_builtin_artwork = false;
                s.settings.backdrop.enabled = true;
            }
            let r = s.save_settings();
            cx.notify();
            r
        });
        let is_dark = self.context.theme.is_dark;
        apply_backdrop_from_settings(is_dark, cx);
        notify_gitspace_changed(cx);
        self.saved_notice = Some(match res {
            Ok(()) if raw_path.is_empty() => "已清空自定义背景图片路径".into(),
            Ok(()) => format!("已应用背景图片：{raw_path}").into(),
            Err(e) => format!("保存背景设置失败：{e}").into(),
        });
        cx.notify();
    }

    fn update_backdrop_live(
        &mut self,
        notice: impl Into<SharedString>,
        mutate: impl FnOnce(&mut gitspace_workspace::BackdropSettings),
        cx: &mut Context<Self>,
    ) {
        let res = self.state.update(cx, |s, cx| {
            mutate(&mut s.settings.backdrop);
            let r = s.save_settings();
            cx.notify();
            r
        });
        let is_dark = self.context.theme.is_dark;
        apply_backdrop_from_settings(is_dark, cx);
        notify_gitspace_changed(cx);
        self.saved_notice = Some(match res {
            Ok(()) => notice.into(),
            Err(e) => format!("保存背景设置失败：{e}").into(),
        });
        cx.notify();
    }

    /// Publish the edited section only after a successful save. Keep all input drafts on error.
    fn persist_fields(
        &mut self,
        settings: GitSpaceSettings,
        notice: &'static str,
        rescan: bool,
        cx: &mut Context<Self>,
    ) -> bool {
        let res = self.state.update(cx, |s, cx| {
            let previous = std::mem::replace(&mut s.settings, settings);
            let res = s.save_settings();
            if res.is_err() {
                s.settings = previous;
            } else {
                cx.notify();
            }
            res
        });
        if let Err(e) = res {
            self.saved_notice = Some(format!("保存失败：{e}").into());
            cx.notify();
            return false;
        }
        self.saved_notice = Some(notice.into());
        notify_gitspace_changed(cx);
        if rescan {
            refresh_all_loaded_workspaces(cx);
        }
        cx.notify();
        true
    }

    /// Parse list editors consistently, including punctuation entered with a Chinese IME.
    fn list_field(input: &Entity<TextInput>, cx: &Context<Self>) -> Vec<String> {
        input.read(cx).text().split([',', '，'])
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .collect()
    }

    /// Never write an old snapshot of another page's settings from hidden inputs.
    fn save_text_fields(&mut self, cx: &mut Context<Self>) {
        let mut cfg = self.state.read(cx).settings.clone();
        let (notice, rescan) = match self.section {
            GitSpaceSettingsSection::WorkspaceApps => {
                cfg.workspace_roots = Self::list_field(&self.workspace_root_input, cx)
                    .into_iter().map(PathBuf::from).collect();
                cfg.git_binary = self.git_bin_input.read(cx).text().trim().to_owned();
                ("已保存工作空间路径与 Git 路径", true)
            }
            GitSpaceSettingsSection::ReviewAi => {
                cfg.extra_risk_keywords = Self::list_field(&self.risk_keywords_input, cx);
                ("已保存风险关键字", false)
            }
            GitSpaceSettingsSection::BranchGovernance => {
                cfg.cleanup_branch_prefix = self.cleanup_prefix_input.read(cx).text().trim().to_owned();
                let protected = Self::list_field(&self.protected_branches_input, cx);
                if !protected.is_empty() {
                    cfg.protected_branches = protected;
                }
                ("已保存分支规则", false)
            }
            _ => return,
        };
        self.persist_fields(cfg, notice, rescan, cx);
    }

    /// Preserve literal newlines, indentation and the ability to disable either template.
    fn save_workflow_templates(&mut self, cx: &mut Context<Self>) {
        let mut cfg = self.state.read(cx).settings.clone();
        cfg.workflow_rule.requirement_template = self.wf_requirement_template.read(cx).text().to_owned();
        cfg.workflow_rule.document_template = self.wf_document_template.read(cx).text().to_owned();
        self.persist_fields(cfg, "已保存需求与文档模板，下次打开空白表单时生效", false, cx);
    }

    /// Apply only naming inputs to the latest rules so switches remain independent of drafts.
    fn apply_naming_draft(&self, cfg: &mut GitSpaceSettings, cx: &Context<Self>) {
        let rule = &mut cfg.workflow_rule;
        rule.req_id_prefix = self.wf_req_prefix_input.read(cx).text().trim().to_owned();
        rule.slug_delimiter = self.wf_delimiter_input.read(cx).text().trim().to_owned();
        rule.branch_prefix = self.wf_branch_prefix_input.read(cx).text().trim().to_owned();
    }

    /// Matching scanner settings follow creation defaults; custom filters and drafts stay intact.
    fn save_workflow_naming(&mut self, cx: &mut Context<Self>) {
        let mut cfg = self.state.read(cx).settings.clone();
        let previous = &self.state.read(cx).settings.workflow_rule;
        self.apply_naming_draft(&mut cfg, cx);
        let rule = &cfg.workflow_rule;
        if let Err(message) = rule.validate_naming() {
            self.saved_notice = Some(format!("保存失败：{message}").into());
            cx.notify();
            return;
        }
        let agg = &mut cfg.aggregation_rule;
        let mut updates = Vec::new();
        for (filter, input, old, new) in [
            (&mut agg.req_id_prefix, &self.agg_req_prefix_input, &previous.req_id_prefix, &rule.req_id_prefix),
            (&mut agg.branch_prefix, &self.agg_branch_prefix_input, &previous.branch_prefix, &rule.branch_prefix),
            (&mut agg.id_delimiter, &self.agg_delimiter_input, &previous.slug_delimiter, &rule.slug_delimiter),
        ] {
            if old != new && filter == old {
                filter.clone_from(new);
                if input.read(cx).text() == old {
                    updates.push((input.clone(), new.clone()));
                }
            }
        }
        let rescan = cfg.aggregation_rule != self.state.read(cx).settings.aggregation_rule;
        if self.persist_fields(cfg, "已保存需求与工作树命名规则", rescan, cx) {
            for (input, text) in updates {
                input.update(cx, |i, cx| i.set_text(text, cx));
            }
        }
    }

    /// Save scanner overrides independently of worktree creation and template settings.
    fn save_aggregation_fields(&mut self, cx: &mut Context<Self>) {
        let mut cfg = self.state.read(cx).settings.clone();
        let agg = &mut cfg.aggregation_rule;
        let path = self.praxis_db_input.read(cx).text().trim();
        agg.praxis_db_rel_path = if path.is_empty() { ".praxis/workspace.db" } else { path }.into();
        let delim = self.agg_delimiter_input.read(cx).text().trim();
        agg.id_delimiter = if delim.is_empty() { "__" } else { delim }.into();
        agg.branch_prefix = self.agg_branch_prefix_input.read(cx).text().trim().to_owned();
        agg.req_id_prefix = self.agg_req_prefix_input.read(cx).text().trim().to_owned();
        self.persist_fields(cfg, "已保存聚合规则，正在重新扫描工作空间", true, cx);
    }

    /// Search configuration affects discovery, not the new document body or its destination.
    fn save_document_search(&mut self, cx: &mut Context<Self>) {
        let mut cfg = self.state.read(cx).settings.clone();
        let roots = Self::list_field(&self.req_doc_roots_input, cx);
        let extensions: Vec<_> = Self::list_field(&self.req_doc_exts_input, cx).into_iter()
            .map(|ext| ext.trim_start_matches('.').to_ascii_lowercase())
            .filter(|ext| !ext.is_empty())
            .collect();
        if roots.is_empty() || extensions.is_empty() {
            self.saved_notice = Some("保存失败：请至少保留一个文档目录和一个扩展名".into());
            cx.notify();
            return;
        }
        cfg.requirement_docs.search_roots = roots;
        cfg.requirement_docs.extensions = extensions;
        self.persist_fields(cfg, "已保存文档检索规则", false, cx);
    }

    fn prompt_pick_app_path(
        &mut self,
        prompt_title: &'static str,
        on_pick: std::rc::Rc<dyn Fn(&mut GitSpaceState, String)>,
        cx: &mut Context<Self>,
    ) {
        let apps_dir = PathBuf::from("/Applications");
        let directory = apps_dir.is_dir().then_some(apps_dir);
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: true,
            multiple: false,
            prompt: Some(prompt_title.into()),
            directory,
        });
        cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            let Ok(Ok(Some(paths))) = rx.await else {
                return;
            };
            let Some(chosen_path) = paths.into_iter().next() else {
                return;
            };
            let chosen_str = chosen_path.to_string_lossy().to_string();
            let disp = app_display_name(&chosen_str);
            let _ = this.update(cx, |this, cx| {
                this.state.update(cx, |s, cx| {
                    on_pick(s, chosen_str.clone());
                    let _ = s.save_settings();
                    cx.notify();
                });
                notify_gitspace_changed(cx);
                this.saved_notice = Some(format!("已选择软件：{disp}（{chosen_str}）").into());
                cx.notify();
            });
        })
        .detach();
    }

    #[allow(clippy::too_many_arguments)]
    fn open_app_picker_menu(
        &mut self,
        title: &'static str,
        current_value: String,
        allow_follow_default: bool,
        allow_clear: bool,
        preferred_category: LocalAppCategory,
        bounds: Bounds<Pixels>,
        on_pick: impl Fn(&mut GitSpaceState, String) + 'static,
        cx: &mut Context<Self>,
    ) {
        let apps = self.state.read(cx).installed_apps.clone();
        let owner = cx.weak_entity();
        let on_pick: std::rc::Rc<dyn Fn(&mut GitSpaceState, String)> = std::rc::Rc::new(on_pick);
        let mut items = vec![HostedMenuItem::Header(title.into())];

        // 1. Direct native macOS file / `.app` path chooser right at the top (supports any app on disk).
        {
            let o = owner.clone();
            let cb = on_pick.clone();
            items.push(
                HostedMenuItem::action(HostedAction::new("浏览选择本机软件 / 路径…", move |cx| {
                    let cb_inner = cb.clone();
                    let _ = o.update(cx, |this, cx| {
                        this.prompt_pick_app_path(title, cb_inner, cx);
                    });
                }))
                .with_icon("icons/folder_plus.svg"),
            );
        }

        if allow_follow_default {
            let o = owner.clone();
            let cb = on_pick.clone();
            let mut entry = HostedMenuItem::action(HostedAction::new("跟随默认文本编辑器", move |cx| {
                let _ = o.update(cx, |this, cx| {
                    this.state.update(cx, |s, cx| {
                        cb(s, String::new());
                        let _ = s.save_settings();
                        cx.notify();
                    });
                    notify_gitspace_changed(cx);
                    this.saved_notice = Some("已更新仓库类型默认编辑器覆盖规则".into());
                    cx.notify();
                });
            }));
            if current_value.is_empty() {
                entry = entry.with_icon("icons/check.svg");
            }
            items.push(entry);
        } else if allow_clear {
            let o = owner.clone();
            let cb = on_pick.clone();
            let mut entry = HostedMenuItem::action(HostedAction::new("不设置（留空）", move |cx| {
                let _ = o.update(cx, |this, cx| {
                    this.state.update(cx, |s, cx| {
                        cb(s, String::new());
                        let _ = s.save_settings();
                        cx.notify();
                    });
                    notify_gitspace_changed(cx);
                    this.saved_notice = Some("已清空备选编辑器配置".into());
                    cx.notify();
                });
            }));
            if current_value.is_empty() {
                entry = entry.with_icon("icons/check.svg");
            }
            items.push(entry);
        }

        // 2. Curated recognized editors / Git tools / terminals only (never dumps unrelated system utilities).
        let primary_cat = preferred_category;
        let matching: Vec<_> = apps
            .iter()
            .filter(|a| a.category == primary_cat)
            .take(12)
            .collect();

        let cur_disp = app_display_name(&current_value);
        if !matching.is_empty() {
            items.push(HostedMenuItem::Separator);
            items.push(HostedMenuItem::Header(primary_cat.label_zh().into()));
            for app in matching {
                let path_str = app.bundle_path.to_string_lossy().to_string();
                let is_cur = current_value.eq_ignore_ascii_case(&app.name)
                    || current_value.eq_ignore_ascii_case(&path_str)
                    || (!cur_disp.is_empty() && cur_disp.eq_ignore_ascii_case(&app.name));
                let chosen_val = path_str;
                let disp = app.name.clone();
                let o = owner.clone();
                let cb = on_pick.clone();
                let mut entry = HostedMenuItem::action(HostedAction::new(disp.clone(), move |cx| {
                    let chosen = chosen_val.clone();
                    let label = disp.clone();
                    let _ = o.update(cx, |this, cx| {
                        this.state.update(cx, |s, cx| {
                            cb(s, chosen.clone());
                            let _ = s.save_settings();
                            cx.notify();
                        });
                        notify_gitspace_changed(cx);
                        this.saved_notice = Some(format!("已选择软件：{label}").into());
                        cx.notify();
                    });
                }));
                if is_cur {
                    entry = entry.with_icon("icons/check.svg");
                }
                items.push(entry);
            }
        }

        let _ = self
            .context
            .host
            .open_menu(design::anchor_below(bounds), items, cx);
    }

    /// A mode change rescans only after the new selection is persisted.
    fn open_aggregation_mode_menu(&mut self, bounds: Bounds<Pixels>, cx: &mut Context<Self>) {
        let cur = self.state.read(cx).settings.aggregation_rule.mode;
        let owner = cx.weak_entity();
        let modes = [
            TaskAggregationMode::PraxisFirst,
            TaskAggregationMode::PraxisOnly,
            TaskAggregationMode::WorktreeDir,
            TaskAggregationMode::BranchPattern,
        ];
        let mut items = vec![HostedMenuItem::Header("选择需求与工作树聚合规则".into())];
        for m in modes {
            let o = owner.clone();
            let mut entry = HostedMenuItem::action(HostedAction::new(m.label_zh(), move |cx| {
                let _ = o.update(cx, |this, cx| {
                    let mut cfg = this.state.read(cx).settings.clone();
                    cfg.aggregation_rule.mode = m;
                    this.persist_fields(cfg, "已切换聚合方式，正在重新扫描工作空间", true, cx);
                });
            }));
            if cur == m {
                entry = entry.with_icon("icons/check.svg");
            }
            items.push(entry);
        }
        let _ = self
            .context
            .host
            .open_menu(design::anchor_below(bounds), items, cx);
    }

    /// An empty selection uses the ledger's default set of active statuses.
    fn open_praxis_status_filter_menu(&mut self, bounds: Bounds<Pixels>, cx: &mut Context<Self>) {
        let cur_list = self
            .state
            .read(cx)
            .settings
            .aggregation_rule
            .praxis_include_statuses
            .clone();
        let owner = cx.weak_entity();
        let o_all = owner.clone();
        let mut items = vec![HostedMenuItem::Header("筛选参与审核的需求状态".into())];
        let mut all_entry =
            HostedMenuItem::action(HostedAction::new("全部活跃状态（自动排除已取消）", move |cx| {
                let _ = o_all.update(cx, |this, cx| {
                    let mut cfg = this.state.read(cx).settings.clone();
                    cfg.aggregation_rule.praxis_include_statuses.clear();
                    this.persist_fields(cfg, "已恢复包含全部活跃需求状态", true, cx);
                });
            }));
        if cur_list.is_empty() {
            all_entry = all_entry.with_icon("icons/check.svg");
        }
        items.push(all_entry);
        items.push(HostedMenuItem::Separator);

        for &(code, label_zh) in PRAXIS_STATUS_OPTIONS {
            let selected = cur_list.iter().any(|s| s == code);
            let o = owner.clone();
            let mut entry = HostedMenuItem::action(HostedAction::new(
                label_zh,
                move |cx| {
                    let _ = o.update(cx, |this, cx| {
                        let mut cfg = this.state.read(cx).settings.clone();
                        let list = &mut cfg.aggregation_rule.praxis_include_statuses;
                        if let Some(pos) = list.iter().position(|x| x == code) {
                            list.remove(pos);
                        } else {
                            list.push(code.to_string());
                        }
                        this.persist_fields(cfg, "已更新需求状态过滤", true, cx);
                    });
                },
            ));
            if selected {
                entry = entry.with_icon("icons/check.svg");
            }
            items.push(entry);
        }

        let _ = self
            .context
            .host
            .open_menu(design::anchor_below(bounds), items, cx);
    }
}

impl Render for GitSpaceSettingsView {
    /// Render the selected section and its last save outcome.
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = self.context.theme;
        let scale = UiScale::current(cx);
        let (cfg, db_path) = {
            let s = self.state.read(cx);
            (s.settings.clone(), s.db_path.clone())
        };

        let field_row = |label: &'static str, input: Entity<TextInput>| {
            div()
                .px_2()
                .py_1()
                .flex()
                .flex_col()
                .gap(px(4.0))
                .child(
                    div()
                        .text_size(theme.ui_text(12.0))
                        .text_color(theme.colors.foreground.secondary)
                        .child(label),
                )
                .child(input)
        };

        let picker_row = |label: &'static str, sub: Option<&'static str>, trigger: AnyElement| {
            let mut left = div()
                .flex_1()
                .min_w_0()
                .flex()
                .flex_col()
                .gap(px(1.5))
                .child(
                    div()
                        .text_size(theme.ui_text(12.5))
                        .text_color(theme.colors.foreground.primary)
                        .child(label),
                );
            if let Some(desc) = sub {
                left = left.child(
                    div()
                        .text_size(theme.ui_text(11.0))
                        .text_color(theme.colors.foreground.secondary)
                        .child(desc),
                );
            }
            div()
                .px_2()
                .py(px(6.0))
                .flex()
                .items_center()
                .justify_between()
                .gap_3()
                .child(left)
                .child(trigger)
        };

        let ws_root_hint = cfg
            .workspace_roots
            .first()
            .map(|p| p.display().to_string())
            .unwrap_or_else(|| "/path/to/your/workspaces".to_string());
        let mcp_json = format!(
            "{{\n  \"mcpServers\": {{\n    \"gitspace\": {{\n      \"command\": \"/path/to/GitSpace/scripts/run-mcp.sh\",\n      \"env\": {{\n        \"GITSPACE_WORKSPACE_ROOT\": \"{ws_root_hint}\",\n        \"GITSPACE_DB_PATH\": \"{}\"\n      }}\n    }}\n  }}\n}}",
            db_path.display()
        );

        let mut root = div()
            .id(format!("gitspace_settings_page_{:?}", self.section))
            .w_full()
            .flex()
            .flex_col()
            .gap_3()
            .text_size(theme.ui_text(13.0))
            .text_color(theme.colors.foreground.primary);

        if let Some(ref notice) = self.saved_notice {
            let status = if notice.starts_with("保存失败") {
                theme.colors.status.danger
            } else {
                theme.colors.status.success
            };
            root = root.child(
                div()
                    .px_3()
                    .py_2()
                    .rounded(px(8.0))
                    .bg(status.background)
                    .text_size(theme.ui_text(12.0))
                    .text_color(status.foreground)
                    .child(notice.clone()),
            );
        }

        let section = self.section;

        // 1. Workspace & Local Software Pickers (Editor + Git Tool + Per-Repo-Kind Overrides).
        if section == GitSpaceSettingsSection::WorkspaceApps {
        let save_btn = design::compact_action(
            "gs_cfg_save",
            Some("icons/check.svg"),
            "保存路径",
            true,
            false,
            false,
            None,
            theme,
            cx,
            |this, _, _, cx| this.save_text_fields(cx),
        );
        let cur_editor = cfg.external_editor_app.clone();
        let cur_editor_disp = app_display_name(&cur_editor);
        let cur_editor_for_menu = cur_editor.clone();
        let editor_controls = div()
            .flex()
            .items_center()
            .gap(px(4.0))
            .child(design::dropdown_trigger(
                "gs_pick_default_editor",
                Some("icons/code.svg"),
                if cur_editor_disp.is_empty() {
                    "选择默认编辑器".to_string()
                } else {
                    cur_editor_disp.clone()
                },
                None,
                false,
                if cur_editor.is_empty() {
                    "选择编辑器或指定路径".to_string()
                } else {
                    format!("当前：{cur_editor}")
                },
                theme,
                cx,
                move |this, _, bounds, _, cx| {
                    this.open_app_picker_menu(
                        "选择默认文本编辑器",
                        cur_editor_for_menu.clone(),
                        false,
                        false,
                        LocalAppCategory::Editor,
                        bounds,
                        |s, chosen| s.settings.external_editor_app = chosen,
                        cx,
                    );
                },
            ))
            .child(design::icon_toolbar_btn(
                "gs_browse_default_editor",
                "icons/folder_plus.svg",
                "选择 .app 或可执行文件",
                false,
                theme,
                cx,
                |this, _, _, cx| {
                    this.prompt_pick_app_path(
                        "选择默认文本编辑器",
                        std::rc::Rc::new(|s, chosen| s.settings.external_editor_app = chosen),
                        cx,
                    );
                },
            ));

        let cur_backup = cfg.backup_editor_app.clone();
        let cur_backup_disp = app_display_name(&cur_backup);
        let cur_backup_for_menu = cur_backup.clone();
        let backup_controls = div()
            .flex()
            .items_center()
            .gap(px(4.0))
            .child(design::dropdown_trigger(
                "gs_pick_backup_editor",
                Some("icons/code.svg"),
                if cur_backup_disp.is_empty() {
                    "未设置".to_string()
                } else {
                    cur_backup_disp
                },
                None,
                false,
                if cur_backup.is_empty() {
                    "选择备选编辑器".to_string()
                } else {
                    format!("当前：{cur_backup}")
                },
                theme,
                cx,
                move |this, _, bounds, _, cx| {
                    this.open_app_picker_menu(
                        "选择备选编辑器 / IDE",
                        cur_backup_for_menu.clone(),
                        false,
                        true,
                        LocalAppCategory::Editor,
                        bounds,
                        |s, chosen| s.settings.backup_editor_app = chosen,
                        cx,
                    );
                },
            ))
            .child(design::icon_toolbar_btn(
                "gs_browse_backup_editor",
                "icons/folder_plus.svg",
                "选择备选编辑器路径",
                false,
                theme,
                cx,
                |this, _, _, cx| {
                    this.prompt_pick_app_path(
                        "选择备选编辑器 / IDE",
                        std::rc::Rc::new(|s, chosen| s.settings.backup_editor_app = chosen),
                        cx,
                    );
                },
            ));

        let cur_git_app = cfg.external_git_app.clone();
        let cur_git_disp = app_display_name(&cur_git_app);
        let cur_git_app_for_menu = cur_git_app.clone();
        let git_app_controls = div()
            .flex()
            .items_center()
            .gap(px(4.0))
            .child(design::dropdown_trigger(
                "gs_pick_git_app",
                Some("icons/git_branch.svg"),
                if cur_git_disp.is_empty() {
                    "Fork".to_string()
                } else {
                    cur_git_disp
                },
                None,
                false,
                if cur_git_app.is_empty() {
                    "选择外部 Git 客户端".to_string()
                } else {
                    format!("当前：{cur_git_app}")
                },
                theme,
                cx,
                move |this, _, bounds, _, cx| {
                    this.open_app_picker_menu(
                        "选择外部 Git 客户端",
                        cur_git_app_for_menu.clone(),
                        false,
                        false,
                        LocalAppCategory::GitTool,
                        bounds,
                        |s, chosen| s.settings.external_git_app = chosen,
                        cx,
                    );
                },
            ))
            .child(design::icon_toolbar_btn(
                "gs_browse_git_app",
                "icons/folder_plus.svg",
                "选择 Git 客户端路径",
                false,
                theme,
                cx,
                |this, _, _, cx| {
                    this.prompt_pick_app_path(
                        "选择外部 Git 客户端",
                        std::rc::Rc::new(|s, chosen| s.settings.external_git_app = chosen),
                        cx,
                    );
                },
            ));

        let cur_term_app = cfg.external_terminal_app.clone();
        let cur_term_disp = app_display_name(&cur_term_app);
        let cur_term_for_menu = cur_term_app.clone();
        let term_app_controls = div()
            .flex()
            .items_center()
            .gap(px(4.0))
            .child(design::dropdown_trigger(
                "gs_pick_term_app",
                Some("icons/terminal.svg"),
                if cur_term_disp.is_empty() {
                    "Terminal".to_string()
                } else {
                    cur_term_disp
                },
                None,
                false,
                if cur_term_app.is_empty() {
                    "选择外部终端".to_string()
                } else {
                    format!("当前：{cur_term_app}")
                },
                theme,
                cx,
                move |this, _, bounds, _, cx| {
                    this.open_app_picker_menu(
                        "选择外部终端软件",
                        cur_term_for_menu.clone(),
                        false,
                        false,
                        LocalAppCategory::Terminal,
                        bounds,
                        |s, chosen| s.settings.external_terminal_app = chosen,
                        cx,
                    );
                },
            ))
            .child(design::icon_toolbar_btn(
                "gs_browse_term_app",
                "icons/folder_plus.svg",
                "选择终端路径",
                false,
                theme,
                cx,
                |this, _, _, cx| {
                    this.prompt_pick_app_path(
                        "选择外部终端软件",
                        std::rc::Rc::new(|s, chosen| s.settings.external_terminal_app = chosen),
                        cx,
                    );
                },
            ));

        let mut ws_card = settings_card_with_action(
            "gs_sec_workspace",
            "工作区与应用",
            save_btn,
            theme,
        )
        .child(picker_row(
            "默认编辑器",
            Some("用于打开文件和工作树"),
            editor_controls.into_any_element(),
        ))
        .child(picker_row(
            "备选编辑器",
            Some("从右键菜单打开，如 IntelliJ IDEA"),
            backup_controls.into_any_element(),
        ))
        .child(picker_row(
            "Git 客户端",
            Some("在外部应用中查看仓库或变基"),
            git_app_controls.into_any_element(),
        ))
        .child(picker_row(
            "外部终端",
            Some("不影响内置终端"),
            term_app_controls.into_any_element(),
        ));

        for (k_idx, &(kind_key, kind_label)) in REPO_KIND_OVERRIDES.iter().enumerate() {
            let current_override = cfg
                .repo_kind_editors
                .get(kind_key)
                .cloned()
                .unwrap_or_default();
            let display_val = if current_override.is_empty() {
                format!(
                    "跟随默认（{}）",
                    if cur_editor_disp.is_empty() {
                        "未设置"
                    } else {
                        cur_editor_disp.as_str()
                    }
                )
            } else {
                app_display_name(&current_override)
            };
            let kind_owned = kind_key.to_string();
            let kind_browse = kind_key.to_string();
            let override_controls = div()
                .flex()
                .items_center()
                .gap(px(4.0))
                .child(design::dropdown_trigger(
                    format!("gs_pick_kind_{k_idx}"),
                    Some("icons/open_external.svg"),
                    display_val,
                    None,
                    false,
                    "为这类仓库指定编辑器",
                    theme,
                    cx,
                    move |this, _, bounds, _, cx| {
                        let k = kind_owned.clone();
                        this.open_app_picker_menu(
                            "按仓库类型指定打开软件",
                            current_override.clone(),
                            true,
                            false,
                            LocalAppCategory::Editor,
                            bounds,
                            move |s, chosen| {
                                if chosen.is_empty() {
                                    s.settings.repo_kind_editors.remove(&k);
                                } else {
                                    s.settings.repo_kind_editors.insert(k.clone(), chosen);
                                }
                            },
                            cx,
                        );
                    },
                ))
                .child(design::icon_toolbar_btn(
                    format!("gs_browse_kind_{k_idx}"),
                    "icons/folder_plus.svg",
                    "选择编辑器路径",
                    false,
                    theme,
                    cx,
                    move |this, _, _, cx| {
                        let k = kind_browse.clone();
                        this.prompt_pick_app_path(
                            "按仓库类型选择本机软件",
                            std::rc::Rc::new(move |s, chosen| {
                                if chosen.is_empty() {
                                    s.settings.repo_kind_editors.remove(&k);
                                } else {
                                    s.settings.repo_kind_editors.insert(k.clone(), chosen);
                                }
                            }),
                            cx,
                        );
                    },
                ));
            ws_card = ws_card.child(picker_row(
                kind_label,
                None,
                override_controls.into_any_element(),
            ));
        }

        ws_card = ws_card
            .child(field_row(
                "工作区父目录（自动扫描子目录）",
                self.workspace_root_input.clone(),
            ))
            .child(field_row(
                "Git 可执行文件路径",
                self.git_bin_input.clone(),
            ));
        root = root.child(ws_card);

        // 1.1. Window & Multi-Workspace Tab Open Policy Card.
        let win_tab_card = settings_card("gs_sec_window_tabs", "窗口与标签页", theme)
            .child(
                settings_summary_row(
                    "cfg_repo_open_win",
                    "仓库与工作树打开方式",
                    cfg.repo_open_window_mode.label_zh(),
                    false,
                    theme,
                    scale,
                )
                .on_activate(
                    false,
                    ControlActivation::Action,
                    cx.listener(|this, _, _, cx| {
                        let next = this.state.update(cx, |s, cx| {
                            s.settings.repo_open_window_mode =
                                s.settings.repo_open_window_mode.toggle();
                            let _ = s.save_settings();
                            cx.notify();
                            s.settings.repo_open_window_mode
                        });
                        notify_gitspace_changed(cx);
                        this.saved_notice =
                            Some(format!("新打开仓库策略：{}", next.label_zh()).into());
                        cx.notify();
                    }),
                ),
            )
            .child(
                settings_summary_row(
                    "cfg_ws_open_win",
                    "工作区打开方式",
                    match cfg.workspace_open_window_mode {
                        OpenTargetWindowMode::CurrentWindowTab => "当前窗口并排标签页（推荐）",
                        OpenTargetWindowMode::NewWindow => "独立新窗口打开",
                    },
                    false,
                    theme,
                    scale,
                )
                .on_activate(
                    false,
                    ControlActivation::Action,
                    cx.listener(|this, _, _, cx| {
                        let next = this.state.update(cx, |s, cx| {
                            s.settings.workspace_open_window_mode =
                                s.settings.workspace_open_window_mode.toggle();
                            let _ = s.save_settings();
                            cx.notify();
                            s.settings.workspace_open_window_mode
                        });
                        notify_gitspace_changed(cx);
                        this.saved_notice =
                            Some(format!("工作区打开策略：{}", next.label_zh()).into());
                        cx.notify();
                    }),
                ),
            )
            .child(
                settings_toggle_row(
                    "cfg_ws_root_tab_label",
                    "用根目录名作为工作区标签",
                    cfg.workspace_tab_use_root_label,
                    theme,
                    scale,
                )
                .on_activate(
                    false,
                    ControlActivation::Action,
                    cx.listener(|this, _, _, cx| {
                        this.state.update(cx, |s, cx| {
                            s.settings.workspace_tab_use_root_label =
                                !s.settings.workspace_tab_use_root_label;
                            let _ = s.save_settings();
                            cx.notify();
                        });
                        notify_gitspace_changed(cx);
                    }),
                ),
            )
            .child(
                settings_summary_row(
                    "cfg_ws_default_view",
                    "工作区默认视图",
                    cfg.workspace_default_view.label_zh(),
                    false,
                    theme,
                    scale,
                )
                .on_activate(
                    false,
                    ControlActivation::Action,
                    cx.listener(|this, _, _, cx| {
                        let next = this.state.update(cx, |s, cx| {
                            s.settings.workspace_default_view =
                                match s.settings.workspace_default_view {
                                    WorkspaceDefaultView::AiReview => {
                                        WorkspaceDefaultView::WorkspaceHub
                                    }
                                    WorkspaceDefaultView::WorkspaceHub => {
                                        WorkspaceDefaultView::AiWorkspace
                                    }
                                    WorkspaceDefaultView::AiWorkspace => {
                                        WorkspaceDefaultView::AiReview
                                    }
                                };
                            let _ = s.save_settings();
                            cx.notify();
                            s.settings.workspace_default_view
                        });
                        this.saved_notice =
                            Some(format!("工作区默认落点视图：{}", next.label_zh()).into());
                        cx.notify();
                    }),
                ),
            );
        root = root.child(win_tab_card);
        }

        // 1.2. Translucent Background Image & Frosted Surface Appearance Card.
        if section == GitSpaceSettingsSection::BackdropLayout {
        let bd = cfg.backdrop.clone();
        let bd_diag = backdrop_diagnostics(cx);
        let bd_opacity_pct = bd.opacity_percent();
        let bd_blur_rounded = bd.clamped_blur_px().round() as u32;
        let opaque_canvas = with_alpha(theme.colors.surface.canvas, 1.0);
        let preview_veil_alpha = (1.0 - bd.clamped_opacity()).clamp(0.15, 0.95);
        let preview_card_bg = with_alpha(
            theme.colors.surface.raised,
            match bd.frost {
                BackdropFrost::Clear => 0.58,
                BackdropFrost::Balanced => 0.74,
                BackdropFrost::Soft => 0.88,
            },
        );
        let mut preview_box = div()
            .relative()
            .w(px(168.0))
            .h(px(98.0))
            .flex_shrink_0()
            .rounded(px(8.0))
            .overflow_hidden()
            .border_1()
            .border_color(theme.colors.stroke.default)
            .bg(opaque_canvas);
        if let Some(preview_img) = bd_diag.preview_image.clone() {
            preview_box = preview_box
                .child(
                    img(preview_img)
                        .absolute()
                        .top_0()
                        .left_0()
                        .size_full()
                        .object_fit(bd_diag.fit.to_object_fit()),
                )
                .child(
                    div()
                        .absolute()
                        .top_0()
                        .left_0()
                        .size_full()
                        .bg(with_alpha(
                            opaque_canvas,
                            if bd.enabled { preview_veil_alpha } else { 0.82 },
                        )),
                );
        } else {
            preview_box = preview_box.child(
                div()
                    .size_full()
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_size(theme.ui_text(10.5))
                    .text_color(theme.colors.foreground.secondary)
                    .child("未选择背景图片"),
            );
        }
        preview_box = preview_box.child(
            div()
                .absolute()
                .bottom(px(6.0))
                .left(px(6.0))
                .right(px(6.0))
                .px(px(7.0))
                .py(px(4.0))
                .rounded(px(5.0))
                .border_1()
                .border_color(theme.colors.stroke.subtle)
                .bg(preview_card_bg)
                .flex()
                .items_center()
                .justify_between()
                .child(
                    div()
                        .text_size(theme.ui_text(10.0))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(theme.colors.foreground.emphasis)
                        .child("GitSpace · 代码审阅"),
                )
                .child(
                    div()
                        .text_size(theme.ui_text(9.5))
                        .text_color(theme.colors.accent.foreground)
                        .child(if bd.enabled {
                            format!("{bd_opacity_pct}%")
                        } else {
                            "未启用".to_string()
                        }),
                ),
        );

        let bd_status_line = if let Some(ref err) = bd_diag.error {
            div()
                .text_size(theme.ui_text(11.0))
                .text_color(theme.colors.status.danger.foreground)
                .child(err.clone())
        } else if bd_diag.loading {
            div()
                .text_size(theme.ui_text(11.0))
                .text_color(theme.colors.accent.foreground)
                .child("正在处理背景图…")
        } else if bd_diag.active {
            let dims_str = bd_diag
                .dimensions
                .map(|(w, h)| format!("{w}×{h}"))
                .unwrap_or_else(|| "已就绪".to_string());
            let src_label = if bd.resolved_image_path().is_some() {
                "本地图片"
            } else {
                "内置柔光壁纸"
            };
            div()
                .text_size(theme.ui_text(11.0))
                .text_color(theme.colors.status.success.foreground)
                .child(format!(
                    "已生效 · {src_label}（{dims_str}）· 可见度 {bd_opacity_pct}% · 模糊 {bd_blur_rounded}px · {}",
                    bd.frost.label_zh()
                ))
        } else {
            div()
                .text_size(theme.ui_text(11.0))
                .text_color(theme.colors.foreground.secondary)
                .child("开启后在主窗口显示背景图。")
        };

        let mut opacity_row = div()
            .flex()
            .items_center()
            .gap(px(4.0))
            .flex_wrap()
            .child(design::compact_action(
                "gs_bd_op_dec",
                None,
                "−5%",
                false,
                false,
                bd_opacity_pct <= 5,
                Some("降低背景图片可见度 5%".into()),
                theme,
                cx,
                |this, _, _, cx| {
                    this.update_backdrop_live(
                        "已降低背景可见度",
                        |b| b.opacity = (b.clamped_opacity() - 0.05).clamp(0.05, 0.85),
                        cx,
                    );
                },
            ))
            .child(
                div()
                    .px(px(7.0))
                    .py(px(3.0))
                    .rounded(px(5.0))
                    .border_1()
                    .border_color(theme.colors.stroke.subtle)
                    .bg(theme.colors.surface.panel)
                    .text_size(theme.ui_text(11.5))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme.colors.foreground.emphasis)
                    .child(format!("{bd_opacity_pct}%")),
            )
            .child(design::compact_action(
                "gs_bd_op_inc",
                None,
                "+5%",
                false,
                false,
                bd_opacity_pct >= 85,
                Some("提高背景图片可见度 5%".into()),
                theme,
                cx,
                |this, _, _, cx| {
                    this.update_backdrop_live(
                        "已提高背景可见度",
                        |b| b.opacity = (b.clamped_opacity() + 0.05).clamp(0.05, 0.85),
                        cx,
                    );
                },
            ));
        for &(pct, label) in &[
            (12u32, "12% 轻柔"),
            (22u32, "22% 推荐"),
            (35u32, "35% 鲜明"),
            (50u32, "50% 沉浸"),
            (70u32, "70% 通透"),
        ] {
            let active_preset = bd_opacity_pct.abs_diff(pct) <= 2;
            opacity_row = opacity_row.child(design::compact_action(
                format!("gs_bd_op_{pct}"),
                None,
                label,
                false,
                active_preset,
                false,
                None,
                theme,
                cx,
                move |this, _, _, cx| {
                    this.update_backdrop_live(
                        format!("背景可见度已设为 {pct}%"),
                        move |b| b.opacity = (pct as f32) / 100.0,
                        cx,
                    );
                },
            ));
        }

        let mut blur_row = div().flex().items_center().gap(px(4.0)).flex_wrap();
        for &(sigma, label) in &[
            (0u32, "0px 原图"),
            (4u32, "4px 轻模糊"),
            (10u32, "10px 磨砂"),
            (18u32, "18px 柔光"),
        ] {
            let active_blur = bd_blur_rounded.abs_diff(sigma) <= 1;
            blur_row = blur_row.child(design::compact_action(
                format!("gs_bd_blur_{sigma}"),
                None,
                label,
                false,
                active_blur,
                false,
                None,
                theme,
                cx,
                move |this, _, _, cx| {
                    this.update_backdrop_live(
                        format!("背景高斯模糊已设为 {sigma}px"),
                        move |b| b.blur_px = sigma as f32,
                        cx,
                    );
                },
            ));
        }

        let mut fit_row = div().flex().items_center().gap(px(4.0)).flex_wrap();
        for (idx, fit) in [BackdropFit::Cover, BackdropFit::Contain, BackdropFit::Fill]
            .into_iter()
            .enumerate()
        {
            fit_row = fit_row.child(design::compact_action(
                format!("gs_bd_fit_{idx}"),
                None,
                fit.label_zh(),
                false,
                bd.fit == fit,
                false,
                None,
                theme,
                cx,
                move |this, _, _, cx| {
                    this.update_backdrop_live(
                        format!("图片填充模式已切换为：{}", fit.label_zh()),
                        move |b| b.fit = fit,
                        cx,
                    );
                },
            ));
        }

        let mut frost_row = div().flex().items_center().gap(px(4.0)).flex_wrap();
        for (idx, frost) in [
            BackdropFrost::Clear,
            BackdropFrost::Balanced,
            BackdropFrost::Soft,
        ]
        .into_iter()
        .enumerate()
        {
            frost_row = frost_row.child(design::compact_action(
                format!("gs_bd_frost_{idx}"),
                None,
                frost.label_zh(),
                false,
                bd.frost == frost,
                false,
                None,
                theme,
                cx,
                move |this, _, _, cx| {
                    this.update_backdrop_live(
                        format!("面板磨砂深度已切换为：{}", frost.label_zh()),
                        move |b| b.frost = frost,
                        cx,
                    );
                },
            ));
        }

        let backdrop_card = settings_card("gs_sec_backdrop", "背景与磨砂", theme)
            .child(
                settings_toggle_row(
                    "cfg_backdrop_enabled",
                    "显示背景图",
                    bd.enabled,
                    theme,
                    scale,
                )
                .on_activate(
                    false,
                    ControlActivation::Action,
                    cx.listener(|this, _, _, cx| {
                        let next_enabled = !this.state.read(cx).settings.backdrop.enabled;
                        this.update_backdrop_live(
                            if next_enabled {
                                "已开启透明背景图片"
                            } else {
                                "已关闭透明背景图片"
                            },
                            |b| {
                                b.enabled = next_enabled;
                                if b.enabled && !b.has_source() {
                                    b.use_builtin_artwork = true;
                                }
                            },
                            cx,
                        );
                    }),
                ),
            )
            .child(
                div()
                    .px_2()
                    .py_2()
                    .flex()
                    .items_start()
                    .gap_3()
                    .child(preview_box)
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap(px(7.0))
                            .child(bd_status_line)
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(6.0))
                                    .flex_wrap()
                                    .child(design::compact_action(
                                        "gs_bd_pick_file",
                                        Some("icons/folder_plus.svg"),
                                        "选择本地图片…",
                                        true,
                                        false,
                                        false,
                                        Some("从访达选择 PNG / JPG / WebP / GIF 等图片文件".into()),
                                        theme,
                                        cx,
                                        |_this, _, _, cx| {
                                            let view_weak = cx.weak_entity();
                                            prompt_pick_backdrop_image(None, cx, move |picked, cx| {
                                                let Some(path_str) = picked else {
                                                    return;
                                                };
                                                let _ = view_weak.update(cx, |this, cx| {
                                                    this.backdrop_path_input.update(cx, |i, cx| {
                                                        i.set_text(path_str.clone(), cx);
                                                    });
                                                    this.saved_notice = Some(
                                                        format!("已选择并应用背景图片：{path_str}")
                                                            .into(),
                                                    );
                                                    cx.notify();
                                                });
                                            });
                                        },
                                    ))
                                    .child(design::compact_action(
                                        "gs_bd_use_builtin",
                                        Some("icons/palette.svg"),
                                        "内置柔光壁纸",
                                        false,
                                        bd.use_builtin_artwork && bd.resolved_image_path().is_none(),
                                        false,
                                        Some("使用随浅色/深色主题自动切换的内置柔光壁纸".into()),
                                        theme,
                                        cx,
                                        |this, _, _, cx| {
                                            this.backdrop_path_input
                                                .update(cx, |i, cx| i.set_text("", cx));
                                            this.update_backdrop_live(
                                                "已切换为内置柔光壁纸",
                                                |b| {
                                                    b.image_path.clear();
                                                    b.use_builtin_artwork = true;
                                                    b.enabled = true;
                                                },
                                                cx,
                                            );
                                        },
                                    ))
                                    .child(design::compact_action(
                                        "gs_bd_apply_path",
                                        Some("icons/check.svg"),
                                        "应用路径",
                                        false,
                                        false,
                                        false,
                                        Some("应用下方输入框中的图片路径".into()),
                                        theme,
                                        cx,
                                        |this, _, _, cx| {
                                            this.apply_backdrop_path_input(cx);
                                        },
                                    ))
                                    .child(design::compact_action(
                                        "gs_bd_clear",
                                        Some("icons/trash.svg"),
                                        "清除",
                                        false,
                                        false,
                                        !bd.has_source() && !bd.enabled,
                                        Some("清除背景图片并恢复纯色主题".into()),
                                        theme,
                                        cx,
                                        |this, _, _, cx| {
                                            this.backdrop_path_input
                                                .update(cx, |i, cx| i.set_text("", cx));
                                            this.update_backdrop_live(
                                                "已清除背景图片并恢复默认纯色外观",
                                                |b| {
                                                    b.enabled = false;
                                                    b.image_path.clear();
                                                    b.use_builtin_artwork = false;
                                                },
                                                cx,
                                            );
                                        },
                                    )),
                            )
                            .child(self.backdrop_path_input.clone()),
                    ),
            )
            .child(
                div()
                    .w_full()
                    .px_2()
                    .py(px(7.0))
                    .flex()
                    .flex_col()
                    .gap(px(6.0))
                    .border_b_1()
                    .border_color(theme.colors.stroke.subtle)
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(2.0))
                            .child(
                                div()
                                    .text_size(theme.ui_text(12.5))
                                    .text_color(theme.colors.foreground.primary)
                                    .child("背景可见度"),
                            )
                            .child(
                                div()
                                    .text_size(theme.ui_text(11.0))
                                    .text_color(theme.colors.foreground.secondary)
                                    .child("建议 15%～35%，数值越大越清晰。"),
                            ),
                    )
                    .child(opacity_row),
            )
            .child(picker_row(
                "高斯模糊",
                Some("细节较多的图片建议设为 4～10 px"),
                blur_row.into_any_element(),
            ))
            .child(picker_row(
                "图片填充",
                Some("铺满会裁剪，适应会保留全图"),
                fit_row.into_any_element(),
            ))
            .child(picker_row(
                "磨砂强度",
                Some("应用于侧栏、卡片和差异高亮"),
                frost_row.into_any_element(),
            ));
        root = root.child(backdrop_card);
        }

        if section == GitSpaceSettingsSection::CommandsCompound {
            root = root.child(self.preset_card(&cfg, cx)).child(self.compound_card(&cfg, cx));
        }

        // Templates and names are drafts. Switches apply immediately, without submitting drafts.
        if section == GitSpaceSettingsSection::WorkflowAggregation {
        let hint = |text: &'static str| {
            div().px_2().py_1().text_size(theme.ui_text(12.0))
                .text_color(theme.colors.foreground.secondary).child(text)
        };
        let compact_field = |label: &'static str, input: &Entity<TextInput>| {
            div().px_2().py_1().flex().items_center().gap_2()
                .child(div().w(scale.px(100.0)).flex_shrink_0().text_size(theme.ui_text(12.5)).child(label))
                .child(div().flex_1().min_w_0().child(input.clone()))
        };
        let template_save = design::compact_action(
            "gs_wf_templates_save", Some("icons/check.svg"), "保存模板", true, false, false,
            None, theme, cx, |this, _, _, cx| this.save_workflow_templates(cx),
        );
        let mut templates = settings_card_with_action(
            "gs_sec_wf_templates", "新建模板", template_save, theme,
        )
        .child(hint("打开空白表单时原样填入，不覆盖草稿。清空并保存即可停用。"));
        for (id, title, sample, input) in [
            ("req", "需求模板 · 说明", "背景：\n\n范围：\n\n验收标准：\n- ", &self.wf_requirement_template),
            ("doc", "文档模板 · 知识库正文", "# 标题\n\n## 背景\n\n## 方案\n\n## 验证记录\n", &self.wf_document_template),
        ] {
            let sample_input = input.clone();
            let clear_input = input.clone();
            let actions = div().flex().items_center().gap_1()
                .child(design::compact_action(
                    format!("gs_wf_{id}_example"), None, "填入示例", false, false, false,
                    Some("仅填入空白模板，不会覆盖编辑内容".into()), theme, cx,
                    move |this, _, _, cx| {
                        if sample_input.read(cx).text().trim().is_empty() {
                            sample_input.update(cx, |i, cx| i.set_text(sample, cx));
                            this.saved_notice = Some("已填入示例，保存模板后生效".into());
                        } else {
                            this.saved_notice = Some("模板已有内容。如需使用示例，请先清空。".into());
                        }
                        cx.notify();
                    },
                ))
                .child(design::compact_action(
                    format!("gs_wf_{id}_clear"), None, "清空", false, false, false,
                    Some("清空编辑内容，保存后停用此模板".into()), theme, cx,
                    move |this, _, _, cx| {
                        clear_input.update(cx, |i, cx| i.set_text("", cx));
                        this.saved_notice = Some("已清空编辑内容，保存模板后生效".into());
                        cx.notify();
                    },
                ));
            templates = templates
                .child(picker_row(title, None, actions.into_any_element()))
                .child(div().px_2().pb_1().w_full().flex_shrink_0().child(input.clone()));
        }
        root = root.child(templates);

        let wf_save_btn = design::compact_action(
            "gs_wf_cfg_save",
            Some("icons/check.svg"),
            "保存命名",
            true,
            false,
            false,
            None,
            theme,
            cx,
            |this, _, _, cx| this.save_workflow_naming(cx),
        );
        let mut draft = cfg.clone();
        self.apply_naming_draft(&mut draft, cx);
        let naming = &draft.workflow_rule;
        let mut preview = div().px_2().py_1().text_size(theme.ui_text(12.0));
        preview = match naming.validate_naming() {
            Ok(()) => preview.text_color(theme.colors.accent.foreground).child(format!(
                "分支示例：{}{}20260101-001{}订单查询",
                naming.branch_prefix, naming.req_id_prefix, naming.slug_delimiter,
            )),
            Err(message) => preview.text_color(theme.colors.status.danger.foreground).child(message),
        };
        let wf_rule = &cfg.workflow_rule;
        let v2_card = settings_card_with_action(
            "gs_sec_v2_workflow",
            "需求与工作树命名",
            wf_save_btn,
            theme,
        )
        .child(compact_field("需求编号前缀", &self.wf_req_prefix_input))
        .child(compact_field("简称分隔符", &self.wf_delimiter_input))
        .child(compact_field("分支前缀", &self.wf_branch_prefix_input))
        .child(preview)
        .child(hint("编号按日期递增。与原命名一致的聚合字段将同步更新，不重命名已有工作树。"));
        root = root.child(v2_card);
        let flow_card = settings_card("gs_sec_wf_flow", "需求流程", theme)
        .child(
            settings_toggle_row(
                "cfg_wf_autosync",
                "创建工作树前同步上游模板分支",
                wf_rule.auto_sync_template_before_create,
                theme,
                scale,
            )
            .on_activate(
                false,
                ControlActivation::Action,
                cx.listener(|this, _, _, cx| {
                    let mut cfg = this.state.read(cx).settings.clone();
                    let flag = &mut cfg.workflow_rule.auto_sync_template_before_create;
                    *flag = !*flag;
                    this.persist_fields(cfg, "已更新模板分支同步设置", false, cx);
                }),
            ),
        )
        .child(
            settings_toggle_row(
                "cfg_wf_setup",
                "创建工作树后执行仓库初始化命令",
                wf_rule.auto_run_setup_commands,
                theme,
                scale,
            )
            .on_activate(
                false,
                ControlActivation::Action,
                cx.listener(|this, _, _, cx| {
                    let mut cfg = this.state.read(cx).settings.clone();
                    let flag = &mut cfg.workflow_rule.auto_run_setup_commands;
                    *flag = !*flag;
                    this.persist_fields(cfg, "已更新工作树初始化设置", false, cx);
                }),
            ),
        )
        .child(
            settings_toggle_row(
                "cfg_wf_merge_praxis",
                "需求列表合并只读历史账本",
                wf_rule.merge_legacy_praxis_records,
                theme,
                scale,
            )
            .on_activate(
                false,
                ControlActivation::Action,
                cx.listener(|this, _, _, cx| {
                    let mut cfg = this.state.read(cx).settings.clone();
                    let flag = &mut cfg.workflow_rule.merge_legacy_praxis_records;
                    *flag = !*flag;
                    this.persist_fields(cfg, "已更新历史需求设置", false, cx);
                }),
            ),
        );
        root = root.child(flow_card);

        // 2. Workflow Requirement & Worktree Aggregation Rules + Optional External Ledger Adapter.
        let agg = &cfg.aggregation_rule;
        let status_summary = if agg.praxis_include_statuses.is_empty() {
            "全部活跃（排除已取消）".to_string()
        } else {
            agg.praxis_include_statuses
                .iter()
                .map(|s| praxis_status_label_zh(s))
                .collect::<Vec<_>>()
                .join("、")
        };
        let agg_mode_picker = design::dropdown_trigger(
            "gs_pick_agg_mode",
            Some("icons/git_worktree.svg"),
            agg.mode.label_zh(),
            None,
            true,
            "选择跨仓工作树如何关联到需求项",
            theme,
            cx,
            |this, _, bounds, _, cx| this.open_aggregation_mode_menu(bounds, cx),
        );
        let agg_status_picker = design::dropdown_trigger(
            "gs_pick_praxis_status",
            Some("icons/list_groups.svg"),
            status_summary,
            None,
            false,
            "选择哪些状态的需求项显示在审阅列表中",
            theme,
            cx,
            |this, _, bounds, _, cx| this.open_praxis_status_filter_menu(bounds, cx),
        );

        let agg_save = design::compact_action(
            "gs_agg_save", Some("icons/check.svg"), "保存聚合", true, false, false,
            None, theme, cx, |this, _, _, cx| this.save_aggregation_fields(cx),
        );
        let agg_card = settings_card_with_action("gs_sec_aggregation", "需求聚合", agg_save, theme)
            .child(picker_row(
                "聚合方式",
                None,
                agg_mode_picker.into_any_element(),
            ))
            .child(picker_row(
                "纳入审阅的需求状态",
                Some("仅账本模式生效"),
                agg_status_picker.into_any_element(),
            ))
            .child(
                settings_toggle_row(
                    "cfg_agg_clean",
                    "包含没有未提交改动的工作树",
                    agg.include_clean_worktrees,
                    theme,
                    scale,
                )
                .on_activate(
                    false,
                    ControlActivation::Action,
                    cx.listener(|this, _, _, cx| {
                        let mut cfg = this.state.read(cx).settings.clone();
                        let flag = &mut cfg.aggregation_rule.include_clean_worktrees;
                        *flag = !*flag;
                        this.persist_fields(cfg, "已更新工作树过滤", true, cx);
                    }),
                ),
            )
            .child(
                settings_toggle_row(
                    "cfg_agg_unbound",
                    "包含未在账本中登记的工作树",
                    agg.include_unbound_worktrees,
                    theme,
                    scale,
                )
                .on_activate(
                    false,
                    ControlActivation::Action,
                    cx.listener(|this, _, _, cx| {
                        let mut cfg = this.state.read(cx).settings.clone();
                        let flag = &mut cfg.aggregation_rule.include_unbound_worktrees;
                        *flag = !*flag;
                        this.persist_fields(cfg, "已更新未登记工作树过滤", true, cx);
                    }),
                ),
            )
            .child(compact_field("历史账本路径", &self.praxis_db_input))
            .child(compact_field("分支前缀", &self.agg_branch_prefix_input))
            .child(compact_field("简称分隔符", &self.agg_delimiter_input))
            .child(compact_field("编号前缀过滤", &self.agg_req_prefix_input))
            .child(hint("账本路径相对于工作空间。编号前缀留空时不过滤需求。"));
        root = root.child(agg_card);

        // 2.5. Requirement Associated Documents Discovery & Preview Card.
        let req_doc_cfg = &cfg.requirement_docs;
        let docs_save_btn = design::compact_action(
            "gs_req_docs_save",
            Some("icons/check.svg"),
            "保存检索",
            true,
            false,
            false,
            None,
            theme,
            cx,
            |this, _, _, cx| this.save_document_search(cx),
        );
        let req_docs_card = settings_card_with_action(
            "gs_sec_req_docs",
            "需求关联文档",
            docs_save_btn,
            theme,
        )
        .child(
            settings_toggle_row(
                "cfg_req_docs_enabled",
                "自动检索并预览需求关联文档",
                req_doc_cfg.enabled,
                theme,
                scale,
            )
            .on_activate(
                false,
                ControlActivation::Action,
                cx.listener(|this, _, _, cx| {
                    let mut cfg = this.state.read(cx).settings.clone();
                    cfg.requirement_docs.enabled = !cfg.requirement_docs.enabled;
                    this.persist_fields(cfg, "已更新关联文档检索设置", false, cx);
                }),
            ),
        )
        .child(
            settings_toggle_row(
                "cfg_req_docs_scan_wt",
                "同时检索关联工作树内的文档",
                req_doc_cfg.include_worktree_docs,
                theme,
                scale,
            )
            .on_activate(
                false,
                ControlActivation::Action,
                cx.listener(|this, _, _, cx| {
                    let mut cfg = this.state.read(cx).settings.clone();
                    let flag = &mut cfg.requirement_docs.include_worktree_docs;
                    *flag = !*flag;
                    this.persist_fields(cfg, "已更新工作树文档检索设置", false, cx);
                }),
            ),
        )
        .child(compact_field("检索目录", &self.req_doc_roots_input))
        .child(compact_field("文档扩展名", &self.req_doc_exts_input))
        .child(hint("多项用逗号分隔。检索目录中的 {req_id} 会替换为需求编号。"));
        root = root.child(req_docs_card);
        }

        // 3. AI Review preferences.
        if section == GitSpaceSettingsSection::ReviewAi {
        let rev_save_btn = design::compact_action(
            "gs_rev_cfg_save",
            Some("icons/check.svg"),
            "保存关键字",
            true,
            false,
            false,
            None,
            theme,
            cx,
            |this, _, _, cx| this.save_text_fields(cx),
        );
        let review_card = settings_card_with_action(
            "gs_sec_review",
            "代码审阅",
            rev_save_btn,
            theme,
        )
            .child(
                settings_summary_row(
                    "cfg_layout",
                    "差异布局",
                    cfg.default_diff_layout.label_zh(),
                    false,
                    theme,
                    scale,
                )
                .on_activate(
                    false,
                    ControlActivation::Action,
                    cx.listener(|this, _, _, cx| {
                        this.state.update(cx, |s, cx| {
                            s.settings.default_diff_layout = match s.settings.default_diff_layout {
                                DefaultDiffLayout::Split => DefaultDiffLayout::Inline,
                                DefaultDiffLayout::Inline => DefaultDiffLayout::Split,
                            };
                            let _ = s.save_settings();
                            cx.notify();
                        });
                    }),
                ),
            )
            .child(
                settings_summary_row(
                    "cfg_grouping",
                    "文件分组",
                    cfg.default_file_grouping.label_zh(),
                    false,
                    theme,
                    scale,
                )
                .on_activate(
                    false,
                    ControlActivation::Action,
                    cx.listener(|this, _, _, cx| {
                        this.state.update(cx, |s, cx| {
                            s.settings.default_file_grouping = match s.settings.default_file_grouping
                            {
                                FileListGrouping::RiskBucket => FileListGrouping::ByRepo,
                                FileListGrouping::ByRepo => FileListGrouping::FlatPath,
                                FileListGrouping::FlatPath => FileListGrouping::RiskBucket,
                            };
                            let _ = s.save_settings();
                            cx.notify();
                        });
                    }),
                ),
            )
            .child(
                settings_toggle_row(
                    "cfg_review_tree_view",
                    "默认显示文件树",
                    cfg.review_tree_view,
                    theme,
                    scale,
                )
                .on_activate(
                    false,
                    ControlActivation::Action,
                    cx.listener(|this, _, _, cx| {
                        this.state.update(cx, |s, cx| {
                            s.settings.review_tree_view = !s.settings.review_tree_view;
                            let _ = s.save_settings();
                            cx.notify();
                        });
                    }),
                ),
            )
            .child(
                settings_toggle_row(
                    "cfg_review_compact_dirs",
                    "合并空目录层级",
                    cfg.review_compact_empty_dirs,
                    theme,
                    scale,
                )
                .on_activate(
                    false,
                    ControlActivation::Action,
                    cx.listener(|this, _, _, cx| {
                        this.state.update(cx, |s, cx| {
                            s.settings.review_compact_empty_dirs =
                                !s.settings.review_compact_empty_dirs;
                            let _ = s.save_settings();
                            cx.notify();
                        });
                    }),
                ),
            )
            .child(
                settings_toggle_row(
                    "cfg_difftastic",
                    "默认用语义对比",
                    cfg.default_difftastic,
                    theme,
                    scale,
                )
                .on_activate(
                    false,
                    ControlActivation::Action,
                    cx.listener(|this, _, _, cx| {
                        this.state.update(cx, |s, cx| {
                            s.settings.default_difftastic = !s.settings.default_difftastic;
                            let _ = s.save_settings();
                            cx.notify();
                        });
                    }),
                ),
            )
            .child(
                settings_toggle_row(
                    "cfg_local_files",
                    "隐藏本地环境文件",
                    cfg.exclude_local_files,
                    theme,
                    scale,
                )
                .on_activate(
                    false,
                    ControlActivation::Action,
                    cx.listener(|this, _, _, cx| {
                        this.state.update(cx, |s, cx| {
                            s.settings.exclude_local_files = !s.settings.exclude_local_files;
                            let _ = s.save_settings();
                            cx.notify();
                        });
                    }),
                ),
            )
            .child(
                settings_summary_row(
                    "cfg_diff_highlight",
                    "差异高亮",
                    cfg.diff_highlight_mode.label_zh(),
                    false,
                    theme,
                    scale,
                )
                .on_activate(
                    false,
                    ControlActivation::Action,
                    cx.listener(|this, _, _, cx| {
                        let next = this.state.update(cx, |s, cx| {
                            s.settings.diff_highlight_mode =
                                match s.settings.diff_highlight_mode {
                                    DiffHighlightMode::FullLineAndWord => {
                                        DiffHighlightMode::FullLineOnly
                                    }
                                    DiffHighlightMode::FullLineOnly => {
                                        DiffHighlightMode::WordOnly
                                    }
                                    DiffHighlightMode::WordOnly => {
                                        DiffHighlightMode::FullLineAndWord
                                    }
                                };
                            let _ = s.save_settings();
                            cx.notify();
                            s.settings.diff_highlight_mode
                        });
                        notify_gitspace_changed(cx);
                        this.saved_notice =
                            Some(format!("差异高亮模式已切换为：{}", next.label_zh()).into());
                        cx.notify();
                    }),
                ),
            )
            .child(
                settings_toggle_row(
                    "cfg_auto_stage_rev",
                    "标为已审时自动暂存",
                    cfg.review_auto_stage_on_reviewed,
                    theme,
                    scale,
                )
                .on_activate(
                    false,
                    ControlActivation::Action,
                    cx.listener(|this, _, _, cx| {
                        this.state.update(cx, |s, cx| {
                            s.settings.review_auto_stage_on_reviewed =
                                !s.settings.review_auto_stage_on_reviewed;
                            let _ = s.save_settings();
                            cx.notify();
                        });
                        notify_gitspace_changed(cx);
                    }),
                ),
            )
            .child(
                settings_toggle_row(
                    "cfg_show_footer_stage",
                    "底栏显示「暂存此文件」",
                    cfg.review_show_stage_button_in_footer,
                    theme,
                    scale,
                )
                .on_activate(
                    false,
                    ControlActivation::Action,
                    cx.listener(|this, _, _, cx| {
                        this.state.update(cx, |s, cx| {
                            s.settings.review_show_stage_button_in_footer =
                                !s.settings.review_show_stage_button_in_footer;
                            let _ = s.save_settings();
                            cx.notify();
                        });
                        notify_gitspace_changed(cx);
                    }),
                ),
            )
            .child(
                settings_toggle_row(
                    "cfg_highlight_staged",
                    "高亮已暂存文件",
                    cfg.review_highlight_staged_files,
                    theme,
                    scale,
                )
                .on_activate(
                    false,
                    ControlActivation::Action,
                    cx.listener(|this, _, _, cx| {
                        this.state.update(cx, |s, cx| {
                            s.settings.review_highlight_staged_files =
                                !s.settings.review_highlight_staged_files;
                            let _ = s.save_settings();
                            cx.notify();
                        });
                        notify_gitspace_changed(cx);
                    }),
                ),
            )
            .child(field_row(
                "高危关键字（P1，逗号分隔）",
                self.risk_keywords_input.clone(),
            ));
        root = root.child(review_card);

        root = root.child(self.commit_template_card(&cfg, cx));

        // 3.3. Configurable External AI / Agent Engines (Codex / Antigravity / DSH / Claude / Custom).
        let detected_agents = detect_configured_agents(&cfg.ai_agents);
        // Highlight the effective default, including the fallback when a profile is disabled.
        let default_agent_id = cfg.default_ai_agent().map(|a| a.id.as_str());
        let default_agent_label = cfg
            .default_ai_agent()
            .map(|a| format!("{} · {}", a.name, a.id))
            .unwrap_or_else(|| "仅内置规则".to_string());

        let mut agents_card = settings_card("gs_sec_ai_agents", "Agent", theme)
            .child(
                div()
                    .px_2()
                    .pb_1()
                    .text_size(theme.ui_text(11.5))
                    .text_color(theme.colors.foreground.secondary)
                    .child("默认 Agent 用于打开工作树和接收审阅批注。仅 CLI 支持润色提交说明，失败时使用本地模板。"),
            )
            .child(
                settings_info_row(
                    "cfg_default_agent_info",
                    "默认 Agent",
                    default_agent_label,
                    theme,
                ),
            )
            .child(
                settings_toggle_row(
                    "cfg_agent_commit_msg",
                    "用默认 CLI 润色提交说明",
                    cfg.use_ai_agent_for_commit_msg,
                    theme,
                    scale,
                )
                .on_activate(
                    false,
                    ControlActivation::Action,
                    cx.listener(|this, _, _, cx| {
                        this.update_agents(|cfg| {
                            cfg.use_ai_agent_for_commit_msg = !cfg.use_ai_agent_for_commit_msg;
                        }, cx);
                    }),
                ),
            );

        for (a_idx, status) in detected_agents.iter().enumerate() {
            let prof = status.profile.clone();
            let is_default = default_agent_id == Some(prof.id.as_str());
            let editing = self.editing_agent_id.as_ref() == Some(&prof.id);
            let pid_def = prof.id.clone();
            let pid_tog = prof.id.clone();
            let pid_del = prof.id.clone();
            let detect_lbl = if status.available {
                "已检测"
            } else {
                "未检测到"
            };
            let detect_colors = if status.available {
                theme.colors.status.success
            } else {
                theme.colors.status.warning
            };
            agents_card = agents_card.child(
                div()
                    .px_2()
                    .py(px(6.0))
                    .border_t_1()
                    .border_color(theme.colors.stroke.subtle)
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap(px(2.0))
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(6.0))
                                    .flex_wrap()
                                    .child(
                                        div()
                                            .text_size(theme.ui_text(12.5))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(theme.colors.foreground.primary)
                                            .child(prof.name.clone()),
                                    )
                                    .child(design::semantic_pill(
                                        detect_lbl,
                                        detect_colors,
                                        theme,
                                    ))
                                    .child(design::semantic_pill(
                                        prof.mode.label_zh(),
                                        theme.colors.status.info,
                                        theme,
                                    ))
                                    .when(is_default, |d| {
                                        d.child(design::semantic_pill(
                                            "默认",
                                            theme.colors.status.success,
                                            theme,
                                        ))
                                    }),
                            )
                            .child(
                                div()
                                    .text_size(theme.ui_text(11.0))
                                    .text_color(theme.colors.foreground.secondary)
                                    .overflow_hidden()
                                    .whitespace_nowrap()
                                    .text_ellipsis()
                                    .child(format!(
                                        "{} · {}",
                                        prof.id,
                                        status.resolved_path.as_deref().unwrap_or(&prof.command),
                                    )),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(4.0))
                            .child(design::compact_action(
                                format!("gs_agent_def_{a_idx}"),
                                None,
                                if is_default { "仅内置" } else { "设为默认" },
                                false,
                                is_default,
                                false,
                                Some(if is_default { "不使用外部 Agent" } else { "启用并设为默认" }.into()),
                                theme,
                                cx,
                                move |this, _, _, cx| {
                                    this.update_agents(|cfg| {
                                        if is_default {
                                            cfg.default_ai_agent_id = "builtin".into();
                                        } else if let Some(p) = cfg.ai_agents.iter_mut().find(|a| a.id == pid_def) {
                                            p.enabled = true;
                                            cfg.default_ai_agent_id = pid_def.clone();
                                        }
                                    }, cx);
                                },
                            ))
                            .child(design::compact_action(
                                format!("gs_agent_tog_{a_idx}"),
                                None,
                                if prof.enabled { "已启用" } else { "已停用" },
                                false,
                                prof.enabled,
                                false,
                                Some(if prof.enabled { "停用" } else { "启用" }.into()),
                                theme,
                                cx,
                                move |this, _, _, cx| {
                                    this.update_agents(|cfg| {
                                        if let Some(p) = cfg.ai_agents.iter_mut().find(|a| a.id == pid_tog) {
                                            p.enabled = !p.enabled;
                                        }
                                    }, cx);
                                },
                            ))
                            .child(design::icon_toolbar_btn(
                                format!("gs_agent_edit_{a_idx}"),
                                "icons/pencil.svg",
                                "在下方编辑 Agent",
                                editing,
                                theme,
                                cx,
                                move |this, _, _, cx| {
                                    this.saved_notice = None;
                                    this.edit_agent(Some(&prof), cx);
                                },
                            ))
                            .child(design::icon_toolbar_btn(
                                format!("gs_agent_del_{a_idx}"),
                                "icons/trash.svg",
                                "删除 Agent 配置",
                                false,
                                theme,
                                cx,
                                move |this, _, _, cx| {
                                    let removed = this.update_agents(|cfg| {
                                        cfg.remove_ai_agent(&pid_del);
                                    }, cx);
                                    if removed && this.editing_agent_id.as_ref() == Some(&pid_del) {
                                        this.edit_agent(None, cx);
                                    }
                                },
                            )),
                    ),
            );
        }

        // The mode is an explicit choice; switching to desktop only hides the CLI draft.
        let cur_mode = self.agent_launch_mode;
        let editing = self.editing_agent_id.is_some();
        let desktop = cur_mode == AiAgentLaunchMode::DesktopApp;
        let mut mode_picker = div().flex().items_center().flex_wrap().gap_1();
        for (id, label, mode) in [
            ("gs_agent_terminal", "交互终端", AiAgentLaunchMode::InteractiveTerminal),
            ("gs_agent_cli", "CLI 调用", AiAgentLaunchMode::CliPrompt),
            ("gs_agent_desktop", "桌面应用", AiAgentLaunchMode::DesktopApp),
        ] {
            mode_picker = mode_picker.child(design::compact_action(
                id,
                None,
                label,
                false,
                mode == cur_mode,
                false,
                Some(mode.label_zh().into()),
                theme,
                cx,
                move |this, _, _, cx| {
                    this.agent_launch_mode = mode;
                    this.agent_error = None;
                    this.agent_preview = None;
                    cx.notify();
                },
            ));
        }
        let mode_hint = match cur_mode {
            AiAgentLaunchMode::InteractiveTerminal => "在工作树中启动。{path} 是目录，{prompt} 是交接提示词。例如：--cwd \"{path}\" \"{prompt}\"。",
            AiAgentLaunchMode::CliPrompt => "{path} 是目录，{prompt} 是提示词。例如：exec \"{prompt}\"。留空时仅润色提交说明会传入提示词。",
            AiAgentLaunchMode::DesktopApp => "用应用打开工作树目录，不传提示词或启动参数。",
        };
        agents_card = agents_card.child(
            div()
                .mt_1()
                .pt_2()
                .pb_2()
                .border_t_1()
                .border_color(theme.colors.stroke.subtle)
                .flex()
                .flex_col()
                .gap(px(6.0))
                .child(
                    div()
                        .px_2()
                        .text_size(theme.ui_text(12.0))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(theme.colors.foreground.primary)
                        .child(match &self.editing_agent_id {
                            Some(id) => format!("编辑 Agent · {id}"),
                            None => "添加 Agent".to_string(),
                        }),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .when(!editing, |d| {
                            d.child(field_row("ID", self.agent_id_input.clone()).flex_1().min_w_0())
                        })
                        .child(field_row("显示名称", self.agent_name_input.clone()).flex_1().min_w_0()),
                )
                .child(picker_row("启动方式", None, mode_picker.into_any_element()))
                .child(field_row(
                    if desktop { "应用名称或路径" } else { "可执行命令" },
                    self.agent_cmd_input.clone(),
                ))
                .when(!desktop, |d| {
                    d.child(field_row("启动参数", self.agent_args_input.clone()))
                })
                .child(
                    div()
                        .px_2()
                        .text_size(theme.ui_text(11.5))
                        .text_color(theme.colors.foreground.secondary)
                        .child(mode_hint),
                )
                .when_some(self.agent_error.clone(), |d, error| {
                    d.child(div().px_2().text_color(theme.colors.status.danger.foreground).child(error))
                })
                .when_some(self.agent_preview.clone(), |d, preview| {
                    d.child(div().px_2().text_color(theme.colors.foreground.secondary).child(preview))
                })
                .child(
                    div()
                        .px_2()
                        .flex()
                        .items_center()
                        .flex_wrap()
                        .gap_2()
                        .child(design::compact_action(
                            "gs_agent_add_submit",
                            Some(if editing { "icons/check.svg" } else { "icons/plus.svg" }),
                            if editing { "保存修改" } else { "添加 Agent" },
                            true,
                            false,
                            false,
                            None,
                            theme,
                            cx,
                            |this, _, _, cx| this.submit_agent(false, cx),
                        ))
                        .child(design::compact_action(
                            "gs_agent_preview",
                            None,
                            "检查与预览",
                            false,
                            false,
                            false,
                            Some("检查本机路径和参数，不运行命令".into()),
                            theme,
                            cx,
                            |this, _, _, cx| this.submit_agent(true, cx),
                        ))
                        .child(design::compact_action(
                            "gs_agent_cancel",
                            None,
                            if editing { "取消编辑" } else { "清空" },
                            false,
                            false,
                            false,
                            None,
                            theme,
                            cx,
                            |this, _, _, cx| this.edit_agent(None, cx),
                        )),
                ),
        );
        root = root.child(agents_card);
        }

        // 3.5. Layout & Sidebar Personalization Card (grouped under BackdropLayout).
        if section == GitSpaceSettingsSection::BackdropLayout {
        let lay = &cfg.layout;
        let layout_card = settings_card("gs_sec_layout", "侧栏与布局", theme)
            .child(
                div()
                    .px_2()
                    .pb_1()
                    .text_size(theme.ui_text(11.5))
                    .text_color(theme.colors.foreground.secondary)
                    .child("拖动分隔条调整宽度，双击恢复默认。"),
            )
            .child(
                settings_toggle_row(
                    "cfg_sb_default_ws",
                    "启动时打开工作区侧栏",
                    lay.sidebar_default_workspace_tab,
                    theme,
                    scale,
                )
                .on_activate(
                    false,
                    ControlActivation::Action,
                    cx.listener(|this, _, _, cx| {
                        this.state.update(cx, |s, cx| {
                            s.settings.layout.sidebar_default_workspace_tab =
                                !s.settings.layout.sidebar_default_workspace_tab;
                            let _ = s.save_settings();
                            cx.notify();
                        });
                    }),
                ),
            )
            .child(
                settings_summary_row(
                    "cfg_sb_density",
                    "侧栏卡片密度",
                    lay.sidebar_density.label_zh(),
                    false,
                    theme,
                    scale,
                )
                .on_activate(
                    false,
                    ControlActivation::Action,
                    cx.listener(|this, _, _, cx| {
                        this.state.update(cx, |s, cx| {
                            s.settings.layout.sidebar_density =
                                s.settings.layout.sidebar_density.toggle();
                            let _ = s.save_settings();
                            cx.notify();
                        });
                    }),
                ),
            )
            .child(
                settings_summary_row(
                    "cfg_sb_req_title",
                    "需求卡片布局",
                    lay.sidebar_req_title_mode.label_zh(),
                    false,
                    theme,
                    scale,
                )
                .on_activate(
                    false,
                    ControlActivation::Action,
                    cx.listener(|this, _, _, cx| {
                        this.state.update(cx, |s, cx| {
                            s.settings.layout.sidebar_req_title_mode =
                                s.settings.layout.sidebar_req_title_mode.toggle();
                            let _ = s.save_settings();
                            cx.notify();
                        });
                        notify_gitspace_changed(cx);
                    }),
                ),
            )
            .child(
                settings_toggle_row(
                    "cfg_sb_show_quick_nav",
                    "显示视图切换栏",
                    lay.sidebar_show_quick_nav,
                    theme,
                    scale,
                )
                .on_activate(
                    false,
                    ControlActivation::Action,
                    cx.listener(|this, _, _, cx| {
                        this.state.update(cx, |s, cx| {
                            s.settings.layout.sidebar_show_quick_nav =
                                !s.settings.layout.sidebar_show_quick_nav;
                            let _ = s.save_settings();
                            cx.notify();
                        });
                    }),
                ),
            )
            .child(
                settings_toggle_row(
                    "cfg_sb_show_repos",
                    "显示子仓列表",
                    lay.sidebar_show_repos,
                    theme,
                    scale,
                )
                .on_activate(
                    false,
                    ControlActivation::Action,
                    cx.listener(|this, _, _, cx| {
                        this.state.update(cx, |s, cx| {
                            s.settings.layout.sidebar_show_repos =
                                !s.settings.layout.sidebar_show_repos;
                            let _ = s.save_settings();
                            cx.notify();
                        });
                    }),
                ),
            )
            .child(
                settings_toggle_row(
                    "cfg_sb_inline_branches",
                    "在分支侧栏显示 GitSpace 摘要",
                    lay.sidebar_inline_summary_in_branches,
                    theme,
                    scale,
                )
                .on_activate(
                    false,
                    ControlActivation::Action,
                    cx.listener(|this, _, _, cx| {
                        this.state.update(cx, |s, cx| {
                            s.settings.layout.sidebar_inline_summary_in_branches =
                                !s.settings.layout.sidebar_inline_summary_in_branches;
                            let _ = s.save_settings();
                            cx.notify();
                        });
                        notify_gitspace_changed(cx);
                    }),
                ),
            )
            .child(
                div()
                    .px_2()
                    .pt_1()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(
                        div()
                            .text_size(theme.ui_text(11.0))
                            .text_color(theme.colors.foreground.secondary)
                            .child(format!(
                                "文件树 {:.0}px · 需求列 {:.0}px · 知识库 {:.0}px · 图谱 {:.0}px",
                                lay.review_tree_width,
                                lay.workflow_list_width,
                                lay.knowledge_tree_width,
                                lay.codegraph_rail_width,
                            )),
                    )
                    .child(design::compact_action(
                        "cfg_reset_pane_widths",
                        Some("icons/refresh.svg"),
                        "重置宽度和展开状态",
                        false,
                        false,
                        false,
                        None,
                        theme,
                        cx,
                        |this, _, _, cx| {
                            this.state.update(cx, |s, cx| {
                                s.settings.layout.reset_all_pane_widths();
                                let _ = s.save_settings();
                                cx.notify();
                            });
                            let _ = this.context.host.notify("已恢复所有面板默认宽度", cx);
                        },
                    )),
            );
        root = root.child(layout_card);
        }

        // 4. Branch Governance & Cleanup.
        if section == GitSpaceSettingsSection::BranchGovernance {
        let gov_save_btn = design::compact_action(
            "gs_gov_cfg_save",
            Some("icons/check.svg"),
            "保存规则",
            true,
            false,
            false,
            None,
            theme,
            cx,
            |this, _, _, cx| this.save_text_fields(cx),
        );
        let gov_card = settings_card_with_action(
            "gs_sec_gov",
            "分支与清理",
            gov_save_btn,
            theme,
        )
            .child(
                settings_summary_row(
                    "cfg_pull_mode",
                    "默认拉取策略",
                    cfg.pull_mode.label_zh(),
                    false,
                    theme,
                    scale,
                )
                .on_activate(
                    false,
                    ControlActivation::Action,
                    cx.listener(|this, _, _, cx| {
                        this.state.update(cx, |s, cx| {
                            s.settings.pull_mode = s.settings.pull_mode.next();
                            let _ = s.save_settings();
                            cx.notify();
                        });
                    }),
                ),
            )
            .child(
                settings_toggle_row(
                    "cfg_hide_rem",
                    "侧栏隐藏其他客户的远端分支",
                    cfg.hide_other_customer_remotes,
                    theme,
                    scale,
                )
                .on_activate(
                    false,
                    ControlActivation::Action,
                    cx.listener(|this, _, _, cx| {
                        this.state.update(cx, |s, cx| {
                            s.settings.hide_other_customer_remotes =
                                !s.settings.hide_other_customer_remotes;
                            let _ = s.save_settings();
                            cx.notify();
                        });
                        notify_gitspace_changed(cx);
                    }),
                ),
            )
            .child(
                settings_toggle_row(
                    "cfg_hide_merged",
                    "侧栏隐藏已合入的需求分支",
                    cfg.hide_merged_task_branches,
                    theme,
                    scale,
                )
                .on_activate(
                    false,
                    ControlActivation::Action,
                    cx.listener(|this, _, _, cx| {
                        this.state.update(cx, |s, cx| {
                            s.settings.hide_merged_task_branches =
                                !s.settings.hide_merged_task_branches;
                            let _ = s.save_settings();
                            cx.notify();
                        });
                        notify_gitspace_changed(cx);
                    }),
                ),
            )
            .child(
                settings_toggle_row(
                    "cfg_wt_copy",
                    "新建工作树时复制环境文件",
                    cfg.copy_local_files_on_worktree_create,
                    theme,
                    scale,
                )
                .on_activate(
                    false,
                    ControlActivation::Action,
                    cx.listener(|this, _, _, cx| {
                        this.state.update(cx, |s, cx| {
                            s.settings.copy_local_files_on_worktree_create =
                                !s.settings.copy_local_files_on_worktree_create;
                            let _ = s.save_settings();
                            cx.notify();
                        });
                    }),
                ),
            )
            .child(
                settings_summary_row(
                    "cfg_days",
                    "清理天数阈值",
                    if cfg.cleanup_default_days == 0 {
                        "不限".to_string()
                    } else {
                        format!("≥ {} 天", cfg.cleanup_default_days)
                    },
                    false,
                    theme,
                    scale,
                )
                .on_activate(
                    false,
                    ControlActivation::Action,
                    cx.listener(|this, _, _, cx| {
                        this.state.update(cx, |s, cx| {
                            s.settings.cleanup_default_days = match s.settings.cleanup_default_days {
                                0 => 7,
                                7 => 14,
                                14 => 30,
                                _ => 0,
                            };
                            let _ = s.save_settings();
                            cx.notify();
                        });
                    }),
                ),
            )
            .child(field_row(
                "清理分支前缀",
                self.cleanup_prefix_input.clone(),
            ))
            .child(field_row(
                "受保护分支（不清理，逗号分隔）",
                self.protected_branches_input.clone(),
            ));
        root = root.child(gov_card);
        }

        // 5. Built-in Plugins & Local MCP Integration Center.
        if section == GitSpaceSettingsSection::PluginsMcp {
        let mut plugins_card = settings_card(
            "gs_sec_plugins",
            "内置插件",
            theme,
        )
        .child(
            div()
                .px_2()
                .pb_1()
                .text_size(theme.ui_text(11.5))
                .text_color(theme.colors.foreground.secondary)
                .child("在「AI 工作区 → 插件与扩展」中管理外部插件。"),
        );
        for desc in builtin_plugins() {
            let enabled = cfg.is_plugin_enabled(desc.id, desc.default_enabled);
            let pid = desc.id.to_string();
            plugins_card = plugins_card.child(
                settings_toggle_row(
                    format!("cfg_plugin_{}", desc.id),
                    desc.name_zh,
                    enabled,
                    theme,
                    scale,
                )
                .on_activate(
                    false,
                    ControlActivation::Action,
                    cx.listener(move |this, _, _, cx| {
                        this.state.update(cx, |s, cx| {
                            s.settings.set_plugin_enabled(&pid, !enabled);
                            let _ = s.save_settings();
                            cx.notify();
                        });
                        notify_gitspace_changed(cx);
                    }),
                ),
            );
        }
        root = root.child(plugins_card);

        let copy_mcp_btn = design::compact_action(
            "copy_mcp_cfg_json",
            Some("icons/copy.svg"),
            "复制 MCP 配置",
            false,
            false,
            false,
            Some("复制到剪贴板，用于 DSH / Codex / Claude Code".into()),
            theme,
            cx,
            move |this, _, _, cx| {
                cx.write_to_clipboard(ClipboardItem::new_string(mcp_json.clone()));
                this.saved_notice = Some("已复制 MCP 接入配置到剪贴板".into());
                cx.notify();
            },
        );
        let mcp_card = settings_card_with_action(
            "gs_sec_mcp",
            "本地 MCP 服务",
            copy_mcp_btn,
            theme,
        )
        .child(settings_info_row(
            "mcp_cap",
            "可用工具",
            "工作流、知识库、图谱、审阅、影子树及外部插件",
            theme,
        ))
        .child(settings_info_row(
            "mcp_db_path",
            "SQLite 账本",
            db_path.display().to_string(),
            theme,
        ))
        .child(settings_info_row(
            "mcp_stats",
            "已记录数据",
            format!(
                "{} 轮快照 · {} 条批注（{} 待改）",
                self.cached_turn_count, self.cached_ann_total, self.cached_ann_open
            ),
            theme,
        ))
        .child(settings_info_row(
            "mcp_safety",
            "安全边界",
            "禁止自动提交、推送、强制重置和丢弃改动",
            theme,
        ));
        root = root.child(mcp_card);
        }

        root
    }
}
