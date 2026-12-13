//! Streamlined Cross-Repository AI Code Review Cockpit (`ai-review` RepositoryView).
//!
//! Designed around Fork + Linear clarity:
//! - Single 36px top bar: File-list toggle | Task dropdown | View-options dropdown | Risk/Annotation pills | AI menu.
//! - Zero duplicate toolbars: leverages GitComet's native DiffPane header, gutter-click inline
//!   annotation composer, selection context actions, and right-click file menus.
//! - Sleek 272px file panel with Zed file-type icons, quiet tabular diff deltas, live filtering,
//!   one-click reviewed toggle, and a calm collapsible Human Commit Drawer.
//! - All Git & SQLite mutations run off the UI thread via `background_executor()`.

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
    App, AsyncApp, Bounds, ClipboardItem, ColorExt, Context, Entity, FontWeight, MouseButton,
    MouseDownEvent, Pixels, Point, SharedString, Subscription, WeakEntity, Window, div, px,
    rgb_to_hsla,
};
use gitcomet_ui_kit::icons::svg_icon;
use gitcomet_ui_kit::theme::AppTheme;
use gitcomet_ui_kit::tooltip::GitCometTooltipExt as _;
use gitspace_review::{
    AnnotationSeverity, AnnotationStatus, CommitReadinessReport, NewAnnotation, ReviewAnnotation,
    ReviewBucket, ReviewFileItem, ReviewScope, ReviewStore, RiskAuditReport, TaskReviewBundle,
    aggregate_task_review_with_keywords, build_ai_review_brief, evaluate_commit_readiness,
    generate_commit_message_draft, run_static_risk_audit,
};
use gitspace_turns::{TurnRepoInput, TurnSource, TurnStore};
use gitspace_workspace::git_cmd::{run_git, run_git_locked, run_git_status_ok};
use gitspace_workspace::{
    DefaultDiffLayout, FileHistoryEntry, FileListGrouping, LineBlameInfo, app_display_name,
    blame_file_lines, commit_staged, discard_file_changes, list_file_history,
    list_recent_commit_messages, resolve_editor_for_repo_kind, run_custom_command, stage_all,
    unstage_all,
};

use crate::design;
use crate::file_tree::{FileTreeRow, build_section_tree_rows, collect_section_dir_keys};
use crate::state::{
    GITSPACE_SIGNAL, GitSpaceState, build_open_with_app_items, build_terminal_and_command_items,
    build_terminal_and_command_items_for_repo, gitspace_state, open_in_external_app,
    prompt_and_switch_workspace, refresh_workspace_for, switch_to_workspace,
};
use crate::{AI_REVIEW_VIEW, AI_TURNS_PANEL, SETTINGS_PAGE, extension_id};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ReviewSplitKey {
    FileTree,
}

/// Streamlined Cross-repo AI Review Cockpit view.
pub struct AiReviewView {
    context: RepositoryViewContext,
    state_entity: Entity<GitSpaceState>,
    _observe: Subscription,
    _filter_sub: Subscription,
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
    show_commit_drawer: bool,
    commit_amend: bool,
    commit_msg_input: Entity<TextInput>,
    recent_messages: Vec<String>,
    armed_discard_key: Option<(String, String)>,
    show_file_history: bool,
    file_history: Vec<FileHistoryEntry>,
    show_praxis_drawer: bool,
    show_risk_audit: bool,
    risk_audit: Option<RiskAuditReport>,
    show_readiness_drawer: bool,
    readiness_report: Option<CommitReadinessReport>,
    show_annotations_bar: bool,
    task_annotations: Vec<ReviewAnnotation>,
    filter_input: Entity<TextInput>,
    collapsed_groups: BTreeSet<String>,
    collapsed_dirs: BTreeSet<String>,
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
}

impl AiReviewView {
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
        let observe = cx.observe(&state_entity, |this, _, cx| {
            this.reload_bundle(cx);
        });

        let filter_input = cx.new(|cx| {
            TextInput::new_inert(
                TextInputOptions {
                    placeholder: "筛选文件名 / 路径 / 仓库…".into(),
                    ..TextInputOptions::default()
                },
                cx,
            )
        });
        let filter_sub = cx.subscribe(&filter_input, |_this, _, _: &TextInputChanged, cx| {
            cx.notify();
        });

        let commit_msg_input = cx.new(|cx| {
            TextInput::new_inert(
                TextInputOptions {
                    placeholder: "输入提交说明（如 feat(mes): ...）".into(),
                    ..TextInputOptions::default()
                },
                cx,
            )
        });

        let mut collapsed = BTreeSet::new();
        collapsed.insert(ReviewBucket::Tests.label_zh().to_string());
        collapsed.insert(ReviewBucket::GeneratedOrNoise.label_zh().to_string());

