//! Shared GPUI global state for GitSpace workspace aggregation, persistent settings,
//! review progress, and AI turns.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, OnceLock};

static INITIAL_ACTIVE_WORKSPACE: OnceLock<PathBuf> = OnceLock::new();
static INITIAL_EXTRA_WORKSPACES: OnceLock<std::sync::Mutex<Vec<PathBuf>>> = OnceLock::new();

/// Record the initial aggregate workspace directory passed on CLI launch (safe, zero `unsafe`).
pub fn set_initial_active_workspace(root: PathBuf) {
    let _ = INITIAL_ACTIVE_WORKSPACE.set(root);
}

/// Queue additional aggregate workspace anchor paths passed via CLI to open as side-by-side tabs.
pub fn queue_initial_extra_workspace_anchor(anchor_repo: PathBuf) {
    let lock = INITIAL_EXTRA_WORKSPACES.get_or_init(|| std::sync::Mutex::new(Vec::new()));
    if let Ok(mut guard) = lock.lock() {
        guard.push(anchor_repo);
    }
}

/// Drain any queued extra workspace anchors once the main window is attached.
pub fn take_initial_extra_workspace_anchors() -> Vec<PathBuf> {
    let Some(lock) = INITIAL_EXTRA_WORKSPACES.get() else {
        return Vec::new();
    };
    lock.lock()
        .map(|mut g| std::mem::take(&mut *g))
        .unwrap_or_default()
}

use gitcomet_extension_api::{
    HostNotifier, HostedAction, HostedMenuItem, Slot, SlotSignal, ViewTarget, WindowHost,
};
use gitcomet_ui_kit::backdrop::{
    WindowBackdropConfig, WindowBackdropFit, WindowBackdropFrost, WindowBackdropSource,
    set_window_backdrop,
};
use gitcomet_ui_kit::gpui::{App, AppContext, AsyncApp, Entity, Global, PathPromptOptions};
use gitspace_codegraph::{CodeGraphStore, IndexStats, default_codegraph_db_path};
use gitspace_mcp::default_db_path;
use gitspace_review::{AnnotationStatus, ReviewStore};
use gitspace_workspace::{
    BackdropFit, BackdropFrost, CommandRunTarget, CompoundCommandGroup, GitSpaceSettings,
    HygieneReport, LocalApp, WorkspaceConfig, WorkspaceOverview, app_display_name,
    audit_workspace_hygiene_from_overview, discover_local_apps, discover_workspaces,
    open_path_with_app, run_command_in_external_terminal, scan_workspace_with_rules,
};

/// Bumped whenever workspace overview, settings, branch filters, annotations, or turns change.
pub static GITSPACE_SIGNAL: LazyLock<SlotSignal> = LazyLock::new(SlotSignal::default);

/// Cached runtime snapshot for one loaded multi-repo workspace.
#[derive(Clone)]
pub struct CachedWorkspace {
    pub config: WorkspaceConfig,
    pub overview: WorkspaceOverview,
    pub hygiene: Option<HygieneReport>,
}

/// Lightweight descriptor for sibling workspaces discovered under configured root dirs.
#[derive(Clone, Debug)]
pub struct KnownWorkspaceEntry {
    pub id: String,
    pub name: String,
    pub root_dir: PathBuf,
    pub repo_count: usize,
}

/// Shared GPUI model observed by all GitSpace views, sidebar providers, and status items.
pub struct GitSpaceState {
    pub db_path: PathBuf,
    pub settings: GitSpaceSettings,
    /// Active aggregate root override when launched directly on an aggregate folder like `haomei`.
    pub explicit_workspace_root: Option<PathBuf>,
    /// Loaded workspaces keyed by canonical root directory.
    pub workspaces: BTreeMap<PathBuf, CachedWorkspace>,
    /// Workspace roots currently scanning on a background thread (dedupes concurrent scans).
    pub loading_roots: HashSet<PathBuf>,
    /// Sibling workspaces discovered from configured workspace roots.
    pub known_workspaces: Vec<KnownWorkspaceEntry>,
    /// Selected REQ ID per workspace ID.
    pub selected_req: HashMap<String, String>,
    /// Cached open annotation counts by `(workspace_id, req_id)`.
    pub open_annotation_counts: HashMap<(String, String), usize>,
    /// Cached CodeGraph index stats keyed by `workspace_id`.
    pub codegraph_stats: HashMap<String, IndexStats>,
    /// Workspace IDs currently running a background CodeGraph index job.
    pub codegraph_indexing: HashSet<String>,
    /// Installed macOS desktop apps discovered once for editor selection & "Open With" menus.
    pub installed_apps: Vec<LocalApp>,
    /// Last status / action message shown to the user.
    pub last_message: Option<String>,
    /// Optional target view to navigate to once an async workspace switch activates the target repo tab.
    pub pending_view_after_switch: Option<(PathBuf, ViewTarget)>,
    /// One-shot flag telling `AiWorkspaceView` to open its inline "新建需求" drawer.
    pub pending_open_new_req: bool,
    /// One-shot target tab for `AiWorkspaceView` (`"workflow"`, `"knowledge"`, `"codegraph"`, `"plugins"`).
    pub pending_workspace_tab: Option<&'static str>,
    /// Active debounced FSEvents watcher for the current aggregate workspace (zero idle CPU).
    pub active_watcher: Option<crate::watcher::WorkspaceWatcherHandle>,
    /// Host notifiers for opened windows so background updates wake Sidebar/Status slots with zero idle polling.
    pub notifiers: Vec<HostNotifier>,
}

impl Default for GitSpaceState {
    fn default() -> Self {
        let db_path = std::env::var("GITSPACE_DB_PATH")
            .map(PathBuf::from)
            .unwrap_or_else(|_| default_db_path());
        let settings = GitSpaceSettings::load_default();
        if !settings.git_binary.trim().is_empty() {
            gitspace_workspace::git_cmd::set_git_binary_override(Some(settings.git_binary.trim()));
        }
        let explicit_workspace_root = INITIAL_ACTIVE_WORKSPACE
            .get()
            .cloned()
            .or_else(|| {
                std::env::var("GITSPACE_ACTIVE_WORKSPACE")
                    .ok()
                    .filter(|s| !s.trim().is_empty())
                    .map(PathBuf::from)
            })
            .map(|p| std::fs::canonicalize(&p).unwrap_or(p));
        let installed_apps = discover_local_apps();
        let mut state = Self {
            db_path,
            settings,
            explicit_workspace_root,
            workspaces: BTreeMap::new(),
            loading_roots: HashSet::new(),
            known_workspaces: Vec::new(),
            selected_req: HashMap::new(),
            open_annotation_counts: HashMap::new(),
            codegraph_stats: HashMap::new(),
            codegraph_indexing: HashSet::new(),
            installed_apps,
            last_message: None,
            pending_view_after_switch: None,
            pending_open_new_req: false,
            pending_workspace_tab: None,
            active_watcher: None,
            notifiers: Vec::new(),
        };
        state.refresh_known_workspaces();
        state.sync_runtime_host_prefs();
        state
    }
}

