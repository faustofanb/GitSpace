//! GitSpace 聚合工作台 — 精简三栏空间架构（零按钮堆积，原生分段控件 + 下拉/右键菜单）。
//!
//! 四个专注模式通过原生 `SegmentedControl` 切换：
//! - 仓库总览：单行紧凑指标带 + 极简双列子仓卡片（每卡仅 2 入口 + 溢出/右键菜单）
//! - 分支与工作树：子仓轨 + 可搜索分支表（支持右键快捷操作）+ 按需展开建树与上下文优选/回滚
//! - 发布追踪：需求列表 + 跨仓产线发布状态矩阵（一键直达待优选分支）
//! - 空间治理：原生分段切换（条件清理 / 跨仓搜索 / 储藏 / Reflog），所有写操作后台异步执行

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use gitcomet_extension_api::{
    HostedAction, HostedMenuItem, RepositoryViewContext, SettingsTarget, ViewTarget,
};
use gitcomet_ui_kit::TextInputChanged;
use gitcomet_ui_kit::components::{
    Segment, SegmentedControl, TextInput, TextInputOptions,
};
use gitcomet_ui_kit::gpui::prelude::*;
use gitcomet_ui_kit::gpui::{
    App, AsyncApp, Bounds, ClipboardItem, ColorExt, Context, Entity, FontWeight, MouseButton,
    MouseDownEvent, Pixels, Point, SharedString, Subscription, WeakEntity, Window, div, px,
};
use gitcomet_ui_kit::icons::svg_icon;
use gitcomet_ui_kit::ui_scale::UiScale;
use gitspace_workspace::{
    BranchRichInfo, BranchVisibilityRule, CleanupCandidate, CleanupCriteria, CleanupKind,
    CommitChangedFile, CommitFilterQuery, CommitSummary, CreateWorktreeRequest,
    CrossRepoCommitHit, DeliveryState, ReflogEntry, RegisterRepoRequest, ReleaseMatrix, RemoteInfo,
    RepoOpOutcome, RepoSyncOutcome, StashEntry, TagInfo, WorktreeKind,
    batch_fetch_workspace, batch_pull_workspace, checkout_branch, cherry_pick_commits,
    clone_repo_into_workspace, compute_release_matrix, create_branch,
    create_recovery_branch_from_reflog, create_repo_tag, create_worktree_from_branch,
    delete_branch_safe, delete_repo_tag, execute_conditional_cleanup, fetch_repo,
    get_git_user_name, list_branch_rich_entries, list_commit_changed_files, list_reflog,
    list_repo_remotes, list_repo_tags, list_workspace_stashes, lock_worktree, merge_branch,
    preview_conditional_cleanup, prune_worktrees, pull_repo, push_branch_set_upstream, push_repo,
    push_repo_tag, query_filtered_commits, query_workspace_filtered_commits, rebase_onto_branch,
    register_repo_in_manifest, remove_repo_remote, remove_worktree_safe, rename_branch,
    resolve_editor_for_repo_kind, revert_commits, run_custom_command, run_worktree_setup_commands,
    save_stash, set_repo_remote, stash_action, sync_local_templates, unlock_worktree,
    unregister_repo_from_manifest,
};

use crate::design;
use crate::state::{
    GITSPACE_SIGNAL, GitSpaceState, build_open_with_app_items, build_terminal_and_command_items,
    build_terminal_and_command_items_for_repo, gitspace_state, prompt_and_switch_workspace,
    rebuild_codegraph_for, refresh_workspace_for, switch_to_workspace,
};
use crate::{AI_REVIEW_VIEW, SETTINGS_GOVERNANCE_PAGE, WORKSPACE_HUB_VIEW, extension_id};