        let mut view = Self {
            context,
            state_entity,
            _observe: observe,
            _filter_sub: filter_sub,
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
            show_commit_drawer: false,
            commit_amend: false,
            commit_msg_input,
            recent_messages: Vec::new(),
            armed_discard_key: None,
            show_file_history: false,
            file_history: Vec::new(),
            show_praxis_drawer: false,
            show_risk_audit: false,
            risk_audit: None,
            show_readiness_drawer: false,
            readiness_report: None,
            show_annotations_bar: false,
            task_annotations: Vec::new(),
            filter_input,
            collapsed_groups: collapsed,
            collapsed_dirs: BTreeSet::new(),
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
        };
        view.reload_bundle(cx);
        view
    }

    /// Reload cross-repo diff bundle asynchronously off the UI thread.
    pub fn reload_bundle(&mut self, cx: &mut Context<Self>) {
        let workdir = self.context.repository.workdir().to_path_buf();
        let (db_path, extra_kw, ws_opt, req_opt, is_ws_loading) = {
            let s = self.state_entity.read(cx);
            let ws = s.workspace_for_path(&workdir).cloned();
            let req = ws.as_ref().and_then(|w| s.active_req_id(w));
            let loading = s
                .find_workspace_root(&workdir)
                .is_some_and(|r| s.loading_roots.contains(&r));
            (
                s.db_path.clone(),
                s.settings.extra_risk_keywords.clone(),
                ws,
                req,
                loading,
            )
        };

        let Some(ws) = ws_opt else {
            self.bundle = None;
            self.is_loading_bundle = is_ws_loading;
            self.status_banner = Some(if is_ws_loading {
                "正在后台扫描聚合工作空间…".into()
            } else {
                "未检测到聚合工作空间（请通过含 praxis.toml 的项目目录打开）。".into()
            });
            cx.notify();
            return;
        };

        let Some(req_id) = req_opt else {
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
            self.bundle = None;
            self.is_loading_bundle = false;
            cx.notify();
            return;
        };

        self.reload_gen += 1;
        let rev = self.reload_gen;
        self.is_loading_bundle = true;
        if self.bundle.is_none() {
            self.status_banner = Some(format!("正在聚合 {} 跨仓变更…", task.req_id).into());
        }
        let ws_id = ws.config.id.clone();
        let scope = self.scope;
        let exclude_local = self.exclude_local_files;
        cx.notify();

        cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            let bg_res = cx
                .background_executor()
                .spawn(async move {
                    let store = ReviewStore::open(&db_path).ok();
                    let bundle = aggregate_task_review_with_keywords(
                        &ws_id,
                        &task,
                        scope,
                        exclude_local,
                        &extra_kw,
                        store.as_ref(),
                    )?;
                    let audit = run_static_risk_audit(&bundle);
                    let anns = store
                        .as_ref()
                        .and_then(|s| s.list_annotations(&bundle.workspace_id, &bundle.req_id, None).ok())
                        .unwrap_or_default();
                    Ok::<_, gitspace_review::ReviewError>((bundle, audit, anns))
                })
                .await;

            let _ = this.update(cx, |this, cx| {
                if this.reload_gen != rev {
                    return;
                }
                this.is_loading_bundle = false;
                match bg_res {
                    Ok((bundle, audit, anns)) => {
                        this.risk_audit = Some(audit);
                        this.task_annotations = anns;
                        this.bundle = Some(bundle);
                        this.status_banner = None;
                        let filter_q = this.filter_input.read(cx).text().trim().to_lowercase();
                        let flat = this.filtered_flat_files(&filter_q);
                        let still_exists = this.selected_key.as_ref().is_some_and(|k| {
                            flat.iter().any(|f| (&f.repo_id, &f.rel_path) == (&k.0, &k.1))
                        });
                        if !still_exists {
                            let first_owned = flat.first().copied().cloned();
                            if let Some(first) = first_owned {
                                this.open_file(&first, cx);
                            } else {
                                this.selected_key = None;
                                this.diff_pane = None;
                            }
                        } else if let Some(cur) = this.current_file().cloned() {
                            this.sync_pane_decorations(&cur, cx);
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

    fn filtered_flat_files(&self, query_lower: &str) -> Vec<&ReviewFileItem> {
        let Some(ref bundle) = self.bundle else { return Vec::new() };
        let mut out = Vec::new();
        for group in &bundle.groups {
            for f in &group.files {
                if self.only_unreviewed && f.reviewed {
                    continue;
                }
                if !query_lower.is_empty() {
                    let hay = format!("{} {}", f.repo_id, f.rel_path).to_lowercase();
                    if !hay.contains(query_lower) {
                        continue;
                    }
                }
                out.push(f);
            }
        }
        out
    }

    fn grouped_sections(&self, query_lower: &str) -> Vec<(String, Vec<ReviewFileItem>)> {
        let Some(ref bundle) = self.bundle else { return Vec::new() };
        let matches = |f: &ReviewFileItem| -> bool {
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

    fn open_file(&mut self, file: &ReviewFileItem, cx: &mut Context<Self>) {
        self.selected_key = Some((file.repo_id.clone(), file.rel_path.clone()));
        self.active_composer = None;
        self.armed_discard_key = None;
        self.selected_range = None;
        self.selected_line_blame = None;
        self.blame_loading = false;
        self.file_load_gen += 1;
        let rev = self.file_load_gen;
        let file_bg = file.clone();
        let scope = self.scope;
        let (base_rev, base_branch) = self.resolve_base_ref_candidates(&file.repo_id, cx);
        let load_hist = self.show_file_history;
        cx.notify();

        cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            let (old_text, new_text, recent_msgs, hist) = cx
                .background_executor()
                .spawn(async move {
                    let (old, new) = load_old_and_new_text(
                        &file_bg,
                        scope,
                        base_rev.as_deref(),
                        base_branch.as_deref(),
                    );
                    let msgs = list_recent_commit_messages(Path::new(&file_bg.worktree_path), 6);
                    let h = if load_hist {
                        list_file_history(Path::new(&file_bg.worktree_path), &file_bg.rel_path, 20)
                            .unwrap_or_default()
                    } else {
                        Vec::new()
                    };
                    (old, new, msgs, h)
                })
                .await;

            let _ = this.update(cx, |this, cx| {
                if this.file_load_gen != rev {
                    return;
                }
                this.recent_messages = recent_msgs;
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

    /// Minimal, high-signal 3-action bottom bar (zero duplication with top bar or file menu).
    fn build_diff_bar(&self, cx: &mut Context<Self>) -> DiffBar {
        let annotate_view = cx.weak_entity();
        let reviewed_next_view = cx.weak_entity();
        let stage_view = cx.weak_entity();

        let cur = self.current_file();
        let is_rev = cur.map(|f| f.reviewed).unwrap_or(false);
        let is_fully_staged = cur.map(|f| f.staged && !f.unstaged).unwrap_or(false);

        let rev_label = if is_rev { "取消已审" } else { "已审并下一未审" };
        let stage_label = if is_fully_staged { "取消暂存" } else { "暂存此文件" };
        let stage_icon = if is_fully_staged {
            "icons/minus.svg"
        } else {
            "icons/plus.svg"
        };

        let mut bar = DiffBar::new()
            .with_item(
                DiffBarItem::new("add-annotation", "添加批注", move |range, cx| {
                    if let Some(range) = range {
                        let _ = annotate_view.update(cx, |this, cx| this.open_composer(range, cx));
                    }
                })
                .with_icon("icons/pin.svg")
                .with_tooltip("选中代码行或直接点击行号槽添加批注（同步至 MCP）")
                .enabled_when(Option::is_some),
            )
            .with_item(
                DiffBarItem::new("toggle-stage-file", stage_label, move |_, cx| {
                    let _ = stage_view.update(cx, |this, cx| {
                        if is_fully_staged {
                            this.unstage_current_file(cx);
                        } else {
                            this.stage_current_file(cx);
                        }
                    });
                })
                .with_icon(stage_icon)
                .with_tooltip(if is_fully_staged {
                    "将当前文件移出 Git 暂存区"
                } else {
                    "将当前文件加入 Git 暂存区"
                }),
            )
            .with_item(
                DiffBarItem::new("reviewed-and-next", rev_label, move |_, cx| {
                    let _ = reviewed_next_view.update(cx, |this, cx| this.mark_reviewed_and_advance(cx));
                })
                .with_icon("icons/check.svg")
                .framed()
                .with_tooltip("标记当前文件已审并自动跳转下一个未审文件"),
            );

        let q = self.filter_input.read(cx).text().trim().to_lowercase();
        let files = self.filtered_flat_files(&q);
        if let Some((repo_id, rel_path)) = &self.selected_key {
            if let Some(idx) = files.iter().position(|f| &f.repo_id == repo_id && &f.rel_path == rel_path) {
                bar = bar.with_position(idx, files.len());
            }
        }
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

    fn toggle_file_reviewed(&mut self, file: &ReviewFileItem, cx: &mut Context<Self>) {
        let Some(bundle) = self.bundle.clone() else { return };
        let db_path = self.state_entity.read(cx).db_path.clone();
        if let Ok(store) = ReviewStore::open(&db_path) {
            let _ = store.set_file_reviewed(
                &bundle.workspace_id,
                &bundle.req_id,
                &file.repo_id,
                &file.rel_path,
                &file.diff_fingerprint,
                !file.reviewed,
            );
        }
        self.reload_bundle(cx);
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
        let sections = self.grouped_sections(&query_lower);
        for (group_label, files) in sections {
            for key in collect_section_dir_keys(&group_label, &files, self.compact_empty_dirs) {
                self.collapsed_dirs.insert(key);
            }
        }
        cx.notify();
    }

    fn mark_dir_files_reviewed(
        &mut self,
        keys: Vec<(String, String)>,
        reviewed: bool,
        cx: &mut Context<Self>,
    ) {
        let Some(bundle) = self.bundle.clone() else { return };
        let key_set: BTreeSet<(String, String)> = keys.into_iter().collect();
        let db_path = self.state_entity.read(cx).db_path.clone();
        if let Ok(store) = ReviewStore::open(&db_path) {
            for g in &bundle.groups {
                for f in &g.files {
                    if key_set.contains(&(f.repo_id.clone(), f.rel_path.clone())) {
                        let _ = store.set_file_reviewed(
                            &bundle.workspace_id,
                            &bundle.req_id,
                            &f.repo_id,
                            &f.rel_path,
                            &f.diff_fingerprint,
                            reviewed,
                        );
                    }
                }
            }
        }
        let msg = if reviewed {
            format!("已标记目录下 {} 个文件为已审", key_set.len())
        } else {
            format!("已取消目录下 {} 个文件的已审状态", key_set.len())
        };
        let _ = self.context.window.notify(msg, cx);
        self.reload_bundle(cx);
    }

    fn mark_reviewed_and_advance(&mut self, cx: &mut Context<Self>) {
        let Some(file) = self.current_file().cloned() else { return };
        let was_reviewed = file.reviewed;
        self.toggle_file_reviewed(&file, cx);
        if !was_reviewed {
            let q = self.filter_input.read(cx).text().trim().to_lowercase();
            let next_unrev = self
                .filtered_flat_files(&q)
                .into_iter()
                .find(|f| !f.reviewed && (&f.repo_id, &f.rel_path) != (&file.repo_id, &file.rel_path))
                .cloned();
            if let Some(next) = next_unrev {
                self.open_file(&next, cx);
            }
        }
    }

    fn stage_file_async(&mut self, file: ReviewFileItem, unstage: bool, cx: &mut Context<Self>) {
        self.is_busy_op = true;
        cx.notify();
        cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            let res = cx
                .background_executor()
                .spawn(async move {
                    if unstage {
                        run_git_locked(Path::new(&file.worktree_path), &["reset", "HEAD", "--", &file.rel_path], &[], None)
                            .map(|_| format!("已取消暂存 {} / {}", file.repo_id, file.rel_path))
                    } else {
                        run_git_locked(Path::new(&file.worktree_path), &["add", "--", &file.rel_path], &[], None)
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

    fn stage_or_unstage_all_async(&mut self, unstage: bool, cx: &mut Context<Self>) {
        let Some(file) = self.current_file().cloned() else { return };
        self.is_busy_op = true;
        cx.notify();
        let wt = PathBuf::from(&file.worktree_path);
        let rid = file.repo_id.clone();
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

    fn arm_or_discard_file(&mut self, file: ReviewFileItem, cx: &mut Context<Self>) {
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

    fn run_manual_commit(&mut self, cx: &mut Context<Self>) {
        let Some(file) = self.current_file().cloned() else {
            let _ = self.context.window.notify("请先选择一个待提交子仓的文件", cx);
            return;
        };
        let msg = self.commit_msg_input.read(cx).text().trim().to_string();
        let amend = self.commit_amend;
        self.is_busy_op = true;
        cx.notify();
        cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            let outcome = cx
                .background_executor()
                .spawn(async move {
                    commit_staged(&file.repo_id, Path::new(&file.worktree_path), &msg, amend)
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.is_busy_op = false;
                let _ = this
                    .context
                    .window
                    .notify(format!("[{}] {}", outcome.repo_id, outcome.message), cx);
                if outcome.ok {
                    this.commit_msg_input.update(cx, |inp, cx| inp.set_text("", cx));
                    this.commit_amend = false;
                    refresh_workspace_for(this.context.repository.workdir(), None, cx);
                    this.reload_bundle(cx);
                } else {
                    cx.notify();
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
            self.open_file(&target, cx);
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

    fn step_file(&mut self, delta: isize, cx: &mut Context<Self>) {
        let q = self.filter_input.read(cx).text().trim().to_lowercase();
        let files: Vec<ReviewFileItem> = self.filtered_flat_files(&q).into_iter().cloned().collect();
        if files.is_empty() {
            return;
        }
        let idx = self
            .selected_key
            .as_ref()
            .and_then(|(r, p)| files.iter().position(|f| &f.repo_id == r && &f.rel_path == p))
            .unwrap_or(0);
        let next = (idx as isize + delta).clamp(0, files.len() as isize - 1) as usize;
        if let Some(target) = files.get(next) {
            self.open_file(target, cx);
        }
    }

    /// Fill the commit message box with an AI-synthesized Conventional Commit draft.
    fn fill_ai_commit_draft(&mut self, cx: &mut Context<Self>) {
        let Some(ref bundle) = self.bundle else { return };
        let cur_repo = self.current_file().map(|f| f.repo_id.as_str());
        let draft = generate_commit_message_draft(bundle, cur_repo);
        self.commit_msg_input
            .update(cx, |inp, cx| inp.set_text(draft.full_message.clone(), cx));
        let _ = self
            .context
            .window
            .notify(format!("已生成提交说明：{}", draft.subject), cx);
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
                .notify(format!("[{}] 未在 praxis.toml 中配置编译校验命令", cur.repo_id), cx);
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

    /// Open a local software picker menu anchored below a worktree button.
    fn open_worktree_app_menu(
        &mut self,
        worktree_path: PathBuf,
        repo_kind: String,
        bounds: Bounds<Pixels>,
        cx: &mut Context<Self>,
    ) {
        let (pref_editor, backup_editor, ext_git) = {
            let s = self.state_entity.read(cx);
            (
                resolve_editor_for_repo_kind(&s.settings, &repo_kind),
                s.settings.backup_editor_app.clone(),
                s.settings.external_git_app.clone(),
            )
        };
        let mut items = vec![HostedMenuItem::Header("用本机软件打开此工作树".into())];
        items.extend(build_open_with_app_items(
            worktree_path,
            Some(&pref_editor),
            Some(&backup_editor),
            Some(&ext_git),
            Some(self.context.window.clone()),
        ));
        let _ = self
            .context
            .window
            .open_menu(design::anchor_below(bounds), items, cx);
    }

    /// Native dropdown menu for switching active REQ tasks (enriched with Praxis status & aggregation link).
    fn open_task_menu(&mut self, bounds: Bounds<Pixels>, cx: &mut Context<Self>) {
        let workdir = self.context.repository.workdir().to_path_buf();
        let (agg_label, tasks): (String, Vec<(String, String, String, Option<String>, usize, usize)>) = {
            let s = self.state_entity.read(cx);
            let agg_lbl = s.settings.aggregation_rule.mode.short_label_zh().to_string();
            let list = s
                .workspace_for_path(&workdir)
                .map(|ws| {
                    ws.overview
                        .active_tasks
                        .iter()
                        .map(|t| {
                            (
                                ws.config.id.clone(),
                                t.req_id.clone(),
                                t.title.clone(),
                                t.praxis.as_ref().map(|p| p.status_label_zh.clone()),
                                t.repos.len(),
                                t.total_dirty_files,
                            )
                        })
                        .collect()
                })
                .unwrap_or_default();
            (agg_lbl, list)
        };

        let cur_req = self.bundle.as_ref().map(|b| b.req_id.clone());
        let mut items = vec![HostedMenuItem::Header(
            format!("切换跨仓需求（规则：{agg_label}）").into(),
        )];
        if tasks.is_empty() {
            items.push(
                HostedMenuItem::action(HostedAction::new("当前聚合规则下暂无匹配工作树", |_| {}))
                    .disabled(true),
            );
        } else {
            for (ws_id, req_id, title, status_zh, repo_cnt, dirty) in tasks {
                let is_cur = cur_req.as_deref() == Some(req_id.as_str());
                let short_title: String = title.chars().take(22).collect();
                let st_prefix = status_zh
                    .map(|s| format!("[{s}] "))
                    .unwrap_or_default();
                let lbl = format!("{st_prefix}{req_id} · {short_title}  ({repo_cnt} 仓 / {dirty} 改)");
                let owner = cx.weak_entity();
                let mut entry = HostedMenuItem::action(HostedAction::new(lbl, move |cx| {
                    let _ = owner.update(cx, |this, cx| {
                        this.state_entity.update(cx, |s, cx| {
                            s.selected_req.insert(ws_id.clone(), req_id.clone());
                            cx.notify();
                        });
                        this.reload_bundle(cx);
                    });
                }));
                if is_cur {
                    entry = entry.with_icon("icons/check.svg");
                }
                items.push(entry);
            }
        }
        let (known_ws, cur_ws_root) = {
            let s = self.state_entity.read(cx);
            (s.known_workspaces.clone(), s.find_workspace_root(&workdir))
        };
        let sibling_ws: Vec<_> = known_ws
            .into_iter()
            .filter(|kw| cur_ws_root.as_ref() != Some(&kw.root_dir))
            .collect();
        if !sibling_ws.is_empty() {
            items.push(HostedMenuItem::Separator);
            items.push(HostedMenuItem::Header("快速切换其他工作区".into()));
            let preserve = extension_id()
                .contribution(AI_REVIEW_VIEW)
                .ok()
                .map(gitcomet_extension_api::ViewTarget::Extension);
            for kw in sibling_ws {
                let win_sw = self.context.window.clone();
                let dir = kw.root_dir.clone();
                let pv = preserve.clone();
                items.push(
                    HostedMenuItem::action(HostedAction::new(
                        format!("{} · {} ({} 仓)", kw.id, kw.name, kw.repo_count),
                        move |cx| {
                            if let Err(err) = switch_to_workspace(dir.clone(), &win_sw, pv.clone(), cx) {
                                let _ = win_sw.notify(err, cx);
                            }
                        },
                    ))
                    .with_icon("icons/folder.svg"),
                );
            }
            let win_pick = self.context.window.clone();
            items.push(
                HostedMenuItem::action(HostedAction::new("选择其他聚合目录…", move |cx| {
                    prompt_and_switch_workspace(win_pick.clone(), preserve.clone(), cx);
                }))
                .with_icon("icons/folder_plus.svg"),
            );
        }

        items.push(HostedMenuItem::Separator);
        let win_cfg = self.context.window.clone();
        items.push(
            HostedMenuItem::action(HostedAction::new("配置 Praxis 需求聚合规则…", move |cx| {
                if let Ok(cid) = extension_id().contribution(SETTINGS_PAGE) {
                    let _ = win_cfg.open_settings_at(SettingsTarget::Extension(cid), cx);
                }
            }))
            .with_icon("icons/cog.svg"),
        );
        let _ = self.context.window.open_menu(design::anchor_below(bounds), items, cx);
    }

    /// Unified View / Scope / Grouping / Engine dropdown menu (replaces 5 separate toolbar buttons).
    fn open_view_options_menu(&mut self, bounds: Bounds<Pixels>, cx: &mut Context<Self>) {
        let owner = cx.weak_entity();
        let mk_scope = |label: &'static str, target: ReviewScope, cur: ReviewScope| {
            let o = owner.clone();
            let item = HostedMenuItem::action(HostedAction::new(label, move |cx| {
                let _ = o.update(cx, |this, cx| {
                    this.scope = target;
                    this.reload_bundle(cx);
                });
            }));
            if cur == target { item.with_icon("icons/check.svg") } else { item }
        };
        let mk_grp = |label: &'static str, target: FileListGrouping, cur: FileListGrouping| {
            let o = owner.clone();
            let item = HostedMenuItem::action(HostedAction::new(label, move |cx| {
                let _ = o.update(cx, |this, cx| {
                    this.grouping = target;
                    cx.notify();
                });
            }));
            if cur == target { item.with_icon("icons/check.svg") } else { item }
        };

        let o_diff = owner.clone();
        let difftastic_item = HostedMenuItem::action(HostedAction::new("语义对比 (Difftastic)", move |cx| {
            let _ = o_diff.update(cx, |this, cx| {
                this.use_difftastic = !this.use_difftastic;
                if let Some(pane) = &this.diff_pane {
                    pane.set_engine_override(
                        Some(if this.use_difftastic {
                            DiffEngine::Difftastic
                        } else {
                            DiffEngine::LineByLine
                        }),
                        cx,
                    );
                }
                cx.notify();
            });
        }));
        let difftastic_item = if self.use_difftastic {
            difftastic_item.with_icon("icons/check.svg")
        } else {
            difftastic_item
        };

        let o_loc = owner.clone();
        let local_item = HostedMenuItem::action(HostedAction::new("过滤本地配置文件 (local_files)", move |cx| {
            let _ = o_loc.update(cx, |this, cx| {
                this.exclude_local_files = !this.exclude_local_files;
                this.reload_bundle(cx);
            });
        }));
        let local_item = if self.exclude_local_files {
            local_item.with_icon("icons/check.svg")
        } else {
            local_item
        };

        let o_unrev = owner.clone();
        let unrev_item = HostedMenuItem::action(HostedAction::new("仅显示未审阅文件", move |cx| {
            let _ = o_unrev.update(cx, |this, cx| {
                this.only_unreviewed = !this.only_unreviewed;
                cx.notify();
            });
        }));
        let unrev_item = if self.only_unreviewed {
            unrev_item.with_icon("icons/check.svg")
        } else {
            unrev_item
        };

        let o_tree = owner.clone();
        let tree_item = HostedMenuItem::action(HostedAction::new("树形目录结构展示", move |cx| {
            let _ = o_tree.update(cx, |this, cx| this.toggle_tree_view(cx));
        }));
        let tree_item = if self.tree_view {
            tree_item.with_icon("icons/check.svg")
        } else {
            tree_item
        };

        let o_compact = owner.clone();
        let compact_item = HostedMenuItem::action(HostedAction::new("压缩空目录平展显示", move |cx| {
            let _ = o_compact.update(cx, |this, cx| this.toggle_compact_empty_dirs(cx));
        }));
        let compact_item = if self.compact_empty_dirs {
            compact_item.with_icon("icons/check.svg")
        } else {
            compact_item
        };

        let o_exp = owner.clone();
        let o_col = owner.clone();

        let items = vec![
            HostedMenuItem::Header("对比范围".into()),
            mk_scope("工作区全部改动", ReviewScope::WorkingTree, self.scope),
            mk_scope("仅已暂存改动", ReviewScope::StagedOnly, self.scope),
            mk_scope("相对本地模板净改动", ReviewScope::NetAgainstTemplate, self.scope),
            HostedMenuItem::Separator,
            HostedMenuItem::Header("文件分组".into()),
            mk_grp("按聚合子仓", FileListGrouping::ByRepo, self.grouping),
            mk_grp("按风险分级（P0 → P5）", FileListGrouping::RiskBucket, self.grouping),
            mk_grp("全部文件合并", FileListGrouping::FlatPath, self.grouping),
            HostedMenuItem::Separator,
            HostedMenuItem::Header("文件树显示".into()),
            tree_item,
            compact_item,
            HostedMenuItem::action(HostedAction::new("展开全部目录", move |cx| {
                let _ = o_exp.update(cx, |this, cx| this.expand_all_dirs(cx));
            }))
            .with_icon("icons/chevron_down.svg"),
            HostedMenuItem::action(HostedAction::new("折叠全部目录", move |cx| {
                let _ = o_col.update(cx, |this, cx| this.collapse_all_dirs(cx));
            }))
            .with_icon("icons/chevron_right.svg"),
            HostedMenuItem::Separator,
            HostedMenuItem::Header("审阅选项".into()),
            difftastic_item,
            local_item,
            unrev_item,
        ];
        let _ = self.context.window.open_menu(design::anchor_below(bounds), items, cx);
    }

    /// AI collaboration & workspace utility overflow menu.
    fn open_ai_actions_menu(&mut self, bounds: Bounds<Pixels>, cx: &mut Context<Self>) {
        let owner = cx.weak_entity();
        let o1 = owner.clone();
        let o2 = owner.clone();
        let o3 = owner.clone();
        let o4 = owner.clone();
        let o5 = owner.clone();
        let o6 = owner.clone();
        let o7 = owner.clone();
        let items = vec![
            HostedMenuItem::Header("AI 审阅与交付协同".into()),
            HostedMenuItem::action(HostedAction::new("提交前就绪度体检（风险 + 批注 + 暂存）", move |cx| {
                let _ = o5.update(cx, |this, cx| this.run_readiness_check(cx));
            }))
            .with_icon("icons/shield_alert.svg"),
            HostedMenuItem::action(HostedAction::new("AI 生成规范提交说明（填入提交框）", move |cx| {
                let _ = o6.update(cx, |this, cx| {
                    this.show_commit_drawer = true;
                    this.fill_ai_commit_draft(cx);
                });
            }))
            .with_icon("icons/git_commit.svg"),
            HostedMenuItem::action(HostedAction::new("运行当前子仓编译校验（praxis.toml）", move |cx| {
                let _ = o7.update(cx, |this, cx| this.run_current_repo_typecheck(cx));
            }))
            .with_icon("icons/check.svg"),
            HostedMenuItem::Separator,
            HostedMenuItem::action(HostedAction::new("复制 AI 审阅交接包（需求 + 批注 + 体检）", move |cx| {
                let _ = o1.update(cx, |this, cx| this.copy_feedback_prompt(cx));
            }))
            .with_icon("icons/copy.svg"),
            HostedMenuItem::action(HostedAction::new("拍一轮 AI 修改快照（影子轮次）", move |cx| {
                let _ = o2.update(cx, |this, cx| this.checkpoint_current_task(cx));
            }))
            .with_icon("icons/clock.svg"),
            HostedMenuItem::action(HostedAction::new("打开 / 收起 AI 轮次时间线", move |cx| {
                let _ = o3.update(cx, |this, cx| {
                    if let Ok(cid) = extension_id().contribution(AI_TURNS_PANEL) {
                        if this.context.window.is_bottom_panel_open(&this.context.repository, &cid, cx) {
                            let _ = this.context.window.close_bottom_panel(&this.context.repository, &cid, cx);
                        } else {
                            let _ = this.context.window.open_bottom_panel(&this.context.repository, &cid, cx);
                        }
                    }
                });
            }))
            .with_icon("icons/history.svg"),
            HostedMenuItem::Separator,
            HostedMenuItem::action(HostedAction::new("刷新当前需求变更", move |cx| {
                let _ = o4.update(cx, |this, cx| {
                    refresh_workspace_for(this.context.repository.workdir(), None, cx);
                    this.reload_bundle(cx);
                });
            }))
            .with_icon("icons/refresh.svg"),
        ];
        let _ = self.context.window.open_menu(design::anchor_below(bounds), items, cx);
    }

    /// Right-click context menu on a directory row inside the file tree.
    #[allow(clippy::too_many_arguments)]
    fn open_dir_context_menu(
        &mut self,
        collapse_key: String,
        full_rel_path: String,
        abs_dir_path: Option<PathBuf>,
        collapsed: bool,
        all_reviewed: bool,
        descendant_keys: Vec<(String, String)>,
        anchor: Point<Pixels>,
        cx: &mut Context<Self>,
    ) {
        let owner = cx.weak_entity();
        let o_tog = owner.clone();
        let ck_tog = collapse_key;
        let o_rev = owner.clone();
        let keys_rev = descendant_keys;
        let copy_path = full_rel_path.clone();
        let win_copy = self.context.window.clone();
        let (settings_dir, default_editor, backup_editor, ext_git) = {
            let s = self.state_entity.read(cx);
            (
                s.settings.clone(),
                s.settings.external_editor_app.clone(),
                s.settings.backup_editor_app.clone(),
                s.settings.external_git_app.clone(),
            )
        };

        let mut items = vec![
            HostedMenuItem::Header(full_rel_path.into()),
            HostedMenuItem::action(HostedAction::new(
                if collapsed { "展开此目录" } else { "折叠此目录" },
                move |cx| {
                    let _ = o_tog.update(cx, |this, cx| {
                        if !this.collapsed_dirs.remove(&ck_tog) {
                            this.collapsed_dirs.insert(ck_tog.clone());
                        }
                        cx.notify();
                    });
                },
            ))
            .with_icon(if collapsed {
                "icons/chevron_down.svg"
            } else {
                "icons/chevron_right.svg"
            }),
            HostedMenuItem::action(HostedAction::new(
                if all_reviewed {
                    format!("取消目录下全部 {} 个文件已审", keys_rev.len())
                } else {
                    format!("标记目录下全部 {} 个文件为已审", keys_rev.len())
                },
                move |cx| {
                    let _ = o_rev.update(cx, |this, cx| {
                        this.mark_dir_files_reviewed(keys_rev.clone(), !all_reviewed, cx);
                    });
                },
            ))
            .with_icon("icons/circle_check.svg"),
            HostedMenuItem::action(HostedAction::new("复制目录路径", move |cx| {
                cx.write_to_clipboard(ClipboardItem::new_string(copy_path.clone()));
                let _ = win_copy.notify("已复制目录路径", cx);
            }))
            .with_icon("icons/copy.svg"),
        ];

        if let Some(dir_abs) = abs_dir_path {
            items.push(HostedMenuItem::Separator);
            items.push(HostedMenuItem::Header("终端与快捷命令".into()));
            items.extend(build_terminal_and_command_items(
                dir_abs.clone(),
                "default",
                &[],
                &[],
                &settings_dir,
                Some(self.context.window.clone()),
                2,
            ));
            items.push(HostedMenuItem::Separator);
            items.push(HostedMenuItem::Header("用本机软件打开目录".into()));
            items.extend(build_open_with_app_items(
                dir_abs,
                Some(&default_editor),
                Some(&backup_editor),
                Some(&ext_git),
                Some(self.context.window.clone()),
            ));
        }

        let _ = self.context.window.open_menu(anchor, items, cx);
    }

    /// Context menu for any file (used by both right-click on file list rows AND top-right `···` menu).
    fn open_file_context_menu(
        &mut self,
        file: ReviewFileItem,
        anchor: Point<Pixels>,
        editor_name: String,
        cx: &mut Context<Self>,
    ) {
        let owner = cx.weak_entity();
        let abs_path = Path::new(&file.worktree_path).join(&file.rel_path);
        let wt_path = PathBuf::from(&file.worktree_path);
        let is_fully_staged = file.staged && !file.unstaged;
        let (settings_file, ws_id_file, backup_editor, ext_git, repo_kind, tcmds, scmds) = {
            let s = self.state_entity.read(cx);
            let ws_opt = s.workspace_for_path(self.context.repository.workdir());
            let repo_cfg = ws_opt.and_then(|w| w.config.find_repo(&file.repo_id));
            (
                s.settings.clone(),
                ws_opt.map(|w| w.config.id.clone()),
                s.settings.backup_editor_app.clone(),
                s.settings.external_git_app.clone(),
                repo_cfg.map(|r| r.kind.clone()).unwrap_or_else(|| "default".to_string()),
                repo_cfg.map(|r| r.typecheck_commands.clone()).unwrap_or_default(),
                repo_cfg.map(|r| r.worktree_setup_commands.clone()).unwrap_or_default(),
            )
        };

        let f_stage = file.clone();
        let o_stage = owner.clone();
        let f_rev = file.clone();
        let o_rev = owner.clone();
        let f_full = file.clone();
        let o_full = owner.clone();
        let o_hist = owner.clone();
        let f_hist = file.clone();
        let f_disc = file.clone();
        let o_disc = owner.clone();
        let abs_ide = abs_path.clone();
        let abs_finder = abs_path.clone();
        let rel_copy = file.rel_path.clone();
        let editor_open = editor_name.clone();
        let win_finder = self.context.window.clone();
        let win_copy = self.context.window.clone();

        let mut items = vec![
            HostedMenuItem::action(HostedAction::new(
                if is_fully_staged { "取消暂存此文件" } else { "暂存此文件" },
                move |cx| {
                    let _ = o_stage.update(cx, |this, cx| this.stage_file_async(f_stage.clone(), is_fully_staged, cx));
                },
            ))
            .with_icon(if is_fully_staged { "icons/minus.svg" } else { "icons/plus.svg" }),
            HostedMenuItem::action(HostedAction::new(
                if file.reviewed { "标记为未审阅" } else { "标记为已审阅" },
                move |cx| {
                    let _ = o_rev.update(cx, |this, cx| this.toggle_file_reviewed(&f_rev, cx));
                },
            ))
            .with_icon("icons/check.svg"),
            HostedMenuItem::Separator,
            HostedMenuItem::action(HostedAction::new("查看完整文件内容", move |cx| {
                let _ = o_full.update(cx, |this, cx| this.open_full_file_viewer(f_full.clone(), cx));
            }))
            .with_icon("icons/file.svg"),
            HostedMenuItem::action(HostedAction::new("查看文件提交历史", move |cx| {
                let _ = o_hist.update(cx, |this, cx| {
                    if this.selected_key.as_ref() != Some(&(f_hist.repo_id.clone(), f_hist.rel_path.clone())) {
                        this.open_file(&f_hist, cx);
                    }
                    this.toggle_file_history(cx);
                });
            }))
            .with_icon("icons/history.svg"),
            HostedMenuItem::action(HostedAction::new(
                format!("在 {} 中打开文件", app_display_name(&editor_open)),
                move |_| {
                    let _ = open_in_external_app(&editor_open, &abs_ide);
                },
            ))
            .with_icon("icons/open_external.svg"),
            HostedMenuItem::action(HostedAction::new("在访达中显示文件", move |cx| {
                let _ = win_finder.open_path(&abs_finder, cx);
            }))
            .with_icon("icons/folder.svg"),
            HostedMenuItem::action(HostedAction::new("复制相对路径", move |cx| {
                cx.write_to_clipboard(ClipboardItem::new_string(rel_copy.clone()));
                let _ = win_copy.notify("已复制文件相对路径", cx);
            }))
            .with_icon("icons/copy.svg"),
            HostedMenuItem::Separator,
            HostedMenuItem::Header(format!("终端与命令 ({})", file.repo_id).into()),
        ];

        items.extend(build_terminal_and_command_items_for_repo(
            wt_path.clone(),
            ws_id_file.as_deref(),
            Some(&file.repo_id),
            &repo_kind,
            &tcmds,
            &scmds,
            &settings_file,
            Some(self.context.window.clone()),
            4,
        ));
        items.push(HostedMenuItem::Separator);
        items.push(HostedMenuItem::Header(format!("打开工作树 ({})", file.repo_id).into()));
        items.extend(build_open_with_app_items(
            wt_path,
            Some(&editor_name),
            Some(&backup_editor),
            Some(&ext_git),
            Some(self.context.window.clone()),
        ));
        items.push(HostedMenuItem::Separator);
        items.push(
            HostedMenuItem::action(HostedAction::new("丢弃未暂存改动", move |cx| {
                let _ = o_disc.update(cx, |this, cx| this.arm_or_discard_file(f_disc.clone(), cx));
            }))
            .with_icon("icons/undo.svg"),
        );

        let _ = self.context.window.open_menu(anchor, items, cx);
    }

    /// Dropdown menu listing changed symbols in current file to jump directly to a line.
    fn open_symbols_menu(&mut self, bounds: Bounds<Pixels>, cx: &mut Context<Self>) {
        let Some(cur) = self.current_file().cloned() else { return };
        let owner = cx.weak_entity();
        let mut items = vec![HostedMenuItem::Header("跳转变更符号".into())];
        for sym in cur.symbols.iter().take(20) {
            let line = sym.line.max(1) as u32;
            let lbl = format!("L{line}  {}", sym.name);
            let o = owner.clone();
            items.push(
                HostedMenuItem::action(HostedAction::new(lbl, move |cx| {
                    let _ = o.update(cx, |this, cx| {
                        if let Some(pane) = &this.diff_pane {
                            pane.reveal(DiffLineSide::New, line, cx);
                        }
                    });
                }))
                .with_icon("icons/code.svg"),
            );
        }
        let _ = self.context.window.open_menu(design::anchor_below(bounds), items, cx);
    }
}

struct AnnotationComposer {
    title: SharedString,
    severity: AnnotationSeverity,
    input: Entity<TextInput>,
    theme: AppTheme,
    on_save: Box<dyn Fn(String, AnnotationSeverity, &mut App)>,
    on_cancel: HostedAction,
}

impl Render for AnnotationComposer {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = self.theme;
        let sev_chip = |id: &'static str, lbl: &'static str, sev: AnnotationSeverity, danger: bool, cx: &mut Context<Self>| {
            design::compact_action(
                id,
                None,
                lbl,
                false,
                self.severity == sev,
                danger && self.severity == sev,
                None,
                theme,
                cx,
                move |this, _, _, cx| {
                    this.severity = sev;
                    cx.notify();
                },
            )
        };
        let sev_bar = div()
            .flex()
            .items_center()
            .gap(px(4.0))
            .child(sev_chip("sev_blocker", "阻断", AnnotationSeverity::Blocker, true, cx))
            .child(sev_chip("sev_warn", "警告", AnnotationSeverity::Warning, false, cx))
            .child(sev_chip("sev_sug", "建议", AnnotationSeverity::Suggestion, false, cx))
            .child(sev_chip("sev_q", "疑问", AnnotationSeverity::Question, false, cx));

        design::smooth_enter(
            "gs_ann_composer_enter",
            design::elevated_card(theme)
                .mx_3()
                .my_2()
                .border_color(theme.colors.accent.solid.opacity(0.55))
                .shadow(design::accent_glow(theme.colors.accent.solid, theme))
                .text_size(theme.ui_text(12.0))
                .text_color(theme.colors.foreground.primary)
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap_2()
                        .child(
                            div()
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(theme.colors.foreground.emphasis)
                                .child(self.title.clone()),
                        )
                        .child(sev_bar),
                )
                .child(self.input.clone())
                .child(
                    div()
                        .flex()
                        .justify_end()
                        .gap_2()
                        .child(Button::new("gitspace_ann_cancel", "取消").style(ButtonStyle::Subtle).on_click(
                            theme,
                            cx,
                            |this, _, _, cx| this.on_cancel.invoke(cx),
                        ))
                        .child(Button::new("gitspace_ann_save", "保存批注").style(ButtonStyle::Filled).on_click(
                            theme,
                            cx,
                            |this, _, _, cx| {
                                let text = this.input.read(cx).text().to_string();
                                let sev = this.severity;
                                (this.on_save)(text, sev, cx);
                            },
                        )),
                ),
        )
    }
}

impl Render for AiReviewView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = self.context.window.theme(cx);
        let workdir = self.context.repository.workdir().to_path_buf();
        let (task_count, external_editor) = {
            let s = self.state_entity.read(cx);
            let cnt = s
                .workspace_for_path(&workdir)
                .map(|ws| ws.overview.active_tasks.len())
                .unwrap_or(0);
            (cnt, s.settings.external_editor_app.clone())
        };

        // 1. Single 36px calm top command bar (zero wrapping, zero duplicate tabs).
        let active_req_label = self
            .bundle
            .as_ref()
            .map(|b| b.req_id.clone())
            .unwrap_or_else(|| {
                if task_count > 0 {
                    format!("选择需求 ({task_count})")
                } else {
                    "无活跃需求".to_string()
                }
            });
        let dirty_badge = self.bundle.as_ref().map(|b| {
            (
                SharedString::from(format!("{} 改", b.total_files)),
                if b.total_files > 0 {
                    theme.colors.status.warning
                } else {
                    theme.colors.status.success
                },
            )
        });

        let scope_short = match self.scope {
            ReviewScope::WorkingTree => "工作区",
            ReviewScope::StagedOnly => "已暂存",
            ReviewScope::NetAgainstTemplate => "相对模板",
        };
        let view_summary = format!("{} · {}", self.grouping.label_zh(), scope_short);
        let risk_n = self
            .risk_audit
            .as_ref()
            .map(|r| r.critical_count + r.warning_count)
            .unwrap_or(0);
        let active_anns = self
            .task_annotations
            .iter()
            .filter(|a| a.status != AnnotationStatus::Resolved)
            .count();

        let mut left_cluster = div()
            .flex()
            .items_center()
            .gap(px(6.0))
            .min_w_0()
            .child(design::icon_toolbar_btn(
                "toggle_sidebar_list",
                "icons/side_panel_left.svg",
                if self.show_file_list { "收起文件列表" } else { "展开文件列表" },
                self.show_file_list,
                theme,
                cx,
                |this, _, _, cx| {
                    this.show_file_list = !this.show_file_list;
                    let collapsed = !this.show_file_list;
                    this.state_entity.update(cx, |s, cx| {
                        s.settings.layout.review_tree_collapsed = collapsed;
                        let _ = s.save_settings();
                        cx.notify();
                    });
                    cx.notify();
                },
            ))
            .child(design::dropdown_trigger(
                "review_task_picker",
                Some("icons/git_worktree.svg"),
                active_req_label,
                dirty_badge,
                true,
                "切换当前审阅的跨仓需求（或配置聚合规则）",
                theme,
                cx,
                |this, _, bounds, _, cx| this.open_task_menu(bounds, cx),
            ));

        if let Some(praxis) = self.bundle.as_ref().and_then(|b| b.praxis.as_ref()) {
            let p_lbl = format!("需求 · {}", praxis.status_label_zh);
            left_cluster = left_cluster.child(design::compact_action(
                "toggle_praxis_drawer",
                Some("icons/file.svg"),
                p_lbl,
                false,
                self.show_praxis_drawer,
                false,
                Some("展开 / 收起 Praxis 需求描述、约束、实施计划与关联工作树".into()),
                theme,
                cx,
                |this, _, _, cx| {
                    this.show_praxis_drawer = !this.show_praxis_drawer;
                    cx.notify();
                },
            ));
        }

        if self.is_loading_bundle || self.is_busy_op {
            left_cluster = left_cluster.child(design::busy_spinner(
                "review_busy_spin",
                theme.colors.accent.foreground,
                13.0,
            ));
        }

        let right_cluster = div()
            .flex_shrink_0()
            .flex()
            .items_center()
            .gap(px(4.0))
            .child(design::dropdown_trigger(
                "review_view_opts",
                Some("icons/list_groups.svg"),
                view_summary,
                self.use_difftastic.then(|| (SharedString::from("语义"), theme.colors.status.info)),
                false,
                "切换对比范围、文件分组、语义对比与过滤",
                theme,
                cx,
                |this, _, bounds, _, cx| this.open_view_options_menu(bounds, cx),
            ))
            .child(design::toolbar_divider(theme))
            .child(design::alert_pill_btn(
                "toggle_risk_audit",
                "icons/shield_alert.svg",
                risk_n,
                self.show_risk_audit,
                if self.risk_audit.as_ref().is_some_and(|r| r.critical_count > 0) {
                    theme.colors.status.danger
                } else {
                    theme.colors.status.warning
                },
                format!("AI 静态风险体检（{risk_n} 项）"),
                theme,
                cx,
                |this, _, _, cx| {
                    this.show_risk_audit = !this.show_risk_audit;
                    cx.notify();
                },
            ))
            .child(design::alert_pill_btn(
                "toggle_ann_bar",
                "icons/pin.svg",
                active_anns,
                self.show_annotations_bar,
                theme.colors.status.info,
                format!("跨仓行间批注总览（{active_anns} 条未关闭）"),
                theme,
                cx,
                |this, _, _, cx| {
                    this.show_annotations_bar = !this.show_annotations_bar;
                    cx.notify();
                },
            ))
            .child(design::toolbar_divider(theme))
            .child(design::dropdown_trigger(
                "review_ai_menu",
                Some("icons/copy.svg"),
                "AI 协同",
                None,
                false,
                "复制 AI 交接包、拍轮次快照、打开轮次时间线",
                theme,
                cx,
                |this, _, bounds, _, cx| this.open_ai_actions_menu(bounds, cx),
            ));

        let top_bar = div()
            .w_full()
            .h(px(36.0))
            .flex_shrink_0()
            .px_3()
            .border_b_1()
            .border_color(theme.colors.stroke.subtle)
            .bg(theme.colors.surface.chrome)
            .flex()
            .items_center()
            .justify_between()
            .gap_2()
            .child(left_cluster)
            .child(right_cluster);

        // 2. Resizable Left File Panel (Compact Directory Tree + Flat fallback) + Collapsible Human Commit Drawer.
        let query_lower = self.filter_input.read(cx).text().trim().to_lowercase();
        let sections = self.grouped_sections(&query_lower);
        let review_tree_w = self.state_entity.read(cx).settings.layout.review_tree_width;
        let review_collapsed = self
            .state_entity
            .read(cx)
            .settings
            .layout
            .review_tree_collapsed;
        self.show_file_list = !review_collapsed;

        let mut main_split = div().flex_1().min_h_0().flex();
        if self.show_file_list {
            let mut left_panel = div()
                .w(px(review_tree_w))
                .flex_shrink_0()
                .h_full()
                .bg(theme.colors.surface.canvas)
                .flex()
                .flex_col()
                .text_size(theme.ui_text(12.0));

            // Compact search bar + tree/flat toggle + expand/collapse + unreviewed filter.
            let any_dir_collapsed = !self.collapsed_dirs.is_empty();
            let mut search_row = div()
                .px_2()
                .pt_2()
                .pb_1()
                .flex()
                .items_center()
                .gap(px(3.0))
                .child(div().flex_1().min_w_0().child(self.filter_input.clone()))
                .child(design::icon_toolbar_btn(
                    "toggle_file_tree_mode",
                    if self.tree_view { "icons/list_tree.svg" } else { "icons/list_groups.svg" },
                    if self.tree_view {
                        if self.compact_empty_dirs {
                            "当前：树形目录（压缩空目录平展）· 点击切换平铺列表"
                        } else {
                            "当前：树形目录 · 点击切换平铺列表"
                        }
                    } else {
                        "当前：平铺列表 · 点击切换树形目录"
                    },
                    self.tree_view,
                    theme,
                    cx,
                    |this, _, _, cx| this.toggle_tree_view(cx),
                ));
            if self.tree_view {
                search_row = search_row.child(design::icon_toolbar_btn(
                    "toggle_expand_collapse_dirs",
                    if any_dir_collapsed { "icons/chevron_down.svg" } else { "icons/chevron_up.svg" },
                    if any_dir_collapsed { "展开全部目录" } else { "折叠全部目录" },
                    false,
                    theme,
                    cx,
                    move |this, _, _, cx| {
                        if any_dir_collapsed {
                            this.expand_all_dirs(cx);
                        } else {
                            this.collapse_all_dirs(cx);
                        }
                    },
                ));
            }
            search_row = search_row.child(design::icon_toolbar_btn(
                "quick_only_unreviewed",
                if self.only_unreviewed { "icons/eye_off.svg" } else { "icons/eye.svg" },
                if self.only_unreviewed { "当前仅看未审（点击显示全部）" } else { "仅显示未审阅文件" },
                self.only_unreviewed,
                theme,
                cx,
                |this, _, _, cx| {
                    this.only_unreviewed = !this.only_unreviewed;
                    cx.notify();
                },
            ));

            left_panel = left_panel.child(search_row);

            // Quiet borderless review progress strip.
            if let Some(ref bundle) = self.bundle {
                let pct = if bundle.total_files == 0 {
                    0.0
                } else {
                    (bundle.reviewed_files as f32 / bundle.total_files as f32).clamp(0.0, 1.0)
                };
                let fill_w = px((review_tree_w - 20.0).max(20.0) * pct);
                left_panel = left_panel.child(
                    div()
                        .px_2()
                        .pb_2()
                        .border_b_1()
                        .border_color(theme.colors.stroke.subtle)
                        .flex()
                        .flex_col()
                        .gap(px(5.0))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .justify_between()
                                .text_size(theme.ui_text(11.0))
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap(px(5.0))
                                        .child(
                                            div()
                                                .text_color(theme.colors.foreground.secondary)
                                                .child(format!("已审 {}/{}", bundle.reviewed_files, bundle.total_files)),
                                        )
                                        .child(
                                            div()
                                                .text_size(theme.ui_text(10.5))
                                                .text_color(if pct >= 0.999 {
                                                    theme.colors.status.success.foreground
                                                } else {
                                                    theme.colors.accent.foreground
                                                })
                                                .child(format!("{:.0}%", pct * 100.0)),
                                        ),
                                )
                                .child(design::diff_delta_text(
                                    bundle.total_insertions,
                                    bundle.total_deletions,
                                    theme,
                                )),
                        )
                        .child(
                            div()
                                .w_full()
                                .h(px(3.0))
                                .rounded(px(999.0))
                                .bg(theme.colors.surface.panel)
                                .child(
                                    div()
                                        .h_full()
                                        .w(fill_w)
                                        .rounded(px(999.0))
                                        .bg(design::progress_gradient(theme)),
                                ),
                        ),
                );
            }

            let mut left_scroll = div()
                .id("gitspace_review_list")
                .flex_1()
                .min_h_0()
                .overflow_y_scroll()
                .px_1()
                .py_1()
                .flex()
                .flex_col()
                .gap(px(1.5));

            if self.bundle.is_some() {
                for (g_idx, (group_label, files)) in sections.into_iter().enumerate() {
                    let collapsed = self.collapsed_groups.contains(&group_label);
                    let chevron = if collapsed {
                        "icons/chevron_right.svg"
                    } else {
                        "icons/chevron_down.svg"
                    };
                    let gk = group_label.clone();
                    let section_key = group_label.clone();
                    let rail_color = files
                        .first()
                        .map(|f| design::bucket_accent(f.bucket, theme))
                        .unwrap_or(theme.colors.accent.solid);
                    left_scroll = left_scroll.child(
                        div()
                            .id(SharedString::from(format!("grp_hdr_{g_idx}")))
                            .w_full()
                            .px_2()
                            .py(px(4.0))
                            .mt_1()
                            .rounded(px(6.0))
                            .hover_style(move |s| s.bg(theme.hover_overlay()))
                            .cursor_pointer()
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap_1()
                            .text_size(theme.ui_text(11.0))
                            .text_color(theme.colors.foreground.secondary)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                if !this.collapsed_groups.remove(&gk) {
                                    this.collapsed_groups.insert(gk.clone());
                                }
                                cx.notify();
                            }))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .flex()
                                    .items_center()
                                    .gap(px(5.0))
                                    .child(svg_icon(chevron, theme.colors.foreground.secondary, px(11.0)))
                                    .child(design::status_dot(rail_color, 6.0))
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .overflow_hidden()
                                            .whitespace_nowrap()
                                            .text_ellipsis()
                                            .font_weight(FontWeight::MEDIUM)
                                            .child(group_label),
                                    ),
                            )
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .text_size(theme.ui_text(10.5))
                                    .text_color(theme.colors.foreground.secondary)
                                    .child(format!("{}", files.len())),
                            ),
                    );

                    if !collapsed {
                        if self.tree_view {
                            let tree_rows = build_section_tree_rows(
                                &section_key,
                                &files,
                                self.compact_empty_dirs,
                                &self.collapsed_dirs,
                            );
                            for (r_idx, trow) in tree_rows.into_iter().enumerate() {
                                match trow {
                                    FileTreeRow::Dir {
                                        collapse_key,
                                        display_label,
                                        full_rel_path,
                                        abs_dir_path,
                                        depth,
                                        collapsed: dir_collapsed,
                                        file_count,
                                        reviewed_count,
                                        descendant_keys,
                                        ..
                                    } => {
                                        let mut guides = div()
                                            .flex()
                                            .items_stretch()
                                            .flex_shrink_0()
                                            .h(px(24.0));
                                        for _ in 0..depth.min(6) {
                                            guides = guides.child(
                                                div()
                                                    .w(px(12.0))
                                                    .h_full()
                                                    .flex_shrink_0()
                                                    .flex()
                                                    .justify_center()
                                                    .child(
                                                        div()
                                                            .w(px(1.0))
                                                            .h_full()
                                                            .bg(theme.colors.stroke.subtle.opacity(0.65)),
                                                    ),
                                            );
                                        }
                                        let ck_click = collapse_key.clone();
                                        let ck_ctx = collapse_key;
                                        let full_rel_ctx = full_rel_path.clone();
                                        let full_rel_tip = full_rel_path;
                                        let all_rev = file_count > 0 && reviewed_count == file_count;
                                        let folder_icon = "icons/folder.svg";
                                        let dir_chev = if dir_collapsed {
                                            "icons/chevron_right.svg"
                                        } else {
                                            "icons/chevron_down.svg"
                                        };
                                        let dir_row = div()
                                            .id(SharedString::from(format!("tdir_{g_idx}_{r_idx}")))
                                            .w_full()
                                            .h(px(24.0))
                                            .px(px(6.0))
                                            .rounded(px(5.0))
                                            .hover_style(move |s| s.bg(theme.hover_overlay()))
                                            .cursor_pointer()
                                            .flex()
                                            .items_center()
                                            .gap(px(4.0))
                                            .gitcomet_tooltip(theme, full_rel_tip.into())
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                if !this.collapsed_dirs.remove(&ck_click) {
                                                    this.collapsed_dirs.insert(ck_click.clone());
                                                }
                                                cx.notify();
                                            }))
                                            .on_mouse_down(
                                                MouseButton::Right,
                                                cx.listener(move |this, e: &MouseDownEvent, _, cx| {
                                                    cx.stop_propagation();
                                                    this.open_dir_context_menu(
                                                        ck_ctx.clone(),
                                                        full_rel_ctx.clone(),
                                                        abs_dir_path.clone(),
                                                        dir_collapsed,
                                                        all_rev,
                                                        descendant_keys.clone(),
                                                        e.position,
                                                        cx,
                                                    );
                                                }),
                                            )
                                            .child(guides)
                                            .child(svg_icon(
                                                dir_chev,
                                                theme.colors.foreground.secondary,
                                                px(10.0),
                                            ))
                                            .child(svg_icon(
                                                folder_icon,
                                                if dir_collapsed {
                                                    theme.colors.foreground.secondary
                                                } else {
                                                    theme.colors.accent.foreground.opacity(0.85)
                                                },
                                                px(13.0),
                                            ))
                                            .child(
                                                div()
                                                    .flex_1()
                                                    .min_w_0()
                                                    .overflow_hidden()
                                                    .whitespace_nowrap()
                                                    .text_ellipsis()
                                                    .text_size(theme.ui_text(11.5))
                                                    .when(depth == 0, |d| d.font_weight(FontWeight::MEDIUM))
                                                    .text_color(if all_rev {
                                                        theme.colors.foreground.secondary
                                                    } else {
                                                        theme.colors.foreground.primary
                                                    })
                                                    .child(display_label),
                                            )
                                            .child(
                                                div()
                                                    .flex_shrink_0()
                                                    .text_size(theme.ui_text(10.0))
                                                    .text_color(if all_rev {
                                                        theme.colors.status.success.foreground
                                                    } else {
                                                        theme.colors.foreground.secondary
                                                    })
                                                    .child(if all_rev {
                                                        format!("✓{file_count}")
                                                    } else {
                                                        format!("{file_count}")
                                                    }),
                                            );
                                        left_scroll = left_scroll.child(dir_row);
                                    }
                                    FileTreeRow::File {
                                        depth,
                                        file_name,
                                        item: file,
                                    } => {
                                        let is_selected = self.selected_key.as_ref()
                                            == Some(&(file.repo_id.clone(), file.rel_path.clone()));
                                        let status_letter = match file.status_code.as_str() {
                                            "?" | "A" => "A",
                                            "D" => "D",
                                            "R" => "R",
                                            _ => "M",
                                        };
                                        let st_colors = design::git_status_colors(&file.status_code, theme);
                                        let f_icon = file_icon_for_path(Path::new(&file.rel_path));
                                        let file_open = file.clone();
                                        let file_rev = file.clone();
                                        let file_ctx = file.clone();
                                        let editor_ctx = self.resolve_editor_for_file(&file.repo_id, cx);
                                        let tip: SharedString =
                                            format!("[{}] {}", file.repo_id, file.rel_path).into();

                                        let row_bg = if is_selected {
                                            theme.colors.accent.solid.opacity(if theme.is_dark { 0.18 } else { 0.12 })
                                        } else {
                                            theme.colors.surface.canvas.opacity(0.0)
                                        };

                                        let mut guides = div()
                                            .flex()
                                            .items_stretch()
                                            .flex_shrink_0()
                                            .h(px(26.0));
                                        for _ in 0..depth.min(6) {
                                            guides = guides.child(
                                                div()
                                                    .w(px(12.0))
                                                    .h_full()
                                                    .flex_shrink_0()
                                                    .flex()
                                                    .justify_center()
                                                    .child(
                                                        div()
                                                            .w(px(1.0))
                                                            .h_full()
                                                            .bg(theme.colors.stroke.subtle.opacity(0.65)),
                                                    ),
                                            );
                                        }

                                        let row = div()
                                            .id(SharedString::from(format!("tfile_{g_idx}_{r_idx}")))
                                            .w_full()
                                            .h(px(26.0))
                                            .px(px(5.0))
                                            .rounded(px(5.0))
                                            .bg(row_bg)
                                            .hover_style(move |s| {
                                                if is_selected {
                                                    s
                                                } else {
                                                    s.bg(theme.hover_overlay())
                                                }
                                            })
                                            .cursor_pointer()
                                            .flex()
                                            .items_center()
                                            .gap(px(4.0))
                                            .gitcomet_tooltip(theme, tip)
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                this.open_file(&file_open, cx);
                                            }))
                                            .on_mouse_down(
                                                MouseButton::Right,
                                                cx.listener(move |this, e: &MouseDownEvent, _, cx| {
                                                    cx.stop_propagation();
                                                    this.open_file_context_menu(
                                                        file_ctx.clone(),
                                                        e.position,
                                                        editor_ctx.clone(),
                                                        cx,
                                                    );
                                                }),
                                            )
                                            .child(
                                                div()
                                                    .w(px(2.5))
                                                    .h(px(16.0))
                                                    .flex_shrink_0()
                                                    .rounded(px(999.0))
                                                    .bg(if is_selected {
                                                        theme.colors.accent.solid
                                                    } else {
                                                        theme.colors.surface.canvas.opacity(0.0)
                                                    }),
                                            )
                                            .child(guides)
                                            .child(
                                                div()
                                                    .id(SharedString::from(format!("tfchk_{g_idx}_{r_idx}")))
                                                    .w(px(15.0))
                                                    .h(px(15.0))
                                                    .flex_shrink_0()
                                                    .rounded(px(4.0))
                                                    .hover_style(move |s| s.bg(theme.hover_overlay()))
                                                    .flex()
                                                    .items_center()
                                                    .justify_center()
                                                    .on_click(cx.listener(move |this, _, _, cx| {
                                                        cx.stop_propagation();
                                                        this.toggle_file_reviewed(&file_rev, cx);
                                                    }))
                                                    .child(if file.reviewed {
                                                        svg_icon(
                                                            "icons/circle_check.svg",
                                                            theme.colors.status.success.foreground,
                                                            px(12.5),
                                                        )
                                                        .into_any_element()
                                                    } else {
                                                        div()
                                                            .w(px(10.5))
                                                            .h(px(10.5))
                                                            .rounded(px(999.0))
                                                            .border_1()
                                                            .border_color(theme.colors.stroke.default)
                                                            .into_any_element()
                                                    }),
                                            )
                                            .child(svg_icon(
                                                f_icon,
                                                if is_selected {
                                                    theme.colors.foreground.emphasis
                                                } else {
                                                    theme.colors.foreground.secondary
                                                },
                                                px(13.5),
                                            ))
                                            .child(
                                                div()
                                                    .flex_1()
                                                    .min_w_0()
                                                    .overflow_hidden()
                                                    .whitespace_nowrap()
                                                    .text_ellipsis()
                                                    .text_size(theme.ui_text(12.0))
                                                    .when(is_selected, |d| d.font_weight(FontWeight::MEDIUM))
                                                    .text_color(if file.reviewed && !is_selected {
                                                        theme.colors.foreground.secondary
                                                    } else if is_selected {
                                                        theme.colors.foreground.emphasis
                                                    } else {
                                                        theme.colors.foreground.primary
                                                    })
                                                    .child(file_name),
                                            )
                                            .child(
                                                div()
                                                    .flex_shrink_0()
                                                    .flex()
                                                    .items_center()
                                                    .gap(px(3.5))
                                                    .when(file.open_annotations > 0, |d| {
                                                        d.child(
                                                            div()
                                                                .px(px(4.0))
                                                                .rounded(px(999.0))
                                                                .bg(theme.colors.status.info.background)
                                                                .text_size(theme.ui_text(9.5))
                                                                .text_color(theme.colors.status.info.foreground)
                                                                .child(format!("{}", file.open_annotations)),
                                                        )
                                                    })
                                                    .child(design::diff_delta_text(
                                                        file.insertions,
                                                        file.deletions,
                                                        theme,
                                                    ))
                                                    .when(file.staged, |d| {
                                                        d.child(design::status_dot(
                                                            theme.colors.status.success.foreground,
                                                            5.0,
                                                        ))
                                                    })
                                                    .child(
                                                        div()
                                                            .text_size(theme.ui_text(10.0))
                                                            .font_weight(FontWeight::SEMIBOLD)
                                                            .text_color(st_colors.foreground)
                                                            .child(status_letter),
                                                    ),
                                            );

                                        left_scroll = left_scroll.child(row);
                                    }
                                }
                            }
                        } else {
                            for (f_idx, file) in files.into_iter().enumerate() {
                                let is_selected = self.selected_key.as_ref()
                                    == Some(&(file.repo_id.clone(), file.rel_path.clone()));
                                let (parent_dir, file_name) = split_parent_and_name(&file.rel_path);
                                let status_letter = match file.status_code.as_str() {
                                    "?" | "A" => "A",
                                    "D" => "D",
                                    "R" => "R",
                                    _ => "M",
                                };
                                let st_colors = design::git_status_colors(&file.status_code, theme);
                                let f_icon = file_icon_for_path(Path::new(&file.rel_path));
                                let file_open = file.clone();
                                let file_rev = file.clone();
                                let file_ctx = file.clone();
                                let editor_ctx = self.resolve_editor_for_file(&file.repo_id, cx);

                                let ann_txt = if file.open_annotations > 0 {
                                    format!(" · {} 批注", file.open_annotations)
                                } else {
                                    String::new()
                                };

                                let row_bg = if is_selected {
                                    theme.colors.accent.solid.opacity(if theme.is_dark { 0.18 } else { 0.12 })
                                } else {
                                    theme.colors.surface.canvas.opacity(0.0)
                                };

                                let row = div()
                                    .id(SharedString::from(format!("frow_{g_idx}_{f_idx}")))
                                    .w_full()
                                    .px(px(6.0))
                                    .py(px(5.0))
                                    .rounded(px(6.0))
                                    .bg(row_bg)
                                    .hover_style(move |s| {
                                        if is_selected {
                                            s
                                        } else {
                                            s.bg(theme.hover_overlay())
                                        }
                                    })
                                    .cursor_pointer()
                                    .flex()
                                    .items_center()
                                    .gap(px(6.0))
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.open_file(&file_open, cx);
                                    }))
                                    .on_mouse_down(
                                        MouseButton::Right,
                                        cx.listener(move |this, e: &MouseDownEvent, _, cx| {
                                            cx.stop_propagation();
                                            this.open_file_context_menu(
                                                file_ctx.clone(),
                                                e.position,
                                                editor_ctx.clone(),
                                                cx,
                                            );
                                        }),
                                    )
                                    .child(
                                        div()
                                            .w(px(2.5))
                                            .h(px(24.0))
                                            .flex_shrink_0()
                                            .rounded(px(999.0))
                                            .bg(if is_selected {
                                                theme.colors.accent.solid
                                            } else {
                                                theme.colors.surface.canvas.opacity(0.0)
                                            }),
                                    )
                                    .child(
                                        div()
                                            .id(SharedString::from(format!("fchk_{g_idx}_{f_idx}")))
                                            .w(px(16.0))
                                            .h(px(16.0))
                                            .flex_shrink_0()
                                            .rounded(px(4.0))
                                            .hover_style(move |s| s.bg(theme.hover_overlay()))
                                            .flex()
                                            .items_center()
                                            .justify_center()
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                cx.stop_propagation();
                                                this.toggle_file_reviewed(&file_rev, cx);
                                            }))
                                            .child(if file.reviewed {
                                                svg_icon(
                                                    "icons/circle_check.svg",
                                                    theme.colors.status.success.foreground,
                                                    px(13.0),
                                                )
                                                .into_any_element()
                                            } else {
                                                div()
                                                    .w(px(11.0))
                                                    .h(px(11.0))
                                                    .rounded(px(999.0))
                                                    .border_1()
                                                    .border_color(theme.colors.stroke.default)
                                                    .into_any_element()
                                            }),
                                    )
                                    .child(svg_icon(
                                        f_icon,
                                        if is_selected {
                                            theme.colors.foreground.emphasis
                                        } else {
                                            theme.colors.foreground.secondary
                                        },
                                        px(14.0),
                                    ))
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .flex()
                                            .flex_col()
                                            .gap(px(1.5))
                                            .child(
                                                div()
                                                    .w_full()
                                                    .flex()
                                                    .items_center()
                                                    .justify_between()
                                                    .gap(px(4.0))
                                                    .child(
                                                        div()
                                                            .flex_1()
                                                            .min_w_0()
                                                            .overflow_hidden()
                                                            .whitespace_nowrap()
                                                            .text_ellipsis()
                                                            .text_size(theme.ui_text(12.0))
                                                            .when(is_selected, |d| d.font_weight(FontWeight::MEDIUM))
                                                            .text_color(if file.reviewed && !is_selected {
                                                                theme.colors.foreground.secondary
                                                            } else if is_selected {
                                                                theme.colors.foreground.emphasis
                                                            } else {
                                                                theme.colors.foreground.primary
                                                            })
                                                            .child(file_name.to_string()),
                                                    )
                                                    .child(
                                                        div()
                                                            .flex_shrink_0()
                                                            .flex()
                                                            .items_center()
                                                            .gap(px(4.0))
                                                            .child(design::diff_delta_text(
                                                                file.insertions,
                                                                file.deletions,
                                                                theme,
                                                            ))
                                                            .when(file.staged, |d| {
                                                                d.child(design::status_dot(
                                                                    theme.colors.status.success.foreground,
                                                                    5.0,
                                                                ))
                                                            })
                                                            .child(
                                                                div()
                                                                    .text_size(theme.ui_text(10.0))
                                                                    .font_weight(FontWeight::SEMIBOLD)
                                                                    .text_color(st_colors.foreground)
                                                                    .child(status_letter),
                                                            ),
                                                    ),
                                            )
                                            .child(
                                                div()
                                                    .w_full()
                                                    .min_w_0()
                                                    .overflow_hidden()
                                                    .whitespace_nowrap()
                                                    .text_ellipsis()
                                                    .text_size(theme.ui_text(10.5))
                                                    .text_color(theme.colors.foreground.secondary)
                                                    .child(format!("[{}] {}{ann_txt}", file.repo_id, parent_dir)),
                                            ),
                                    );

                                left_scroll = left_scroll.child(row);
                            }
                        }
                    }
                }
            } else if let Some(ref banner) = self.status_banner {
                left_scroll = left_scroll.child(
                    div()
                        .p_3()
                        .text_size(theme.ui_text(11.5))
                        .text_color(theme.colors.foreground.secondary)
                        .child(banner.clone()),
                );
            }

            left_panel = left_panel.child(left_scroll);

            // Clean Fork-style collapsible Human Commit Footer (zero button crowding when collapsed).
            let cur_repo_label = self
                .current_file()
                .map(|f| f.repo_id.clone())
                .unwrap_or_else(|| "-".to_string());
            let (staged_n, total_n) = self.staged_count_for_repo(&cur_repo_label);
            let mut commit_box = div()
                .border_t_1()
                .border_color(theme.colors.stroke.subtle)
                .bg(theme.colors.surface.chrome)
                .flex()
                .flex_col();

            commit_box = commit_box.child(
                div()
                    .id("toggle_commit_drawer_row")
                    .w_full()
                    .h(px(34.0))
                    .px_2()
                    .hover_style(move |s| s.bg(theme.hover_overlay()))
                    .cursor_pointer()
                    .flex()
                    .items_center()
                    .justify_between()
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.show_commit_drawer = !this.show_commit_drawer;
                        cx.notify();
                    }))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(5.0))
                            .child(svg_icon(
                                if self.show_commit_drawer {
                                    "icons/chevron_down.svg"
                                } else {
                                    "icons/chevron_right.svg"
                                },
                                theme.colors.foreground.secondary,
                                px(12.0),
                            ))
                            .child(svg_icon(
                                "icons/git_commit.svg",
                                theme.colors.accent.foreground,
                                px(13.0),
                            ))
                            .child(
                                div()
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_size(theme.ui_text(12.0))
                                    .text_color(theme.colors.foreground.primary)
                                    .child(format!("提交 · {cur_repo_label}")),
                            ),
                    )
                    .child(design::semantic_pill(
                        format!("暂存 {staged_n}/{total_n}"),
                        if staged_n > 0 {
                            theme.colors.status.success
                        } else {
                            theme.colors.status.info
                        },
                        theme,
                    )),
            );

            if self.show_commit_drawer {
                let mut drawer = div()
                    .px_2()
                    .pb_2()
                    .pt_1()
                    .flex()
                    .flex_col()
                    .gap(px(6.0));

                // Stage all / unstage all + conventional prefix chips inside drawer.
                let mut chip_row = div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_1();
                let mut prefixes = div().flex().items_center().gap(px(3.0));
                for (p_idx, (lbl, pfx)) in [
                    ("feat", "feat(mes): "),
                    ("fix", "fix(mes): "),
                    ("refactor", "refactor: "),
                ]
                .into_iter()
                .enumerate()
                {
                    prefixes = prefixes.child(design::compact_action(
                        format!("pfx_{p_idx}"),
                        None,
                        lbl,
                        false,
                        false,
                        false,
                        Some(format!("填入前缀 {pfx}").into()),
                        theme,
                        cx,
                        move |this, _, _, cx| {
                            this.commit_msg_input.update(cx, |inp, cx| {
                                let cur = inp.text().to_string();
                                if !cur.starts_with(pfx) {
                                    inp.set_text(format!("{pfx}{cur}"), cx);
                                }
                            });
                        },
                    ));
                }
                prefixes = prefixes.child(design::compact_action(
                    "ai_draft_commit_btn",
                    None,
                    "AI 生成",
                    false,
                    true,
                    false,
                    Some("结合 Praxis 需求与改动文件自动生成提交说明".into()),
                    theme,
                    cx,
                    |this, _, _, cx| this.fill_ai_commit_draft(cx),
                ));
                chip_row = chip_row.child(prefixes).child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(2.0))
                        .child(design::icon_toolbar_btn(
                            "readiness_check_btn",
                            "icons/shield_alert.svg",
                            "提交前就绪度体检",
                            self.show_readiness_drawer,
                            theme,
                            cx,
                            |this, _, _, cx| this.run_readiness_check(cx),
                        ))
                        .child(design::icon_toolbar_btn(
                            "stage_all_btn",
                            "icons/plus.svg",
                            format!("全部暂存 ({cur_repo_label})"),
                            false,
                            theme,
                            cx,
                            |this, _, _, cx| this.stage_or_unstage_all_async(false, cx),
                        ))
                        .child(design::icon_toolbar_btn(
                            "unstage_all_btn",
                            "icons/minus.svg",
                            format!("全部取消暂存 ({cur_repo_label})"),
                            false,
                            theme,
                            cx,
                            |this, _, _, cx| this.stage_or_unstage_all_async(true, cx),
                        )),
                );

                drawer = drawer
                    .child(chip_row)
                    .child(self.commit_msg_input.clone())
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap_2()
                            .child(design::compact_action(
                                "toggle_amend",
                                None,
                                if self.commit_amend { "追加提交 ✓" } else { "追加提交" },
                                false,
                                self.commit_amend,
                                false,
                                Some("追加修改上一次提交".into()),
                                theme,
                                cx,
                                |this, _, _, cx| {
                                    this.commit_amend = !this.commit_amend;
                                    cx.notify();
                                },
                            ))
                            .child(design::compact_action(
                                "exec_commit_btn",
                                Some("icons/git_commit.svg"),
                                format!("提交 {cur_repo_label}"),
                                true,
                                false,
                                false,
                                None,
                                theme,
                                cx,
                                |this, _, _, cx| this.run_manual_commit(cx),
                            )),
                    );

                if !self.recent_messages.is_empty() {
                    let mut rec_box = div()
                        .pt_1()
                        .border_t_1()
                        .border_color(theme.colors.stroke.subtle)
                        .flex()
                        .flex_col()
                        .gap(px(2.0))
                        .text_size(theme.ui_text(10.5))
                        .text_color(theme.colors.foreground.secondary);
                    for (r_idx, m) in self.recent_messages.iter().take(3).enumerate() {
                        let m_fill = m.clone();
                        let short: String = m.chars().take(34).collect();
                        rec_box = rec_box.child(
                            div()
                                .id(SharedString::from(format!("rec_msg_{r_idx}")))
                                .px_1()
                                .py(px(1.5))
                                .rounded(px(4.0))
                                .hover_style(move |s| s.bg(theme.hover_overlay()))
                                .cursor_pointer()
                                .overflow_hidden()
                                .whitespace_nowrap()
                                .text_ellipsis()
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    let txt = m_fill.clone();
                                    this.commit_msg_input.update(cx, |inp, cx| inp.set_text(txt, cx));
                                }))
                                .child(format!("↺ {short}")),
                        );
                    }
                    drawer = drawer.child(rec_box);
                }

                commit_box = commit_box.child(design::smooth_enter("commit_drawer_in", drawer));
            }
            left_panel = left_panel.child(commit_box);
            let dragging = self
                .pane_drag
                .is_some_and(|d| d.key == ReviewSplitKey::FileTree);
            main_split = main_split.child(left_panel).child(design::vertical_resize_splitter(
                "gs_review_tree_splitter",
                ReviewSplitKey::FileTree,
                200.0,
                560.0,
                300.0,
                dragging,
                theme,
                cx,
                |this, cx| this.state_entity.read(cx).settings.layout.review_tree_width,
                |this| &mut this.pane_drag,
                |this, w, cx| {
                    this.state_entity
                        .update(cx, |s, _| s.settings.layout.review_tree_width = w);
                    cx.notify();
                },
                |this, w, cx| {
                    this.state_entity.update(cx, |s, cx| {
                        s.settings.layout.review_tree_width = w;
                        let _ = s.save_settings();
                        cx.notify();
                    });
                },
            ));
        } else {
            let total_files = self.bundle.as_ref().map(|b| b.total_files);
            main_split = main_split.child(design::collapsed_pane_rail(
                "gs_review_expand_tree_rail",
                "icons/list_tree.svg",
                "展开改动文件树",
                total_files,
                theme,
                cx,
                |this, _, _, cx| {
                    this.show_file_list = true;
                    this.state_entity.update(cx, |s, cx| {
                        s.settings.layout.review_tree_collapsed = false;
                        let _ = s.save_settings();
                        cx.notify();
                    });
                    cx.notify();
                },
            ));
        }

        // 3. Right pane: Optional drawers + 1 ultra-slim contextual file ribbon + native DiffPane.
        let mut right_col = div().flex_1().min_w_0().h_full().flex().flex_col();

        // Praxis Requirement Context Drawer (spec, active constraints, plan steps, bound worktrees + local app picker).
        if self.show_praxis_drawer {
            if let Some(ref bundle) = self.bundle {
                if let Some(ref praxis) = bundle.praxis {
                    let bound_wts: Vec<(String, String, String, PathBuf, Option<String>)> = self
                        .state_entity
                        .read(cx)
                        .workspace_for_path(&workdir)
                        .and_then(|ws| ws.overview.active_tasks.iter().find(|t| t.req_id == bundle.req_id))
                        .map(|t| {
                            t.repos
                                .iter()
                                .map(|r| {
                                    (
                                        r.repo_id.clone(),
                                        r.repo_name.clone(),
                                        r.repo_kind.clone(),
                                        r.worktree_path.clone(),
                                        r.base_revision.as_ref().map(|s| s.chars().take(8).collect()),
                                    )
                                })
                                .collect()
                        })
                        .unwrap_or_default();

                    let mut hdr_left = div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .items_center()
                        .flex_wrap()
                        .gap(px(6.0))
                        .child(
                            div()
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(theme.colors.foreground.emphasis)
                                .child(format!("Praxis 需求 · {} {}", praxis.requirement_id, bundle.title)),
                        )
                        .child(design::semantic_pill(
                            praxis.status_label_zh.clone(),
                            theme.colors.status.info,
                            theme,
                        ));
                    if let Some(ref acc) = praxis.acceptance_label_zh {
                        hdr_left = hdr_left.child(design::semantic_pill(
                            acc.clone(),
                            theme.colors.status.warning,
                            theme,
                        ));
                    }
                    for dom in praxis.domains.iter().take(4) {
                        hdr_left = hdr_left.child(design::semantic_pill(
                            dom.clone(),
                            theme.colors.status.success,
                            theme,
                        ));
                    }

                    let mut pbox = div()
                        .w_full()
                        .px_3()
                        .py_2()
                        .border_b_1()
                        .border_color(theme.colors.stroke.subtle)
                        .bg(theme.colors.surface.raised)
                        .flex()
                        .flex_col()
                        .gap(px(6.0))
                        .text_size(theme.ui_text(11.5))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .justify_between()
                                .gap_2()
                                .child(hdr_left)
                                .child(design::icon_toolbar_btn(
                                    "close_praxis_drawer",
                                    "icons/generic_close.svg",
                                    "收起需求上下文",
                                    false,
                                    theme,
                                    cx,
                                    |this, _, _, cx| {
                                        this.show_praxis_drawer = false;
                                        cx.notify();
                                    },
                                )),
                        );

                    if !praxis.original_request.trim().is_empty() {
                        let req_short: String = praxis.original_request.trim().chars().take(240).collect();
                        pbox = pbox.child(
                            div()
                                .text_color(theme.colors.foreground.secondary)
                                .child(format!("原始需求：{req_short}")),
                        );
                    }

                    if !praxis.active_constraints.is_empty() {
                        let mut c_list = div()
                            .px_2()
                            .py(px(5.0))
                            .rounded(px(6.0))
                            .bg(theme.colors.status.warning.background.opacity(0.65))
                            .border_1()
                            .border_color(theme.colors.status.warning.border.opacity(0.45))
                            .flex()
                            .flex_col()
                            .gap(px(2.0))
                            .text_color(theme.colors.status.warning.foreground);
                        for c in praxis.active_constraints.iter().take(4) {
                            c_list = c_list.child(format!("约束：{c}"));
                        }
                        pbox = pbox.child(c_list);
                    }

                    if !praxis.plan_steps.is_empty() {
                        let steps_preview = praxis
                            .plan_steps
                            .iter()
                            .take(4)
                            .enumerate()
                            .map(|(i, s)| format!("{}. {}", i + 1, s.chars().take(44).collect::<String>()))
                            .collect::<Vec<_>>()
                            .join("  ·  ");
                        pbox = pbox.child(
                            div()
                                .text_size(theme.ui_text(11.0))
                                .text_color(theme.colors.foreground.secondary)
                                .child(format!("实施计划：{steps_preview}")),
                        );
                    }

                    if !bound_wts.is_empty() {
                        let mut wt_row = div().flex().items_center().flex_wrap().gap(px(6.0));
                        for (w_idx, (rid, rname, rkind, wpath, base_short)) in bound_wts.into_iter().enumerate() {
                            let label = match base_short {
                                Some(b) => format!("{rname} ({rid} · 基准 {b})"),
                                None => format!("{rname} ({rid})"),
                            };
                            wt_row = wt_row.child(design::dropdown_trigger(
                                format!("praxis_wt_open_{w_idx}"),
                                Some("icons/open_external.svg"),
                                label,
                                None,
                                false,
                                "选择本机软件打开此关联工作树目录",
                                theme,
                                cx,
                                move |this, _, bounds, _, cx| {
                                    this.open_worktree_app_menu(
                                        wpath.clone(),
                                        rkind.clone(),
                                        bounds,
                                        cx,
                                    );
                                },
                            ));
                        }
                        pbox = pbox.child(wt_row);
                    }

                    right_col = right_col.child(design::smooth_enter("gs_praxis_drawer_in", pbox));
                }
            }
        }

        // Pre-commit Signoff Readiness Drawer.
        if self.show_readiness_drawer {
            if let Some(ref rd) = self.readiness_report {
                let status_colors = if rd.ready_to_commit {
                    theme.colors.status.success
                } else {
                    theme.colors.status.danger
                };
                let mut rd_box = div()
                    .w_full()
                    .px_3()
                    .py_2()
                    .border_b_1()
                    .border_color(theme.colors.stroke.subtle)
                    .bg(theme.colors.surface.raised)
                    .flex()
                    .flex_col()
                    .gap(px(5.0))
                    .text_size(theme.ui_text(11.5))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap_2()
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap_2()
                                    .child(design::semantic_pill(
                                        if rd.ready_to_commit { "体检通过 · 可人工提交" } else { "存在阻断项 · 暂缓提交" },
                                        status_colors,
                                        theme,
                                    ))
                                    .child(
                                        div()
                                            .text_color(theme.colors.foreground.secondary)
                                            .child(format!(
                                                "{} 阻断 / {} 提醒 · {} 子仓",
                                                rd.blockers.len(),
                                                rd.warnings.len(),
                                                rd.repos.len()
                                            )),
                                    ),
                            )
                            .child(design::icon_toolbar_btn(
                                "close_readiness_drawer",
                                "icons/generic_close.svg",
                                "收起体检报告",
                                false,
                                theme,
                                cx,
                                |this, _, _, cx| {
                                    this.show_readiness_drawer = false;
                                    cx.notify();
                                },
                            )),
                    );
                for b in rd.blockers.iter().take(4) {
                    rd_box = rd_box.child(
                        div()
                            .text_color(theme.colors.status.danger.foreground)
                            .child(format!("• [阻断] {b}")),
                    );
                }
                for w in rd.warnings.iter().take(4) {
                    rd_box = rd_box.child(
                        div()
                            .text_color(theme.colors.status.warning.foreground)
                            .child(format!("• [提醒] {w}")),
                    );
                }
                right_col = right_col.child(design::smooth_enter("gs_readiness_in", rd_box));
            }
        }

        if self.show_risk_audit {
            if let Some(ref audit) = self.risk_audit {
                let mut rbar = div()
                    .w_full()
                    .px_3()
                    .py_2()
                    .border_b_1()
                    .border_color(theme.colors.stroke.subtle)
                    .bg(theme.colors.surface.raised)
                    .flex()
                    .flex_col()
                    .gap(px(6.0))
                    .text_size(theme.ui_text(11.5))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .child(
                                div()
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(theme.colors.foreground.emphasis)
                                    .child(format!(
                                        "AI 风险体检 · {} 严重 / {} 警告 / {} 提示",
                                        audit.critical_count, audit.warning_count, audit.info_count
                                    )),
                            )
                            .child(design::icon_toolbar_btn(
                                "close_risk_bar",
                                "icons/generic_close.svg",
                                "收起风险体检",
                                false,
                                theme,
                                cx,
                                |this, _, _, cx| {
                                    this.show_risk_audit = false;
                                    cx.notify();
                                },
                            )),
                    );
                if audit.findings.is_empty() {
                    rbar = rbar.child(
                        div()
                            .text_color(theme.colors.foreground.secondary)
                            .child("未发现高危静态风险项。"),
                    );
                } else {
                    let mut pills = div().flex().flex_wrap().gap(px(5.0));
                    for (rf_idx, f) in audit.findings.iter().take(12).enumerate() {
                        let rid = f.repo_id.clone();
                        let fp = f.file_path.clone();
                        let ln = f.line;
                        let short = f.file_path.rsplit('/').next().unwrap_or(&f.file_path);
                        let lbl = if f.file_path.is_empty() {
                            format!("{} {}", f.level.badge_zh(), f.title)
                        } else {
                            format!("{}:L{} {}", short, f.line, f.title)
                        };
                        let is_crit = f.level == gitspace_review::RiskLevel::Critical;
                        pills = pills.child(design::compact_action(
                            format!("rf_jump_{rf_idx}"),
                            None,
                            lbl,
                            false,
                            false,
                            is_crit,
                            Some("点击跳转到风险代码行".into()),
                            theme,
                            cx,
                            move |this, _, _, cx| {
                                if !fp.is_empty() {
                                    this.jump_to_file_line(&rid, &fp, ln, cx);
                                }
                            },
                        ));
                    }
                    rbar = rbar.child(pills);
                }
                right_col = right_col.child(design::smooth_enter("gs_risk_strip_enter", rbar));
            }
        }

        if self.show_annotations_bar {
            let db_path = self.state_entity.read(cx).db_path.clone();
            let active_list: Vec<ReviewAnnotation> = self
                .task_annotations
                .iter()
                .filter(|a| a.status != AnnotationStatus::Resolved)
                .cloned()
                .collect();
            let mut abar = div()
                .w_full()
                .px_3()
                .py_2()
                .border_b_1()
                .border_color(theme.colors.stroke.subtle)
                .bg(theme.colors.surface.raised)
                .flex()
                .flex_col()
                .gap(px(5.0))
                .text_size(theme.ui_text(11.5))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .child(
                            div()
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(theme.colors.foreground.emphasis)
                                .child(format!("跨仓行间批注（{} 条未关闭）", active_list.len())),
                        )
                        .child(design::icon_toolbar_btn(
                            "close_ann_bar",
                            "icons/generic_close.svg",
                            "收起批注总览",
                            false,
                            theme,
                            cx,
                            |this, _, _, cx| {
                                this.show_annotations_bar = false;
                                cx.notify();
                            },
                        )),
                );
            if active_list.is_empty() {
                abar = abar.child(
                    div()
                        .text_color(theme.colors.foreground.secondary)
                        .child("暂无未关闭批注。在右侧 Diff 点击任意行号槽或选中代码行即可写批注。"),
                );
            } else {
                for (a_idx, ann) in active_list.into_iter().take(8).enumerate() {
                    let rid = ann.repo_id.clone();
                    let fp = ann.file_path.clone();
                    let ln = ann.line_start;
                    let aid_res = ann.id.clone();
                    let aid_re = ann.id.clone();
                    let db_res = db_path.clone();
                    let db_re = db_path.clone();
                    let st_colors = match ann.status {
                        AnnotationStatus::Addressed => theme.colors.status.success,
                        _ => theme.colors.status.warning,
                    };
                    let st_tag = match ann.status {
                        AnnotationStatus::Addressed => "AI已改",
                        _ => "待改",
                    };
                    let note = ann
                        .addressed_note
                        .as_deref()
                        .map(|n| format!(" → AI: {n}"))
                        .unwrap_or_default();
                    abar = abar.child(
                        div()
                            .id(SharedString::from(format!("ann_item_{a_idx}")))
                            .px_2()
                            .py(px(4.0))
                            .rounded(px(6.0))
                            .hover_style(move |s| s.bg(theme.hover_overlay()))
                            .cursor_pointer()
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap_2()
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.jump_to_file_line(&rid, &fp, ln, cx);
                            }))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .flex()
                                    .items_center()
                                    .gap(px(6.0))
                                    .child(design::semantic_pill(st_tag, st_colors, theme))
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .overflow_hidden()
                                            .whitespace_nowrap()
                                            .text_ellipsis()
                                            .child(format!(
                                                "{}:L{} — {}{note}",
                                                ann.file_path.rsplit('/').next().unwrap_or(&ann.file_path),
                                                ann.line_start,
                                                ann.body
                                            )),
                                    ),
                            )
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .flex()
                                    .items_center()
                                    .gap(px(4.0))
                                    .child(design::compact_action(
                                        format!("ar_{a_idx}"),
                                        Some("icons/check.svg"),
                                        "通过",
                                        false,
                                        true,
                                        false,
                                        None,
                                        theme,
                                        cx,
                                        move |this, _, _, cx| {
                                            cx.stop_propagation();
                                            if let Ok(st) = ReviewStore::open(&db_res) {
                                                let _ = st.set_annotation_status(&aid_res, AnnotationStatus::Resolved);
                                            }
                                            GITSPACE_SIGNAL.bump();
                                            this.reload_bundle(cx);
                                        },
                                    ))
                                    .child(design::icon_toolbar_btn(
                                        format!("ao_{a_idx}"),
                                        "icons/undo.svg",
                                        "打回重改",
                                        false,
                                        theme,
                                        cx,
                                        move |this, _, _, cx| {
                                            cx.stop_propagation();
                                            if let Ok(st) = ReviewStore::open(&db_re) {
                                                let _ = st.set_annotation_status(&aid_re, AnnotationStatus::Open);
                                            }
                                            GITSPACE_SIGNAL.bump();
                                            this.reload_bundle(cx);
                                        },
                                    )),
                            ),
                    );
                }
            }
            right_col = right_col.child(design::smooth_enter("gs_ann_strip_enter", abar));
        }

        // Ultra-slim 30px contextual metadata ribbon (NO duplicate filename, NO 7-button strip!).
        let _ = external_editor;
        if let Some(cur) = self.current_file().cloned() {
            let abs_path = Path::new(&cur.worktree_path).join(&cur.rel_path);
            let resolved_editor = self.resolve_editor_for_file(&cur.repo_id, cx);
            let editor_open = resolved_editor.clone();
            let editor_menu = resolved_editor;
            let cur_for_menu = cur.clone();
            let cur_for_discard = cur.clone();
            let is_discard_armed =
                self.armed_discard_key.as_ref() == Some(&(cur.repo_id.clone(), cur.rel_path.clone()));

            let mut left_meta = div()
                .flex_1()
                .min_w_0()
                .flex()
                .items_center()
                .gap(px(6.0))
                .child(design::semantic_pill(
                    cur.repo_id.clone(),
                    theme.colors.status.info,
                    theme,
                ));

            if cur.staged {
                left_meta = left_meta.child(design::semantic_pill(
                    if cur.unstaged { "部分暂存" } else { "已暂存" },
                    theme.colors.status.success,
                    theme,
                ));
            }
            for reason in cur.risk_reasons.iter().take(2) {
                left_meta = left_meta.child(design::semantic_pill(
                    reason.clone(),
                    theme.colors.status.warning,
                    theme,
                ));
            }
            if !cur.symbols.is_empty() {
                left_meta = left_meta.child(design::dropdown_trigger(
                    "cur_symbols_picker",
                    Some("icons/code.svg"),
                    format!("符号 ({})", cur.symbols.len()),
                    None,
                    false,
                    "快速跳转到本次变更的函数/类定义",
                    theme,
                    cx,
                    |this, _, bounds, _, cx| this.open_symbols_menu(bounds, cx),
                ));
            }

            let mut right_meta = div().flex_shrink_0().flex().items_center().gap(px(4.0));
            if is_discard_armed {
                right_meta = right_meta
                    .child(design::compact_action(
                        "confirm_discard_btn",
                        Some("icons/undo.svg"),
                        "确认撤销改动",
                        false,
                        false,
                        true,
                        None,
                        theme,
                        cx,
                        move |this, _, _, cx| this.arm_or_discard_file(cur_for_discard.clone(), cx),
                    ))
                    .child(design::icon_toolbar_btn(
                        "cancel_discard_btn",
                        "icons/generic_close.svg",
                        "取消撤销",
                        false,
                        theme,
                        cx,
                        |this, _, _, cx| {
                            this.armed_discard_key = None;
                            cx.notify();
                        },
                    ));
            }
            right_meta = right_meta
                .child(design::icon_toolbar_btn(
                    "act_open_ide",
                    "icons/open_external.svg",
                    format!("在 {editor_open} 中打开"),
                    false,
                    theme,
                    cx,
                    move |_, _, _, _| {
                        let _ = open_in_external_app(&editor_open, &abs_path);
                    },
                ))
                .child(design::icon_menu_btn(
                    "act_file_more",
                    "icons/more_vertical.svg",
                    "更多文件操作（全文 / 历史 / 访达 / 暂存 / 撤销）",
                    theme,
                    cx,
                    move |this, _, bounds, _, cx| {
                        this.open_file_context_menu(
                            cur_for_menu.clone(),
                            design::anchor_below(bounds),
                            editor_menu.clone(),
                            cx,
                        );
                    },
                ));

            let context_ribbon = div()
                .w_full()
                .h(px(30.0))
                .flex_shrink_0()
                .px_3()
                .border_b_1()
                .border_color(theme.colors.stroke.subtle)
                .bg(theme.colors.surface.canvas)
                .flex()
                .items_center()
                .justify_between()
                .gap_2()
                .child(left_meta)
                .child(right_meta);

            right_col = right_col.child(context_ribbon);

            if self.show_file_history {
                let mut hist_bar = div()
                    .w_full()
                    .px_3()
                    .py(px(5.0))
                    .border_b_1()
                    .border_color(theme.colors.stroke.subtle)
                    .bg(theme.colors.surface.raised)
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .text_size(theme.ui_text(11.0));
                let mut chips = div().flex_1().flex().flex_wrap().items_center().gap(px(5.0));
                if self.file_history.is_empty() {
                    chips = chips.child(
                        div()
                            .text_color(theme.colors.foreground.secondary)
                            .child("暂无历史提交（新文件）"),
                    );
                } else {
                    for (h_idx, h) in self.file_history.iter().take(6).enumerate() {
                        let oid = h.oid.clone();
                        let short = h.short_oid.clone();
                        let subj: String = h.subject.chars().take(20).collect();
                        chips = chips.child(design::compact_action(
                            format!("fh_{h_idx}"),
                            None,
                            format!("{} {} ({})", h.short_oid, subj, h.date),
                            false,
                            false,
                            false,
                            Some("点击打开此次提交的独立 Diff 窗口".into()),
                            theme,
                            cx,
                            move |this, _, _, cx| {
                                this.open_history_commit_diff(oid.clone(), short.clone(), cx);
                            },
                        ));
                    }
                }
                hist_bar = hist_bar.child(chips).child(design::icon_toolbar_btn(
                    "close_file_hist",
                    "icons/generic_close.svg",
                    "收起文件历史",
                    false,
                    theme,
                    cx,
                    |this, _, _, cx| {
                        this.show_file_history = false;
                        cx.notify();
                    },
                ));
                right_col = right_col.child(design::smooth_enter("file_hist_in", hist_bar));
            }
        }

        if let Some(pane) = &self.diff_pane {
            right_col = right_col.child(div().flex_1().min_h_0().size_full().child(pane.view()));

            // Selected-line commit attribution strip (author · time · short SHA · summary)
            let mut blame_strip = div()
                .id("review_selected_line_blame_bar")
                .w_full()
                .h(px(26.0))
                .flex_shrink_0()
                .px_3()
                .border_t_1()
                .border_color(theme.colors.stroke.subtle)
                .bg(theme.colors.surface.raised)
                .flex()
                .items_center()
                .gap(px(8.0))
                .text_size(theme.ui_text(11.5))
                .overflow_hidden();

            if let Some(range) = self.selected_range {
                let line_tag = if range.start == range.end {
                    format!("L{}", range.start)
                } else {
                    format!("L{}-L{}", range.start, range.end)
                };
                let side_tag = if range.side == DiffLineSide::Old { "旧版" } else { "新版" };
                blame_strip = blame_strip
                    .child(design::semantic_pill(line_tag, theme.colors.status.info, theme))
                    .child(
                        div()
                            .flex_shrink_0()
                            .text_size(theme.ui_text(10.5))
                            .text_color(theme.colors.foreground.secondary)
                            .child(side_tag),
                    );
                if self.blame_loading {
                    blame_strip = blame_strip.child(
                        div()
                            .text_color(theme.colors.foreground.secondary)
                            .child("正在读取选中行的提交人、提交时间与提交信息…"),
                    );
                } else if let Some(ref info) = self.selected_line_blame {
                    if info.uncommitted {
                        blame_strip = blame_strip
                            .child(design::semantic_pill("未提交改动", theme.colors.status.warning, theme))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .text_color(theme.colors.foreground.secondary)
                                    .child("该行属于当前工作树尚未提交的本地修改"),
                            );
                    } else {
                        let sha_full = info.commit_id.clone();
                        let sha_short = info.short_oid.clone();
                        blame_strip = blame_strip
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(theme.colors.foreground.primary)
                                    .child(info.author.clone()),
                            )
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .text_color(theme.colors.foreground.secondary)
                                    .child(format!("{} · {}", info.relative_time, info.date)),
                            )
                            .child(
                                div()
                                    .id("review_blame_sha_copy")
                                    .flex_shrink_0()
                                    .px(px(5.0))
                                    .py(px(1.0))
                                    .rounded(px(4.0))
                                    .bg(theme.colors.surface.canvas)
                                    .border_1()
                                    .border_color(theme.colors.stroke.subtle)
                                    .text_size(theme.ui_text(10.5))
                                    .text_color(theme.colors.accent.solid)
                                    .cursor_pointer()
                                    .hover_style(move |s| s.bg(theme.colors.interaction.hover_background))
                                    .child(sha_short)
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        cx.write_to_clipboard(ClipboardItem::new_string(sha_full.clone()));
                                        let _ = this.context.window.notify(
                                            format!("已复制提交哈希：{}", &sha_full[..sha_full.len().min(10)]),
                                            cx,
                                        );
                                    })),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .text_color(theme.colors.foreground.primary)
                                    .child(info.summary.clone()),
                            );
                    }
                } else {
                    blame_strip = blame_strip.child(
                        div()
                            .text_color(theme.colors.foreground.secondary)
                            .child("未提交新文件或暂无该行提交归属"),
                    );
                }
            } else {
                blame_strip = blame_strip
                    .child(svg_icon("icons/git_commit.svg", theme.colors.foreground.disabled, px(12.0)))
                    .child(
                        div()
                            .text_color(theme.colors.foreground.secondary)
                            .child("点击任意代码行可查看提交人、提交时间与提交信息（点击行号槽添加批注）"),
                    );
            }
            right_col = right_col.child(blame_strip);
        } else {
            right_col = right_col.child(
                div()
                    .flex_1()
                    .flex()
                    .flex_col()
                    .items_center()
                    .justify_center()
                    .gap_2()
                    .text_color(theme.colors.foreground.secondary)
                    .child(svg_icon("icons/diff_split.svg", theme.colors.foreground.disabled, px(28.0)))
                    .child("从左侧选择文件开始审阅（右键文件行可快速操作）"),
            );
        }

        main_split = main_split.child(right_col);

        div()
            .size_full()
            .flex()
            .flex_col()
            .bg(theme.colors.surface.canvas)
            .text_color(theme.colors.foreground.primary)
            .child(top_bar)
            .child(main_split)
    }
}

