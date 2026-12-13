//! GitSpace v2 Unified AI Workspace View (`AI 工作区`).
//!
//! Brings together the four modular v2 pillars in one calm, native GPUI workspace:
//! 1. `需求与工作树` (`gitspace.workflow`)  — Complete smooth Praxis replacement + 1-click worktree terminal/command runner
//! 2. `知识库`       (`gitspace.knowledge`) — SQLite FTS5/CJK knowledge index + native `MarkdownView` (Mermaid & SQL)
//! 3. `代码图谱`     (`gitspace.codegraph`) — Multi-repo visual explorer (`全景拓扑`/`符号检索`/`REST 端点`/`SQL 表`) + Mermaid flowcharts
//! 4. `插件与扩展`   (`plugin-api`)         — Layer-1 built-in toggles + Layer-2 external `mcp-stdio`/`hook-cli` plugin host

use std::collections::{BTreeSet, HashMap};
use std::path::PathBuf;

use gitcomet_extension_api::{
    HostedAction, HostedMenuItem, MarkdownTextStyle, MarkdownView, RepositoryViewContext,
    ViewTarget,
};
use gitcomet_ui_kit::TextInputChanged;
use gitcomet_ui_kit::components::{TextInput, TextInputOptions};
use gitcomet_ui_kit::gpui::prelude::*;
use gitcomet_ui_kit::gpui::{
    AnyElement, App, AsyncApp, Bounds, ClipboardItem, ColorExt, Context, Entity, FontWeight,
    MouseButton, MouseDownEvent, Pixels, Point, ScrollHandle, SharedString, Subscription,
    WeakEntity, Window, div, px,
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
    builtin_plugins, default_global_plugins_dir, discover_external_plugins,
    dispatch_lifecycle_hook, probe_external_plugin_tools, scaffold_example_plugin,
};
use gitspace_workflow::{
    ACCEPTANCE_STATUSES, CreateRequirementInput, REQUIREMENT_STATUSES, UpdateRequirementInput,
    WorkflowRequirement, WorkflowStore, WorktreePreviewPlan, collect_legacy_praxis_ids,
    create_worktrees_for_requirement, default_workflow_db_path, list_merged_requirements,
    preview_worktrees,
};
use gitspace_workspace::{
    CommandPreset, CommandPresetScope, CommandRunTarget, GitSpaceSettings, ResolvedCommandPreset,
    app_display_name, resolve_editor_for_repo_kind,
};

