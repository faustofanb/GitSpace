//! Streamlined Cross-Repository AI Code Review Cockpit (`ai-review` RepositoryView).
//!
//! Designed around Fork + Linear clarity:
//! - Single 36px top bar: File-list toggle | Task dropdown | View-options dropdown | Risk/Annotation pills | AI menu.
//! - Zero duplicate toolbars: leverages GitComet's native DiffPane header, gutter-click inline
//!   annotation composer, selection context actions, and right-click file menus.
//! - Sleek 272px file panel with Zed file-type icons, quiet tabular diff deltas, live filtering,
//!   one-click reviewed toggle, and a calm collapsible Human Commit Drawer.
//! - All Git & SQLite mutations run off the UI thread via `background_executor()`.


mod menus;
mod commands;
mod pick;
mod queue;
use queue::{Lane,TreeSnapshot,next_pending};
mod render;
use menus::AnnotationComposer;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;

use gitcomet_core::diff_engine::DiffEngine;
use gitcomet_extension_api::{
    DiffAnnotation, DiffAnnotations, DiffBar, DiffBarItem, DiffFileNavigation, DiffHostedView,
    DiffInset, DiffLayout, DiffLineRange, DiffLineSide, DiffPane, DiffPaneEvent, DiffPaneOptions,
    DiffPanePolicy, DiffScrollAnchor, DiffSelectionAction, DiffSnapshot, HostedAction,
    HostedMenuItem, PopOutWindow, RepositoryViewContext, RowGlyph, SettingsTarget,
};
use gitcomet_ui_kit::TextInputChanged;
use gitcomet_ui_kit::components::{Button, ButtonStyle, TextInput, TextInputOptions};
use gitcomet_ui_kit::file_icons::file_icon_for_path;
use gitcomet_ui_kit::gpui::prelude::*;
use gitcomet_ui_kit::gpui::{
    App, AsyncApp, Bounds, ClipboardItem, ColorExt, Context, Entity, FocusHandle, FontWeight,
    KeyDownEvent, MouseButton, MouseDownEvent, Pixels, Point, ScrollHandle, SharedString, Subscription,
    WeakEntity, Window, div, px, rgb_to_hsla,
};
use gitcomet_ui_kit::icons::svg_icon;
use gitcomet_ui_kit::theme::AppTheme;
use gitcomet_ui_kit::tooltip::GitCometTooltipExt as _;
use gitspace_review::{
    AnnotationSeverity, AnnotationStatus, CommitReadinessReport, FileReviewStatus, NewAnnotation, ReviewAnnotation,
    ReviewBucket, ReviewFileItem, ReviewGroup, ReviewScope, ReviewStore, RiskAuditReport,
    TaskReviewBundle, aggregate_task_review_with_keywords, build_ai_review_brief,
    classify_file_risk_with_keywords, evaluate_commit_readiness, extract_changed_symbols,
    generate_commit_message_with_template, run_static_risk_audit,
};
use gitspace_turns::{TurnRecord, TurnRepoInput, TurnSource, TurnStore};
use gitspace_workspace::git_cmd::{run_git, run_git_locked, run_git_status_ok};
use gitspace_workspace::scanner::TaskGroup;
use gitspace_workflow::WorkflowStore;
use gitspace_workspace::{
    AiAgentLaunchMode, DefaultDiffLayout, FileHistoryEntry, FileListGrouping, LineBlameInfo,
    RequirementDocItem, app_display_name, blame_file_lines, commit_staged, discard_file_changes,
    discover_requirement_docs, launch_agent_externally, list_file_history,
    list_recent_commit_messages, read_requirement_doc_preview, resolve_editor_for_repo_kind,
    run_agent_prompt_cli, run_custom_command, stage_all, unstage_all,
};

use crate::design;
use crate::file_tree::{FileTreeRow, build_section_tree_rows, collect_section_dir_keys};
use crate::state::{
    GITSPACE_SIGNAL, GitSpaceState, build_open_with_app_items, build_terminal_and_command_items,
    build_terminal_and_command_items_for_repo, gitspace_state, open_in_external_app,
    prompt_and_switch_workspace, refresh_workspace_for, switch_to_workspace,
};
use crate::{
    AI_REVIEW_VIEW, AI_TURNS_PANEL, SETTINGS_REVIEW_PAGE, SETTINGS_WORKFLOW_PAGE, extension_id,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ReviewSplitKey {
    FileTree,
}

/// A repository ID alone is not unique between requirements or workspace roots.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct CommitTarget {
    workspace_id: String,
    req_id: String,
    repo_id: String,
    worktree: PathBuf,
}

/// Store only inactive drafts; an empty editor must not resurrect a previously cleared draft.
fn swap_commit_draft(
    drafts: &mut HashMap<CommitTarget, (String, bool)>,
    old: Option<CommitTarget>,
    text: &str,
    amend: bool,
    target: Option<&CommitTarget>,
) -> (String, bool) {
    if let Some(old) = old {
        if !text.is_empty() || amend {
            drafts.insert(old, (text.to_owned(), amend));
        }
    }
    target.and_then(|t| drafts.remove(t)).unwrap_or_default()
}

/// Build a fresh editor so undo and scroll state cannot cross repository boundaries.
fn commit_input(multiline: bool, text: String, cx: &mut Context<TextInput>) -> TextInput {
    let mut input = TextInput::new_inert(
        TextInputOptions {
            placeholder: if multiline {
                "输入提交说明（首行主题，空行后可写正文）".into()
            } else {
                "输入提交说明（如 feat(mes): ...）".into()
            },
            multiline,
            soft_wrap: multiline,
            min_lines: if multiline { 3 } else { 1 },
            ..TextInputOptions::default()
        },
        cx,
    );
    if multiline {
        input.set_scrollable(ScrollHandle::new(), 144.0, cx);
    }
    if !text.is_empty() {
        input.set_text(text, cx);
    }
    input
}

/// Streamlined Cross-repo AI Review Cockpit view.
pub struct AiReviewView {
    context: RepositoryViewContext,
    state_entity: Entity<GitSpaceState>,
    _observe: Subscription,
    _filter_sub: Subscription,
    focus_handle: FocusHandle,
    pane_drag: Option<design::VerticalResizeDragState<ReviewSplitKey>>,
    scope: ReviewScope,
    grouping: FileListGrouping,
    tree_view: bool,
    compact_empty_dirs: bool,
    diff_layout: DefaultDiffLayout,
    exclude_local_files: bool,
    use_difftastic: bool,
    show_blame: bool,
    only_unreviewed: bool,
    show_file_list: bool,
    lamp_boot_repos: BTreeSet<String>,
    pick_generation: u64,
    pick_panel: Option<pick::Panel>,
    debug_all: bool,
    debug_visible: bool,
    debug_editor: Option<commands::CommandEditor>,
    show_commit_drawer: bool,
    commit_repos: Vec<CommitTarget>,
    commit_target: Option<CommitTarget>,
    commit_drafts: HashMap<CommitTarget, (String, bool)>,
    commit_history_gen: u64,
    commit_amend: bool,
    commit_msg_input: Entity<TextInput>,
    commit_msg_multiline: bool,
    recent_messages: Vec<String>,
    armed_discard_key: Option<(String, String)>,
    show_file_history: bool,
    file_history: Vec<FileHistoryEntry>,
    show_praxis_drawer: bool,
    show_docs_drawer: bool,
    req_docs: Vec<RequirementDocItem>,
    selected_doc_path: Option<PathBuf>,
    selected_doc_preview: Option<String>,
    show_risk_audit: bool,
    risk_audit: Option<RiskAuditReport>,
    show_readiness_drawer: bool,
    readiness_report: Option<CommitReadinessReport>,
    show_annotations_bar: bool,
    task_annotations: Vec<ReviewAnnotation>,
    filter_input: Entity<TextInput>,
    collapsed_groups: BTreeSet<String>,
    collapsed_dirs: BTreeSet<String>,
    lane_scroll: [ScrollHandle;3],
    tree_snapshot: Option<TreeSnapshot>,
    selected_lane: Lane,
    reveal_selection: bool,
    reload_queued: bool,
    reload_gen: u64,
    file_load_gen: u64,
    is_loading_bundle: bool,
    is_busy_op: bool,
    bundle: Option<TaskReviewBundle>,
    selected_key: Option<(String, String)>,
    diff_pane: Option<DiffPane>,
    active_composer: Option<DiffHostedView>,
    full_file_popout: Option<PopOutWindow>,
    status_banner: Option<SharedString>,
    blame_cache: HashMap<(String, String, bool), Arc<Vec<LineBlameInfo>>>,
    selected_range: Option<DiffLineRange>,
    selected_line_blame: Option<LineBlameInfo>,
    blame_loading: bool,
    blame_req_gen: u64,
    /// Captured AI shadow turns for the active requirement (for per-turn incremental diff review).
    available_turns: Vec<TurnRecord>,
    /// When `Some(turn_number)`, restricts review to the exact incremental delta of that AI turn.
    selected_turn_filter: Option<i64>,
    /// Per-repo `(from_oid, to_oid)` snapshot refs when `selected_turn_filter` is active.
    turn_ref_map: HashMap<String, (String, String)>,
}