fn split_parent_and_name(rel_path: &str) -> (&str, &str) {
    match rel_path.rsplit_once('/') {
        Some((parent, name)) => (parent, name),
        None => (".", rel_path),
    }
}

fn load_old_and_new_text(
    file: &ReviewFileItem,
    scope: ReviewScope,
    base_revision: Option<&str>,
    template_branch: Option<&str>,
) -> (Arc<str>, Arc<str>) {
    let wt = Path::new(&file.worktree_path);
    if scope == ReviewScope::StagedOnly {
        let old = run_git(wt, &["show", &format!("HEAD:{}", file.rel_path)]).unwrap_or_default();
        let new = run_git(wt, &["show", &format!(":{}", file.rel_path)]).unwrap_or_default();
        return (Arc::from(old), Arc::from(new));
    }

    let base_ref = match scope {
        ReviewScope::WorkingTree | ReviewScope::StagedOnly => "HEAD".to_string(),
        ReviewScope::NetAgainstTemplate => {
            if let Some(rev) = base_revision.filter(|s| !s.trim().is_empty()) {
                if run_git_status_ok(wt, &["rev-parse", "--verify", "--quiet", rev]) {
                    rev.trim().to_string()
                } else if let Some(tpl) = template_branch {
                    if run_git_status_ok(wt, &["rev-parse", "--verify", "--quiet", tpl]) {
                        run_git(wt, &["merge-base", tpl, "HEAD"])
                            .map(|s| s.trim().to_string())
                            .unwrap_or_else(|_| "HEAD".to_string())
                    } else {
                        "HEAD".to_string()
                    }
                } else {
                    "HEAD".to_string()
                }
            } else if let Some(tpl) = template_branch {
                if run_git_status_ok(wt, &["rev-parse", "--verify", "--quiet", tpl]) {
                    run_git(wt, &["merge-base", tpl, "HEAD"])
                        .map(|s| s.trim().to_string())
                        .unwrap_or_else(|_| "HEAD".to_string())
                } else {
                    "HEAD".to_string()
                }
            } else {
                "HEAD".to_string()
            }
        }
    };

    let old = if file.status_code == "?" {
        String::new()
    } else {
        let spec = format!("{base_ref}:{}", file.rel_path);
        run_git(wt, &["show", &spec]).unwrap_or_default()
    };

    let abs = wt.join(&file.rel_path);
    let new = std::fs::read_to_string(&abs).unwrap_or_default();
    (Arc::from(old), Arc::from(new))
}
