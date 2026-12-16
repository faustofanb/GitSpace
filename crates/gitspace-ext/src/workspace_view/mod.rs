//! GitSpace v2 Unified AI Workspace View (`AI 工作区`).
//!
//! Brings together the four modular v2 pillars in one calm, native GPUI workspace:
//! 1. `需求与工作树` (`gitspace.workflow`)  — Complete smooth Praxis replacement + 1-click worktree terminal/command runner
//! 2. `知识库`       (`gitspace.knowledge`) — SQLite FTS5/CJK knowledge index + native `MarkdownView` (Mermaid & SQL)
//! 3. `代码图谱`     (`gitspace.codegraph`) — Multi-repo visual explorer (`全景拓扑`/`符号检索`/`REST 端点`/`SQL 表`) + Mermaid flowcharts
//! 4. `插件与扩展`   (`plugin-api`)         — Layer-1 built-in toggles + Layer-2 external `mcp-stdio`/`hook-cli` plugin host


mod codegraph_tab;
mod knowledge_tab;
mod plugins_tab;
mod commands;
mod workflow_tab;
use std::collections::{BTreeSet, HashMap};
use std::path::PathBuf;

use gitcomet_extension_api::{
    HostedAction, HostedMenuItem, MarkdownTextStyle, MarkdownView, RepositoryViewContext,
    SettingsTarget, ViewTarget,
};
use gitcomet_ui_kit::TextInputChanged;
use gitcomet_ui_kit::components::{TextInput, TextInputOptions};
use gitcomet_ui_kit::gpui::prelude::*;
use gitcomet_ui_kit::gpui::{
    AnyElement, App, AsyncApp, Bounds, ClipboardItem, ColorExt, Context, Entity, FontWeight,
    KeyDownEvent, MouseButton, MouseDownEvent, Pixels, Point, ScrollHandle, SharedString,
    Subscription, WeakEntity, Window, div, px,
};
use gitspace_codegraph::{
    CodeGraphStore, IndexStats, ProjectOverview, SqlTableSummary, SymbolHit,
    analyze_symbol_impact, build_project_overview, default_codegraph_db_path, list_rest_endpoints,
    list_sql_tables, render_impact_mermaid_markdown, render_overview_mermaid_markdown,
    search_symbols,
};
use gitspace_knowledge::{
    KnowledgeDocContent, KnowledgeDocMeta, KnowledgeSearchHit, KnowledgeStats, KnowledgeStore,
    default_knowledge_db_path,
};
use gitspace_plugin_api::{
    ExternalPluginProtocol, ExternalPluginRecord, ExternalToolSpec, LifecycleHookEvent,
    active_mcp_session_pid, builtin_plugins, default_global_plugins_dir, discover_external_plugins,
    dispatch_lifecycle_hook, probe_external_plugin_tools, scaffold_example_plugin,
    shutdown_mcp_plugin_session,
};
use gitspace_workflow::{
    ACCEPTANCE_STATUSES, CreateRequirementInput, REQUIREMENT_STATUSES, UpdateRequirementInput,
    WorkflowRequirement, WorkflowStore, WorktreePreviewPlan, collect_legacy_praxis_ids,
    create_worktrees_for_requirement, default_workflow_db_path, list_merged_requirements,
    preview_worktrees,
};
use gitspace_workspace::{
    AiAgentLaunchMode, CommandPreset, CommandPresetScope, CommandRunTarget, GitSpaceSettings,
    RequirementDocItem, ResolvedCommandPreset, app_display_name, discover_requirement_docs,
    format_agent_command_line, launch_agent_externally, read_requirement_doc_preview,
    resolve_editor_for_repo_kind,
};

use crate::design;
use crate::state::{
    CachedWorkspace, GitSpaceState, build_open_with_app_items,
    build_terminal_and_command_items_for_repo, execute_compound_group, execute_bound_command,
    gitspace_state, notify_gitspace_changed, open_in_external_app, open_terminal_or_run_command,
    rebuild_codegraph_for, refresh_workspace_for,
};
use crate::{
    AI_REVIEW_VIEW, ICON_MATRIX_PATH, ICON_WORKSPACE_PATH, SETTINGS_WORKFLOW_PAGE,
    WORKSPACE_HUB_VIEW, extension_id,
};

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum WorkspaceTab {
    Workflow,
    Knowledge,
    CodeGraph,
    Plugins,
}

