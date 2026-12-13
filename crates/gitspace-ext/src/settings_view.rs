//! Native-styled persistent settings page mounted inside GitComet's Settings window (100% Chinese).
//!
//! Includes:
//! - Interactive local macOS app pickers for Default Text Editor, External Git Tool,
//!   and per-repo-kind editor overrides (`java-maven`, `pnpm-web`, `pnpm-uniapp`),
//! - Configurable Praxis requirement & worktree aggregation rules (mode, DB path, status filter,
//!   branch prefix, ID delimiter, REQ prefix, clean/unbound worktree toggles),
//! - AI Review, Branch Governance, Conditional Cleanup, and Local MCP Integration settings.

use std::path::PathBuf;

use gitcomet_extension_api::{HostedAction, HostedMenuItem, SettingsPageContext};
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
    ("java-maven", "Java 后端仓库 (java-maven)"),
    ("pnpm-web", "Web 管理端仓库 (pnpm-web)"),
    ("pnpm-uniapp", "UniApp 平板/PDA 仓库 (pnpm-uniapp)"),
];

const PRESET_STACK_KINDS: &[(&str, &str)] = &[
    ("java-maven", "Java Maven (java-maven)"),
    ("pnpm-web", "Web 管理端 (pnpm-web)"),
    ("pnpm-uniapp", "UniApp 平板/PDA (pnpm-uniapp)"),
    ("npm-dashboard", "可视化大屏 (npm-dashboard)"),
    ("default", "通用默认 (default)"),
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
    preset_stack_kind: String,
    preset_run_target: CommandRunTarget,
    preset_editing: Option<(CommandPresetScope, usize)>,
    preset_label_input: Entity<TextInput>,
    preset_cmd_input: Entity<TextInput>,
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
    cached_turn_count: usize,
    cached_ann_total: usize,
    cached_ann_open: usize,
    saved_notice: Option<SharedString>,
}