/// Register an aggregate workspace's anchor repository path with the host tab bar so it renders
/// as a first-class Workspace Root Tab (e.g. `haomei · 5仓`) instead of a single child repo.
pub fn register_workspace_tab_from_config(ws_cfg: &WorkspaceConfig) {
    let repos = ws_cfg.existing_repo_paths();
    let Some(first_repo) = repos.first() else {
        return;
    };
    let root_canon = std::fs::canonicalize(&ws_cfg.root_dir)
        .unwrap_or_else(|_| ws_cfg.root_dir.clone());
    let meta = gitcomet_ui_kit::workspace_chrome::WorkspaceTabMeta {
        workspace_id: ws_cfg.id.clone(),
        workspace_name: ws_cfg.name.clone(),
        workspace_root: root_canon.clone(),
        repo_count: repos.len(),
    };
    gitcomet_ui_kit::workspace_chrome::register_workspace_tab(first_repo, meta.clone());
    if root_canon.join(".git").exists() {
        gitcomet_ui_kit::workspace_chrome::register_workspace_tab(&root_canon, meta);
    }
}

/// Convert `GitSpaceSettings::workspace_default_view` into a `ViewTarget`.
pub fn default_workspace_view_target(settings: &GitSpaceSettings) -> Option<ViewTarget> {
    let view_id = match settings.workspace_default_view {
        gitspace_workspace::WorkspaceDefaultView::AiReview => crate::AI_REVIEW_VIEW,
        gitspace_workspace::WorkspaceDefaultView::WorkspaceHub => crate::WORKSPACE_HUB_VIEW,
        gitspace_workspace::WorkspaceDefaultView::AiWorkspace => crate::AI_WORKSPACE_VIEW,
    };
    crate::extension_id()
        .contribution(view_id)
        .ok()
        .map(ViewTarget::Extension)
}

impl GitSpaceState {
    /// Keep desktop graph reads and jobs on the same opt-in policy as the MCP server.
    pub fn builtin_graph_enabled(&self) -> bool {
        self.settings.is_plugin_enabled(
            gitspace_plugin_api::PLUGIN_CODEGRAPH,
            gitspace_plugin_api::BUILTIN_CODEGRAPH_DEFAULT,
        )
    }

    /// Walk upward from any repository or linked worktree path to locate its aggregate workspace root.
    /// Supports BOTH `praxis.toml` workspaces AND plain folders containing child Git repositories.
    pub fn find_workspace_root(&self, any_repo_path: &Path) -> Option<PathBuf> {
        let start = std::fs::canonicalize(any_repo_path)
            .unwrap_or_else(|_| any_repo_path.to_path_buf());

        if let Some(ref explicit) = self.explicit_workspace_root {
            if start.starts_with(explicit) && explicit.is_dir() {
                return Some(explicit.clone());
            }
        }

        // Pass 1: look upward for an explicit workspace manifest (`gitspace.toml` preferred, `praxis.toml` fallback).
        let mut cur = Some(start.as_path());
        while let Some(dir) = cur {
            if dir.join("gitspace.toml").is_file() || dir.join("praxis.toml").is_file() {
                return Some(dir.to_path_buf());
            }
            cur = dir.parent();
        }

        // Pass 2: if `start` itself is an aggregate dir (non-git folder containing child repos).
        if WorkspaceConfig::is_aggregate_workspace_dir(&start) {
            return Some(start);
        }

        // Pass 3: check immediate parent of a repo (e.g. `haomei/ifc-mom-column-max` -> `haomei`).
        if let Some(parent) = start.parent() {
            if WorkspaceConfig::is_aggregate_workspace_dir(parent) {
                return Some(parent.to_path_buf());
            }
        }
        None
    }

    /// Refresh sibling workspaces discovered under `settings.workspace_roots`.
    pub fn refresh_known_workspaces(&mut self) {
        let mut seen: BTreeMap<PathBuf, KnownWorkspaceEntry> = BTreeMap::new();
        let mut roots = self.settings.workspace_roots.clone();
        if let Some(ref explicit) = self.explicit_workspace_root {
            if let Some(parent) = explicit.parent() {
                roots.push(parent.to_path_buf());
            }
            roots.push(explicit.clone());
        }
        for ws_root in self.workspaces.keys() {
            if let Some(parent) = ws_root.parent() {
                roots.push(parent.to_path_buf());
            }
        }

        for root in roots {
            if !root.is_dir() {
                continue;
            }
            if let Ok(list) = discover_workspaces(&root) {
                for ws in list {
                    let canon = std::fs::canonicalize(&ws.root_dir).unwrap_or(ws.root_dir.clone());
                    seen.entry(canon.clone()).or_insert(KnownWorkspaceEntry {
                        id: ws.id,
                        name: ws.name,
                        root_dir: canon,
                        repo_count: ws.repositories.len(),
                    });
                }
            } else if WorkspaceConfig::is_aggregate_workspace_dir(&root) {
                if let Ok(ws) = WorkspaceConfig::load_from_dir(&root) {
                    let canon = std::fs::canonicalize(&ws.root_dir).unwrap_or(ws.root_dir.clone());
                    seen.entry(canon.clone()).or_insert(KnownWorkspaceEntry {
                        id: ws.id,
                        name: ws.name,
                        root_dir: canon,
                        repo_count: ws.repositories.len(),
                    });
                }
            }
        }
        self.known_workspaces = seen.into_values().collect();
    }

    /// Look up the already-cached workspace containing `any_repo_path`.
    pub fn workspace_for_path(&self, any_repo_path: &Path) -> Option<&CachedWorkspace> {
        let root = self.find_workspace_root(any_repo_path)?;
        self.workspaces.get(&root)
    }

    /// Load or refresh the workspace rooted at or owning `any_repo_path`.
    pub fn refresh_for_path(&mut self, any_repo_path: &Path) -> Option<CachedWorkspace> {
        let root = self.find_workspace_root(any_repo_path)?;
        self.load_workspace_dir(&root)
    }

    /// Explicitly load an aggregate workspace directory (e.g. `.../ifc/haomei`).
    pub fn load_workspace_dir(&mut self, root_dir: &Path) -> Option<CachedWorkspace> {
        let root = std::fs::canonicalize(root_dir).unwrap_or_else(|_| root_dir.to_path_buf());
        let config = WorkspaceConfig::load_from_dir(&root).ok()?;
        let overview = scan_workspace_with_rules(&config, &self.settings.aggregation_rule).ok()?;
        let hygiene = Some(audit_workspace_hygiene_from_overview(&config, &overview));

        if !self.selected_req.contains_key(&config.id) {
            if let Some(first) = overview.active_tasks.first() {
                self.selected_req.insert(config.id.clone(), first.req_id.clone());
            }
        }

        if let Ok(store) = ReviewStore::open(&self.db_path) {
            for task in &overview.active_tasks {
                if let Ok(list) = store.list_annotations(
                    &config.id,
                    &task.req_id,
                    Some(AnnotationStatus::Open),
                ) {
                    self.open_annotation_counts
                        .insert((config.id.clone(), task.req_id.clone()), list.len());
                }
            }
        }

        let cached = CachedWorkspace {
            config,
            overview,
            hygiene,
        };
        self.workspaces.insert(root, cached.clone());
        self.refresh_known_workspaces();
        Some(cached)
    }