impl AiReviewView {
    /// Initialize the review view and its independent commit editor.
    pub fn new(context: RepositoryViewContext, cx: &mut Context<Self>) -> Self {
        let state_entity = gitspace_state(cx);
        let workdir = context.repository.workdir().to_path_buf();
        let (settings, needs_refresh) = {
            let s = state_entity.read(cx);
            (s.settings.clone(), s.workspace_for_path(&workdir).is_none())
        };
        if needs_refresh {
            refresh_workspace_for(&workdir, None, cx);
        }
        let observe = cx.observe(&state_entity, |this, state, cx| {
            let s = state.read(cx);
            // Scan start and finish both notify. Wait for the final snapshot.
            if s.find_workspace_root(this.context.repository.workdir()).is_some_and(|r| s.loading_roots.contains(&r)) {
                return;
            }
            if this.bundle.is_some() && (this.is_loading_bundle || this.is_busy_op) {
                this.reload_queued = true;
                return;
            }
            this.reload_bundle(cx);
        });

        let filter_input = cx.new(|cx| {
            TextInput::new_inert(
                TextInputOptions {
                    placeholder: "筛选本仓文件名 / 路径…".into(),
                    ..TextInputOptions::default()
                },
                cx,
            )
        });
        let filter_sub = cx.subscribe(&filter_input, |this, _, _: &TextInputChanged, cx| {
            this.sync_filter(cx);
        });

        let commit_multiline = settings.commit_message_multiline;
        let commit_msg_input = cx.new(|cx| commit_input(commit_multiline, String::new(), cx));

        let mut collapsed = BTreeSet::new();
        for lane in [Lane::Work,Lane::Index,Lane::Range] {
            collapsed.insert(lane.section(ReviewBucket::Tests.label_zh()));
            collapsed.insert(lane.section(ReviewBucket::GeneratedOrNoise.label_zh()));
        }

        let mut view = Self {
            context,
            state_entity,
            _observe: observe,
            _filter_sub: filter_sub,
            focus_handle: cx.focus_handle(),
            pane_drag: None,
            scope: ReviewScope::WorkingTree,
            grouping: settings.default_file_grouping,
            tree_view: settings.review_tree_view,
            compact_empty_dirs: settings.review_compact_empty_dirs,
            diff_layout: settings.default_diff_layout,
            exclude_local_files: settings.exclude_local_files,
            use_difftastic: settings.default_difftastic,
            show_blame: false,
            only_unreviewed: false,
            show_file_list: !settings.layout.review_tree_collapsed,
            lamp_boot_repos: BTreeSet::new(),
            pick_generation: 0,
            pick_panel: None,
            debug_all: false,
            debug_visible: true,
            debug_editor: None,
            show_commit_drawer: false,
            commit_repos: Vec::new(),
            commit_target: None,
            commit_drafts: HashMap::new(),
            commit_history_gen: 0,
            commit_amend: false,
            commit_msg_input,
            commit_msg_multiline: commit_multiline,
            recent_messages: Vec::new(),
            armed_discard_key: None,
            show_file_history: false,
            file_history: Vec::new(),
            show_praxis_drawer: false,
            show_docs_drawer: false,
            req_docs: Vec::new(),
            selected_doc_path: None,
            selected_doc_preview: None,
            show_risk_audit: false,
            risk_audit: None,
            show_readiness_drawer: false,
            readiness_report: None,
            show_annotations_bar: false,
            task_annotations: Vec::new(),
            filter_input,
            collapsed_groups: collapsed,
            collapsed_dirs: BTreeSet::new(),
            lane_scroll: Default::default(),
            tree_snapshot: None,
            selected_lane: Lane::Work,
            reveal_selection: false,
            reload_queued: false,
            reload_gen: 0,
            file_load_gen: 0,
            is_loading_bundle: false,
            is_busy_op: false,
            bundle: None,
            selected_key: None,
            diff_pane: None,
            active_composer: None,
            full_file_popout: None,
            status_banner: None,
            blame_cache: HashMap::new(),
            selected_range: None,
            selected_line_blame: None,
            blame_loading: false,
            blame_req_gen: 0,
            available_turns: Vec::new(),
            selected_turn_filter: None,
            turn_ref_map: HashMap::new(),
        };
        view.reload_bundle(cx);
        view
    }