#[derive(Clone, Copy, PartialEq, Eq)]
enum HubMode {
    Overview,
    Branches,
    Release,
    Governance,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum RepoCardFilter {
    All,
    DirtyOnly,
    NeedsSync,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum BranchSubTab {
    Branches,
    Worktrees,
    TagsRemotes,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum BranchFilter {
    All,
    Core,
    Pinned,
    Templates,
    Release,
    Tasks,
    Local,
    Remotes,
}

impl BranchFilter {
    fn label_zh(self) -> &'static str {
        match self {
            Self::All => "全部分支",
            Self::Core => "核心推荐",
            Self::Pinned => "仅置顶",
            Self::Templates => "模板分支",
            Self::Release => "发布分支",
            Self::Tasks => "需求分支",
            Self::Local => "本地分支",
            Self::Remotes => "远端分支",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum BranchMergeFilter {
    All,
    UnmergedOnly,
    MergedOnly,
}

impl BranchMergeFilter {
    fn label_zh(self) -> &'static str {
        match self {
            Self::All => "合并状态：不限",
            Self::UnmergedOnly => "仅未合入模板",
            Self::MergedOnly => "仅已合入模板",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum HubSplitKey {
    BranchRepoRail,
    BranchInspector,
    ReleaseReqRail,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum GovSubMode {
    Cleanup,
    Search,
    Stash,
    Reflog,
}

/// Calm, decluttered 3-Zone Spatial Workbench for multi-repo workspace management.
pub struct WorkspaceHubView {
    context: RepositoryViewContext,
    state_entity: Entity<GitSpaceState>,
    _observe: Subscription,
    _branch_search_sub: Subscription,
    _repo_search_sub: Subscription,
    mode: HubMode,
    gov_mode: GovSubMode,
    repo_filter: RepoCardFilter,
    repo_search_input: Entity<TextInput>,
    show_add_repo_drawer: bool,
    add_repo_url_input: Entity<TextInput>,
    add_repo_path_input: Entity<TextInput>,
    add_repo_id_input: Entity<TextInput>,
    add_repo_name_input: Entity<TextInput>,
    add_repo_tpl_input: Entity<TextInput>,
    show_open_dir_bar: bool,
    open_dir_input: Entity<TextInput>,
    selected_repo_id: Option<String>,
    selected_branch_name: Option<String>,
    branch_sub_tab: BranchSubTab,
    branch_filter: BranchFilter,
    branch_only_mine: bool,
    branch_merge_filter: BranchMergeFilter,
    branch_active_days: Option<u32>,
    branch_only_with_worktree: bool,
    branch_show_hidden_override: bool,
    collapsed_branch_groups: BTreeSet<String>,
    rich_branches: Vec<BranchRichInfo>,
    git_user_name: Option<String>,
    branch_search_input: Entity<TextInput>,
    show_create_wt_form: bool,
    new_wt_branch_input: Entity<TextInput>,
    run_setup_on_wt_create: bool,
    show_create_branch_form: bool,
    new_branch_name_input: Entity<TextInput>,
    show_rename_branch_form: bool,
    rename_branch_input: Entity<TextInput>,
    show_hide_prefix_form: bool,
    hide_prefix_input: Entity<TextInput>,
    worktree_scope_all_repos: bool,
    repo_tags: Vec<TagInfo>,
    repo_remotes: Vec<RemoteInfo>,
    new_tag_name_input: Entity<TextInput>,
    new_tag_msg_input: Entity<TextInput>,
    new_remote_name_input: Entity<TextInput>,
    new_remote_url_input: Entity<TextInput>,
    branch_commits: Vec<CommitSummary>,
    branch_commit_exclude_merges: bool,
    branch_commit_filter_input: Entity<TextInput>,
    expanded_commit_oid: Option<String>,
    expanded_commit_files: Vec<CommitChangedFile>,
    selected_commit_oids: BTreeSet<String>,
    selected_matrix_req: Option<String>,
    matrix: Option<ReleaseMatrix>,
    cleanup_prefix_input: Entity<TextInput>,
    cleanup_criteria: CleanupCriteria,
    cleanup_candidates: Vec<CleanupCandidate>,
    cleanup_selected_ids: BTreeSet<String>,
    allow_unmerged_delete: bool,
    search_input: Entity<TextInput>,
    search_author_input: Entity<TextInput>,
    search_path_input: Entity<TextInput>,
    search_since_days: Option<u32>,
    search_exclude_merges: bool,
    expanded_search_hit: Option<(String, String)>,
    expanded_search_files: Vec<CommitChangedFile>,
    search_hits: Vec<CrossRepoCommitHit>,
    stashes: Vec<StashEntry>,
    reflogs: Vec<ReflogEntry>,
    is_busy: bool,
    notice: Option<(bool, SharedString)>,
    op_outcomes: Vec<RepoOpOutcome>,
    sync_outcomes: Vec<RepoSyncOutcome>,
    pane_drag: Option<design::VerticalResizeDragState<HubSplitKey>>,
}

impl WorkspaceHubView {
    pub fn new(context: RepositoryViewContext, cx: &mut Context<Self>) -> Self {
        let state_entity = gitspace_state(cx);
        let workdir = context.repository.workdir().to_path_buf();
        let (cfg, needs_refresh) = {
            let s = state_entity.read(cx);
            (s.settings.clone(), s.workspace_for_path(&workdir).is_none())
        };
        if needs_refresh {
            refresh_workspace_for(&workdir, None, cx);
        }
        let observe = cx.observe(&state_entity, |this, _, cx| {
            this.sync_defaults_and_reload(cx);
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

        let open_dir_input = mk_input("输入聚合项目根目录（如 .../project/ifc/haomei）…", cx);
        let repo_search_input = mk_input("搜索子仓名称 / ID / 路径…", cx);
        let repo_search_sub =
            cx.subscribe(&repo_search_input, |_this, _, _: &TextInputChanged, cx| {
                cx.notify();
            });
        let add_repo_url_input = mk_input("克隆 URL（留空则仅注册本地已有 Git 目录）", cx);
        let add_repo_path_input = mk_input("相对目录名（如 ifc-wms-pda）", cx);
        let add_repo_id_input = mk_input("短 ID（如 wms-pda）", cx);
        let add_repo_name_input = mk_input("显示名称（如 WMS PDA）", cx);
        let add_repo_tpl_input = mk_input("上游模板分支（可选，如 develop）", cx);

        let branch_search_input = mk_input("搜索分支名 / 作者 / 提交摘要…", cx);
        let branch_search_sub =
            cx.subscribe(&branch_search_input, |_this, _, _: &TextInputChanged, cx| {
                cx.notify();
            });
        let new_wt_branch_input = mk_input("新分支名（例：feat/REQ-20261213-002__简称）", cx);
        let new_branch_name_input = mk_input("新分支名称（如 feat/wip-audit）", cx);
        let rename_branch_input = mk_input("输入重命名后的分支名称…", cx);
        let hide_prefix_input = mk_input("输入要隐藏的分支前缀（如 archive/、feat/）…", cx);
        let new_tag_name_input = mk_input("标签名（如 v2.4.0）", cx);
        let new_tag_msg_input = mk_input("附注说明（可选，留空创建轻量标签）", cx);
        let new_remote_name_input = mk_input("远端名（如 origin / backup）", cx);
        let new_remote_url_input = mk_input("远端仓库地址（HTTPS 或 SSH）", cx);
        let branch_commit_filter_input = mk_input("筛选提交摘要/作者…", cx);

        let cleanup_prefix_input = cx.new(|cx| {
            let mut inp = TextInput::new_inert(
                TextInputOptions {
                    placeholder: "分支前缀（默认 praxis/，留空匹配所有非保护分支）".into(),
                    ..TextInputOptions::default()
                },
                cx,
            );
            if !cfg.cleanup_branch_prefix.is_empty() {
                inp.set_text(cfg.cleanup_branch_prefix.clone(), cx);
            }
            inp
        });
        let search_input = mk_input("提交信息关键字…", cx);
        let search_author_input = mk_input("作者名（留空不限）", cx);
        let search_path_input = mk_input("路径过滤（如 lamp-mes/）", cx);

        let cleanup_criteria = CleanupCriteria {
            branch_prefix: cfg.cleanup_branch_prefix,
            only_merged: true,
            only_clean_worktrees: true,
            older_than_days: (cfg.cleanup_default_days > 0).then_some(cfg.cleanup_default_days),
            include_empty_shells: true,
            include_detached_orphans: true,
        };

        let (initial_mode, initial_branch_tab) =
            match std::env::var("GITSPACE_INITIAL_HUB_MODE").ok().as_deref() {
                Some("branches") => (HubMode::Branches, BranchSubTab::Branches),
                Some("worktrees") => (HubMode::Branches, BranchSubTab::Worktrees),
                Some("tags") => (HubMode::Branches, BranchSubTab::TagsRemotes),
                Some("release") => (HubMode::Release, BranchSubTab::Branches),
                Some("governance") => (HubMode::Governance, BranchSubTab::Branches),
                _ => (HubMode::Overview, BranchSubTab::Branches),
            };

        let mut view = Self {
            context,
            state_entity,
            _observe: observe,
            _branch_search_sub: branch_search_sub,
            _repo_search_sub: repo_search_sub,
            mode: initial_mode,
            gov_mode: GovSubMode::Cleanup,
            pane_drag: None,
            repo_filter: RepoCardFilter::All,
            repo_search_input,
            show_add_repo_drawer: false,
            add_repo_url_input,
            add_repo_path_input,
            add_repo_id_input,
            add_repo_name_input,
            add_repo_tpl_input,
            show_open_dir_bar: false,
            open_dir_input,
            selected_repo_id: None,
            selected_branch_name: None,
            branch_sub_tab: initial_branch_tab,
            branch_filter: BranchFilter::Core,
            branch_only_mine: cfg.branch_visibility.default_only_mine,
            branch_merge_filter: BranchMergeFilter::All,
            branch_active_days: cfg.branch_visibility.default_active_days,
            branch_only_with_worktree: false,
            branch_show_hidden_override: false,
            collapsed_branch_groups: BTreeSet::new(),
            rich_branches: Vec::new(),
            git_user_name: None,
            branch_search_input,
            show_create_wt_form: false,
            new_wt_branch_input,
            run_setup_on_wt_create: false,
            show_create_branch_form: false,
            new_branch_name_input,
            show_rename_branch_form: false,
            rename_branch_input,
            show_hide_prefix_form: false,
            hide_prefix_input,
            worktree_scope_all_repos: true,
            repo_tags: Vec::new(),
            repo_remotes: Vec::new(),
            new_tag_name_input,
            new_tag_msg_input,
            new_remote_name_input,
            new_remote_url_input,
            branch_commits: Vec::new(),
            branch_commit_exclude_merges: false,
            branch_commit_filter_input,
            expanded_commit_oid: None,
            expanded_commit_files: Vec::new(),
            selected_commit_oids: BTreeSet::new(),
            selected_matrix_req: None,
            matrix: None,
            cleanup_prefix_input,
            cleanup_criteria,
            cleanup_candidates: Vec::new(),
            cleanup_selected_ids: BTreeSet::new(),
            allow_unmerged_delete: false,
            search_input,
            search_author_input,
            search_path_input,
            search_since_days: None,
            search_exclude_merges: false,
            expanded_search_hit: None,
            expanded_search_files: Vec::new(),
            search_hits: Vec::new(),
            stashes: Vec::new(),
            reflogs: Vec::new(),
            is_busy: false,
            notice: None,
            op_outcomes: Vec::new(),
            sync_outcomes: Vec::new(),
        };
        view.sync_defaults_and_reload(cx);
        view
    }

    fn active_workspace(&self, cx: &App) -> Option<crate::state::CachedWorkspace> {
        let workdir = self.context.repository.workdir();
        self.state_entity.read(cx).workspace_for_path(workdir).cloned()
    }

    fn sync_defaults_and_reload(&mut self, cx: &mut Context<Self>) {
        let Some(ws) = self.active_workspace(cx) else {
            cx.notify();
            return;
        };
        if self.selected_repo_id.is_none() {
            self.selected_repo_id = ws.config.repositories.first().map(|r| r.id.clone());
        }
        if self.selected_branch_name.is_none() {
            if let Some(ref rid) = self.selected_repo_id {
                if let Some(repo) = ws.config.find_repo(rid) {
                    self.selected_branch_name = repo
                        .default_branch
                        .clone()
                        .or_else(|| repo.template_branches.first().cloned());
                }
            }
        }
        if self.selected_matrix_req.is_none() {
            self.selected_matrix_req = self.state_entity.read(cx).active_req_id(&ws);
        }
        self.reload_active_mode_async(cx);
    }

    fn reload_active_mode_async(&mut self, cx: &mut Context<Self>) {
        let Some(ws) = self.active_workspace(cx) else {
            cx.notify();
            return;
        };
        let mode = self.mode;
        let sub_tab = self.branch_sub_tab;
        let gov_mode = self.gov_mode;
        let repo_id = self
            .selected_repo_id
            .clone()
            .unwrap_or_else(|| "backend".to_string());
        let branch_opt = self.selected_branch_name.clone();
        let exclude_merges = self.branch_commit_exclude_merges;
        let cm_grep = self.branch_commit_filter_input.read(cx).text().trim().to_string();
        let req_opt = self
            .selected_matrix_req
            .clone()
            .or_else(|| self.state_entity.read(cx).active_req_id(&ws));
        cx.notify();

        cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            let (commits, rich_br, user_name, tags, remotes, mat, stashes, reflogs) = cx
                .background_executor()
                .spawn(async move {
                    let repo_cfg = ws.config.find_repo(&repo_id).cloned();
                    let commits = if mode == HubMode::Branches && sub_tab == BranchSubTab::Branches {
                        repo_cfg
                            .as_ref()
                            .and_then(|r| {
                                query_filtered_commits(
                                    &r.abs_path,
                                    &CommitFilterQuery {
                                        branch_or_scope: branch_opt.clone(),
                                        message_grep: (!cm_grep.is_empty()).then_some(cm_grep),
                                        exclude_merges,
                                        limit: 25,
                                        ..Default::default()
                                    },
                                )
                                .ok()
                            })
                            .map(|rows| {
                                rows.into_iter()
                                    .map(|e| CommitSummary {
                                        oid: e.oid,
                                        short_oid: e.short_oid,
                                        subject: e.subject,
                                        author: e.author,
                                        date: e.relative_time,
                                    })
                                    .collect()
                            })
                            .unwrap_or_default()
                    } else {
                        Vec::new()
                    };
                    let rich_br = if mode == HubMode::Branches && sub_tab == BranchSubTab::Branches {
                        repo_cfg
                            .as_ref()
                            .and_then(|r| list_branch_rich_entries(r).ok())
                            .unwrap_or_default()
                    } else {
                        Vec::new()
                    };
                    let user_name = repo_cfg
                        .as_ref()
                        .and_then(|r| get_git_user_name(&r.abs_path));
                    let (tags, remotes) =
                        if mode == HubMode::Branches && sub_tab == BranchSubTab::TagsRemotes {
                            let t = repo_cfg
                                .as_ref()
                                .and_then(|r| list_repo_tags(&r.abs_path, 80).ok())
                                .unwrap_or_default();
                            let rm = repo_cfg
                                .as_ref()
                                .and_then(|r| list_repo_remotes(&r.abs_path).ok())
                                .unwrap_or_default();
                            (t, rm)
                        } else {
                            (Vec::new(), Vec::new())
                        };
                    let mat = if mode == HubMode::Release {
                        req_opt
                            .as_deref()
                            .and_then(|r| compute_release_matrix(&ws.config, r).ok())
                    } else {
                        None
                    };
                    let stashes = if mode == HubMode::Governance && gov_mode == GovSubMode::Stash {
                        list_workspace_stashes(&ws.config)
                    } else {
                        Vec::new()
                    };
                    let reflogs = if mode == HubMode::Governance && gov_mode == GovSubMode::Reflog {
                        repo_cfg
                            .as_ref()
                            .and_then(|r| list_reflog(&r.abs_path, 20).ok())
                            .unwrap_or_default()
                    } else {
                        Vec::new()
                    };
                    (commits, rich_br, user_name, tags, remotes, mat, stashes, reflogs)
                })
                .await;

            let _ = this.update(cx, |this, cx| {
                if user_name.is_some() {
                    this.git_user_name = user_name;
                }
                if mode == HubMode::Branches && sub_tab == BranchSubTab::Branches {
                    this.branch_commits = commits;
                    this.rich_branches = rich_br;
                }
                if mode == HubMode::Branches && sub_tab == BranchSubTab::TagsRemotes {
                    this.repo_tags = tags;
                    this.repo_remotes = remotes;
                }
                if mode == HubMode::Release {
                    this.matrix = mat;
                }
                if mode == HubMode::Governance && gov_mode == GovSubMode::Stash {
                    this.stashes = stashes;
                }
                if mode == HubMode::Governance && gov_mode == GovSubMode::Reflog {
                    this.reflogs = reflogs;
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn switch_mode(&mut self, mode: HubMode, cx: &mut Context<Self>) {
        self.mode = mode;
        self.notice = None;
        if mode == HubMode::Governance && self.gov_mode == GovSubMode::Cleanup {
            self.run_cleanup_preview(cx);
        } else {
            self.reload_active_mode_async(cx);
        }
    }

    fn open_aggregate_directory(&mut self, dir: PathBuf, cx: &mut Context<Self>) {
        let preserve = extension_id()
            .contribution(WORKSPACE_HUB_VIEW)
            .ok()
            .map(ViewTarget::Extension);
        self.show_open_dir_bar = false;
        match switch_to_workspace(dir, &self.context.window, preserve, cx) {
            Ok(msg) => {
                self.notice = Some((true, msg.into()));
            }
            Err(err) => {
                self.notice = Some((false, err.into()));
            }
        }
        cx.notify();
    }

    fn run_batch_fetch(&mut self, cx: &mut Context<Self>) {
        let Some(ws) = self.active_workspace(cx) else { return };
        self.is_busy = true;
        self.notice = Some((true, "正在后台执行全仓 Fetch…".into()));
        cx.notify();
        cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            let res = cx
                .background_executor()
                .spawn(async move { batch_fetch_workspace(&ws.config) })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.is_busy = false;
                let ok = res.iter().filter(|r| r.ok).count();
                this.notice = Some((ok == res.len(), format!("全仓 Fetch 完成：{ok}/{} 仓成功", res.len()).into()));
                this.op_outcomes = res;
                refresh_workspace_for(this.context.repository.workdir(), None, cx);
                cx.notify();
            });
        })
        .detach();
    }

    fn run_batch_pull(&mut self, cx: &mut Context<Self>) {
        let Some(ws) = self.active_workspace(cx) else { return };
        let mode = self.state_entity.read(cx).settings.pull_mode;
        self.is_busy = true;
        self.notice = Some((true, format!("正在后台执行全仓 Pull（{}）…", mode.label_zh()).into()));
        cx.notify();
        cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            let res = cx
                .background_executor()
                .spawn(async move { batch_pull_workspace(&ws.config, mode) })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.is_busy = false;
                let ok = res.iter().filter(|r| r.ok).count();
                this.notice = Some((ok == res.len(), format!("全仓 Pull 完成：{ok}/{} 仓成功", res.len()).into()));
                this.op_outcomes = res;
                refresh_workspace_for(this.context.repository.workdir(), None, cx);
                cx.notify();
            });
        })
        .detach();
    }

    fn run_template_sync(&mut self, fetch_remote: bool, cx: &mut Context<Self>) {
        let Some(ws) = self.active_workspace(cx) else { return };
        self.is_busy = true;
        self.notice = Some((true, "正在后台同步上游模板 → 本地模板…".into()));
        cx.notify();
        cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            let res = cx
                .background_executor()
                .spawn(async move { sync_local_templates(&ws.config, None, fetch_remote) })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.is_busy = false;
                match res {
                    Ok(outcomes) => {
                        let updated = outcomes
                            .iter()
                            .filter(|o| o.status == gitspace_workspace::SyncStatus::Updated)
                            .count();
                        this.notice = Some((
                            true,
                            format!("模板同步完成：{updated}/{} 仓已更新", outcomes.len()).into(),
                        ));
                        this.sync_outcomes = outcomes;
                        refresh_workspace_for(this.context.repository.workdir(), None, cx);
                    }
                    Err(e) => {
                        this.notice = Some((false, format!("模板同步失败：{e}").into()));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn run_repo_op_async(
        &mut self,
        label: &'static str,
        work: impl FnOnce() -> RepoOpOutcome + Send + 'static,
        refresh_ws: bool,
        cx: &mut Context<Self>,
    ) {
        self.is_busy = true;
        self.notice = Some((true, format!("正在后台执行 {label}…").into()));
        cx.notify();
        cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            let outcome = cx.background_executor().spawn(async move { work() }).await;
            let _ = this.update(cx, |this, cx| {
                this.is_busy = false;
                this.notice = Some((
                    outcome.ok,
                    format!("[{}] {}", outcome.repo_id, outcome.message).into(),
                ));
                if refresh_ws {
                    refresh_workspace_for(this.context.repository.workdir(), None, cx);
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn run_checkout_async(&mut self, repo_dir: PathBuf, branch: String, cx: &mut Context<Self>) {
        self.is_busy = true;
        self.notice = Some((true, format!("正在检出分支 {branch}…").into()));
        cx.notify();
        cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            let res = cx
                .background_executor()
                .spawn(async move { checkout_branch(&repo_dir, &branch).map(|_| branch) })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.is_busy = false;
                match res {
                    Ok(br) => {
                        this.notice = Some((true, format!("已检出分支：{br}").into()));
                        refresh_workspace_for(this.context.repository.workdir(), None, cx);
                    }
                    Err(e) => {
                        this.notice = Some((false, format!("检出失败：{e}").into()));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn run_merge_async(
        &mut self,
        repo_id: String,
        repo_dir: PathBuf,
        branch: String,
        cx: &mut Context<Self>,
    ) {
        self.run_repo_op_async(
            "合并分支",
            move || merge_branch(&repo_id, &repo_dir, &branch, false),
            true,
            cx,
        );
    }

    fn run_create_worktree(&mut self, cx: &mut Context<Self>) {
        let Some(ws) = self.active_workspace(cx) else { return };
        let Some(repo_id) = self.selected_repo_id.clone() else { return };
        let Some(base_branch) = self.selected_branch_name.clone() else {
            self.notice = Some((false, "请先选择一条基准分支".into()));
            cx.notify();
            return;
        };
        let new_branch = self.new_wt_branch_input.read(cx).text().trim().to_string();
        if new_branch.is_empty() {
            self.notice = Some((false, "请输入新工作树分支名称".into()));
            cx.notify();
            return;
        }
        let slug = new_branch
            .strip_prefix("praxis/")
            .unwrap_or(&new_branch)
            .replace('/', "_");
        let target_dir = ws.config.worktree_root.join(&slug).join(format!("{slug}__{repo_id}"));
        let copy_local = self.state_entity.read(cx).settings.copy_local_files_on_worktree_create;
        let run_setup = self.run_setup_on_wt_create;
        let repo_cfg_opt = ws.config.find_repo(&repo_id).cloned();
        self.is_busy = true;
        self.notice = Some((true, format!("正在基于 {base_branch} 创建工作树…").into()));
        cx.notify();
        cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            let res = cx
                .background_executor()
                .spawn(async move {
                    let out = create_worktree_from_branch(
                        &ws.config,
                        &CreateWorktreeRequest {
                            repo_id,
                            base_branch,
                            new_branch,
                            target_dir,
                            copy_local_files: copy_local,
                        },
                    )?;
                    let mut setup_ok = 0usize;
                    let mut setup_total = 0usize;
                    if run_setup {
                        if let Some(rcfg) = repo_cfg_opt {
                            let outs = run_worktree_setup_commands(&rcfg, &out.worktree_path);
                            setup_total = outs.len();
                            setup_ok = outs.iter().filter(|o| o.ok).count();
                        }
                    }
                    Ok::<_, gitspace_workspace::WorkspaceError>((out, setup_ok, setup_total))
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.is_busy = false;
                match res {
                    Ok((out, setup_ok, setup_total)) => {
                        this.new_wt_branch_input.update(cx, |i, cx| i.set_text("", cx));
                        this.show_create_wt_form = false;
                        let setup_note = if setup_total > 0 {
                            format!(" · 初始化脚本 {setup_ok}/{setup_total} 成功")
                        } else {
                            String::new()
                        };
                        this.notice = Some((
                            true,
                            format!(
                                "已创建工作树 {}（复制 {} 个本地配置{setup_note}）",
                                out.branch,
                                out.copied_local_files.len()
                            )
                            .into(),
                        ));
                        refresh_workspace_for(this.context.repository.workdir(), None, cx);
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

    /// Add/clone a sub-repository into the active workspace and register it in `praxis.toml`.
    fn run_add_or_clone_repo(&mut self, cx: &mut Context<Self>) {
        let Some(ws) = self.active_workspace(cx) else { return };
        let url = self.add_repo_url_input.read(cx).text().trim().to_string();
        let rel_path = self.add_repo_path_input.read(cx).text().trim().to_string();
        let id = self.add_repo_id_input.read(cx).text().trim().to_string();
        let name = self.add_repo_name_input.read(cx).text().trim().to_string();
        let tpl = self.add_repo_tpl_input.read(cx).text().trim().to_string();
        if rel_path.is_empty() {
            self.notice = Some((false, "请填写子仓相对目录名（如 ifc-wms-pda）".into()));
            cx.notify();
            return;
        }
        let repo_id = if id.is_empty() { rel_path.clone() } else { id };
        let repo_name = if name.is_empty() { repo_id.clone() } else { name };
        let root_dir = ws.config.root_dir.clone();
        self.is_busy = true;
        self.notice = Some((
            true,
            if url.is_empty() {
                format!("正在注册本地子仓 {repo_id}…").into()
            } else {
                format!("正在克隆并注册子仓 {repo_id}…").into()
            },
        ));
        cx.notify();

        cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            let res = cx
                .background_executor()
                .spawn(async move {
                    if !url.is_empty() {
                        clone_repo_into_workspace(
                            &root_dir,
                            &url,
                            &rel_path,
                            (!tpl.is_empty()).then_some(tpl.as_str()),
                        )?;
                    } else if !root_dir.join(&rel_path).join(".git").exists() {
                        return Err(gitspace_workspace::WorkspaceError::SafetyBlocked(format!(
                            "本地目录 {} 不是有效 Git 仓库（如需克隆请填写 URL）",
                            root_dir.join(&rel_path).display()
                        )));
                    }
                    register_repo_in_manifest(
                        &root_dir,
                        &RegisterRepoRequest {
                            id: repo_id.clone(),
                            name: repo_name,
                            kind: "git".to_string(),
                            rel_path,
                            default_branch: Some("local".to_string()),
                            template_branches: if tpl.is_empty() { Vec::new() } else { vec![tpl] },
                            release_branches: Vec::new(),
                        },
                    )?;
                    Ok::<_, gitspace_workspace::WorkspaceError>(repo_id)
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.is_busy = false;
                match res {
                    Ok(rid) => {
                        this.show_add_repo_drawer = false;
                        this.add_repo_url_input.update(cx, |i, cx| i.set_text("", cx));
                        this.add_repo_path_input.update(cx, |i, cx| i.set_text("", cx));
                        this.add_repo_id_input.update(cx, |i, cx| i.set_text("", cx));
                        this.add_repo_name_input.update(cx, |i, cx| i.set_text("", cx));
                        this.add_repo_tpl_input.update(cx, |i, cx| i.set_text("", cx));
                        this.notice = Some((true, format!("已成功纳管子仓：{rid}").into()));
                        refresh_workspace_for(this.context.repository.workdir(), None, cx);
                    }
                    Err(e) => {
                        this.notice = Some((false, format!("添加子仓失败：{e}").into()));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn run_unregister_repo(&mut self, repo_id: String, cx: &mut Context<Self>) {
        let Some(ws) = self.active_workspace(cx) else { return };
        let root_dir = ws.config.root_dir.clone();
        self.is_busy = true;
        cx.notify();
        cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            let res = cx
                .background_executor()
                .spawn(async move { unregister_repo_from_manifest(&root_dir, &repo_id).map(|ok| (ok, repo_id)) })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.is_busy = false;
                match res {
                    Ok((true, rid)) => {
                        this.notice = Some((true, format!("已从工作区清单注销子仓 {rid}（磁盘文件已保留）").into()));
                        refresh_workspace_for(this.context.repository.workdir(), None, cx);
                    }
                    Ok((false, rid)) => {
                        this.notice = Some((false, format!("未在工作区清单中找到子仓 {rid}").into()));
                    }
                    Err(e) => {
                        this.notice = Some((false, format!("注销失败：{e}").into()));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn run_create_branch(&mut self, checkout_now: bool, cx: &mut Context<Self>) {
        let Some(ws) = self.active_workspace(cx) else { return };
        let Some(repo_id) = self.selected_repo_id.clone() else { return };
        let Some(repo) = ws.config.find_repo(&repo_id).cloned() else { return };
        let new_br = self.new_branch_name_input.read(cx).text().trim().to_string();
        if new_br.is_empty() {
            self.notice = Some((false, "请输入新分支名称".into()));
            cx.notify();
            return;
        }
        let base_opt = self.selected_branch_name.clone();
        self.is_busy = true;
        cx.notify();
        cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            let res = cx
                .background_executor()
                .spawn(async move { create_branch(&repo.abs_path, &new_br, base_opt.as_deref(), checkout_now) })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.is_busy = false;
                match res {
                    Ok(out) => {
                        this.show_create_branch_form = false;
                        this.new_branch_name_input.update(cx, |i, cx| i.set_text("", cx));
                        this.notice = Some((true, out.message.into()));
                        refresh_workspace_for(this.context.repository.workdir(), None, cx);
                        this.reload_active_mode_async(cx);
                    }
                    Err(e) => {
                        this.notice = Some((false, format!("新建分支失败：{e}").into()));
                        cx.notify();
                    }
                }
            });
        })
        .detach();
    }

    fn run_rename_branch(&mut self, cx: &mut Context<Self>) {
        let Some(ws) = self.active_workspace(cx) else { return };
        let Some(repo_id) = self.selected_repo_id.clone() else { return };
        let Some(repo) = ws.config.find_repo(&repo_id).cloned() else { return };
        let Some(old_br) = self.selected_branch_name.clone() else { return };
        let new_br = self.rename_branch_input.read(cx).text().trim().to_string();
        if new_br.is_empty() || new_br == old_br {
            self.notice = Some((false, "请输入新的分支名称".into()));
            cx.notify();
            return;
        }
        self.is_busy = true;
        cx.notify();
        cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            let new_c = new_br.clone();
            let res = cx
                .background_executor()
                .spawn(async move { rename_branch(&repo.abs_path, &old_br, &new_br) })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.is_busy = false;
                match res {
                    Ok(out) => {
                        this.show_rename_branch_form = false;
                        this.selected_branch_name = Some(new_c);
                        this.rename_branch_input.update(cx, |i, cx| i.set_text("", cx));
                        this.notice = Some((true, out.message.into()));
                        refresh_workspace_for(this.context.repository.workdir(), None, cx);
                        this.reload_active_mode_async(cx);
                    }
                    Err(e) => {
                        this.notice = Some((false, format!("重命名失败：{e}").into()));
                        cx.notify();
                    }
                }
            });
        })
        .detach();
    }

    fn run_delete_branch(&mut self, repo_id: String, branch_name: String, force: bool, cx: &mut Context<Self>) {
        let Some(ws) = self.active_workspace(cx) else { return };
        let Some(repo) = ws.config.find_repo(&repo_id).cloned() else { return };
        let extra = self.state_entity.read(cx).settings.protected_branches.clone();
        self.is_busy = true;
        cx.notify();
        cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            let res = cx
                .background_executor()
                .spawn(async move { delete_branch_safe(&repo, &branch_name, force, &extra) })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.is_busy = false;
                match res {
                    Ok(out) => {
                        this.notice = Some((true, out.message.into()));
                        refresh_workspace_for(this.context.repository.workdir(), None, cx);
                        this.reload_active_mode_async(cx);
                    }
                    Err(e) => {
                        this.notice = Some((false, format!("删除分支失败：{e}").into()));
                        cx.notify();
                    }
                }
            });
        })
        .detach();
    }

    fn run_rebase_async(&mut self, repo_dir: PathBuf, onto: String, cx: &mut Context<Self>) {
        self.is_busy = true;
        self.notice = Some((true, format!("正在变基到 {onto}…").into()));
        cx.notify();
        cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            let res = cx
                .background_executor()
                .spawn(async move { rebase_onto_branch(&repo_dir, &onto) })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.is_busy = false;
                match res {
                    Ok(out) => {
                        this.notice = Some((out.ok, out.message.into()));
                        refresh_workspace_for(this.context.repository.workdir(), None, cx);
                        this.reload_active_mode_async(cx);
                    }
                    Err(e) => {
                        this.notice = Some((false, format!("变基失败：{e}").into()));
                        cx.notify();
                    }
                }
            });
        })
        .detach();
    }

    fn run_push_upstream_async(&mut self, repo_dir: PathBuf, branch: String, cx: &mut Context<Self>) {
        self.is_busy = true;
        self.notice = Some((true, format!("正在推送 {branch} 并绑定上游…").into()));
        cx.notify();
        cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            let res = cx
                .background_executor()
                .spawn(async move { push_branch_set_upstream(&repo_dir, "origin", &branch) })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.is_busy = false;
                match res {
                    Ok(out) => {
                        this.notice = Some((true, out.message.into()));
                        this.reload_active_mode_async(cx);
                    }
                    Err(e) => {
                        this.notice = Some((false, format!("推送失败：{e}").into()));
                        cx.notify();
                    }
                }
            });
        })
        .detach();
    }

    fn toggle_branch_pin(&mut self, repo_key: String, branch: String, cx: &mut Context<Self>) {
        let pinned = self.state_entity.update(cx, |s, cx| {
            let res = s.settings.branch_visibility.toggle_pin(&repo_key, &branch);
            let _ = s.save_settings();
            cx.notify();
            res
        });
        self.notice = Some((
            true,
            if pinned {
                format!("已置顶分支：{branch}").into()
            } else {
                format!("已取消置顶：{branch}").into()
            },
        ));
        cx.notify();
    }

    fn toggle_branch_hidden(&mut self, repo_key: String, branch: String, cx: &mut Context<Self>) {
        let hidden = self.state_entity.update(cx, |s, cx| {
            let res = s.settings.branch_visibility.toggle_hide_branch(&repo_key, &branch);
            let _ = s.save_settings();
            cx.notify();
            res
        });
        self.notice = Some((
            true,
            if hidden {
                format!("已隐藏分支：{branch}（可在「显隐规则」中随时恢复）").into()
            } else {
                format!("已恢复显示分支：{branch}").into()
            },
        ));
        cx.notify();
    }

    fn add_hidden_prefix_rule(&mut self, prefix: String, cx: &mut Context<Self>) {
        let p = prefix.trim().to_string();
        if p.is_empty() {
            return;
        }
        let added = self.state_entity.update(cx, |s, cx| {
            let ok = s.settings.branch_visibility.add_hidden_prefix(&p);
            let _ = s.save_settings();
            cx.notify();
            ok
        });
        self.show_hide_prefix_form = false;
        self.hide_prefix_input.update(cx, |i, cx| i.set_text("", cx));
        if added {
            self.notice = Some((true, format!("已添加隐藏前缀规则：{p}").into()));
        }
        cx.notify();
    }

    fn toggle_expand_commit(&mut self, repo_dir: PathBuf, oid: String, cx: &mut Context<Self>) {
        if self.expanded_commit_oid.as_deref() == Some(oid.as_str()) {
            self.expanded_commit_oid = None;
            self.expanded_commit_files.clear();
            cx.notify();
            return;
        }
        self.expanded_commit_oid = Some(oid.clone());
        self.expanded_commit_files.clear();
        cx.notify();
        cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            let files = cx
                .background_executor()
                .spawn(async move { list_commit_changed_files(&repo_dir, &oid).unwrap_or_default() })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.expanded_commit_files = files;
                cx.notify();
            });
        })
        .detach();
    }

    fn toggle_expand_search_hit(&mut self, repo_id: String, repo_dir: PathBuf, oid: String, cx: &mut Context<Self>) {
        let key = (repo_id, oid.clone());
        if self.expanded_search_hit.as_ref() == Some(&key) {
            self.expanded_search_hit = None;
            self.expanded_search_files.clear();
            cx.notify();
            return;
        }
        self.expanded_search_hit = Some(key);
        self.expanded_search_files.clear();
        cx.notify();
        cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            let files = cx
                .background_executor()
                .spawn(async move { list_commit_changed_files(&repo_dir, &oid).unwrap_or_default() })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.expanded_search_files = files;
                cx.notify();
            });
        })
        .detach();
    }

    fn run_worktree_lock_toggle(&mut self, repo_dir: PathBuf, wt_path: PathBuf, locked: bool, cx: &mut Context<Self>) {
        self.is_busy = true;
        cx.notify();
        cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            let res = cx
                .background_executor()
                .spawn(async move {
                    if locked {
                        unlock_worktree(&repo_dir, &wt_path)
                    } else {
                        lock_worktree(&repo_dir, &wt_path, Some("GitSpace 工作树保护锁"))
                    }
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.is_busy = false;
                match res {
                    Ok(out) => {
                        this.notice = Some((true, out.message.into()));
                        refresh_workspace_for(this.context.repository.workdir(), None, cx);
                    }
                    Err(e) => {
                        this.notice = Some((false, format!("工作树锁操作失败：{e}").into()));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn run_worktree_remove(&mut self, repo_dir: PathBuf, wt_path: PathBuf, branch: Option<String>, force: bool, cx: &mut Context<Self>) {
        self.is_busy = true;
        cx.notify();
        cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            let res = cx
                .background_executor()
                .spawn(async move { remove_worktree_safe(&repo_dir, &wt_path, force, branch.as_deref()) })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.is_busy = false;
                match res {
                    Ok(out) => {
                        this.notice = Some((true, out.message.into()));
                        refresh_workspace_for(this.context.repository.workdir(), None, cx);
                    }
                    Err(e) => {
                        this.notice = Some((false, format!("移除工作树失败：{e}").into()));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn run_worktree_prune(&mut self, repo_dir: PathBuf, cx: &mut Context<Self>) {
        self.is_busy = true;
        cx.notify();
        cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            let res = cx
                .background_executor()
                .spawn(async move { prune_worktrees(&repo_dir) })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.is_busy = false;
                match res {
                    Ok(out) => {
                        this.notice = Some((true, out.message.into()));
                        refresh_workspace_for(this.context.repository.workdir(), None, cx);
                    }
                    Err(e) => {
                        this.notice = Some((false, format!("清理失效工作树失败：{e}").into()));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn run_create_tag(&mut self, cx: &mut Context<Self>) {
        let Some(ws) = self.active_workspace(cx) else { return };
        let Some(repo_id) = self.selected_repo_id.clone() else { return };
        let Some(repo) = ws.config.find_repo(&repo_id).cloned() else { return };
        let name = self.new_tag_name_input.read(cx).text().trim().to_string();
        let msg = self.new_tag_msg_input.read(cx).text().trim().to_string();
        if name.is_empty() {
            self.notice = Some((false, "请输入标签名".into()));
            cx.notify();
            return;
        }
        self.is_busy = true;
        cx.notify();
        cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            let res = cx
                .background_executor()
                .spawn(async move {
                    create_repo_tag(
                        &repo.abs_path,
                        &name,
                        None,
                        (!msg.is_empty()).then_some(msg.as_str()),
                    )
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.is_busy = false;
                match res {
                    Ok(out) => {
                        this.new_tag_name_input.update(cx, |i, cx| i.set_text("", cx));
                        this.new_tag_msg_input.update(cx, |i, cx| i.set_text("", cx));
                        this.notice = Some((true, out.message.into()));
                        this.reload_active_mode_async(cx);
                    }
                    Err(e) => {
                        this.notice = Some((false, format!("创建标签失败：{e}").into()));
                        cx.notify();
                    }
                }
            });
        })
        .detach();
    }

    fn run_save_remote(&mut self, cx: &mut Context<Self>) {
        let Some(ws) = self.active_workspace(cx) else { return };
        let Some(repo_id) = self.selected_repo_id.clone() else { return };
        let Some(repo) = ws.config.find_repo(&repo_id).cloned() else { return };
        let name = self.new_remote_name_input.read(cx).text().trim().to_string();
        let url = self.new_remote_url_input.read(cx).text().trim().to_string();
        if name.is_empty() || url.is_empty() {
            self.notice = Some((false, "远端名与 URL 均不能为空".into()));
            cx.notify();
            return;
        }
        self.is_busy = true;
        cx.notify();
        cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            let res = cx
                .background_executor()
                .spawn(async move { set_repo_remote(&repo.abs_path, &name, &url) })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.is_busy = false;
                match res {
                    Ok(out) => {
                        this.new_remote_name_input.update(cx, |i, cx| i.set_text("", cx));
                        this.new_remote_url_input.update(cx, |i, cx| i.set_text("", cx));
                        this.notice = Some((true, out.message.into()));
                        this.reload_active_mode_async(cx);
                    }
                    Err(e) => {
                        this.notice = Some((false, format!("保存远端失败：{e}").into()));
                        cx.notify();
                    }
                }
            });
        })
        .detach();
    }

    fn run_commit_batch_action(&mut self, is_revert: bool, cx: &mut Context<Self>) {
        let Some(ws) = self.active_workspace(cx) else { return };
        let Some(repo_id) = self.selected_repo_id.clone() else { return };
        let Some(repo) = ws.config.find_repo(&repo_id).cloned() else { return };
        let commits: Vec<String> = self
            .branch_commits
            .iter()
            .rev()
            .filter(|c| self.selected_commit_oids.contains(&c.oid))
            .map(|c| c.oid.clone())
            .collect();
        if commits.is_empty() {
            self.notice = Some((false, "请先勾选至少一条提交记录".into()));
            cx.notify();
            return;
        }
        self.is_busy = true;
        self.notice = Some((true, if is_revert { "正在执行回滚…" } else { "正在执行优选…" }.into()));
        cx.notify();
        cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            let outcome = cx
                .background_executor()
                .spawn(async move {
                    if is_revert {
                        revert_commits(&repo.id, &repo.abs_path, &commits)
                    } else {
                        cherry_pick_commits(&repo.id, &repo.abs_path, &commits)
                    }
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.is_busy = false;
                this.notice = Some((outcome.ok, outcome.message.clone().into()));
                this.selected_commit_oids.clear();
                refresh_workspace_for(this.context.repository.workdir(), None, cx);
                this.reload_active_mode_async(cx);
            });
        })
        .detach();
    }

    fn run_cleanup_preview(&mut self, cx: &mut Context<Self>) {
        let Some(ws) = self.active_workspace(cx) else { return };
        self.cleanup_criteria.branch_prefix =
            self.cleanup_prefix_input.read(cx).text().trim().to_string();
        let criteria = self.cleanup_criteria.clone();
        let protected = self.state_entity.read(cx).settings.protected_branches.clone();
        self.is_busy = true;
        cx.notify();
        cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            let res = cx
                .background_executor()
                .spawn(async move { preview_conditional_cleanup(&ws.config, &criteria, &protected) })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.is_busy = false;
                match res {
                    Ok(list) => {
                        this.cleanup_selected_ids = list.iter().map(|c| c.id.clone()).collect();
                        this.notice = Some((
                            true,
                            format!("命中 {} 项可清理目标（受保护分支已自动排除）", list.len()).into(),
                        ));
                        this.cleanup_candidates = list;
                    }
                    Err(e) => {
                        this.notice = Some((false, format!("扫描失败：{e}").into()));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn run_cleanup_execute(&mut self, cx: &mut Context<Self>) {
        let chosen: Vec<CleanupCandidate> = self
            .cleanup_candidates
            .iter()
            .filter(|c| self.cleanup_selected_ids.contains(&c.id))
            .cloned()
            .collect();
        if chosen.is_empty() {
            self.notice = Some((false, "请先勾选至少一项待清理目标".into()));
            cx.notify();
            return;
        }
        let allow_unmerged = self.allow_unmerged_delete;
        self.is_busy = true;
        self.notice = Some((true, format!("正在后台安全清理 {} 项…", chosen.len()).into()));
        cx.notify();
        cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            let res = cx
                .background_executor()
                .spawn(async move { execute_conditional_cleanup(&chosen, allow_unmerged) })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.is_busy = false;
                this.notice = Some((
                    res.errors.is_empty(),
                    format!(
                        "清理完成：移除 {} 工作树 · 删除 {} 分支 · 清理 {} 空壳目录（{} 错误）",
                        res.removed_worktrees,
                        res.deleted_branches,
                        res.removed_empty_dirs,
                        res.errors.len()
                    )
                    .into(),
                ));
                refresh_workspace_for(this.context.repository.workdir(), None, cx);
                this.run_cleanup_preview(cx);
            });
        })
        .detach();
    }

    fn run_cross_repo_search(&mut self, cx: &mut Context<Self>) {
        let Some(ws) = self.active_workspace(cx) else { return };
        let q = self.search_input.read(cx).text().trim().to_string();
        let author = self.search_author_input.read(cx).text().trim().to_string();
        let pathspec = self.search_path_input.read(cx).text().trim().to_string();
        let since_days = self.search_since_days;
        let exclude_merges = self.search_exclude_merges;
        if q.is_empty() && author.is_empty() && pathspec.is_empty() && since_days.is_none() {
            self.notice = Some((false, "请至少输入关键词、作者、路径或时间范围之一".into()));
            cx.notify();
            return;
        }
        let filter = CommitFilterQuery {
            branch_or_scope: Some("--all".to_string()),
            author: (!author.is_empty()).then_some(author),
            since_days,
            pathspec: (!pathspec.is_empty()).then_some(pathspec),
            message_grep: (!q.is_empty()).then_some(q),
            exclude_merges,
            limit: 30,
            ..Default::default()
        };
        self.is_busy = true;
        self.expanded_search_hit = None;
        self.expanded_search_files.clear();
        cx.notify();
        cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            let hits = cx
                .background_executor()
                .spawn(async move { query_workspace_filtered_commits(&ws.config, None, &filter) })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.is_busy = false;
                this.notice = Some((true, format!("多条件跨仓检索命中 {} 条提交", hits.len()).into()));
                this.search_hits = hits;
                cx.notify();
            });
        })
        .detach();
    }

    /// Workspace switcher dropdown menu (replaces 5 top-bar buttons).
    fn open_workspace_menu(&mut self, bounds: Bounds<Pixels>, cx: &mut Context<Self>) {
        let cur_id = self.active_workspace(cx).map(|w| w.config.id.clone());
        let known = self.state_entity.read(cx).known_workspaces.clone();
        let owner = cx.weak_entity();
        let mut items = vec![HostedMenuItem::Header("切换聚合工作空间".into())];
        for kw in known {
            let is_cur = cur_id.as_deref() == Some(kw.id.as_str());
            let dir = kw.root_dir.clone();
            let o = owner.clone();
            let mut item = HostedMenuItem::action(HostedAction::new(
                format!("{} · {} ({} 仓)", kw.id, kw.name, kw.repo_count),
                move |cx| {
                    let _ = o.update(cx, |this, cx| this.open_aggregate_directory(dir.clone(), cx));
                },
            ));
            if is_cur {
                item = item.with_icon("icons/check.svg");
            }
            items.push(item);
        }
        items.push(HostedMenuItem::Separator);
        let win_pick = self.context.window.clone();
        let preserve_hub = extension_id()
            .contribution(WORKSPACE_HUB_VIEW)
            .ok()
            .map(ViewTarget::Extension);
        items.push(
            HostedMenuItem::action(HostedAction::new("选择其他聚合目录…", move |cx| {
                prompt_and_switch_workspace(win_pick.clone(), preserve_hub.clone(), cx);
            }))
            .with_icon("icons/folder_plus.svg"),
        );
        let o_open = owner.clone();
        items.push(
            HostedMenuItem::action(HostedAction::new("手动输入聚合目录路径…", move |cx| {
                let _ = o_open.update(cx, |this, cx| {
                    this.show_open_dir_bar = !this.show_open_dir_bar;
                    cx.notify();
                });
            }))
            .with_icon("icons/pencil.svg"),
        );
        let _ = self.context.window.open_menu(design::anchor_below(bounds), items, cx);
    }

    /// Global workspace batch actions overflow menu (replaces 6 scattered top-bar/quick-bar buttons).
    fn open_global_actions_menu(&mut self, bounds: Bounds<Pixels>, cx: &mut Context<Self>) {
        let all_paths = self
            .active_workspace(cx)
            .map(|w| w.config.existing_repo_paths())
            .unwrap_or_default();
        let owner = cx.weak_entity();
        let o1 = owner.clone();
        let o2 = owner.clone();
        let o3 = owner.clone();
        let o4 = owner.clone();
        let o5 = owner.clone();
        let items = vec![
            HostedMenuItem::Header("全仓批量操作".into()),
            HostedMenuItem::action(HostedAction::new("全仓抓取", move |cx| {
                let _ = o1.update(cx, |this, cx| this.run_batch_fetch(cx));
            }))
            .with_icon("icons/cloud.svg"),
            HostedMenuItem::action(HostedAction::new("全仓拉取", move |cx| {
                let _ = o2.update(cx, |this, cx| this.run_batch_pull(cx));
            }))
            .with_icon("icons/arrow_down.svg"),
            HostedMenuItem::action(HostedAction::new(
                format!("全部 {} 仓打开页签", all_paths.len()),
                move |cx| {
                    let _ = o3.update(cx, |this, cx| {
                        let _ = this.context.window.open_workspace(all_paths.clone(), cx);
                    });
                },
            ))
            .with_icon("icons/folder.svg"),
            HostedMenuItem::Separator,
            HostedMenuItem::action(HostedAction::new("重新扫描工作空间", move |cx| {
                let _ = o4.update(cx, |this, cx| {
                    refresh_workspace_for(this.context.repository.workdir(), Some(&this.context.window), cx);
                });
            }))
            .with_icon("icons/refresh.svg"),
            HostedMenuItem::action(HostedAction::new("分支治理与清理设置…", move |cx| {
                let _ = o5.update(cx, |this, cx| {
                    if let Ok(cid) = extension_id().contribution(SETTINGS_GOVERNANCE_PAGE) {
                        let _ = this.context.window.open_settings_at(SettingsTarget::Extension(cid), cx);
                    }
                });
            }))
            .with_icon("icons/git_branch.svg"),
        ];
        let _ = self.context.window.open_menu(design::anchor_below(bounds), items, cx);
    }

    /// Context/overflow menu for an individual sub-repo card (with full local-app opener!).
    fn open_repo_menu(
        &mut self,
        repo_id: String,
        repo_kind: String,
        repo_path: PathBuf,
        check_cmd: Option<String>,
        anchor: Point<Pixels>,
        cx: &mut Context<Self>,
    ) {
        let (settings_repo, ws_id_repo, pull_mode, pref_editor, backup_editor, external_git_app, tcmds, scmds) = {
            let s = self.state_entity.read(cx);
            let ws_opt = s.workspace_for_path(self.context.repository.workdir());
            let repo_cfg = ws_opt.and_then(|w| w.config.find_repo(&repo_id));
            (
                s.settings.clone(),
                ws_opt.map(|w| w.config.id.clone()),
                s.settings.pull_mode,
                resolve_editor_for_repo_kind(&s.settings, &repo_kind),
                s.settings.backup_editor_app.clone(),
                s.settings.external_git_app.clone(),
                repo_cfg.map(|r| r.typecheck_commands.clone()).unwrap_or_default(),
                repo_cfg.map(|r| r.worktree_setup_commands.clone()).unwrap_or_default(),
            )
        };
        let owner = cx.weak_entity();
        let o_pull = owner.clone();
        let o_push = owner.clone();
        let o_stash = owner.clone();
        let o_chk = owner.clone();
        let rid_p = repo_id.clone();
        let rp_p = repo_path.clone();
        let rid_u = repo_id.clone();
        let rp_u = repo_path.clone();
        let rid_s = repo_id.clone();
        let rp_s = repo_path.clone();

        let mut items = vec![
            HostedMenuItem::Header(format!("子仓操作 · {repo_id}").into()),
            HostedMenuItem::action(HostedAction::new("拉取远端更新", move |cx| {
                let _ = o_pull.update(cx, |this, cx| {
                    let rid = rid_p.clone();
                    let rp = rp_p.clone();
                    this.run_repo_op_async("拉取", move || pull_repo(&rid, &rp, pull_mode), true, cx);
                });
            }))
            .with_icon("icons/arrow_down.svg"),
            HostedMenuItem::action(HostedAction::new("推送至远端", move |cx| {
                let _ = o_push.update(cx, |this, cx| {
                    let rid = rid_u.clone();
                    let rp = rp_u.clone();
                    this.run_repo_op_async("推送", move || push_repo(&rid, &rp, true), false, cx);
                });
            }))
            .with_icon("icons/arrow_up.svg"),
            HostedMenuItem::action(HostedAction::new("快捷储藏当前改动", move |cx| {
                let _ = o_stash.update(cx, |this, cx| {
                    let rid = rid_s.clone();
                    let rp = rp_s.clone();
                    this.run_repo_op_async("快捷储藏", move || save_stash(&rid, &rp, "快捷储藏"), true, cx);
                });
            }))
            .with_icon("icons/stash.svg"),
        ];

        if let Some(cmd) = check_cmd {
            let rid_c = repo_id.clone();
            let rp_c = repo_path.clone();
            items.push(
                HostedMenuItem::action(HostedAction::new("运行编译校验", move |cx| {
                    let _ = o_chk.update(cx, |this, cx| {
                        let rid = rid_c.clone();
                        let rp = rp_c.clone();
                        let cmd = cmd.clone();
                        this.run_repo_op_async("编译校验", move || run_custom_command(&rid, &rp, &cmd), false, cx);
                    });
                }))
                .with_icon("icons/check.svg"),
            );
        }

        let o_wt = owner.clone();
        let o_tr = owner.clone();
        let o_cg = owner.clone();
        let o_unreg = owner.clone();
        let rid_wt = repo_id.clone();
        let rid_tr = repo_id.clone();
        let rid_cg = repo_id.clone();
        let rid_unreg = repo_id.clone();
        items.push(HostedMenuItem::Separator);
        items.push(
            HostedMenuItem::action(HostedAction::new("管理工作树", move |cx| {
                let _ = o_wt.update(cx, |this, cx| {
                    this.selected_repo_id = Some(rid_wt.clone());
                    this.branch_sub_tab = BranchSubTab::Worktrees;
                    this.worktree_scope_all_repos = false;
                    this.switch_mode(HubMode::Branches, cx);
                });
            }))
            .with_icon("icons/git_worktree.svg"),
        );
        items.push(
            HostedMenuItem::action(HostedAction::new("管理标签与远端", move |cx| {
                let _ = o_tr.update(cx, |this, cx| {
                    this.selected_repo_id = Some(rid_tr.clone());
                    this.branch_sub_tab = BranchSubTab::TagsRemotes;
                    this.switch_mode(HubMode::Branches, cx);
                });
            }))
            .with_icon("icons/tag.svg"),
        );
        if self.state_entity.read(cx).builtin_graph_enabled() {
            items.push(
                HostedMenuItem::action(HostedAction::new("重建此仓代码图谱索引", move |cx| {
                    let _ = o_cg.update(cx, |this, cx| {
                        if let Some(ws) = this.active_workspace(cx) {
                            rebuild_codegraph_for(
                                ws.config,
                                Some(rid_cg.clone()),
                                false,
                                Some(&this.context.window),
                                cx,
                            );
                        }
                    });
                }))
                .with_icon("icons/code.svg"),
            );
        }
        items.push(
            HostedMenuItem::action(HostedAction::new("从工作区清单注销（保留本地文件）", move |cx| {
                let _ = o_unreg.update(cx, |this, cx| {
                    this.run_unregister_repo(rid_unreg.clone(), cx);
                });
            }))
            .with_icon("icons/trash.svg"),
        );

        items.push(HostedMenuItem::Separator);
        items.push(HostedMenuItem::Header("终端与快捷命令".into()));
        items.extend(build_terminal_and_command_items_for_repo(
            repo_path.clone(),
            ws_id_repo.as_deref(),
            Some(&repo_id),
            &repo_kind,
            &tcmds,
            &scmds,
            &settings_repo,
            Some(self.context.window.clone()),
            5,
        ));
        items.push(HostedMenuItem::Separator);
        items.push(HostedMenuItem::Header("打开仓库目录".into()));
        items.extend(build_open_with_app_items(
            repo_path,
            Some(&pref_editor),
            Some(&backup_editor),
            Some(&external_git_app),
            Some(self.context.window.clone()),
        ));

        let _ = self.context.window.open_menu(anchor, items, cx);
    }

    /// Open local software menu for any directory (repository or linked worktree).
    fn open_dir_with_apps_menu(
        &mut self,
        title: &'static str,
        target_dir: PathBuf,
        repo_kind: String,
        bounds: Bounds<Pixels>,
        cx: &mut Context<Self>,
    ) {
        let (settings_dir, pref_editor, backup_editor, ext_git) = {
            let s = self.state_entity.read(cx);
            (
                s.settings.clone(),
                resolve_editor_for_repo_kind(&s.settings, &repo_kind),
                s.settings.backup_editor_app.clone(),
                s.settings.external_git_app.clone(),
            )
        };
        let mut items = vec![HostedMenuItem::Header("终端与快捷命令".into())];
        items.extend(build_terminal_and_command_items(
            target_dir.clone(),
            &repo_kind,
            &[],
            &[],
            &settings_dir,
            Some(self.context.window.clone()),
            4,
        ));
        items.push(HostedMenuItem::Separator);
        items.push(HostedMenuItem::Header(title.into()));
        items.extend(build_open_with_app_items(
            target_dir,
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

    /// Right-click context menu on a branch row in Branches mode (Fork & IDEA parity).
    #[allow(clippy::too_many_arguments)]
    fn open_branch_context_menu(
        &mut self,
        ws_id: String,
        repo_id: String,
        repo_kind: String,
        repo_dir: PathBuf,
        linked_wt: Option<PathBuf>,
        branch_name: String,
        is_remote: bool,
        head_branch: String,
        anchor: Point<Pixels>,
        cx: &mut Context<Self>,
    ) {
        let repo_key = BranchVisibilityRule::repo_key(&ws_id, &repo_id);
        let (settings_br, pref_editor, backup_editor, ext_git, is_pinned, is_hidden) = {
            let s = self.state_entity.read(cx);
            (
                s.settings.clone(),
                resolve_editor_for_repo_kind(&s.settings, &repo_kind),
                s.settings.backup_editor_app.clone(),
                s.settings.external_git_app.clone(),
                s.settings.branch_visibility.is_pinned(&repo_key, &branch_name),
                s.settings.branch_visibility.is_hidden_exact(&repo_key, &branch_name),
            )
        };
        let owner = cx.weak_entity();
        let o_co = owner.clone();
        let o_new = owner.clone();
        let o_mg = owner.clone();
        let o_rb = owner.clone();
        let o_pu = owner.clone();
        let o_rn = owner.clone();
        let o_wt = owner.clone();
        let o_pin = owner.clone();
        let o_hid = owner.clone();
        let o_pre = owner.clone();
        let o_del = owner.clone();

        let rd_co = repo_dir.clone();
        let br_co = branch_name.clone();
        let br_new = branch_name.clone();
        let rid_mg = repo_id.clone();
        let rd_mg = repo_dir.clone();
        let br_mg = branch_name.clone();
        let rd_rb = repo_dir.clone();
        let br_rb = branch_name.clone();
        let rd_pu = repo_dir.clone();
        let br_pu = branch_name.clone();
        let br_rn = branch_name.clone();
        let br_wt = branch_name.clone();
        let rk_pin = repo_key.clone();
        let br_pin = branch_name.clone();
        let rk_hid = repo_key;
        let br_hid = branch_name.clone();
        let rid_del = repo_id;
        let br_del = branch_name.clone();
        let br_copy = branch_name.clone();
        let win_copy = self.context.window.clone();
        let prefix_opt = branch_name
            .split_once('/')
            .map(|(p, _)| format!("{p}/"));

        let mut items = vec![
            HostedMenuItem::action(HostedAction::new("检出此分支到主仓", move |cx| {
                let _ = o_co.update(cx, |this, cx| this.run_checkout_async(rd_co.clone(), br_co.clone(), cx));
            }))
            .with_icon("icons/git_branch.svg"),
            HostedMenuItem::action(HostedAction::new("基于此分支新建子分支…", move |cx| {
                let _ = o_new.update(cx, |this, cx| {
                    this.selected_branch_name = Some(br_new.clone());
                    this.show_create_branch_form = true;
                    this.show_create_wt_form = false;
                    this.show_rename_branch_form = false;
                    cx.notify();
                });
            }))
            .with_icon("icons/plus.svg"),
            HostedMenuItem::action(HostedAction::new(
                format!("合入当前分支 ({head_branch})"),
                move |cx| {
                    let _ = o_mg.update(cx, |this, cx| {
                        this.run_merge_async(rid_mg.clone(), rd_mg.clone(), br_mg.clone(), cx);
                    });
                },
            ))
            .with_icon("icons/git_merge.svg"),
            HostedMenuItem::action(HostedAction::new(
                format!("将当前分支 ({head_branch}) 变基到此分支"),
                move |cx| {
                    let _ = o_rb.update(cx, |this, cx| {
                        this.run_rebase_async(rd_rb.clone(), br_rb.clone(), cx);
                    });
                },
            ))
            .with_icon("icons/refresh.svg"),
            HostedMenuItem::action(HostedAction::new("基于此分支创建工作树…", move |cx| {
                let _ = o_wt.update(cx, |this, cx| {
                    this.selected_branch_name = Some(br_wt.clone());
                    this.show_create_wt_form = true;
                    this.show_create_branch_form = false;
                    this.show_rename_branch_form = false;
                    cx.notify();
                });
            }))
            .with_icon("icons/git_worktree.svg"),
        ];

        if !is_remote {
            items.push(
                HostedMenuItem::action(HostedAction::new("推送并绑定远端上游 (-u)", move |cx| {
                    let _ = o_pu.update(cx, |this, cx| {
                        this.run_push_upstream_async(rd_pu.clone(), br_pu.clone(), cx);
                    });
                }))
                .with_icon("icons/arrow_up.svg"),
            );
            items.push(
                HostedMenuItem::action(HostedAction::new("重命名本地分支…", move |cx| {
                    let _ = o_rn.update(cx, |this, cx| {
                        this.selected_branch_name = Some(br_rn.clone());
                        this.rename_branch_input.update(cx, |i, cx| i.set_text(br_rn.clone(), cx));
                        this.show_rename_branch_form = true;
                        this.show_create_wt_form = false;
                        this.show_create_branch_form = false;
                        cx.notify();
                    });
                }))
                .with_icon("icons/pencil.svg"),
            );
        }

        items.push(HostedMenuItem::Separator);
        items.push(
            HostedMenuItem::action(HostedAction::new(
                if is_pinned { "取消置顶收藏" } else { "★ 置顶收藏此分支" },
                move |cx| {
                    let _ = o_pin.update(cx, |this, cx| {
                        this.toggle_branch_pin(rk_pin.clone(), br_pin.clone(), cx);
                    });
                },
            ))
            .with_icon("icons/pin.svg"),
        );
        items.push(
            HostedMenuItem::action(HostedAction::new(
                if is_hidden { "恢复显示此分支" } else { "隐藏此分支" },
                move |cx| {
                    let _ = o_hid.update(cx, |this, cx| {
                        this.toggle_branch_hidden(rk_hid.clone(), br_hid.clone(), cx);
                    });
                },
            ))
            .with_icon("icons/eye_off.svg"),
        );
        if let Some(pref) = prefix_opt {
            let p_label = format!("按规则隐藏前缀「{pref}」");
            items.push(
                HostedMenuItem::action(HostedAction::new(p_label, move |cx| {
                    let _ = o_pre.update(cx, |this, cx| {
                        this.add_hidden_prefix_rule(pref.clone(), cx);
                    });
                }))
                .with_icon("icons/eye_off.svg"),
            );
        }
        if !is_remote {
            items.push(
                HostedMenuItem::action(HostedAction::new("安全删除本地分支 (-d)", move |cx| {
                    let _ = o_del.update(cx, |this, cx| {
                        this.run_delete_branch(rid_del.clone(), br_del.clone(), false, cx);
                    });
                }))
                .with_icon("icons/trash.svg"),
            );
        }

        let target_term_dir = linked_wt.clone().unwrap_or_else(|| repo_dir.clone());
        items.push(HostedMenuItem::Separator);
        items.push(HostedMenuItem::Header("终端与快捷命令".into()));
        items.extend(build_terminal_and_command_items(
            target_term_dir.clone(),
            &repo_kind,
            &[],
            &[],
            &settings_br,
            Some(self.context.window.clone()),
            3,
        ));
        items.push(HostedMenuItem::Separator);
        items.push(HostedMenuItem::Header(if linked_wt.is_some() {
            "打开此分支工作树".into()
        } else {
            "打开主仓库".into()
        }));
        items.extend(build_open_with_app_items(
            target_term_dir,
            Some(&pref_editor),
            Some(&backup_editor),
            Some(&ext_git),
            Some(self.context.window.clone()),
        ));
        items.push(HostedMenuItem::Separator);
        items.push(
            HostedMenuItem::action(HostedAction::new("复制分支名", move |cx| {
                cx.write_to_clipboard(ClipboardItem::new_string(br_copy.clone()));
                let _ = win_copy.notify("已复制分支名称", cx);
            }))
            .with_icon("icons/copy.svg"),
        );
        let _ = self.context.window.open_menu(anchor, items, cx);
    }

    /// Dropdown menu for selecting branch category (All / Core / Pinned / Templates / Release / Tasks / Local / Remotes).
    fn open_branch_category_menu(&mut self, bounds: Bounds<Pixels>, cx: &mut Context<Self>) {
        let cur = self.branch_filter;
        let owner = cx.weak_entity();
        let all = [
            BranchFilter::Core,
            BranchFilter::All,
            BranchFilter::Pinned,
            BranchFilter::Templates,
            BranchFilter::Release,
            BranchFilter::Tasks,
            BranchFilter::Local,
            BranchFilter::Remotes,
        ];
        let mut items = vec![HostedMenuItem::Header("分支分类视图".into())];
        for f in all {
            let o = owner.clone();
            let mut item = HostedMenuItem::action(HostedAction::new(f.label_zh(), move |cx| {
                let _ = o.update(cx, |this, cx| {
                    this.branch_filter = f;
                    cx.notify();
                });
            }));
            if cur == f {
                item = item.with_icon("icons/check.svg");
            }
            items.push(item);
        }
        let _ = self.context.window.open_menu(design::anchor_below(bounds), items, cx);
    }

    /// Dropdown menu for IDEA/Fork conditional branch filters (only mine, merged state, active days, worktree, grouping).
    fn open_branch_conditions_menu(&mut self, bounds: Bounds<Pixels>, cx: &mut Context<Self>) {
        let owner = cx.weak_entity();
        let only_mine = self.branch_only_mine;
        let merge_f = self.branch_merge_filter;
        let days_f = self.branch_active_days;
        let only_wt = self.branch_only_with_worktree;
        let group_by_prefix = self.state_entity.read(cx).settings.branch_visibility.group_by_prefix;
        let user_hint = self
            .git_user_name
            .clone()
            .map(|u| format!("仅我提交 ({u})"))
            .unwrap_or_else(|| "仅我提交".to_string());

        let mk = |label: String, checked: bool, f: Box<dyn Fn(&mut Self, &mut Context<Self>)>| {
            let o = owner.clone();
            let item = HostedMenuItem::action(HostedAction::new(label, move |cx| {
                let _ = o.update(cx, |this, cx| f(this, cx));
            }));
            if checked { item.with_icon("icons/check.svg") } else { item }
        };

        let items = vec![
            HostedMenuItem::Header("分支条件筛选".into()),
            mk(
                user_hint,
                only_mine,
                Box::new(|t, cx| {
                    t.branch_only_mine = !t.branch_only_mine;
                    cx.notify();
                }),
            ),
            mk(
                "仅显示已建工作树的分支".to_string(),
                only_wt,
                Box::new(|t, cx| {
                    t.branch_only_with_worktree = !t.branch_only_with_worktree;
                    cx.notify();
                }),
            ),
            mk(
                "按斜杠前缀折叠分组（IDEA/Fork 风格）".to_string(),
                group_by_prefix,
                Box::new(|t, cx| {
                    t.state_entity.update(cx, |s, cx| {
                        s.settings.branch_visibility.group_by_prefix =
                            !s.settings.branch_visibility.group_by_prefix;
                        let _ = s.save_settings();
                        cx.notify();
                    });
                    cx.notify();
                }),
            ),
            HostedMenuItem::Separator,
            HostedMenuItem::Header("合并状态".into()),
            mk(
                BranchMergeFilter::All.label_zh().to_string(),
                merge_f == BranchMergeFilter::All,
                Box::new(|t, cx| {
                    t.branch_merge_filter = BranchMergeFilter::All;
                    cx.notify();
                }),
            ),
            mk(
                BranchMergeFilter::UnmergedOnly.label_zh().to_string(),
                merge_f == BranchMergeFilter::UnmergedOnly,
                Box::new(|t, cx| {
                    t.branch_merge_filter = BranchMergeFilter::UnmergedOnly;
                    cx.notify();
                }),
            ),
            mk(
                BranchMergeFilter::MergedOnly.label_zh().to_string(),
                merge_f == BranchMergeFilter::MergedOnly,
                Box::new(|t, cx| {
                    t.branch_merge_filter = BranchMergeFilter::MergedOnly;
                    cx.notify();
                }),
            ),
            HostedMenuItem::Separator,
            HostedMenuItem::Header("活跃时间窗口".into()),
            mk(
                "不限时间".to_string(),
                days_f.is_none(),
                Box::new(|t, cx| {
                    t.branch_active_days = None;
                    cx.notify();
                }),
            ),
            mk(
                "近 7 天活跃".to_string(),
                days_f == Some(7),
                Box::new(|t, cx| {
                    t.branch_active_days = Some(7);
                    cx.notify();
                }),
            ),
            mk(
                "近 30 天活跃".to_string(),
                days_f == Some(30),
                Box::new(|t, cx| {
                    t.branch_active_days = Some(30);
                    cx.notify();
                }),
            ),
            mk(
                "近 90 天活跃".to_string(),
                days_f == Some(90),
                Box::new(|t, cx| {
                    t.branch_active_days = Some(90);
                    cx.notify();
                }),
            ),
        ];
        let _ = self.context.window.open_menu(design::anchor_below(bounds), items, cx);
    }

    /// Dropdown menu for conditional show/hide rules (hidden prefixes, hide other customer remotes, restore hidden).
    fn open_branch_visibility_menu(
        &mut self,
        ws_id: String,
        repo_id: String,
        hidden_count: usize,
        bounds: Bounds<Pixels>,
        cx: &mut Context<Self>,
    ) {
        let repo_key = BranchVisibilityRule::repo_key(&ws_id, &repo_id);
        let (hide_other_cust, hide_merged_task, prefixes, exact_hidden) = {
            let s = self.state_entity.read(cx);
            (
                s.settings.hide_other_customer_remotes,
                s.settings.hide_merged_task_branches,
                s.settings.branch_visibility.hidden_prefixes.clone(),
                s.settings
                    .branch_visibility
                    .hidden_branches
                    .get(&repo_key)
                    .cloned()
                    .unwrap_or_default(),
            )
        };
        let show_override = self.branch_show_hidden_override;
        let owner = cx.weak_entity();
        let o1 = owner.clone();
        let o2 = owner.clone();
        let o3 = owner.clone();
        let o4 = owner.clone();

        let mut items = vec![
            HostedMenuItem::Header(format!("分支条件显隐规则（当前已隐 {hidden_count} 条）").into()),
            {
                let item = HostedMenuItem::action(HostedAction::new("临时显示全部已隐藏分支", move |cx| {
                    let _ = o1.update(cx, |this, cx| {
                        this.branch_show_hidden_override = !this.branch_show_hidden_override;
                        cx.notify();
                    });
                }));
                if show_override { item.with_icon("icons/check.svg") } else { item }
            },
            {
                let item = HostedMenuItem::action(HostedAction::new("隐藏其他客户远端分支", move |cx| {
                    let _ = o2.update(cx, |this, cx| {
                        this.state_entity.update(cx, |s, cx| {
                            s.settings.hide_other_customer_remotes = !s.settings.hide_other_customer_remotes;
                            let _ = s.save_settings();
                            cx.notify();
                        });
                        refresh_workspace_for(this.context.repository.workdir(), None, cx);
                    });
                }));
                if hide_other_cust { item.with_icon("icons/check.svg") } else { item }
            },
            {
                let item = HostedMenuItem::action(HostedAction::new("隐藏已合入的任务分支", move |cx| {
                    let _ = o3.update(cx, |this, cx| {
                        this.state_entity.update(cx, |s, cx| {
                            s.settings.hide_merged_task_branches = !s.settings.hide_merged_task_branches;
                            let _ = s.save_settings();
                            cx.notify();
                        });
                        cx.notify();
                    });
                }));
                if hide_merged_task { item.with_icon("icons/check.svg") } else { item }
            },
            HostedMenuItem::Separator,
            HostedMenuItem::action(HostedAction::new("+ 添加自定义隐藏前缀规则…", move |cx| {
                let _ = o4.update(cx, |this, cx| {
                    this.show_hide_prefix_form = !this.show_hide_prefix_form;
                    cx.notify();
                });
            }))
            .with_icon("icons/plus.svg"),
        ];

        if !prefixes.is_empty() {
            items.push(HostedMenuItem::Header("已配置的隐藏前缀（点击移除）".into()));
            for pref in prefixes {
                let o = owner.clone();
                let p_c = pref.clone();
                items.push(
                    HostedMenuItem::action(HostedAction::new(format!("恢复前缀：{pref}"), move |cx| {
                        let _ = o.update(cx, |this, cx| {
                            this.state_entity.update(cx, |s, cx| {
                                s.settings.branch_visibility.remove_hidden_prefix(&p_c);
                                let _ = s.save_settings();
                                cx.notify();
                            });
                            this.notice = Some((true, format!("已移除隐藏前缀规则：{p_c}").into()));
                            cx.notify();
                        });
                    }))
                    .with_icon("icons/generic_close.svg"),
                );
            }
        }

        if !exact_hidden.is_empty() {
            items.push(HostedMenuItem::Separator);
            let o_clr = owner.clone();
            let rk_clr = repo_key;
            let n = exact_hidden.len();
            items.push(
                HostedMenuItem::action(HostedAction::new(
                    format!("一键恢复本仓全部 {n} 条手动隐藏分支"),
                    move |cx| {
                        let _ = o_clr.update(cx, |this, cx| {
                            this.state_entity.update(cx, |s, cx| {
                                s.settings.branch_visibility.hidden_branches.remove(&rk_clr);
                                let _ = s.save_settings();
                                cx.notify();
                            });
                            this.notice = Some((true, format!("已恢复本仓全部 {n} 条隐藏分支").into()));
                            cx.notify();
                        });
                    },
                ))
                .with_icon("icons/refresh.svg"),
            );
        }

        let _ = self.context.window.open_menu(design::anchor_below(bounds), items, cx);
    }

    /// Unified cleanup criteria dropdown menu (replaces 5 noisy filter buttons!).
    fn open_cleanup_criteria_menu(&mut self, bounds: Bounds<Pixels>, cx: &mut Context<Self>) {
        let owner = cx.weak_entity();
        let c = self.cleanup_criteria.clone();
        let allow_unm = self.allow_unmerged_delete;

        let mk_toggle = |label: &'static str, checked: bool, f: Box<dyn Fn(&mut Self, &mut Context<Self>)>| {
            let o = owner.clone();
            let item = HostedMenuItem::action(HostedAction::new(label, move |cx| {
                let _ = o.update(cx, |this, cx| f(this, cx));
            }));
            if checked { item.with_icon("icons/check.svg") } else { item }
        };
        let mk_days = |label: &'static str, days: Option<u32>| {
            let o = owner.clone();
            let item = HostedMenuItem::action(HostedAction::new(label, move |cx| {
                let _ = o.update(cx, |this, cx| {
                    this.cleanup_criteria.older_than_days = days;
                    this.run_cleanup_preview(cx);
                });
            }));
            if c.older_than_days == days { item.with_icon("icons/check.svg") } else { item }
        };

        let items = vec![
            HostedMenuItem::Header("扫描条件".into()),
            mk_toggle(
                "仅扫描已合并分支",
                c.only_merged,
                Box::new(|t, cx| {
                    t.cleanup_criteria.only_merged = !t.cleanup_criteria.only_merged;
                    t.run_cleanup_preview(cx);
                }),
            ),
            mk_toggle(
                "仅扫描干净工作树",
                c.only_clean_worktrees,
                Box::new(|t, cx| {
                    t.cleanup_criteria.only_clean_worktrees = !t.cleanup_criteria.only_clean_worktrees;
                    t.run_cleanup_preview(cx);
                }),
            ),
            mk_toggle(
                "包含历史空壳目录",
                c.include_empty_shells,
                Box::new(|t, cx| {
                    t.cleanup_criteria.include_empty_shells = !t.cleanup_criteria.include_empty_shells;
                    t.run_cleanup_preview(cx);
                }),
            ),
            HostedMenuItem::Separator,
            HostedMenuItem::Header("距今时长".into()),
            mk_days("不限天数", None),
            mk_days("距今 ≥ 7 天", Some(7)),
            mk_days("距今 ≥ 14 天", Some(14)),
            mk_days("距今 ≥ 30 天", Some(30)),
            HostedMenuItem::Separator,
            mk_toggle(
                "允许强制删除未合分支 (-D)",
                allow_unm,
                Box::new(|t, cx| {
                    t.allow_unmerged_delete = !t.allow_unmerged_delete;
                    cx.notify();
                }),
            ),
        ];
        let _ = self.context.window.open_menu(design::anchor_below(bounds), items, cx);
    }
}