    /// Sync lightweight runtime host preferences (diff highlight style, window-open policy, workspace tab labels).
    pub fn sync_runtime_host_prefs(&self) {
        let style = match self.settings.diff_highlight_mode {
            gitspace_workspace::DiffHighlightMode::FullLineAndWord => {
                gitcomet_ui_kit::theme::DiffHighlightStyle::FullLineAndWord
            }
            gitspace_workspace::DiffHighlightMode::FullLineOnly => {
                gitcomet_ui_kit::theme::DiffHighlightStyle::FullLineOnly
            }
            gitspace_workspace::DiffHighlightMode::WordOnly => {
                gitcomet_ui_kit::theme::DiffHighlightStyle::WordOnly
            }
        };
        gitcomet_ui_kit::theme::set_diff_highlight_style(style);
        gitcomet_ui_kit::workspace_chrome::set_repo_open_in_new_window(
            self.settings.repo_open_window_mode == gitspace_workspace::OpenTargetWindowMode::NewWindow,
        );
        gitcomet_ui_kit::workspace_chrome::set_workspace_open_in_new_window(
            self.settings.workspace_open_window_mode
                == gitspace_workspace::OpenTargetWindowMode::NewWindow,
        );
        gitcomet_ui_kit::workspace_chrome::set_workspace_tab_use_root_label(
            self.settings.workspace_tab_use_root_label,
        );
    }

    /// Save current `GitSpaceSettings` to disk and sync runtime overrides safely.
    pub fn save_settings(&mut self) -> std::io::Result<()> {
        self.settings.save_default()?;
        gitspace_workspace::git_cmd::set_git_binary_override(Some(self.settings.git_binary.trim()));
        self.sync_runtime_host_prefs();
        self.refresh_known_workspaces();
        Ok(())
    }

    /// Apply command changes only if the current configuration accepts the edit and persists it.
    pub fn save_command_change(
        &mut self,
        change: impl FnOnce(&mut GitSpaceSettings) -> std::io::Result<()>,
    ) -> std::io::Result<()> {
        let mut next = self.settings.clone();
        change(&mut next)?;
        next.save_default()?;
        self.settings = next;
        Ok(())
    }

    /// Return the currently selected `req_id` for a workspace, falling back to the first active task.
    pub fn active_req_id(&self, ws: &CachedWorkspace) -> Option<String> {
        if let Some(sel) = self.selected_req.get(&ws.config.id) {
            if ws.overview.active_tasks.iter().any(|t| &t.req_id == sel) {
                return Some(sel.clone());
            }
        }
        ws.overview.active_tasks.first().map(|t| t.req_id.clone())
    }

    /// Register a window's `HostNotifier` so async updates immediately invalidate Sidebar/Status slots.
    pub fn register_notifier(&mut self, notifier: HostNotifier) {
        self.notifiers.push(notifier);
    }

    /// Notify all windows that Sidebar, Status & TitleBar slots have fresh data.
    pub fn invalidate_host_slots(&self) {
        GITSPACE_SIGNAL.bump();
        for n in &self.notifiers {
            n.notify(Slot::Sidebar);
            n.notify(Slot::Status);
            n.notify(Slot::TitleBar);
        }
    }

    /// Total open annotations across all tracked REQs in a workspace.
    pub fn total_open_annotations(&self, workspace_id: &str) -> usize {
        self.open_annotation_counts
            .iter()
            .filter(|((ws_id, _), _)| ws_id == workspace_id)
            .map(|(_, count)| *count)
            .sum()
    }
}

struct GitSpaceGlobal(Entity<GitSpaceState>);
impl Global for GitSpaceGlobal {}

/// Retrieve or lazily initialize the global `GitSpaceState` entity.
pub fn gitspace_state(cx: &mut App) -> Entity<GitSpaceState> {
    if let Some(global) = cx.try_global::<GitSpaceGlobal>() {
        return global.0.clone();
    }
    let entity = cx.new(|_| GitSpaceState::default());
    cx.set_global(GitSpaceGlobal(entity.clone()));
    entity
}

/// Read-only access to the global `GitSpaceState` entity when already initialized.
pub fn try_gitspace_state(cx: &App) -> Option<Entity<GitSpaceState>> {
    cx.try_global::<GitSpaceGlobal>().map(|g| g.0.clone())
}

/// Bump `GITSPACE_SIGNAL` and immediately wake host Sidebar/Status slots across open windows.
pub fn notify_gitspace_changed(cx: &App) {
    if let Some(model) = try_gitspace_state(cx) {
        model.read(cx).invalidate_host_slots();
    } else {
        GITSPACE_SIGNAL.bump();
    }
}