    /// Reload cross-repo diff bundle asynchronously off the UI thread.
    pub fn reload_bundle(&mut self, cx: &mut Context<Self>) {
        let workdir = self.context.repository.workdir().to_path_buf();
        let (db_path, extra_kw, req_doc_cfg, want_multiline, ws_opt, req_opt, is_ws_loading) = {
            let s = self.state_entity.read(cx);
            let ws = s.workspace_for_path(&workdir).cloned();
            let req = ws.as_ref().and_then(|w| s.active_req_id(w));
            let loading = s
                .find_workspace_root(&workdir)
                .is_some_and(|r| s.loading_roots.contains(&r));
            (
                s.db_path.clone(),
                s.settings.extra_risk_keywords.clone(),
                s.settings.requirement_docs.clone(),
                s.settings.commit_message_multiline,
                ws,
                req,
                loading,
            )
        };
        if self.commit_msg_multiline != want_multiline {
            let preserved = self.commit_msg_input.read(cx).text().to_string();
            self.commit_msg_multiline = want_multiline;
            self.commit_msg_input = cx.new(|cx| commit_input(want_multiline, preserved, cx));
        }

        // Invalidate pending reloads even when there is no longer an active task.
        self.reload_queued = false;
        self.reload_gen += 1;
        let Some(ws) = ws_opt else {
            self.set_commit_repos(Vec::new(), cx);
            self.bundle = None;
            self.req_docs.clear();
            self.is_loading_bundle = is_ws_loading;
            self.status_banner = Some(if is_ws_loading {
                "正在后台扫描聚合工作空间…".into()
            } else {
                "未检测到聚合工作空间（请打开含子仓库或 gitspace.toml 清单的项目根目录）。".into()
            });
            cx.notify();
            return;
        };

        let Some(req_id) = req_opt else {
            self.set_commit_repos(Vec::new(), cx);
            self.bundle = None;
            self.is_loading_bundle = false;
            self.status_banner = Some(
                format!(
                    "工作空间 {} 当前无活跃需求工作树（可在「聚合工作台」创建）。",
                    ws.config.id
                )
                .into(),
            );
            cx.notify();
            return;
        };

        let Some(task) = ws.overview.active_tasks.iter().find(|t| t.req_id == req_id).cloned() else {
            self.set_commit_repos(Vec::new(), cx);
            self.bundle = None;
            self.is_loading_bundle = false;
            cx.notify();
            return;
        };

        let repos = task.repos.iter().map(|repo| CommitTarget {
            workspace_id: ws.config.id.clone(),
            req_id: task.req_id.clone(),
            repo_id: repo.repo_id.clone(),
            worktree: repo.worktree_path.clone(),
        }).collect::<Vec<_>>();
        if self.bundle.as_ref().is_some_and(|b| b.workspace_id != ws.config.id || b.req_id != task.req_id)
            || self.commit_target.as_ref().is_some_and(|target| !repos.contains(target))
        {
            self.bundle = None;
            self.file_load_gen += 1;
            self.selected_key = None;
            self.diff_pane = None;
            self.set_commit_repos(Vec::new(), cx);
        }
        let rev = self.reload_gen;
        self.is_loading_bundle = true;
        if self.bundle.is_none() {
            self.status_banner = Some(format!("正在聚合 {} 跨仓变更…", task.req_id).into());
        }
        let ws_id = ws.config.id.clone();
        let ws_root = ws.config.root_dir.clone();
        let task_dir = task
            .repos
            .first()
            .and_then(|r| r.worktree_path.parent().map(Path::to_path_buf));
        let scope = self.scope;
        let exclude_local = self.exclude_local_files;
        let turn_filter = self.selected_turn_filter;
        cx.notify();

        cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            let bg_res = cx
                .background_executor()
                .spawn(async move {
                    let store = Some(ReviewStore::open(&db_path)?);
                    let turns = TurnStore::open(&db_path)
                        .ok()
                        .and_then(|ts| ts.list_turns(&ws_id, &task.req_id).ok())
                        .unwrap_or_default();

                    let active_turn_no = turn_filter
                        .filter(|n| turns.iter().any(|t| t.turn_number == *n));

                    let (bundle, ref_map) = if let Some(turn_no) = active_turn_no {
                        build_turn_delta_bundle(
                            &ws_id,
                            &task,
                            &turns,
                            turn_no,
                            &extra_kw,
                            store.as_ref(),
                        )?
                    } else {
                        let b = aggregate_task_review_with_keywords(
                            &ws_id,
                            &task,
                            scope,
                            exclude_local,
                            &extra_kw,
                            store.as_ref(),
                        )?;
                        (b, HashMap::new())
                    };
                    // Discover the application module off the UI thread. The JAR itself
                    // may not exist until after the install command completes.
                    let lamp_boot_repos = task.repos.iter()
                        .filter(|r| r.repo_kind == "java-maven" && r.worktree_path
                            .join("lamp-support/lamp-boot-server/pom.xml").is_file())
                        .map(|r| r.repo_id.clone())
                        .collect::<BTreeSet<_>>();
                    let audit = run_static_risk_audit(&bundle);
                    let anns = store
                        .as_ref()
                        .and_then(|s| s.list_annotations(&bundle.workspace_id, &bundle.req_id, None).ok())
                        .unwrap_or_default();
                    let registered_artifacts: Vec<String> = {
                        let wf_db = gitspace_workflow::default_workflow_db_path(&ws_id, &ws_root);
                        WorkflowStore::open(&wf_db)
                            .ok()
                            .and_then(|wf| wf.list_artifacts_for_req(&task.req_id).ok())
                            .unwrap_or_default()
                            .into_iter()
                            .map(|a| a.rel_path)
                            .collect()
                    };
                    let docs = discover_requirement_docs(
                        &ws_root,
                        &task.req_id,
                        task_dir.as_deref(),
                        &registered_artifacts,
                        &req_doc_cfg,
                    );
                    Ok::<_, gitspace_review::ReviewError>((
                        bundle,
                        audit,
                        anns,
                        turns,
                        active_turn_no,
                        ref_map,
                        docs,
                        lamp_boot_repos,
                    ))
                })
                .await;

            let _ = this.update(cx, |this, cx| {
                if this.reload_gen != rev {
                    return;
                }
                this.is_loading_bundle = false;
                if this.reload_queued && !this.is_busy_op {
                    this.reload_bundle(cx);
                    return;
                }
                match bg_res {
                    Ok((bundle, audit, anns, turns, active_turn_no, ref_map, docs, lamp_boot_repos)) => {
                        this.lamp_boot_repos = lamp_boot_repos;
                        this.available_turns = turns;
                        this.selected_turn_filter = active_turn_no;
                        this.turn_ref_map = ref_map;
                        this.risk_audit = Some(audit);
                        this.task_annotations = anns;
                        this.req_docs = docs;
                        if let Some(sel) = &this.selected_doc_path {
                            if !this.req_docs.iter().any(|d| &d.abs_path == sel) {
                                this.selected_doc_path = None;
                                this.selected_doc_preview = None;
                            }
                        }
                        if this.selected_doc_path.is_none() {
                            if let Some(first_doc) = this.req_docs.first().cloned() {
                                this.open_req_doc_preview(first_doc.abs_path, cx);
                            }
                        }
                        let changed = this.current_file().is_some_and(|previous| {
                            bundle.groups.iter().flat_map(|g| &g.files)
                                .find(|f| f.repo_id==previous.repo_id && f.rel_path==previous.rel_path)
                                .is_none_or(|f| f.diff_fingerprint!=previous.diff_fingerprint
                                    || f.staged!=previous.staged || f.unstaged!=previous.unstaged)
                        });
                        this.bundle = Some(bundle);
                        this.status_banner = None;
                        this.set_commit_repos(repos, cx);
                        let flat = this.visible_rows(cx);
                        if this.position(&flat).is_none() {
                            if let Some((lane,first)) = flat.first() {
                                this.open_lane_file(*lane,first,cx);
                            } else {
                                this.file_load_gen += 1;
                                this.selected_key = None;
                                this.diff_pane = None;
                            }
                        } else if let Some(cur) = this.current_file().cloned() {
                            if changed || active_turn_no.is_some() {
                                this.open_file(&cur, cx);
                            } else {
                                this.sync_pane_decorations(&cur, cx);
                            }
                        }
                    }
                    Err(e) => {
                        this.status_banner = Some(format!("聚合审阅失败：{e}").into());
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Apply the active repository and lane before grouping, counting or navigating.
    fn grouped_sections(&self, query_lower: &str, lane: Lane) -> Vec<(String, Vec<ReviewFileItem>)> {
        let Some(ref bundle) = self.bundle else { return Vec::new() };
        let matches = |f: &ReviewFileItem| -> bool {
            if !lane.includes(f) || !self.commit_target.as_ref().is_some_and(|t| t.repo_id == f.repo_id) {
                return false;
            }
            if self.only_unreviewed && f.reviewed {
                return false;
            }
            if !query_lower.is_empty() {
                let hay = format!("{} {}", f.repo_id, f.rel_path).to_lowercase();
                if !hay.contains(query_lower) {
                    return false;
                }
            }
            true
        };

        match self.grouping {
            FileListGrouping::RiskBucket => bundle
                .groups
                .iter()
                .filter_map(|g| {
                    let files: Vec<ReviewFileItem> = g.files.iter().filter(|f| matches(f)).cloned().collect();
                    (!files.is_empty()).then_some((g.label.clone(), files))
                })
                .collect(),
            FileListGrouping::ByRepo => {
                let mut map: BTreeMap<String, Vec<ReviewFileItem>> = BTreeMap::new();
                for g in &bundle.groups {
                    for f in &g.files {
                        if matches(f) {
                            map.entry(format!("{} ({})", f.repo_id, f.repo_name))
                                .or_default()
                                .push(f.clone());
                        }
                    }
                }
                map.into_iter().collect()
            }
            FileListGrouping::FlatPath => {
                let mut all: Vec<ReviewFileItem> = bundle
                    .groups
                    .iter()
                    .flat_map(|g| g.files.iter())
                    .filter(|f| matches(f))
                    .cloned()
                    .collect();
                all.sort_by(|a, b| a.repo_id.cmp(&b.repo_id).then_with(|| a.rel_path.cmp(&b.rel_path)));
                if all.is_empty() {
                    Vec::new()
                } else {
                    vec![("全部变更文件".to_string(), all)]
                }
            }
        }
    }

    fn resolve_base_ref_candidates(&self, repo_id: &str, cx: &App) -> (Option<String>, Option<String>) {
        let workdir = self.context.repository.workdir();
        let state = self.state_entity.read(cx);
        let Some(ws) = state.workspace_for_path(workdir) else {
            return (None, None);
        };
        let base_rev = self.bundle.as_ref().and_then(|b| {
            ws.overview
                .active_tasks
                .iter()
                .find(|t| t.req_id == b.req_id)
                .and_then(|t| t.repos.iter().find(|r| r.repo_id == repo_id))
                .and_then(|r| r.base_revision.clone())
        });
        let tpl = ws.config.find_repo(repo_id).and_then(|repo| {
            repo.default_branch
                .clone()
                .or_else(|| repo.template_branches.first().cloned())
        });
        (base_rev, tpl)
    }

    fn resolve_editor_for_file(&self, repo_id: &str, cx: &App) -> String {
        let workdir = self.context.repository.workdir();
        let state = self.state_entity.read(cx);
        let kind = state
            .workspace_for_path(workdir)
            .and_then(|ws| ws.config.find_repo(repo_id))
            .map(|r| r.kind.as_str())
            .unwrap_or("");
        resolve_editor_for_repo_kind(&state.settings, kind)
    }

    fn current_file(&self) -> Option<&ReviewFileItem> {
        let (repo_id, rel_path) = self.selected_key.as_ref()?;
        self.bundle
            .as_ref()?
            .groups
            .iter()
            .flat_map(|g| g.files.iter())
            .find(|f| &f.repo_id == repo_id && &f.rel_path == rel_path)
    }

    /// Keep the active checkout, otherwise prefer a repository with changes.
    fn set_commit_repos(&mut self, repos: Vec<CommitTarget>, cx: &mut Context<Self>) {
        let target = self.commit_target.as_ref().filter(|t| repos.contains(t))
            .or_else(|| self.current_file().and_then(|f| repos.iter().find(|t| t.repo_id == f.repo_id)))
            .or_else(|| repos.iter().find(|t| self.repo_files(&t.repo_id).next().is_some()))
            .or_else(|| repos.first())
            .cloned();
        if self.commit_repos != repos {
            self.pick_generation += 1;
            self.pick_panel = None;
        }
        self.commit_repos = repos;
        self.switch_commit_target(target, cx);
    }

    /// Keep the editor and amend setting scoped to this exact task and worktree.
    fn switch_commit_target(&mut self, target: Option<CommitTarget>, cx: &mut Context<Self>) {
        if self.commit_target == target || target.as_ref().is_some_and(|t| !self.commit_repos.contains(t)) {
            return;
        }
        let (text, amend) = swap_commit_draft(
            &mut self.commit_drafts, self.commit_target.take(), self.commit_msg_input.read(cx).text(),
            self.commit_amend, target.as_ref(),
        );
        self.debug_editor = None;
        self.debug_all = false;
        self.commit_target = target;
        self.selected_key = None;
        self.diff_pane = None;
        self.file_load_gen += 1;
        self.active_composer = None;
        self.armed_discard_key = None;
        self.selected_range = None;
        self.selected_line_blame = None;
        self.file_history.clear();
        self.lane_scroll = Default::default();
        if let Some((groups,_,_))=self.tree_snapshot.take() {
            self.collapsed_groups=groups;
        }
        self.collapsed_dirs.clear();
        self.sync_filter(cx);
        if let Some((lane,first)) = self.visible_rows(cx).first() {
            self.open_lane_file(*lane,first,cx);
        }
        self.commit_amend = amend;
        self.commit_msg_input = cx.new(|cx| commit_input(self.commit_msg_multiline, text, cx));
        self.load_commit_history(cx);
        cx.notify();
    }

    /// History is scoped to the commit target, not the most recently opened diff.
    fn load_commit_history(&mut self, cx: &mut Context<Self>) {
        self.commit_history_gen += 1;
        let gen_id = self.commit_history_gen;
        self.recent_messages.clear();
        let Some(target) = self.commit_target.clone() else { return };
        cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            let messages = cx.background_executor()
                .spawn(async move { list_recent_commit_messages(&target.worktree, 6) }).await;
            let _ = this.update(cx, |this, cx| {
                if this.commit_history_gen == gen_id {
                    this.recent_messages = messages;
                    cx.notify();
                }
            });
        }).detach();
    }

    fn staged_count_for_repo(&self, repo_id: &str) -> (usize, usize) {
        let Some(ref bundle) = self.bundle else { return (0, 0) };
        let mut staged = 0usize;
        let mut total = 0usize;
        for g in &bundle.groups {
            for f in &g.files {
                if f.repo_id == repo_id {
                    total += 1;
                    if f.staged {
                        staged += 1;
                    }
                }
            }
        }
        (staged, total)
    }

    fn gpui_layout(&self) -> DiffLayout {
        match self.diff_layout {
            DefaultDiffLayout::Split => DiffLayout::Split,
            DefaultDiffLayout::Inline => DiffLayout::Inline,
        }
    }

    /// Bind diff requests to the active worktree and selected version.
    fn open_file(&mut self, file: &ReviewFileItem, cx: &mut Context<Self>) {
        if !self.commit_target.as_ref().is_some_and(|t| t.repo_id == file.repo_id && t.worktree == Path::new(&file.worktree_path)) {
            return;
        }
        self.reveal_selection = true;
        self.selected_key = Some((file.repo_id.clone(), file.rel_path.clone()));
        self.active_composer = None;
        self.armed_discard_key = None;
        self.selected_range = None;
        self.selected_line_blame = None;
        self.blame_loading = false;
        self.file_load_gen += 1;
        let rev = self.file_load_gen;
        let file_bg = file.clone();
        let scope = if self.selected_lane == Lane::Index { ReviewScope::StagedOnly } else { self.scope };
        let turn_refs = self
            .selected_turn_filter
            .and_then(|_| self.turn_ref_map.get(&file.repo_id).cloned());
        let (base_rev, base_branch) = self.resolve_base_ref_candidates(&file.repo_id, cx);
        let load_hist = self.show_file_history;
        cx.notify();

        cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            let (old_text, new_text, hist) = cx
                .background_executor()
                .spawn(async move {
                    let (old, new) = if let Some((from_oid, to_oid)) = turn_refs {
                        let wt = Path::new(&file_bg.worktree_path);
                        let old_s = if file_bg.status_code == "A" || file_bg.status_code == "?" {
                            String::new()
                        } else {
                            run_git(wt, &["show", &format!("{from_oid}:{}", file_bg.rel_path)])
                                .unwrap_or_default()
                        };
                        let new_s = if file_bg.status_code == "D" {
                            String::new()
                        } else {
                            run_git(wt, &["show", &format!("{to_oid}:{}", file_bg.rel_path)])
                                .unwrap_or_default()
                        };
                        (Arc::from(old_s), Arc::from(new_s))
                    } else {
                        render::load_old_and_new_text(
                            &file_bg,
                            scope,
                            base_rev.as_deref(),
                            base_branch.as_deref(),
                        )
                    };
                    let h = if load_hist {
                        list_file_history(Path::new(&file_bg.worktree_path), &file_bg.rel_path, 20)
                            .unwrap_or_default()
                    } else {
                        Vec::new()
                    };
                    (old, new, h)
                })
                .await;

            let _ = this.update(cx, |this, cx| {
                if this.file_load_gen != rev {
                    return;
                }
                if load_hist {
                    this.file_history = hist;
                }
                let Some(cur) = this.current_file().cloned() else { return };
                let snapshot = DiffSnapshot::new(PathBuf::from(&cur.rel_path), old_text, new_text);
                if let Some(pane) = &this.diff_pane {
                    pane.set_snapshot(snapshot, cx);
                    pane.set_layout(this.gpui_layout(), cx);
                    pane.set_policy(DiffPanePolicy::default().with_blame(this.show_blame), cx);
                    pane.set_engine_override(
                        Some(if this.use_difftastic {
                            DiffEngine::Difftastic
                        } else {
                            DiffEngine::LineByLine
                        }),
                        cx,
                    );
                    pane.set_views(Vec::new(), cx);
                } else {
                    let mut options = this.pane_options(cx);
                    options.layout = this.gpui_layout();
                    options.policy = DiffPanePolicy::default().with_blame(this.show_blame);
                    options.engine_override = Some(if this.use_difftastic {
                        DiffEngine::Difftastic
                    } else {
                        DiffEngine::LineByLine
                    });
                    this.diff_pane = this.context.window.create_snapshot_pane(snapshot, options, cx).ok();
                }
                this.sync_pane_decorations(&cur, cx);
                cx.notify();
            });
        })
        .detach();
    }

    fn pane_options(&self, cx: &mut Context<Self>) -> DiffPaneOptions {
        let prev_view = cx.weak_entity();
        let next_view = cx.weak_entity();
        let gutter_view = cx.weak_entity();
        let sel_view = cx.weak_entity();
        let ctx_view = cx.weak_entity();
        let event_view = cx.weak_entity();

        DiffPaneOptions {
            file_navigation: DiffFileNavigation {
                previous: Some(HostedAction::new("上一文件", move |cx| {
                    let _ = prev_view.update(cx, |this, cx| this.step_file(-1, cx));
                })),
                next: Some(HostedAction::new("下一文件", move |cx| {
                    let _ = next_view.update(cx, |this, cx| this.step_file(1, cx));
                })),
            },
            on_event: Some(Rc::new(move |event, cx| {
                if let DiffPaneEvent::SelectionChanged(range) = event {
                    let _ = event_view.update(cx, |this, cx| {
                        this.on_diff_selection_changed(range, cx);
                    });
                }
            })),
            on_gutter_click: Some(Rc::new(move |side, line, cx| {
                let range = DiffLineRange {
                    side,
                    start: line,
                    end: line,
                };
                let _ = gutter_view.update(cx, |this, cx| this.open_composer(range, cx));
            })),
            selection_actions: vec![DiffSelectionAction::new("添加批注", move |range, cx| {
                let _ = sel_view.update(cx, |this, cx| this.open_composer(range, cx));
            })],
            context_actions: vec![DiffSelectionAction::new("添加行间批注 (MCP)", move |range, cx| {
                let _ = ctx_view.update(cx, |this, cx| this.open_composer(range, cx));
            })],
            bar: self.build_diff_bar(cx),
            ..DiffPaneOptions::default()
        }
    }

    /// Respond to code-line selection in the hosted DiffPane by resolving per-line Git blame
    /// (author, commit time, short SHA, commit summary) from cache or background `git blame`.
    fn on_diff_selection_changed(&mut self, range: Option<DiffLineRange>, cx: &mut Context<Self>) {
        self.selected_range = range;
        let Some(range) = range else {
            self.selected_line_blame = None;
            self.blame_loading = false;
            cx.notify();
            return;
        };
        let Some(cur) = self.current_file().cloned() else {
            self.selected_line_blame = None;
            self.blame_loading = false;
            cx.notify();
            return;
        };
        let is_old = range.side == DiffLineSide::Old;
        let cache_key = (cur.repo_id.clone(), cur.rel_path.clone(), is_old);
        let idx = (range.start as usize).saturating_sub(1);
        if let Some(lines) = self.blame_cache.get(&cache_key) {
            self.selected_line_blame = lines.get(idx).cloned();
            self.blame_loading = false;
            cx.notify();
            return;
        }

        self.blame_req_gen += 1;
        let req_gen = self.blame_req_gen;
        self.blame_loading = true;
        self.selected_line_blame = None;
        let wt = PathBuf::from(&cur.worktree_path);
        let rel = cur.rel_path.clone();
        let rev_opt = if is_old {
            match self.scope {
                ReviewScope::NetAgainstTemplate => {
                    let (base_rev, base_br) = self.resolve_base_ref_candidates(&cur.repo_id, cx);
                    base_rev.or(base_br).or_else(|| Some("HEAD".to_string()))
                }
                _ => Some("HEAD".to_string()),
            }
        } else {
            None
        };
        cx.notify();

        cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            let lines = cx
                .background_executor()
                .spawn(async move {
                    blame_file_lines(&wt, &rel, rev_opt.as_deref()).unwrap_or_default()
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                let arc_lines = Arc::new(lines);
                this.blame_cache.insert(cache_key, arc_lines.clone());
                if this.blame_req_gen != req_gen {
                    return;
                }
                this.blame_loading = false;
                if let Some(active_range) = this.selected_range {
                    let line_idx = (active_range.start as usize).saturating_sub(1);
                    this.selected_line_blame = arc_lines.get(line_idx).cloned();
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Resolve the persisted decision for the displayed revision only.
    fn file_status(&self, file: &ReviewFileItem) -> FileReviewStatus {
        self.bundle.as_ref().map(|bundle| {
            bundle.file_reviews.status(&(file.repo_id.clone(), file.rel_path.clone()), &file.diff_fingerprint)
        }).unwrap_or_default()
    }

    /// Compact actions keep the primary label visible even with the optional stage control.
    fn build_diff_bar(&self, cx: &mut Context<Self>) -> DiffBar {
        let annotate_view = cx.weak_entity();
        let reviewed_next_view = cx.weak_entity();
        let stage_view = cx.weak_entity();

        let (show_stage_btn, auto_stage) = {
            let s = self.state_entity.read(cx);
            (
                s.settings.review_show_stage_button_in_footer,
                s.settings.review_auto_stage_on_reviewed,
            )
        };

        let cur = self.current_file();
        let status = cur.map(|f| self.file_status(f)).unwrap_or_default();
        let is_rev = status == FileReviewStatus::Reviewed;
        let auto_stage = self.selected_lane!=Lane::Index && auto_stage && self.selected_turn_filter.is_none()
            && self.scope != ReviewScope::StagedOnly && cur.is_some_and(|f| f.unstaged);
        let is_fully_staged = self.selected_lane==Lane::Index || cur.map(|f| f.staged && !f.unstaged).unwrap_or(false);

        let partial_index = self.selected_lane == Lane::Index
            && self.scope == ReviewScope::WorkingTree && cur.is_some_and(|f| f.unstaged);
        let rev_label = if partial_index && !is_rev {
            "查看未暂存部分"
        } else if is_rev {
            "取消已审"
        } else if auto_stage {
            "已审暂存 →"
        } else {
            "已审 →"
        };
        let stage_label = if is_fully_staged { "取消暂存" } else { "暂存" };

        let mut bar = DiffBar::new().with_item(
            DiffBarItem::new("add-annotation", "批注", move |range, cx| {
                if let Some(range) = range {
                    let _ = annotate_view.update(cx, |this, cx| this.open_composer(range, cx));
                }
            })
            .with_tooltip("选中代码行或直接点击行号槽添加批注（同步至 MCP）")
            .enabled_when(Option::is_some),
        );

        if show_stage_btn && self.selected_turn_filter.is_none() {
            bar = bar.with_item(
                DiffBarItem::new("toggle-stage-file", stage_label, move |_, cx| {
                    let _ = stage_view.update(cx, |this, cx| {
                        if is_fully_staged {
                            this.unstage_current_file(cx);
                        } else {
                            this.stage_current_file(cx);
                        }
                    });
                })
                .with_tooltip(if is_fully_staged {
                    "将当前文件移出 Git 暂存区"
                } else {
                    "将当前文件加入 Git 暂存区"
                }),
            );
        }

        for (id, label, decision, tip) in [
            ("review-pending", "待复核", FileReviewStatus::Pending, "保留在未审队列，不暂存"),
            ("review-skipped", "无需审阅", FileReviewStatus::Skipped, "计入已处理，不暂存"),
        ] {
            let owner = cx.weak_entity();
            let active = status == decision;
            let action = DiffBarItem::new(id, label, move |_, cx| {
                let _ = owner.update(cx, |this, cx| {
                    if let Some(file) = this.current_file().cloned() {
                        let next = if active { FileReviewStatus::Unreviewed } else { decision };
                        this.save_reviews(this.selected_lane,vec![file], next, false, cx);
                    }
                });
            }).with_tooltip(if active { "取消此标记，恢复未审" } else { tip });
            bar = bar.with_item(if active { action.primary() } else { action });
        }
        bar = bar.with_item(
            DiffBarItem::new("reviewed-and-next", rev_label, move |_, cx| {
                let _ = reviewed_next_view.update(cx, |this, cx| this.mark_reviewed_and_advance(cx));
            })
            .primary()
            .with_tooltip(if partial_index && !is_rev {
                "切换到此文件的未暂存部分，保留暂存区和审阅状态"
            } else if is_rev {
                "取消已审，不改变暂存区（快捷键 V）"
            } else if auto_stage {
                "标记当前文件已审、自动加入 Git 暂存区并跳转下一个未审文件（快捷键 V）"
            } else {
                "标记当前文件已审并自动跳转下一个未审文件（快捷键 V）"
            }),
        );

        let rows = self.visible_rows(cx);
        if let Some(idx) = self.position(&rows) { bar = bar.with_position(idx,rows.len()); }
        bar
    }

    fn sync_pane_decorations(&self, file: &ReviewFileItem, cx: &mut Context<Self>) {
        let Some(pane) = &self.diff_pane else { return };
        pane.set_bar(self.build_diff_bar(cx), cx);

        let db_path = self.state_entity.read(cx).db_path.clone();
        let theme = self.context.window.theme(cx);
        let warn_color = rgb_to_hsla(theme.colors.accent.solid);
        let mut diff_anns = DiffAnnotations::new();
        let mut insets = Vec::new();

        for ann in self
            .task_annotations
            .iter()
            .filter(|a| a.repo_id == file.repo_id && a.file_path == file.rel_path && a.status != AnnotationStatus::Resolved)
        {
            let side = if ann.side == "old" { DiffLineSide::Old } else { DiffLineSide::New };
            let line = ann.line_end.max(1) as u32;
            let badge = match ann.status {
                AnnotationStatus::Addressed => "[AI已改待复核]",
                _ => "[待处理批注]",
            };
            diff_anns = diff_anns.with(
                side,
                line,
                DiffAnnotation::new(warn_color)
                    .with_label(format!("{badge} {}", ann.body))
                    .with_glyph(RowGlyph::Icon("icons/pin.svg".into())),
            );
            let ann_id = ann.id.clone();
            let db_for_resolve = db_path.clone();
            let owner = cx.weak_entity();
            let resolve_action = HostedAction::new("标记已解决", move |cx| {
                if let Ok(st) = ReviewStore::open(&db_for_resolve) {
                    let _ = st.set_annotation_status(&ann_id, AnnotationStatus::Resolved);
                }
                GITSPACE_SIGNAL.bump();
                let _ = owner.update(cx, |this, cx| this.reload_bundle(cx));
            });
            let mut lines = vec![SharedString::from(format!("{badge} {}（点击标记解决）", ann.body))];
            if let Some(ref note) = ann.addressed_note {
                lines.push(SharedString::from(format!("AI 回复：{note}")));
            }
            insets.push(DiffInset::new(side, line, lines).with_color(warn_color).with_action(resolve_action));
        }

        pane.set_annotations(diff_anns, cx);
        pane.set_insets(insets, cx);
    }

    fn open_composer(&mut self, range: DiffLineRange, cx: &mut Context<Self>) {
        let Some(pane) = self.diff_pane.clone() else { return };
        let Some(file) = self.current_file().cloned() else { return };
        let Some(bundle) = self.bundle.clone() else { return };
        let snippet = pane.text_for_range(range, cx).unwrap_or_default();
        let theme = self.context.window.theme(cx);
        let db_path = self.state_entity.read(cx).db_path.clone();
        let owner = cx.weak_entity();
        let owner_cancel = cx.weak_entity();
        let side_str = if range.side == DiffLineSide::Old { "old" } else { "new" }.to_string();

        let composer = cx.new(|cx| AnnotationComposer {
            title: format!("行间批注 · {} L{}-L{}", file.rel_path, range.start, range.end).into(),
            severity: AnnotationSeverity::Warning,
            input: cx.new(|cx| {
                TextInput::new_inert(
                    TextInputOptions {
                        placeholder: "写下修改意见，保存后 AI 可经 MCP 直接读取…".into(),
                        ..TextInputOptions::default()
                    },
                    cx,
                )
            }),
            theme,
            on_save: Box::new(move |text, severity, cx| {
                let trimmed = text.trim();
                if trimmed.is_empty() {
                    return;
                }
                if let Ok(store) = ReviewStore::open(&db_path) {
                    let _ = store.add_annotation(NewAnnotation {
                        workspace_id: bundle.workspace_id.clone(),
                        req_id: bundle.req_id.clone(),
                        repo_id: file.repo_id.clone(),
                        file_path: file.rel_path.clone(),
                        line_start: range.start as usize,
                        line_end: range.end as usize,
                        side: side_str.clone(),
                        severity,
                        body: trimmed.to_string(),
                        code_snippet: snippet.clone(),
                    });
                }
                GITSPACE_SIGNAL.bump();
                let _ = owner.update(cx, |this, cx| {
                    this.active_composer = None;
                    if let Some(p) = &this.diff_pane {
                        p.set_views(Vec::new(), cx);
                    }
                    this.reload_bundle(cx);
                });
            }),
            on_cancel: HostedAction::new("取消", move |cx| {
                let _ = owner_cancel.update(cx, |this, cx| {
                    this.active_composer = None;
                    if let Some(p) = &this.diff_pane {
                        p.set_views(Vec::new(), cx);
                    }
                    cx.notify();
                });
            }),
        });

        let anchor = DiffScrollAnchor {
            side: range.side,
            line: range.end,
        };
        let hosted = DiffHostedView::block(anchor, composer);
        pane.set_views(vec![hosted.clone()], cx);
        self.active_composer = Some(hosted);
        cx.notify();
    }

    /// Advance when marking the current row, never when clicking another row.
    fn toggle_file_reviewed(&mut self, lane: Lane, file: &ReviewFileItem, cx: &mut Context<Self>) {
        let status = if file.reviewed { FileReviewStatus::Unreviewed } else { FileReviewStatus::Reviewed };
        let advance = status == FileReviewStatus::Reviewed && self.selected_lane == lane
            && self.current_file().is_some_and(|cur| cur.repo_id == file.repo_id && cur.rel_path == file.rel_path);
        self.save_reviews(lane,vec![file.clone()], status, advance, cx);
    }

    /// Share one staged-then-saved sequence between checkboxes, directory actions and the V key.
    fn save_reviews(&mut self, lane: Lane, files: Vec<ReviewFileItem>, status: FileReviewStatus, advance: bool, cx: &mut Context<Self>) {
        if files.is_empty() { return; }
        if self.is_busy_op || self.is_loading_bundle {
            let _ = self.context.window.notify("正在刷新审阅状态，请稍后重试", cx);
            return;
        }
        if files.iter().any(|f| !self.commit_target.as_ref().is_some_and(|t| t.repo_id==f.repo_id && t.worktree==Path::new(&f.worktree_path))) {
            return;
        }
        // A file-level decision on an index fragment would also hide unreviewed edits.
        if lane==Lane::Index && self.scope==ReviewScope::WorkingTree && status.is_complete()
            && files.iter().any(|f| f.unstaged) {
            let _=self.context.window.notify("包含部分暂存文件，请先在未暂存栏审阅剩余修改",cx);
            return;
        }
        let Some(bundle) = &self.bundle else { return };
        let ws_id = bundle.workspace_id.clone();
        let req_id = bundle.req_id.clone();
        let settings = self.state_entity.read(cx);
        let db_path = settings.db_path.clone();
        // A historical snapshot or index-only diff does not review unstaged worktree contents.
        let auto_stage = lane!=Lane::Index && settings.settings.review_auto_stage_on_reviewed
            && self.selected_turn_filter.is_none() && self.scope != ReviewScope::StagedOnly;
        let selection = self.file_load_gen;
        let generation = self.reload_gen;
        self.is_busy_op = true;
        cx.notify();
        cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            let result = cx.background_executor().spawn(async move {
                let store = ReviewStore::open(&db_path).map_err(|e| format!("打开审阅记录失败：{e}"))?;
                let mut saved = 0;
                let mut staged = 0;
                let mut first_error = None;
                for file in &files {
                    match gitspace_review::apply_file_review(&store, &ws_id, &req_id, file, status, auto_stage) {
                        Ok(did_stage) => {
                            saved += 1;
                            staged += usize::from(did_stage);
                        }
                        Err(e) => {
                            first_error.get_or_insert_with(|| format!("{} / {}：{e}", file.repo_id, file.rel_path));
                        }
                    }
                }
                let summary = format!("已更新 {saved}/{} 个文件的审阅状态", files.len());
                if let Some(err) = first_error {
                    Err(format!("{summary}，失败 {} 个：{err}", files.len() - saved))
                } else if staged > 0 {
                    Ok(format!("{summary}，已暂存 {staged} 个"))
                } else {
                    Ok(summary)
                }
            }).await;
            let _ = this.update(cx, |this, cx| {
                this.is_busy_op = false;
                let ok = result.is_ok();
                let _ = this.context.window.notify(result.unwrap_or_else(|err| err), cx);
                if ok && advance && this.file_load_gen == selection && this.reload_gen == generation {
                    let rows = this.visible_rows(cx);
                    if let Some((lane,next)) = this.position(&rows).and_then(|i| next_pending(&rows,i)) {
                        this.open_lane_file(lane,&next,cx);
                    }
                }
                this.reload_bundle(cx);
            });
        }).detach();
    }

    fn toggle_tree_view(&mut self, cx: &mut Context<Self>) {
        self.tree_view = !self.tree_view;
        let enabled = self.tree_view;
        self.state_entity.update(cx, |s, _| {
            s.settings.review_tree_view = enabled;
            let _ = s.save_settings();
        });
        cx.notify();
    }

    fn toggle_compact_empty_dirs(&mut self, cx: &mut Context<Self>) {
        self.compact_empty_dirs = !self.compact_empty_dirs;
        self.collapsed_dirs.clear();
        let enabled = self.compact_empty_dirs;
        self.state_entity.update(cx, |s, _| {
            s.settings.review_compact_empty_dirs = enabled;
            let _ = s.save_settings();
        });
        cx.notify();
    }

    fn expand_all_dirs(&mut self, cx: &mut Context<Self>) {
        self.collapsed_dirs.clear();
        self.collapsed_groups.clear();
        cx.notify();
    }

    fn collapse_all_dirs(&mut self, cx: &mut Context<Self>) {
        let query_lower = self.filter_input.read(cx).text().trim().to_lowercase();
        for &lane in self.lanes() {
            for (label,files) in self.grouped_sections(&query_lower,lane) {
                self.collapsed_dirs.extend(collect_section_dir_keys(&lane.section(&label),&files,self.compact_empty_dirs));
            }
        }
        cx.notify();
    }

    /// Match the actual files in the directory, reporting only persisted decisions.
    fn mark_dir_files_reviewed(
        &mut self,
        lane: Lane,
        keys: Vec<(String, String)>,
        reviewed: bool,
        cx: &mut Context<Self>,
    ) {
        let Some(bundle) = &self.bundle else { return };
        let key_set: BTreeSet<(String, String)> = keys.into_iter().collect();
        let files = bundle.groups.iter().flat_map(|g| &g.files)
            .filter(|f| key_set.contains(&(f.repo_id.clone(), f.rel_path.clone())))
            .cloned().collect();
        let status = if reviewed { FileReviewStatus::Reviewed } else { FileReviewStatus::Unreviewed };
        self.save_reviews(lane,files, status, false, cx);
    }

    /// Only leave the current file after successfully recording the review.
    fn mark_reviewed_and_advance(&mut self, cx: &mut Context<Self>) {
        let Some(file) = self.current_file().cloned() else { return };
        let undo = self.file_status(&file) == FileReviewStatus::Reviewed;
        let status = if undo { FileReviewStatus::Unreviewed } else { FileReviewStatus::Reviewed };
        if !undo && self.selected_lane == Lane::Index && self.scope == ReviewScope::WorkingTree && file.unstaged {
            self.open_lane_file(Lane::Work, &file, cx);
            return;
        }
        self.save_reviews(self.selected_lane, vec![file], status, !undo, cx);
    }

    /// Use the same literal path and index verification as automatic staging.
    fn stage_file_async(&mut self, file: ReviewFileItem, unstage: bool, cx: &mut Context<Self>) {
        if self.is_busy_op || self.is_loading_bundle { return; }
        if !self.commit_target.as_ref().is_some_and(|t| t.repo_id == file.repo_id
            && t.worktree == Path::new(&file.worktree_path)) {
            return;
        }
        if self.selected_turn_filter.is_some() {
            let _ = self.context.window.notify("请切换到工作树视图后再暂存", cx);
            return;
        }
        self.is_busy_op = true;
        cx.notify();
        cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            let res = cx
                .background_executor()
                .spawn(async move {
                    if unstage {
                        run_git_locked(Path::new(&file.worktree_path), &["--literal-pathspecs", "reset", "HEAD", "--", &file.rel_path], &[], None)
                            .map_err(gitspace_review::ReviewError::from)
                            .map(|_| format!("已取消暂存 {} / {}", file.repo_id, file.rel_path))
                    } else {
                        gitspace_review::stage_review_file(&file)
                            .map(|_| format!("已暂存 {} / {}", file.repo_id, file.rel_path))
                    }
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.is_busy_op = false;
                let msg = match res {
                    Ok(m) => m,
                    Err(e) => format!("操作失败：{e}"),
                };
                let _ = this.context.window.notify(msg, cx);
                this.reload_bundle(cx);
            });
        })
        .detach();
    }

    fn stage_current_file(&mut self, cx: &mut Context<Self>) {
        if let Some(file) = self.current_file().cloned() {
            self.stage_file_async(file, false, cx);
        }
    }

    fn unstage_current_file(&mut self, cx: &mut Context<Self>) {
        if let Some(file) = self.current_file().cloned() {
            self.stage_file_async(file, true, cx);
        }
    }

    /// Bulk staging belongs to the commit drawer's selected worktree.
    fn stage_or_unstage_all_async(&mut self, unstage: bool, cx: &mut Context<Self>) {
        if self.is_busy_op || self.is_loading_bundle { return; }
        let Some(target) = self.commit_target.clone() else { return };
        self.is_busy_op = true;
        cx.notify();
        let wt = target.worktree;
        let rid = target.repo_id;
        cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            let res = cx
                .background_executor()
                .spawn(async move {
                    if unstage {
                        unstage_all(&wt).map(|_| format!("已全部取消暂存 ({rid})"))
                    } else {
                        stage_all(&wt).map(|_| format!("已全部暂存 ({rid})"))
                    }
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.is_busy_op = false;
                let msg = match res {
                    Ok(m) => m,
                    Err(e) => format!("批量操作失败：{e}"),
                };
                let _ = this.context.window.notify(msg, cx);
                this.reload_bundle(cx);
            });
        })
        .detach();
    }

    /// Reject obsolete context-menu actions after a repository or checkout switch.
    fn arm_or_discard_file(&mut self, file: ReviewFileItem, cx: &mut Context<Self>) {
        if !self.commit_target.as_ref().is_some_and(|t| t.repo_id == file.repo_id
            && t.worktree == Path::new(&file.worktree_path)) {
            return;
        }
        let key = (file.repo_id.clone(), file.rel_path.clone());
        if self.armed_discard_key.as_ref() != Some(&key) {
            self.armed_discard_key = Some(key);
            let _ = self.context.window.notify(
                format!("已进入撤销确认：点击顶部红色「确认撤销」将丢弃 {} 的未暂存改动", file.rel_path),
                cx,
            );
            cx.notify();
            return;
        }
        self.armed_discard_key = None;
        self.is_busy_op = true;
        cx.notify();
        let is_untracked = file.status_code == "?";
        cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            let res = cx
                .background_executor()
                .spawn(async move {
                    discard_file_changes(Path::new(&file.worktree_path), &file.rel_path, is_untracked)
                        .map(|()| format!("已撤销 {} / {}", file.repo_id, file.rel_path))
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.is_busy_op = false;
                match res {
                    Ok(msg) => {
                        let _ = this.context.window.notify(msg, cx);
                        refresh_workspace_for(this.context.repository.workdir(), None, cx);
                        this.reload_bundle(cx);
                    }
                    Err(e) => {
                        let _ = this.context.window.notify(format!("撤销失败：{e}"), cx);
                        cx.notify();
                    }
                }
            });
        })
        .detach();
    }

    fn toggle_file_history(&mut self, cx: &mut Context<Self>) {
        self.show_file_history = !self.show_file_history;
        if self.show_file_history {
            if let Some(f) = self.current_file().cloned() {
                cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
                    let hist = cx
                        .background_executor()
                        .spawn(async move {
                            list_file_history(Path::new(&f.worktree_path), &f.rel_path, 20)
                                .unwrap_or_default()
                        })
                        .await;
                    let _ = this.update(cx, |this, cx| {
                        this.file_history = hist;
                        cx.notify();
                    });
                })
                .detach();
            }
        }
        cx.notify();
    }

    fn open_full_file_viewer(&mut self, file: ReviewFileItem, cx: &mut Context<Self>) {
        cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            let text = cx
                .background_executor()
                .spawn(async move {
                    let abs = Path::new(&file.worktree_path).join(&file.rel_path);
                    let content = std::fs::read_to_string(&abs)
                        .unwrap_or_else(|e| format!("无法读取文件：{e}"));
                    (file, content)
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                let (file, content) = text;
                let arc: Arc<str> = Arc::from(content);
                let snapshot = DiffSnapshot::new(PathBuf::from(&file.rel_path), arc.clone(), arc);
                this.open_popout_diff(format!("全文 · [{}] {}", file.repo_id, file.rel_path), snapshot, cx);
            });
        })
        .detach();
    }

    fn open_history_commit_diff(&mut self, oid: String, short_oid: String, cx: &mut Context<Self>) {
        let Some(file) = self.current_file().cloned() else { return };
        cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            let (old, new) = cx
                .background_executor()
                .spawn(async move {
                    let wt = Path::new(&file.worktree_path);
                    let old = run_git(wt, &["show", &format!("{oid}~1:{}", file.rel_path)]).unwrap_or_default();
                    let new = run_git(wt, &["show", &format!("{oid}:{}", file.rel_path)]).unwrap_or_default();
                    (old, new)
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                if let Some(cur) = this.current_file().cloned() {
                    let snapshot = DiffSnapshot::new(PathBuf::from(&cur.rel_path), Arc::from(old), Arc::from(new));
                    this.open_popout_diff(
                        format!("历史 {short_oid} · [{}] {}", cur.repo_id, cur.rel_path),
                        snapshot,
                        cx,
                    );
                }
            });
        })
        .detach();
    }

    fn open_popout_diff(&mut self, title: String, snapshot: DiffSnapshot, cx: &mut Context<Self>) {
        if let Ok(pane) = self.context.window.create_snapshot_pane(snapshot, DiffPaneOptions::default(), cx) {
            let view = pane.view();
            let owner = cx.weak_entity();
            self.full_file_popout = self
                .context
                .window
                .open_window(
                    title,
                    move |_, _| view,
                    move |cx| {
                        let _ = owner.update(cx, |this, cx| {
                            this.full_file_popout = None;
                            cx.notify();
                        });
                    },
                    cx,
                )
                .ok();
        }
    }

    /// Commit to the captured worktree and clear only the submitted draft, never a later edit.
    fn run_manual_commit(&mut self, cx: &mut Context<Self>) {
        if self.is_busy_op || self.is_loading_bundle { return; }
        let Some(target) = self.commit_target.clone() else {
            let _ = self.context.window.notify("请先选择提交仓库", cx);
            return;
        };
        let msg = self.commit_msg_input.read(cx).text().to_string();
        let submitted = (msg.clone(), self.commit_amend);
        let repo = target.clone();
        let amend = self.commit_amend;
        self.is_busy_op = true;
        cx.notify();
        cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            let outcome = cx
                .background_executor()
                .spawn(async move {
                    commit_staged(&repo.repo_id, &repo.worktree, &msg, amend)
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.is_busy_op = false;
                let message = format!("[{}] {}", outcome.repo_id, outcome.message);
                if outcome.ok {
                    if this.pick_panel.is_some() {
                        this.load_picks(cx);
                    }
                    let _ = this.context.window.notify(message, cx);
                    if this.commit_target.as_ref() == Some(&target) {
                        if this.commit_msg_input.read(cx).text() == submitted.0 && this.commit_amend == submitted.1 {
                            this.commit_msg_input.update(cx, |inp, cx| inp.set_text("", cx));
                            this.commit_amend = false;
                        }
                        this.load_commit_history(cx);
                    } else if this.commit_drafts.get(&target) == Some(&submitted) {
                        this.commit_drafts.remove(&target);
                    }
                    refresh_workspace_for(this.context.repository.workdir(), None, cx);
                    this.reload_bundle(cx);
                } else {
                    let _ = this.context.window.report_error(message, Vec::new(), cx);
                    // A failed hook can still edit the working copy or the index.
                    this.reload_bundle(cx);
                }
            });
        })
        .detach();
    }

    fn copy_feedback_prompt(&mut self, cx: &mut Context<Self>) {
        let Some(bundle) = self.bundle.clone() else { return };
        let db_path = self.state_entity.read(cx).db_path.clone();
        let audit = self.risk_audit.clone().unwrap_or_else(|| run_static_risk_audit(&bundle));
        let anns = self.task_annotations.clone();
        cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            let md = cx
                .background_executor()
                .spawn(async move {
                    let latest_turn = TurnStore::open(&db_path)
                        .ok()
                        .and_then(|ts| ts.latest_turn(&bundle.workspace_id, &bundle.req_id).ok().flatten())
                        .map(|t| format!("Turn #{} ({}): {}", t.turn_number, t.source.as_str(), t.summary));
                    build_ai_review_brief(&bundle, &anns, &audit, latest_turn.as_deref())
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                cx.write_to_clipboard(ClipboardItem::new_string(md));
                let _ = this
                    .context
                    .window
                    .notify("已复制完整 AI 审阅交接包（批注 + 源码 + 体检）", cx);
            });
        })
        .detach();
    }

    fn jump_to_file_line(&mut self, repo_id: &str, file_path: &str, line: usize, cx: &mut Context<Self>) {
        let found = self
            .bundle
            .as_ref()
            .and_then(|b| b.groups.iter().flat_map(|g| g.files.iter()).find(|f| f.repo_id == repo_id && f.rel_path == file_path))
            .cloned();
        if let Some(target) = found {
            let repo = self.commit_repos.iter().find(|t| t.repo_id == repo_id).cloned();
            self.switch_commit_target(repo,cx);
            if let Some(&lane) = self.lanes().iter().find(|l| l.includes(&target)) {
                self.open_lane_file(lane,&target,cx);
            }
            if line > 0 {
                if let Some(pane) = &self.diff_pane {
                    pane.reveal(DiffLineSide::New, line as u32, cx);
                }
            }
        }
    }

    fn checkpoint_current_task(&mut self, cx: &mut Context<Self>) {
        let workdir = self.context.repository.workdir().to_path_buf();
        let (db_path, ws_opt, req_opt) = {
            let s = self.state_entity.read(cx);
            let ws = s.workspace_for_path(&workdir).cloned();
            let req = ws.as_ref().and_then(|w| s.active_req_id(w));
            (s.db_path.clone(), ws, req)
        };
        let (Some(ws), Some(req_id)) = (ws_opt, req_opt) else { return };
        let Some(task) = ws.overview.active_tasks.iter().find(|t| t.req_id == req_id).cloned() else { return };
        let inputs: Vec<TurnRepoInput> = task
            .repos
            .iter()
            .map(|r| TurnRepoInput {
                repo_id: r.repo_id.clone(),
                worktree_path: r.worktree_path.clone(),
                branch: r.branch.clone(),
            })
            .collect();
        self.is_busy_op = true;
        cx.notify();
        cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            let res = cx
                .background_executor()
                .spawn(async move {
                    let store = TurnStore::open(&db_path).map_err(|e| e.to_string())?;
                    store
                        .checkpoint_turn(
                            &ws.config.id,
                            &task.req_id,
                            TurnSource::Manual,
                            Some("human"),
                            "手动审阅快照",
                            &[],
                            &inputs,
                            true,
                        )
                        .map_err(|e| e.to_string())
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.is_busy_op = false;
                match res {
                    Ok(rec) => {
                        GITSPACE_SIGNAL.bump();
                        let _ = this.context.window.notify(
                            format!("已记录 Turn #{}（{} 仓）", rec.turn_number, rec.repos.len()),
                            cx,
                        );
                    }
                    Err(e) => {
                        let _ = this.context.window.notify(format!("快照失败：{e}"), cx);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Keyboard shortcuts and pane arrows use the same order as automatic advance.
    fn step_file(&mut self, delta: isize, cx: &mut Context<Self>) {
        let rows = self.visible_rows(cx);
        if rows.is_empty() { return; }
        let next = self.position(&rows).map(|i| (i as isize+delta).clamp(0,rows.len() as isize-1) as usize).unwrap_or(0);
        let (lane,file)=&rows[next];
        self.open_lane_file(*lane,file,cx);
    }

    pub(super) fn on_review_key_down(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let key = event.keystroke.key.as_str();
        let mods = event.keystroke.modifiers;

        if self.debug_editor.as_ref().is_some_and(|ed| ed.focused(window,cx)) {
            if key=="escape" {
                self.debug_editor=None;
                cx.stop_propagation();
                cx.notify();
            }
            return;
        }
        if self.commit_msg_input.read(cx).focus_handle().is_focused(window) {
            if key == "enter" && (mods.platform || mods.control) {
                cx.stop_propagation();
                self.run_manual_commit(cx);
            } else if key == "escape" {
                cx.stop_propagation();
                self.show_commit_drawer = false;
                cx.notify();
            }
            return;
        }

        if self.filter_input.read(cx).focus_handle().is_focused(window) {
            if key == "escape" {
                cx.stop_propagation();
                self.filter_input
                    .update(cx, |inp, cx| inp.set_text(String::new(), cx));
                self.sync_filter(cx);
            }
            return;
        }

        if self.active_composer.is_some() {
            if key == "escape" {
                self.active_composer = None;
                cx.notify();
            }
            return;
        }

        if mods.platform || mods.control || mods.alt {
            return;
        }

        match key {
            "j" | "down" => {
                cx.stop_propagation();
                self.step_file(1, cx);
            }
            "k" | "up" => {
                cx.stop_propagation();
                self.step_file(-1, cx);
            }
            "v" => {
                cx.stop_propagation();
                self.mark_reviewed_and_advance(cx);
            }
            "s" => {
                cx.stop_propagation();
                if let Some(cur) = self.current_file().cloned() {
                    let unstage = self.selected_lane == Lane::Index || (cur.staged && !cur.unstaged);
                    self.stage_file_async(cur, unstage, cx);
                }
            }
            "c" => {
                cx.stop_propagation();
                self.show_commit_drawer = !self.show_commit_drawer;
                cx.notify();
            }
            "f" => {
                cx.stop_propagation();
                self.show_file_list = !self.show_file_list;
                let collapsed = !self.show_file_list;
                self.state_entity.update(cx, |s, cx| {
                    s.settings.layout.review_tree_collapsed = collapsed;
                    let _ = s.save_settings();
                    cx.notify();
                });
                cx.notify();
            }
            "b" => {
                cx.stop_propagation();
                self.show_blame = !self.show_blame;
                if let Some(cur) = self.current_file().cloned() {
                    self.open_file(&cur, cx);
                } else {
                    cx.notify();
                }
            }
            "escape" => {
                let any_open = self.show_commit_drawer
                    || self.show_praxis_drawer
                    || self.show_docs_drawer
                    || self.show_risk_audit
                    || self.show_readiness_drawer
                    || self.show_file_history
                    || self.show_annotations_bar;
                if any_open {
                    cx.stop_propagation();
                    self.show_commit_drawer = false;
                    self.show_praxis_drawer = false;
                    self.show_docs_drawer = false;
                    self.show_risk_audit = false;
                    self.show_readiness_drawer = false;
                    self.show_file_history = false;
                    self.show_annotations_bar = false;
                    cx.notify();
                }
            }
            _ => {}
        }
    }

    pub(super) fn open_req_doc_preview(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        self.selected_doc_path = Some(path.clone());
        self.selected_doc_preview = None;
        cx.notify();
        cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            let content = cx
                .background_executor()
                .spawn(async move { read_requirement_doc_preview(&path, 32 * 1024) })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.selected_doc_preview = Some(match content {
                    Ok((txt, truncated)) => {
                        if truncated {
                            format!("{txt}\n\n…（文档较大，已截断预览，点击右上角「编辑」查看完整文件）")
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

    pub(super) fn launch_default_agent_on_worktree(
        &mut self,
        with_handoff_clipboard: bool,
        cx: &mut Context<Self>,
    ) {
        let Some(agent) = self.state_entity.read(cx).settings.default_ai_agent().cloned() else {
            let _ = self.context.window.notify("尚未启用任何外部 AI Agent（请前往「审阅与 Agent」设置）", cx);
            return;
        };
        let target_dir = self
            .current_file()
            .map(|f| PathBuf::from(&f.worktree_path))
            .unwrap_or_else(|| self.context.repository.workdir().to_path_buf());
        let prompt = if with_handoff_clipboard {
            self.copy_feedback_prompt(cx);
            self.bundle
                .as_ref()
                .map(|b| format!("请阅读剪贴板中的 {} 审阅交接包并处理待解决批注", b.req_id))
                .unwrap_or_default()
        } else {
            String::new()
        };
        let ext_term = self.state_entity.read(cx).settings.external_terminal_app.clone();
        match agent.mode {
            AiAgentLaunchMode::InteractiveTerminal | AiAgentLaunchMode::CliPrompt => {
                let cmd = gitspace_workspace::format_agent_command_line(
                    &agent,
                    &target_dir,
                    if prompt.is_empty() { None } else { Some(prompt.as_str()) },
                );
                if self
                    .context
                    .window
                    .open_terminal_with_command(&self.context.repository, &target_dir, &cmd, cx)
                    .is_ok()
                {
                    let _ = self
                        .context
                        .window
                        .notify(format!("已在内置终端启动 {}（{}）", agent.name, cmd), cx);
                    return;
                }
                match launch_agent_externally(&agent, &target_dir, (!prompt.is_empty()).then_some(prompt.as_str()), &ext_term) {
                    Ok(msg) => {
                        let _ = self.context.window.notify(msg, cx);
                    }
                    Err(e) => {
                        let _ = self.context.window.notify(format!("启动 {} 失败：{e}", agent.name), cx);
                    }
                }
            }
            AiAgentLaunchMode::DesktopApp => {
                match launch_agent_externally(&agent, &target_dir, (!prompt.is_empty()).then_some(prompt.as_str()), &ext_term) {
                    Ok(msg) => {
                        let _ = self.context.window.notify(msg, cx);
                    }
                    Err(e) => {
                        let _ = self.context.window.notify(format!("启动 {} 失败：{e}", agent.name), cx);
                    }
                }
            }
        }
    }

    /// Fill the commit message box with a configurable-template draft (and optionally refine via configured CLI Agent).
    fn fill_ai_commit_draft(&mut self, cx: &mut Context<Self>) {
        if self.is_busy_op || self.is_loading_bundle { return; }
        let Some(bundle) = self.bundle.clone() else { return };
        let Some(target) = self.commit_target.clone() else { return };
        let (template, use_agent, agent_opt) = {
            let s = self.state_entity.read(cx);
            (
                s.settings.active_commit_template(),
                s.settings.use_ai_agent_for_commit_msg,
                s.settings.default_ai_agent().cloned(),
            )
        };
        let draft = generate_commit_message_with_template(
            &bundle,
            Some(&target.repo_id),
            &template,
            None,
        );
        let initial = if self.commit_msg_multiline { draft.full_message.clone() } else { draft.subject.clone() };
        self.commit_msg_input.update(cx, |inp, cx| inp.set_text(initial.clone(), cx));
        let _ = self
            .context
            .window
            .notify(format!("已按配置模板生成提交说明：{}", draft.subject), cx);

        if use_agent {
            if let Some(agent) = agent_opt.filter(|a| a.mode == AiAgentLaunchMode::CliPrompt) {
                let cwd = target.worktree.clone();
                let editor = self.commit_msg_input.clone();
                let prompt = format!(
                    "请基于以下变更生成简洁规范的中文 Git 提交说明（仅输出提交说明本身，不要 Markdown 代码块）。\n要求模板：{template}\n需求：{} {}\n当前参考草稿：\n{}",
                    bundle.req_id, bundle.title, draft.full_message
                );
                let agent_name = agent.name.clone();
                cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
                    let res = cx
                        .background_executor()
                        .spawn(async move { run_agent_prompt_cli(&agent, &cwd, &prompt) })
                        .await;
                    if let Ok(generated) = res {
                        let cleaned = generated.trim().trim_matches('`').trim().to_string();
                        if !cleaned.is_empty() {
                            let _ = this.update(cx, |this, cx| {
                                if this.commit_msg_input != editor || editor.read(cx).text() != initial {
                                    return;
                                }
                                let message = if this.commit_msg_multiline { cleaned } else {
                                    cleaned.lines().next().unwrap_or_default().to_owned()
                                };
                                editor.update(cx, |inp, cx| inp.set_text(message, cx));
                                let _ = this
                                    .context
                                    .window
                                    .notify(format!("已由 {agent_name} 润色提交说明"), cx);
                                cx.notify();
                            });
                        }
                    }
                })
                .detach();
            }
        }
        cx.notify();
    }

    /// Evaluate pre-commit signoff readiness across all repos of the current requirement.
    fn run_readiness_check(&mut self, cx: &mut Context<Self>) {
        let Some(ref bundle) = self.bundle else { return };
        let audit = self
            .risk_audit
            .clone()
            .unwrap_or_else(|| run_static_risk_audit(bundle));
        let report = evaluate_commit_readiness(bundle, &self.task_annotations, &audit);
        let msg = if report.ready_to_commit {
            format!("提交前体检通过（{} 条提醒，可人工提交）", report.warnings.len())
        } else {
            format!("提交前体检发现 {} 条阻断项，请先处理", report.blockers.len())
        };
        self.readiness_report = Some(report);
        self.show_readiness_drawer = true;
        let _ = self.context.window.notify(msg, cx);
        cx.notify();
    }

    /// Run declared `typecheck_commands` from `praxis.toml` on the active file's worktree.
    fn run_current_repo_typecheck(&mut self, cx: &mut Context<Self>) {
        let Some(cur) = self.current_file().cloned() else {
            let _ = self.context.window.notify("请先选择一个子仓文件", cx);
            return;
        };
        let workdir = self.context.repository.workdir();
        let cmd_opt = self
            .state_entity
            .read(cx)
            .workspace_for_path(workdir)
            .and_then(|ws| ws.config.find_repo(&cur.repo_id))
            .and_then(|r| r.typecheck_commands.first().cloned());
        let Some(cmd) = cmd_opt else {
            let _ = self
                .context
                .window
                .notify(format!("[{}] 未在工作区清单中配置编译校验命令", cur.repo_id), cx);
            return;
        };
        self.is_busy_op = true;
        let _ = self
            .context
            .window
            .notify(format!("正在后台运行 [{}] 编译校验：{cmd}", cur.repo_id), cx);
        cx.notify();
        let wt = PathBuf::from(&cur.worktree_path);
        let rid = cur.repo_id.clone();
        cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            let outcome = cx
                .background_executor()
                .spawn(async move { run_custom_command(&rid, &wt, &cmd) })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.is_busy_op = false;
                let prefix = if outcome.ok { "编译校验通过" } else { "编译校验失败" };
                let _ = this
                    .context
                    .window
                    .notify(format!("[{}] {prefix}：{}", outcome.repo_id, outcome.message), cx);
                cx.notify();
            });
        })
        .detach();
    }
}

/// Build an exact incremental `TaskReviewBundle` for a single recorded AI Turn (`Turn #(N-1) -> Turn #N`),
/// returning the bundle and a per-repo `(from_oid, to_oid)` map for zero-pollution `DiffPane` loading.
fn build_turn_delta_bundle(
    ws_id: &str,
    task: &TaskGroup,
    turns: &[TurnRecord],
    turn_number: i64,
    extra_keywords: &[String],
    store: Option<&ReviewStore>,
) -> gitspace_review::Result<(TaskReviewBundle, HashMap<String, (String, String)>)> {
    let cur_turn = turns.iter().find(|t| t.turn_number == turn_number);
    let prev_turn = turns
        .iter()
        .filter(|t| t.turn_number < turn_number)
        .max_by_key(|t| t.turn_number);

    let file_reviews = store.map(|s| s.load_file_reviews(ws_id, &task.req_id))
        .transpose()?.unwrap_or_default();
    let mut ref_map: HashMap<String, (String, String)> = HashMap::new();
    let mut bucket_map: BTreeMap<ReviewBucket, Vec<ReviewFileItem>> = BTreeMap::new();
    let mut total_files = 0usize;
    let mut reviewed_files = 0usize;
    let mut total_insertions = 0usize;
    let mut total_deletions = 0usize;

    if let Some(turn) = cur_turn {
        for r_snap in &turn.repos {
            let from_oid = prev_turn
                .and_then(|pt| pt.repos.iter().find(|pr| pr.repo_id == r_snap.repo_id))
                .map(|pr| pr.tree_oid.clone())
                .unwrap_or_else(|| r_snap.head_oid.clone());
            let to_oid = r_snap.tree_oid.clone();
            if from_oid == to_oid {
                continue;
            }
            ref_map.insert(r_snap.repo_id.clone(), (from_oid.clone(), to_oid.clone()));

            let wt = &r_snap.worktree_path;
            let repo_name = task
                .repos
                .iter()
                .find(|tr| tr.repo_id == r_snap.repo_id)
                .map(|tr| tr.repo_name.clone())
                .unwrap_or_else(|| r_snap.repo_id.clone());

            let status_out = run_git(
                wt,
                &["diff", "--name-status", &from_oid, &to_oid],
            )
            .unwrap_or_default();
            let numstat_out = run_git(
                wt,
                &["diff", "--numstat", &from_oid, &to_oid],
            )
            .unwrap_or_default();

            let mut stats_by_path: HashMap<String, (usize, usize)> = HashMap::new();
            for line in numstat_out.lines() {
                let parts: Vec<&str> = line.split('\t').collect();
                if parts.len() >= 3 {
                    let ins = parts[0].parse::<usize>().unwrap_or(0);
                    let del = parts[1].parse::<usize>().unwrap_or(0);
                    let p = parts.last().copied().unwrap_or("").to_string();
                    stats_by_path.insert(p, (ins, del));
                }
            }

            for line in status_out.lines() {
                let parts: Vec<&str> = line.split('\t').collect();
                if parts.len() < 2 {
                    continue;
                }
                let raw_code = parts[0].trim();
                let status_code = raw_code
                    .chars()
                    .next()
                    .map(|c| c.to_string())
                    .unwrap_or_else(|| "M".to_string());
                let rel_path = parts.last().copied().unwrap_or("").trim().to_string();
                if rel_path.is_empty() {
                    continue;
                }
                let (ins, del) = stats_by_path.get(&rel_path).copied().unwrap_or((0, 0));
                let diff_text = run_git(
                    wt,
                    &["diff", &from_oid, &to_oid, "--", &rel_path],
                )
                .unwrap_or_default();
                let (bucket, risk_reasons) =
                    classify_file_risk_with_keywords(&rel_path, &diff_text, extra_keywords);
                let symbols = extract_changed_symbols(&diff_text);
                let fp = format!("turn-{turn_number}:{from_oid}->{to_oid}:{rel_path}");
                let reviewed = file_reviews.status(&(r_snap.repo_id.clone(), rel_path.clone()), &fp).is_complete();
                let open_annotations = store
                    .and_then(|s| {
                        s.list_annotations(ws_id, &task.req_id, Some(AnnotationStatus::Open))
                            .ok()
                            .map(|list| {
                                list.into_iter()
                                    .filter(|a| a.repo_id == r_snap.repo_id && a.file_path == rel_path)
                                    .count()
                            })
                    })
                    .unwrap_or(0);

                total_files += 1;
                if reviewed {
                    reviewed_files += 1;
                }
                total_insertions += ins;
                total_deletions += del;

                bucket_map.entry(bucket).or_default().push(ReviewFileItem {
                    repo_id: r_snap.repo_id.clone(),
                    repo_name: repo_name.clone(),
                    worktree_path: wt.to_string_lossy().to_string(),
                    rel_path,
                    status_code,
                    staged: false,
                    unstaged: true,
                    insertions: ins,
                    deletions: del,
                    bucket,
                    risk_reasons,
                    symbols,
                    diff_fingerprint: fp,
                    reviewed,
                    open_annotations,
                    unified_diff: diff_text,
                });
            }
        }
    }

    let groups: Vec<ReviewGroup> = bucket_map
        .into_iter()
        .map(|(bucket, files)| ReviewGroup {
            label: bucket.label_zh().to_string(),
            default_collapsed: matches!(
                bucket,
                ReviewBucket::Tests | ReviewBucket::GeneratedOrNoise
            ),
            bucket,
            files,
        })
        .collect();

    let bundle = TaskReviewBundle {
        workspace_id: ws_id.to_string(),
        req_id: task.req_id.clone(),
        title: format!("{} · Turn #{turn_number} 增量", task.title),
        scope: ReviewScope::WorkingTree,
        filtered_local_files: 0,
        total_files,
        reviewed_files,
        file_reviews,
        total_insertions,
        total_deletions,
        groups,
        praxis: task.praxis.clone(),
        forbidden_hits: Vec::new(),
    };
    Ok((bundle, ref_map))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Drafts include the amend flag and never leak between worktrees or requirements.
    #[test]
    fn commit_drafts_are_isolated_by_target() {
        let a = CommitTarget {
            workspace_id: "w".into(), req_id: "r".into(), repo_id: "ui".into(),
            worktree: PathBuf::from("ui"),
        };
        let b = CommitTarget { repo_id: "api".into(), worktree: PathBuf::from("api"), ..a.clone() };
        let other_task = CommitTarget { req_id: "r2".into(), ..a.clone() };
        let other_worktree = CommitTarget { worktree: "ui2".into(), ..a.clone() };
        let mut drafts = HashMap::new();
        let msg = "subject\n\nbody";
        assert_eq!(swap_commit_draft(&mut drafts, Some(a.clone()), msg, true, Some(&b)), (String::new(), false));
        assert_eq!(swap_commit_draft(&mut drafts, Some(b.clone()), "api", false, Some(&other_task)), (String::new(), false));
        assert_eq!(swap_commit_draft(&mut drafts, Some(other_task), "", false, Some(&other_worktree)), (String::new(), false));
        assert_eq!(swap_commit_draft(&mut drafts, Some(other_worktree), "", false, Some(&a)), (msg.to_string(), true));
        assert_eq!(swap_commit_draft(&mut drafts, Some(a), "", false, Some(&b)), ("api".to_string(), false));
        assert!(drafts.is_empty());
    }
}