impl WorkspaceTab {
    fn from_env() -> Self {
        match std::env::var("GITSPACE_WORKSPACE_TAB").ok().as_deref() {
            Some("knowledge") => Self::Knowledge,
            Some("codegraph") => Self::CodeGraph,
            Some("plugins") => Self::Plugins,
            _ => Self::Workflow,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum CodeGraphPerspective {
    Overview,
    Symbols,
    Endpoints,
    SqlTables,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum WorkspaceSplitKey {
    WorkflowList,
    KnowledgeTree,
    CodeGraphRail,
}

pub struct AiWorkspaceView {
    context: RepositoryViewContext,
    state_entity: Entity<GitSpaceState>,
    _observe: Subscription,
    _wf_search_sub: Subscription,
    _kn_search_sub: Subscription,
    _cg_search_sub: Subscription,

    active_tab: WorkspaceTab,
    is_busy: bool,
    notice: Option<(bool, SharedString)>,
    pane_drag: Option<design::VerticalResizeDragState<WorkspaceSplitKey>>,

    // --- Tab 1: Workflow (Requirements & Worktrees) ---
    wf_status_filter: String,
    wf_search_input: Entity<TextInput>,
    wf_generation: u64,
    wf_requirements: Vec<WorkflowRequirement>,
    wf_selected_req_id: Option<String>,
    wf_show_create_form: bool,
    wf_new_short_input: Entity<TextInput>,
    wf_new_domains_input: Entity<TextInput>,
    wf_new_desc_input: Entity<TextInput>,
    wf_selected_repos: BTreeSet<String>,
    wf_preview: Option<WorktreePreviewPlan>,
    wf_cmd_target_repo: Option<String>,
    wf_cmd_dir_input: Entity<TextInput>,
    wf_show_all_presets: bool,
    wf_all_worktrees: bool,
    wf_custom_cmd_input: Entity<TextInput>,
    wf_cmd_label_input: Entity<TextInput>,
    wf_show_save_cmd: bool,
    wf_cmd_save_to_repo: bool,
    wf_cmd_run_target: CommandRunTarget,
    wf_cmd_editing: Option<(CommandPresetScope, usize, CommandPreset)>,
    wf_req_docs: Vec<RequirementDocItem>,
    wf_req_docs_for: Option<String>,
    wf_selected_doc: Option<PathBuf>,
    wf_selected_doc_preview: Option<String>,

    // --- Tab 2: Knowledge Hub ---
    kn_search_input: Entity<TextInput>,
    kn_category_filter: Option<String>,
    kn_loading: bool,
    kn_stats: KnowledgeStats,
    kn_docs: Vec<KnowledgeDocMeta>,
    kn_page: usize,
    kn_hits: Vec<KnowledgeSearchHit>,
    kn_selected_path: Option<String>,
    kn_active_doc: Option<KnowledgeDocContent>,
    kn_md_view: Option<MarkdownView>,
    kn_scroll_handle: ScrollHandle,
    kn_show_new_form: bool,
    kn_new_path_input: Entity<TextInput>,
    kn_new_body_input: Entity<TextInput>,

    // --- Tab 3: CodeGraph Explorer ---
    cg_perspective: CodeGraphPerspective,
    cg_search_input: Entity<TextInput>,
    cg_stats: Option<IndexStats>,
    cg_overview: Option<ProjectOverview>,
    cg_symbols: Vec<SymbolHit>,
    cg_endpoints: Vec<SymbolHit>,
    cg_tables: Vec<SqlTableSummary>,
    cg_selected_title: SharedString,
    cg_active_markdown: String,
    cg_active_def_path: Option<PathBuf>,
    cg_md_view: Option<MarkdownView>,
    cg_scroll_handle: ScrollHandle,

    // --- Tab 4: Plugins & Extensions ---
    external_plugins: Vec<ExternalPluginRecord>,
    probed_tools: HashMap<String, Vec<ExternalToolSpec>>,
}

impl AiWorkspaceView {
    /// Build the workspace tabs with separate, multiline requirement and document drafts.
    pub fn new(context: RepositoryViewContext, cx: &mut Context<Self>) -> Self {
        let state_entity = gitspace_state(cx);
        let workdir = context.repository.workdir().to_path_buf();
        let needs_refresh = state_entity.read(cx).workspace_for_path(&workdir).is_none();
        if needs_refresh {
            refresh_workspace_for(&workdir, None, cx);
        }

        let observe = cx.observe(&state_entity, |this, _, cx| {
            this.consume_pending_sidebar_intent(cx);
            this.reload_active_tab(cx);
        });

        let mk_input = |placeholder: &'static str, cx: &mut Context<Self>| {
            cx.new(|cx| {
                TextInput::new_inert(
                    TextInputOptions {
                        placeholder: placeholder.into(),
                        ..TextInputOptions::default()
                    },
                    cx,
                )
            })
        };

        let mk_body = |placeholder: &'static str, cx: &mut Context<Self>| {
            cx.new(|cx| {
                let mut input = TextInput::new_inert(
                    TextInputOptions {
                        placeholder: placeholder.into(),
                        multiline: true,
                        soft_wrap: true,
                        min_lines: 5,
                        ..TextInputOptions::default()
                    },
                    cx,
                );
                input.set_scrollable(ScrollHandle::new(), 240.0, cx);
                input
            })
        };
        let wf_search_input = mk_input("搜索需求 ID / 简称 / 业务域…", cx);
        let wf_search_sub = cx.subscribe(&wf_search_input, |this, _, _: &TextInputChanged, cx| {
            this.reload_workflow_async(cx);
        });
        let wf_new_short_input = mk_input("需求简称（如 工序盘点锁优化）", cx);
        let wf_new_domains_input = mk_input("业务域（逗号分隔，如 mes, wms, quality）", cx);
        let wf_new_desc_input = mk_body("需求背景、边界约束或验收口径（可选）", cx);
        let wf_custom_cmd_input = mk_input("输入命令，按回车运行", cx);
        let wf_cmd_dir_input = mk_input("留空跟随所选目录，也可填相对或绝对路径", cx);
        let wf_cmd_label_input = mk_input("命令名称（可选）", cx);

        let kn_search_input = mk_input("中文全文 / FTS5 检索知识库文档…", cx);
        let kn_search_sub = cx.subscribe(&kn_search_input, |this, _, _: &TextInputChanged, cx| {
            this.reload_knowledge_async(false, cx);
        });
        let kn_new_path_input = mk_input("相对路径（如 knowledge/notes/deploy-guide.md）", cx);
        let kn_new_body_input = mk_body("输入 Markdown / SQL / Mermaid 正文内容…", cx);

        let cg_search_input = mk_input("检索符号、REST 路由、SQL 表名…", cx);
        let cg_search_sub = cx.subscribe(&cg_search_input, |this, _, _: &TextInputChanged, cx| {
            if this.cg_perspective != CodeGraphPerspective::Overview {
                this.reload_codegraph_list_async(cx);
            }
        });

        let kn_scroll_handle = ScrollHandle::new();
        let kn_md_view = context.window.create_markdown_view(cx).ok();
        if let Some(ref mv) = kn_md_view {
            mv.set_text_style(MarkdownTextStyle::Document, cx);
            mv.set_scroll_handle(Some(kn_scroll_handle.clone()), cx);
        }

        let cg_scroll_handle = ScrollHandle::new();
        let cg_md_view = context.window.create_markdown_view(cx).ok();
        if let Some(ref mv) = cg_md_view {
            mv.set_text_style(MarkdownTextStyle::Document, cx);
            mv.set_scroll_handle(Some(cg_scroll_handle.clone()), cx);
        }

        let mut view = Self {
            context,
            state_entity,
            _observe: observe,
            _wf_search_sub: wf_search_sub,
            _kn_search_sub: kn_search_sub,
            _cg_search_sub: cg_search_sub,
            active_tab: WorkspaceTab::from_env(),
            is_busy: false,
            notice: None,
            pane_drag: None,
            wf_status_filter: "with_worktrees".to_string(),
            wf_search_input,
            wf_generation: 0,
            wf_requirements: Vec::new(),
            wf_selected_req_id: None,
            wf_show_create_form: false,
            wf_new_short_input,
            wf_new_domains_input,
            wf_new_desc_input,
            wf_selected_repos: BTreeSet::new(),
            wf_preview: None,
            wf_cmd_target_repo: None,
            wf_cmd_dir_input,
            wf_show_all_presets: false,
            wf_all_worktrees: false,
            wf_custom_cmd_input,
            wf_cmd_label_input,
            wf_show_save_cmd: false,
            wf_cmd_save_to_repo: true,
            wf_cmd_run_target: CommandRunTarget::Embedded,
            wf_cmd_editing: None,
            wf_req_docs: Vec::new(),
            wf_req_docs_for: None,
            wf_selected_doc: None,
            wf_selected_doc_preview: None,
            kn_search_input,
            kn_category_filter: None,
            kn_loading: false,
            kn_stats: KnowledgeStats::default(),
            kn_docs: Vec::new(),
            kn_page: 0,
            kn_hits: Vec::new(),
            kn_selected_path: None,
            kn_active_doc: None,
            kn_md_view,
            kn_scroll_handle,
            kn_show_new_form: false,
            kn_new_path_input,
            kn_new_body_input,
            cg_perspective: CodeGraphPerspective::Overview,
            cg_search_input,
            cg_stats: None,
            cg_overview: None,
            cg_symbols: Vec::new(),
            cg_endpoints: Vec::new(),
            cg_tables: Vec::new(),
            cg_selected_title: "多仓代码图谱全景".into(),
            cg_active_markdown: String::new(),
            cg_active_def_path: None,
            cg_md_view,
            cg_scroll_handle,
            external_plugins: Vec::new(),
            probed_tools: HashMap::new(),
        };
        view.consume_pending_sidebar_intent(cx);
        view.reload_active_tab(cx);
        view
    }

    /// Route the sidebar's new requirement action through the same draft-aware form as the tab.
    fn consume_pending_sidebar_intent(&mut self, cx: &mut Context<Self>) {
        let wd = self.context.repository.workdir().to_path_buf();
        let (open_new, tab_opt, synced_req) = self.state_entity.update(cx, |s, _| {
            let open_new = std::mem::take(&mut s.pending_open_new_req);
            let tab = s.pending_workspace_tab.take();
            let req = s
                .workspace_for_path(&wd)
                .and_then(|ws| s.selected_req.get(&ws.config.id).cloned());
            (open_new, tab, req)
        });
        if let Some(tab) = tab_opt {
            self.active_tab = match tab {
                "knowledge" => WorkspaceTab::Knowledge,
                "codegraph" => WorkspaceTab::CodeGraph,
                "plugins" => WorkspaceTab::Plugins,
                _ => WorkspaceTab::Workflow,
            };
        }
        if let Some(req_id) = synced_req {
            if self.wf_selected_req_id.as_deref() != Some(req_id.as_str()) {
                self.wf_selected_req_id = Some(req_id);
                self.wf_preview = None;
                self.select_command_repo(None, cx);
            }
        }
        if open_new {
            self.active_tab = WorkspaceTab::Workflow;
            if !self.wf_show_create_form {
                self.toggle_new_requirement(cx);
            }
        }
    }

    /// Initialize an empty body from current settings only when its form opens.
    fn prefill_new_body(input: &Entity<TextInput>, body: Option<String>, cx: &mut Context<Self>) {
        if let Some(body) = body {
            input.update(cx, |i, cx| i.set_text(body, cx));
        }
    }

    /// Closing only hides the form; successful creation clears the fields.
    fn toggle_new_requirement(&mut self, cx: &mut Context<Self>) {
        self.wf_show_create_form = !self.wf_show_create_form;
        if self.wf_show_create_form {
            let rule = &self.state_entity.read(cx).settings.workflow_rule;
            let body = gitspace_workspace::WorkflowConfigRule::prefill(
                &rule.requirement_template,
                self.wf_new_desc_input.read(cx).text(),
            );
            Self::prefill_new_body(&self.wf_new_desc_input, body.map(str::to_owned), cx);
        }
        cx.notify();
    }

    /// The document template seeds the body, never a destination or existing document.
    fn toggle_new_document(&mut self, cx: &mut Context<Self>) {
        self.kn_show_new_form = !self.kn_show_new_form;
        if self.kn_show_new_form {
            let rule = &self.state_entity.read(cx).settings.workflow_rule;
            let body = gitspace_workspace::WorkflowConfigRule::prefill(
                &rule.document_template,
                self.kn_new_body_input.read(cx).text(),
            );
            Self::prefill_new_body(&self.kn_new_body_input, body.map(str::to_owned), cx);
        }
        cx.notify();
    }

    fn active_workspace(&self, cx: &App) -> Option<CachedWorkspace> {
        let wd = self.context.repository.workdir();
        self.state_entity.read(cx).workspace_for_path(wd).cloned()
    }

    fn switch_tab(&mut self, tab: WorkspaceTab, cx: &mut Context<Self>) {
        if self.active_tab != tab {
            self.active_tab = tab;
            self.notice = None;
        }
        self.reload_active_tab(cx);
    }

    fn reload_active_tab(&mut self, cx: &mut Context<Self>) {
        match self.active_tab {
            WorkspaceTab::Workflow => self.reload_workflow_async(cx),
            WorkspaceTab::Knowledge => self.reload_knowledge_async(false, cx),
            WorkspaceTab::CodeGraph => self.reload_codegraph_list_async(cx),
            WorkspaceTab::Plugins => self.reload_plugins(cx),
        }
    }

    // =========================================================================
    // Tab 1: Workflow Engine Async Handlers
    // =========================================================================

    /// Suppress late results when users type quickly or clear the active search.
    fn reload_workflow_async(&mut self, cx: &mut Context<Self>) {
        self.wf_generation+=1;
        let generation=self.wf_generation;
        let Some(ws) = self.active_workspace(cx) else {
            cx.notify();
            return;
        };
        let (wf_rule, praxis_rel) = {
            let s = self.state_entity.read(cx);
            (
                s.settings.workflow_rule.clone(),
                s.settings.aggregation_rule.praxis_db_rel_path.clone(),
            )
        };
        let status_filter = self.wf_status_filter.clone();
        let query = self.wf_search_input.read(cx).text().trim().to_string();

        cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            let res = cx
                .background_executor()
                .spawn(async move {
                    let db = default_workflow_db_path(&ws.config.id, &ws.config.root_dir);
                    let store = WorkflowStore::open(&db)?;
                    list_merged_requirements(
                        &store,
                        &ws.config,
                        &wf_rule,
                        &praxis_rel,
                        Some(&status_filter),
                        (!query.is_empty()).then_some(query.as_str()),
                        120,
                    )
                })
                .await;

            let _ = this.update(cx, |this, cx| {
                if generation!=this.wf_generation {return;}
                if let Ok(list) = res {
                    let still_ok = this
                        .wf_selected_req_id
                        .as_ref()
                        .is_some_and(|id| list.iter().any(|r| &r.req_id == id));
                    if !still_ok && (this.wf_selected_req_id.is_some() || !list.is_empty()) {
                        this.wf_selected_req_id = list.first().map(|r| r.req_id.clone());
                        this.wf_preview = None;
                        this.select_command_repo(None, cx);
                    }
                    this.wf_requirements = list;
                    this.reload_selected_req_docs_async(cx);
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn reload_selected_req_docs_async(&mut self, cx: &mut Context<Self>) {
        let Some(ws) = self.active_workspace(cx) else { return };
        let req_doc_cfg = self.state_entity.read(cx).settings.requirement_docs.clone();
        if !req_doc_cfg.enabled {
            self.wf_req_docs.clear();
            self.wf_req_docs_for = None;
            return;
        }
        let Some(req) = self
            .wf_selected_req_id
            .as_deref()
            .and_then(|id| self.wf_requirements.iter().find(|r| r.req_id == id))
            .cloned()
        else {
            self.wf_req_docs.clear();
            self.wf_req_docs_for = None;
            return;
        };
        let req_id = req.req_id.clone();
        let ws_root = ws.config.root_dir.clone();
        let ws_id = ws.config.id.clone();
        let task_dir = req
            .worktrees
            .first()
            .and_then(|w| w.worktree_path.parent().map(std::path::Path::to_path_buf));
        self.wf_req_docs_for = Some(req_id.clone());

        cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            let docs = cx
                .background_executor()
                .spawn(async move {
                    let db = default_workflow_db_path(&ws_id, &ws_root);
                    let registered: Vec<String> = WorkflowStore::open(&db)
                        .ok()
                        .and_then(|st| st.list_artifacts_for_req(&req_id).ok())
                        .unwrap_or_default()
                        .into_iter()
                        .map(|a| a.rel_path)
                        .collect();
                    discover_requirement_docs(&ws_root, &req_id, task_dir.as_deref(), &registered, &req_doc_cfg)
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.wf_req_docs = docs;
                if let Some(sel) = &this.wf_selected_doc {
                    if !this.wf_req_docs.iter().any(|d| &d.abs_path == sel) {
                        this.wf_selected_doc = None;
                        this.wf_selected_doc_preview = None;
                    }
                }
                if this.wf_selected_doc.is_none() {
                    if let Some(first) = this.wf_req_docs.first().cloned() {
                        this.open_wf_doc_preview(first.abs_path, cx);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn open_wf_doc_preview(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        self.wf_selected_doc = Some(path.clone());
        self.wf_selected_doc_preview = None;
        cx.notify();
        cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            let content = cx
                .background_executor()
                .spawn(async move { read_requirement_doc_preview(&path, 32 * 1024) })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.wf_selected_doc_preview = Some(match content {
                    Ok((txt, truncated)) => {
                        if truncated {
                            format!("{txt}\n\n…（文档较大，已截断预览，点击「编辑」打开完整文件）")
                        } else {
                            txt
                        }
                    }
                    Err(e) => format!("读取文档失败：{e}"),
                });
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn launch_agent_for_dir(&mut self, target_dir: PathBuf, cx: &mut Context<Self>) {
        let (agent_opt, ext_term) = {
            let s = self.state_entity.read(cx);
            (
                s.settings.default_ai_agent().cloned(),
                s.settings.external_terminal_app.clone(),
            )
        };
        let Some(agent) = agent_opt else {
            self.notice = Some((false, "请在「审阅与 Agent」启用默认 Agent".into()));
            cx.notify();
            return;
        };
        match agent.mode {
            AiAgentLaunchMode::InteractiveTerminal | AiAgentLaunchMode::CliPrompt => {
                let cmd = format_agent_command_line(&agent, &target_dir, None);
                if self
                    .context
                    .window
                    .open_terminal_with_command(&self.context.repository, &target_dir, &cmd, cx)
                    .is_ok()
                {
                    self.notice = Some((true, format!("已在内置终端启动 {}（{}）", agent.name, cmd).into()));
                    cx.notify();
                    return;
                }
                match launch_agent_externally(&agent, &target_dir, None, &ext_term) {
                    Ok(msg) => self.notice = Some((true, msg.into())),
                    Err(e) => self.notice = Some((false, format!("启动 {} 失败：{e}", agent.name).into())),
                }
            }
            AiAgentLaunchMode::DesktopApp => {
                match launch_agent_externally(&agent, &target_dir, None, &ext_term) {
                    Ok(msg) => self.notice = Some((true, msg.into())),
                    Err(e) => self.notice = Some((false, format!("启动 {} 失败：{e}", agent.name).into())),
                }
            }
        }
        cx.notify();
    }

    /// Submit the edited description literally; a cleared template must stay cleared.
    fn create_requirement_async(&mut self, cx: &mut Context<Self>) {
        let Some(ws) = self.active_workspace(cx) else { return };
        let short_name = self.wf_new_short_input.read(cx).text().trim().to_string();
        if short_name.is_empty() {
            self.notice = Some((false, "请先填写需求简称".into()));
            cx.notify();
            return;
        }
        let domains: Vec<String> = self
            .wf_new_domains_input
            .read(cx)
            .text()
            .split([',', '，'])
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .collect();
        let desc = self.wf_new_desc_input.read(cx).text().to_string();
        let (wf_rule, praxis_rel, extra_dirs, enabled_map) = {
            let s = self.state_entity.read(cx);
            (
                s.settings.workflow_rule.clone(),
                s.settings.aggregation_rule.praxis_db_rel_path.clone(),
                s.settings.external_plugin_dirs.clone(),
                s.settings.enabled_plugins.clone(),
            )
        };

        self.is_busy = true;
        cx.notify();

        cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            let res = cx
                .background_executor()
                .spawn(async move {
                    let db = default_workflow_db_path(&ws.config.id, &ws.config.root_dir);
                    let store = WorkflowStore::open(&db).map_err(|e| e.to_string())?;
                    let legacy_ids = collect_legacy_praxis_ids(&ws.config, &praxis_rel);
                    let created = store
                        .create_requirement(
                            &ws.config.id,
                            &wf_rule,
                            &legacy_ids,
                            CreateRequirementInput {
                                short_name,
                                description: desc,
                                domains,
                                systems: vec![ws.config.id.clone()],
                                ..Default::default()
                            },
                        )
                        .map_err(|e| e.to_string())?;
                    let ext_plugins = discover_external_plugins(
                        Some(&ws.config.root_dir),
                        &extra_dirs,
                        &enabled_map,
                    );
                    let _ = dispatch_lifecycle_hook(
                        &ext_plugins,
                        LifecycleHookEvent::RequirementCreated,
                        &serde_json::json!({
                            "workspace_id": ws.config.id,
                            "req_id": created.req_id,
                            "short_name": created.short_name,
                        }),
                    );
                    Ok::<_, String>(created)
                })
                .await;

            let _ = this.update(cx, |this, cx| {
                this.is_busy = false;
                match res {
                    Ok(created) => {
                        this.wf_show_create_form = false;
                        this.wf_new_short_input.update(cx, |i, cx| i.set_text("", cx));
                        this.wf_new_domains_input.update(cx, |i, cx| i.set_text("", cx));
                        this.wf_new_desc_input.update(cx, |i, cx| i.set_text("", cx));
                        this.wf_selected_req_id = Some(created.req_id.clone());
                        this.select_command_repo(None, cx);
                        this.wf_status_filter = "all".to_string();
                        this.wf_preview = None;
                        this.notice = Some((
                            true,
                            format!("已创建需求 {} · {}（接下来可勾选子仓一键创建工作树）", created.req_id, created.short_name).into(),
                        ));
                        this.reload_workflow_async(cx);
                    }
                    Err(e) => {
                        this.notice = Some((false, format!("创建需求失败：{e}").into()));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn update_req_status_async(
        &mut self,
        req_id: String,
        new_status: Option<String>,
        new_acceptance: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let Some(ws) = self.active_workspace(cx) else { return };
        let (praxis_rel, ext_dirs, enabled_plugins) = {
            let s = self.state_entity.read(cx);
            (
                s.settings.aggregation_rule.praxis_db_rel_path.clone(),
                s.settings.external_plugin_dirs.clone(),
                s.settings.enabled_plugins.clone(),
            )
        };
        self.is_busy = true;
        cx.notify();

        cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            let res = cx
                .background_executor()
                .spawn(async move {
                    let db = default_workflow_db_path(&ws.config.id, &ws.config.root_dir);
                    let store = WorkflowStore::open(&db).map_err(|e| e.to_string())?;
                    if store
                        .get_native_requirement(&req_id)
                        .map_err(|e| e.to_string())?
                        .is_none()
                    {
                        let _ = store.import_from_praxis(&ws.config, &praxis_rel, Some(&req_id));
                    }
                    let updated = store
                        .update_requirement(UpdateRequirementInput {
                            req_id,
                            status: new_status,
                            acceptance_status: new_acceptance,
                            ..Default::default()
                        })
                        .map_err(|e| e.to_string())?;
                    let ext_plugins = discover_external_plugins(
                        Some(&ws.config.root_dir),
                        &ext_dirs,
                        &enabled_plugins,
                    );
                    let _ = dispatch_lifecycle_hook(
                        &ext_plugins,
                        LifecycleHookEvent::RequirementUpdated,
                        &serde_json::json!({
                            "workspace_id": ws.config.id,
                            "req_id": updated.req_id,
                            "title": updated.title,
                            "status": updated.status,
                            "acceptance_status": updated.acceptance_status,
                        }),
                    );
                    Ok::<_, String>(updated)
                })
                .await;

            let _ = this.update(cx, |this, cx| {
                this.is_busy = false;
                match res {
                    Ok(updated) => {
                        this.notice = Some((
                            true,
                            format!(
                                "已更新 {}：{} · {}",
                                updated.req_id, updated.status_label_zh, updated.acceptance_label_zh
                            )
                            .into(),
                        ));
                        this.reload_workflow_async(cx);
                    }
                    Err(e) => {
                        this.notice = Some((false, format!("更新需求状态失败：{e}").into()));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn import_praxis_async(&mut self, only_req_id: Option<String>, cx: &mut Context<Self>) {
        let Some(ws) = self.active_workspace(cx) else { return };
        let praxis_rel = self
            .state_entity
            .read(cx)
            .settings
            .aggregation_rule
            .praxis_db_rel_path
            .clone();
        self.is_busy = true;
        cx.notify();

        cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            let res = cx
                .background_executor()
                .spawn(async move {
                    let db = default_workflow_db_path(&ws.config.id, &ws.config.root_dir);
                    let store = WorkflowStore::open(&db)?;
                    store.import_from_praxis(&ws.config, &praxis_rel, only_req_id.as_deref())
                })
                .await;

            let _ = this.update(cx, |this, cx| {
                this.is_busy = false;
                match res {
                    Ok(rep) => {
                        this.notice = Some((
                            true,
                            format!(
                                "已从外部账本导入 {} 条需求与 {} 个工作树绑定（跳过 {} 条已存在）",
                                rep.imported_requirements, rep.imported_worktrees, rep.skipped_existing
                            )
                            .into(),
                        ));
                        this.reload_workflow_async(cx);
                    }
                    Err(e) => {
                        this.notice = Some((false, format!("导入外部历史需求失败：{e}").into()));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn preview_worktrees_async(&mut self, req: WorkflowRequirement, cx: &mut Context<Self>) {
        let Some(ws) = self.active_workspace(cx) else { return };
        let repos: Vec<String> = self.wf_selected_repos.iter().cloned().collect();
        if repos.is_empty() {
            self.notice = Some((false, "请先勾选至少一个子仓库".into()));
            cx.notify();
            return;
        }
        let wf_rule = self.state_entity.read(cx).settings.workflow_rule.clone();
        self.is_busy = true;
        cx.notify();

        cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            let res = cx
                .background_executor()
                .spawn(async move {
                    preview_worktrees(&ws.config, &req.req_id, &req.short_name, &repos, &wf_rule)
                })
                .await;

            let _ = this.update(cx, |this, cx| {
                this.is_busy = false;
                match res {
                    Ok(plan) => {
                        this.wf_preview = Some(plan);
                        this.notice = Some((true, "已生成跨仓工作树创建预览，核对无误后点击确认创建".into()));
                    }
                    Err(e) => {
                        this.notice = Some((false, format!("生成预览失败：{e}").into()));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn create_worktrees_async(&mut self, req_id: String, cx: &mut Context<Self>) {
        let Some(ws) = self.active_workspace(cx) else { return };
        let repos: Vec<String> = self.wf_selected_repos.iter().cloned().collect();
        if repos.is_empty() {
            self.notice = Some((false, "请先勾选至少一个子仓库".into()));
            cx.notify();
            return;
        }
        let (wf_rule, praxis_rel, extra_dirs, enabled_map) = {
            let s = self.state_entity.read(cx);
            (
                s.settings.workflow_rule.clone(),
                s.settings.aggregation_rule.praxis_db_rel_path.clone(),
                s.settings.external_plugin_dirs.clone(),
                s.settings.enabled_plugins.clone(),
            )
        };
        let wd = self.context.repository.workdir().to_path_buf();
        self.is_busy = true;
        self.notice = Some((true, "正在同步模板并创建跨仓隔离工作树…".into()));
        cx.notify();

        cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            let res = cx
                .background_executor()
                .spawn(async move {
                    let db = default_workflow_db_path(&ws.config.id, &ws.config.root_dir);
                    let store = WorkflowStore::open(&db).map_err(|e| e.to_string())?;
                    let outcomes = create_worktrees_for_requirement(
                        &store,
                        &ws.config,
                        &req_id,
                        &repos,
                        &wf_rule,
                        &praxis_rel,
                        None,
                        None,
                    )
                    .map_err(|e| e.to_string())?;
                    let ext_plugins = discover_external_plugins(
                        Some(&ws.config.root_dir),
                        &extra_dirs,
                        &enabled_map,
                    );
                    let _ = dispatch_lifecycle_hook(
                        &ext_plugins,
                        LifecycleHookEvent::WorktreeCreated,
                        &serde_json::json!({
                            "workspace_id": ws.config.id,
                            "req_id": req_id,
                            "outcomes": outcomes,
                        }),
                    );
                    Ok::<_, String>(outcomes)
                })
                .await;

            let _ = this.update(cx, |this, cx| {
                this.is_busy = false;
                match res {
                    Ok(outcomes) => {
                        let ok_cnt = outcomes.iter().filter(|o| o.ok).count();
                        this.wf_preview = None;
                        this.wf_selected_repos.clear();
                        this.notice = Some((
                            ok_cnt == outcomes.len(),
                            format!("跨仓工作树创建完成：{ok_cnt}/{} 仓成功", outcomes.len()).into(),
                        ));
                        refresh_workspace_for(&wd, None, cx);
                        this.reload_workflow_async(cx);
                    }
                    Err(e) => {
                        this.notice = Some((false, format!("创建工作树失败：{e}").into()));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    // =========================================================================
    // Tab 2: Knowledge Hub Async Handlers
    // =========================================================================

    /// Fetch list metadata separately from bounded full-text hits.
    fn reload_knowledge_async(&mut self, force_reindex: bool, cx: &mut Context<Self>) {
        let Some(ws) = self.active_workspace(cx) else {
            cx.notify();
            return;
        };
        if self.kn_loading && !force_reindex {
            return;
        }
        let query = self.kn_search_input.read(cx).text().trim().to_string();
        let cat_filter = self.kn_category_filter.clone();
        self.kn_loading = true;
        if force_reindex || self.kn_docs.is_empty() {
            self.is_busy = true;
        }
        cx.notify();

        cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            let res = cx
                .background_executor()
                .spawn(async move {
                    let db = default_knowledge_db_path(&ws.config.id, &ws.config.root_dir);
                    let mut store = KnowledgeStore::open(&db).map_err(|e| e.to_string())?;
                    let mut stats = store.stats(&ws.config.id).map_err(|e| e.to_string())?;
                    if force_reindex || stats.total_docs == 0 || store.needs_inventory().map_err(|e| e.to_string())? {
                        stats = store
                            .index_workspace(&ws.config, false)
                            .map_err(|e| e.to_string())?;
                    }
                    let docs = if query.is_empty() {
                        store.list_docs(&ws.config.id, cat_filter.as_deref(), None, 0)
                            .map_err(|e| e.to_string())?
                    } else {
                        Vec::new()
                    };
                    let hits = if query.is_empty() {
                        Vec::new()
                    } else {
                        store
                            .search(&ws.config.id, &query, cat_filter.as_deref(), 60)
                            .map_err(|e| e.to_string())?
                    };
                    Ok::<_, String>((stats, docs, hits))
                })
                .await;

            let _ = this.update(cx, |this, cx| {
                this.kn_loading = false;
                this.is_busy = false;
                match res {
                    Ok((stats, docs, hits)) => {
                        if force_reindex {
                            this.notice = Some((
                                true,
                                format!(
                                    "知识库索引完成：共 {} 篇（新增/更新 {} · 耗时 {} ms）",
                                    stats.total_docs, stats.indexed_docs, stats.duration_ms
                                )
                                .into(),
                            ));
                        }
                        this.kn_stats = stats;
                        this.kn_page = 0;
                        this.kn_docs = docs;
                        this.kn_hits = hits;

                        let need_auto_open = this.kn_selected_path.is_none();
                        if need_auto_open {
                            let preferred_md = this
                                .kn_docs
                                .iter()
                                .find(|d| {
                                    d.kind == "markdown"
                                        && (d.category == "系统画像"
                                            || d.category == "业务域"
                                            || d.category == "测试")
                                })
                                .or_else(|| this.kn_docs.iter().find(|d| d.kind == "markdown"))
                                .or_else(|| this.kn_docs.first())
                                .map(|d| d.rel_path.clone());
                            if let Some(first_path) = this
                                .kn_hits
                                .first()
                                .map(|h| h.rel_path.clone())
                                .or(preferred_md)
                            {
                                this.open_knowledge_doc_async(first_path, cx);
                            }
                        }
                    }
                    Err(e) => {
                        this.notice = Some((false, format!("加载知识库索引失败：{e}").into()));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn open_knowledge_doc_async(&mut self, rel_path: String, cx: &mut Context<Self>) {
        let Some(ws) = self.active_workspace(cx) else { return };
        self.kn_selected_path = Some(rel_path.clone());
        self.kn_show_new_form = false;
        cx.notify();

        cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            let res = cx
                .background_executor()
                .spawn(async move {
                    let db = default_knowledge_db_path(&ws.config.id, &ws.config.root_dir);
                    let store = KnowledgeStore::open(&db)?;
                    store.read_doc(&ws.config, &rel_path, None, Some(1500))
                })
                .await;

            let _ = this.update(cx, |this, cx| {
                match res {
                    Ok(doc) => {
                        if let Some(ref mv) = this.kn_md_view {
                            mv.set_source(doc.preview_markdown.clone(), cx);
                        }
                        this.kn_active_doc = Some(doc);
                    }
                    Err(e) => {
                        this.notice = Some((false, format!("读取知识文档失败：{e}").into()));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn save_new_knowledge_doc_async(&mut self, cx: &mut Context<Self>) {
        let Some(ws) = self.active_workspace(cx) else { return };
        let rel_path = self.kn_new_path_input.read(cx).text().trim().to_string();
        let content = self.kn_new_body_input.read(cx).text().to_string();
        if rel_path.is_empty() {
            self.notice = Some((false, "请输入相对路径（如 knowledge/notes/new.md）".into()));
            cx.notify();
            return;
        }
        let (ext_dirs, enabled_plugins) = {
            let s = self.state_entity.read(cx);
            (
                s.settings.external_plugin_dirs.clone(),
                s.settings.enabled_plugins.clone(),
            )
        };
        self.is_busy = true;
        cx.notify();

        cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            let res = cx
                .background_executor()
                .spawn(async move {
                    let db = default_knowledge_db_path(&ws.config.id, &ws.config.root_dir);
                    let mut store = KnowledgeStore::open(&db).map_err(|e| e.to_string())?;
                    let meta = store
                        .upsert_doc(&ws.config, &rel_path, &content)
                        .map_err(|e| e.to_string())?;
                    let ext_plugins = discover_external_plugins(
                        Some(&ws.config.root_dir),
                        &ext_dirs,
                        &enabled_plugins,
                    );
                    let _ = dispatch_lifecycle_hook(
                        &ext_plugins,
                        LifecycleHookEvent::KnowledgeUpdated,
                        &serde_json::json!({
                            "workspace_id": ws.config.id,
                            "rel_path": meta.rel_path,
                            "title": meta.title,
                            "line_count": meta.line_count,
                        }),
                    );
                    Ok::<_, String>(meta)
                })
                .await;

            let _ = this.update(cx, |this, cx| {
                this.is_busy = false;
                match res {
                    Ok(meta) => {
                        this.kn_show_new_form = false;
                        this.kn_new_path_input.update(cx, |i, cx| i.set_text("", cx));
                        this.kn_new_body_input.update(cx, |i, cx| i.set_text("", cx));
                        this.notice = Some((true, format!("已写入并索引文档：{}", meta.rel_path).into()));
                        this.reload_knowledge_async(false, cx);
                        this.open_knowledge_doc_async(meta.rel_path, cx);
                    }
                    Err(e) => {
                        this.notice = Some((false, format!("写入文档失败：{e}").into()));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    // =========================================================================
    // Tab 3: CodeGraph Explorer Async Handlers
    // =========================================================================

    /// Never open the built-in index while standalone CodeGraph owns analysis.
    fn reload_codegraph_list_async(&mut self, cx: &mut Context<Self>) {
        if !self.state_entity.read(cx).builtin_graph_enabled() {
            return;
        }
        let Some(ws) = self.active_workspace(cx) else {
            cx.notify();
            return;
        };
        let perspective = self.cg_perspective;
        let query = self.cg_search_input.read(cx).text().trim().to_string();

        cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            let res = cx
                .background_executor()
                .spawn(async move {
                    let db = default_codegraph_db_path(&ws.config.id, &ws.config.root_dir);
                    let mut store = CodeGraphStore::open(&db).map_err(|e| e.to_string())?;
                    if store.is_empty() {
                        let _ = store
                            .index_workspace(&ws.config, None, false)
                            .map_err(|e| e.to_string())?;
                    }
                    let stats = store.stats(&ws.config.id, Some(&ws.config));
                    let overview = build_project_overview(&mut store, &ws.config, false)
                        .map_err(|e| e.to_string())?;
                    let overview_md = render_overview_mermaid_markdown(&overview);

                    let syms = if perspective == CodeGraphPerspective::Symbols {
                        let q = if query.is_empty() { "Service" } else { query.as_str() };
                        search_symbols(&mut store, &ws.config, q, None, None, 60)
                            .map_err(|e| e.to_string())?
                    } else {
                        Vec::new()
                    };
                    let endpoints = if perspective == CodeGraphPerspective::Endpoints {
                        list_rest_endpoints(&store, (!query.is_empty()).then_some(query.as_str()), 80)
                    } else {
                        Vec::new()
                    };
                    let tables = if perspective == CodeGraphPerspective::SqlTables {
                        list_sql_tables(&store, (!query.is_empty()).then_some(query.as_str()), 80)
                    } else {
                        Vec::new()
                    };

                    Ok::<_, String>((stats, overview, overview_md, syms, endpoints, tables))
                })
                .await;

            let _ = this.update(cx, |this, cx| {
                if let Ok((stats, overview, overview_md, syms, endpoints, tables)) = res {
                    this.cg_stats = Some(stats);
                    this.cg_overview = Some(overview);
                    this.cg_symbols = syms;
                    this.cg_endpoints = endpoints;
                    this.cg_tables = tables;
                    if perspective == CodeGraphPerspective::Overview || this.cg_active_markdown.is_empty() {
                        this.cg_selected_title = "多仓代码图谱全景拓扑".into();
                        this.cg_active_def_path = None;
                        this.cg_active_markdown = overview_md.clone();
                        if let Some(ref mv) = this.cg_md_view {
                            mv.set_source(overview_md, cx);
                        }
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Honor plugin changes even if the selection came from an older view.
    fn inspect_codegraph_target_async(
        &mut self,
        target: String,
        title: String,
        def_path: Option<PathBuf>,
        cx: &mut Context<Self>,
    ) {
        if !self.state_entity.read(cx).builtin_graph_enabled() {
            return;
        }
        let Some(ws) = self.active_workspace(cx) else { return };
        self.cg_selected_title = title.into();
        self.cg_active_def_path = def_path;
        cx.notify();

        cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            let res = cx
                .background_executor()
                .spawn(async move {
                    let db = default_codegraph_db_path(&ws.config.id, &ws.config.root_dir);
                    let mut store = CodeGraphStore::open(&db).map_err(|e| e.to_string())?;
                    let report = analyze_symbol_impact(&mut store, &ws.config, &target, None)
                        .map_err(|e| e.to_string())?;
                    let md = render_impact_mermaid_markdown(&report);
                    let first_def = report.definitions.first().map(|d| PathBuf::from(&d.abs_path));
                    Ok::<_, String>((md, first_def))
                })
                .await;

            let _ = this.update(cx, |this, cx| {
                match res {
                    Ok((md, first_def)) => {
                        if this.cg_active_def_path.is_none() {
                            this.cg_active_def_path = first_def;
                        }
                        this.cg_active_markdown = md.clone();
                        if let Some(ref mv) = this.cg_md_view {
                            mv.set_source(md, cx);
                        }
                    }
                    Err(e) => {
                        this.notice = Some((false, format!("分析调用链路失败：{e}").into()));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    // =========================================================================
    // Tab 4: Plugins Handlers
    // =========================================================================

    fn reload_plugins(&mut self, cx: &mut Context<Self>) {
        let ws_root = self.active_workspace(cx).map(|w| w.config.root_dir);
        let (extra_dirs, enabled_map) = {
            let s = self.state_entity.read(cx);
            (
                s.settings.external_plugin_dirs.clone(),
                s.settings.enabled_plugins.clone(),
            )
        };
        self.external_plugins =
            discover_external_plugins(ws_root.as_deref(), &extra_dirs, &enabled_map);
        cx.notify();
    }

    fn probe_external_plugin_async(&mut self, plugin: ExternalPluginRecord, cx: &mut Context<Self>) {
        let pid = plugin.manifest.id.clone();
        self.is_busy = true;
        cx.notify();

        cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            let res = cx
                .background_executor()
                .spawn(async move { probe_external_plugin_tools(&plugin) })
                .await;

            let _ = this.update(cx, |this, cx| {
                this.is_busy = false;
                match res {
                    Ok(specs) => {
                        let cnt = specs.len();
                        this.probed_tools.insert(pid.clone(), specs);
                        this.notice = Some((
                            true,
                            format!("插件 `{pid}` 探测成功：发现 {cnt} 个 MCP 工具").into(),
                        ));
                    }
                    Err(e) => {
                        this.notice = Some((false, format!("探测插件 `{pid}` 失败：{e}").into()));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    // =========================================================================
    // Context Menus (Status, Acceptance, Worktree Terminal / Commands)
    // =========================================================================

    fn open_req_status_menu(
        &mut self,
        req_id: String,
        cur_status: String,
        bounds: Bounds<Pixels>,
        cx: &mut Context<Self>,
    ) {
        let owner = cx.weak_entity();
        let mut items = vec![HostedMenuItem::Header("切换需求状态".into())];
        for &(code, label_zh) in REQUIREMENT_STATUSES {
            let o = owner.clone();
            let rid = req_id.clone();
            let mut item = HostedMenuItem::action(HostedAction::new(
                format!("{label_zh} ({code})"),
                move |cx| {
                    let _ = o.update(cx, |this, cx| {
                        this.update_req_status_async(rid.clone(), Some(code.to_string()), None, cx);
                    });
                },
            ));
            if cur_status == code {
                item = item.with_icon("icons/check.svg");
            }
            items.push(item);
        }
        let _ = self.context.window.open_menu(design::anchor_below(bounds), items, cx);
    }

    fn open_req_acceptance_menu(
        &mut self,
        req_id: String,
        cur_acc: String,
        bounds: Bounds<Pixels>,
        cx: &mut Context<Self>,
    ) {
        let owner = cx.weak_entity();
        let mut items = vec![HostedMenuItem::Header("人工验收状态".into())];
        for &(code, label_zh) in ACCEPTANCE_STATUSES {
            let o = owner.clone();
            let rid = req_id.clone();
            let mut item = HostedMenuItem::action(HostedAction::new(label_zh, move |cx| {
                let _ = o.update(cx, |this, cx| {
                    this.update_req_status_async(rid.clone(), None, Some(code.to_string()), cx);
                });
            }));
            if cur_acc == code {
                item = item.with_icon("icons/check.svg");
            }
            items.push(item);
        }
        let _ = self.context.window.open_menu(design::anchor_below(bounds), items, cx);
    }

    fn open_worktree_actions_menu(
        &mut self,
        ws: &CachedWorkspace,
        repo_id: &str,
        wt_path: PathBuf,
        bounds: Bounds<Pixels>,
        cx: &mut Context<Self>,
    ) {
        let settings = self.state_entity.read(cx).settings.clone();
        let repo_cfg = ws.config.find_repo(repo_id);
        let repo_kind = repo_cfg.map(|r| r.kind.as_str()).unwrap_or("default");
        let typechecks = repo_cfg.map(|r| r.typecheck_commands.as_slice()).unwrap_or(&[]);
        let setups = repo_cfg
            .map(|r| r.worktree_setup_commands.as_slice())
            .unwrap_or(&[]);
        let pref_editor = resolve_editor_for_repo_kind(&settings, repo_kind);

        let mut items = vec![HostedMenuItem::Header(format!("终端与快捷命令 ({repo_id})").into())];
        items.extend(build_terminal_and_command_items_for_repo(
            wt_path.clone(),
            Some(&ws.config.id),
            Some(repo_id),
            repo_kind,
            typechecks,
            setups,
            &settings,
            Some(self.context.window.clone()),
            usize::MAX,
        ));
        items.push(HostedMenuItem::Separator);
        items.push(HostedMenuItem::Header("用本机软件打开工作树".into()));
        items.extend(build_open_with_app_items(
            wt_path,
            Some(&pref_editor),
            Some(&settings.backup_editor_app),
            Some(&settings.external_git_app),
            Some(self.context.window.clone()),
        ));

        let _ = self.context.window.open_menu(design::anchor_below(bounds), items, cx);
    }

    /// A different context must not inherit a directory or a pending preset update.
    fn select_command_repo(&mut self, repo: Option<String>, cx: &mut Context<Self>) {
        if repo.is_none() {
            self.wf_selected_repos.clear();
            self.wf_all_worktrees = false;
        }
        self.wf_cmd_target_repo = repo;
        self.wf_cmd_editing = None;
        self.wf_show_save_cmd = false;
        self.wf_show_all_presets = false;
        self.wf_cmd_save_to_repo = true;
        self.wf_cmd_dir_input.update(cx, |i, cx| i.set_text("", cx));
        self.wf_cmd_label_input.update(cx, |i, cx| i.set_text("", cx));
        self.wf_custom_cmd_input.update(cx, |i, cx| i.set_text("", cx));
        cx.notify();
    }

    /// Enter and the run button read the live inputs, not a render-time snapshot.
    fn run_custom_command(&self, base: &std::path::Path, cx: &mut Context<Self>) {
        let cmd = self.wf_custom_cmd_input.read(cx).text().trim().to_owned();
        let dir = self.wf_cmd_dir_input.read(cx).text().to_owned();
        let ext = self.state_entity.read(cx).settings.external_terminal_app.clone();
        let title = (!cmd.is_empty()).then(|| GitSpaceSettings::suggest_label_for_command(&cmd));
        execute_bound_command(base, &dir, Some(&cmd), title.as_deref(), self.wf_cmd_run_target,
            &ext, &self.context.window, cx);
    }

    /// Right-click context menu on a saved command preset chip (Run / cmux / Edit / Pin / Copy / Delete).
    fn open_preset_chip_menu(
        &mut self,
        resolved: ResolvedCommandPreset,
        cwd: PathBuf,
        ext_term: String,
        anchor: Point<Pixels>,
        cx: &mut Context<Self>,
    ) {
        let owner = cx.weak_entity();
        let ext_disp = {
            let d = app_display_name(&ext_term);
            if d.is_empty() { "Terminal".to_string() } else { d }
        };
        let preset = resolved.preset.clone();
        let cwd_emb = cwd.clone();
        let dir_emb = preset.working_dir.clone();
        let dir_ext = dir_emb.clone();
        let cmd_emb = preset.command.clone();
        let lbl_emb = preset.label.clone();
        let ext_emb = ext_term.clone();
        let win_emb = self.context.window.clone();

        let cwd_ext = cwd;
        let cmd_ext = preset.command.clone();
        let lbl_ext = preset.label.clone();
        let ext_ext = ext_term;
        let win_ext = self.context.window.clone();

        let cmd_copy = preset.command.clone();
        let win_copy = self.context.window.clone();

        let mut items = vec![
            HostedMenuItem::Header(
                format!("{} · {}", preset.label, resolved.scope.badge_zh()).into(),
            ),
            HostedMenuItem::action(HostedAction::new("在内置终端运行", move |cx| {
                execute_bound_command(
                    &cwd_emb,
                    &dir_emb,
                    Some(&cmd_emb),
                    Some(&lbl_emb),
                    CommandRunTarget::Embedded,
                    &ext_emb,
                    &win_emb,
                    cx,
                );
            }))
            .with_icon("icons/terminal.svg"),
            HostedMenuItem::action(HostedAction::new(
                format!("在外部终端 ({ext_disp}) 运行"),
                move |cx| {
                    execute_bound_command(
                        &cwd_ext,
                        &dir_ext,
                        Some(&cmd_ext),
                        Some(&lbl_ext),
                        CommandRunTarget::External,
                        &ext_ext,
                        &win_ext,
                        cx,
                    );
                },
            ))
            .with_icon("icons/open_external.svg"),
            HostedMenuItem::Separator,
        ];

        {
            let o_fill = owner.clone();
            let res_edit = resolved.clone();
            items.push(
                HostedMenuItem::action(HostedAction::new(
                    if res_edit.index.is_some() {
                        "编辑此命令预设"
                    } else {
                        "复制到输入框并保存为自定义预设"
                    },
                    move |cx| {
                        let _ = o_fill.update(cx, |this, cx| {
                            this.wf_custom_cmd_input
                                .update(cx, |i, cx| i.set_text(res_edit.preset.command.clone(), cx));
                            this.wf_cmd_dir_input
                                .update(cx, |i, cx| i.set_text(res_edit.preset.working_dir.clone(), cx));
                            this.wf_cmd_label_input
                                .update(cx, |i, cx| i.set_text(res_edit.preset.label.clone(), cx));
                            this.wf_cmd_run_target = res_edit.preset.target;
                            this.wf_cmd_save_to_repo =
                                matches!(res_edit.scope, CommandPresetScope::Repo(_));
                            this.wf_cmd_editing =
                                res_edit.index.map(|idx| (res_edit.scope.clone(), idx, res_edit.preset.clone()));
                            this.wf_show_save_cmd = true;
                            cx.notify();
                        });
                    },
                ))
                .with_icon("icons/pencil.svg"),
            );
        }

        if let Some(idx) = resolved.index {
            let o_pin = owner.clone();
            let sc_pin = resolved.scope.clone();
            let is_pinned = preset.pinned;
            let original = preset.clone();
            items.push(
                HostedMenuItem::action(HostedAction::new(
                    if is_pinned { "取消置顶" } else { "置顶优先显示" },
                    move |cx| {
                        let _ = o_pin.update(cx, |this, cx| {
                            this.change_commands("已更新置顶状态", cx, |cfg| {
                                cfg.ensure_command_current(&sc_pin, idx, &original)?;
                                cfg.toggle_pin_command_preset(&sc_pin, idx);
                                Ok(())
                            });
                        });
                    },
                ))
                .with_icon("icons/pin.svg"),
            );
        }

        items.push(
            HostedMenuItem::action(HostedAction::new("复制命令文本", move |cx| {
                cx.write_to_clipboard(ClipboardItem::new_string(cmd_copy.clone()));
                let _ = win_copy.notify("已复制命令到剪贴板", cx);
            }))
            .with_icon("icons/copy.svg"),
        );

        if let Some(idx) = resolved.index {
            let o_del = owner;
            let sc_del = resolved.scope;
            items.push(HostedMenuItem::Separator);
            items.push(
                HostedMenuItem::action(HostedAction::new("删除此命令预设", move |cx| {
                    let _ = o_del.update(cx, |this, cx| {
                        if this.change_commands("已删除命令", cx, |cfg| {
                            cfg.ensure_command_current(&sc_del, idx, &preset)?;
                            cfg.remove_command_preset(&sc_del, idx);
                            Ok(())
                        }) && this.wf_cmd_editing.as_ref().is_some_and(|(scope, _, _)| scope == &sc_del) {
                            this.cancel_command_edit(cx);
                        }
                    });
                }))
                .with_icon("icons/trash.svg"),
            );
        }

        let _ = self.context.window.open_menu(anchor, items, cx);
    }

    /// Dropdown menu of recently executed custom commands (click to fill into input bar).
    fn open_recent_commands_menu(
        &mut self,
        bounds: Bounds<Pixels>,
        cx: &mut Context<Self>,
    ) {
        let recents = self.state_entity.read(cx).settings.recent_commands.clone();
        let owner = cx.weak_entity();
        let mut items = vec![HostedMenuItem::Header("最近运行过的命令（点击填入输入框）".into())];
        if recents.is_empty() {
            items.push(HostedMenuItem::Header("暂无历史记录".into()));
        } else {
            for recent in recents {
                let (cmd, binding) = recent.parts();
                let short: String = cmd.chars().take(54).collect();
                let label = if cmd.chars().count() > 54 {
                    format!("{short}…")
                } else {
                    short
                };
                let o = owner.clone();
                let c_fill = cmd.to_owned();
                let dir = binding.to_owned();
                let label = if dir.is_empty() { label } else { format!("{label} · {dir}") };
                items.push(
                    HostedMenuItem::action(HostedAction::new(label, move |cx| {
                        let _ = o.update(cx, |this, cx| {
                            this.wf_custom_cmd_input
                                .update(cx, |i, cx| i.set_text(c_fill.clone(), cx));
                            this.wf_cmd_dir_input.update(cx, |i, cx| i.set_text(dir.clone(), cx));
                            this.wf_cmd_label_input.update(cx, |i, cx| i.set_text("", cx));
                            this.wf_cmd_editing = None;
                            this.wf_show_save_cmd = false;
                            cx.notify();
                        });
                    }))
                    .with_icon("icons/clock.svg"),
                );
            }
            let o_clr = owner;
            items.push(HostedMenuItem::Separator);
            items.push(
                HostedMenuItem::action(HostedAction::new("清空命令历史", move |cx| {
                    let _ = o_clr.update(cx, |this, cx| {
                        this.change_commands("已清空命令历史", cx, |cfg| {
                            cfg.recent_commands.clear();
                            Ok(())
                        });
                    });
                }))
                .with_icon("icons/trash.svg"),
            );
        }
        let _ = self.context.window.open_menu(design::anchor_below(bounds), items, cx);
    }

    /// Save (or update) the typed command as a persistent preset in `config.json`.
    fn save_current_command_preset(
        &mut self,
        ws_id: &str,
        repo_id: &str,
        repo_kind: &str,
        cx: &mut Context<Self>,
    ) {
        let command = self.wf_custom_cmd_input.read(cx).text().trim().to_string();
        if command.is_empty() {
            self.notice = Some((false, "请先在命令框中输入要保存的命令".into()));
            cx.notify();
            return;
        }
        let raw_label = self.wf_cmd_label_input.read(cx).text().trim().to_string();
        let label = if raw_label.is_empty() {
            GitSpaceSettings::suggest_label_for_command(&command)
        } else {
            raw_label
        };

        let target_scope = if self.wf_cmd_save_to_repo && !repo_id.is_empty() {
            CommandPresetScope::Repo(GitSpaceSettings::repo_preset_key(ws_id, repo_id))
        } else if let Some((CommandPresetScope::Stack(stack), _, _)) = &self.wf_cmd_editing {
            // A shared default may be displayed under a more specific stack.
            CommandPresetScope::Stack(stack.clone())
        } else {
            CommandPresetScope::Stack(repo_kind.to_string())
        };
        let editing = self.wf_cmd_editing.clone();
        let preset = CommandPreset {
            label,
            command,
            working_dir: self.wf_cmd_dir_input.read(cx).text().trim().to_owned(),
            target: self.wf_cmd_run_target,
            pinned: true,
        };
        if self.change_commands("已保存常用命令", cx, |cfg| {
            cfg.save_command_edit(&target_scope, editing.as_ref(), preset)
        }) {
            self.cancel_command_edit(cx);
        }
    }

    // =========================================================================
    // Rendering Helpers
    // =========================================================================

}

impl Render for AiWorkspaceView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = self.context.window.theme(cx);
        let ws_opt = self.active_workspace(cx);

        let mut tabs_bar = div().flex().items_center().gap(px(4.0));
        for &(tab, icon, label) in &[
            (WorkspaceTab::Workflow, "icons/git_worktree.svg", "需求与工作树"),
            (WorkspaceTab::Knowledge, "icons/file.svg", "知识库"),
            (WorkspaceTab::CodeGraph, "icons/code.svg", "代码图谱"),
            (WorkspaceTab::Plugins, "icons/box.svg", "插件与扩展"),
        ] {
            tabs_bar = tabs_bar.child(design::compact_action(
                format!("aiws_tab_{label}"),
                Some(icon),
                label,
                false,
                self.active_tab == tab,
                false,
                None,
                theme,
                cx,
                move |this, _, _, cx| this.switch_tab(tab, cx),
            ));
        }

        let ws_badge = ws_opt
            .as_ref()
            .map(|w| format!("{} · {} 仓", w.config.id, w.overview.repositories.len()))
            .unwrap_or_else(|| "未加载聚合工作区".to_string());

        let header = div()
            .h(px(38.0))
            .px_3()
            .flex_shrink_0()
            .border_b_1()
            .border_color(theme.colors.stroke.subtle)
            .bg(theme.colors.surface.raised)
            .flex()
            .items_center()
            .justify_between()
            .gap_3()
            .child(tabs_bar)
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.0))
                    .when(self.is_busy, |d| {
                        d.child(design::busy_spinner(
                            "aiws_busy",
                            theme.colors.accent.foreground,
                            13.0,
                        ))
                    })
                    .child(design::semantic_pill(ws_badge, theme.colors.status.info, theme))
                    .child(design::icon_toolbar_btn(
                        "aiws_refresh_btn",
                        "icons/refresh.svg",
                        "刷新当前 AI 工作区页签",
                        false,
                        theme,
                        cx,
                        |this, _, _, cx| this.reload_active_tab(cx),
                    )),
            );

        let mut root = div()
            .id("gitspace_ai_workspace_root")
            .size_full()
            .bg(theme.colors.surface.canvas)
            .text_color(theme.colors.foreground.primary)
            .flex()
            .flex_col()
            .child(header);

        if let Some((ok, ref msg)) = self.notice {
            let colors = if ok {
                theme.colors.status.success
            } else {
                theme.colors.status.danger
            };
            root = root.child(
                div()
                    .px_3()
                    .py(px(6.0))
                    .flex_shrink_0()
                    .bg(colors.background)
                    .border_b_1()
                    .border_color(colors.border)
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(
                        div()
                            .text_size(theme.ui_text(12.0))
                            .text_color(colors.foreground)
                            .child(msg.clone()),
                    )
                    .child(design::icon_toolbar_btn(
                        "aiws_notice_close",
                        "icons/generic_close.svg",
                        "关闭提示",
                        false,
                        theme,
                        cx,
                        |this, _, _, cx| {
                            this.notice = None;
                            cx.notify();
                        },
                    )),
            );
        }

        let body = match (&ws_opt, self.active_tab) {
            (_, WorkspaceTab::Plugins) => self.render_plugins_tab(cx),
            (Some(ws), WorkspaceTab::Workflow) => self.render_workflow_tab(ws, cx),
            (Some(ws), WorkspaceTab::Knowledge) => self.render_knowledge_tab(ws, cx),
            (_, WorkspaceTab::CodeGraph) if !self.state_entity.read(cx).builtin_graph_enabled() => div()
                .p_6()
                .text_color(theme.colors.foreground.secondary)
                .child("内置代码图谱已停用。请用独立 CodeGraph 并指定实际仓库路径。")
                .into_any_element(),
            (Some(ws), WorkspaceTab::CodeGraph) => self.render_codegraph_tab(ws, cx),
            (None, _) => div()
                .flex_1()
                .p_6()
                .text_size(theme.ui_text(13.0))
                .text_color(theme.colors.foreground.secondary)
                .child("正在加载聚合工作空间，或请通过顶部工作区切换器打开包含多子仓或 gitspace.toml 清单的项目根目录。")
                .into_any_element(),
        };

        root.child(body)
    }
}