/// Scan a workspace completely off the GPUI UI thread (background worker), then commit
/// results into `GitSpaceState` and wake host Sidebar/Status slots. Zero main-thread blocking!
pub fn refresh_workspace_for(workdir: &Path, window: Option<&WindowHost>, cx: &mut App) {
    let model = gitspace_state(cx);
    let (root_opt, db_path, rule, graph_enabled) = {
        let s = model.read(cx);
        let root = s.find_workspace_root(workdir);
        (root, s.db_path.clone(), s.settings.aggregation_rule.clone(), s.builtin_graph_enabled())
    };
    let Some(root) = root_opt else { return };

    // Deduplicate overlapping background scans for the same workspace root.
    let already_loading = model.update(cx, |s, cx| {
        if s.loading_roots.contains(&root) {
            true
        } else {
            s.loading_roots.insert(root.clone());
            s.invalidate_host_slots();
            cx.notify();
            false
        }
    });
    if already_loading {
        return;
    }

    let win_opt = window.cloned();
    let root_bg = root.clone();
    cx.spawn(async move |cx: &mut AsyncApp| {
        let computed = cx
            .background_executor()
            .spawn(async move {
                let config = WorkspaceConfig::load_from_dir(&root_bg).ok()?;
                let overview = scan_workspace_with_rules(&config, &rule).ok()?;
                let hygiene = Some(audit_workspace_hygiene_from_overview(&config, &overview));
                let mut ann_counts: Vec<((String, String), usize)> = Vec::new();
                if let Ok(store) = ReviewStore::open(&db_path) {
                    for task in &overview.active_tasks {
                        if let Ok(list) = store.list_annotations(
                            &config.id,
                            &task.req_id,
                            Some(AnnotationStatus::Open),
                        ) {
                            ann_counts.push(((config.id.clone(), task.req_id.clone()), list.len()));
                        }
                    }
                }
                let cg_db = default_codegraph_db_path(&config.id, &config.root_dir);
                let cg_stats = if graph_enabled && cg_db.is_file() {
                    CodeGraphStore::open(&cg_db)
                        .ok()
                        .map(|s| s.stats(&config.id, Some(&config)))
                } else {
                    None
                };
                Some((
                    CachedWorkspace {
                        config,
                        overview,
                        hygiene,
                    },
                    ann_counts,
                    cg_stats,
                ))
            })
            .await;

        let _ = cx.update(|cx| {
            let (msg, watch_target) = model.update(cx, |state, cx| {
                state.loading_roots.remove(&root);
                if let Some((cached, ann_counts, cg_stats)) = computed {
                    if !state.selected_req.contains_key(&cached.config.id) {
                        if let Some(first) = cached.overview.active_tasks.first() {
                            state
                                .selected_req
                                .insert(cached.config.id.clone(), first.req_id.clone());
                        }
                    }
                    for (k, v) in ann_counts {
                        state.open_annotation_counts.insert(k, v);
                    }
                    if let Some(st) = cg_stats {
                        state.codegraph_stats.insert(cached.config.id.clone(), st);
                    }
                    let summary = format!(
                        "GitSpace 已加载 {}（{} 仓 / {} 活跃需求 / {} 改动）",
                        cached.config.id,
                        cached.overview.repositories.len(),
                        cached.overview.active_tasks.len(),
                        cached.overview.total_dirty_files
                    );
                    let need_watcher = state
                        .active_watcher
                        .as_ref()
                        .is_none_or(|w| !w.matches_workspace(&cached));
                    let watch_ws = need_watcher.then(|| cached.clone());
                    state.workspaces.insert(root.clone(), cached);
                    state.refresh_known_workspaces();
                    state.last_message = Some(summary.clone());
                    state.invalidate_host_slots();
                    cx.notify();
                    (Some(summary), watch_ws)
                } else {
                    state.invalidate_host_slots();
                    cx.notify();
                    (None, None)
                }
            });
            if let Some(ws_to_watch) = watch_target {
                let handle = crate::watcher::spawn_workspace_watcher(&ws_to_watch, cx);
                model.update(cx, |state, _| {
                    state.active_watcher = Some(handle);
                });
            }
            if let (Some(win), Some(text)) = (win_opt, msg) {
                let _ = win.notify(text, cx);
            }
        });
    })
    .detach();
}

/// Re-scan every currently loaded workspace (used after changing aggregation rules in Settings).
pub fn refresh_all_loaded_workspaces(cx: &mut App) {
    let roots: Vec<PathBuf> = try_gitspace_state(cx)
        .map(|m| m.read(cx).workspaces.keys().cloned().collect())
        .unwrap_or_default();
    for root in roots {
        refresh_workspace_for(&root, None, cx);
    }
}

/// Incrementally (or fully) build/refresh the SQLite CodeGraph index for a workspace off UI thread.
pub fn rebuild_codegraph_for(
    ws: WorkspaceConfig,
    repo_id: Option<String>,
    full_rebuild: bool,
    window: Option<&WindowHost>,
    cx: &mut App,
) {
    let model = gitspace_state(cx);
    if !model.read(cx).builtin_graph_enabled() {
        return;
    }
    let ws_id = ws.id.clone();
    let already = model.update(cx, |s, cx| {
        if s.codegraph_indexing.contains(&ws_id) {
            true
        } else {
            s.codegraph_indexing.insert(ws_id.clone());
            cx.notify();
            false
        }
    });
    if already {
        return;
    }
    let win_opt = window.cloned();
    cx.spawn(async move |cx: &mut AsyncApp| {
        let res = cx
            .background_executor()
            .spawn(async move {
                let db = default_codegraph_db_path(&ws.id, &ws.root_dir);
                let mut store = CodeGraphStore::open(&db)?;
                store.index_workspace(&ws, repo_id.as_deref(), full_rebuild)
            })
            .await;
        let _ = cx.update(|cx| {
            let msg = model.update(cx, |s, cx| {
                s.codegraph_indexing.remove(&ws_id);
                match res {
                    Ok(stats) => {
                        let summary = format!(
                            "代码图谱索引完成：{} 文件 · {} 符号 · {} REST 端点 · {} SQL 表（耗时 {} ms）",
                            stats.total_files,
                            stats.total_symbols,
                            stats.total_endpoints,
                            stats.total_tables,
                            stats.duration_ms
                        );
                        s.codegraph_stats.insert(ws_id.clone(), stats);
                        s.last_message = Some(summary.clone());
                        s.invalidate_host_slots();
                        cx.notify();
                        summary
                    }
                    Err(e) => {
                        let err = format!("代码图谱索引失败：{e}");
                        s.last_message = Some(err.clone());
                        cx.notify();
                        err
                    }
                }
            });
            if let Some(win) = win_opt {
                let _ = win.notify(msg, cx);
            }
        });
    })
    .detach();
}

/// Launch a chosen local macOS app on `path`.
pub fn open_in_external_app(app_name: &str, path: &Path) -> std::io::Result<()> {
    open_path_with_app(app_name, path)
}

/// Select an explicit command folder. Only keep a weak input handle while the panel is open.
pub fn pick_command_directory(
    input: &Entity<gitcomet_ui_kit::components::TextInput>,
    directory: Option<PathBuf>,
    cx: &mut App,
) {
    let input = input.downgrade();
    let rx = cx.prompt_for_paths(PathPromptOptions {
        files: false,
        directories: true,
        multiple: false,
        prompt: Some("选择运行目录".into()),
        directory,
    });
    cx.spawn(async move |cx: &mut AsyncApp| {
        if let Ok(Ok(Some(paths))) = rx.await
            && let Some(path) = paths.first().and_then(|p| p.to_str())
        {
            let _ = input.update(cx, |input, cx| input.set_text(path.to_owned(), cx));
        }
    }).detach();
}

/// Run a shell command (or open a bare shell) inside either the embedded GPU terminal
/// or the configured external terminal (`cmux` / `Terminal.app`), and persist MRU command history.
pub fn execute_worktree_command(
    cwd: &Path,
    command: Option<&str>,
    title: Option<&str>,
    target: CommandRunTarget,
    external_terminal_app: &str,
    window: &WindowHost,
    cx: &mut App,
) {
    execute_bound_command(cwd, "", command, title, target, external_terminal_app, window, cx);
}