fn state_badge_zh(state: DeliveryState) -> &'static str {
    match state {
        DeliveryState::Merged => "已合并",
        DeliveryState::CherryPicked => "已优选",
        DeliveryState::PartiallyApplied => "部分合入",
        DeliveryState::Reverted => "已回滚",
        DeliveryState::NotApplied => "未合入",
        DeliveryState::UncommittedOnly => "仅未提交",
        DeliveryState::BranchMissing => "无此分支",
    }
}

fn cleanup_kind_zh(kind: CleanupKind) -> &'static str {
    match kind {
        CleanupKind::WorktreeAndBranch => "工作树+分支",
        CleanupKind::BranchOnly => "残留分支",
        CleanupKind::DetachedWorktree => "游离工作树",
        CleanupKind::EmptyShellDir => "空壳目录",
    }
}

impl Render for WorkspaceHubView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = self.context.window.theme(cx);
        let scale = UiScale::current(cx);
        let ws_opt = self.active_workspace(cx);

        // 1. Calm 3-Zone Top Command Bar (3 clean items instead of 11 buttons!).
        let ws_label = ws_opt
            .as_ref()
            .map(|w| w.config.id.clone())
            .unwrap_or_else(|| "选择项目".to_string());
        let ws_badge = ws_opt.as_ref().map(|w| {
            (
                SharedString::from(format!("{} 仓", w.overview.repositories.len())),
                theme.colors.status.info,
            )
        });

        let mut left_zone = div()
            .flex()
            .items_center()
            .gap(px(6.0))
            .child(design::dropdown_trigger(
                "hub_ws_picker",
                Some("icons/folder.svg"),
                ws_label,
                ws_badge,
                true,
                "切换聚合工作空间或打开新项目目录",
                theme,
                cx,
                |this, _, bounds, _, cx| this.open_workspace_menu(bounds, cx),
            ));
        if self.is_busy {
            left_zone = left_zone.child(design::busy_spinner(
                "hub_busy_spin",
                theme.colors.accent.foreground,
                13.0,
            ));
        }

        let mode_control = SegmentedControl::new("hub_mode_seg")
            .segment(
                Segment::new("hub_m_over", "总览")
                    .icon("icons/list_groups.svg")
                    .selected(self.mode == HubMode::Overview),
            )
            .segment(
                Segment::new("hub_m_br", "分支")
                    .icon("icons/git_branch.svg")
                    .selected(self.mode == HubMode::Branches),
            )
            .segment(
                Segment::new("hub_m_rel", "发布")
                    .icon("icons/tag.svg")
                    .selected(self.mode == HubMode::Release),
            )
            .segment(
                Segment::new("hub_m_gov", "治理")
                    .icon("icons/broom.svg")
                    .selected(self.mode == HubMode::Governance),
            )
            .render(theme, scale, cx, |this, idx, _, cx| {
                let target = match idx {
                    0 => HubMode::Overview,
                    1 => HubMode::Branches,
                    2 => HubMode::Release,
                    _ => HubMode::Governance,
                };
                this.switch_mode(target, cx);
            });

        let right_zone = div()
            .flex()
            .items_center()
            .gap(px(4.0))
            .child(design::compact_action(
                "hdr_sync",
                Some("icons/refresh.svg"),
                "同步模板",
                false,
                false,
                false,
                Some("拉取上游模板分支并合并至本地开发模板".into()),
                theme,
                cx,
                |this, _, _, cx| this.run_template_sync(true, cx),
            ))
            .child(design::icon_menu_btn(
                "hdr_more_acts",
                "icons/more_vertical.svg",
                "全仓抓取 / 全仓拉取 / 打开全部页签 / 配置",
                theme,
                cx,
                |this, _, bounds, _, cx| this.open_global_actions_menu(bounds, cx),
            ));

        let command_bar = div()
            .w_full()
            .h(px(38.0))
            .flex_shrink_0()
            .px_4()
            .border_b_1()
            .border_color(theme.colors.stroke.subtle)
            .bg(theme.colors.surface.chrome)
            .flex()
            .items_center()
            .justify_between()
            .gap_3()
            .child(left_zone)
            .child(mode_control)
            .child(right_zone);

        let mut root = div()
            .size_full()
            .flex()
            .flex_col()
            .bg(theme.colors.surface.canvas)
            .text_size(theme.ui_text(12.0))
            .text_color(theme.colors.foreground.primary)
            .child(command_bar);

        if self.show_open_dir_bar {
            root = root.child(
                div()
                    .px_4()
                    .py_2()
                    .border_b_1()
                    .border_color(theme.colors.stroke.subtle)
                    .bg(theme.colors.surface.raised)
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(div().flex_1().child(self.open_dir_input.clone()))
                    .child(design::compact_action(
                        "go_open_agg",
                        None,
                        "打开项目",
                        true,
                        false,
                        false,
                        None,
                        theme,
                        cx,
                        |this, _, _, cx| {
                            let p = this.open_dir_input.read(cx).text().trim().to_string();
                            if !p.is_empty() {
                                this.open_aggregate_directory(PathBuf::from(p), cx);
                            }
                        },
                    ))
                    .child(design::icon_toolbar_btn(
                        "close_open_agg",
                        "icons/generic_close.svg",
                        "收起",
                        false,
                        theme,
                        cx,
                        |this, _, _, cx| {
                            this.show_open_dir_bar = false;
                            cx.notify();
                        },
                    )),
            );
        }

        if let Some((ok, ref msg)) = self.notice {
            let colors = if ok {
                theme.colors.status.info
            } else {
                theme.colors.status.danger
            };
            root = root.child(
                div()
                    .px_4()
                    .py(px(5.0))
                    .border_b_1()
                    .border_color(colors.border.opacity(0.5))
                    .bg(colors.background.opacity(0.85))
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(div().text_size(theme.ui_text(11.5)).text_color(colors.foreground).child(msg.clone()))
                    .child(design::icon_toolbar_btn(
                        "dismiss_notice",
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

        let Some(ws) = ws_opt else {
            return root.child(
                div()
                    .flex_1()
                    .flex()
                    .items_center()
                    .justify_center()
                    .gap_2()
                    .child(design::busy_spinner("hub_wait_spin", theme.colors.accent.foreground, 14.0))
                    .child(div().text_color(theme.colors.foreground.secondary).child("正在后台扫描聚合工作空间…")),
            );
        };

        let _ = GITSPACE_SIGNAL.revision();

        match self.mode {
            HubMode::Overview => {
                let (open_anns, cg_stats, cg_indexing, graph_enabled) = {
                    let s = self.state_entity.read(cx);
                    (
                        s.total_open_annotations(&ws.config.id),
                        s.codegraph_stats.get(&ws.config.id).cloned(),
                        s.codegraph_indexing.contains(&ws.config.id),
                        s.builtin_graph_enabled(),
                    )
                };
                let empty_shells = ws
                    .hygiene
                    .as_ref()
                    .map(|h| h.empty_worktree_dirs.len())
                    .unwrap_or(0);
                let ws_cfg_for_cg = ws.config.clone();

                let (cg_value, cg_sub) = if !graph_enabled {
                    ("已停用".to_string(), "请使用独立 CodeGraph".to_string())
                } else if cg_indexing {
                    ("索引中…".to_string(), "后台构建多仓代码图谱中".to_string())
                } else if let Some(ref st) = cg_stats {
                    (
                        format!("{} 符号", st.total_symbols),
                        format!(
                            "{} 文件 · {} 端点 · {} SQL表（点此增量更新）",
                            st.total_files, st.total_endpoints, st.total_tables
                        ),
                    )
                } else {
                    ("未索引".to_string(), "点击构建多仓 CodeGraph（MCP 可用）".to_string())
                };

                // Calm single-row unified summary strip (with live CodeGraph MCP index card!).
                let summary_strip = div()
                    .w_full()
                    .rounded(px(10.0))
                    .border_1()
                    .border_color(theme.colors.stroke.subtle)
                    .bg(theme.colors.surface.raised)
                    .p_1()
                    .flex()
                    .items_center()
                    .child(design::metric_cell(
                        "m_repos",
                        "聚合子仓",
                        format!("{}", ws.overview.repositories.len()),
                        format!("{} · {} 本地分支", ws.config.name, ws.overview.total_local_branches),
                        theme.colors.accent.solid,
                        theme,
                        cx,
                        |this, _, _, cx| this.switch_mode(HubMode::Branches, cx),
                    ))
                    .child(div().w(px(1.0)).h(px(36.0)).bg(theme.colors.stroke.subtle))
                    .child(design::metric_cell(
                        "m_reqs",
                        "活跃跨仓需求",
                        format!("{}", ws.overview.active_tasks.len()),
                        if ws.overview.praxis_db_detected {
                            format!(
                                "工作流 {} 项 · {} 改动",
                                ws.overview.praxis_requirement_count, ws.overview.total_dirty_files
                            )
                        } else {
                            format!("{} 未提交改动（点击审阅）", ws.overview.total_dirty_files)
                        },
                        theme.colors.status.warning.foreground,
                        theme,
                        cx,
                        |this, _, _, cx| {
                            if let Ok(cid) = extension_id().contribution(AI_REVIEW_VIEW) {
                                let _ = this.context.window.navigate(
                                    &this.context.repository,
                                    ViewTarget::Extension(cid),
                                    cx,
                                );
                            }
                        },
                    ))
                    .child(div().w(px(1.0)).h(px(36.0)).bg(theme.colors.stroke.subtle))
                    .child(design::metric_cell(
                        "m_cg",
                        "内置代码图谱",
                        cg_value,
                        cg_sub,
                        theme.colors.accent.foreground,
                        theme,
                        cx,
                        move |this, _, _, cx| {
                            if !this.state_entity.read(cx).builtin_graph_enabled() {
                                this.notice = Some((false, "代码索引请使用独立 CodeGraph".into()));
                                cx.notify();
                                return;
                            }
                            this.notice = Some((true, "正在后台增量构建多仓代码知识图谱（供 MCP AI 使用）…".into()));
                            rebuild_codegraph_for(
                                ws_cfg_for_cg.clone(),
                                None,
                                false,
                                Some(&this.context.window),
                                cx,
                            );
                            cx.notify();
                        },
                    ))
                    .child(div().w(px(1.0)).h(px(36.0)).bg(theme.colors.stroke.subtle))
                    .child(design::metric_cell(
                        "m_noise",
                        "已滤噪声远端",
                        format!("{}", ws.overview.total_filtered_remotes),
                        format!("{} 空壳目录可清理", empty_shells),
                        theme.colors.status.info.foreground,
                        theme,
                        cx,
                        |this, _, _, cx| {
                            this.gov_mode = GovSubMode::Cleanup;
                            this.switch_mode(HubMode::Governance, cx);
                        },
                    ))
                    .child(div().w(px(1.0)).h(px(36.0)).bg(theme.colors.stroke.subtle))
                    .child(design::metric_cell(
                        "m_ai",
                        "待审批注",
                        format!("{open_anns}"),
                        "本地 MCP 协同就绪".to_string(),
                        theme.colors.status.success.foreground,
                        theme,
                        cx,
                        |this, _, _, cx| {
                            if let Ok(cid) = extension_id().contribution(AI_REVIEW_VIEW) {
                                let _ = this.context.window.navigate(
                                    &this.context.repository,
                                    ViewTarget::Extension(cid),
                                    cx,
                                );
                            }
                        },
                    ));

                // Sub-repository filter & search toolbar + collapsible Add/Clone drawer.
                let repo_q = self.repo_search_input.read(cx).text().trim().to_lowercase();
                let filtered_repos: Vec<_> = ws
                    .overview
                    .repositories
                    .iter()
                    .filter(|r| {
                        match self.repo_filter {
                            RepoCardFilter::All => true,
                            RepoCardFilter::DirtyOnly => r.total_dirty_files > 0,
                            RepoCardFilter::NeedsSync => r
                                .worktrees
                                .first()
                                .is_some_and(|w| w.ahead > 0 || w.behind > 0),
                        }
                    })
                    .filter(|r| {
                        repo_q.is_empty()
                            || r.name.to_lowercase().contains(&repo_q)
                            || r.repo_id.to_lowercase().contains(&repo_q)
                            || r.abs_path.to_string_lossy().to_lowercase().contains(&repo_q)
                    })
                    .collect();

                let repo_filter_seg = SegmentedControl::new("ov_repo_filter")
                    .segment(Segment::new("rf_all", "全部").selected(self.repo_filter == RepoCardFilter::All))
                    .segment(Segment::new("rf_dirty", "含改动").selected(self.repo_filter == RepoCardFilter::DirtyOnly))
                    .segment(Segment::new("rf_sync", "待同步").selected(self.repo_filter == RepoCardFilter::NeedsSync))
                    .render(theme, scale, cx, |this, idx, _, cx| {
                        this.repo_filter = match idx {
                            1 => RepoCardFilter::DirtyOnly,
                            2 => RepoCardFilter::NeedsSync,
                            _ => RepoCardFilter::All,
                        };
                        cx.notify();
                    });

                let repo_toolbar = div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(
                                div()
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_size(theme.ui_text(12.5))
                                    .text_color(theme.colors.foreground.emphasis)
                                    .child(format!(
                                        "聚合子仓 ({}/{})",
                                        filtered_repos.len(),
                                        ws.overview.repositories.len()
                                    )),
                            )
                            .child(repo_filter_seg),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(6.0))
                            .child(div().w(px(180.0)).child(self.repo_search_input.clone()))
                            .child(design::compact_action(
                                "ov_add_repo_btn",
                                Some("icons/plus.svg"),
                                "纳管/克隆子仓",
                                false,
                                self.show_add_repo_drawer,
                                false,
                                Some("克隆新仓库或将已有本地 Git 目录注册到工作区清单".into()),
                                theme,
                                cx,
                                |this, _, _, cx| {
                                    this.show_add_repo_drawer = !this.show_add_repo_drawer;
                                    cx.notify();
                                },
                            )),
                    );

                let add_repo_drawer = self.show_add_repo_drawer.then(|| {
                    design::smooth_enter(
                        "add_repo_drawer_in",
                        design::flat_card(theme).child(
                            div()
                                .flex()
                                .flex_col()
                                .gap_2()
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .justify_between()
                                        .child(
                                            div()
                                                .font_weight(FontWeight::MEDIUM)
                                                .text_color(theme.colors.foreground.emphasis)
                                                .child("纳管或克隆子仓库到当前聚合工作空间（gitspace.toml / praxis.toml）"),
                                        )
                                        .child(design::icon_toolbar_btn(
                                            "close_add_repo",
                                            "icons/generic_close.svg",
                                            "收起",
                                            false,
                                            theme,
                                            cx,
                                            |this, _, _, cx| {
                                                this.show_add_repo_drawer = false;
                                                cx.notify();
                                            },
                                        )),
                                )
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap_2()
                                        .child(div().flex_1().child(self.add_repo_url_input.clone()))
                                        .child(div().w(px(190.0)).child(self.add_repo_path_input.clone())),
                                )
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap_2()
                                        .child(div().w(px(140.0)).child(self.add_repo_id_input.clone()))
                                        .child(div().w(px(160.0)).child(self.add_repo_name_input.clone()))
                                        .child(div().flex_1().child(self.add_repo_tpl_input.clone()))
                                        .child(design::compact_action(
                                            "confirm_add_repo",
                                            Some("icons/check.svg"),
                                            "确认纳管",
                                            true,
                                            false,
                                            false,
                                            None,
                                            theme,
                                            cx,
                                            |this, _, _, cx| this.run_add_or_clone_repo(cx),
                                        )),
                                ),
                        ),
                    )
                });

                // Clean 2-column sub-repo cards: ONLY 2 quiet actions + `···` / right-click menu!
                let mut grid = div().flex().flex_col().gap(px(10.0));
                if filtered_repos.is_empty() {
                    grid = grid.child(
                        div()
                            .p_4()
                            .text_color(theme.colors.foreground.secondary)
                            .child("当前筛选条件下没有匹配的子仓库。"),
                    );
                }
                for pair in filtered_repos.chunks(2) {
                    let mut row = div().flex().gap(px(10.0));
                    for repo in pair {
                        let main_wt = repo.worktrees.first();
                        let branch = main_wt.and_then(|w| w.branch.as_deref()).unwrap_or("-");
                        let ahead = main_wt.map(|w| w.ahead).unwrap_or(0);
                        let behind = main_wt.map(|w| w.behind).unwrap_or(0);
                        let rid = repo.repo_id.clone();
                        let rpath = repo.abs_path.clone();
                        let check_cmd = ws
                            .config
                            .find_repo(&repo.repo_id)
                            .and_then(|r| r.typecheck_commands.first().cloned());

                        let rid_b = rid.clone();
                        let rp_open = rpath.clone();
                        let rid_menu = rid.clone();
                        let rkind_menu = repo.kind.clone();
                        let rp_menu = rpath.clone();
                        let chk_menu = check_cmd.clone();
                        let rid_ctx = rid.clone();
                        let rkind_ctx = repo.kind.clone();
                        let rp_ctx = rpath.clone();
                        let chk_ctx = check_cmd.clone();

                        let sync_text = if ahead == 0 && behind == 0 {
                            branch.to_string()
                        } else {
                            format!("{branch}  ↑{ahead} ↓{behind}")
                        };

                        let card = div()
                            .id(SharedString::from(format!("rcard_{rid}")))
                            .flex_1()
                            .min_w_0()
                            .px_3()
                            .py(px(10.0))
                            .rounded(px(8.0))
                            .border_1()
                            .border_color(theme.colors.stroke.subtle)
                            .bg(theme.colors.surface.raised)
                            .hover_style(move |s| s.border_color(theme.colors.stroke.default))
                            .flex()
                            .flex_col()
                            .gap(px(8.0))
                            .on_mouse_down(
                                MouseButton::Right,
                                cx.listener(move |this, e: &MouseDownEvent, _, cx| {
                                    cx.stop_propagation();
                                    this.open_repo_menu(
                                        rid_ctx.clone(),
                                        rkind_ctx.clone(),
                                        rp_ctx.clone(),
                                        chk_ctx.clone(),
                                        e.position,
                                        cx,
                                    );
                                }),
                            )
                            .child(
                                div()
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
                                            .child(design::status_dot(
                                                if repo.total_dirty_files > 0 {
                                                    theme.colors.status.warning.foreground
                                                } else {
                                                    theme.colors.status.success.foreground
                                                },
                                                6.5,
                                            ))
                                            .child(
                                                div()
                                                    .font_weight(FontWeight::MEDIUM)
                                                    .text_size(theme.ui_text(13.0))
                                                    .text_color(theme.colors.foreground.emphasis)
                                                    .overflow_hidden()
                                                    .whitespace_nowrap()
                                                    .text_ellipsis()
                                                    .child(repo.name.clone()),
                                            )
                                            .child(
                                                div()
                                                    .text_size(theme.ui_text(11.0))
                                                    .text_color(theme.colors.foreground.secondary)
                                                    .child(repo.repo_id.clone()),
                                            ),
                                    )
                                    .child(design::semantic_pill(sync_text, theme.colors.status.info, theme)),
                            )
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
                                            .text_size(theme.ui_text(11.0))
                                            .text_color(theme.colors.foreground.secondary)
                                            .child(format!("{} 工作树", repo.worktrees.len()))
                                            .child("·")
                                            .child(if repo.total_dirty_files > 0 {
                                                div()
                                                    .text_color(theme.colors.status.warning.foreground)
                                                    .child(format!("{} 改动", repo.total_dirty_files))
                                            } else {
                                                div()
                                                    .text_color(theme.colors.status.success.foreground)
                                                    .child("干净")
                                            }),
                                    )
                                    .child(
                                        div()
                                            .flex()
                                            .items_center()
                                            .gap(px(4.0))
                                            .child(design::compact_action(
                                                format!("c_br_{rid}"),
                                                Some("icons/git_branch.svg"),
                                                "分支",
                                                false,
                                                false,
                                                false,
                                                Some("管理此子仓分支、工作树与提交优选".into()),
                                                theme,
                                                cx,
                                                move |this, _, _, cx| {
                                                    this.selected_repo_id = Some(rid_b.clone());
                                                    this.selected_branch_name = None;
                                                    this.switch_mode(HubMode::Branches, cx);
                                                },
                                            ))
                                            .child(design::compact_action(
                                                format!("c_open_{rid}"),
                                                None,
                                                "打开",
                                                false,
                                                false,
                                                false,
                                                Some("在独立标签页打开此仓库".into()),
                                                theme,
                                                cx,
                                                move |this, _, _, cx| {
                                                    let _ = this.context.window.open_workspace(vec![rp_open.clone()], cx);
                                                },
                                            ))
                                            .child(design::icon_menu_btn(
                                                format!("c_more_{rid}"),
                                                "icons/more_vertical.svg",
                                                "拉取 / 推送 / 储藏 / 编译校验 / 用本机软件打开",
                                                theme,
                                                cx,
                                                move |this, _, bounds, _, cx| {
                                                    this.open_repo_menu(
                                                        rid_menu.clone(),
                                                        rkind_menu.clone(),
                                                        rp_menu.clone(),
                                                        chk_menu.clone(),
                                                        design::anchor_below(bounds),
                                                        cx,
                                                    );
                                                },
                                            )),
                                    ),
                            );
                        row = row.child(card);
                    }
                    if pair.len() == 1 {
                        row = row.child(div().flex_1());
                    }
                    grid = grid.child(row);
                }

                let scroll = div()
                    .id("hub_overview_scroll")
                    .flex_1()
                    .overflow_y_scroll()
                    .p_4()
                    .flex()
                    .flex_col()
                    .gap_4()
                    .child(summary_strip)
                    .child(repo_toolbar)
                    .children(add_repo_drawer)
                    .child(grid);
                root.child(scroll)
            }
            HubMode::Branches => {
                // 3-Column Branches Workbench: Resizable Repo Rail | Searchable Branch List | Focused Inspector.
                let br_rail_w = self
                    .state_entity
                    .read(cx)
                    .settings
                    .layout
                    .hub_branch_rail_width;
                let br_rail_collapsed = self
                    .state_entity
                    .read(cx)
                    .settings
                    .layout
                    .hub_branch_rail_collapsed;

                let mut left_rail = div()
                    .id("br_repo_rail")
                    .w(px(br_rail_w))
                    .flex_shrink_0()
                    .h_full()
                    .overflow_y_scroll()
                    .bg(theme.colors.surface.canvas)
                    .p_2()
                    .flex()
                    .flex_col()
                    .gap(px(2.0))
                    .child(
                        div()
                            .px_2()
                            .py_1()
                            .flex()
                            .items_center()
                            .justify_between()
                            .child(
                                div()
                                    .text_size(theme.ui_text(11.0))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(theme.colors.foreground.secondary)
                                    .child(format!("子仓库 ({})", ws.overview.repositories.len())),
                            )
                            .child(design::icon_toolbar_btn(
                                "hub_br_collapse_rail",
                                "icons/chevron_left.svg",
                                "收起子仓库列表",
                                false,
                                theme,
                                cx,
                                |this, _, _, cx| {
                                    this.state_entity.update(cx, |s, cx| {
                                        s.settings.layout.hub_branch_rail_collapsed = true;
                                        let _ = s.save_settings();
                                        cx.notify();
                                    });
                                },
                            )),
                    );

                for (idx, repo) in ws.overview.repositories.iter().enumerate() {
                    let active = self.selected_repo_id.as_deref() == Some(repo.repo_id.as_str());
                    let rid = repo.repo_id.clone();
                    let default_br = ws
                        .config
                        .find_repo(&repo.repo_id)
                        .and_then(|c| c.default_branch.clone().or_else(|| c.template_branches.first().cloned()));
                    let head_br = repo
                        .worktrees
                        .first()
                        .and_then(|w| w.branch.as_deref())
                        .unwrap_or("-");
                    left_rail = left_rail.child(
                        div()
                            .id(SharedString::from(format!("rail_repo_{idx}")))
                            .w_full()
                            .px_2()
                            .py(px(6.0))
                            .rounded(px(6.0))
                            .bg(if active {
                                theme.colors.accent.solid.opacity(if theme.is_dark { 0.18 } else { 0.12 })
                            } else {
                                theme.colors.surface.canvas.opacity(0.0)
                            })
                            .hover_style(move |s| if active { s } else { s.bg(theme.hover_overlay()) })
                            .cursor_pointer()
                            .flex()
                            .flex_col()
                            .gap(px(1.5))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.selected_repo_id = Some(rid.clone());
                                this.selected_branch_name = default_br.clone();
                                this.selected_commit_oids.clear();
                                this.reload_active_mode_async(cx);
                            }))
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .justify_between()
                                    .gap_1()
                                    .child(
                                        div()
                                            .min_w_0()
                                            .overflow_hidden()
                                            .whitespace_nowrap()
                                            .text_ellipsis()
                                            .when(active, |d| d.font_weight(FontWeight::MEDIUM))
                                            .text_color(if active {
                                                theme.colors.foreground.emphasis
                                            } else {
                                                theme.colors.foreground.primary
                                            })
                                            .child(repo.name.clone()),
                                    )
                                    .when(repo.total_dirty_files > 0, |d| {
                                        d.child(
                                            div()
                                                .flex_shrink_0()
                                                .text_size(theme.ui_text(10.5))
                                                .text_color(theme.colors.status.warning.foreground)
                                                .child(format!("{}", repo.total_dirty_files)),
                                        )
                                    }),
                            )
                            .child(
                                div()
                                    .min_w_0()
                                    .overflow_hidden()
                                    .whitespace_nowrap()
                                    .text_ellipsis()
                                    .text_size(theme.ui_text(10.5))
                                    .text_color(theme.colors.foreground.secondary)
                                    .child(head_br.to_string()),
                            ),
                    );
                }

                let cur_repo_st = self
                    .selected_repo_id
                    .as_deref()
                    .and_then(|id| ws.overview.repositories.iter().find(|r| r.repo_id == id));
                let cur_repo_cfg = self
                    .selected_repo_id
                    .as_deref()
                    .and_then(|id| ws.config.find_repo(id));
                let cur_head_branch = cur_repo_st
                    .and_then(|r| r.worktrees.first())
                    .and_then(|w| w.branch.clone())
                    .unwrap_or_else(|| "-".to_string());

                // Clean sub-tab switcher at top of Branches/Worktrees/Tags&Remotes workbench.
                let sub_tab_seg = SegmentedControl::new("br_sub_tab_seg")
                    .segment(
                        Segment::new("bst_br", "分支管理")
                            .icon("icons/git_branch.svg")
                            .selected(self.branch_sub_tab == BranchSubTab::Branches),
                    )
                    .segment(
                        Segment::new("bst_wt", "工作树管理")
                            .icon("icons/git_worktree.svg")
                            .selected(self.branch_sub_tab == BranchSubTab::Worktrees),
                    )
                    .segment(
                        Segment::new("bst_tr", "标签与远端")
                            .icon("icons/tag.svg")
                            .selected(self.branch_sub_tab == BranchSubTab::TagsRemotes),
                    )
                    .render(theme, scale, cx, |this, idx, _, cx| {
                        this.branch_sub_tab = match idx {
                            1 => BranchSubTab::Worktrees,
                            2 => BranchSubTab::TagsRemotes,
                            _ => BranchSubTab::Branches,
                        };
                        this.reload_active_mode_async(cx);
                    });

                let mut sub_tab_bar = div()
                    .px_3()
                    .py(px(6.0))
                    .border_b_1()
                    .border_color(theme.colors.stroke.subtle)
                    .bg(theme.colors.surface.chrome.opacity(0.6))
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(sub_tab_seg);
                if let Some(rst) = cur_repo_st {
                    sub_tab_bar = sub_tab_bar.child(
                        div()
                            .text_size(theme.ui_text(11.0))
                            .text_color(theme.colors.foreground.secondary)
                            .child(format!(
                                "{} · HEAD: {} · {} 工作树",
                                rst.name,
                                cur_head_branch,
                                rst.worktrees.len()
                            )),
                    );
                }

                let main_body = match self.branch_sub_tab {
                    BranchSubTab::Branches => {
                        let ws_id = ws.config.id.clone();
                        let rid_now = cur_repo_st
                            .map(|r| r.repo_id.clone())
                            .unwrap_or_else(|| "backend".to_string());
                        let repo_key = BranchVisibilityRule::repo_key(&ws_id, &rid_now);
                        let (vis_rules, hide_merged_task, hide_other_cust) = {
                            let s = self.state_entity.read(cx);
                            (
                                s.settings.branch_visibility.clone(),
                                s.settings.hide_merged_task_branches,
                                s.settings.hide_other_customer_remotes,
                            )
                        };

                        // Build classification role map from workspace taxonomy for accurate role pills.
                        let mut role_map: BTreeMap<String, (&'static str, gitcomet_ui_kit::theme::StatusColorSet)> =
                            BTreeMap::new();
                        let mut relevant_remote_set: BTreeSet<String> = BTreeSet::new();
                        if let Some(tax) = cur_repo_st.and_then(|r| r.taxonomy.as_ref()) {
                            for b in &tax.local_template {
                                role_map.insert(b.name.clone(), ("本地模板", theme.colors.status.success));
                            }
                            for b in &tax.upstream_template {
                                role_map.insert(b.name.clone(), ("上游模板", theme.colors.status.info));
                            }
                            for b in &tax.release {
                                role_map.insert(b.name.clone(), ("发布", theme.colors.status.danger));
                            }
                            for b in &tax.active_tasks {
                                role_map.insert(b.name.clone(), ("需求", theme.colors.status.warning));
                            }
                            for b in &tax.relevant_remotes {
                                relevant_remote_set.insert(b.name.clone());
                            }
                        }

                        let search_q = self.branch_search_input.read(cx).text().trim().to_lowercase();
                        let now_ts = std::time::SystemTime::now()
                            .duration_since(std::time::UNIX_EPOCH)
                            .map(|d| d.as_secs() as i64)
                            .unwrap_or(0);
                        let my_name = self.git_user_name.as_deref().unwrap_or("").to_lowercase();

                        let mut hidden_by_rules = 0usize;
                        let mut visible_branches: Vec<(&BranchRichInfo, &'static str, gitcomet_ui_kit::theme::StatusColorSet, bool, bool)> =
                            Vec::new();

                        for b in &self.rich_branches {
                            let is_pinned = vis_rules.is_pinned(&repo_key, &b.name);
                            let (role_lbl, role_col) = role_map.get(&b.name).copied().unwrap_or_else(|| {
                                if b.is_remote {
                                    ("远端", theme.colors.status.info)
                                } else {
                                    ("本地", theme.colors.status.info)
                                }
                            });

                            let is_core = matches!(role_lbl, "本地模板" | "上游模板" | "发布")
                                || is_pinned
                                || b.is_head
                                || b.worktree_path.is_some();

                            // Category filter
                            let cat_ok = match self.branch_filter {
                                BranchFilter::All => true,
                                BranchFilter::Core => is_core || role_lbl == "需求",
                                BranchFilter::Pinned => is_pinned,
                                BranchFilter::Templates => matches!(role_lbl, "本地模板" | "上游模板"),
                                BranchFilter::Release => role_lbl == "发布",
                                BranchFilter::Tasks => role_lbl == "需求" || b.name.starts_with("praxis/"),
                                BranchFilter::Local => !b.is_remote,
                                BranchFilter::Remotes => b.is_remote,
                            };
                            if !cat_ok {
                                continue;
                            }

                            // Conditional show/hide rules (Fork & IDEA visibility rules)
                            let mut rule_hidden = vis_rules.matches_hidden_rule(&repo_key, &b.name, b.is_remote);
                            if !rule_hidden
                                && hide_other_cust
                                && b.is_remote
                                && !relevant_remote_set.is_empty()
                                && !relevant_remote_set.contains(&b.name)
                            {
                                rule_hidden = true;
                            }
                            if !rule_hidden
                                && hide_merged_task
                                && !b.is_remote
                                && b.name.starts_with("praxis/")
                                && b.merged_into_template
                                && b.worktree_path.is_none()
                            {
                                rule_hidden = true;
                            }
                            if rule_hidden {
                                hidden_by_rules += 1;
                                if !self.branch_show_hidden_override {
                                    continue;
                                }
                            }

                            // Multi-dimensional conditions
                            if self.branch_only_mine
                                && !my_name.is_empty()
                                && !b.author.to_lowercase().contains(&my_name)
                            {
                                continue;
                            }
                            if self.branch_only_with_worktree && b.worktree_path.is_none() {
                                continue;
                            }
                            match self.branch_merge_filter {
                                BranchMergeFilter::All => {}
                                BranchMergeFilter::UnmergedOnly => {
                                    if b.merged_into_template {
                                        continue;
                                    }
                                }
                                BranchMergeFilter::MergedOnly => {
                                    if !b.merged_into_template {
                                        continue;
                                    }
                                }
                            }
                            if let Some(days) = self.branch_active_days {
                                let cutoff = now_ts - (days as i64) * 86_400;
                                if b.committer_unix < cutoff {
                                    continue;
                                }
                            }
                            if !search_q.is_empty() {
                                let hay = format!("{} {} {}", b.name, b.author, b.subject).to_lowercase();
                                if !hay.contains(&search_q) {
                                    continue;
                                }
                            }
                            visible_branches.push((b, role_lbl, role_col, is_pinned, rule_hidden));
                        }

                        // Sort: Pinned -> HEAD -> Active Worktree -> Newest committer date
                        visible_branches.sort_by(|a, b| {
                            b.3.cmp(&a.3)
                                .then_with(|| b.0.is_head.cmp(&a.0.is_head))
                                .then_with(|| b.0.worktree_path.is_some().cmp(&a.0.worktree_path.is_some()))
                                .then_with(|| b.0.committer_unix.cmp(&a.0.committer_unix))
                        });

                        let cond_active_n = usize::from(self.branch_only_mine)
                            + usize::from(self.branch_only_with_worktree)
                            + usize::from(self.branch_merge_filter != BranchMergeFilter::All)
                            + usize::from(self.branch_active_days.is_some());

                        let ws_id_vis = ws_id.clone();
                        let rid_vis = rid_now.clone();
                        let center_hdr = div()
                            .px_3()
                            .py(px(6.0))
                            .border_b_1()
                            .border_color(theme.colors.stroke.subtle)
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap(px(6.0))
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(5.0))
                                    .child(design::dropdown_trigger(
                                        "br_cat_pick",
                                        Some("icons/git_branch.svg"),
                                        self.branch_filter.label_zh(),
                                        Some((
                                            SharedString::from(format!("{}", visible_branches.len())),
                                            theme.colors.status.info,
                                        )),
                                        false,
                                        "切换分支分类视图（全部/核心/置顶/模板/发布/需求/本地/远端）",
                                        theme,
                                        cx,
                                        |this, _, bounds, _, cx| this.open_branch_category_menu(bounds, cx),
                                    ))
                                    .child(design::dropdown_trigger(
                                        "br_cond_pick",
                                        Some("icons/cog.svg"),
                                        "条件筛选",
                                        (cond_active_n > 0).then(|| {
                                            (
                                                SharedString::from(format!("{cond_active_n}")),
                                                theme.colors.status.warning,
                                            )
                                        }),
                                        cond_active_n > 0,
                                        "按仅我提交、合并状态、活跃天数、是否已建工作树、前缀分组筛选",
                                        theme,
                                        cx,
                                        |this, _, bounds, _, cx| this.open_branch_conditions_menu(bounds, cx),
                                    ))
                                    .child(design::dropdown_trigger(
                                        "br_vis_pick",
                                        Some("icons/eye_off.svg"),
                                        "显隐规则",
                                        (hidden_by_rules > 0).then(|| {
                                            (
                                                SharedString::from(format!("隐 {hidden_by_rules}")),
                                                if self.branch_show_hidden_override {
                                                    theme.colors.status.warning
                                                } else {
                                                    theme.colors.status.info
                                                },
                                            )
                                        }),
                                        self.branch_show_hidden_override || !vis_rules.hidden_prefixes.is_empty(),
                                        "配置自定义隐藏前缀、隐藏其他客户远端、临时显示或恢复已隐藏分支",
                                        theme,
                                        cx,
                                        move |this, _, bounds, _, cx| {
                                            this.open_branch_visibility_menu(
                                                ws_id_vis.clone(),
                                                rid_vis.clone(),
                                                hidden_by_rules,
                                                bounds,
                                                cx,
                                            );
                                        },
                                    )),
                            )
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(5.0))
                                    .child(div().w(px(164.0)).child(self.branch_search_input.clone()))
                                    .child(design::icon_toolbar_btn(
                                        "br_new_btn",
                                        "icons/plus.svg",
                                        "基于当前选中分支新建本地分支",
                                        self.show_create_branch_form,
                                        theme,
                                        cx,
                                        |this, _, _, cx| {
                                            this.show_create_branch_form = !this.show_create_branch_form;
                                            this.show_create_wt_form = false;
                                            this.show_rename_branch_form = false;
                                            cx.notify();
                                        },
                                    )),
                            );

                        let hide_prefix_bar = self.show_hide_prefix_form.then(|| {
                            div()
                                .px_3()
                                .py(px(5.0))
                                .border_b_1()
                                .border_color(theme.colors.stroke.subtle)
                                .bg(theme.colors.surface.raised)
                                .flex()
                                .items_center()
                                .gap_2()
                                .child(div().flex_1().child(self.hide_prefix_input.clone()))
                                .child(design::compact_action(
                                    "add_hid_pref_go",
                                    None,
                                    "添加隐藏前缀",
                                    true,
                                    false,
                                    false,
                                    None,
                                    theme,
                                    cx,
                                    |this, _, _, cx| {
                                        let p = this.hide_prefix_input.read(cx).text().trim().to_string();
                                        this.add_hidden_prefix_rule(p, cx);
                                    },
                                ))
                                .child(design::icon_toolbar_btn(
                                    "close_hid_pref",
                                    "icons/generic_close.svg",
                                    "收起",
                                    false,
                                    theme,
                                    cx,
                                    |this, _, _, cx| {
                                        this.show_hide_prefix_form = false;
                                        cx.notify();
                                    },
                                ))
                        });

                        let mut br_rows_list = div()
                            .id("br_center_list")
                            .flex_1()
                            .overflow_y_scroll()
                            .p_2()
                            .flex()
                            .flex_col()
                            .gap(px(2.0));

                        if visible_branches.is_empty() {
                            br_rows_list = br_rows_list.child(
                                div()
                                    .p_4()
                                    .text_color(theme.colors.foreground.secondary)
                                    .child(if hidden_by_rules > 0 {
                                        format!("当前条件下无可见分支（有 {hidden_by_rules} 条被显隐规则隐藏，可在上方「显隐规则」中临时展开）。")
                                    } else {
                                        "当前筛选条件下没有匹配的分支。".to_string()
                                    }),
                            );
                        } else {
                            // Group by prefix (IDEA / Fork tree-folder feel) or flat list!
                            let mut groups: BTreeMap<String, Vec<usize>> = BTreeMap::new();
                            if vis_rules.group_by_prefix {
                                for (i, (b, role_lbl, _, is_pinned, _)) in visible_branches.iter().enumerate() {
                                    let gname = if *is_pinned {
                                        "0_★ 置顶收藏".to_string()
                                    } else if matches!(*role_lbl, "本地模板" | "上游模板" | "发布") {
                                        "1_核心 / 模板 / 发布".to_string()
                                    } else if let Some((pref, _)) = b.name.split_once('/') {
                                        format!("2_{pref}/")
                                    } else if b.is_remote {
                                        "3_远端分支".to_string()
                                    } else {
                                        "2_本地其他".to_string()
                                    };
                                    groups.entry(gname).or_default().push(i);
                                }
                            } else {
                                groups.insert("0_全部匹配分支".to_string(), (0..visible_branches.len()).collect());
                            }

                            let mut row_counter = 0usize;
                            for (gkey, indices) in groups {
                                let label = gkey.split_once('_').map(|(_, r)| r).unwrap_or(&gkey).to_string();
                                let collapsed = self.collapsed_branch_groups.contains(&gkey);
                                if vis_rules.group_by_prefix {
                                    let gk_toggle = gkey.clone();
                                    br_rows_list = br_rows_list.child(
                                        div()
                                            .id(SharedString::from(format!("br_grp_{row_counter}")))
                                            .px_2()
                                            .py(px(4.0))
                                            .rounded(px(4.0))
                                            .cursor_pointer()
                                            .hover_style(move |s| s.bg(theme.hover_overlay()))
                                            .flex()
                                            .items_center()
                                            .justify_between()
                                            .text_size(theme.ui_text(11.0))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(theme.colors.foreground.secondary)
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                if !this.collapsed_branch_groups.remove(&gk_toggle) {
                                                    this.collapsed_branch_groups.insert(gk_toggle.clone());
                                                }
                                                cx.notify();
                                            }))
                                            .child(format!(
                                                "{} {label}",
                                                if collapsed { "▸" } else { "▾" }
                                            ))
                                            .child(format!("{}", indices.len())),
                                    );
                                }
                                if collapsed {
                                    row_counter += 1;
                                    continue;
                                }

                                for idx in indices.into_iter().take(100) {
                                    let (b, role_lbl, role_col, is_pinned, is_rule_hidden) = visible_branches[idx];
                                    let is_sel = self.selected_branch_name.as_deref() == Some(b.name.as_str());
                                    let b_pick = b.name.clone();
                                    let b_ctx = b.name.clone();
                                    let is_remote = b.is_remote;
                                    let ws_ctx = ws_id.clone();
                                    let rid_ctx = rid_now.clone();
                                    let rkind_ctx = cur_repo_st.map(|r| r.kind.clone()).unwrap_or_default();
                                    let rdir_ctx = cur_repo_st.map(|r| r.abs_path.clone()).unwrap_or_default();
                                    let linked_wt_ctx = b.worktree_path.clone();
                                    let head_ctx = cur_head_branch.clone();
                                    let track_str = if b.ahead > 0 || b.behind > 0 {
                                        Some(format!("↑{} ↓{}", b.ahead, b.behind))
                                    } else {
                                        None
                                    };
                                    let b_idx = row_counter;
                                    row_counter += 1;

                                    br_rows_list = br_rows_list.child(
                                        div()
                                            .id(SharedString::from(format!("btable_{b_idx}")))
                                            .w_full()
                                            .px(px(10.0))
                                            .py(px(5.5))
                                            .rounded(px(6.0))
                                            .bg(if is_sel {
                                                theme.colors.accent.solid.opacity(if theme.is_dark { 0.18 } else { 0.12 })
                                            } else {
                                                theme.colors.surface.canvas.opacity(0.0)
                                            })
                                            .hover_style(move |s| if is_sel { s } else { s.bg(theme.hover_overlay()) })
                                            .cursor_pointer()
                                            .flex()
                                            .items_center()
                                            .justify_between()
                                            .gap_2()
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                this.selected_branch_name = Some(b_pick.clone());
                                                this.selected_commit_oids.clear();
                                                this.expanded_commit_oid = None;
                                                this.expanded_commit_files.clear();
                                                this.reload_active_mode_async(cx);
                                            }))
                                            .on_mouse_down(
                                                MouseButton::Right,
                                                cx.listener(move |this, e: &MouseDownEvent, _, cx| {
                                                    cx.stop_propagation();
                                                    this.open_branch_context_menu(
                                                        ws_ctx.clone(),
                                                        rid_ctx.clone(),
                                                        rkind_ctx.clone(),
                                                        rdir_ctx.clone(),
                                                        linked_wt_ctx.clone(),
                                                        b_ctx.clone(),
                                                        is_remote,
                                                        head_ctx.clone(),
                                                        e.position,
                                                        cx,
                                                    );
                                                }),
                                            )
                                            .child(
                                                div()
                                                    .flex_1()
                                                    .min_w_0()
                                                    .flex()
                                                    .items_center()
                                                    .gap(px(6.0))
                                                    .when(is_pinned, |d| {
                                                        d.child(
                                                            div()
                                                                .flex_shrink_0()
                                                                .text_size(theme.ui_text(11.0))
                                                                .text_color(theme.colors.status.warning.foreground)
                                                                .child("★"),
                                                        )
                                                    })
                                                    .child(design::semantic_pill(role_lbl, role_col, theme))
                                                    .child(
                                                        div()
                                                            .flex_1()
                                                            .min_w_0()
                                                            .overflow_hidden()
                                                            .whitespace_nowrap()
                                                            .text_ellipsis()
                                                            .when(is_sel, |d| d.font_weight(FontWeight::MEDIUM))
                                                            .text_color(if is_rule_hidden {
                                                                theme.colors.foreground.disabled
                                                            } else if is_sel {
                                                                theme.colors.foreground.emphasis
                                                            } else {
                                                                theme.colors.foreground.primary
                                                            })
                                                            .child(b.name.clone()),
                                                    ),
                                            )
                                            .child(
                                                div()
                                                    .flex_shrink_0()
                                                    .flex()
                                                    .items_center()
                                                    .gap(px(5.0))
                                                    .children(b.is_head.then(|| {
                                                        design::semantic_pill("当前", theme.colors.status.success, theme)
                                                    }))
                                                    .children(b.worktree_path.is_some().then(|| {
                                                        design::semantic_pill(
                                                            if b.worktree_dirty > 0 {
                                                                format!("工作树({})", b.worktree_dirty)
                                                            } else {
                                                                "工作树".to_string()
                                                            },
                                                            if b.worktree_dirty > 0 {
                                                                theme.colors.status.warning
                                                            } else {
                                                                theme.colors.status.info
                                                            },
                                                            theme,
                                                        )
                                                    }))
                                                    .children(track_str.map(|t| {
                                                        div()
                                                            .text_size(theme.ui_text(10.5))
                                                            .text_color(theme.colors.foreground.secondary)
                                                            .child(t)
                                                    }))
                                                    .child(
                                                        div()
                                                            .text_size(theme.ui_text(10.5))
                                                            .text_color(theme.colors.foreground.secondary)
                                                            .child(format!("{} · {}", b.author, b.relative_date)),
                                                    ),
                                            ),
                                    );
                                }
                            }
                        }

                        let center_col = div()
                            .flex_1()
                            .min_w_0()
                            .h_full()
                            .flex()
                            .flex_col()
                            .child(center_hdr)
                            .children(hide_prefix_bar)
                            .child(br_rows_list);

                        // Right column: Resizable flat Inspector separated by draggable splitter.
                        let insp_w = self
                            .state_entity
                            .read(cx)
                            .settings
                            .layout
                            .hub_stash_rail_width;
                        let sel_br = self.selected_branch_name.clone().unwrap_or_else(|| "-".to_string());
                        let sel_rich = self.rich_branches.iter().find(|b| b.name == sel_br);
                        let mut inspector = div()
                            .id("br_right_inspector")
                            .w(px(insp_w))
                            .flex_shrink_0()
                            .h_full()
                            .overflow_y_scroll()
                            .bg(theme.colors.surface.raised.opacity(0.6))
                            .flex()
                            .flex_col();

                        if let Some(repo_st) = cur_repo_st {
                            let repo_dir_co = repo_st.abs_path.clone();
                            let repo_dir_mg = repo_st.abs_path.clone();
                            let repo_dir_rb = repo_st.abs_path.clone();
                            let repo_dir_ctx = repo_st.abs_path.clone();
                            let repo_id_mg = repo_st.repo_id.clone();
                            let repo_id_ctx = repo_st.repo_id.clone();
                            let repo_kind_ctx = repo_st.kind.clone();
                            let ws_id_ctx = ws_id.clone();
                            let br_co = sel_br.clone();
                            let br_mg = sel_br.clone();
                            let br_rb = sel_br.clone();
                            let br_ctx = sel_br.clone();
                            let is_sel_remote = sel_rich.is_some_and(|r| r.is_remote);
                            let linked_wt_sel = sel_rich.and_then(|r| r.worktree_path.clone()).or_else(|| {
                                repo_st
                                    .worktrees
                                    .iter()
                                    .find(|w| w.branch.as_deref() == Some(sel_br.as_str()))
                                    .map(|w| w.path.clone())
                            });
                            let head_ctx = cur_head_branch.clone();
                            let has_setup_cmds = cur_repo_cfg
                                .is_some_and(|c| !c.worktree_setup_commands.is_empty());

                            let meta_line = if let Some(r) = sel_rich {
                                format!(
                                    "{} · {} · {}{}",
                                    r.author,
                                    r.relative_date,
                                    if r.merged_into_template { "已合入模板" } else { "未合入模板" },
                                    r.upstream
                                        .as_deref()
                                        .map(|u| format!(" · 上游 {u}"))
                                        .unwrap_or_default()
                                )
                            } else {
                                format!("{} · 当前检出：{cur_head_branch}", repo_st.name)
                            };

                            let mut top_sec = div()
                                .p_3()
                                .border_b_1()
                                .border_color(theme.colors.stroke.subtle)
                                .flex()
                                .flex_col()
                                .gap(px(7.0))
                                .child(
                                    div()
                                        .text_size(theme.ui_text(11.0))
                                        .text_color(theme.colors.foreground.secondary)
                                        .overflow_hidden()
                                        .whitespace_nowrap()
                                        .text_ellipsis()
                                        .child(meta_line),
                                )
                                .child(
                                    div()
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_size(theme.ui_text(13.0))
                                        .text_color(theme.colors.foreground.emphasis)
                                        .overflow_hidden()
                                        .whitespace_nowrap()
                                        .text_ellipsis()
                                        .child(sel_br.clone()),
                                )
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap(px(5.0))
                                        .child(design::compact_action(
                                            "insp_co",
                                            Some("icons/git_branch.svg"),
                                            "检出",
                                            true,
                                            false,
                                            false,
                                            Some("将主仓库切换至此分支".into()),
                                            theme,
                                            cx,
                                            move |this, _, _, cx| {
                                                this.run_checkout_async(repo_dir_co.clone(), br_co.clone(), cx);
                                            },
                                        ))
                                        .child(design::compact_action(
                                            "insp_mg",
                                            Some("icons/git_merge.svg"),
                                            "合入",
                                            false,
                                            false,
                                            false,
                                            Some(format!("将所选分支合入 {cur_head_branch}").into()),
                                            theme,
                                            cx,
                                            move |this, _, _, cx| {
                                                this.run_merge_async(
                                                    repo_id_mg.clone(),
                                                    repo_dir_mg.clone(),
                                                    br_mg.clone(),
                                                    cx,
                                                );
                                            },
                                        ))
                                        .child(design::compact_action(
                                            "insp_rb",
                                            Some("icons/refresh.svg"),
                                            "变基",
                                            false,
                                            false,
                                            false,
                                            Some(format!("将 {cur_head_branch} 变基到此分支（冲突自动安全中止）").into()),
                                            theme,
                                            cx,
                                            move |this, _, _, cx| {
                                                this.run_rebase_async(repo_dir_rb.clone(), br_rb.clone(), cx);
                                            },
                                        ))
                                        .child(design::compact_action(
                                            "insp_wt_toggle",
                                            Some("icons/git_worktree.svg"),
                                            "工作树",
                                            false,
                                            self.show_create_wt_form,
                                            false,
                                            Some("基于此分支派生新的关联工作树".into()),
                                            theme,
                                            cx,
                                            |this, _, _, cx| {
                                                this.show_create_wt_form = !this.show_create_wt_form;
                                                this.show_create_branch_form = false;
                                                this.show_rename_branch_form = false;
                                                cx.notify();
                                            },
                                        ))
                                        .child(design::icon_menu_btn(
                                            "insp_more_br",
                                            "icons/more_vertical.svg",
                                            "新建子分支 / 重命名 / 推送设上游 / 置顶 / 隐藏 / 删除 / 本机软件打开",
                                            theme,
                                            cx,
                                            move |this, _, bounds, _, cx| {
                                                this.open_branch_context_menu(
                                                    ws_id_ctx.clone(),
                                                    repo_id_ctx.clone(),
                                                    repo_kind_ctx.clone(),
                                                    repo_dir_ctx.clone(),
                                                    linked_wt_sel.clone(),
                                                    br_ctx.clone(),
                                                    is_sel_remote,
                                                    head_ctx.clone(),
                                                    design::anchor_below(bounds),
                                                    cx,
                                                );
                                            },
                                        )),
                                );

                            if self.show_create_branch_form {
                                top_sec = top_sec.child(
                                    design::smooth_enter(
                                        "create_br_in",
                                        div()
                                            .pt_2()
                                            .border_t_1()
                                            .border_color(theme.colors.stroke.subtle)
                                            .flex()
                                            .flex_col()
                                            .gap(px(6.0))
                                            .child(self.new_branch_name_input.clone())
                                            .child(
                                                div()
                                                    .flex()
                                                    .justify_end()
                                                    .gap(px(5.0))
                                                    .child(design::compact_action(
                                                        "insp_new_br_only",
                                                        None,
                                                        "仅创建",
                                                        false,
                                                        false,
                                                        false,
                                                        None,
                                                        theme,
                                                        cx,
                                                        |this, _, _, cx| this.run_create_branch(false, cx),
                                                    ))
                                                    .child(design::compact_action(
                                                        "insp_new_br_co",
                                                        Some("icons/plus.svg"),
                                                        "创建并检出",
                                                        true,
                                                        false,
                                                        false,
                                                        None,
                                                        theme,
                                                        cx,
                                                        |this, _, _, cx| this.run_create_branch(true, cx),
                                                    )),
                                            ),
                                    ),
                                );
                            }

                            if self.show_rename_branch_form {
                                top_sec = top_sec.child(
                                    design::smooth_enter(
                                        "rename_br_in",
                                        div()
                                            .pt_2()
                                            .border_t_1()
                                            .border_color(theme.colors.stroke.subtle)
                                            .flex()
                                            .flex_col()
                                            .gap(px(6.0))
                                            .child(self.rename_branch_input.clone())
                                            .child(
                                                div()
                                                    .flex()
                                                    .justify_end()
                                                    .child(design::compact_action(
                                                        "insp_rename_go",
                                                        Some("icons/check.svg"),
                                                        "确认重命名",
                                                        true,
                                                        false,
                                                        false,
                                                        None,
                                                        theme,
                                                        cx,
                                                        |this, _, _, cx| this.run_rename_branch(cx),
                                                    )),
                                            ),
                                    ),
                                );
                            }

                            if self.show_create_wt_form {
                                top_sec = top_sec.child(
                                    design::smooth_enter(
                                        "create_wt_in",
                                        div()
                                            .pt_2()
                                            .border_t_1()
                                            .border_color(theme.colors.stroke.subtle)
                                            .flex()
                                            .flex_col()
                                            .gap(px(6.0))
                                            .child(self.new_wt_branch_input.clone())
                                            .child(
                                                div()
                                                    .flex()
                                                    .items_center()
                                                    .justify_between()
                                                    .gap_2()
                                                    .child(if has_setup_cmds {
                                                        design::compact_action(
                                                            "insp_wt_setup_tog",
                                                            Some(if self.run_setup_on_wt_create {
                                                                "icons/circle_check.svg"
                                                            } else {
                                                                "icons/cog.svg"
                                                            }),
                                                            "建后跑初始化",
                                                            false,
                                                            self.run_setup_on_wt_create,
                                                            false,
                                                            Some("创建工作树后自动运行工作区清单的 worktree_setup_commands".into()),
                                                            theme,
                                                            cx,
                                                            |this, _, _, cx| {
                                                                this.run_setup_on_wt_create =
                                                                    !this.run_setup_on_wt_create;
                                                                cx.notify();
                                                            },
                                                        )
                                                        .into_any_element()
                                                    } else {
                                                        div().into_any_element()
                                                    })
                                                    .child(design::compact_action(
                                                        "insp_new_wt",
                                                        Some("icons/plus.svg"),
                                                        "创建并复制配置",
                                                        true,
                                                        false,
                                                        false,
                                                        None,
                                                        theme,
                                                        cx,
                                                        |this, _, _, cx| this.run_create_worktree(cx),
                                                    )),
                                            ),
                                    ),
                                );
                            }
                            inspector = inspector.child(top_sec);

                            // Section 2: Filterable commits on selected branch + expandable changed files!
                            let picked_n = self.selected_commit_oids.len();
                            let mut cm_hdr = div()
                                .flex()
                                .items_center()
                                .justify_between()
                                .gap_2()
                                .child(
                                    div()
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_size(theme.ui_text(11.5))
                                        .text_color(theme.colors.foreground.secondary)
                                        .child(format!("提交记录 ({})", self.branch_commits.len())),
                                );
                            if picked_n > 0 {
                                cm_hdr = cm_hdr.child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap(px(4.0))
                                        .child(design::compact_action(
                                            "insp_cp",
                                            None,
                                            format!("优选 ({picked_n})"),
                                            true,
                                            false,
                                            false,
                                            Some("将所选提交优选到当前分支".into()),
                                            theme,
                                            cx,
                                            |this, _, _, cx| this.run_commit_batch_action(false, cx),
                                        ))
                                        .child(design::compact_action(
                                            "insp_rv",
                                            None,
                                            "回滚",
                                            false,
                                            false,
                                            true,
                                            Some("生成反向提交回滚所选改动".into()),
                                            theme,
                                            cx,
                                            |this, _, _, cx| this.run_commit_batch_action(true, cx),
                                        )),
                                );
                            } else {
                                cm_hdr = cm_hdr.child(design::compact_action(
                                    "insp_cm_nomerge",
                                    None,
                                    if self.branch_commit_exclude_merges {
                                        "已排除合并"
                                    } else {
                                        "排除合并"
                                    },
                                    false,
                                    self.branch_commit_exclude_merges,
                                    false,
                                    None,
                                    theme,
                                    cx,
                                    |this, _, _, cx| {
                                        this.branch_commit_exclude_merges =
                                            !this.branch_commit_exclude_merges;
                                        this.reload_active_mode_async(cx);
                                    },
                                ));
                            }

                            let cm_filter_row = div()
                                .flex()
                                .items_center()
                                .gap(px(5.0))
                                .child(div().flex_1().child(self.branch_commit_filter_input.clone()))
                                .child(design::compact_action(
                                    "insp_cm_go",
                                    None,
                                    "筛选",
                                    false,
                                    false,
                                    false,
                                    None,
                                    theme,
                                    cx,
                                    |this, _, _, cx| this.reload_active_mode_async(cx),
                                ));

                            let mut cm_sec = div()
                                .p_3()
                                .flex()
                                .flex_col()
                                .gap(px(5.0))
                                .child(cm_hdr)
                                .child(cm_filter_row);

                            for (c_idx, c) in self.branch_commits.iter().enumerate() {
                                let checked = self.selected_commit_oids.contains(&c.oid);
                                let is_expanded = self.expanded_commit_oid.as_deref() == Some(c.oid.as_str());
                                let oid_chk = c.oid.clone();
                                let oid_exp = c.oid.clone();
                                let rp_exp = repo_st.abs_path.clone();

                                let mut row_col = div().flex().flex_col().gap(px(2.0)).child(
                                    div()
                                        .id(SharedString::from(format!("insp_cm_{c_idx}")))
                                        .px_2()
                                        .py(px(5.0))
                                        .rounded(px(6.0))
                                        .bg(if checked || is_expanded {
                                            theme.colors.accent.solid.opacity(if theme.is_dark { 0.16 } else { 0.10 })
                                        } else {
                                            theme.colors.surface.canvas.opacity(0.0)
                                        })
                                        .hover_style(move |s| {
                                            if checked || is_expanded {
                                                s
                                            } else {
                                                s.bg(theme.hover_overlay())
                                            }
                                        })
                                        .cursor_pointer()
                                        .flex()
                                        .items_start()
                                        .gap(px(6.0))
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            this.toggle_expand_commit(rp_exp.clone(), oid_exp.clone(), cx);
                                        }))
                                        .child(
                                            div()
                                                .id(SharedString::from(format!("insp_chk_{c_idx}")))
                                                .pt(px(2.0))
                                                .flex_shrink_0()
                                                .on_click(cx.listener(move |this, _, _, cx| {
                                                    cx.stop_propagation();
                                                    if !this.selected_commit_oids.remove(&oid_chk) {
                                                        this.selected_commit_oids.insert(oid_chk.clone());
                                                    }
                                                    cx.notify();
                                                }))
                                                .child(if checked {
                                                    svg_icon("icons/circle_check.svg", theme.colors.accent.foreground, px(12.0))
                                                        .into_any_element()
                                                } else {
                                                    div()
                                                        .w(px(11.0))
                                                        .h(px(11.0))
                                                        .rounded(px(3.0))
                                                        .border_1()
                                                        .border_color(theme.colors.stroke.default)
                                                        .into_any_element()
                                                }),
                                        )
                                        .child(
                                            div()
                                                .flex_1()
                                                .min_w_0()
                                                .flex()
                                                .flex_col()
                                                .gap(px(1.5))
                                                .child(
                                                    div()
                                                        .overflow_hidden()
                                                        .whitespace_nowrap()
                                                        .text_ellipsis()
                                                        .text_color(theme.colors.foreground.primary)
                                                        .child(c.subject.clone()),
                                                )
                                                .child(
                                                    div()
                                                        .text_size(theme.ui_text(10.5))
                                                        .text_color(theme.colors.foreground.secondary)
                                                        .child(format!("{} · {} · {}", c.short_oid, c.author, c.date)),
                                                ),
                                        ),
                                );

                                if is_expanded {
                                    let mut fbox = div()
                                        .ml(px(18.0))
                                        .px_2()
                                        .py(px(4.0))
                                        .rounded(px(5.0))
                                        .bg(theme.colors.surface.canvas)
                                        .border_1()
                                        .border_color(theme.colors.stroke.subtle)
                                        .flex()
                                        .flex_col()
                                        .gap(px(2.0))
                                        .text_size(theme.ui_text(10.5));
                                    if self.expanded_commit_files.is_empty() {
                                        fbox = fbox.child(
                                            div()
                                                .text_color(theme.colors.foreground.secondary)
                                                .child("正在加载变更文件…"),
                                        );
                                    } else {
                                        for cf in self.expanded_commit_files.iter().take(15) {
                                            fbox = fbox.child(
                                                div()
                                                    .flex()
                                                    .items_center()
                                                    .justify_between()
                                                    .gap_2()
                                                    .child(
                                                        div()
                                                            .flex_1()
                                                            .min_w_0()
                                                            .overflow_hidden()
                                                            .whitespace_nowrap()
                                                            .text_ellipsis()
                                                            .text_color(theme.colors.foreground.primary)
                                                            .child(format!("[{}] {}", cf.status, cf.path)),
                                                    )
                                                    .child(
                                                        div()
                                                            .flex_shrink_0()
                                                            .text_color(theme.colors.foreground.secondary)
                                                            .child(format!("+{} -{}", cf.insertions, cf.deletions)),
                                                    ),
                                            );
                                        }
                                    }
                                    row_col = row_col.child(fbox);
                                }
                                cm_sec = cm_sec.child(row_col);
                            }
                            inspector = inspector.child(cm_sec);
                        }

                        let insp_dragging = self
                            .pane_drag
                            .is_some_and(|d| d.key == HubSplitKey::BranchInspector);
                        div()
                            .flex_1()
                            .min_h_0()
                            .flex()
                            .child(center_col)
                            .child(design::vertical_resize_splitter_right(
                                "hub_br_insp_splitter",
                                HubSplitKey::BranchInspector,
                                240.0,
                                560.0,
                                320.0,
                                insp_dragging,
                                theme,
                                cx,
                                |this, cx| {
                                    this.state_entity
                                        .read(cx)
                                        .settings
                                        .layout
                                        .hub_stash_rail_width
                                },
                                |this| &mut this.pane_drag,
                                |this, w, cx| {
                                    this.state_entity.update(cx, |s, _| {
                                        s.settings.layout.hub_stash_rail_width = w
                                    });
                                    cx.notify();
                                },
                                |this, w, cx| {
                                    this.state_entity.update(cx, |s, cx| {
                                        s.settings.layout.hub_stash_rail_width = w;
                                        let _ = s.save_settings();
                                        cx.notify();
                                    });
                                },
                            ))
                            .child(inspector)
                            .into_any_element()
                    }
                    BranchSubTab::Worktrees => {
                        let scope_seg = SegmentedControl::new("wt_scope_seg")
                            .segment(Segment::new("wts_all", "全部子仓").selected(self.worktree_scope_all_repos))
                            .segment(Segment::new("wts_cur", "仅当前子仓").selected(!self.worktree_scope_all_repos))
                            .render(theme, scale, cx, |this, idx, _, cx| {
                                this.worktree_scope_all_repos = idx == 0;
                                cx.notify();
                            });

                        let prune_dir = cur_repo_st.map(|r| r.abs_path.clone());
                        let wt_hdr = div()
                            .px_4()
                            .py(px(8.0))
                            .border_b_1()
                            .border_color(theme.colors.stroke.subtle)
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap_2()
                            .child(scope_seg)
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(6.0))
                                    .child(design::compact_action(
                                        "wt_new_btn",
                                        Some("icons/plus.svg"),
                                        "新建工作树",
                                        true,
                                        self.show_create_wt_form,
                                        false,
                                        Some("基于当前子仓选中分支创建新的关联工作树".into()),
                                        theme,
                                        cx,
                                        |this, _, _, cx| {
                                            this.show_create_wt_form = !this.show_create_wt_form;
                                            cx.notify();
                                        },
                                    ))
                                    .when_some(prune_dir, |d, rp| {
                                        d.child(design::compact_action(
                                            "wt_prune_btn",
                                            Some("icons/broom.svg"),
                                            "清理失效引用",
                                            false,
                                            false,
                                            false,
                                            Some("执行 git worktree prune 清理缺失目录的失效工作树引用".into()),
                                            theme,
                                            cx,
                                            move |this, _, _, cx| this.run_worktree_prune(rp.clone(), cx),
                                        ))
                                    }),
                            );

                        let create_drawer = self.show_create_wt_form.then(|| {
                            let base_lbl = self
                                .selected_branch_name
                                .clone()
                                .unwrap_or_else(|| cur_head_branch.clone());
                            div()
                                .px_4()
                                .py(px(8.0))
                                .border_b_1()
                                .border_color(theme.colors.stroke.subtle)
                                .bg(theme.colors.surface.raised)
                                .flex()
                                .items_center()
                                .gap_2()
                                .child(
                                    div()
                                        .flex_shrink_0()
                                        .text_size(theme.ui_text(11.0))
                                        .text_color(theme.colors.foreground.secondary)
                                        .child(format!("基准：{base_lbl}")),
                                )
                                .child(div().flex_1().child(self.new_wt_branch_input.clone()))
                                .child(design::compact_action(
                                    "wt_create_go",
                                    Some("icons/check.svg"),
                                    "创建工作树",
                                    true,
                                    false,
                                    false,
                                    None,
                                    theme,
                                    cx,
                                    |this, _, _, cx| this.run_create_worktree(cx),
                                ))
                        });

                        let mut wt_list = div()
                            .id("hub_wt_list_scroll")
                            .flex_1()
                            .overflow_y_scroll()
                            .p_4()
                            .flex()
                            .flex_col()
                            .gap(px(6.0));

                        let mut w_idx = 0usize;
                        for repo in &ws.overview.repositories {
                            if !self.worktree_scope_all_repos
                                && self.selected_repo_id.as_deref() != Some(repo.repo_id.as_str())
                            {
                                continue;
                            }
                            for wt in &repo.worktrees {
                                let (kind_lbl, kind_col) = match wt.kind {
                                    WorktreeKind::Main => ("主仓", theme.colors.status.info),
                                    WorktreeKind::LocalTemplate => ("本地模板", theme.colors.status.success),
                                    WorktreeKind::Task => ("需求工作树", theme.colors.status.warning),
                                    WorktreeKind::Other => {
                                        if wt.detached || wt.prunable {
                                            ("游离", theme.colors.status.danger)
                                        } else {
                                            ("关联工作树", theme.colors.status.info)
                                        }
                                    }
                                };
                                let is_main = wt.kind == WorktreeKind::Main;
                                let wp_open = wt.path.clone();
                                let wp_app = wt.path.clone();
                                let rk_app = repo.kind.clone();
                                let rp_lock = repo.abs_path.clone();
                                let wp_lock = wt.path.clone();
                                let locked = wt.locked;
                                let rp_rm = repo.abs_path.clone();
                                let wp_rm = wt.path.clone();
                                let br_rm = wt.branch.clone();
                                let row_id = w_idx;
                                w_idx += 1;

                                wt_list = wt_list.child(
                                    div()
                                        .id(SharedString::from(format!("wt_row_{row_id}")))
                                        .px_3()
                                        .py(px(8.0))
                                        .rounded(px(8.0))
                                        .border_1()
                                        .border_color(theme.colors.stroke.subtle)
                                        .bg(theme.colors.surface.raised)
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
                                                        .child(design::semantic_pill(kind_lbl, kind_col, theme))
                                                        .child(design::semantic_pill(
                                                            repo.repo_id.clone(),
                                                            theme.colors.status.info,
                                                            theme,
                                                        ))
                                                        .child(
                                                            div()
                                                                .font_weight(FontWeight::MEDIUM)
                                                                .text_color(theme.colors.foreground.emphasis)
                                                                .overflow_hidden()
                                                                .whitespace_nowrap()
                                                                .text_ellipsis()
                                                                .child(
                                                                    wt.branch
                                                                        .clone()
                                                                        .unwrap_or_else(|| "(detached HEAD)".to_string()),
                                                                ),
                                                        )
                                                        .when(wt.locked, |d| {
                                                            d.child(design::semantic_pill(
                                                                "已锁定",
                                                                theme.colors.status.warning,
                                                                theme,
                                                            ))
                                                        })
                                                        .when(wt.dirty_files > 0, |d| {
                                                            d.child(design::semantic_pill(
                                                                format!("{} 改动", wt.dirty_files),
                                                                theme.colors.status.warning,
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
                                                        .child(wt.path.display().to_string()),
                                                ),
                                        )
                                        .child(
                                            div()
                                                .flex_shrink_0()
                                                .flex()
                                                .items_center()
                                                .gap(px(4.0))
                                                .child(design::compact_action(
                                                    format!("wt_tab_{row_id}"),
                                                    None,
                                                    "打开页签",
                                                    false,
                                                    false,
                                                    false,
                                                    None,
                                                    theme,
                                                    cx,
                                                    move |this, _, _, cx| {
                                                        let _ = this
                                                            .context
                                                            .window
                                                            .open_workspace(vec![wp_open.clone()], cx);
                                                    },
                                                ))
                                                .child(design::icon_menu_btn(
                                                    format!("wt_app_{row_id}"),
                                                    "icons/open_external.svg",
                                                    "选择本机软件打开此工作树",
                                                    theme,
                                                    cx,
                                                    move |this, _, bounds, _, cx| {
                                                        this.open_dir_with_apps_menu(
                                                            "用本机软件打开工作树",
                                                            wp_app.clone(),
                                                            rk_app.clone(),
                                                            bounds,
                                                            cx,
                                                        );
                                                    },
                                                ))
                                                .when(!is_main, |d| {
                                                    d.child(design::compact_action(
                                                        format!("wt_lock_{row_id}"),
                                                        None,
                                                        if locked { "解锁" } else { "锁定" },
                                                        false,
                                                        locked,
                                                        false,
                                                        Some("锁定后防止被 prune 或误删".into()),
                                                        theme,
                                                        cx,
                                                        move |this, _, _, cx| {
                                                            this.run_worktree_lock_toggle(
                                                                rp_lock.clone(),
                                                                wp_lock.clone(),
                                                                locked,
                                                                cx,
                                                            );
                                                        },
                                                    ))
                                                    .child(design::compact_action(
                                                        format!("wt_rm_{row_id}"),
                                                        Some("icons/trash.svg"),
                                                        "移除",
                                                        false,
                                                        false,
                                                        true,
                                                        Some("安全移除干净工作树（含未提交改动时自动拦截保护）".into()),
                                                        theme,
                                                        cx,
                                                        move |this, _, _, cx| {
                                                            this.run_worktree_remove(
                                                                rp_rm.clone(),
                                                                wp_rm.clone(),
                                                                br_rm.clone(),
                                                                false,
                                                                cx,
                                                            );
                                                        },
                                                    ))
                                                }),
                                        ),
                                );
                            }
                        }

                        div()
                            .flex_1()
                            .min_h_0()
                            .flex()
                            .flex_col()
                            .child(wt_hdr)
                            .children(create_drawer)
                            .child(wt_list)
                            .into_any_element()
                    }
                    BranchSubTab::TagsRemotes => {
                        let repo_dir_opt = cur_repo_st.map(|r| r.abs_path.clone());
                        let repo_id_str = cur_repo_st
                            .map(|r| r.repo_id.clone())
                            .unwrap_or_default();

                        // Left pane: Tags CRUD
                        let mut tags_col = div()
                            .id("hub_tags_col")
                            .flex_1()
                            .min_w_0()
                            .h_full()
                            .overflow_y_scroll()
                            .p_4()
                            .border_r_1()
                            .border_color(theme.colors.stroke.subtle)
                            .flex()
                            .flex_col()
                            .gap_3()
                            .child(
                                div()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(theme.colors.foreground.emphasis)
                                    .child(format!("标签管理 ({})", self.repo_tags.len())),
                            )
                            .child(
                                design::flat_card(theme).child(
                                    div()
                                        .flex()
                                        .flex_col()
                                        .gap(px(6.0))
                                        .child(
                                            div()
                                                .flex()
                                                .items_center()
                                                .gap_2()
                                                .child(div().w(px(140.0)).child(self.new_tag_name_input.clone()))
                                                .child(div().flex_1().child(self.new_tag_msg_input.clone()))
                                                .child(design::compact_action(
                                                    "tag_create_go",
                                                    Some("icons/plus.svg"),
                                                    "新建标签",
                                                    true,
                                                    false,
                                                    false,
                                                    None,
                                                    theme,
                                                    cx,
                                                    |this, _, _, cx| this.run_create_tag(cx),
                                                )),
                                        ),
                                ),
                            );

                        if self.repo_tags.is_empty() {
                            tags_col = tags_col.child(
                                div()
                                    .text_color(theme.colors.foreground.secondary)
                                    .child("当前子仓暂无标签。"),
                            );
                        } else {
                            for (t_idx, tag) in self.repo_tags.iter().take(60).enumerate() {
                                let tname_p = tag.name.clone();
                                let tname_d = tag.name.clone();
                                let rp_p = repo_dir_opt.clone();
                                let rp_d = repo_dir_opt.clone();
                                tags_col = tags_col.child(
                                    div()
                                        .px_3()
                                        .py(px(6.0))
                                        .rounded(px(6.0))
                                        .border_1()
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
                                                .flex_col()
                                                .gap(px(2.0))
                                                .child(
                                                    div()
                                                        .flex()
                                                        .items_center()
                                                        .gap(px(6.0))
                                                        .child(
                                                            div()
                                                                .font_weight(FontWeight::MEDIUM)
                                                                .text_color(theme.colors.foreground.emphasis)
                                                                .child(tag.name.clone()),
                                                        )
                                                        .child(
                                                            div()
                                                                .text_size(theme.ui_text(10.5))
                                                                .text_color(theme.colors.foreground.secondary)
                                                                .child(format!("{} · {}", tag.short_oid, tag.relative_date)),
                                                        ),
                                                )
                                                .when(!tag.message.is_empty(), |d| {
                                                    d.child(
                                                        div()
                                                            .text_size(theme.ui_text(11.0))
                                                            .text_color(theme.colors.foreground.secondary)
                                                            .overflow_hidden()
                                                            .whitespace_nowrap()
                                                            .text_ellipsis()
                                                            .child(tag.message.clone()),
                                                    )
                                                }),
                                        )
                                        .child(
                                            div()
                                                .flex_shrink_0()
                                                .flex()
                                                .gap(px(4.0))
                                                .when_some(rp_p, |d, rp| {
                                                    d.child(design::compact_action(
                                                        format!("tag_push_{t_idx}"),
                                                        None,
                                                        "推送",
                                                        false,
                                                        false,
                                                        false,
                                                        None,
                                                        theme,
                                                        cx,
                                                        move |this, _, _, cx| {
                                                            let rp_c = rp.clone();
                                                            let tn = tname_p.clone();
                                                            this.run_repo_op_async(
                                                                "推送标签",
                                                                move || {
                                                                    push_repo_tag(&rp_c, "origin", &tn)
                                                                        .unwrap_or_else(|e| RepoOpOutcome {
                                                                            repo_id: "tag".to_string(),
                                                                            op: "tag push".to_string(),
                                                                            ok: false,
                                                                            message: e.to_string(),
                                                                            conflicted_files: Vec::new(),
                                                                        })
                                                                },
                                                                false,
                                                                cx,
                                                            );
                                                        },
                                                    ))
                                                })
                                                .when_some(rp_d, |d, rp| {
                                                    d.child(design::compact_action(
                                                        format!("tag_del_{t_idx}"),
                                                        None,
                                                        "删除",
                                                        false,
                                                        false,
                                                        true,
                                                        None,
                                                        theme,
                                                        cx,
                                                        move |this, _, _, cx| {
                                                            let rp_c = rp.clone();
                                                            let tn = tname_d.clone();
                                                            this.run_repo_op_async(
                                                                "删除标签",
                                                                move || {
                                                                    delete_repo_tag(&rp_c, &tn)
                                                                        .unwrap_or_else(|e| RepoOpOutcome {
                                                                            repo_id: "tag".to_string(),
                                                                            op: "tag delete".to_string(),
                                                                            ok: false,
                                                                            message: e.to_string(),
                                                                            conflicted_files: Vec::new(),
                                                                        })
                                                                },
                                                                false,
                                                                cx,
                                                            );
                                                            this.reload_active_mode_async(cx);
                                                        },
                                                    ))
                                                }),
                                        ),
                                );
                            }
                        }

                        // Right pane: Remotes CRUD
                        let mut remotes_col = div()
                            .id("hub_remotes_col")
                            .flex_1()
                            .min_w_0()
                            .h_full()
                            .overflow_y_scroll()
                            .p_4()
                            .flex()
                            .flex_col()
                            .gap_3()
                            .child(
                                div()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(theme.colors.foreground.emphasis)
                                    .child(format!("远端管理 ({})", self.repo_remotes.len())),
                            )
                            .child(
                                design::flat_card(theme).child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap_2()
                                        .child(div().w(px(110.0)).child(self.new_remote_name_input.clone()))
                                        .child(div().flex_1().child(self.new_remote_url_input.clone()))
                                        .child(design::compact_action(
                                            "rem_save_go",
                                            Some("icons/check.svg"),
                                            "添加/更新",
                                            true,
                                            false,
                                            false,
                                            None,
                                            theme,
                                            cx,
                                            |this, _, _, cx| this.run_save_remote(cx),
                                        )),
                                ),
                            );

                        for (r_idx, rm) in self.repo_remotes.iter().enumerate() {
                            let url_copy = rm.fetch_url.clone();
                            let rname_rm = rm.name.clone();
                            let rp_rm = repo_dir_opt.clone();
                            let rp_ft = repo_dir_opt.clone();
                            let rid_ft = repo_id_str.clone();
                            remotes_col = remotes_col.child(
                                div()
                                    .px_3()
                                    .py(px(7.0))
                                    .rounded(px(6.0))
                                    .border_1()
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
                                            .flex_col()
                                            .gap(px(2.0))
                                            .child(
                                                div()
                                                    .font_weight(FontWeight::MEDIUM)
                                                    .text_color(theme.colors.foreground.emphasis)
                                                    .child(rm.name.clone()),
                                            )
                                            .child(
                                                div()
                                                    .text_size(theme.ui_text(11.0))
                                                    .text_color(theme.colors.foreground.secondary)
                                                    .overflow_hidden()
                                                    .whitespace_nowrap()
                                                    .text_ellipsis()
                                                    .child(rm.fetch_url.clone()),
                                            ),
                                    )
                                    .child(
                                        div()
                                            .flex_shrink_0()
                                            .flex()
                                            .gap(px(4.0))
                                            .when_some(rp_ft, |d, rp| {
                                                d.child(design::compact_action(
                                                    format!("rem_ft_{r_idx}"),
                                                    None,
                                                    "抓取",
                                                    false,
                                                    false,
                                                    false,
                                                    None,
                                                    theme,
                                                    cx,
                                                    move |this, _, _, cx| {
                                                        let rp_c = rp.clone();
                                                        let rid_c = rid_ft.clone();
                                                        this.run_repo_op_async(
                                                            "抓取远端",
                                                            move || fetch_repo(&rid_c, &rp_c),
                                                            true,
                                                            cx,
                                                        );
                                                    },
                                                ))
                                            })
                                            .child(design::compact_action(
                                                format!("rem_cp_{r_idx}"),
                                                None,
                                                "复制URL",
                                                false,
                                                false,
                                                false,
                                                None,
                                                theme,
                                                cx,
                                                move |this, _, _, cx| {
                                                    cx.write_to_clipboard(ClipboardItem::new_string(url_copy.clone()));
                                                    this.notice = Some((true, "已复制远端地址".into()));
                                                    cx.notify();
                                                },
                                            ))
                                            .when_some(rp_rm, |d, rp| {
                                                d.child(design::compact_action(
                                                    format!("rem_del_{r_idx}"),
                                                    None,
                                                    "移除",
                                                    false,
                                                    false,
                                                    true,
                                                    None,
                                                    theme,
                                                    cx,
                                                    move |this, _, _, cx| {
                                                        let rp_c = rp.clone();
                                                        let rn = rname_rm.clone();
                                                        this.run_repo_op_async(
                                                            "移除远端",
                                                            move || {
                                                                remove_repo_remote(&rp_c, &rn).unwrap_or_else(|e| {
                                                                    RepoOpOutcome {
                                                                        repo_id: "remote".to_string(),
                                                                        op: "remote remove".to_string(),
                                                                        ok: false,
                                                                        message: e.to_string(),
                                                                        conflicted_files: Vec::new(),
                                                                    }
                                                                })
                                                            },
                                                            false,
                                                            cx,
                                                        );
                                                        this.reload_active_mode_async(cx);
                                                    },
                                                ))
                                            }),
                                    ),
                            );
                        }

                        div()
                            .flex_1()
                            .min_h_0()
                            .flex()
                            .child(tags_col)
                            .child(remotes_col)
                            .into_any_element()
                    }
                };

                let mut br_split = div().flex_1().min_h_0().flex();
                if br_rail_collapsed {
                    br_split = br_split.child(design::collapsed_pane_rail(
                        "hub_br_expand_rail",
                        "icons/folder.svg",
                        format!("展开子仓库列表 ({})", ws.overview.repositories.len()),
                        Some(ws.overview.repositories.len()),
                        theme,
                        cx,
                        |this, _, _, cx| {
                            this.state_entity.update(cx, |s, cx| {
                                s.settings.layout.hub_branch_rail_collapsed = false;
                                let _ = s.save_settings();
                                cx.notify();
                            });
                        },
                    ));
                } else {
                    let dragging = self
                        .pane_drag
                        .is_some_and(|d| d.key == HubSplitKey::BranchRepoRail);
                    br_split = br_split.child(left_rail).child(design::vertical_resize_splitter(
                        "hub_br_rail_splitter",
                        HubSplitKey::BranchRepoRail,
                        150.0,
                        420.0,
                        212.0,
                        dragging,
                        theme,
                        cx,
                        |this, cx| {
                            this.state_entity
                                .read(cx)
                                .settings
                                .layout
                                .hub_branch_rail_width
                        },
                        |this| &mut this.pane_drag,
                        |this, w, cx| {
                            this.state_entity
                                .update(cx, |s, _| s.settings.layout.hub_branch_rail_width = w);
                            cx.notify();
                        },
                        |this, w, cx| {
                            this.state_entity.update(cx, |s, cx| {
                                s.settings.layout.hub_branch_rail_width = w;
                                let _ = s.save_settings();
                                cx.notify();
                            });
                        },
                    ));
                }
                root.child(
                    br_split.child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .h_full()
                            .flex()
                            .flex_col()
                            .child(sub_tab_bar)
                            .child(main_body),
                    ),
                )
            }
            HubMode::Release => {
                // 2-Zone Release Matrix: Resizable Left REQ list | Right Clean Delivery Status Cards.
                let rel_rail_w = self
                    .state_entity
                    .read(cx)
                    .settings
                    .layout
                    .hub_search_rail_width;
                let rel_rail_collapsed = self
                    .state_entity
                    .read(cx)
                    .settings
                    .layout
                    .hub_search_rail_collapsed;

                let mut req_rail = div()
                    .id("rel_req_rail")
                    .w(px(rel_rail_w))
                    .flex_shrink_0()
                    .h_full()
                    .overflow_y_scroll()
                    .bg(theme.colors.surface.canvas)
                    .p_2()
                    .flex()
                    .flex_col()
                    .gap(px(2.0))
                    .child(
                        div()
                            .px_2()
                            .py_1()
                            .flex()
                            .items_center()
                            .justify_between()
                            .child(
                                div()
                                    .text_size(theme.ui_text(11.0))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(theme.colors.foreground.secondary)
                                    .child(format!("待核验需求 ({})", ws.overview.active_tasks.len())),
                            )
                            .child(design::icon_toolbar_btn(
                                "hub_rel_collapse_rail",
                                "icons/chevron_left.svg",
                                "收起待核验需求列表",
                                false,
                                theme,
                                cx,
                                |this, _, _, cx| {
                                    this.state_entity.update(cx, |s, cx| {
                                        s.settings.layout.hub_search_rail_collapsed = true;
                                        let _ = s.save_settings();
                                        cx.notify();
                                    });
                                },
                            )),
                    );
                for (idx, t) in ws.overview.active_tasks.iter().enumerate() {
                    let active = self.selected_matrix_req.as_deref() == Some(t.req_id.as_str());
                    let req = t.req_id.clone();
                    req_rail = req_rail.child(
                        div()
                            .id(SharedString::from(format!("rel_req_{idx}")))
                            .px_2()
                            .py(px(6.0))
                            .rounded(px(6.0))
                            .bg(if active {
                                theme.colors.accent.solid.opacity(if theme.is_dark { 0.18 } else { 0.12 })
                            } else {
                                theme.colors.surface.canvas.opacity(0.0)
                            })
                            .hover_style(move |s| if active { s } else { s.bg(theme.hover_overlay()) })
                            .cursor_pointer()
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.selected_matrix_req = Some(req.clone());
                                this.reload_active_mode_async(cx);
                            }))
                            .flex()
                            .flex_col()
                            .gap(px(1.5))
                            .child(
                                div()
                                    .overflow_hidden()
                                    .whitespace_nowrap()
                                    .text_ellipsis()
                                    .when(active, |d| d.font_weight(FontWeight::MEDIUM))
                                    .text_color(if active {
                                        theme.colors.foreground.emphasis
                                    } else {
                                        theme.colors.foreground.primary
                                    })
                                    .child(t.req_id.clone()),
                            )
                            .child(
                                div()
                                    .overflow_hidden()
                                    .whitespace_nowrap()
                                    .text_ellipsis()
                                    .text_size(theme.ui_text(10.5))
                                    .text_color(theme.colors.foreground.secondary)
                                    .child(t.title.clone()),
                            ),
                    );
                }

                let mut right = div()
                    .id("rel_matrix_right")
                    .flex_1()
                    .overflow_y_scroll()
                    .p_4()
                    .flex()
                    .flex_col()
                    .gap_3();
                if let Some(ref mat) = self.matrix {
                    right = right.child(
                        div()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_size(theme.ui_text(13.5))
                            .text_color(theme.colors.foreground.emphasis)
                            .child(format!("产线发布矩阵 · {}", mat.req_query)),
                    );
                    for (r_idx, repo) in mat.repos.iter().enumerate() {
                        let has_pending = repo.cells.iter().any(|c| c.pending_commits > 0);
                        let rid_jump = repo.repo_id.clone();
                        let br_jump = repo.task_branch.clone();
                        let mut card_hdr = div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap_2()
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap_2()
                                    .child(
                                        div()
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(theme.colors.foreground.emphasis)
                                            .child(format!("{} ({})", repo.repo_name, repo.repo_id)),
                                    )
                                    .child(
                                        div()
                                            .text_size(theme.ui_text(11.0))
                                            .text_color(theme.colors.foreground.secondary)
                                            .child(repo.task_branch.clone()),
                                    ),
                            );
                        if has_pending {
                            card_hdr = card_hdr.child(design::compact_action(
                                format!("rel_cp_jump_{r_idx}"),
                                Some("icons/git_branch.svg"),
                                "去分支优选",
                                false,
                                false,
                                false,
                                None,
                                theme,
                                cx,
                                move |this, _, _, cx| {
                                    this.selected_repo_id = Some(rid_jump.clone());
                                    this.selected_branch_name = Some(br_jump.clone());
                                    this.switch_mode(HubMode::Branches, cx);
                                },
                            ));
                        }
                        let mut pills = div().flex().flex_wrap().gap(px(6.0));
                        for cell in &repo.cells {
                            let c_set = match cell.state {
                                DeliveryState::Merged => theme.colors.status.success,
                                DeliveryState::CherryPicked => theme.colors.status.info,
                                DeliveryState::PartiallyApplied | DeliveryState::UncommittedOnly => {
                                    theme.colors.status.warning
                                }
                                DeliveryState::Reverted => theme.colors.status.danger,
                                _ => theme.colors.status.info,
                            };
                            pills = pills.child(design::semantic_pill(
                                format!(
                                    "{} · {} ({}/{})",
                                    cell.target_branch,
                                    state_badge_zh(cell.state),
                                    cell.applied_commits,
                                    cell.pending_commits
                                ),
                                c_set,
                                theme,
                            ));
                        }
                        right = right.child(design::flat_card(theme).child(card_hdr).child(pills));
                    }
                } else {
                    right = right.child(
                        div()
                            .text_color(theme.colors.foreground.secondary)
                            .child("从左侧选择需求以核验各发布分支的合入状态。"),
                    );
                }
                let mut rel_split = div().flex_1().min_h_0().flex();
                if rel_rail_collapsed {
                    rel_split = rel_split.child(design::collapsed_pane_rail(
                        "hub_rel_expand_rail",
                        "icons/git_worktree.svg",
                        format!("展开待核验需求列表 ({})", ws.overview.active_tasks.len()),
                        Some(ws.overview.active_tasks.len()),
                        theme,
                        cx,
                        |this, _, _, cx| {
                            this.state_entity.update(cx, |s, cx| {
                                s.settings.layout.hub_search_rail_collapsed = false;
                                let _ = s.save_settings();
                                cx.notify();
                            });
                        },
                    ));
                } else {
                    let dragging = self
                        .pane_drag
                        .is_some_and(|d| d.key == HubSplitKey::ReleaseReqRail);
                    rel_split = rel_split.child(req_rail).child(design::vertical_resize_splitter(
                        "hub_rel_rail_splitter",
                        HubSplitKey::ReleaseReqRail,
                        180.0,
                        480.0,
                        276.0,
                        dragging,
                        theme,
                        cx,
                        |this, cx| {
                            this.state_entity
                                .read(cx)
                                .settings
                                .layout
                                .hub_search_rail_width
                        },
                        |this| &mut this.pane_drag,
                        |this, w, cx| {
                            this.state_entity
                                .update(cx, |s, _| s.settings.layout.hub_search_rail_width = w);
                            cx.notify();
                        },
                        |this, w, cx| {
                            this.state_entity.update(cx, |s, cx| {
                                s.settings.layout.hub_search_rail_width = w;
                                let _ = s.save_settings();
                                cx.notify();
                            });
                        },
                    ));
                }
                root.child(rel_split.child(right))
            }
            HubMode::Governance => {
                let sub_seg = SegmentedControl::new("gov_sub_seg")
                    .segment(Segment::new("gov_cl", "条件清理").selected(self.gov_mode == GovSubMode::Cleanup))
                    .segment(Segment::new("gov_sr", "跨仓搜索").selected(self.gov_mode == GovSubMode::Search))
                    .segment(Segment::new("gov_st", "全项目储藏").selected(self.gov_mode == GovSubMode::Stash))
                    .segment(Segment::new("gov_rf", "操作记录找回").selected(self.gov_mode == GovSubMode::Reflog))
                    .render(theme, scale, cx, |this, idx, _, cx| {
                        match idx {
                            0 => {
                                this.gov_mode = GovSubMode::Cleanup;
                                this.run_cleanup_preview(cx);
                            }
                            1 => {
                                this.gov_mode = GovSubMode::Search;
                                cx.notify();
                            }
                            2 => {
                                this.gov_mode = GovSubMode::Stash;
                                this.reload_active_mode_async(cx);
                            }
                            _ => {
                                this.gov_mode = GovSubMode::Reflog;
                                this.reload_active_mode_async(cx);
                            }
                        }
                    });

                let sub_bar = div()
                    .px_4()
                    .py(px(6.0))
                    .border_b_1()
                    .border_color(theme.colors.stroke.subtle)
                    .flex()
                    .items_center()
                    .child(sub_seg);

                let mut content = div()
                    .id("gov_scroll")
                    .flex_1()
                    .overflow_y_scroll()
                    .p_4()
                    .flex()
                    .flex_col()
                    .gap_3();

                match self.gov_mode {
                    GovSubMode::Cleanup => {
                        let days_short = match self.cleanup_criteria.older_than_days {
                            Some(d) => format!("≥{d}天"),
                            None => "不限时长".to_string(),
                        };
                        let crit_summary = format!(
                            "{} · {}",
                            if self.cleanup_criteria.only_merged { "仅已合" } else { "含未合" },
                            days_short
                        );
                        let all_selected = !self.cleanup_candidates.is_empty()
                            && self.cleanup_selected_ids.len() == self.cleanup_candidates.len();

                        content = content.child(
                            design::flat_card(theme).child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap_2()
                                    .child(div().flex_1().child(self.cleanup_prefix_input.clone()))
                                    .child(design::dropdown_trigger(
                                        "cl_criteria_menu",
                                        Some("icons/cog.svg"),
                                        crit_summary,
                                        None,
                                        false,
                                        "配置合并状态、天数阈值与空壳目录清理规则",
                                        theme,
                                        cx,
                                        |this, _, bounds, _, cx| this.open_cleanup_criteria_menu(bounds, cx),
                                    ))
                                    .child(design::compact_action(
                                        "cl_scan",
                                        Some("icons/refresh.svg"),
                                        "扫描",
                                        false,
                                        false,
                                        false,
                                        None,
                                        theme,
                                        cx,
                                        |this, _, _, cx| this.run_cleanup_preview(cx),
                                    ))
                                    .child(design::compact_action(
                                        "cl_toggle_all",
                                        None,
                                        if all_selected { "取消全选" } else { "全选" },
                                        false,
                                        false,
                                        false,
                                        None,
                                        theme,
                                        cx,
                                        move |this, _, _, cx| {
                                            if all_selected {
                                                this.cleanup_selected_ids.clear();
                                            } else {
                                                this.cleanup_selected_ids =
                                                    this.cleanup_candidates.iter().map(|c| c.id.clone()).collect();
                                            }
                                            cx.notify();
                                        },
                                    ))
                                    .child(design::compact_action(
                                        "cl_go",
                                        Some("icons/trash.svg"),
                                        format!("清理已选 ({})", self.cleanup_selected_ids.len()),
                                        false,
                                        false,
                                        true,
                                        Some("受保护分支、发布分支和模板分支永不删除".into()),
                                        theme,
                                        cx,
                                        |this, _, _, cx| this.run_cleanup_execute(cx),
                                    )),
                            ),
                        );
                        for (idx, item) in self.cleanup_candidates.iter().take(120).enumerate() {
                            let checked = self.cleanup_selected_ids.contains(&item.id);
                            let id = item.id.clone();
                            let name = item
                                .branch
                                .clone()
                                .or_else(|| item.worktree_path.as_ref().map(|p| p.display().to_string()))
                                .unwrap_or_default();
                            content = content.child(
                                div()
                                    .id(SharedString::from(format!("cl_row_{idx}")))
                                    .px_3()
                                    .py(px(6.0))
                                    .rounded(px(6.0))
                                    .bg(if checked {
                                        theme.colors.surface.raised
                                    } else {
                                        theme.colors.surface.canvas
                                    })
                                    .hover_style(move |s| s.bg(theme.hover_overlay()))
                                    .cursor_pointer()
                                    .flex()
                                    .items_center()
                                    .justify_between()
                                    .gap_2()
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        if !this.cleanup_selected_ids.remove(&id) {
                                            this.cleanup_selected_ids.insert(id.clone());
                                        }
                                        cx.notify();
                                    }))
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .flex()
                                            .items_center()
                                            .gap(px(8.0))
                                            .child(if checked {
                                                svg_icon("icons/circle_check.svg", theme.colors.accent.foreground, px(13.0))
                                                    .into_any_element()
                                            } else {
                                                div()
                                                    .w(px(11.0))
                                                    .h(px(11.0))
                                                    .rounded(px(3.0))
                                                    .border_1()
                                                    .border_color(theme.colors.stroke.default)
                                                    .into_any_element()
                                            })
                                            .child(design::semantic_pill(
                                                cleanup_kind_zh(item.kind),
                                                theme.colors.status.info,
                                                theme,
                                            ))
                                            .child(
                                                div()
                                                    .text_size(theme.ui_text(11.0))
                                                    .text_color(theme.colors.foreground.secondary)
                                                    .child(item.repo_id.clone()),
                                            )
                                            .child(
                                                div()
                                                    .flex_1()
                                                    .min_w_0()
                                                    .overflow_hidden()
                                                    .whitespace_nowrap()
                                                    .text_ellipsis()
                                                    .child(name),
                                            ),
                                    )
                                    .child(
                                        div()
                                            .flex_shrink_0()
                                            .text_size(theme.ui_text(11.0))
                                            .text_color(theme.colors.foreground.secondary)
                                            .child(item.reason.clone()),
                                    ),
                            );
                        }
                    }
                    GovSubMode::Search => {
                        let days_seg = SegmentedControl::new("gov_sr_days")
                            .segment(Segment::new("gsd_all", "不限").selected(self.search_since_days.is_none()))
                            .segment(Segment::new("gsd_7", "7天").selected(self.search_since_days == Some(7)))
                            .segment(Segment::new("gsd_30", "30天").selected(self.search_since_days == Some(30)))
                            .segment(Segment::new("gsd_90", "90天").selected(self.search_since_days == Some(90)))
                            .render(theme, scale, cx, |this, idx, _, cx| {
                                this.search_since_days = match idx {
                                    1 => Some(7),
                                    2 => Some(30),
                                    3 => Some(90),
                                    _ => None,
                                };
                                cx.notify();
                            });

                        content = content.child(
                            design::flat_card(theme).child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .gap(px(8.0))
                                    .child(
                                        div()
                                            .flex()
                                            .items_center()
                                            .gap_2()
                                            .child(div().flex_1().child(self.search_input.clone()))
                                            .child(div().w(px(140.0)).child(self.search_author_input.clone()))
                                            .child(div().w(px(160.0)).child(self.search_path_input.clone()))
                                            .child(design::compact_action(
                                                "gov_search_go",
                                                Some("icons/search.svg"),
                                                "跨仓条件检索",
                                                true,
                                                false,
                                                false,
                                                None,
                                                theme,
                                                cx,
                                                |t, _, _, cx| t.run_cross_repo_search(cx),
                                            )),
                                    )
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
                                                    .gap(px(8.0))
                                                    .child(days_seg)
                                                    .child(design::compact_action(
                                                        "gov_sr_nomerge",
                                                        None,
                                                        if self.search_exclude_merges {
                                                            "已排除合并提交"
                                                        } else {
                                                            "排除合并提交"
                                                        },
                                                        false,
                                                        self.search_exclude_merges,
                                                        false,
                                                        None,
                                                        theme,
                                                        cx,
                                                        |t, _, _, cx| {
                                                            t.search_exclude_merges = !t.search_exclude_merges;
                                                            cx.notify();
                                                        },
                                                    )),
                                            )
                                            .child(
                                                div()
                                                    .text_size(theme.ui_text(11.0))
                                                    .text_color(theme.colors.foreground.secondary)
                                                    .child("点击检索结果可展开查看本次提交变更文件明细"),
                                            ),
                                    ),
                            ),
                        );
                        for (s_idx, hit) in self.search_hits.iter().take(50).enumerate() {
                            let rp_open = hit.repo_path.clone();
                            let rp_exp = hit.repo_path.clone();
                            let rid_exp = hit.repo_id.clone();
                            let oid_exp = hit.oid.clone();
                            let is_exp = self.expanded_search_hit.as_ref()
                                == Some(&(hit.repo_id.clone(), hit.oid.clone()));

                            let mut item_col = div()
                                .rounded(px(6.0))
                                .border_1()
                                .border_color(if is_exp {
                                    theme.colors.accent.solid.opacity(0.45)
                                } else {
                                    theme.colors.stroke.subtle
                                })
                                .bg(theme.colors.surface.raised)
                                .flex()
                                .flex_col()
                                .child(
                                    div()
                                        .id(SharedString::from(format!("sr_row_{s_idx}")))
                                        .px_3()
                                        .py(px(7.0))
                                        .cursor_pointer()
                                        .hover_style(move |s| s.bg(theme.hover_overlay()))
                                        .flex()
                                        .items_center()
                                        .justify_between()
                                        .gap_2()
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            this.toggle_expand_search_hit(
                                                rid_exp.clone(),
                                                rp_exp.clone(),
                                                oid_exp.clone(),
                                                cx,
                                            );
                                        }))
                                        .child(
                                            div()
                                                .flex_1()
                                                .min_w_0()
                                                .overflow_hidden()
                                                .whitespace_nowrap()
                                                .text_ellipsis()
                                                .child(format!(
                                                    "{} [{} · {}] {} — {} ({})",
                                                    if is_exp { "▾" } else { "▸" },
                                                    hit.repo_name,
                                                    hit.short_oid,
                                                    hit.subject,
                                                    hit.author,
                                                    hit.date
                                                )),
                                        )
                                        .child(design::compact_action(
                                            format!("sr_op_{s_idx}"),
                                            None,
                                            "打开子仓",
                                            false,
                                            false,
                                            false,
                                            None,
                                            theme,
                                            cx,
                                            move |this, _, _, cx| {
                                                let _ = this
                                                    .context
                                                    .window
                                                    .open_workspace(vec![rp_open.clone()], cx);
                                            },
                                        )),
                                );

                            if is_exp {
                                let mut files_box = div()
                                    .px_4()
                                    .py(px(6.0))
                                    .border_t_1()
                                    .border_color(theme.colors.stroke.subtle)
                                    .bg(theme.colors.surface.canvas)
                                    .flex()
                                    .flex_col()
                                    .gap(px(3.0))
                                    .text_size(theme.ui_text(11.0));
                                if self.expanded_search_files.is_empty() {
                                    files_box = files_box.child(
                                        div()
                                            .text_color(theme.colors.foreground.secondary)
                                            .child("正在加载变更文件列表…"),
                                    );
                                } else {
                                    for cf in self.expanded_search_files.iter().take(25) {
                                        files_box = files_box.child(
                                            div()
                                                .flex()
                                                .items_center()
                                                .justify_between()
                                                .gap_2()
                                                .child(
                                                    div()
                                                        .flex_1()
                                                        .min_w_0()
                                                        .overflow_hidden()
                                                        .whitespace_nowrap()
                                                        .text_ellipsis()
                                                        .child(format!("[{}] {}", cf.status, cf.path)),
                                                )
                                                .child(
                                                    div()
                                                        .flex_shrink_0()
                                                        .text_color(theme.colors.foreground.secondary)
                                                        .child(format!("+{} -{}", cf.insertions, cf.deletions)),
                                                ),
                                        );
                                    }
                                }
                                item_col = item_col.child(files_box);
                            }
                            content = content.child(item_col);
                        }
                    }
                    GovSubMode::Stash => {
                        if self.stashes.is_empty() {
                            content = content.child(
                                div()
                                    .text_color(theme.colors.foreground.secondary)
                                    .child("当前项目所有子仓均无储藏记录。"),
                            );
                        } else {
                            for (idx, st) in self.stashes.iter().enumerate() {
                                let rid_a = st.repo_id.clone();
                                let rp_a = st.repo_path.clone();
                                let ref_a = st.reference.clone();
                                let rid_p = st.repo_id.clone();
                                let rp_p = st.repo_path.clone();
                                let ref_p = st.reference.clone();
                                let rid_d = st.repo_id.clone();
                                let rp_d = st.repo_path.clone();
                                let ref_d = st.reference.clone();
                                content = content.child(
                                    design::flat_card(theme).child(
                                        div()
                                            .flex()
                                            .items_center()
                                            .justify_between()
                                            .gap_2()
                                            .child(
                                                div()
                                                    .flex_1()
                                                    .min_w_0()
                                                    .overflow_hidden()
                                                    .whitespace_nowrap()
                                                    .text_ellipsis()
                                                    .child(format!(
                                                        "[{} · {}] {} ({})",
                                                        st.repo_id, st.reference, st.summary, st.date
                                                    )),
                                            )
                                            .child(
                                                div()
                                                    .flex_shrink_0()
                                                    .flex()
                                                    .gap(px(4.0))
                                                    .child(design::compact_action(
                                                        format!("sa_{idx}"),
                                                        None,
                                                        "应用",
                                                        false,
                                                        false,
                                                        false,
                                                        None,
                                                        theme,
                                                        cx,
                                                        move |t, _, _, cx| {
                                                            let rid = rid_a.clone();
                                                            let rp = rp_a.clone();
                                                            let rf = ref_a.clone();
                                                            t.run_repo_op_async("应用储藏", move || stash_action(&rid, &rp, "apply", &rf), true, cx);
                                                        },
                                                    ))
                                                    .child(design::compact_action(
                                                        format!("sp_{idx}"),
                                                        None,
                                                        "弹出",
                                                        false,
                                                        true,
                                                        false,
                                                        None,
                                                        theme,
                                                        cx,
                                                        move |t, _, _, cx| {
                                                            let rid = rid_p.clone();
                                                            let rp = rp_p.clone();
                                                            let rf = ref_p.clone();
                                                            t.run_repo_op_async("弹出储藏", move || stash_action(&rid, &rp, "pop", &rf), true, cx);
                                                        },
                                                    ))
                                                    .child(design::compact_action(
                                                        format!("sd_{idx}"),
                                                        None,
                                                        "删除",
                                                        false,
                                                        false,
                                                        true,
                                                        None,
                                                        theme,
                                                        cx,
                                                        move |t, _, _, cx| {
                                                            let rid = rid_d.clone();
                                                            let rp = rp_d.clone();
                                                            let rf = ref_d.clone();
                                                            t.run_repo_op_async("删除储藏", move || stash_action(&rid, &rp, "drop", &rf), true, cx);
                                                        },
                                                    )),
                                            ),
                                    ),
                                );
                            }
                        }
                    }
                    GovSubMode::Reflog => {
                        let cur_rid = self
                            .selected_repo_id
                            .clone()
                            .unwrap_or_else(|| "backend".to_string());
                        let cur_rp = ws.config.find_repo(&cur_rid).map(|r| r.abs_path.clone());
                        content = content.child(
                            div()
                                .text_color(theme.colors.foreground.secondary)
                                .child(format!("当前子仓：{cur_rid}（点击安全新建恢复分支，绝不覆盖当前工作现场）")),
                        );
                        for (idx, rf) in self.reflogs.iter().take(20).enumerate() {
                            let oid = rf.oid.clone();
                            let short = rf.short_oid.clone();
                            let rp_opt = cur_rp.clone();
                            content = content.child(
                                div()
                                    .px_3()
                                    .py(px(7.0))
                                    .rounded(px(6.0))
                                    .border_1()
                                    .border_color(theme.colors.stroke.subtle)
                                    .bg(theme.colors.surface.raised)
                                    .flex()
                                    .items_center()
                                    .justify_between()
                                    .gap_2()
                                    .child(format!(
                                        "{} [{}] {} ({})",
                                        rf.selector, rf.short_oid, rf.action, rf.date
                                    ))
                                    .child(design::compact_action(
                                        format!("rf_rec_{idx}"),
                                        Some("icons/git_branch.svg"),
                                        "建恢复分支",
                                        false,
                                        false,
                                        false,
                                        None,
                                        theme,
                                        cx,
                                        move |t, _, _, cx| {
                                            if let Some(rp) = rp_opt.clone() {
                                                let br = format!("recover/{short}");
                                                let oid_c = oid.clone();
                                                t.is_busy = true;
                                                cx.notify();
                                                cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
                                                    let res = cx
                                                        .background_executor()
                                                        .spawn(async move {
                                                            create_recovery_branch_from_reflog(&rp, &br, &oid_c)
                                                                .map(|_| br)
                                                        })
                                                        .await;
                                                    let _ = this.update(cx, |this, cx| {
                                                        this.is_busy = false;
                                                        match res {
                                                            Ok(b) => this.notice = Some((true, format!("已创建恢复分支 {b}").into())),
                                                            Err(e) => this.notice = Some((false, format!("创建失败：{e}").into())),
                                                        }
                                                        cx.notify();
                                                    });
                                                })
                                                .detach();
                                            }
                                        },
                                    )),
                            );
                        }
                    }
                }
                root.child(sub_bar).child(content)
            }
        }
    }
}