impl GitSpaceSettingsView {
    pub fn new(context: SettingsPageContext, cx: &mut Context<Self>) -> Self {
        Self::new_section(GitSpaceSettingsSection::WorkspaceApps, context, cx)
    }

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
            "/path/to/your/workspaces（多个路径用逗号分隔）",
            cx,
        );
        let git_bin_input = mk_input(
            cfg.git_binary.clone(),
            "留空自动检测（优先 /opt/homebrew/bin/git）",
            cx,
        );
        let backdrop_path_input = mk_input(
            cfg.backdrop.image_path.clone(),
            "本地图片路径（支持 PNG / JPG / WebP / GIF 或 ~/Pictures/...，回车应用）",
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
            "praxis/",
            cx,
        );
        let preset_label_input = mk_input(String::new(), "命令名称（如 Maven 打包 / 启动服务）", cx);
        let preset_cmd_input = mk_input(
            String::new(),
            "命令内容（如 mvn -B -T 4 clean install -DskipTests）",
            cx,
        );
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
        let commit_template_input = mk_input(
            cfg.commit_message_template.clone(),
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
        let agent_id_input = mk_input(String::new(), "标识 ID（如 my-agent）", cx);
        let agent_name_input = mk_input(String::new(), "显示名称（如 Codex / Antigravity / DSH）", cx);
        let agent_cmd_input = mk_input(String::new(), "命令或应用路径（如 codex / agy / dsh / /Applications/...）", cx);
        let agent_args_input = mk_input(String::new(), "附加参数（可选，如 exec {prompt}）", cx);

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
            preset_stack_kind: "java-maven".to_string(),
            preset_run_target: CommandRunTarget::Embedded,
            preset_editing: None,
            preset_label_input,
            preset_cmd_input,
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
            cached_turn_count,
            cached_ann_total,
            cached_ann_open,
            saved_notice: None,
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

    fn save_text_fields(&mut self, cx: &mut Context<Self>) {
        let roots: Vec<PathBuf> = self
            .workspace_root_input
            .read(cx)
            .text()
            .split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(PathBuf::from)
            .collect();
        let git_bin = self.git_bin_input.read(cx).text().trim().to_string();
        let backdrop_path = self
            .backdrop_path_input
            .read(cx)
            .text()
            .trim()
            .to_string();
        let praxis_db = self.praxis_db_input.read(cx).text().trim().to_string();
        let agg_branch_prefix = self
            .agg_branch_prefix_input
            .read(cx)
            .text()
            .trim()
            .to_string();
        let agg_delimiter = self.agg_delimiter_input.read(cx).text().trim().to_string();
        let agg_req_prefix = self
            .agg_req_prefix_input
            .read(cx)
            .text()
            .trim()
            .to_string();
        let wf_req_prefix = self
            .wf_req_prefix_input
            .read(cx)
            .text()
            .trim()
            .to_string();
        let wf_branch_prefix = self
            .wf_branch_prefix_input
            .read(cx)
            .text()
            .trim()
            .to_string();
        let cleanup_prefix = self.cleanup_prefix_input.read(cx).text().trim().to_string();
        let protected: Vec<String> = self
            .protected_branches_input
            .read(cx)
            .text()
            .split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .collect();
        let keywords: Vec<String> = self
            .risk_keywords_input
            .read(cx)
            .text()
            .split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .collect();
        let commit_template = self
            .commit_template_input
            .read(cx)
            .text()
            .trim()
            .to_string();
        let req_doc_roots: Vec<String> = self
            .req_doc_roots_input
            .read(cx)
            .text()
            .split([',', '，'])
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .collect();
        let req_doc_exts: Vec<String> = self
            .req_doc_exts_input
            .read(cx)
            .text()
            .split([',', '，'])
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| s.trim_start_matches('.').to_ascii_lowercase())
            .collect();

        let res = self.state.update(cx, |s, cx| {
            s.settings.workspace_roots = roots;
            s.settings.git_binary = git_bin;
            if s.settings.backdrop.image_path != backdrop_path {
                s.settings.backdrop.image_path = backdrop_path.clone();
                if !backdrop_path.is_empty() {
                    s.settings.backdrop.use_builtin_artwork = false;
                }
            }
            s.settings.aggregation_rule.praxis_db_rel_path = if praxis_db.is_empty() {
                ".praxis/workspace.db".to_string()
            } else {
                praxis_db
            };
            s.settings.aggregation_rule.branch_prefix = agg_branch_prefix;
            s.settings.aggregation_rule.id_delimiter = if agg_delimiter.is_empty() {
                "__".to_string()
            } else {
                agg_delimiter
            };
            s.settings.aggregation_rule.req_id_prefix = agg_req_prefix;
            if !wf_req_prefix.is_empty() {
                s.settings.workflow_rule.req_id_prefix = wf_req_prefix;
            }
            s.settings.workflow_rule.branch_prefix = wf_branch_prefix;
            s.settings.cleanup_branch_prefix = cleanup_prefix;
            if !protected.is_empty() {
                s.settings.protected_branches = protected;
            }
            s.settings.extra_risk_keywords = keywords;
            if !commit_template.is_empty() {
                s.settings.commit_message_template = commit_template;
            }
            if !req_doc_roots.is_empty() {
                s.settings.requirement_docs.search_roots = req_doc_roots;
            }
            if !req_doc_exts.is_empty() {
                s.settings.requirement_docs.extensions = req_doc_exts;
            }
            let r = s.save_settings();
            cx.notify();
            r
        });
        let is_dark = self.context.theme.is_dark;
        apply_backdrop_from_settings(is_dark, cx);
        notify_gitspace_changed(cx);
        refresh_all_loaded_workspaces(cx);
        self.saved_notice = Some(match res {
            Ok(()) => format!(
                "已保存配置并重新聚合工作空间（{}）",
                GitSpaceSettings::default_path().display()
            )
            .into(),
            Err(e) => format!("保存失败：{e}").into(),
        });
        cx.notify();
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
                    this.state.update(cx, |s, cx| {
                        s.settings.aggregation_rule.mode = m;
                        let _ = s.save_settings();
                        cx.notify();
                    });
                    refresh_all_loaded_workspaces(cx);
                    this.saved_notice =
                        Some(format!("已切换聚合规则为「{}」并重新扫描", m.label_zh()).into());
                    cx.notify();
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
                    this.state.update(cx, |s, cx| {
                        s.settings.aggregation_rule.praxis_include_statuses.clear();
                        let _ = s.save_settings();
                        cx.notify();
                    });
                    refresh_all_loaded_workspaces(cx);
                    this.saved_notice = Some("已恢复包含全部活跃需求状态".into());
                    cx.notify();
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
                format!("{label_zh} ({code})"),
                move |cx| {
                    let _ = o.update(cx, |this, cx| {
                        this.state.update(cx, |s, cx| {
                            let list = &mut s.settings.aggregation_rule.praxis_include_statuses;
                            if let Some(pos) = list.iter().position(|x| x == code) {
                                list.remove(pos);
                            } else {
                                list.push(code.to_string());
                            }
                            let _ = s.save_settings();
                            cx.notify();
                        });
                        refresh_all_loaded_workspaces(cx);
                        this.saved_notice = Some("已更新需求状态过滤并重新扫描".into());
                        cx.notify();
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
            root = root.child(
                div()
                    .px_3()
                    .py_2()
                    .rounded(px(8.0))
                    .bg(theme.colors.status.success.background)
                    .text_size(theme.ui_text(12.0))
                    .text_color(theme.colors.status.success.foreground)
                    .child(notice.clone()),
            );
        }

        let section = self.section;

        // 1. Workspace & Local Software Pickers (Editor + Git Tool + Per-Repo-Kind Overrides).
        if section == GitSpaceSettingsSection::WorkspaceApps {
        let save_btn = design::compact_action(
            "gs_cfg_save",
            Some("icons/check.svg"),
            "保存路径配置",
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
                    "选择默认轻量文本编辑器（如 winc）或弹窗指定路径".to_string()
                } else {
                    format!("当前：{cur_editor}（点击切换或浏览路径）")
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
                "弹窗浏览选择本机软件 / 路径（支持 .app 或可执行文件）",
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
                    "未设置（可选）".to_string()
                } else {
                    cur_backup_disp
                },
                None,
                false,
                if cur_backup.is_empty() {
                    "可选配置重型 IDE 作为备选（如 IntelliJ IDEA）".to_string()
                } else {
                    format!("当前备选：{cur_backup}（点击切换或浏览路径）")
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
                "弹窗浏览选择备选编辑器路径",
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
                    "选择外部 Git 客户端或弹窗指定路径".to_string()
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
                "弹窗浏览选择外部 Git 软件路径",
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
                    "选择外部终端软件（如 cmux / iTerm / Terminal）".to_string()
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
                "弹窗浏览选择外部终端软件路径",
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
            "聚合工作空间与本机默认软件",
            save_btn,
            theme,
        )
        .child(picker_row(
            "默认文本编辑器 / IDE",
            Some("点击文件外部打开或右键打开工作树时优先使用（推荐轻量编辑器如 winc）"),
            editor_controls.into_any_element(),
        ))
        .child(picker_row(
            "备选编辑器 / IDE（可选）",
            Some("右键菜单次选入口，适合放置较重的 IDE（如 IntelliJ IDEA）按需唤起"),
            backup_controls.into_any_element(),
        ))
        .child(picker_row(
            "外部 Git 兜底软件",
            Some("用于复杂交互式变基或快速在外部客户端检视仓库"),
            git_app_controls.into_any_element(),
        ))
        .child(picker_row(
            "外部终端软件",
            Some("右键「在外部终端打开」默认唤起（内置 Alacritty 终端始终可用）"),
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
                    "可为不同技术栈子仓指定专用本机软件（如 UniApp 指定 HBuilderX）",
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
                    "弹窗浏览选择专用软件路径",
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
                "工作空间父目录（逗号分隔，自动发现下级聚合项目）",
                self.workspace_root_input.clone(),
            ))
            .child(field_row(
                "Git 可执行文件路径（留空优先使用 Homebrew Git）",
                self.git_bin_input.clone(),
            ));
        root = root.child(ws_card);

        // 1.1. Window & Multi-Workspace Tab Open Policy Card.
        let win_tab_card = settings_card("gs_sec_window_tabs", "标签页与窗口打开策略", theme)
            .child(
                settings_summary_row(
                    "cfg_repo_open_win",
                    "新打开单个仓库 / 工作树的默认方式",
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
                    "打开或切换聚合工作区的默认方式",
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
                    "工作区直接以根目录标签页展示（不默认显示单个子仓名）",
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
                    "打开聚合工作区后的默认落点视图",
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
                .child("正在后台解码与处理背景图片…")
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
                .child("开启后在主窗口底层透明展示自定义背景图片，浮层菜单与文字保持高对比度清晰可读。")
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

        let backdrop_card = settings_card("gs_sec_backdrop", "透明背景图片与磨砂外观", theme)
            .child(
                settings_toggle_row(
                    "cfg_backdrop_enabled",
                    "启用透明背景图片（主窗口实时生效）",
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
                                    .child("图片透明度（背景可见度）"),
                            )
                            .child(
                                div()
                                    .text_size(theme.ui_text(11.0))
                                    .text_color(theme.colors.foreground.secondary)
                                    .child("控制背景图在主题底色上的显现强度；建议 15%～35% 兼顾氛围与代码可读性"),
                            ),
                    )
                    .child(opacity_row),
            )
            .child(picker_row(
                "背景高斯模糊",
                Some("后台预处理高斯模糊，不额外消耗渲染帧率，复杂照片建议开启 4px～10px"),
                blur_row.into_any_element(),
            ))
            .child(picker_row(
                "图片填充模式",
                Some("裁剪铺满（Cover）无黑边；完整适应（Contain）保留全图比例"),
                fit_row.into_any_element(),
            ))
            .child(picker_row(
                "面板磨砂深度",
                Some("调节侧边栏、卡片与 Diff 高亮的半透明磨砂层；弹出菜单与对话框自动保持清晰不透字"),
                frost_row.into_any_element(),
            ));
        root = root.child(backdrop_card);
        }

        // 1.5. Worktree & Repository Command Presets Card (Per-Repo + Per-Stack + Edit / Pin / Target).
        if section == GitSpaceSettingsSection::CommandsCompound {
        let mut cmd_card = settings_card("gs_sec_cmd_presets", "工作树快捷命令预设", theme).child(
            div()
                .px_2()
                .pb_1()
                .text_size(theme.ui_text(11.5))
                .text_color(theme.colors.foreground.secondary)
                .child("支持按仓库或按技术栈保存、置顶与编辑，并分别指定在内置终端或外部终端（如 cmux）运行。"),
        );
        let mut all_preset_rows: Vec<(CommandPresetScope, String, usize, CommandPreset)> = Vec::new();
        for (repo_key, presets) in &cfg.repo_id_command_presets {
            for (p_idx, preset) in presets.iter().enumerate() {
                all_preset_rows.push((
                    CommandPresetScope::Repo(repo_key.clone()),
                    format!("专属 · {repo_key}"),
                    p_idx,
                    preset.clone(),
                ));
            }
        }
        for (kind_key, presets) in &cfg.repo_command_presets {
            for (p_idx, preset) in presets.iter().enumerate() {
                all_preset_rows.push((
                    CommandPresetScope::Stack(kind_key.clone()),
                    kind_key.clone(),
                    p_idx,
                    preset.clone(),
                ));
            }
        }

        for (row_idx, (scope, scope_badge, p_idx, preset)) in all_preset_rows.into_iter().enumerate() {
            let sc_pin = scope.clone();
            let sc_tgt = scope.clone();
            let sc_edit = scope.clone();
            let sc_del = scope.clone();
            let lbl_edit = preset.label.clone();
            let cmd_edit = preset.command.clone();
            let tgt_edit = preset.target;
            let lbl_del = preset.label.clone();
            let is_repo_scope = matches!(scope, CommandPresetScope::Repo(_));
            cmd_card = cmd_card.child(
                div()
                    .px_2()
                    .py(px(5.0))
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .items_center()
                            .gap(px(6.0))
                            .child(design::semantic_pill(
                                scope_badge,
                                if is_repo_scope {
                                    theme.colors.status.success
                                } else {
                                    theme.colors.status.info
                                },
                                theme,
                            ))
                            .child(
                                div()
                                    .text_size(theme.ui_text(12.0))
                                    .text_color(theme.colors.foreground.emphasis)
                                    .child(preset.label.clone()),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .text_size(theme.ui_text(11.0))
                                    .text_color(theme.colors.foreground.secondary)
                                    .overflow_hidden()
                                    .whitespace_nowrap()
                                    .text_ellipsis()
                                    .child(preset.command.clone()),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(4.0))
                            .child(design::compact_action(
                                format!("gs_tgt_preset_{row_idx}"),
                                Some(if preset.target == CommandRunTarget::External {
                                    "icons/open_external.svg"
                                } else {
                                    "icons/terminal.svg"
                                }),
                                preset.target.label_zh(),
                                false,
                                preset.target == CommandRunTarget::External,
                                false,
                                Some("点击切换默认运行目标（内置终端 / 外部终端）".into()),
                                theme,
                                cx,
                                move |this, _, _, cx| {
                                    this.state.update(cx, |s, cx| {
                                        let list = match &sc_tgt {
                                            CommandPresetScope::Repo(k) => s.settings.repo_id_command_presets.get_mut(k),
                                            CommandPresetScope::Stack(k) => s.settings.repo_command_presets.get_mut(k),
                                            CommandPresetScope::Manifest => None,
                                        };
                                        if let Some(item) = list.and_then(|l| l.get_mut(p_idx)) {
                                            item.target = item.target.toggle();
                                        }
                                        let _ = s.save_settings();
                                        cx.notify();
                                    });
                                    notify_gitspace_changed(cx);
                                    cx.notify();
                                },
                            ))
                            .child(design::icon_toolbar_btn(
                                format!("gs_pin_preset_{row_idx}"),
                                "icons/pin.svg",
                                if preset.pinned { "取消置顶" } else { "置顶优先显示" },
                                preset.pinned,
                                theme,
                                cx,
                                move |this, _, _, cx| {
                                    this.state.update(cx, |s, cx| {
                                        s.settings.toggle_pin_command_preset(&sc_pin, p_idx);
                                        let _ = s.save_settings();
                                        cx.notify();
                                    });
                                    notify_gitspace_changed(cx);
                                    cx.notify();
                                },
                            ))
                            .child(design::icon_toolbar_btn(
                                format!("gs_edit_preset_{row_idx}"),
                                "icons/pencil.svg",
                                "编辑此命令预设",
                                false,
                                theme,
                                cx,
                                move |this, _, _, cx| {
                                    this.preset_label_input
                                        .update(cx, |i, cx| i.set_text(lbl_edit.clone(), cx));
                                    this.preset_cmd_input
                                        .update(cx, |i, cx| i.set_text(cmd_edit.clone(), cx));
                                    this.preset_run_target = tgt_edit;
                                    if let CommandPresetScope::Stack(ref k) = sc_edit {
                                        this.preset_stack_kind = k.clone();
                                    }
                                    this.preset_editing = Some((sc_edit.clone(), p_idx));
                                    this.saved_notice =
                                        Some("已载入预设至下方编辑栏，修改后点击「保存更新」".into());
                                    cx.notify();
                                },
                            ))
                            .child(design::icon_toolbar_btn(
                                format!("gs_del_preset_{row_idx}"),
                                "icons/trash.svg",
                                "删除此命令预设",
                                false,
                                theme,
                                cx,
                                move |this, _, _, cx| {
                                    this.state.update(cx, |s, cx| {
                                        s.settings.remove_command_preset(&sc_del, p_idx);
                                        let _ = s.save_settings();
                                        cx.notify();
                                    });
                                    notify_gitspace_changed(cx);
                                    this.saved_notice =
                                        Some(format!("已移除命令预设：{lbl_del}").into());
                                    cx.notify();
                                },
                            )),
                    ),
            );
        }
        let mut stack_pills = div().px_2().pt_1().flex().items_center().gap(px(4.0)).flex_wrap();
        for &(sk, slabel) in PRESET_STACK_KINDS {
            let sk_s = sk.to_string();
            stack_pills = stack_pills.child(design::compact_action(
                format!("gs_preset_stack_{sk}"),
                None,
                slabel,
                false,
                self.preset_stack_kind == sk && !matches!(self.preset_editing, Some((CommandPresetScope::Repo(_), _))),
                false,
                None,
                theme,
                cx,
                move |this, _, _, cx| {
                    this.preset_stack_kind = sk_s.clone();
                    this.preset_editing = None;
                    cx.notify();
                },
            ));
        }
        stack_pills = stack_pills.child(design::compact_action(
            "gs_preset_new_target",
            Some(if self.preset_run_target == CommandRunTarget::External {
                "icons/open_external.svg"
            } else {
                "icons/terminal.svg"
            }),
            format!("默认：{}", self.preset_run_target.label_zh()),
            false,
            self.preset_run_target == CommandRunTarget::External,
            false,
            Some("点击切换新增/更新预设的默认终端目标".into()),
            theme,
            cx,
            |this, _, _, cx| {
                this.preset_run_target = this.preset_run_target.toggle();
                cx.notify();
            },
        ));
        let is_editing_preset = self.preset_editing.is_some();
        cmd_card = cmd_card
            .child(stack_pills)
            .child(
                div()
                    .px_2()
                    .py_1()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(div().w(px(190.0)).child(self.preset_label_input.clone()))
                    .child(div().flex_1().min_w_0().child(self.preset_cmd_input.clone()))
                    .child(design::compact_action(
                        "gs_add_preset_btn",
                        Some(if is_editing_preset { "icons/check.svg" } else { "icons/plus.svg" }),
                        if is_editing_preset { "保存更新" } else { "添加命令" },
                        true,
                        false,
                        false,
                        None,
                        theme,
                        cx,
                        |this, _, _, cx| {
                            let raw_label = this.preset_label_input.read(cx).text().trim().to_string();
                            let command = this.preset_cmd_input.read(cx).text().trim().to_string();
                            if command.is_empty() {
                                this.saved_notice = Some("请填写命令内容".into());
                                cx.notify();
                                return;
                            }
                            let label = if raw_label.is_empty() {
                                GitSpaceSettings::suggest_label_for_command(&command)
                            } else {
                                raw_label
                            };
                            let target = this.preset_run_target;
                            let edit_state = this.preset_editing.take();
                            let (scope, edit_idx) = match edit_state {
                                Some((sc, idx)) => (sc, Some(idx)),
                                None => (CommandPresetScope::Stack(this.preset_stack_kind.clone()), None),
                            };
                            this.state.update(cx, |s, cx| {
                                s.settings.upsert_command_preset(
                                    &scope,
                                    edit_idx,
                                    CommandPreset {
                                        label: label.clone(),
                                        command,
                                        target,
                                        pinned: edit_idx.is_none(),
                                    },
                                );
                                let _ = s.save_settings();
                                cx.notify();
                            });
                            this.preset_label_input.update(cx, |i, cx| i.set_text("", cx));
                            this.preset_cmd_input.update(cx, |i, cx| i.set_text("", cx));
                            notify_gitspace_changed(cx);
                            this.saved_notice = Some(
                                format!(
                                    "已保存快捷命令「{label}」（{}，持久化至配置）",
                                    target.label_zh()
                                )
                                .into(),
                            );
                            cx.notify();
                        },
                    )),
            );
        root = root.child(cmd_card);

        // 1.6. Saved Multi-Repo Compound Command Groups Card.
        let mut compound_card = settings_card(
            "gs_sec_compound_cmds",
            "已保存的跨仓一键联调组",
            theme,
        )
        .child(
            div()
                .px_2()
                .pb_1()
                .text_size(theme.ui_text(11.5))
                .text_color(theme.colors.foreground.secondary)
                .child("在「AI 工作区 → 需求与工作树 → 跨仓一键联调编排」中可按需求保存多仓联调组合，并支持左键并行拉起或右键切换 cmux。"),
        );
        let mut total_compound = 0usize;
        for (ws_id, groups) in &cfg.compound_commands {
            for (g_idx, grp) in groups.iter().enumerate() {
                total_compound += 1;
                let ws_del = ws_id.clone();
                let gid_del = grp.id.clone();
                let glbl_del = grp.label.clone();
                let steps_desc = grp
                    .steps
                    .iter()
                    .map(|st| format!("{}: {}", st.repo_id, st.command))
                    .collect::<Vec<_>>()
                    .join("  |  ");
                compound_card = compound_card.child(
                    div()
                        .px_2()
                        .py(px(6.0))
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap_2()
                        .border_t_1()
                        .border_color(theme.colors.stroke.subtle)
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
                                        .child(
                                            div()
                                                .px(px(5.0))
                                                .py(px(1.0))
                                                .rounded(px(4.0))
                                                .bg(theme.colors.accent.subtle_background)
                                                .text_size(theme.ui_text(10.0))
                                                .text_color(theme.colors.accent.foreground)
                                                .child(ws_id.clone()),
                                        )
                                        .child(
                                            div()
                                                .text_size(theme.ui_text(12.5))
                                                .font_weight(FontWeight::MEDIUM)
                                                .text_color(theme.colors.foreground.primary)
                                                .child(grp.label.clone()),
                                        ),
                                )
                                .child(
                                    div()
                                        .text_size(theme.ui_text(11.0))
                                        .text_color(theme.colors.foreground.secondary)
                                        .overflow_hidden()
                                        .whitespace_nowrap()
                                        .child(steps_desc),
                                ),
                        )
                        .child(design::icon_toolbar_btn(
                            format!("gs_del_compound_{ws_id}_{g_idx}"),
                            "icons/trash.svg",
                            "删除此跨仓联调组",
                            false,
                            theme,
                            cx,
                            move |this, _, _, cx| {
                                this.state.update(cx, |s, cx| {
                                    s.settings.remove_compound_command(&ws_del, &gid_del);
                                    let _ = s.save_settings();
                                    cx.notify();
                                });
                                notify_gitspace_changed(cx);
                                this.saved_notice =
                                    Some(format!("已移除跨仓联调组：{glbl_del}").into());
                                cx.notify();
                            },
                        )),
                );
            }
        }
        if total_compound == 0 {
            compound_card = compound_card.child(
                div()
                    .px_2()
                    .py_2()
                    .text_size(theme.ui_text(11.5))
                    .text_color(theme.colors.foreground.secondary)
                    .child("暂未保存自定义跨仓联调组；可在「AI 工作区」需求卡片下点击「保存联调组」添加。"),
            );
        }
        root = root.child(compound_card);
        }

        // 1.8. GitSpace v2 Workflow Engine Card (Rules + Prefixes).
        if section == GitSpaceSettingsSection::WorkflowAggregation {
        let wf_save_btn = design::compact_action(
            "gs_wf_cfg_save",
            Some("icons/check.svg"),
            "保存工作流与聚合规则",
            true,
            false,
            false,
            None,
            theme,
            cx,
            |this, _, _, cx| this.save_text_fields(cx),
        );
        let wf_rule = &cfg.workflow_rule;
        let v2_card = settings_card_with_action(
            "gs_sec_v2_workflow",
            "需求工作流与工作树创建规则",
            wf_save_btn,
            theme,
        )
        .child(
            settings_toggle_row(
                "cfg_wf_autosync",
                "新建跨仓工作树前自动同步上游模板 → 本地模板",
                wf_rule.auto_sync_template_before_create,
                theme,
                scale,
            )
            .on_activate(
                false,
                ControlActivation::Action,
                cx.listener(|this, _, _, cx| {
                    this.state.update(cx, |s, cx| {
                        s.settings.workflow_rule.auto_sync_template_before_create =
                            !s.settings.workflow_rule.auto_sync_template_before_create;
                        let _ = s.save_settings();
                        cx.notify();
                    });
                }),
            ),
        )
        .child(
            settings_toggle_row(
                "cfg_wf_setup",
                "新建跨仓工作树后自动执行 worktree_setup_commands",
                wf_rule.auto_run_setup_commands,
                theme,
                scale,
            )
            .on_activate(
                false,
                ControlActivation::Action,
                cx.listener(|this, _, _, cx| {
                    this.state.update(cx, |s, cx| {
                        s.settings.workflow_rule.auto_run_setup_commands =
                            !s.settings.workflow_rule.auto_run_setup_commands;
                        let _ = s.save_settings();
                        cx.notify();
                    });
                }),
            ),
        )
        .child(
            settings_toggle_row(
                "cfg_wf_merge_praxis",
                "需求列表自动兼容外部只读历史账本（如 .praxis/workspace.db）",
                wf_rule.merge_legacy_praxis_records,
                theme,
                scale,
            )
            .on_activate(
                false,
                ControlActivation::Action,
                cx.listener(|this, _, _, cx| {
                    this.state.update(cx, |s, cx| {
                        s.settings.workflow_rule.merge_legacy_praxis_records =
                            !s.settings.workflow_rule.merge_legacy_praxis_records;
                        let _ = s.save_settings();
                        cx.notify();
                    });
                }),
            ),
        )
        .child(field_row(
            "新建需求 ID 前缀（默认 REQ-）",
            self.wf_req_prefix_input.clone(),
        ))
        .child(field_row(
            "新建工作树分支前缀（如 feat/ 或 praxis/）",
            self.wf_branch_prefix_input.clone(),
        ));
        root = root.child(v2_card);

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

        let agg_card = settings_card("gs_sec_aggregation", "需求项聚合规则与外部账本兼容", theme)
            .child(picker_row(
                "需求工作树聚合模式",
                Some("支持工作流账本绑定、目录名分组或分支名模式匹配"),
                agg_mode_picker.into_any_element(),
            ))
            .child(picker_row(
                "纳入审阅的需求状态",
                Some("仅在「工作流账本优先」或「仅按工作流账本」模式下生效"),
                agg_status_picker.into_any_element(),
            ))
            .child(
                settings_toggle_row(
                    "cfg_agg_clean",
                    "包含无未提交改动的工作树（便于审阅已提交的分支净改动）",
                    agg.include_clean_worktrees,
                    theme,
                    scale,
                )
                .on_activate(
                    false,
                    ControlActivation::Action,
                    cx.listener(|this, _, _, cx| {
                        this.state.update(cx, |s, cx| {
                            s.settings.aggregation_rule.include_clean_worktrees =
                                !s.settings.aggregation_rule.include_clean_worktrees;
                            let _ = s.save_settings();
                            cx.notify();
                        });
                        refresh_all_loaded_workspaces(cx);
                    }),
                ),
            )
            .child(
                settings_toggle_row(
                    "cfg_agg_unbound",
                    "显示未在账本中登记的本地工作树（目录回退）",
                    agg.include_unbound_worktrees,
                    theme,
                    scale,
                )
                .on_activate(
                    false,
                    ControlActivation::Action,
                    cx.listener(|this, _, _, cx| {
                        this.state.update(cx, |s, cx| {
                            s.settings.aggregation_rule.include_unbound_worktrees =
                                !s.settings.aggregation_rule.include_unbound_worktrees;
                            let _ = s.save_settings();
                            cx.notify();
                        });
                        refresh_all_loaded_workspaces(cx);
                    }),
                ),
            )
            .child(field_row(
                "外部兼容账本相对路径（只读无锁兼容，如 .praxis/workspace.db）",
                self.praxis_db_input.clone(),
            ))
            .child(field_row(
                "开发分支前缀（分支名规则与回退提取使用）",
                self.agg_branch_prefix_input.clone(),
            ))
            .child(field_row(
                "需求 ID 与简称分隔符（默认 __）",
                self.agg_delimiter_input.clone(),
            ))
            .child(field_row(
                "需求 ID 前缀过滤（如 REQ-，留空不限）",
                self.agg_req_prefix_input.clone(),
            ));
        root = root.child(agg_card);

        // 2.5. Requirement Associated Documents Discovery & Preview Card.
        let req_doc_cfg = &cfg.requirement_docs;
        let docs_save_btn = design::compact_action(
            "gs_req_docs_save",
            Some("icons/check.svg"),
            "保存文档检索规则",
            true,
            false,
            false,
            None,
            theme,
            cx,
            |this, _, _, cx| this.save_text_fields(cx),
        );
        let req_docs_card = settings_card_with_action(
            "gs_sec_req_docs",
            "需求关联文档发现与预览",
            docs_save_btn,
            theme,
        )
        .child(
            settings_toggle_row(
                "cfg_req_docs_enabled",
                "在「智能审阅」与「AI 工作区」中自动发现并预览需求关联文档",
                req_doc_cfg.enabled,
                theme,
                scale,
            )
            .on_activate(
                false,
                ControlActivation::Action,
                cx.listener(|this, _, _, cx| {
                    this.state.update(cx, |s, cx| {
                        s.settings.requirement_docs.enabled = !s.settings.requirement_docs.enabled;
                        let _ = s.save_settings();
                        cx.notify();
                    });
                    notify_gitspace_changed(cx);
                }),
            ),
        )
        .child(
            settings_toggle_row(
                "cfg_req_docs_scan_wt",
                "同时扫描需求关联工作树目录内的文档文件",
                req_doc_cfg.include_worktree_docs,
                theme,
                scale,
            )
            .on_activate(
                false,
                ControlActivation::Action,
                cx.listener(|this, _, _, cx| {
                    this.state.update(cx, |s, cx| {
                        s.settings.requirement_docs.include_worktree_docs =
                            !s.settings.requirement_docs.include_worktree_docs;
                        let _ = s.save_settings();
                        cx.notify();
                    });
                    notify_gitspace_changed(cx);
                }),
            ),
        )
        .child(field_row(
            "文档检索目录模板（支持 {req_id} 占位符，逗号分隔）",
            self.req_doc_roots_input.clone(),
        ))
        .child(field_row(
            "允许展示的文档扩展名（逗号分隔）",
            self.req_doc_exts_input.clone(),
        ));
        root = root.child(req_docs_card);
        }

        // 3. AI Review preferences.
        if section == GitSpaceSettingsSection::ReviewAi {
        let rev_save_btn = design::compact_action(
            "gs_rev_cfg_save",
            Some("icons/check.svg"),
            "保存审阅关键字",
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
            "代码阅读与 AI 智能审阅",
            rev_save_btn,
            theme,
        )
            .child(
                settings_summary_row(
                    "cfg_layout",
                    "默认差异对比布局",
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
                    "默认文件列表分组",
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
                    "智能审阅默认以树形目录展示文件",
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
                    "树形目录自动压缩空目录平展显示（类似 IDEA / VS Code）",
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
                    "默认开启结构化语义对比",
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
                    "审阅时自动过滤本地环境配置文件",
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
                    "差异改动行高亮模式（语义对比同样生效）",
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
                    "标记文件「已审」后自动加入 Git 暂存区",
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
                    "审阅区右下角显示独立「暂存此文件」按钮（自动暂存时可关闭）",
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
                    "文件树中以「已暂」徽标与浅绿底色显著区分已暂存文件",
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
                "自定义高危代码关键字（命中自动归入 P1，逗号分隔）",
                self.risk_keywords_input.clone(),
            ));
        root = root.child(review_card);

        // 3.2. Commit Message Formatting & Multiline Editor Card.
        let commit_save_btn = design::compact_action(
            "gs_commit_tpl_save",
            Some("icons/check.svg"),
            "保存提交模板",
            true,
            false,
            false,
            None,
            theme,
            cx,
            |this, _, _, cx| this.save_text_fields(cx),
        );
        let commit_fmt_card = settings_card_with_action(
            "gs_sec_commit_fmt",
            "提交说明格式与多行编辑",
            commit_save_btn,
            theme,
        )
        .child(
            settings_summary_row(
                "cfg_commit_preset",
                "提交说明格式预设",
                cfg.commit_message_preset.label_zh(),
                false,
                theme,
                scale,
            )
            .on_activate(
                false,
                ControlActivation::Action,
                cx.listener(|this, _, _, cx| {
                    let next = this.state.update(cx, |s, cx| {
                        s.settings.commit_message_preset = match s.settings.commit_message_preset {
                            CommitMessagePreset::ConventionalWithReq => {
                                CommitMessagePreset::ConventionalSimple
                            }
                            CommitMessagePreset::ConventionalSimple => {
                                CommitMessagePreset::ReqPrefix
                            }
                            CommitMessagePreset::ReqPrefix => {
                                CommitMessagePreset::MultilineDetailed
                            }
                            CommitMessagePreset::MultilineDetailed => CommitMessagePreset::Custom,
                            CommitMessagePreset::Custom => {
                                CommitMessagePreset::ConventionalWithReq
                            }
                        };
                        let _ = s.save_settings();
                        cx.notify();
                        s.settings.commit_message_preset
                    });
                    if next != CommitMessagePreset::Custom {
                        let tpl = next.template().to_string();
                        this.commit_template_input
                            .update(cx, |i, cx| i.set_text(tpl, cx));
                    }
                    notify_gitspace_changed(cx);
                    this.saved_notice =
                        Some(format!("提交说明格式预设：{}", next.label_zh()).into());
                    cx.notify();
                }),
            ),
        )
        .child(
            settings_toggle_row(
                "cfg_commit_multiline",
                "审阅提交框启用多行编辑与自动换行（完整查看长提交说明与正文）",
                cfg.commit_message_multiline,
                theme,
                scale,
            )
            .on_activate(
                false,
                ControlActivation::Action,
                cx.listener(|this, _, _, cx| {
                    this.state.update(cx, |s, cx| {
                        s.settings.commit_message_multiline =
                            !s.settings.commit_message_multiline;
                        let _ = s.save_settings();
                        cx.notify();
                    });
                    notify_gitspace_changed(cx);
                }),
            ),
        )
        .child(
            settings_toggle_row(
                "cfg_commit_include_req",
                "生成提交说明时自动附带需求编号（{req_id}）",
                cfg.commit_message_include_req_id,
                theme,
                scale,
            )
            .on_activate(
                false,
                ControlActivation::Action,
                cx.listener(|this, _, _, cx| {
                    this.state.update(cx, |s, cx| {
                        s.settings.commit_message_include_req_id =
                            !s.settings.commit_message_include_req_id;
                        let _ = s.save_settings();
                        cx.notify();
                    });
                    notify_gitspace_changed(cx);
                }),
            ),
        )
        .child(field_row(
            "自定义格式模板（占位符：{type} {scope} {title} {req_id} {repo} {files_summary}）",
            self.commit_template_input.clone(),
        ));
        root = root.child(commit_fmt_card);

        // 3.3. Configurable External AI / Agent Engines (Codex / Antigravity / DSH / Claude / Custom).
        let detected_agents = detect_configured_agents(&cfg.ai_agents);
        let default_agent_id = cfg.default_ai_agent_id.clone();
        let default_agent_label = cfg
            .default_ai_agent()
            .map(|a| format!("{} ({})", a.name, a.command))
            .unwrap_or_else(|| "仅内置规则（不调用外部 Agent）".to_string());

        let mut agents_card = settings_card("gs_sec_ai_agents", "AI / Agent 引擎配置", theme)
            .child(
                div()
                    .px_2()
                    .pb_1()
                    .text_size(theme.ui_text(11.5))
                    .text_color(theme.colors.foreground.secondary)
                    .child("支持配置 Codex、Antigravity、DSH、Claude Code、OpenCode 或自定义 CLI/桌面 Agent，用于工作树一键唤起、交接审阅批注及润色提交说明。"),
            )
            .child(
                settings_info_row(
                    "cfg_default_agent_info",
                    "当前默认 Agent",
                    default_agent_label,
                    theme,
                ),
            )
            .child(
                settings_toggle_row(
                    "cfg_agent_commit_msg",
                    "点击「AI 生成」时优先调用所选 CLI Agent 润色提交说明（失败自动回退本地模板）",
                    cfg.use_ai_agent_for_commit_msg,
                    theme,
                    scale,
                )
                .on_activate(
                    false,
                    ControlActivation::Action,
                    cx.listener(|this, _, _, cx| {
                        this.state.update(cx, |s, cx| {
                            s.settings.use_ai_agent_for_commit_msg =
                                !s.settings.use_ai_agent_for_commit_msg;
                            let _ = s.save_settings();
                            cx.notify();
                        });
                        notify_gitspace_changed(cx);
                    }),
                ),
            );

        for (a_idx, status) in detected_agents.iter().enumerate() {
            let prof = status.profile.clone();
            let is_default = default_agent_id == prof.id;
            let pid_def = prof.id.clone();
            let pname_def = prof.name.clone();
            let pid_tog = prof.id.clone();
            let pid_del = prof.id.clone();
            let pname_del = prof.name.clone();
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
                                    .child(if let Some(ref resolved) = status.resolved_path {
                                        format!("{}  ({})", prof.command, resolved)
                                    } else {
                                        format!("命令：{}", prof.command)
                                    }),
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
                                if is_default { "取消默认" } else { "设为默认" },
                                false,
                                is_default,
                                false,
                                None,
                                theme,
                                cx,
                                move |this, _, _, cx| {
                                    this.state.update(cx, |s, cx| {
                                        if s.settings.default_ai_agent_id == pid_def {
                                            s.settings.default_ai_agent_id.clear();
                                        } else {
                                            s.settings.default_ai_agent_id = pid_def.clone();
                                            if let Some(p) = s.settings.ai_agents.iter_mut().find(|a| a.id == pid_def) {
                                                p.enabled = true;
                                            }
                                        }
                                        let _ = s.save_settings();
                                        cx.notify();
                                    });
                                    notify_gitspace_changed(cx);
                                    this.saved_notice =
                                        Some(format!("已更新默认 Agent：{pname_def}").into());
                                    cx.notify();
                                },
                            ))
                            .child(design::compact_action(
                                format!("gs_agent_tog_{a_idx}"),
                                None,
                                if prof.enabled { "已启用" } else { "已停用" },
                                false,
                                prof.enabled,
                                false,
                                None,
                                theme,
                                cx,
                                move |this, _, _, cx| {
                                    this.state.update(cx, |s, cx| {
                                        if let Some(p) = s.settings.ai_agents.iter_mut().find(|a| a.id == pid_tog) {
                                            p.enabled = !p.enabled;
                                        }
                                        let _ = s.save_settings();
                                        cx.notify();
                                    });
                                    notify_gitspace_changed(cx);
                                },
                            ))
                            .child(design::icon_toolbar_btn(
                                format!("gs_agent_del_{a_idx}"),
                                "icons/trash.svg",
                                "移除此 Agent 配置",
                                false,
                                theme,
                                cx,
                                move |this, _, _, cx| {
                                    this.state.update(cx, |s, cx| {
                                        s.settings.remove_ai_agent(&pid_del);
                                        let _ = s.save_settings();
                                        cx.notify();
                                    });
                                    notify_gitspace_changed(cx);
                                    this.saved_notice =
                                        Some(format!("已移除 Agent：{pname_del}").into());
                                    cx.notify();
                                },
                            )),
                    ),
            );
        }

        // Inline form to add/update any custom Agent profile.
        let cur_mode = self.agent_launch_mode;
        agents_card = agents_card.child(
            div()
                .mt_1()
                .pt_2()
                .px_2()
                .pb_2()
                .border_t_1()
                .border_color(theme.colors.stroke.subtle)
                .flex()
                .flex_col()
                .gap(px(6.0))
                .child(
                    div()
                        .text_size(theme.ui_text(12.0))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(theme.colors.foreground.primary)
                        .child("新增或覆盖自定义 Agent（支持任意本机命令行或桌面应用）"),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(div().w(px(140.0)).child(self.agent_id_input.clone()))
                        .child(div().flex_1().child(self.agent_name_input.clone())),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(div().flex_1().child(self.agent_cmd_input.clone()))
                        .child(div().flex_1().child(self.agent_args_input.clone())),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap_2()
                        .child(design::compact_action(
                            "gs_agent_mode_cycle",
                            Some("icons/terminal.svg"),
                            format!("启动方式：{}", cur_mode.label_zh()),
                            false,
                            false,
                            false,
                            Some("点击切换交互式终端 / 非交互式 CLI / 桌面应用".into()),
                            theme,
                            cx,
                            |this, _, _, cx| {
                                this.agent_launch_mode = this.agent_launch_mode.next();
                                cx.notify();
                            },
                        ))
                        .child(design::compact_action(
                            "gs_agent_add_submit",
                            Some("icons/plus.svg"),
                            "保存 Agent",
                            true,
                            false,
                            false,
                            None,
                            theme,
                            cx,
                            |this, _, _, cx| {
                                let raw_id = this.agent_id_input.read(cx).text().trim().to_string();
                                let name = this.agent_name_input.read(cx).text().trim().to_string();
                                let cmd = this.agent_cmd_input.read(cx).text().trim().to_string();
                                let args = this.agent_args_input.read(cx).text().trim().to_string();
                                if cmd.is_empty() {
                                    this.saved_notice = Some("请先填写 Agent 的命令或应用路径".into());
                                    cx.notify();
                                    return;
                                }
                                let id = if raw_id.is_empty() {
                                    cmd.split('/')
                                        .next_back()
                                        .unwrap_or("custom-agent")
                                        .trim_end_matches(".app")
                                        .to_ascii_lowercase()
                                } else {
                                    raw_id
                                };
                                let disp = if name.is_empty() { id.clone() } else { name };
                                let mode = this.agent_launch_mode;
                                this.state.update(cx, |s, cx| {
                                    s.settings.upsert_ai_agent(AiAgentProfile {
                                        id: id.clone(),
                                        name: disp.clone(),
                                        command: cmd,
                                        args_template: args,
                                        mode,
                                        enabled: true,
                                    });
                                    let _ = s.save_settings();
                                    cx.notify();
                                });
                                this.agent_id_input.update(cx, |i, cx| i.set_text("", cx));
                                this.agent_name_input.update(cx, |i, cx| i.set_text("", cx));
                                this.agent_cmd_input.update(cx, |i, cx| i.set_text("", cx));
                                this.agent_args_input.update(cx, |i, cx| i.set_text("", cx));
                                notify_gitspace_changed(cx);
                                this.saved_notice =
                                    Some(format!("已保存 AI Agent：{disp}（{id}）").into());
                                cx.notify();
                            },
                        )),
                ),
        );
        root = root.child(agents_card);
        }

        // 3.5. Layout & Sidebar Personalization Card (grouped under BackdropLayout).
        if section == GitSpaceSettingsSection::BackdropLayout {
        let lay = &cfg.layout;
        let layout_card = settings_card("gs_sec_layout", "界面布局与侧边栏自定义", theme)
            .child(
                div()
                    .px_2()
                    .pb_1()
                    .text_size(theme.ui_text(11.5))
                    .text_color(theme.colors.foreground.secondary)
                    .child("支持拖拽任意视图分割条调节宽度（双击恢复默认），并自由开关侧边栏模块与密度。"),
            )
            .child(
                settings_toggle_row(
                    "cfg_sb_default_ws",
                    "启动时默认打开「工作区」专属侧边栏",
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
                    "侧边栏卡片密度",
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
                    "需求卡片排版方式",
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
                    "侧栏顶部显示快捷视图切换条（审阅 / AI工作区 / 工作台）",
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
                    "侧栏显示可折叠聚合子仓列表",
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
                    "在原生「分支」侧栏页内联保留 GitSpace 摘要（默认关闭保持分支树纯净）",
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
                                "当前已保存宽度：文件树 {:.0}px · 需求列 {:.0}px · 知识库 {:.0}px · 图谱 {:.0}px",
                                lay.review_tree_width,
                                lay.workflow_list_width,
                                lay.knowledge_tree_width,
                                lay.codegraph_rail_width,
                            )),
                    )
                    .child(design::compact_action(
                        "cfg_reset_pane_widths",
                        Some("icons/refresh.svg"),
                        "恢复默认宽度与展开态",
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
            "保存治理规则",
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
            "分支治理与条件清理",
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
                    "侧边栏自动隐藏其他客户远端分支",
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
                    "侧边栏自动隐藏已合入的需求分支",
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
                    "新建工作树时自动复制本地环境文件",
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
                    "条件清理默认天数阈值",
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
                "条件清理默认分支前缀",
                self.cleanup_prefix_input.clone(),
            ))
            .child(field_row(
                "受保护分支（清理时永不删除，逗号分隔）",
                self.protected_branches_input.clone(),
            ));
        root = root.child(gov_card);
        }

        // 5. Built-in Plugins & Local MCP Integration Center.
        if section == GitSpaceSettingsSection::PluginsMcp {
        let mut plugins_card = settings_card(
            "gs_sec_plugins",
            "内置模块化插件开关",
            theme,
        )
        .child(
            div()
                .px_2()
                .pb_1()
                .text_size(theme.ui_text(11.5))
                .text_color(theme.colors.foreground.secondary)
                .child("按需启停内建扩展模块；外部第三方插件（mcp-stdio / hook）可在「AI 工作区 → 插件与扩展」中一键脚手架创建与探活。"),
        );
        for desc in builtin_plugins() {
            let enabled = cfg.is_plugin_enabled(desc.id, desc.default_enabled);
            let pid = desc.id.to_string();
            plugins_card = plugins_card.child(
                settings_toggle_row(
                    format!("cfg_plugin_{}", desc.id),
                    format!("启用内置插件：{}", desc.name_zh),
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
            "本地 MCP 协议服务与审阅账本",
            copy_mcp_btn,
            theme,
        )
        .child(settings_info_row(
            "mcp_cap",
            "协议能力",
            "44 个内置安全工具（工作流/知识库/代码图谱/审阅/影子树）+ 动态外部插件 MCP 代理",
            theme,
        ))
        .child(settings_info_row(
            "mcp_db_path",
            "共享 SQLite 账本",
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
            "永久禁用自动提交、推送、强重置与丢弃改动，仅允许人工提交",
            theme,
        ));
        root = root.child(mcp_card);
        }

        root
    }
}