/// Both terminal backends share directory validation. A missing base is allowed only
/// for an absolute binding. A directory-only fallback is not a dispatched command.
pub fn execute_bound_command(
    base: &Path,
    binding: &str,
    command: Option<&str>,
    title: Option<&str>,
    target: CommandRunTarget,
    external_terminal_app: &str,
    window: &WindowHost,
    cx: &mut App,
) -> bool {
    let resolved = gitspace_workspace::command_directory(base, binding);
    let cwd = resolved.as_path();
    if !cwd.is_absolute() || !cwd.is_dir() || cwd.to_string_lossy().chars().any(char::is_control) {
        let _ = window.notify(format!("未运行，目录不可用：{}", cwd.display()), cx);
        return false;
    }
    let clean_cmd = command
        .map(|c| c.replace(['\r', '\n'], " "))
        .map(|c| c.trim().to_string())
        .filter(|c| !c.is_empty());

    if clean_cmd.as_ref().is_some_and(|c| c.chars().any(char::is_control)) {
        let _ = window.notify("未运行，命令含控制字符", cx);
        return false;
    }
    let remember = |cx: &mut App| {
        let Some(cmd_str) = clean_cmd.as_deref() else { return; };
        if let Some(model) = try_gitspace_state(cx) {
            let result = model.update(cx, |s, cx| {
                s.save_command_change(|cfg| {
                    cfg.record_recent_command_in(cmd_str, binding);
                    Ok(())
                })?;
                cx.notify();
                Ok::<_, std::io::Error>(())
            });
            if let Err(err) = result {
                let _ = window.notify(format!("命令已发送，历史记录保存失败：{err}"), cx);
            }
        }
    };

    if target == CommandRunTarget::Embedded {
            if let Ok(Some(repo)) = window.active_repository(cx) {
                let res = match clean_cmd.as_deref() {
                    Some(cmd) => window.open_terminal_with_command(&repo, cwd, cmd, cx),
                    None => window.open_terminal(&repo, cwd, cx),
                };
                if res.is_ok() {
                    remember(cx);
                    if let Some(cmd) = clean_cmd.as_deref() {
                        let short: String = cmd.chars().take(48).collect();
                        let _ = window.notify(format!("已发送到内置终端：{short}"), cx);
                    }
                    return true;
                }
            }
    }
    // Fall back only for an unavailable embedded terminal, never to another directory.
            let term_app = if external_terminal_app.trim().is_empty() {
                "Terminal"
            } else {
                external_terminal_app.trim()
            };
            let disp = app_display_name(term_app);
            match run_command_in_external_terminal(term_app, cwd, title, clean_cmd.as_deref()) {
                Ok(true) => {
                    remember(cx);
                    if let Some(cmd) = clean_cmd.as_deref() {
                        let short: String = cmd.chars().take(44).collect();
                        let _ = window.notify(format!("已在 {disp} 新页签启动：{short}"), cx);
                    } else {
                        let _ = window.notify(format!("已在 {disp} 打开目录"), cx);
                    }
                    true
                }
                Ok(false) => {
                    if let Some(cmd) = clean_cmd.as_ref() {
                        cx.write_to_clipboard(gitcomet_ui_kit::gpui::ClipboardItem::new_string(cmd.clone()));
                        let _ = window.notify(
                            format!("已在 {disp} 打开目录（命令已复制到剪贴板，⌘V 粘贴运行）"),
                            cx,
                        );
                    } else {
                        let _ = window.notify(format!("已在 {disp} 打开目录"), cx);
                    }
                    clean_cmd.is_none()
                }
                Err(e) => {
                    let _ = window.notify(format!("打开外部终端 {disp} 失败：{e}"), cx);
                    false
                }
    }
}

/// Execute a multi-repository compound command group across resolved worktree/repository directories.
/// Launches each step in its configured target (or overridden `target_override`) and returns launched count.
pub fn execute_compound_group(
    group: &CompoundCommandGroup,
    repo_dirs: &BTreeMap<String, PathBuf>,
    target_override: Option<CommandRunTarget>,
    external_terminal_app: &str,
    window: &WindowHost,
    cx: &mut App,
) -> usize {
    let mut launched = 0usize;
    for step in &group.steps {
        let dir = repo_dirs.get(&step.repo_id).map(PathBuf::as_path).unwrap_or(Path::new(""));
        if step.command.trim().is_empty() {
            continue;
        }
        let target = target_override.unwrap_or(step.target);
        let title = format!("{} · {}", step.repo_id, group.label);
        if execute_bound_command(
            dir,
            &step.working_dir,
            Some(&step.command),
            Some(&title),
            target,
            external_terminal_app,
            window,
            cx,
        ) {
            launched += 1;
        }
    }
    let _ = window.notify(format!("{}：已发送 {launched}/{} 条命令", group.label, group.steps.len()), cx);
    launched
}

/// Open the embedded GitComet Alacritty terminal at `cwd` (optionally executing `command` immediately).
/// Falls back to configured external terminal (e.g. `cmux`) if embedded terminal is unavailable.
pub fn open_terminal_or_run_command(
    cwd: &Path,
    command: Option<&str>,
    external_terminal_app: &str,
    window: &WindowHost,
    cx: &mut App,
) {
    execute_worktree_command(
        cwd,
        command,
        None,
        CommandRunTarget::Embedded,
        external_terminal_app,
        window,
        cx,
    );
}