use crate::design;
use crate::state::{
    CachedWorkspace, GitSpaceState, build_open_with_app_items,
    build_terminal_and_command_items_for_repo, execute_worktree_command, gitspace_state,
    notify_gitspace_changed, open_in_external_app, open_terminal_or_run_command,
    rebuild_codegraph_for, refresh_workspace_for,
};
use crate::{AI_REVIEW_VIEW, extension_id};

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
    wf_requirements: Vec<WorkflowRequirement>,
    wf_selected_req_id: Option<String>,
    wf_show_create_form: bool,
    wf_new_short_input: Entity<TextInput>,
    wf_new_domains_input: Entity<TextInput>,
    wf_new_desc_input: Entity<TextInput>,
    wf_selected_repos: BTreeSet<String>,
    wf_preview: Option<WorktreePreviewPlan>,
    wf_cmd_target_repo: Option<String>,
    wf_custom_cmd_input: Entity<TextInput>,
    wf_cmd_label_input: Entity<TextInput>,
    wf_show_save_cmd: bool,
    wf_cmd_save_to_repo: bool,
    wf_cmd_run_target: CommandRunTarget,
    wf_cmd_editing: Option<(CommandPresetScope, usize)>,

    // --- Tab 2: Knowledge Hub ---
    kn_search_input: Entity<TextInput>,
    kn_category_filter: Option<String>,
    kn_loading: bool,
    kn_stats: KnowledgeStats,
    kn_docs: Vec<KnowledgeDocMeta>,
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

        let wf_search_input = mk_input("搜索需求 ID / 简称 / 业务域…", cx);
        let wf_search_sub = cx.subscribe(&wf_search_input, |this, _, _: &TextInputChanged, cx| {
            this.reload_workflow_async(cx);
        });
        let wf_new_short_input = mk_input("需求简称（如 工序盘点锁优化，将自动生成 REQ-YYYYMMDD-NNN）", cx);
        let wf_new_domains_input = mk_input("业务域（逗号分隔，如 mes, wms, quality）", cx);
        let wf_new_desc_input = mk_input("需求背景、边界约束或验收口径（可选）", cx);
        let wf_custom_cmd_input =
            mk_input("输入或粘贴命令（如 mvn -B -T 4 clean install -DskipTests 或 pnpm dev）…", cx);
        let wf_cmd_label_input =
            mk_input("预设名称（留空自动生成，如 Maven 安装 / 启动服务）", cx);

        let kn_search_input = mk_input("中文全文 / FTS5 检索知识库文档…", cx);
        let kn_search_sub = cx.subscribe(&kn_search_input, |this, _, _: &TextInputChanged, cx| {
            this.reload_knowledge_async(false, cx);
        });
        let kn_new_path_input = mk_input("相对路径（如 knowledge/notes/deploy-guide.md）", cx);
        let kn_new_body_input = mk_input("输入 Markdown / SQL / Mermaid 正文内容…", cx);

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
            wf_status_filter: "active".to_string(),
            wf_search_input,
            wf_requirements: Vec::new(),
            wf_selected_req_id: None,
            wf_show_create_form: false,
            wf_new_short_input,
            wf_new_domains_input,
            wf_new_desc_input,
            wf_selected_repos: BTreeSet::new(),
            wf_preview: None,
            wf_cmd_target_repo: None,
            wf_custom_cmd_input,
            wf_cmd_label_input,
            wf_show_save_cmd: false,
            wf_cmd_save_to_repo: true,
            wf_cmd_run_target: CommandRunTarget::Embedded,
            wf_cmd_editing: None,
            kn_search_input,
            kn_category_filter: None,
            kn_loading: false,
            kn_stats: KnowledgeStats::default(),
            kn_docs: Vec::new(),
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
            if let Some(req_id) = synced_req {
                self.wf_selected_req_id = Some(req_id);
            }
        }
        if open_new {
            self.active_tab = WorkspaceTab::Workflow;
            self.wf_show_create_form = true;
        }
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

    fn reload_workflow_async(&mut self, cx: &mut Context<Self>) {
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
                if let Ok(list) = res {
                    let still_ok = this
                        .wf_selected_req_id
                        .as_ref()
                        .is_some_and(|id| list.iter().any(|r| &r.req_id == id));
                    if !still_ok {
                        this.wf_selected_req_id = list.first().map(|r| r.req_id.clone());
                        this.wf_preview = None;
                        this.wf_cmd_target_repo = None;
                    }
                    this.wf_requirements = list;
                }
                cx.notify();
            });
        })
        .detach();
    }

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
        let desc = self.wf_new_desc_input.read(cx).text().trim().to_string();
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
                    if store.get_native_requirement(&req_id)?.is_none() {
                        let _ = store.import_from_praxis(&ws.config, &praxis_rel, Some(&req_id));
                    }
                    store.update_requirement(UpdateRequirementInput {
                        req_id,
                        status: new_status,
                        acceptance_status: new_acceptance,
                        ..Default::default()
                    })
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
                                "已从 Praxis 导入 {} 条需求与 {} 个工作树绑定（跳过 {} 条已存在）",
                                rep.imported_requirements, rep.imported_worktrees, rep.skipped_existing
                            )
                            .into(),
                        ));
                        this.reload_workflow_async(cx);
                    }
                    Err(e) => {
                        this.notice = Some((false, format!("导入 Praxis 历史需求失败：{e}").into()));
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
                    if force_reindex || stats.total_docs == 0 {
                        stats = store
                            .index_workspace(&ws.config, false)
                            .map_err(|e| e.to_string())?;
                    }
                    let docs = store
                        .list_docs(&ws.config.id, cat_filter.as_deref(), None, 300)
                        .map_err(|e| e.to_string())?;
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
        self.is_busy = true;
        cx.notify();

        cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            let res = cx
                .background_executor()
                .spawn(async move {
                    let db = default_knowledge_db_path(&ws.config.id, &ws.config.root_dir);
                    let mut store = KnowledgeStore::open(&db)?;
                    store.upsert_doc(&ws.config, &rel_path, &content)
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

    fn reload_codegraph_list_async(&mut self, cx: &mut Context<Self>) {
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

    fn inspect_codegraph_target_async(
        &mut self,
        target: String,
        title: String,
        def_path: Option<PathBuf>,
        cx: &mut Context<Self>,
    ) {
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
            6,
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
                execute_worktree_command(
                    &cwd_emb,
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
                    execute_worktree_command(
                        &cwd_ext,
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
                            this.wf_cmd_label_input
                                .update(cx, |i, cx| i.set_text(res_edit.preset.label.clone(), cx));
                            this.wf_cmd_run_target = res_edit.preset.target;
                            this.wf_cmd_save_to_repo =
                                matches!(res_edit.scope, CommandPresetScope::Repo(_));
                            this.wf_cmd_editing =
                                res_edit.index.map(|idx| (res_edit.scope.clone(), idx));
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
            items.push(
                HostedMenuItem::action(HostedAction::new(
                    if is_pinned { "取消置顶" } else { "置顶优先显示" },
                    move |cx| {
                        let _ = o_pin.update(cx, |this, cx| {
                            this.state_entity.update(cx, |s, cx| {
                                s.settings.toggle_pin_command_preset(&sc_pin, idx);
                                let _ = s.save_settings();
                                cx.notify();
                            });
                            notify_gitspace_changed(cx);
                            cx.notify();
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
            let lbl_del = preset.label;
            items.push(HostedMenuItem::Separator);
            items.push(
                HostedMenuItem::action(HostedAction::new("删除此命令预设", move |cx| {
                    let _ = o_del.update(cx, |this, cx| {
                        this.state_entity.update(cx, |s, cx| {
                            s.settings.remove_command_preset(&sc_del, idx);
                            let _ = s.save_settings();
                            cx.notify();
                        });
                        notify_gitspace_changed(cx);
                        this.notice = Some((true, format!("已删除命令预设：{lbl_del}").into()));
                        cx.notify();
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
        cwd: PathBuf,
        ext_term: String,
        bounds: Bounds<Pixels>,
        cx: &mut Context<Self>,
    ) {
        let recents = self.state_entity.read(cx).settings.recent_commands.clone();
        let owner = cx.weak_entity();
        let mut items = vec![HostedMenuItem::Header("最近运行过的命令（点击填入输入框）".into())];
        if recents.is_empty() {
            items.push(HostedMenuItem::Header("暂无历史记录".into()));
        } else {
            for cmd in recents {
                let short: String = cmd.chars().take(54).collect();
                let label = if cmd.chars().count() > 54 {
                    format!("{short}…")
                } else {
                    short
                };
                let o = owner.clone();
                let c_fill = cmd.clone();
                items.push(
                    HostedMenuItem::action(HostedAction::new(label, move |cx| {
                        let _ = o.update(cx, |this, cx| {
                            this.wf_custom_cmd_input
                                .update(cx, |i, cx| i.set_text(c_fill.clone(), cx));
                            cx.notify();
                        });
                    }))
                    .with_icon("icons/clock.svg"),
                );
            }
            let o_clr = owner;
            let _ = (cwd, ext_term);
            items.push(HostedMenuItem::Separator);
            items.push(
                HostedMenuItem::action(HostedAction::new("清空命令历史", move |cx| {
                    let _ = o_clr.update(cx, |this, cx| {
                        this.state_entity.update(cx, |s, cx| {
                            s.settings.recent_commands.clear();
                            let _ = s.save_settings();
                            cx.notify();
                        });
                        cx.notify();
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

        let target_scope = if self.wf_cmd_save_to_repo {
            CommandPresetScope::Repo(GitSpaceSettings::repo_preset_key(ws_id, repo_id))
        } else {
            CommandPresetScope::Stack(repo_kind.to_string())
        };
        let target_run = self.wf_cmd_run_target;
        let editing = self.wf_cmd_editing.take();

        let saved_ok = self.state_entity.update(cx, |s, cx| {
            let mut preserved_pin = false;
            if let Some((ref old_scope, old_idx)) = editing {
                if old_scope == &target_scope {
                    // Keep pin state when updating in place.
                    preserved_pin = match old_scope {
                        CommandPresetScope::Repo(k) => s
                            .settings
                            .repo_id_command_presets
                            .get(k)
                            .and_then(|l| l.get(old_idx))
                            .is_some_and(|p| p.pinned),
                        CommandPresetScope::Stack(k) => s
                            .settings
                            .repo_command_presets
                            .get(k)
                            .and_then(|l| l.get(old_idx))
                            .is_some_and(|p| p.pinned),
                        CommandPresetScope::Manifest => false,
                    };
                    s.settings.upsert_command_preset(
                        &target_scope,
                        Some(old_idx),
                        CommandPreset {
                            label: label.clone(),
                            command: command.clone(),
                            target: target_run,
                            pinned: preserved_pin,
                        },
                    );
                } else {
                    if let Some(old) = s.settings.remove_command_preset(old_scope, old_idx) {
                        preserved_pin = old.pinned;
                    }
                    s.settings.upsert_command_preset(
                        &target_scope,
                        None,
                        CommandPreset {
                            label: label.clone(),
                            command: command.clone(),
                            target: target_run,
                            pinned: preserved_pin,
                        },
                    );
                }
            } else {
                s.settings.upsert_command_preset(
                    &target_scope,
                    None,
                    CommandPreset {
                        label: label.clone(),
                        command: command.clone(),
                        target: target_run,
                        pinned: true,
                    },
                );
            }
            let res = s.save_settings();
            cx.notify();
            res
        });

        notify_gitspace_changed(cx);
        self.wf_show_save_cmd = false;
        self.wf_cmd_label_input.update(cx, |i, cx| i.set_text("", cx));
        let scope_desc = if self.wf_cmd_save_to_repo {
            format!("专属仓库 {ws_id}/{repo_id}")
        } else {
            format!("技术栈 {repo_kind}")
        };
        self.notice = Some(match saved_ok {
            Ok(()) => (
                true,
                format!(
                    "已保存常用命令「{label}」至 {scope_desc}（默认{}，已持久化写入配置）",
                    target_run.label_zh()
                )
                .into(),
            ),
            Err(e) => (false, format!("保存命令预设失败：{e}").into()),
        });
        cx.notify();
    }

    // =========================================================================
    // Rendering Helpers
    // =========================================================================

    fn render_workflow_tab(
        &mut self,
        ws: &CachedWorkspace,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = self.context.window.theme(cx);
        let settings = self.state_entity.read(cx).settings.clone();
        let has_legacy = self.wf_requirements.iter().any(|r| r.source == "praxis_legacy");

        // Left pane: requirement list
        let mut filter_bar = div().flex().items_center().gap(px(4.0)).flex_wrap();
        for &(code, label) in &[
            ("active", "活跃"),
            ("in_progress", "开发中"),
            ("implemented", "已实现"),
            ("all", "全部"),
        ] {
            let active = self.wf_status_filter == code;
            let code_s = code.to_string();
            filter_bar = filter_bar.child(design::compact_action(
                format!("wf_flt_{code}"),
                None,
                label,
                false,
                active,
                false,
                None,
                theme,
                cx,
                move |this, _, _, cx| {
                    this.wf_status_filter = code_s.clone();
                    this.reload_workflow_async(cx);
                },
            ));
        }

        let mut req_list = div()
            .id("wf_req_list")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .p_2()
            .flex()
            .flex_col()
            .gap(px(4.0));

        if self.wf_requirements.is_empty() {
            req_list = req_list.child(
                div()
                    .p_4()
                    .text_size(theme.ui_text(12.0))
                    .text_color(theme.colors.foreground.secondary)
                    .child("暂无匹配需求，点击上方「+ 新建需求」开始创建跨仓任务。"),
            );
        } else {
            for req in &self.wf_requirements {
                let selected = self.wf_selected_req_id.as_deref() == Some(req.req_id.as_str());
                let rid = req.req_id.clone();
                let status_colors = match req.status.as_str() {
                    "in_progress" => theme.colors.status.warning,
                    "implemented" | "verifying" => theme.colors.status.info,
                    "completed" => theme.colors.status.success,
                    "cancelled" => theme.colors.status.danger,
                    _ => theme.colors.status.info,
                };
                let src_label = if req.source == "praxis_legacy" {
                    "Praxis"
                } else {
                    "v2"
                };

                req_list = req_list.child(
                    div()
                        .id(SharedString::from(format!("wf_row_{}", req.req_id)))
                        .px(px(10.0))
                        .py(px(8.0))
                        .rounded(px(7.0))
                        .border_1()
                        .border_color(if selected {
                            theme.colors.accent.foreground.opacity(0.45)
                        } else {
                            theme.colors.surface.canvas.opacity(0.0)
                        })
                        .bg(if selected {
                            theme.colors.accent.subtle_background
                        } else {
                            theme.colors.surface.canvas.opacity(0.0)
                        })
                        .hover_style(move |s| s.bg(theme.hover_overlay()))
                        .cursor_pointer()
                        .flex()
                        .flex_col()
                        .gap(px(4.0))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.wf_selected_req_id = Some(rid.clone());
                            this.wf_show_create_form = false;
                            this.wf_preview = None;
                            this.wf_cmd_target_repo = None;
                            cx.notify();
                        }))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .justify_between()
                                .gap_2()
                                .child(
                                    div()
                                        .text_size(theme.ui_text(11.5))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(theme.colors.foreground.emphasis)
                                        .child(req.req_id.clone()),
                                )
                                .child(design::semantic_pill(
                                    req.status_label_zh.clone(),
                                    status_colors,
                                    theme,
                                )),
                        )
                        .child(
                            div()
                                .text_size(theme.ui_text(12.5))
                                .text_color(theme.colors.foreground.primary)
                                .overflow_hidden()
                                .whitespace_nowrap()
                                .text_ellipsis()
                                .child(req.short_name.clone()),
                        )
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .justify_between()
                                .text_size(theme.ui_text(10.5))
                                .text_color(theme.colors.foreground.secondary)
                                .child(format!("{} 个工作树 · {src_label}", req.worktrees.len()))
                                .child(
                                    req.updated_at
                                        .get(..10)
                                        .unwrap_or(req.updated_at.as_str())
                                        .to_string(),
                                ),
                        ),
                );
            }
        }

        let wf_list_w = self.state_entity.read(cx).settings.layout.workflow_list_width;
        let wf_list_collapsed = self
            .state_entity
            .read(cx)
            .settings
            .layout
            .workflow_list_collapsed;

        let mut left_pane = div()
            .w(px(wf_list_w))
            .flex_shrink_0()
            .h_full()
            .bg(theme.colors.surface.canvas)
            .flex()
            .flex_col()
            .child(
                div()
                    .p_2()
                    .border_b_1()
                    .border_color(theme.colors.stroke.subtle)
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap_1()
                            .child(
                                div()
                                    .text_size(theme.ui_text(12.0))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(theme.colors.foreground.emphasis)
                                    .child(format!("需求列表 ({})", self.wf_requirements.len())),
                            )
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(3.0))
                                    .child(design::compact_action(
                                        "wf_btn_new_req",
                                        Some("icons/plus.svg"),
                                        "新建需求",
                                        true,
                                        false,
                                        false,
                                        Some("自动生成防冲突 REQ ID 并创建新需求".into()),
                                        theme,
                                        cx,
                                        |this, _, _, cx| {
                                            this.wf_show_create_form = !this.wf_show_create_form;
                                            cx.notify();
                                        },
                                    ))
                                    .child(design::icon_toolbar_btn(
                                        "wf_collapse_list_btn",
                                        "icons/chevron_left.svg",
                                        "收起需求列表以全宽浏览详情与命令",
                                        false,
                                        theme,
                                        cx,
                                        |this, _, _, cx| {
                                            this.state_entity.update(cx, |s, cx| {
                                                s.settings.layout.workflow_list_collapsed = true;
                                                let _ = s.save_settings();
                                                cx.notify();
                                            });
                                        },
                                    )),
                            ),
                    )
                    .child(self.wf_search_input.clone())
                    .child(filter_bar),
            );

        if has_legacy {
            left_pane = left_pane.child(
                div()
                    .px_2()
                    .py(px(6.0))
                    .border_b_1()
                    .border_color(theme.colors.stroke.subtle)
                    .bg(theme.colors.surface.raised)
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(
                        div()
                            .text_size(theme.ui_text(11.0))
                            .text_color(theme.colors.foreground.secondary)
                            .child("已兼容显示历史 Praxis 需求"),
                    )
                    .child(design::compact_action(
                        "wf_import_all_praxis",
                        Some("icons/arrow_down_to_line.svg"),
                        "一键导入",
                        false,
                        false,
                        false,
                        Some("幂等导入历史 .praxis/workspace.db 至轻量 GitSpace 账本".into()),
                        theme,
                        cx,
                        |this, _, _, cx| this.import_praxis_async(None, cx),
                    )),
            );
        }
        left_pane = left_pane.child(req_list);

        // Right pane: create form OR selected requirement detail
        let mut right_pane = div()
            .id("wf_detail_scroll")
            .flex_1()
            .min_w_0()
            .h_full()
            .overflow_y_scroll()
            .p_4()
            .flex()
            .flex_col()
            .gap_3();

        if self.wf_show_create_form {
            right_pane = right_pane.child(
                design::elevated_card(theme)
                    .child(
                        div()
                            .text_size(theme.ui_text(14.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme.colors.foreground.emphasis)
                            .child("新建跨仓需求"),
                    )
                    .child(
                        div()
                            .text_size(theme.ui_text(11.5))
                            .text_color(theme.colors.foreground.secondary)
                            .child("自动按日期生成防冲突 REQ-YYYYMMDD-NNN（同时扫描本地账本与历史 Praxis 避免重号）。"),
                    )
                    .child(self.wf_new_short_input.clone())
                    .child(self.wf_new_domains_input.clone())
                    .child(self.wf_new_desc_input.clone())
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .pt_1()
                            .child(design::compact_action(
                                "wf_create_submit",
                                Some("icons/check.svg"),
                                "确认创建需求",
                                true,
                                false,
                                false,
                                None,
                                theme,
                                cx,
                                |this, _, _, cx| this.create_requirement_async(cx),
                            ))
                            .child(design::compact_action(
                                "wf_create_cancel",
                                None,
                                "取消",
                                false,
                                false,
                                false,
                                None,
                                theme,
                                cx,
                                |this, _, _, cx| {
                                    this.wf_show_create_form = false;
                                    cx.notify();
                                },
                            )),
                    ),
            );
        } else if let Some(req) = self
            .wf_selected_req_id
            .as_deref()
            .and_then(|id| self.wf_requirements.iter().find(|r| r.req_id == id))
            .cloned()
        {
            let req_id_status = req.req_id.clone();
            let cur_status = req.status.clone();
            let req_id_acc = req.req_id.clone();
            let cur_acc = req.acceptance_status.clone();
            let req_id_review = req.req_id.clone();
            let ws_id_review = ws.config.id.clone();

            let mut header_actions = div()
                .flex()
                .items_center()
                .gap(px(6.0))
                .flex_wrap()
                .child(design::dropdown_trigger(
                    "wf_status_drop",
                    Some("icons/git_commit.svg"),
                    req.status_label_zh.clone(),
                    None,
                    false,
                    "点击更新需求生命周期状态",
                    theme,
                    cx,
                    move |this, _, bounds, _, cx| {
                        this.open_req_status_menu(
                            req_id_status.clone(),
                            cur_status.clone(),
                            bounds,
                            cx,
                        );
                    },
                ))
                .child(design::dropdown_trigger(
                    "wf_acc_drop",
                    Some("icons/shield_check.svg"),
                    req.acceptance_label_zh.clone(),
                    None,
                    false,
                    "更新人工验收状态",
                    theme,
                    cx,
                    move |this, _, bounds, _, cx| {
                        this.open_req_acceptance_menu(
                            req_id_acc.clone(),
                            cur_acc.clone(),
                            bounds,
                            cx,
                        );
                    },
                ))
                .child(design::compact_action(
                    "wf_go_review",
                    Some("icons/eye.svg"),
                    "进入智能审阅",
                    true,
                    false,
                    false,
                    Some("打开该需求的跨仓 AI Diff 审阅视图".into()),
                    theme,
                    cx,
                    move |this, _, _, cx| {
                        this.state_entity.update(cx, |s, cx| {
                            s.selected_req.insert(ws_id_review.clone(), req_id_review.clone());
                            cx.notify();
                        });
                        notify_gitspace_changed(cx);
                        if let Ok(cid) = extension_id().contribution(AI_REVIEW_VIEW) {
                            let _ = this.context.window.navigate(
                                &this.context.repository,
                                ViewTarget::Extension(cid),
                                cx,
                            );
                        }
                    },
                ));

            if req.source == "praxis_legacy" {
                let rid_imp = req.req_id.clone();
                header_actions = header_actions.child(design::compact_action(
                    "wf_import_one",
                    Some("icons/arrow_down_to_line.svg"),
                    "接管至 GitSpace",
                    false,
                    false,
                    false,
                    Some("将此历史 Praxis 需求导入本地 GitSpace 账本".into()),
                    theme,
                    cx,
                    move |this, _, _, cx| this.import_praxis_async(Some(rid_imp.clone()), cx),
                ));
            }

            let mut head_card = design::flat_card(theme)
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap_3()
                        .flex_wrap()
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .gap(px(2.0))
                                .child(
                                    div()
                                        .text_size(theme.ui_text(11.5))
                                        .text_color(theme.colors.accent.foreground)
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .child(req.req_id.clone()),
                                )
                                .child(
                                    div()
                                        .text_size(theme.ui_text(15.0))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(theme.colors.foreground.emphasis)
                                        .child(req.title.clone()),
                                ),
                        )
                        .child(header_actions),
                );

            if !req.description.trim().is_empty() {
                head_card = head_card.child(
                    div()
                        .text_size(theme.ui_text(12.0))
                        .text_color(theme.colors.foreground.secondary)
                        .child(req.description.clone()),
                );
            }
            if !req.domains.is_empty() {
                let mut dom_row = div().flex().items_center().gap(px(6.0)).flex_wrap();
                for dom in &req.domains {
                    dom_row = dom_row.child(design::semantic_pill(
                        dom.clone(),
                        theme.colors.status.info,
                        theme,
                    ));
                }
                head_card = head_card.child(dom_row);
            }
            right_pane = right_pane.child(head_card);

            // Card 2: Bound Worktrees + Embedded/External Terminal & Command Runner
            let mut wt_card = design::flat_card(theme).child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .text_size(theme.ui_text(13.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme.colors.foreground.emphasis)
                            .child(format!("关联工作树与终端命令 ({})", req.worktrees.len())),
                    )
                    .child(
                        div()
                            .text_size(theme.ui_text(11.0))
                            .text_color(theme.colors.foreground.secondary)
                            .child(format!(
                                "外部终端：{}",
                                app_display_name(&settings.external_terminal_app)
                            )),
                    ),
            );

            if req.worktrees.is_empty() {
                wt_card = wt_card.child(
                    div()
                        .text_size(theme.ui_text(12.0))
                        .text_color(theme.colors.foreground.secondary)
                        .child("该需求尚未绑定工作树，可在下方勾选子仓一键创建。"),
                );
            } else {
                let active_target_repo = self
                    .wf_cmd_target_repo
                    .clone()
                    .filter(|rid| req.worktrees.iter().any(|w| &w.repo_id == rid))
                    .or_else(|| req.worktrees.first().map(|w| w.repo_id.clone()));

                for (idx, wt) in req.worktrees.iter().enumerate() {
                    let is_cmd_target = active_target_repo.as_deref() == Some(wt.repo_id.as_str());
                    let wt_dir_term = wt.worktree_path.clone();
                    let ext_term = settings.external_terminal_app.clone();
                    let wt_dir_menu = wt.worktree_path.clone();
                    let rid_menu = wt.repo_id.clone();
                    let rid_sel = wt.repo_id.clone();
                    let ws_menu = ws.clone();
                    let repo_kind = ws
                        .config
                        .find_repo(&wt.repo_id)
                        .map(|r| r.kind.as_str())
                        .unwrap_or("default");
                    let ed_app = resolve_editor_for_repo_kind(&settings, repo_kind);
                    let wt_dir_ed = wt.worktree_path.clone();

                    wt_card = wt_card.child(
                        div()
                            .px(px(10.0))
                            .py(px(8.0))
                            .rounded(px(6.0))
                            .border_1()
                            .border_color(if is_cmd_target {
                                theme.colors.accent.foreground.opacity(0.45)
                            } else {
                                theme.colors.stroke.subtle
                            })
                            .bg(if is_cmd_target {
                                theme.colors.accent.subtle_background.opacity(0.45)
                            } else {
                                theme.colors.surface.canvas
                            })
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
                                            .child(design::semantic_pill(
                                                wt.repo_id.clone(),
                                                theme.colors.status.info,
                                                theme,
                                            ))
                                            .child(
                                                div()
                                                    .text_size(theme.ui_text(12.0))
                                                    .font_weight(FontWeight::MEDIUM)
                                                    .text_color(theme.colors.foreground.emphasis)
                                                    .overflow_hidden()
                                                    .whitespace_nowrap()
                                                    .text_ellipsis()
                                                    .child(wt.branch.clone()),
                                            ),
                                    )
                                    .child(
                                        div()
                                            .text_size(theme.ui_text(11.0))
                                            .text_color(theme.colors.foreground.secondary)
                                            .overflow_hidden()
                                            .whitespace_nowrap()
                                            .text_ellipsis()
                                            .child(wt.worktree_path.display().to_string()),
                                    ),
                            )
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(4.0))
                                    .child(design::compact_action(
                                        format!("wf_wt_sel_{idx}"),
                                        None,
                                        if is_cmd_target { "命令目标" } else { "选为目标" },
                                        false,
                                        is_cmd_target,
                                        false,
                                        Some("选为下方快捷命令栏的执行目录".into()),
                                        theme,
                                        cx,
                                        move |this, _, _, cx| {
                                            this.wf_cmd_target_repo = Some(rid_sel.clone());
                                            cx.notify();
                                        },
                                    ))
                                    .child(design::icon_toolbar_btn(
                                        format!("wf_wt_term_{idx}"),
                                        "icons/terminal.svg",
                                        "在该工作树打开内置 GPU 终端",
                                        false,
                                        theme,
                                        cx,
                                        move |this, _, _, cx| {
                                            open_terminal_or_run_command(
                                                &wt_dir_term,
                                                None,
                                                &ext_term,
                                                &this.context.window,
                                                cx,
                                            );
                                        },
                                    ))
                                    .child(design::icon_toolbar_btn(
                                        format!("wf_wt_ed_{idx}"),
                                        "icons/open_external.svg",
                                        format!("使用 {} 打开工作树", app_display_name(&ed_app)),
                                        false,
                                        theme,
                                        cx,
                                        move |_, _, _, _| {
                                            let _ = open_in_external_app(&ed_app, &wt_dir_ed);
                                        },
                                    ))
                                    .child(design::dropdown_trigger(
                                        format!("wf_wt_cmd_menu_{idx}"),
                                        Some("icons/lightning.svg"),
                                        "命令",
                                        None,
                                        false,
                                        "运行编译/启动预设命令或用 cmux/软件打开",
                                        theme,
                                        cx,
                                        move |this, _, bounds, _, cx| {
                                            this.open_worktree_actions_menu(
                                                &ws_menu,
                                                &rid_menu,
                                                wt_dir_menu.clone(),
                                                bounds,
                                                cx,
                                            );
                                        },
                                    )),
                            ),
                    );
                }

                // Inline Saveable & Manageable Command Center for the chosen worktree
                if let Some(target_wt) = active_target_repo
                    .as_deref()
                    .and_then(|rid| req.worktrees.iter().find(|w| w.repo_id == rid))
                {
                    let repo_cfg = ws.config.find_repo(&target_wt.repo_id);
                    let r_kind = repo_cfg.map(|r| r.kind.as_str()).unwrap_or("default");
                    let t_cmds = repo_cfg.map(|r| r.typecheck_commands.as_slice()).unwrap_or(&[]);
                    let s_cmds = repo_cfg
                        .map(|r| r.worktree_setup_commands.as_slice())
                        .unwrap_or(&[]);
                    let resolved_presets = settings.resolve_commands_for_repo(
                        Some(&ws.config.id),
                        Some(&target_wt.repo_id),
                        r_kind,
                        t_cmds,
                        s_cmds,
                    );
                    let ext_term_bar = settings.external_terminal_app.clone();
                    let ext_disp = {
                        let d = app_display_name(&ext_term_bar);
                        if d.is_empty() { "Terminal".to_string() } else { d }
                    };

                    let mut preset_row = div().flex().items_center().gap(px(6.0)).flex_wrap();
                    for (p_idx, resolved) in resolved_presets.into_iter().take(10).enumerate() {
                        let preset = resolved.preset.clone();
                        let cwd = target_wt.worktree_path.clone();
                        let cmd = preset.command.clone();
                        let lbl = preset.label.clone();
                        let run_target = preset.target;
                        let ext = ext_term_bar.clone();
                        let res_for_menu = resolved.clone();
                        let cwd_for_menu = target_wt.worktree_path.clone();
                        let ext_for_menu = ext_term_bar.clone();
                        let chip_label = if run_target == CommandRunTarget::External {
                            format!("{} · {ext_disp}", preset.label)
                        } else {
                            preset.label.clone()
                        };
                        let icon = if preset.pinned {
                            "icons/pin.svg"
                        } else if run_target == CommandRunTarget::External {
                            "icons/open_external.svg"
                        } else {
                            "icons/lightning.svg"
                        };
                        let tip = format!(
                            "[{}] {}\n左键立即在{}执行 · 右键可编辑/置顶/切换终端/删除",
                            resolved.scope.badge_zh(),
                            preset.command,
                            if run_target == CommandRunTarget::External {
                                ext_disp.as_str()
                            } else {
                                "内置终端"
                            }
                        );
                        preset_row = preset_row.child(
                            design::compact_action(
                                format!("wf_preset_run_{p_idx}"),
                                Some(icon),
                                chip_label,
                                false,
                                preset.pinned,
                                false,
                                Some(tip.into()),
                                theme,
                                cx,
                                move |this, _, _, cx| {
                                    execute_worktree_command(
                                        &cwd,
                                        Some(&cmd),
                                        Some(&lbl),
                                        run_target,
                                        &ext,
                                        &this.context.window,
                                        cx,
                                    );
                                },
                            )
                            .on_mouse_down(
                                MouseButton::Right,
                                cx.listener(move |this, e: &MouseDownEvent, _, cx| {
                                    cx.stop_propagation();
                                    this.open_preset_chip_menu(
                                        res_for_menu.clone(),
                                        cwd_for_menu.clone(),
                                        ext_for_menu.clone(),
                                        e.position,
                                        cx,
                                    );
                                }),
                            ),
                        );
                    }

                    let cwd_custom = target_wt.worktree_path.clone();
                    let ext_custom = ext_term_bar.clone();
                    let cwd_hist = target_wt.worktree_path.clone();
                    let ext_hist = ext_term_bar.clone();
                    let cwd_cmux = target_wt.worktree_path.clone();
                    let ext_cmux = ext_term_bar.clone();
                    let run_target_now = self.wf_cmd_run_target;
                    let target_repo_label = target_wt.repo_id.clone();
                    let ws_id_save = ws.config.id.clone();
                    let repo_id_save = target_wt.repo_id.clone();
                    let repo_kind_save = r_kind.to_string();
                    let recent_cnt = settings.recent_commands.len();

                    let mut cmd_block = div()
                        .mt_1()
                        .pt_2()
                        .border_t_1()
                        .border_color(theme.colors.stroke.subtle)
                        .flex()
                        .flex_col()
                        .gap_2()
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .justify_between()
                                .gap_2()
                                .flex_wrap()
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap(px(6.0))
                                        .child(
                                            div()
                                                .text_size(theme.ui_text(11.5))
                                                .font_weight(FontWeight::MEDIUM)
                                                .text_color(theme.colors.foreground.secondary)
                                                .child(format!(
                                                    "快捷命令执行（当前目录：{} · 右键命令芯片可编辑/删除）",
                                                    target_wt.repo_id
                                                )),
                                        ),
                                )
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap(px(4.0))
                                        .child(design::compact_action(
                                            "wf_toggle_run_target",
                                            Some(if run_target_now == CommandRunTarget::External {
                                                "icons/open_external.svg"
                                            } else {
                                                "icons/terminal.svg"
                                            }),
                                            if run_target_now == CommandRunTarget::External {
                                                format!("执行终端：{ext_disp}")
                                            } else {
                                                "执行终端：内置终端".to_string()
                                            },
                                            false,
                                            run_target_now == CommandRunTarget::External,
                                            false,
                                            Some("点击切换自定义命令默认在内置终端还是外部终端 (cmux) 运行".into()),
                                            theme,
                                            cx,
                                            |this, _, _, cx| {
                                                this.wf_cmd_run_target = this.wf_cmd_run_target.toggle();
                                                cx.notify();
                                            },
                                        ))
                                        .child(design::compact_action(
                                            "wf_open_ext_term",
                                            Some("icons/open_external.svg"),
                                            format!("在 {ext_disp} 打开"),
                                            false,
                                            false,
                                            false,
                                            Some(format!("在外部终端 {ext_disp} 打开此工作树目录").into()),
                                            theme,
                                            cx,
                                            move |this, _, _, cx| {
                                                execute_worktree_command(
                                                    &cwd_cmux,
                                                    None,
                                                    Some(&target_repo_label),
                                                    CommandRunTarget::External,
                                                    &ext_cmux,
                                                    &this.context.window,
                                                    cx,
                                                );
                                            },
                                        )),
                                ),
                        )
                        .child(preset_row)
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(6.0))
                                .child(div().flex_1().min_w_0().child(self.wf_custom_cmd_input.clone()))
                                .child(design::dropdown_trigger(
                                    "wf_recent_cmds",
                                    Some("icons/clock.svg"),
                                    if recent_cnt > 0 {
                                        format!("历史 ({recent_cnt})")
                                    } else {
                                        "历史".to_string()
                                    },
                                    None,
                                    false,
                                    "从最近运行过的命令中快速回填",
                                    theme,
                                    cx,
                                    move |this, _, bounds, _, cx| {
                                        this.open_recent_commands_menu(
                                            cwd_hist.clone(),
                                            ext_hist.clone(),
                                            bounds,
                                            cx,
                                        );
                                    },
                                ))
                                .child(design::compact_action(
                                    "wf_toggle_save_cmd",
                                    Some("icons/disk.svg"),
                                    "保存常用",
                                    false,
                                    self.wf_show_save_cmd,
                                    false,
                                    Some("将当前命令持久化保存为常用预设，支持按仓或按技术栈复用".into()),
                                    theme,
                                    cx,
                                    |this, _, _, cx| {
                                        this.wf_show_save_cmd = !this.wf_show_save_cmd;
                                        if this.wf_show_save_cmd {
                                            let cur_cmd =
                                                this.wf_custom_cmd_input.read(cx).text().trim().to_string();
                                            let cur_lbl =
                                                this.wf_cmd_label_input.read(cx).text().trim().to_string();
                                            if cur_lbl.is_empty() && !cur_cmd.is_empty() {
                                                let suggested =
                                                    GitSpaceSettings::suggest_label_for_command(&cur_cmd);
                                                this.wf_cmd_label_input
                                                    .update(cx, |i, cx| i.set_text(suggested, cx));
                                            }
                                        } else {
                                            this.wf_cmd_editing = None;
                                        }
                                        cx.notify();
                                    },
                                ))
                                .child(design::compact_action(
                                    "wf_run_custom_cmd",
                                    Some("icons/terminal.svg"),
                                    "运行命令",
                                    true,
                                    false,
                                    false,
                                    Some("立即在当前工作树终端中执行并记入历史".into()),
                                    theme,
                                    cx,
                                    move |this, _, _, cx| {
                                        let cmd = this
                                            .wf_custom_cmd_input
                                            .read(cx)
                                            .text()
                                            .trim()
                                            .to_string();
                                        let title = (!cmd.is_empty())
                                            .then(|| GitSpaceSettings::suggest_label_for_command(&cmd));
                                        execute_worktree_command(
                                            &cwd_custom,
                                            (!cmd.is_empty()).then_some(cmd.as_str()),
                                            title.as_deref(),
                                            this.wf_cmd_run_target,
                                            &ext_custom,
                                            &this.context.window,
                                            cx,
                                        );
                                    },
                                )),
                        );

                    if self.wf_show_save_cmd {
                        let save_to_repo = self.wf_cmd_save_to_repo;
                        let is_edit = self.wf_cmd_editing.is_some();
                        cmd_block = cmd_block.child(
                            div()
                                .p_2()
                                .rounded(px(6.0))
                                .border_1()
                                .border_color(theme.colors.accent.foreground.opacity(0.35))
                                .bg(theme.colors.accent.subtle_background.opacity(0.35))
                                .flex()
                                .items_center()
                                .gap(px(6.0))
                                .flex_wrap()
                                .child(div().w(px(210.0)).child(self.wf_cmd_label_input.clone()))
                                .child(design::compact_action(
                                    "wf_save_scope_repo",
                                    None,
                                    format!("仅当前仓 ({}/{})", ws.config.id, target_wt.repo_id),
                                    false,
                                    save_to_repo,
                                    false,
                                    None,
                                    theme,
                                    cx,
                                    |this, _, _, cx| {
                                        this.wf_cmd_save_to_repo = true;
                                        cx.notify();
                                    },
                                ))
                                .child(design::compact_action(
                                    "wf_save_scope_stack",
                                    None,
                                    format!("同技术栈 ({r_kind})"),
                                    false,
                                    !save_to_repo,
                                    false,
                                    None,
                                    theme,
                                    cx,
                                    |this, _, _, cx| {
                                        this.wf_cmd_save_to_repo = false;
                                        cx.notify();
                                    },
                                ))
                                .child(design::compact_action(
                                    "wf_save_cmd_confirm",
                                    Some("icons/check.svg"),
                                    if is_edit { "更新预设" } else { "确认保存" },
                                    true,
                                    false,
                                    false,
                                    None,
                                    theme,
                                    cx,
                                    move |this, _, _, cx| {
                                        this.save_current_command_preset(
                                            &ws_id_save,
                                            &repo_id_save,
                                            &repo_kind_save,
                                            cx,
                                        );
                                    },
                                ))
                                .child(design::compact_action(
                                    "wf_save_cmd_cancel",
                                    None,
                                    "取消",
                                    false,
                                    false,
                                    false,
                                    None,
                                    theme,
                                    cx,
                                    |this, _, _, cx| {
                                        this.wf_show_save_cmd = false;
                                        this.wf_cmd_editing = None;
                                        cx.notify();
                                    },
                                )),
                        );
                    }

                    wt_card = wt_card.child(cmd_block);
                }
            }
            right_pane = right_pane.child(wt_card);

            // Card 3: Create Multi-Repo Worktrees for this Requirement
            let bound_ids: BTreeSet<&str> = req.worktrees.iter().map(|w| w.repo_id.as_str()).collect();
            let mut repo_chips = div().flex().items_center().gap(px(6.0)).flex_wrap();
            for repo in &ws.config.repositories {
                let already_bound = bound_ids.contains(repo.id.as_str());
                let checked = self.wf_selected_repos.contains(&repo.id);
                let rid = repo.id.clone();
                let lbl = if already_bound {
                    format!("✓ {} ({})", repo.id, repo.name)
                } else {
                    format!("{} ({})", repo.id, repo.name)
                };
                repo_chips = repo_chips.child(design::compact_action(
                    format!("wf_pick_repo_{}", repo.id),
                    None,
                    lbl,
                    false,
                    checked,
                    false,
                    Some(format!("模板分支：{:?}", repo.template_branches).into()),
                    theme,
                    cx,
                    move |this, _, _, cx| {
                        if !this.wf_selected_repos.remove(&rid) {
                            this.wf_selected_repos.insert(rid.clone());
                        }
                        this.wf_preview = None;
                        cx.notify();
                    },
                ));
            }

            let req_for_preview = req.clone();
            let rid_for_create = req.req_id.clone();
            let mut create_wt_card = design::flat_card(theme)
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .child(
                            div()
                                .text_size(theme.ui_text(13.0))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(theme.colors.foreground.emphasis)
                                .child("为该需求新建隔离跨仓工作树"),
                        )
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(6.0))
                                .child(design::compact_action(
                                    "wf_preview_wts",
                                    Some("icons/eye.svg"),
                                    "预览目录与分支",
                                    false,
                                    false,
                                    false,
                                    None,
                                    theme,
                                    cx,
                                    move |this, _, _, cx| {
                                        this.preview_worktrees_async(req_for_preview.clone(), cx);
                                    },
                                ))
                                .child(design::compact_action(
                                    "wf_confirm_create_wts",
                                    Some("icons/git_worktree.svg"),
                                    "确认创建工作树",
                                    true,
                                    false,
                                    false,
                                    Some("自动同步模板、创建隔离分支与工作树并复制本地配置".into()),
                                    theme,
                                    cx,
                                    move |this, _, _, cx| {
                                        this.create_worktrees_async(rid_for_create.clone(), cx);
                                    },
                                )),
                        ),
                )
                .child(repo_chips);

            if let Some(ref plan) = self.wf_preview {
                if plan.req_id == req.req_id {
                    let mut preview_box = div()
                        .mt_1()
                        .p_2()
                        .rounded(px(6.0))
                        .bg(theme.colors.surface.canvas)
                        .border_1()
                        .border_color(theme.colors.stroke.subtle)
                        .flex()
                        .flex_col()
                        .gap(px(4.0))
                        .child(
                            div()
                                .text_size(theme.ui_text(11.0))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(theme.colors.foreground.secondary)
                                .child(format!("任务目录：{}", plan.task_dir.display())),
                        );
                    for item in &plan.items {
                        let warn_text = if item.warnings.is_empty() {
                            format!("基于 {} · 就绪", item.base_branch)
                        } else {
                            item.warnings.join("；")
                        };
                        preview_box = preview_box.child(
                            div()
                                .flex()
                                .items_center()
                                .justify_between()
                                .gap_2()
                                .text_size(theme.ui_text(11.5))
                                .child(format!("{} → {}", item.repo_id, item.branch))
                                .child(design::semantic_pill(
                                    warn_text,
                                    if item.ready {
                                        theme.colors.status.success
                                    } else {
                                        theme.colors.status.warning
                                    },
                                    theme,
                                )),
                        );
                    }
                    create_wt_card = create_wt_card.child(preview_box);
                }
            }
            right_pane = right_pane.child(create_wt_card);

            // Card 4: Artifacts (if any)
            if !req.artifacts.is_empty() {
                let mut art_card = design::flat_card(theme).child(
                    div()
                        .text_size(theme.ui_text(13.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme.colors.foreground.emphasis)
                        .child(format!("已登记产出物与验证证据 ({})", req.artifacts.len())),
                );
                for (a_idx, art) in req.artifacts.iter().enumerate() {
                    let abs = ws.config.root_dir.join(&art.rel_path);
                    let ed = settings.external_editor_app.clone();
                    art_card = art_card.child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap_2()
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .text_size(theme.ui_text(12.0))
                                    .child(format!("[{}] {} — {}", art.kind, art.rel_path, art.summary)),
                            )
                            .child(design::icon_toolbar_btn(
                                format!("wf_art_open_{a_idx}"),
                                "icons/open_external.svg",
                                "用默认编辑器打开",
                                false,
                                theme,
                                cx,
                                move |_, _, _, _| {
                                    let _ = open_in_external_app(&ed, &abs);
                                },
                            )),
                    );
                }
                right_pane = right_pane.child(art_card);
            }
        } else {
            right_pane = right_pane.child(
                div()
                    .p_6()
                    .text_size(theme.ui_text(13.0))
                    .text_color(theme.colors.foreground.secondary)
                    .child("在左侧选择一条需求，或点击「新建需求」创建跨仓任务与隔离工作树。"),
            );
        }

        let mut row = div().flex_1().min_h_0().flex();
        if wf_list_collapsed {
            row = row.child(design::collapsed_pane_rail(
                "wf_expand_list_rail",
                "icons/git_worktree.svg",
                format!("展开需求列表 ({})", self.wf_requirements.len()),
                Some(self.wf_requirements.len()),
                theme,
                cx,
                |this, _, _, cx| {
                    this.state_entity.update(cx, |s, cx| {
                        s.settings.layout.workflow_list_collapsed = false;
                        let _ = s.save_settings();
                        cx.notify();
                    });
                },
            ));
        } else {
            let dragging = self
                .pane_drag
                .is_some_and(|d| d.key == WorkspaceSplitKey::WorkflowList);
            row = row.child(left_pane).child(design::vertical_resize_splitter(
                "wf_list_splitter",
                WorkspaceSplitKey::WorkflowList,
                200.0,
                560.0,
                296.0,
                dragging,
                theme,
                cx,
                |this, cx| this.state_entity.read(cx).settings.layout.workflow_list_width,
                |this| &mut this.pane_drag,
                |this, w, cx| {
                    this.state_entity
                        .update(cx, |s, _| s.settings.layout.workflow_list_width = w);
                    cx.notify();
                },
                |this, w, cx| {
                    this.state_entity.update(cx, |s, cx| {
                        s.settings.layout.workflow_list_width = w;
                        let _ = s.save_settings();
                        cx.notify();
                    });
                },
            ));
        }
        row.child(right_pane).into_any_element()
    }

    fn render_knowledge_tab(
        &mut self,
        ws: &CachedWorkspace,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = self.context.window.theme(cx);
        let query_active = !self.kn_search_input.read(cx).text().trim().is_empty();

        // Category filter bar
        let mut cat_bar = div().flex().items_center().gap(px(4.0)).flex_wrap();
        cat_bar = cat_bar.child(design::compact_action(
            "kn_cat_all",
            None,
            format!("全部 ({})", self.kn_stats.total_docs),
            false,
            self.kn_category_filter.is_none(),
            false,
            None,
            theme,
            cx,
            |this, _, _, cx| {
                this.kn_category_filter = None;
                this.reload_knowledge_async(false, cx);
            },
        ));
        for (cat, cnt) in &self.kn_stats.categories {
            let active = self.kn_category_filter.as_deref() == Some(cat.as_str());
            let cat_s = cat.clone();
            cat_bar = cat_bar.child(design::compact_action(
                format!("kn_cat_{cat}"),
                None,
                format!("{cat} ({cnt})"),
                false,
                active,
                false,
                None,
                theme,
                cx,
                move |this, _, _, cx| {
                    this.kn_category_filter = Some(cat_s.clone());
                    this.reload_knowledge_async(false, cx);
                },
            ));
        }

        // Document / Search hit list
        let mut list = div()
            .id("kn_doc_list")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .p_2()
            .flex()
            .flex_col()
            .gap(px(4.0));

        if query_active {
            if self.kn_hits.is_empty() {
                list = list.child(
                    div()
                        .p_4()
                        .text_size(theme.ui_text(12.0))
                        .text_color(theme.colors.foreground.secondary)
                        .child("未检索到匹配的知识文档"),
                );
            } else {
                for (idx, hit) in self.kn_hits.iter().enumerate() {
                    let selected = self.kn_selected_path.as_deref() == Some(hit.rel_path.as_str());
                    let rel = hit.rel_path.clone();
                    list = list.child(
                        div()
                            .id(SharedString::from(format!("kn_hit_{idx}")))
                            .px(px(10.0))
                            .py(px(7.0))
                            .rounded(px(6.0))
                            .bg(if selected {
                                theme.colors.accent.subtle_background
                            } else {
                                theme.colors.surface.canvas.opacity(0.0)
                            })
                            .hover_style(move |s| s.bg(theme.hover_overlay()))
                            .cursor_pointer()
                            .flex()
                            .flex_col()
                            .gap(px(3.0))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.open_knowledge_doc_async(rel.clone(), cx);
                            }))
                            .child(
                                div()
                                    .text_size(theme.ui_text(12.5))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(theme.colors.foreground.emphasis)
                                    .overflow_hidden()
                                    .whitespace_nowrap()
                                    .text_ellipsis()
                                    .child(hit.title.clone()),
                            )
                            .child(
                                div()
                                    .text_size(theme.ui_text(10.5))
                                    .text_color(theme.colors.accent.foreground)
                                    .overflow_hidden()
                                    .whitespace_nowrap()
                                    .text_ellipsis()
                                    .child(format!("{}:L{}", hit.rel_path, hit.match_line)),
                            )
                            .child(
                                div()
                                    .text_size(theme.ui_text(11.0))
                                    .text_color(theme.colors.foreground.secondary)
                                    .overflow_hidden()
                                    .whitespace_nowrap()
                                    .text_ellipsis()
                                    .child(hit.snippet.clone()),
                            ),
                    );
                }
            }
        } else if self.kn_docs.is_empty() {
            list = list.child(
                div()
                    .p_4()
                    .text_size(theme.ui_text(12.0))
                    .text_color(theme.colors.foreground.secondary)
                    .child(if self.kn_loading {
                        "正在建立工作空间知识库中文全文索引，请稍候…"
                    } else {
                        "当前工作空间 knowledge/ 与 docs/ 下暂无文档，可点击「+ 新建」开始沉淀。"
                    }),
            );
        } else {
            for (idx, doc) in self.kn_docs.iter().enumerate() {
                let selected = self.kn_selected_path.as_deref() == Some(doc.rel_path.as_str());
                let rel = doc.rel_path.clone();
                list = list.child(
                    div()
                        .id(SharedString::from(format!("kn_doc_{idx}")))
                        .px(px(10.0))
                        .py(px(7.0))
                        .rounded(px(6.0))
                        .bg(if selected {
                            theme.colors.accent.subtle_background
                        } else {
                            theme.colors.surface.canvas.opacity(0.0)
                        })
                        .hover_style(move |s| s.bg(theme.hover_overlay()))
                        .cursor_pointer()
                        .flex()
                        .flex_col()
                        .gap(px(2.0))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.open_knowledge_doc_async(rel.clone(), cx);
                        }))
                        .child(
                            div()
                                .text_size(theme.ui_text(12.5))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(theme.colors.foreground.emphasis)
                                .overflow_hidden()
                                .whitespace_nowrap()
                                .text_ellipsis()
                                .child(doc.title.clone()),
                        )
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .justify_between()
                                .gap_2()
                                .text_size(theme.ui_text(10.5))
                                .text_color(theme.colors.foreground.secondary)
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .overflow_hidden()
                                        .whitespace_nowrap()
                                        .text_ellipsis()
                                        .child(doc.rel_path.clone()),
                                )
                                .child(format!("{} 行", doc.line_count)),
                        ),
                );
            }
        }

        let kn_w = self
            .state_entity
            .read(cx)
            .settings
            .layout
            .knowledge_tree_width;
        let kn_collapsed = self
            .state_entity
            .read(cx)
            .settings
            .layout
            .knowledge_tree_collapsed;

        let left_pane = div()
            .w(px(kn_w))
            .flex_shrink_0()
            .h_full()
            .bg(theme.colors.surface.canvas)
            .flex()
            .flex_col()
            .child(
                div()
                    .p_2()
                    .border_b_1()
                    .border_color(theme.colors.stroke.subtle)
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap_1()
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .overflow_hidden()
                                    .whitespace_nowrap()
                                    .text_ellipsis()
                                    .text_size(theme.ui_text(12.0))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(theme.colors.foreground.emphasis)
                                    .child(format!(
                                        "知识文档 ({} 篇 · {} KB)",
                                        self.kn_stats.total_docs,
                                        self.kn_stats.total_bytes / 1024
                                    )),
                            )
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .flex()
                                    .items_center()
                                    .gap(px(3.0))
                                    .child(design::icon_toolbar_btn(
                                        "kn_reindex_btn",
                                        "icons/refresh.svg",
                                        "增量重建知识库 FTS5 索引",
                                        false,
                                        theme,
                                        cx,
                                        |this, _, _, cx| this.reload_knowledge_async(true, cx),
                                    ))
                                    .child(design::compact_action(
                                        "kn_new_doc_btn",
                                        Some("icons/file_plus.svg"),
                                        "新建",
                                        true,
                                        false,
                                        false,
                                        None,
                                        theme,
                                        cx,
                                        |this, _, _, cx| {
                                            this.kn_show_new_form = !this.kn_show_new_form;
                                            cx.notify();
                                        },
                                    ))
                                    .child(design::icon_toolbar_btn(
                                        "kn_collapse_btn",
                                        "icons/chevron_left.svg",
                                        "收起文档目录以专注全宽阅读",
                                        false,
                                        theme,
                                        cx,
                                        |this, _, _, cx| {
                                            this.state_entity.update(cx, |s, cx| {
                                                s.settings.layout.knowledge_tree_collapsed = true;
                                                let _ = s.save_settings();
                                                cx.notify();
                                            });
                                        },
                                    )),
                            ),
                    )
                    .child(self.kn_search_input.clone())
                    .child(cat_bar),
            )
            .child(list);

        // Right pane: new doc form OR native MarkdownView preview
        let mut right_pane = div()
            .flex_1()
            .min_w_0()
            .h_full()
            .flex()
            .flex_col()
            .bg(theme.colors.surface.canvas);

        if self.kn_show_new_form {
            right_pane = right_pane.child(
                div().p_4().child(
                    design::elevated_card(theme)
                        .child(
                            div()
                                .text_size(theme.ui_text(14.0))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(theme.colors.foreground.emphasis)
                                .child("新建 / 更新工作空间知识文档"),
                        )
                        .child(self.kn_new_path_input.clone())
                        .child(self.kn_new_body_input.clone())
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap_2()
                                .child(design::compact_action(
                                    "kn_save_new_btn",
                                    Some("icons/check.svg"),
                                    "保存并写入索引",
                                    true,
                                    false,
                                    false,
                                    None,
                                    theme,
                                    cx,
                                    |this, _, _, cx| this.save_new_knowledge_doc_async(cx),
                                ))
                                .child(design::compact_action(
                                    "kn_cancel_new_btn",
                                    None,
                                    "取消",
                                    false,
                                    false,
                                    false,
                                    None,
                                    theme,
                                    cx,
                                    |this, _, _, cx| {
                                        this.kn_show_new_form = false;
                                        cx.notify();
                                    },
                                )),
                        ),
                ),
            );
        } else if let Some(ref doc) = self.kn_active_doc {
            let abs_path = ws.config.root_dir.join(&doc.rel_path);
            let abs_finder = abs_path.clone();
            let rel_copy = doc.rel_path.clone();
            let ed = self.state_entity.read(cx).settings.external_editor_app.clone();

            right_pane = right_pane
                .child(
                    div()
                        .h(px(36.0))
                        .px_4()
                        .border_b_1()
                        .border_color(theme.colors.stroke.subtle)
                        .bg(theme.colors.surface.raised)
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
                                .gap_2()
                                .child(
                                    div()
                                        .text_size(theme.ui_text(12.5))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(theme.colors.foreground.emphasis)
                                        .overflow_hidden()
                                        .whitespace_nowrap()
                                        .text_ellipsis()
                                        .child(doc.rel_path.clone()),
                                )
                                .child(design::semantic_pill(
                                    format!("{} 行 · {}", doc.total_lines, doc.kind),
                                    theme.colors.status.info,
                                    theme,
                                )),
                        )
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(4.0))
                                .child(design::compact_action(
                                    "kn_open_ed",
                                    Some("icons/open_external.svg"),
                                    format!("用 {} 编辑", app_display_name(&ed)),
                                    false,
                                    false,
                                    false,
                                    None,
                                    theme,
                                    cx,
                                    move |_, _, _, _| {
                                        let _ = open_in_external_app(&ed, &abs_path);
                                    },
                                ))
                                .child(design::icon_toolbar_btn(
                                    "kn_open_finder",
                                    "icons/folder.svg",
                                    "在访达中显示",
                                    false,
                                    theme,
                                    cx,
                                    move |_, _, _, _| {
                                        let _ = open_in_external_app("Finder", &abs_finder);
                                    },
                                ))
                                .child(design::icon_toolbar_btn(
                                    "kn_copy_path",
                                    "icons/copy.svg",
                                    "复制文档相对路径",
                                    false,
                                    theme,
                                    cx,
                                    move |this, _, _, cx| {
                                        cx.write_to_clipboard(ClipboardItem::new_string(
                                            rel_copy.clone(),
                                        ));
                                        let _ = this.context.window.notify("已复制文档路径", cx);
                                    },
                                )),
                        ),
                )
                .child(
                    div()
                        .id("kn_md_scroll")
                        .track_scroll(&self.kn_scroll_handle)
                        .flex_1()
                        .min_h_0()
                        .overflow_y_scroll()
                        .p_5()
                        .when_some(self.kn_md_view.as_ref(), |d, mv| d.child(mv.view())),
                );
        } else {
            right_pane = right_pane.child(
                div()
                    .p_6()
                    .text_size(theme.ui_text(13.0))
                    .text_color(theme.colors.foreground.secondary)
                    .child("在左侧选择一篇知识文档，即可原生渲染 Markdown、Mermaid 图表与 SQL 代码块。"),
            );
        }

        let mut row = div().flex_1().min_h_0().flex();
        if kn_collapsed {
            row = row.child(design::collapsed_pane_rail(
                "kn_expand_rail",
                "icons/book.svg",
                format!("展开知识库文档目录 ({} 篇)", self.kn_stats.total_docs),
                Some(self.kn_stats.total_docs),
                theme,
                cx,
                |this, _, _, cx| {
                    this.state_entity.update(cx, |s, cx| {
                        s.settings.layout.knowledge_tree_collapsed = false;
                        let _ = s.save_settings();
                        cx.notify();
                    });
                },
            ));
        } else {
            let dragging = self
                .pane_drag
                .is_some_and(|d| d.key == WorkspaceSplitKey::KnowledgeTree);
            row = row.child(left_pane).child(design::vertical_resize_splitter(
                "kn_tree_splitter",
                WorkspaceSplitKey::KnowledgeTree,
                200.0,
                540.0,
                288.0,
                dragging,
                theme,
                cx,
                |this, cx| {
                    this.state_entity
                        .read(cx)
                        .settings
                        .layout
                        .knowledge_tree_width
                },
                |this| &mut this.pane_drag,
                |this, w, cx| {
                    this.state_entity
                        .update(cx, |s, _| s.settings.layout.knowledge_tree_width = w);
                    cx.notify();
                },
                |this, w, cx| {
                    this.state_entity.update(cx, |s, cx| {
                        s.settings.layout.knowledge_tree_width = w;
                        let _ = s.save_settings();
                        cx.notify();
                    });
                },
            ));
        }
        row.child(right_pane).into_any_element()
    }

    fn render_codegraph_tab(
        &mut self,
        ws: &CachedWorkspace,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = self.context.window.theme(cx);
        let is_indexing = self
            .state_entity
            .read(cx)
            .codegraph_indexing
            .contains(&ws.config.id);

        let stats_line = match &self.cg_stats {
            Some(st) => format!(
                "{} 文件 · {} 符号 · {} REST · {} SQL表",
                st.total_files, st.total_symbols, st.total_endpoints, st.total_tables
            ),
            None => "正在加载代码图谱索引…".to_string(),
        };

        let mut mode_bar = div().flex().items_center().gap(px(4.0)).flex_wrap();
        for &(mode, label) in &[
            (CodeGraphPerspective::Overview, "全景拓扑"),
            (CodeGraphPerspective::Symbols, "符号检索"),
            (CodeGraphPerspective::Endpoints, "REST 端点"),
            (CodeGraphPerspective::SqlTables, "SQL 表"),
        ] {
            mode_bar = mode_bar.child(design::compact_action(
                format!("cg_mode_{label}"),
                None,
                label,
                false,
                self.cg_perspective == mode,
                false,
                None,
                theme,
                cx,
                move |this, _, _, cx| {
                    this.cg_perspective = mode;
                    this.reload_codegraph_list_async(cx);
                },
            ));
        }

        let mut left_list = div()
            .id("cg_left_list")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .p_2()
            .flex()
            .flex_col()
            .gap(px(4.0));

        match self.cg_perspective {
            CodeGraphPerspective::Overview => {
                if let Some(ref ov) = self.cg_overview {
                    for (idx, repo) in ov.repositories.iter().enumerate() {
                        let first_ep = repo.key_entrypoints.first().cloned();
                        let has_endpoints = repo.endpoint_count > 0;
                        let filter_seed = if has_endpoints {
                            String::new()
                        } else {
                            repo.repo_id.clone()
                        };
                        left_list = left_list.child(
                            div()
                                .id(SharedString::from(format!("cg_ov_repo_{idx}")))
                                .px(px(10.0))
                                .py(px(8.0))
                                .rounded(px(7.0))
                                .border_1()
                                .border_color(theme.colors.stroke.subtle)
                                .bg(theme.colors.surface.raised)
                                .hover_style(move |s| {
                                    s.border_color(theme.colors.accent.foreground.opacity(0.45))
                                        .bg(theme.hover_overlay())
                                })
                                .cursor_pointer()
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.cg_perspective = if has_endpoints {
                                        CodeGraphPerspective::Endpoints
                                    } else {
                                        CodeGraphPerspective::Symbols
                                    };
                                    this.cg_search_input
                                        .update(cx, |i, cx| i.set_text(filter_seed.clone(), cx));
                                    this.reload_codegraph_list_async(cx);
                                }))
                                .flex()
                                .flex_col()
                                .gap(px(3.0))
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .justify_between()
                                        .child(
                                            div()
                                                .text_size(theme.ui_text(12.5))
                                                .font_weight(FontWeight::SEMIBOLD)
                                                .text_color(theme.colors.foreground.emphasis)
                                                .child(format!("{} · {}", repo.repo_id, repo.name)),
                                        )
                                        .child(design::semantic_pill(
                                            repo.kind.clone(),
                                            theme.colors.status.info,
                                            theme,
                                        )),
                                )
                                .child(
                                    div()
                                        .text_size(theme.ui_text(11.0))
                                        .text_color(theme.colors.foreground.secondary)
                                        .child(format!(
                                            "{} 文件 · {} 符号 · {} 端点",
                                            repo.file_count, repo.symbol_count, repo.endpoint_count
                                        )),
                                )
                                .when_some(first_ep, |d, ep| {
                                    d.child(
                                        div()
                                            .text_size(theme.ui_text(10.5))
                                            .text_color(theme.colors.foreground.secondary)
                                            .overflow_hidden()
                                            .whitespace_nowrap()
                                            .text_ellipsis()
                                            .child(ep),
                                    )
                                }),
                        );
                    }
                }
            }
            CodeGraphPerspective::Symbols => {
                for (idx, sym) in self.cg_symbols.iter().enumerate() {
                    let target = sym.name.clone();
                    let title = format!("符号链路 · {} ({})", sym.name, sym.repo_id);
                    let abs = PathBuf::from(&sym.abs_path);
                    left_list = left_list.child(
                        div()
                            .id(SharedString::from(format!("cg_sym_{idx}")))
                            .px(px(10.0))
                            .py(px(7.0))
                            .rounded(px(6.0))
                            .hover_style(move |s| s.bg(theme.hover_overlay()))
                            .cursor_pointer()
                            .flex()
                            .flex_col()
                            .gap(px(2.0))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.inspect_codegraph_target_async(
                                    target.clone(),
                                    title.clone(),
                                    Some(abs.clone()),
                                    cx,
                                );
                            }))
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .justify_between()
                                    .gap_2()
                                    .child(
                                        div()
                                            .text_size(theme.ui_text(12.5))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(theme.colors.foreground.emphasis)
                                            .overflow_hidden()
                                            .whitespace_nowrap()
                                            .text_ellipsis()
                                            .child(sym.name.clone()),
                                    )
                                    .child(design::semantic_pill(
                                        sym.kind.clone(),
                                        theme.colors.status.info,
                                        theme,
                                    )),
                            )
                            .child(
                                div()
                                    .text_size(theme.ui_text(10.5))
                                    .text_color(theme.colors.foreground.secondary)
                                    .overflow_hidden()
                                    .whitespace_nowrap()
                                    .text_ellipsis()
                                    .child(format!("[{}] {}:{}", sym.repo_id, sym.rel_path, sym.start_line)),
                            ),
                    );
                }
            }
            CodeGraphPerspective::Endpoints => {
                for (idx, ep) in self.cg_endpoints.iter().enumerate() {
                    let route = ep.route_path.clone().unwrap_or_else(|| ep.name.clone());
                    let target = route.clone();
                    let title = format!("REST 契约 · {route}");
                    let abs = PathBuf::from(&ep.abs_path);
                    left_list = left_list.child(
                        div()
                            .id(SharedString::from(format!("cg_ep_{idx}")))
                            .px(px(10.0))
                            .py(px(7.0))
                            .rounded(px(6.0))
                            .hover_style(move |s| s.bg(theme.hover_overlay()))
                            .cursor_pointer()
                            .flex()
                            .flex_col()
                            .gap(px(2.0))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.inspect_codegraph_target_async(
                                    target.clone(),
                                    title.clone(),
                                    Some(abs.clone()),
                                    cx,
                                );
                            }))
                            .child(
                                div()
                                    .text_size(theme.ui_text(12.0))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(theme.colors.accent.foreground)
                                    .overflow_hidden()
                                    .whitespace_nowrap()
                                    .text_ellipsis()
                                    .child(route),
                            )
                            .child(
                                div()
                                    .text_size(theme.ui_text(10.5))
                                    .text_color(theme.colors.foreground.secondary)
                                    .overflow_hidden()
                                    .whitespace_nowrap()
                                    .text_ellipsis()
                                    .child(format!("[{}] {} ({})", ep.repo_id, ep.name, ep.rel_path)),
                            ),
                    );
                }
            }
            CodeGraphPerspective::SqlTables => {
                for (idx, tbl) in self.cg_tables.iter().enumerate() {
                    let target = tbl.table_name.clone();
                    let title = format!("SQL 表依赖 · {}", tbl.table_name);
                    left_list = left_list.child(
                        div()
                            .id(SharedString::from(format!("cg_tbl_{idx}")))
                            .px(px(10.0))
                            .py(px(7.0))
                            .rounded(px(6.0))
                            .hover_style(move |s| s.bg(theme.hover_overlay()))
                            .cursor_pointer()
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap_2()
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.inspect_codegraph_target_async(
                                    target.clone(),
                                    title.clone(),
                                    None,
                                    cx,
                                );
                            }))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .flex()
                                    .flex_col()
                                    .gap(px(2.0))
                                    .child(
                                        div()
                                            .text_size(theme.ui_text(12.0))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(theme.colors.foreground.emphasis)
                                            .overflow_hidden()
                                            .whitespace_nowrap()
                                            .text_ellipsis()
                                            .child(tbl.table_name.clone()),
                                    )
                                    .child(
                                        div()
                                            .text_size(theme.ui_text(10.5))
                                            .text_color(theme.colors.foreground.secondary)
                                            .overflow_hidden()
                                            .whitespace_nowrap()
                                            .text_ellipsis()
                                            .child(format!("[{}] {}", tbl.repo_id, tbl.rel_path)),
                                    ),
                            )
                            .child(design::semantic_pill(
                                format!("{} 引用", tbl.ref_count),
                                theme.colors.status.warning,
                                theme,
                            )),
                    );
                }
            }
        }

        let cg_w = self
            .state_entity
            .read(cx)
            .settings
            .layout
            .codegraph_rail_width;
        let cg_collapsed = self
            .state_entity
            .read(cx)
            .settings
            .layout
            .codegraph_rail_collapsed;

        let ws_cfg_inc = ws.config.clone();
        let ws_cfg_full = ws.config.clone();
        let left_pane = div()
            .w(px(cg_w))
            .flex_shrink_0()
            .h_full()
            .bg(theme.colors.surface.canvas)
            .flex()
            .flex_col()
            .child(
                div()
                    .p_2()
                    .border_b_1()
                    .border_color(theme.colors.stroke.subtle)
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap_1()
                            .child(
                                div()
                                    .text_size(theme.ui_text(12.0))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(theme.colors.foreground.emphasis)
                                    .child("代码图谱索引"),
                            )
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(3.0))
                                    .when(is_indexing, |d| {
                                        d.child(design::busy_spinner(
                                            "cg_idx_spin",
                                            theme.colors.accent.foreground,
                                            13.0,
                                        ))
                                    })
                                    .child(design::compact_action(
                                        "cg_inc_rebuild",
                                        Some("icons/refresh.svg"),
                                        "增量",
                                        false,
                                        false,
                                        false,
                                        Some("增量扫描变更源码并更新代码图谱".into()),
                                        theme,
                                        cx,
                                        move |this, _, _, cx| {
                                            rebuild_codegraph_for(
                                                ws_cfg_inc.clone(),
                                                None,
                                                false,
                                                Some(&this.context.window),
                                                cx,
                                            );
                                        },
                                    ))
                                    .child(design::compact_action(
                                        "cg_full_rebuild",
                                        None,
                                        "全量",
                                        false,
                                        false,
                                        false,
                                        Some("全量重建所有子仓代码图谱索引".into()),
                                        theme,
                                        cx,
                                        move |this, _, _, cx| {
                                            rebuild_codegraph_for(
                                                ws_cfg_full.clone(),
                                                None,
                                                true,
                                                Some(&this.context.window),
                                                cx,
                                            );
                                        },
                                    ))
                                    .child(design::icon_toolbar_btn(
                                        "cg_collapse_btn",
                                        "icons/chevron_left.svg",
                                        "收起索引列表以全宽查看拓扑图与详情",
                                        false,
                                        theme,
                                        cx,
                                        |this, _, _, cx| {
                                            this.state_entity.update(cx, |s, cx| {
                                                s.settings.layout.codegraph_rail_collapsed = true;
                                                let _ = s.save_settings();
                                                cx.notify();
                                            });
                                        },
                                    )),
                            ),
                    )
                    .child(
                        div()
                            .text_size(theme.ui_text(11.0))
                            .text_color(theme.colors.foreground.secondary)
                            .child(stats_line),
                    )
                    .child(mode_bar)
                    .when(self.cg_perspective != CodeGraphPerspective::Overview, |d| {
                        d.child(self.cg_search_input.clone())
                    }),
            )
            .child(left_list);

        // Right pane: Mermaid Flowchart + structured Markdown rendered by native MarkdownView
        let md_for_copy = self.cg_active_markdown.clone();
        let def_open_opt = self.cg_active_def_path.clone();
        let ed_cg = self.state_entity.read(cx).settings.external_editor_app.clone();

        let right_pane = div()
            .flex_1()
            .min_w_0()
            .h_full()
            .flex()
            .flex_col()
            .bg(theme.colors.surface.canvas)
            .child(
                div()
                    .h(px(36.0))
                    .px_4()
                    .border_b_1()
                    .border_color(theme.colors.stroke.subtle)
                    .bg(theme.colors.surface.raised)
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(
                        div()
                            .text_size(theme.ui_text(12.5))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme.colors.foreground.emphasis)
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis()
                            .child(self.cg_selected_title.clone()),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(6.0))
                            .when_some(def_open_opt, |d, abs| {
                                let ed = ed_cg.clone();
                                d.child(design::compact_action(
                                    "cg_open_def_file",
                                    Some("icons/open_external.svg"),
                                    format!("在 {} 打开定义", app_display_name(&ed)),
                                    false,
                                    false,
                                    false,
                                    None,
                                    theme,
                                    cx,
                                    move |_, _, _, _| {
                                        let _ = open_in_external_app(&ed, &abs);
                                    },
                                ))
                            })
                            .child(design::compact_action(
                                "cg_copy_md_ai",
                                Some("icons/copy.svg"),
                                "复制上下文给 AI",
                                false,
                                false,
                                false,
                                Some("复制 Mermaid 调用链路与引用清单为 Markdown".into()),
                                theme,
                                cx,
                                move |this, _, _, cx| {
                                    cx.write_to_clipboard(ClipboardItem::new_string(
                                        md_for_copy.clone(),
                                    ));
                                    let _ = this
                                        .context
                                        .window
                                        .notify("已复制代码图谱上下文给 AI", cx);
                                },
                            )),
                    ),
            )
            .child(
                div()
                    .id("cg_md_scroll")
                    .track_scroll(&self.cg_scroll_handle)
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .p_5()
                    .when_some(self.cg_md_view.as_ref(), |d, mv| d.child(mv.view())),
            );

        let mut row = div().flex_1().min_h_0().flex();
        if cg_collapsed {
            row = row.child(design::collapsed_pane_rail(
                "cg_expand_rail",
                "icons/code.svg",
                "展开代码图谱索引与检索面板",
                self.cg_stats.as_ref().map(|s| s.total_endpoints),
                theme,
                cx,
                |this, _, _, cx| {
                    this.state_entity.update(cx, |s, cx| {
                        s.settings.layout.codegraph_rail_collapsed = false;
                        let _ = s.save_settings();
                        cx.notify();
                    });
                },
            ));
        } else {
            let dragging = self
                .pane_drag
                .is_some_and(|d| d.key == WorkspaceSplitKey::CodeGraphRail);
            row = row.child(left_pane).child(design::vertical_resize_splitter(
                "cg_rail_splitter",
                WorkspaceSplitKey::CodeGraphRail,
                220.0,
                560.0,
                312.0,
                dragging,
                theme,
                cx,
                |this, cx| {
                    this.state_entity
                        .read(cx)
                        .settings
                        .layout
                        .codegraph_rail_width
                },
                |this| &mut this.pane_drag,
                |this, w, cx| {
                    this.state_entity
                        .update(cx, |s, _| s.settings.layout.codegraph_rail_width = w);
                    cx.notify();
                },
                |this, w, cx| {
                    this.state_entity.update(cx, |s, cx| {
                        s.settings.layout.codegraph_rail_width = w;
                        let _ = s.save_settings();
                        cx.notify();
                    });
                },
            ));
        }
        row.child(right_pane).into_any_element()
    }

    fn render_plugins_tab(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let theme = self.context.window.theme(cx);
        let settings = self.state_entity.read(cx).settings.clone();
        let plugins_dir = default_global_plugins_dir();

        let mut container = div()
            .id("plugins_tab_scroll")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .p_5()
            .flex()
            .flex_col()
            .gap_4();

        // Layer 1: Built-in modular plugins
        let mut builtin_grid = div().flex().flex_col().gap_2();
        for desc in builtin_plugins() {
            let enabled = settings.is_plugin_enabled(desc.id, desc.default_enabled);
            let pid = desc.id.to_string();
            builtin_grid = builtin_grid.child(
                design::flat_card(theme).child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap_3()
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .flex()
                                .flex_col()
                                .gap(px(3.0))
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap(px(6.0))
                                        .child(
                                            div()
                                                .text_size(theme.ui_text(13.0))
                                                .font_weight(FontWeight::SEMIBOLD)
                                                .text_color(theme.colors.foreground.emphasis)
                                                .child(desc.name_zh),
                                        )
                                        .child(design::semantic_pill(
                                            desc.id,
                                            theme.colors.status.info,
                                            theme,
                                        ))
                                        .child(design::semantic_pill(
                                            format!("v{}", desc.version),
                                            theme.colors.status.success,
                                            theme,
                                        )),
                                )
                                .child(
                                    div()
                                        .text_size(theme.ui_text(12.0))
                                        .text_color(theme.colors.foreground.secondary)
                                        .child(desc.description_zh),
                                ),
                        )
                        .child(design::compact_action(
                            format!("plug_builtin_tog_{}", desc.id),
                            Some(if enabled { "icons/check.svg" } else { "icons/minus.svg" }),
                            if enabled { "已启用" } else { "已停用" },
                            false,
                            enabled,
                            false,
                            Some("切换此内置模块插件的 UI 与 MCP 能力开关".into()),
                            theme,
                            cx,
                            move |this, _, _, cx| {
                                this.state_entity.update(cx, |s, cx| {
                                    s.settings.set_plugin_enabled(&pid, !enabled);
                                    let _ = s.save_settings();
                                    cx.notify();
                                });
                                notify_gitspace_changed(cx);
                                cx.notify();
                            },
                        )),
                ),
            );
        }

        container = container.child(
            div()
                .flex()
                .flex_col()
                .gap_2()
                .child(
                    div()
                        .text_size(theme.ui_text(14.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme.colors.foreground.emphasis)
                        .child("内置核心模块插件（Layer 1）"),
                )
                .child(builtin_grid),
        );

        // Layer 2: External third-party plugins
        let dir_for_scaffold = plugins_dir.clone();
        let dir_for_finder = plugins_dir.clone();
        let mut ext_section = div()
            .flex()
            .flex_col()
            .gap_2()
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .flex_wrap()
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(2.0))
                            .child(
                                div()
                                    .text_size(theme.ui_text(14.0))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(theme.colors.foreground.emphasis)
                                    .child(format!(
                                        "第三方进程隔离插件（Layer 2 · 已发现 {} 个）",
                                        self.external_plugins.len()
                                    )),
                            )
                            .child(
                                div()
                                    .text_size(theme.ui_text(11.5))
                                    .text_color(theme.colors.foreground.secondary)
                                    .child(format!(
                                        "扫描目录：{} 及当前工作区 .gitspace/plugins/（支持 mcp-stdio 工具代理与 hook-cli 钩子）",
                                        plugins_dir.display()
                                    )),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(6.0))
                            .child(design::compact_action(
                                "plug_ext_rescan",
                                Some("icons/refresh.svg"),
                                "刷新扫描",
                                false,
                                false,
                                false,
                                None,
                                theme,
                                cx,
                                |this, _, _, cx| {
                                    this.reload_plugins(cx);
                                    this.notice = Some((true, "已重新扫描第三方插件目录".into()));
                                    cx.notify();
                                },
                            ))
                            .child(design::compact_action(
                                "plug_ext_scaffold",
                                Some("icons/plus.svg"),
                                "生成示例插件",
                                true,
                                false,
                                false,
                                Some("在 ~/.gitspace/plugins/example-hello 生成可运行的 Python MCP 示例插件".into()),
                                theme,
                                cx,
                                move |this, _, _, cx| {
                                    match scaffold_example_plugin(&dir_for_scaffold) {
                                        Ok(path) => {
                                            this.reload_plugins(cx);
                                            this.notice = Some((
                                                true,
                                                format!("已生成示例插件：{}", path.display()).into(),
                                            ));
                                        }
                                        Err(e) => {
                                            this.notice = Some((false, format!("生成失败：{e}").into()));
                                        }
                                    }
                                    cx.notify();
                                },
                            ))
                            .child(design::compact_action(
                                "plug_ext_open_dir",
                                Some("icons/folder.svg"),
                                "打开插件目录",
                                false,
                                false,
                                false,
                                None,
                                theme,
                                cx,
                                move |_, _, _, _| {
                                    let _ = std::fs::create_dir_all(&dir_for_finder);
                                    let _ = open_in_external_app("Finder", &dir_for_finder);
                                },
                            )),
                    ),
            );

        if self.external_plugins.is_empty() {
            ext_section = ext_section.child(
                design::flat_card(theme).child(
                    div()
                        .text_size(theme.ui_text(12.0))
                        .text_color(theme.colors.foreground.secondary)
                        .child("尚未安装第三方插件。点击右上角「生成示例插件」可一键创建 `example-hello` MCP Stdio 插件并立即探测它的 `plugin.example.hello.ping` 工具。"),
                ),
            );
        } else {
            for (idx, plugin) in self.external_plugins.iter().enumerate() {
                let pid = plugin.manifest.id.clone();
                let enabled = plugin.enabled;
                let plugin_for_probe = plugin.clone();
                let probed = self.probed_tools.get(&pid).cloned();

                let mut card = design::flat_card(theme).child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap_3()
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .flex()
                                .flex_col()
                                .gap(px(3.0))
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap(px(6.0))
                                        .flex_wrap()
                                        .child(
                                            div()
                                                .text_size(theme.ui_text(13.0))
                                                .font_weight(FontWeight::SEMIBOLD)
                                                .text_color(theme.colors.foreground.emphasis)
                                                .child(plugin.manifest.name.clone()),
                                        )
                                        .child(design::semantic_pill(
                                            plugin.scope.label_zh(),
                                            theme.colors.status.info,
                                            theme,
                                        ))
                                        .child(design::semantic_pill(
                                            plugin.manifest.runtime.protocol.label_zh(),
                                            theme.colors.status.warning,
                                            theme,
                                        )),
                                )
                                .child(
                                    div()
                                        .text_size(theme.ui_text(12.0))
                                        .text_color(theme.colors.foreground.secondary)
                                        .child(plugin.manifest.description.clone()),
                                )
                                .child(
                                    div()
                                        .text_size(theme.ui_text(11.0))
                                        .text_color(theme.colors.foreground.secondary)
                                        .child(format!(
                                            "ID: {} · 命令: {} {} · 目录: {}",
                                            plugin.manifest.id,
                                            plugin.manifest.runtime.command,
                                            plugin.manifest.runtime.args.join(" "),
                                            plugin.plugin_dir.display()
                                        )),
                                ),
                        )
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(6.0))
                                .when(
                                    plugin.manifest.runtime.protocol
                                        == ExternalPluginProtocol::McpStdio
                                        && plugin.manifest.capabilities.mcp_tools,
                                    |d| {
                                        d.child(design::compact_action(
                                            format!("plug_probe_{idx}"),
                                            Some("icons/lightning.svg"),
                                            "探测 MCP 工具",
                                            false,
                                            false,
                                            false,
                                            None,
                                            theme,
                                            cx,
                                            move |this, _, _, cx| {
                                                this.probe_external_plugin_async(
                                                    plugin_for_probe.clone(),
                                                    cx,
                                                );
                                            },
                                        ))
                                    },
                                )
                                .child(design::compact_action(
                                    format!("plug_ext_tog_{idx}"),
                                    Some(if enabled { "icons/check.svg" } else { "icons/minus.svg" }),
                                    if enabled { "已启用" } else { "已停用" },
                                    false,
                                    enabled,
                                    false,
                                    None,
                                    theme,
                                    cx,
                                    move |this, _, _, cx| {
                                        this.state_entity.update(cx, |s, cx| {
                                            s.settings.set_plugin_enabled(&pid, !enabled);
                                            let _ = s.save_settings();
                                            cx.notify();
                                        });
                                        this.reload_plugins(cx);
                                    },
                                )),
                        ),
                );

                if let Some(specs) = probed {
                    let mut tools_box = div()
                        .pt_2()
                        .border_t_1()
                        .border_color(theme.colors.stroke.subtle)
                        .flex()
                        .flex_col()
                        .gap(px(3.0));
                    for sp in specs {
                        tools_box = tools_box.child(
                            div()
                                .text_size(theme.ui_text(11.5))
                                .text_color(theme.colors.accent.foreground)
                                .child(format!("• {} — {}", sp.namespaced_name, sp.description)),
                        );
                    }
                    card = card.child(tools_box);
                }
                ext_section = ext_section.child(card);
            }
        }

        container = container.child(ext_section);
        container.into_any_element()
    }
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
            (Some(ws), WorkspaceTab::CodeGraph) => self.render_codegraph_tab(ws, cx),
            (None, _) => div()
                .flex_1()
                .p_6()
                .text_size(theme.ui_text(13.0))
                .text_color(theme.colors.foreground.secondary)
                .child("正在加载聚合工作空间，或请通过顶部工作区切换器打开包含 praxis.toml 的项目目录。")
                .into_any_element(),
        };

        root.child(body)
    }
}