/// Build standardized "终端与命令" menu items for any worktree or repository directory:
/// - Built-in GPU terminal tab (`open_terminal`)
/// - Configured external terminal (e.g. `cmux`)
/// - Per-repo + per-stack 1-click saved preset commands (`mvn -B -T 4 clean install`, `pnpm dev`, etc.)
pub fn build_terminal_and_command_items(
    target_dir: PathBuf,
    repo_kind: &str,
    typecheck_cmds: &[String],
    setup_cmds: &[String],
    settings: &GitSpaceSettings,
    window: Option<WindowHost>,
    max_presets: usize,
) -> Vec<HostedMenuItem> {
    build_terminal_and_command_items_for_repo(
        target_dir,
        None,
        None,
        repo_kind,
        typecheck_cmds,
        setup_cmds,
        settings,
        window,
        max_presets,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn build_terminal_and_command_items_for_repo(
    target_dir: PathBuf,
    workspace_id: Option<&str>,
    repo_id: Option<&str>,
    repo_kind: &str,
    typecheck_cmds: &[String],
    setup_cmds: &[String],
    settings: &GitSpaceSettings,
    window: Option<WindowHost>,
    max_presets: usize,
) -> Vec<HostedMenuItem> {
    let mut items = Vec::new();
    let ext_term = settings.external_terminal_app.clone();
    let ext_term_disp = {
        let d = app_display_name(&ext_term);
        if d.is_empty() { "Terminal".to_string() } else { d }
    };

    if let Some(win) = window.clone() {
        let dir_t = target_dir.clone();
        let ext_t = ext_term.clone();
        items.push(
            HostedMenuItem::action(HostedAction::new("在内置终端中打开", move |cx| {
                execute_worktree_command(
                    &dir_t,
                    None,
                    None,
                    CommandRunTarget::Embedded,
                    &ext_t,
                    &win,
                    cx,
                );
            }))
            .with_icon("icons/terminal.svg"),
        );
    }

    if let Some(win_ext) = window.clone() {
        let dir_ext = target_dir.clone();
        let app_ext = ext_term.clone();
        items.push(
            HostedMenuItem::action(HostedAction::new(
                format!("在外部终端 ({ext_term_disp}) 打开"),
                move |cx| {
                    execute_worktree_command(
                        &dir_ext,
                        None,
                        None,
                        CommandRunTarget::External,
                        &app_ext,
                        &win_ext,
                        cx,
                    );
                },
            ))
            .with_icon("icons/open_external.svg"),
        );
    }

    if let Some(win) = window {
        let presets = settings.resolve_commands_for_repo(
            workspace_id,
            repo_id,
            repo_kind,
            typecheck_cmds,
            setup_cmds,
        );
        for resolved in presets.into_iter().take(max_presets) {
            let preset = resolved.preset;
            let dir_p = target_dir.clone();
            let cmd_p = preset.command.clone();
            let lbl_p = preset.label.clone();
            let target_p = preset.target;
            let ext_p = ext_term.clone();
            let win_p = win.clone();
            let mut suffix = if target_p == CommandRunTarget::External {
                format!(" ({ext_term_disp})")
            } else {
                String::new()
            };
            if !preset.working_dir.is_empty() {
                suffix.push_str(&format!(" · {}", preset.working_dir));
            }
            items.push(
                HostedMenuItem::action(HostedAction::new(
                    format!("运行 · {}{suffix}", preset.label),
                    move |cx| {
                        execute_bound_command(
                            &dir_p,
                            &preset.working_dir,
                            Some(&cmd_p),
                            Some(&lbl_p),
                            target_p,
                            &ext_p,
                            &win_p,
                            cx,
                        );
                    },
                ))
                .with_icon(if preset.pinned {
                    "icons/pin.svg"
                } else {
                    "icons/lightning.svg"
                }),
            );
        }
    }

    items
}

/// Open a native macOS app/executable picker dialog and launch the chosen software on `target`.
pub fn prompt_and_open_with_app(
    target: PathBuf,
    window: Option<WindowHost>,
    cx: &mut App,
) {
    let apps_dir = PathBuf::from("/Applications");
    let directory = apps_dir.is_dir().then_some(apps_dir);
    let rx = cx.prompt_for_paths(PathPromptOptions {
        files: true,
        directories: true,
        multiple: false,
        prompt: Some("选择用于打开的本机软件或可执行文件".into()),
        directory,
    });
    cx.spawn(async move |cx: &mut AsyncApp| {
        let Ok(Ok(Some(paths))) = rx.await else {
            return;
        };
        let Some(chosen) = paths.into_iter().next() else {
            return;
        };
        let chosen_str = chosen.to_string_lossy().to_string();
        let display = app_display_name(&chosen_str);
        let res = open_in_external_app(&chosen_str, &target);
        let _ = cx.update(|cx| {
            if let Some(ref win) = window {
                match res {
                    Ok(()) => {
                        let _ = win.notify(format!("已使用 {display} 打开"), cx);
                    }
                    Err(e) => {
                        let _ = win.notify(format!("使用 {display} 打开失败：{e}"), cx);
                    }
                }
            }
        });
    })
    .detach();
}

/// Build clean, uncluttered "用本机软件打开" menu items:
/// ONLY configured default/backup editor + configured Git client + native app-path chooser + Finder
/// (never dumps unconfigured auto-scanned local apps into context menus).
pub fn build_open_with_app_items(
    target: PathBuf,
    preferred_editor: Option<&str>,
    backup_editor: Option<&str>,
    external_git_app: Option<&str>,
    window: Option<WindowHost>,
) -> Vec<HostedMenuItem> {
    let mut items = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();

    if let Some(ed) = preferred_editor.map(str::trim).filter(|s| !s.is_empty()) {
        let disp = app_display_name(ed);
        seen.insert(disp.to_lowercase());
        let app_c = ed.to_string();
        let path_c = target.clone();
        items.push(
            HostedMenuItem::action(HostedAction::new(format!("默认编辑器 · {disp}"), move |_| {
                let _ = open_in_external_app(&app_c, &path_c);
            }))
            .with_icon("icons/open_external.svg"),
        );
    }

    if let Some(bk) = backup_editor.map(str::trim).filter(|s| !s.is_empty()) {
        let disp = app_display_name(bk);
        if seen.insert(disp.to_lowercase()) {
            let app_c = bk.to_string();
            let path_c = target.clone();
            items.push(
                HostedMenuItem::action(HostedAction::new(format!("备选编辑器 · {disp}"), move |_| {
                    let _ = open_in_external_app(&app_c, &path_c);
                }))
                .with_icon("icons/code.svg"),
            );
        }
    }

    if let Some(git_app) = external_git_app.map(str::trim).filter(|s| !s.is_empty()) {
        let disp = app_display_name(git_app);
        if seen.insert(disp.to_lowercase()) {
            let app_c = git_app.to_string();
            let path_c = target.clone();
            items.push(
                HostedMenuItem::action(HostedAction::new(format!("在 {disp} 中打开"), move |_| {
                    let _ = open_in_external_app(&app_c, &path_c);
                }))
                .with_icon("icons/git_branch.svg"),
            );
        }
    }

    let path_pick = target.clone();
    let win_pick = window;
    items.push(
        HostedMenuItem::action(HostedAction::new("选择其他软件打开…", move |cx| {
            prompt_and_open_with_app(path_pick.clone(), win_pick.clone(), cx);
        }))
        .with_icon("icons/folder_plus.svg"),
    );

    let path_finder = target;
    items.push(
        HostedMenuItem::action(HostedAction::new("在访达中显示", move |_| {
            let _ = open_in_external_app("Finder", &path_finder);
        }))
        .with_icon("icons/folder.svg"),
    );

    items
}

/// Atomically switch the active GitSpace aggregate workspace (e.g. `aotu` -> `haomei`),
/// updating persistent roots, opening/focusing the workspace's primary repository tab,
/// preserving the desired view if supplied, and refreshing workspace overview off the UI thread.
pub fn switch_to_workspace(
    target_dir: PathBuf,
    window: &WindowHost,
    preserve_view: Option<ViewTarget>,
    cx: &mut App,
) -> Result<String, String> {
    if !target_dir.is_dir() {
        return Err(format!("目录不存在：{}", target_dir.display()));
    }
    let canon = std::fs::canonicalize(&target_dir).unwrap_or(target_dir);
    let ws_cfg = WorkspaceConfig::load_from_dir(&canon)
        .map_err(|e| format!("无法解析聚合目录 {}：{e}", canon.display()))?;
    let repos = ws_cfg.existing_repo_paths();
    let Some(first_repo) = repos.first().cloned() else {
        return Err(format!("{} 下未发现 Git 子仓库", canon.display()));
    };
    register_workspace_tab_from_config(&ws_cfg);

    let model = gitspace_state(cx);
    let target_view_after = preserve_view
        .clone()
        .or_else(|| default_workspace_view_target(&model.read(cx).settings));
    model.update(cx, |s, cx| {
        s.explicit_workspace_root = Some(canon.clone());
        if let Some(view) = target_view_after.clone() {
            s.pending_view_after_switch = Some((canon.clone(), view));
        }
        let mut roots_dirty = false;
        if let Some(parent) = canon.parent() {
            let p_buf = parent.to_path_buf();
            if !s.settings.workspace_roots.contains(&p_buf) && !s.settings.workspace_roots.contains(&canon) {
                s.settings.workspace_roots.push(canon.clone());
                roots_dirty = true;
            }
        } else if !s.settings.workspace_roots.contains(&canon) {
            s.settings.workspace_roots.push(canon.clone());
            roots_dirty = true;
        }
        if roots_dirty {
            let _ = s.save_settings();
        } else {
            s.refresh_known_workspaces();
        }
        s.invalidate_host_slots();
        cx.notify();
    });

    // If the target repo is ALREADY the active repository, navigate directly; otherwise open/focus its tab.
    let already_active = window
        .active_repository(cx)
        .ok()
        .flatten()
        .is_some_and(|r| {
            let cur = std::fs::canonicalize(r.workdir()).unwrap_or_else(|_| r.workdir().to_path_buf());
            cur.starts_with(&canon)
        });
    if already_active {
        if let (Some(view), Ok(Some(repo))) = (preserve_view, window.active_repository(cx)) {
            let _ = window.navigate(&repo, view, cx);
        }
        model.update(cx, |s, _| {
            s.pending_view_after_switch = None;
        });
    } else {
        let _ = window.open_workspace(vec![first_repo.clone()], cx);
    }

    refresh_workspace_for(&first_repo, None, cx);
    let msg = format!("已切换至 {}（{} 仓）", ws_cfg.name, repos.len());
    let _ = window.notify(msg.clone(), cx);
    Ok(msg)
}

/// Open a native macOS folder picker to select and switch to any aggregate workspace directory.
pub fn prompt_and_switch_workspace(
    window: WindowHost,
    preserve_view: Option<ViewTarget>,
    cx: &mut App,
) {
    let initial_dir = try_gitspace_state(cx).and_then(|m| {
        let s = m.read(cx);
        s.explicit_workspace_root
            .as_ref()
            .and_then(|p| p.parent().map(Path::to_path_buf))
            .or_else(|| s.known_workspaces.first().and_then(|k| k.root_dir.parent().map(Path::to_path_buf)))
    });
    let rx = cx.prompt_for_paths(PathPromptOptions {
        files: false,
        directories: true,
        multiple: false,
        prompt: Some("选择聚合工作区目录".into()),
        directory: initial_dir,
    });
    cx.spawn(async move |cx: &mut AsyncApp| {
        let Ok(Ok(Some(paths))) = rx.await else {
            return;
        };
        let Some(chosen) = paths.into_iter().next() else {
            return;
        };
        let _ = cx.update(|cx| {
            if let Err(err) = switch_to_workspace(chosen, &window, preserve_view, cx) {
                let _ = window.notify(err, cx);
            }
        });
    })
    .detach();
}

/// Build the unified "快速切换聚合工作区" native dropdown menu shared by TitleBar, StatusBar,
/// Command Palette, and WorkspaceHubView.
pub fn build_workspace_switch_menu_items(
    window: &WindowHost,
    preserve_view: Option<ViewTarget>,
    include_quick_nav: bool,
    cx: &mut App,
) -> Vec<HostedMenuItem> {
    let model = gitspace_state(cx);
    let active_workdir = window
        .active_repository(cx)
        .ok()
        .flatten()
        .map(|r| r.workdir().to_path_buf());
    let (cur_root, known) = model.update(cx, |s, _| {
        let root = active_workdir
            .as_deref()
            .and_then(|wd| s.find_workspace_root(wd))
            .or_else(|| s.explicit_workspace_root.clone());
        if let Some(ref r) = root {
            if s.known_workspaces.is_empty() || !s.known_workspaces.iter().any(|k| &k.root_dir == r) {
                if let Some(parent) = r.parent() {
                    if !s.settings.workspace_roots.contains(&parent.to_path_buf()) {
                        s.explicit_workspace_root = Some(r.clone());
                    }
                }
                s.refresh_known_workspaces();
            }
        } else if s.known_workspaces.is_empty() {
            s.refresh_known_workspaces();
        }
        (root, s.known_workspaces.clone())
    });

    let mut items = vec![HostedMenuItem::Header("快速切换聚合工作区".into())];
    if known.is_empty() {
        items.push(HostedMenuItem::Header("（暂未发现同级工作区，可点击下方选择目录）".into()));
    } else {
        for kw in known {
            let is_cur = cur_root.as_ref().is_some_and(|r| r == &kw.root_dir);
            let dir = kw.root_dir.clone();
            let win_c = window.clone();
            let pv = preserve_view.clone();
            let label = if kw.name == kw.id || kw.name.is_empty() {
                format!("{} ({} 仓)", kw.id, kw.repo_count)
            } else {
                format!("{} · {} ({} 仓)", kw.id, kw.name, kw.repo_count)
            };
            let mut item = HostedMenuItem::action(HostedAction::new(label, move |cx| {
                if let Err(err) = switch_to_workspace(dir.clone(), &win_c, pv.clone(), cx) {
                    let _ = win_c.notify(err, cx);
                }
            }));
            item = if is_cur {
                item.with_icon("icons/check.svg")
            } else {
                item.with_icon("icons/folder.svg")
            };
            items.push(item);
        }
    }

    items.push(HostedMenuItem::Separator);
    let win_pick = window.clone();
    let pv_pick = preserve_view.clone();
    items.push(
        HostedMenuItem::action(HostedAction::new("选择其他聚合目录…", move |cx| {
            prompt_and_switch_workspace(win_pick.clone(), pv_pick.clone(), cx);
        }))
        .with_icon("icons/folder_plus.svg"),
    );

    let win_ref = window.clone();
    items.push(
        HostedMenuItem::action(HostedAction::new("刷新工作区列表与状态", move |cx| {
            let m = gitspace_state(cx);
            m.update(cx, |s, cx| {
                s.refresh_known_workspaces();
                s.invalidate_host_slots();
                cx.notify();
            });
            if let Ok(Some(repo)) = win_ref.active_repository(cx) {
                refresh_workspace_for(repo.workdir(), Some(&win_ref), cx);
            }
        }))
        .with_icon("icons/refresh.svg"),
    );

    if include_quick_nav {
        items.push(HostedMenuItem::Separator);
        let win_rev = window.clone();
        items.push(
            HostedMenuItem::action(HostedAction::new("进入智能审阅", move |cx| {
                if let (Ok(Some(repo)), Ok(cid)) = (
                    win_rev.active_repository(cx),
                    crate::extension_id().contribution(crate::AI_REVIEW_VIEW),
                ) {
                    let _ = win_rev.navigate(&repo, ViewTarget::Extension(cid), cx);
                }
            }))
            .with_icon(crate::ICON_REVIEW_PATH),
        );
        let win_hub = window.clone();
        items.push(
            HostedMenuItem::action(HostedAction::new("打开聚合工作台", move |cx| {
                if let (Ok(Some(repo)), Ok(cid)) = (
                    win_hub.active_repository(cx),
                    crate::extension_id().contribution(crate::WORKSPACE_HUB_VIEW),
                ) {
                    let _ = win_hub.navigate(&repo, ViewTarget::Extension(cid), cx);
                }
            }))
            .with_icon(crate::ICON_MATRIX_PATH),
        );
        let win_turns = window.clone();
        items.push(
            HostedMenuItem::action(HostedAction::new("切换 AI 轮次时间线", move |cx| {
                if let (Ok(Some(repo)), Ok(cid)) = (
                    win_turns.active_repository(cx),
                    crate::extension_id().contribution(crate::AI_TURNS_PANEL),
                ) {
                    if win_turns.is_bottom_panel_open(&repo, &cid, cx) {
                        let _ = win_turns.close_bottom_panel(&repo, &cid, cx);
                    } else {
                        let _ = win_turns.open_bottom_panel(&repo, &cid, cx);
                    }
                }
            }))
            .with_icon(crate::ICON_TURN_PATH),
        );
    }

    items
}

/// Synchronize the window-level translucent background image engine from current `GitSpaceSettings`
/// (with optional non-destructive `GITSPACE_BACKDROP_*` env overrides for CLI/verification).
pub fn apply_backdrop_from_settings(is_dark: bool, cx: &mut App) {
    let backdrop = gitspace_state(cx).read(cx).settings.backdrop.clone();

    let env_img = std::env::var("GITSPACE_BACKDROP_IMAGE")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let env_opacity = std::env::var("GITSPACE_BACKDROP_OPACITY")
        .ok()
        .and_then(|s| s.trim().parse::<f32>().ok());
    let env_blur = std::env::var("GITSPACE_BACKDROP_BLUR")
        .ok()
        .and_then(|s| s.trim().parse::<f32>().ok());
    let env_frost = std::env::var("GITSPACE_BACKDROP_FROST")
        .ok()
        .and_then(|s| match s.trim().to_ascii_lowercase().as_str() {
            "clear" => Some(BackdropFrost::Clear),
            "balanced" => Some(BackdropFrost::Balanced),
            "soft" => Some(BackdropFrost::Soft),
            _ => None,
        });

    let enabled = if env_img.is_some() {
        true
    } else {
        backdrop.enabled
    };

    let source = if let Some(ref override_img) = env_img {
        if override_img.eq_ignore_ascii_case("builtin") {
            WindowBackdropSource::BuiltinBytes {
                key: if is_dark {
                    "gitspace-builtin-dark"
                } else {
                    "gitspace-builtin-light"
                },
                bytes: if is_dark {
                    crate::BUILTIN_BACKDROP_DARK_PNG
                } else {
                    crate::BUILTIN_BACKDROP_LIGHT_PNG
                },
            }
        } else {
            WindowBackdropSource::File(PathBuf::from(override_img))
        }
    } else if let Some(path) = backdrop.resolved_image_path() {
        WindowBackdropSource::File(path)
    } else if backdrop.use_builtin_artwork {
        WindowBackdropSource::BuiltinBytes {
            key: if is_dark {
                "gitspace-builtin-dark"
            } else {
                "gitspace-builtin-light"
            },
            bytes: if is_dark {
                crate::BUILTIN_BACKDROP_DARK_PNG
            } else {
                crate::BUILTIN_BACKDROP_LIGHT_PNG
            },
        }
    } else {
        WindowBackdropSource::None
    };

    let fit = match backdrop.fit {
        BackdropFit::Cover => WindowBackdropFit::Cover,
        BackdropFit::Contain => WindowBackdropFit::Contain,
        BackdropFit::Fill => WindowBackdropFit::Fill,
    };
    let frost = match env_frost.unwrap_or(backdrop.frost) {
        BackdropFrost::Clear => WindowBackdropFrost::Clear,
        BackdropFrost::Balanced => WindowBackdropFrost::Balanced,
        BackdropFrost::Soft => WindowBackdropFrost::Soft,
    };
    let opacity = env_opacity
        .unwrap_or_else(|| backdrop.clamped_opacity())
        .clamp(0.05, 0.85);
    let blur_px = env_blur
        .unwrap_or_else(|| backdrop.clamped_blur_px())
        .clamp(0.0, 24.0);

    set_window_backdrop(
        cx,
        WindowBackdropConfig {
            enabled,
            source,
            opacity,
            blur_px,
            fit,
            frost,
        },
    );
}

/// Prompt the user via native macOS Finder dialog to choose a raster background image,
/// persist it, enable translucent backdrop mode, and repaint immediately.
pub fn prompt_pick_backdrop_image(
    window_host: Option<WindowHost>,
    cx: &mut App,
    on_done: impl FnOnce(Option<String>, &mut App) + 'static,
) {
    let start_dir = {
        let s = gitspace_state(cx).read(cx);
        s.settings
            .backdrop
            .resolved_image_path()
            .and_then(|p| p.parent().map(Path::to_path_buf))
            .filter(|d| d.is_dir())
            .or_else(|| {
                std::env::var("HOME")
                    .ok()
                    .map(|h| PathBuf::from(h).join("Pictures"))
                    .filter(|d| d.is_dir())
            })
    };
    let rx = cx.prompt_for_paths(PathPromptOptions {
        files: true,
        directories: false,
        multiple: false,
        prompt: Some("选择透明背景图片（PNG / JPG / WebP / GIF）".into()),
        directory: start_dir,
    });
    cx.spawn(async move |cx: &mut AsyncApp| {
        let Ok(Ok(Some(paths))) = rx.await else {
            return;
        };
        let Some(chosen) = paths.into_iter().next() else {
            return;
        };
        let path_str = chosen.to_string_lossy().to_string();
        let file_name = chosen
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or(&path_str)
            .to_string();
        let _ = cx.update(|cx| {
            let model = gitspace_state(cx);
            model.update(cx, |s, cx| {
                s.settings.backdrop.image_path = path_str.clone();
                s.settings.backdrop.use_builtin_artwork = false;
                s.settings.backdrop.enabled = true;
                let _ = s.save_settings();
                cx.notify();
            });
            let is_dark = gitcomet_ui_kit::theme::AppTheme::current(cx).is_dark;
            apply_backdrop_from_settings(is_dark, cx);
            notify_gitspace_changed(cx);
            if let Some(ref win) = window_host {
                let _ = win.notify(format!("已应用背景图片：{file_name}"), cx);
            }
            on_done(Some(path_str), cx);
        });
    })
    .detach();
}
