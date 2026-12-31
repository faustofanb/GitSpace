//! 运维视图按本区已确认研发需求分组。预览、执行和日志定位都保留原任务树身份。
pub(super) mod cicd;
mod cicd_extra;
mod remote;
pub(super) mod repo_ops;
pub(super) mod services;
use super::*;
use gitspace_application::{
    editor::{self, EditorPort},
    jobs::{self, Board, Location, Plan, Report},
    work::WorkStore,
};
use gitspace_domain::{
    documents::Workflow,
    jobs::{Kind, State},
};
use gitspace_workspace::VaultStatus;
use gpui_kit::component::{
    input::{Editor, EditorState},
    resizable::{h_resizable, resizable_panel},
};

/// 一条需求下的图和最近执行记录。
pub(in crate::preview) struct Group {
    pipelines: Vec<gitspace_application::remote::Row>,
    remote_issues: Vec<String>,
    board: Board,
    result: Report,
}

/// 轻量跨仓需求下的单仓工作树及可用命令快照。
#[derive(Clone, Debug)]
pub(in crate::preview) struct LightRepoTask {
    /// 登记仓库相对路径（如 `backend`、`web`）。
    pub(super) repo_rel: String,
    /// 工作树真实检出身份。
    pub(super) checkout: gitspace_domain::CheckoutIdentity,
    /// 当前分支名或游离标签。
    pub(super) branch: String,
    /// 工作树绝对路径。
    pub(super) cwd: PathBuf,
    /// 已启用且按来源与自定义顺序排列的命令清单。
    pub(super) commands: Vec<repo_ops::RepoCommand>,
}

/// 由活跃隔离工作树自动聚合的轻量跨仓需求分组（未立项或尚未签署审批回执）。
#[derive(Clone, Debug)]
pub(in crate::preview) struct LightReqGroup {
    /// 需求编号（如 `REQ-20261221-003`）。
    pub(super) id: String,
    /// 需求标题（优先读取主文档标题，缺失时取工作树简称）。
    pub(super) title: String,
    /// 轻量文档状态（`new` / `active` / `review`）。
    pub(super) state: Option<String>,
    /// 文档库中是否已存在主需求文档。
    pub(super) has_doc: bool,
    /// 是否存在待人工审核的立项草案（`Action::Adopt`）。
    pub(super) has_draft: bool,
    /// 聚合出的跨仓工作树列表（按仓库相对路径排序）。
    pub(super) repos: Vec<LightRepoTask>,
}

/// 四个视图共用同一需求过滤与返回位置。
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Mode {
    Repos,
    Jobs,
    Services,
    Pipelines,
}

/// 本区任务和当前选择。展开日志不影响左侧筛选。
pub(super) struct Ops {
    pub(super) live: Vec<gitspace_application::services::View>,
    pub(super) mode: Mode,
    key: WorkspaceKey,
    groups: Vec<Group>,
    light_groups: Vec<LightReqGroup>,
    pub(in crate::preview) detail_loaded: bool,
    pub(in crate::preview) cicd_extras_loaded: bool,
    manual: bool,
    current: usize,
    all: bool,
    filter_req_id: Option<String>,
    selected: Option<(usize, String)>,
    selected_light: Option<(String, String)>,
    pub(super) selected_bg_run: Option<u64>,
    pub(super) svc_panes: Entity<gpui_kit::component::resizable::ResizableState>,
    pub(super) _svc_sizing: Subscription,
    pub(super) running: Option<LocalWorkspace>,
    pub(super) repo_ops: repo_ops::RepoOpsState,
    pub(super) cicd: cicd::CicdState,
}

/// 定位返回只读文本，关闭浮层即可回到原筛选与滚动位置。
pub(super) enum Reply {
    Provider(Box<gitspace_workspace::Invocation>),
    Preview(Box<gitspace_application::services::Launch>),
    Sent(String),

    LoadedFast {
        key: WorkspaceKey,
        live: Vec<gitspace_application::services::View>,
        manual: bool,
        all: bool,
        repos: Vec<repo_ops::RepoOpsEntry>,
        active_repo: usize,
        preferred_mode: Option<Mode>,
        preferred_req_id: Option<String>,
        cicd_cfg: Box<gitspace_workspace::CicdWorkspaceConfig>,
        cicd_cfg_v2: Box<gitspace_domain::cicd::CicdWorkspaceConfigV2>,
        cicd_choices: std::collections::BTreeMap<String, cicd::RepoSourceChoices>,
        cicd_runs: Vec<gitspace_workspace::CicdRunRecord>,
        cicd_runs_v2: Vec<gitspace_domain::cicd::RunRecordV2>,
        cicd_scripts: Vec<gitspace_workspace::ParsedBashScript>,
        cicd_extras_loaded: bool,
        switch_view: bool,
    },
    DetailLoaded {
        key: WorkspaceKey,
        groups: Vec<Group>,
        light_groups: Vec<LightReqGroup>,
        preferred_current: Option<usize>,
        loaded_shelf: Option<Arc<gitspace_workspace::Shelf>>,
        cicd_branches: Option<std::collections::BTreeMap<String, Vec<String>>>,
        cicd_scripts: Option<Vec<gitspace_workspace::ParsedBashScript>>,
    },
    Finished(String, Option<u64>, Report),
    Reload,
    File(String, String, usize),
}

impl Reply {
    /// 后台执行仍由共享请求号负责隔离。
    fn outcome(self) -> Outcome {
        Outcome::Ops(Box::new(self))
    }
}
impl Ops {
    /// 首屏轻量加载：单次复合扫描仓库命令、检出列表、CI/CD 配置与运行历史，不阻塞文档库或每树状态。
    #[allow(clippy::too_many_arguments)]
    fn load_fast(
        db: LocalRegistry,
        catalog: gitspace_application::Catalog,
        key: WorkspaceKey,
        id: Option<String>,
        all: bool,
        preferred_repo: Option<String>,
        preferred_checkout: Option<PathBuf>,
        preferred_mode: Option<Mode>,
        switch_view: bool,
        cancel: &gitspace_workspace::CancelToken,
    ) -> io::Result<Outcome> {
        cancel.check()?;
        let manual = db.manual(key)?;
        let live = db.services(key)?;
        let include_cicd_extras = matches!(preferred_mode, Some(Mode::Pipelines));
        let fast = gitspace_workspace::facade::scan_ops_workspace_fast(
            &db,
            &catalog,
            key,
            preferred_repo.as_deref(),
            preferred_checkout.as_deref(),
            include_cicd_extras,
            cancel,
        )?;
        let repos = fast
            .repos
            .into_iter()
            .map(|item| repo_ops::RepoOpsEntry {
                rel: item.rel,
                checkout: item.checkout,
                checkouts: item.checkouts,
                checkout_options: item.checkout_options,
                configured_default_checkout: item.configured_default_checkout,
                active_co: item.active_co,
                commands: item.commands,
                detected: item.detected,
            })
            .collect();
        Ok(Reply::LoadedFast {
            key,
            live,
            manual,
            all,
            repos,
            active_repo: fast.active_repo,
            preferred_mode,
            preferred_req_id: id,
            cicd_cfg: Box::new(fast.cicd.config),
            cicd_cfg_v2: Box::new(fast.cicd.config_v2),
            cicd_choices: fast.cicd.choices,
            cicd_runs: fast.cicd.runs,
            cicd_runs_v2: fast.cicd.runs_v2,
            cicd_scripts: fast.cicd.bash_scripts,
            cicd_extras_loaded: include_cicd_extras,
            switch_view,
        }
        .outcome())
    }

    /// 二阶段后台水合：补齐受管需求图、零 `git status` 轻量工作树与可选 CI/CD 分支脚本。
    #[allow(clippy::too_many_arguments)]
    fn load_detail(
        db: LocalRegistry,
        catalog: gitspace_application::Catalog,
        key: WorkspaceKey,
        manual: bool,
        preferred_req_id: Option<String>,
        repo_checkouts: Vec<(
            gitspace_domain::CheckoutIdentity,
            Vec<gitspace_workspace::CheckoutOption>,
        )>,
        extra_bash_scripts: Vec<String>,
        need_cicd_extras: bool,
        cached_shelf: Option<Arc<gitspace_workspace::Shelf>>,
        cancel: &gitspace_workspace::CancelToken,
    ) -> io::Result<Outcome> {
        cancel.check()?;
        let (cicd_branches, cicd_scripts) = if need_cicd_extras {
            let (branches, scripts) = gitspace_workspace::facade::scan_cicd_branches_and_scripts(
                &db,
                &catalog,
                key,
                &extra_bash_scripts,
                cancel,
            )?;
            (Some(branches), Some(scripts))
        } else {
            (None, None)
        };
        cancel.check()?;
        let mut groups = vec![];
        let mut loaded_shelf = None;
        let mut draft_ids: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
        let mut doc_map: std::collections::BTreeMap<String, (String, Option<String>)> =
            std::collections::BTreeMap::new();
        let entry = catalog.find(key)?;
        if let VaultStatus::Ready(vault) = db.inspect_vault(entry)? {
            let port = LocalWorkspace::with_cancel(db.clone(), catalog.clone(), cancel.clone());
            // 优先复用跨视图共享的 `Shelf` 快照，冷启未命中时回传给宿主缓存避免后续视图重扫。
            let shelf = match cached_shelf.filter(|s| s.library.workspace == key) {
                Some(s) => s,
                None => {
                    let refreshed = Arc::new(vault.refresh_cancellable(None, false, cancel)?);
                    loaded_shelf = Some(refreshed.clone());
                    refreshed
                }
            };
            if let Ok(book) = vault.notebook() {
                for d in book.drafts.values() {
                    if d.action == gitspace_application::work::Action::Adopt {
                        draft_ids.insert(d.id.clone());
                    }
                }
            }
            for page in shelf.library.pages.values() {
                cancel.check()?;
                if page.document.kind == gitspace_domain::documents::Kind::Requirement {
                    doc_map.insert(
                        page.document.key.id.clone(),
                        (page.document.title.clone(), page.document.state.clone()),
                    );
                }
                if !page
                    .document
                    .project
                    .as_ref()
                    .is_some_and(|p| p.workflow == Workflow::Development)
                    || page.document.state.as_deref() == Some("done")
                    || !vault.approved(page)?
                {
                    continue;
                }
                let board = Board::load(&port, page.clone(), manual)?;
                let mut result = Report::default();
                for (name, job) in &board.graph {
                    cancel.check()?;
                    let root = &board.roots[&job.repo];
                    if let Some(r) = db.job_record(root, name)? {
                        result.records.insert(name.clone(), r);
                    }
                }
                let mut pipelines = vec![];
                let mut remote_issues = vec![];
                if let Some(project) = &page.document.project {
                    for assignment in &project.repositories {
                        cancel.check()?;
                        if board
                            .roots
                            .get(&assignment.repo)
                            .is_some_and(|root| !root.has_pipelines)
                        {
                            continue;
                        }
                        match port.pipelines(page.clone(), &assignment.repo) {
                            Ok(rows) => pipelines.extend(rows),
                            Err(e) => remote_issues.push(format!("{} · {e}", assignment.repo)),
                        }
                    }
                }
                groups.push(Group {
                    board,
                    result,
                    pipelines,
                    remote_issues,
                });
            }
        }
        cancel.check()?;
        // 复用一阶段检出快照，零 `git status` 聚合轻量跨仓需求工作树。
        let managed_ids: std::collections::BTreeSet<String> = groups
            .iter()
            .map(|g| g.board.page.document.key.id.clone())
            .collect();
        let mut light_groups = vec![];
        let policy = gitspace_workspace::repo_ops::read_ops_policy(&db, key)?;
        let wt_map = super::work::scan_worktree_reqs_from_options(
            &db,
            &catalog,
            &entry.root.path,
            &repo_checkouts,
            cancel,
        )?;
        for (req_id, disc) in wt_map {
            cancel.check()?;
            if managed_ids.contains(&req_id) {
                continue;
            }
            let doc_info = doc_map.get(&req_id);
            if doc_info.is_some_and(|(_, st)| st.as_deref() == Some("done")) {
                continue;
            }
            let mut repo_tasks: Vec<LightRepoTask> = disc
                .worktrees
                .into_iter()
                .map(|wt| {
                    let (cmds, _) = gitspace_workspace::repo_ops::assemble_repo_commands_full(
                        &db, key, &wt.path, &wt.repo, &policy,
                    );
                    let enabled = cmds
                        .into_iter()
                        .filter(|c| !c.disabled && !c.args.is_empty())
                        .collect();
                    LightRepoTask {
                        repo_rel: wt.repo,
                        checkout: wt.checkout,
                        branch: wt.branch,
                        cwd: wt.path,
                        commands: enabled,
                    }
                })
                .collect();
            repo_tasks.sort_by(|a, b| a.repo_rel.cmp(&b.repo_rel));
            if repo_tasks.is_empty() {
                continue;
            }
            let (title, state, has_doc) = match doc_info {
                Some((t, st)) => (t.clone(), st.clone(), true),
                None => (disc.title, None, false),
            };
            light_groups.push(LightReqGroup {
                has_draft: draft_ids.contains(&req_id),
                id: req_id,
                title,
                state,
                has_doc,
                repos: repo_tasks,
            });
        }
        light_groups.sort_by(|a, b| b.id.cmp(&a.id));
        let preferred_current = preferred_req_id.as_ref().and_then(|pid| {
            groups
                .iter()
                .position(|g| &g.board.page.document.key.id == pid)
        });
        Ok(Reply::DetailLoaded {
            key,
            groups,
            light_groups,
            preferred_current,
            loaded_shelf,
            cicd_branches,
            cicd_scripts,
        }
        .outcome())
    }
    /// 统计当前工作区由本机托管且仍在运行的服务与终端数，供关闭标签前提示。
    pub(super) fn owned_count(&self) -> usize {
        self.live.iter().filter(|v| v.owned).count()
    }

    /// 格式化底部状态栏文案，区分首屏未水合与全量已水合状态。
    pub(super) fn format_status_text(
        detail_loaded: bool,
        repo_count: usize,
        req_count: usize,
        manual: bool,
    ) -> String {
        let guard = if manual {
            "人工验收保护中，仅允许最小编译"
        } else {
            "本机重任务串行"
        };
        if detail_loaded {
            format!("{req_count} 条研发需求   ·   {guard}   ·   运行结果不代签验收")
        } else {
            format!(
                "{repo_count} 个仓库   ·   后台同步需求任务中   ·   {guard}   ·   运行结果不代签验收"
            )
        }
    }

    /// 只在确有执行记录时展示结果，计数同时覆盖受管需求与活跃轻量跨仓需求。
    pub(super) fn status(&self) -> String {
        Self::format_status_text(
            self.detail_loaded,
            self.repo_ops.repos.len(),
            self.groups.len() + self.light_groups.len(),
            self.manual,
        )
    }
}
impl WorkspacePreview {
    /// 打开运维视图并切至指定子模式（如 CI/CD）。
    pub(super) fn open_ops_with_mode(
        &mut self,
        target: Mode,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_ops_with_mode_opt(Some(target), None, None, true, w, cx);
    }

    /// 从需求页或 Git 页定向打开运维「仓库命令」，精准定位到指定仓库与工作树目录。
    pub(super) fn open_ops_for_checkout(
        &mut self,
        repo_rel: String,
        checkout_path: PathBuf,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(ops) = &mut self.ops {
            ops.mode = Mode::Repos;
            if let Some(idx) = ops.repo_ops.repos.iter().position(|r| r.rel == repo_rel) {
                ops.repo_ops.checked.clear();
                ops.repo_ops.active_repo = idx;
                let canon_want = checkout_path.canonicalize().ok();
                if let Some(co_idx) = ops.repo_ops.repos[idx].checkouts.iter().position(|(_, p)| {
                    p == &checkout_path
                        || canon_want.is_some() && p.canonicalize().ok() == canon_want
                }) {
                    ops.repo_ops.repos[idx].active_co = co_idx;
                }
            }
        }
        self.set_active_view(PrimaryView::Ops, cx);
        self.open_ops_with_mode_opt(
            Some(Mode::Repos),
            Some(repo_rel),
            Some(checkout_path),
            true,
            w,
            cx,
        );
    }

    /// 导航和刷新共用同一读取。没有任务时不自动建库、建树或补命令。
    pub(super) fn open_ops(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        self.open_ops_with_mode_opt(None, None, None, true, w, cx);
    }

    /// 静默预加载运维与 CI/CD 状态（供设置页直连编辑），不切换当前一级视图。
    pub(super) fn ensure_ops_loaded(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if self.ops.is_none() {
            self.open_ops_with_mode_opt(None, None, None, false, w, cx);
        }
    }

    /// 内部统一读取入口。
    fn open_ops_with_mode_opt(
        &mut self,
        target_mode: Option<Mode>,
        explicit_repo: Option<String>,
        explicit_checkout: Option<PathBuf>,
        switch_view: bool,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(m) = target_mode
            && let Some(ops) = &mut self.ops
        {
            ops.mode = m;
        }
        let Some(key) = self.session.catalog.active else {
            return;
        };
        let id = self
            .ops
            .as_ref()
            .and_then(|o| o.groups.get(o.current))
            .map(|g| g.board.page.document.key.id.clone())
            .or_else(|| {
                self.board
                    .as_ref()?
                    .page()
                    .map(|p| p.document.key.id.clone())
            });
        let all = self.ops.as_ref().is_some_and(|o| o.all);
        let preferred_repo = explicit_repo
            .or_else(|| {
                self.ops
                    .as_ref()
                    .and_then(|o| o.repo_ops.repos.get(o.repo_ops.active_repo))
                    .map(|r| r.rel.clone())
            })
            .or_else(|| {
                self.git
                    .as_ref()
                    .map(|g| g.query.checkout.repo.common.path.clone())
                    .and_then(|common| {
                        self.session.profile.as_ref().and_then(|p| {
                            p.repositories
                                .iter()
                                .find(|r| r.repo.common.path == common)
                                .map(|r| r.relative_path.display().to_string())
                        })
                    })
            });
        let preferred_checkout = explicit_checkout.or_else(|| {
            let (g, prof) = (self.git.as_ref()?, self.session.profile.as_ref()?);
            Some(
                prof.workspace
                    .root
                    .path
                    .join(&g.query.checkout.relative_path),
            )
        });
        let catalog = self.session.catalog.clone();
        let dedup_key = format!(
            "{}:{all}:{}:{}:{}",
            key.0,
            target_mode.map_or(255u8, |m| m as u8),
            preferred_repo.as_deref().unwrap_or(""),
            switch_view as u8,
        );
        self.tasks.invalidate_read_lane(Lane::OpsDetail);
        self.run_read(
            Lane::Ops,
            "读取运维仓库与配置",
            Some(dedup_key),
            w,
            cx,
            move |db, cancel| {
                Ops::load_fast(
                    db,
                    catalog,
                    key,
                    id,
                    all,
                    preferred_repo,
                    preferred_checkout,
                    target_mode,
                    switch_view,
                    &cancel,
                )
            },
        );
    }

    /// 在 `Lane::OpsDetail` 启动后台次级水合（需求任务图、轻量工作树与可选 CI/CD 分支脚本）。
    pub(super) fn hydrate_ops_detail(
        &mut self,
        preferred_req_id: Option<String>,
        force_cicd_extras: bool,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(ops) = &self.ops else {
            return;
        };
        let key = ops.key;
        if self.workspace_key() != Some(key) {
            return;
        }
        let manual = ops.manual;
        let repo_checkouts = ops
            .repo_ops
            .repos
            .iter()
            .map(|r| (r.checkout.clone(), r.checkout_options.clone()))
            .collect::<Vec<_>>();
        let extra_bash_scripts = ops.cicd.config_v2.external_bash_scripts.clone();
        let need_cicd_extras = force_cicd_extras || !ops.cicd_extras_loaded;
        let cached_shelf = self
            .cached_shelf
            .as_ref()
            .filter(|(k, _)| *k == key)
            .map(|(_, s)| s.clone());
        let catalog = self.session.catalog.clone();
        self.run_read(
            Lane::OpsDetail,
            "同步需求任务与流水线细节",
            Some(format!("{}:{need_cicd_extras}", key.0)),
            w,
            cx,
            move |db, cancel| {
                Ops::load_detail(
                    db,
                    catalog,
                    key,
                    manual,
                    preferred_req_id,
                    repo_checkouts,
                    extra_bash_scripts,
                    need_cicd_extras,
                    cached_shelf,
                    &cancel,
                )
            },
        );
    }

    /// 使陈旧的运维检出/策略快照失效：若当前正在查看运维或 CI/CD 正在运行则后台静默重扫，否则清空以便下次切入重读。
    pub(super) fn invalidate_ops_cache(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let should_reload_now = self.active_view == PrimaryView::Ops
            || self
                .ops
                .as_ref()
                .is_some_and(|o| o.cicd.running || o.owned_count() > 0 || o.running.is_some());
        if should_reload_now {
            if let Some(mode) = self.ops.as_ref().map(|o| o.mode) {
                self.open_ops_with_mode_opt(Some(mode), None, None, false, w, cx);
            }
        } else {
            self.tasks.invalidate_read_lane(Lane::Ops);
            self.tasks.invalidate_read_lane(Lane::OpsDetail);
            self.ops = None;
        }
    }

    /// 运行期间禁止跨区提交，取消仍等到后台回收子进程后再开放操作。
    pub(super) fn show_ops(&mut self, response: Reply, w: &mut Window, cx: &mut Context<Self>) {
        match response {
            Reply::Provider(call) => self.ask_remote(*call, w, cx),
            Reply::Preview(plan) => self.confirm_launch(*plan, w, cx),
            Reply::Sent(id) => {
                self.console.clear(&id, w, cx);
            }
            Reply::LoadedFast {
                key,
                live,
                manual,
                all,
                repos,
                active_repo,
                preferred_mode,
                preferred_req_id,
                cicd_cfg,
                cicd_cfg_v2,
                cicd_choices,
                cicd_runs,
                cicd_runs_v2,
                cicd_scripts,
                cicd_extras_loaded,
                switch_view,
            } => {
                let (
                    mode,
                    groups,
                    light_groups,
                    detail_loaded,
                    old_cicd_extras_loaded,
                    current,
                    selected,
                    selected_light,
                    filter_req_id,
                    selected_bg_run,
                    svc_panes,
                    svc_sizing,
                    repo_selected,
                    origin_filter,
                    group_by_origin,
                    collapsed_origins,
                    repo_active_bg_run,
                    panes,
                    sizing,
                    mut cicd_state,
                ) = if let Some(old) = self.ops.take().filter(|o| o.key == key) {
                    (
                        preferred_mode.unwrap_or(old.mode),
                        old.groups,
                        old.light_groups,
                        old.detail_loaded,
                        old.cicd_extras_loaded,
                        old.current,
                        old.selected,
                        old.selected_light,
                        old.filter_req_id,
                        old.selected_bg_run,
                        old.svc_panes,
                        old._svc_sizing,
                        old.repo_ops.selected_key,
                        old.repo_ops.origin_filter,
                        old.repo_ops.group_by_origin,
                        old.repo_ops.collapsed_origins,
                        old.repo_ops.active_bg_run,
                        old.repo_ops.panes,
                        old.repo_ops._sizing,
                        Some(old.cicd),
                    )
                } else {
                    let panes =
                        cx.new(|_| gpui_kit::component::resizable::ResizableState::default());
                    let sizing = cx.observe(&panes, |_, _, cx| cx.notify());
                    let svc_panes =
                        cx.new(|_| gpui_kit::component::resizable::ResizableState::default());
                    let svc_sizing = cx.observe(&svc_panes, |_, _, cx| cx.notify());
                    (
                        preferred_mode.unwrap_or(Mode::Repos),
                        vec![],
                        vec![],
                        false,
                        false,
                        0,
                        None,
                        None,
                        None,
                        None,
                        svc_panes,
                        svc_sizing,
                        None,
                        None,
                        true,
                        std::collections::BTreeSet::new(),
                        None,
                        panes,
                        sizing,
                        None,
                    )
                };
                let mut cicd = if let Some(mut st) = cicd_state.take() {
                    st.merge_refresh(
                        *cicd_cfg,
                        *cicd_cfg_v2,
                        cicd_choices,
                        cicd_runs,
                        cicd_runs_v2,
                        cicd_scripts,
                        !cicd_extras_loaded,
                    );
                    st
                } else {
                    cicd::CicdState::new(
                        *cicd_cfg,
                        *cicd_cfg_v2,
                        cicd_choices,
                        cicd_runs,
                        cicd_runs_v2,
                        cicd_scripts,
                        self.ui_state.cicd_dismissed_run_id.as_deref(),
                        cx,
                    )
                };
                if let Some((view_mode, section)) = self.pending_cicd_view.take() {
                    cicd.tab = cicd::CicdTab::Local;
                    cicd.view_mode = view_mode;
                    if let Some(sec) = section {
                        cicd.config_section = sec;
                        cicd.config_env_idx = cicd.active_env;
                    }
                }
                let mut repos = repos;
                for repo in &mut repos {
                    if let Some(order) = self.ui_state.repo_command_order.get(&repo.rel) {
                        gitspace_workspace::apply_repo_command_order(&mut repo.commands, order);
                    }
                }
                let selected_key = repo_selected
                    .filter(|k| {
                        repos
                            .get(active_repo)
                            .is_some_and(|r| r.commands.iter().any(|c| &c.key == k))
                    })
                    .or_else(|| {
                        repos
                            .get(active_repo)
                            .and_then(|r| r.commands.first().map(|c| c.key.clone()))
                    });
                let ops = Ops {
                    live,
                    mode,
                    key,
                    groups,
                    light_groups,
                    detail_loaded,
                    cicd_extras_loaded: cicd_extras_loaded || old_cicd_extras_loaded,
                    manual,
                    current,
                    all,
                    filter_req_id,
                    selected,
                    selected_light,
                    selected_bg_run,
                    svc_panes,
                    _svc_sizing: svc_sizing,
                    running: None,
                    repo_ops: repo_ops::RepoOpsState {
                        repos,
                        active_repo,
                        selected_key,
                        checked: Default::default(),
                        origin_filter,
                        group_by_origin,
                        collapsed_origins,
                        active_bg_run: repo_active_bg_run,
                        panes,
                        _sizing: sizing,
                    },
                    cicd,
                };
                self.console.bind(&ops, w, cx);
                self.ops = Some(ops);
                if switch_view {
                    self.set_active_view(PrimaryView::Ops, cx);
                    self.focus_if_active(w, cx);
                }
                if switch_view || self.active_view == PrimaryView::Ops {
                    self.hydrate_ops_detail(preferred_req_id, !cicd_extras_loaded, w, cx);
                }
            }
            Reply::DetailLoaded {
                key,
                groups,
                light_groups,
                preferred_current,
                loaded_shelf,
                cicd_branches,
                cicd_scripts,
            } => {
                if let Some(shelf) = loaded_shelf
                    && self.workspace_key() == Some(key)
                    && self.cached_shelf.as_ref().is_none_or(|(k, _)| *k != key)
                {
                    self.shelf_seq = self.shelf_seq.wrapping_add(1);
                    self.cached_shelf = Some((key, shelf));
                }
                if let Some(ops) = &mut self.ops
                    && ops.key == key
                {
                    ops.selected = ops.selected.take().filter(|(i, id)| {
                        groups.get(*i).is_some_and(|g| {
                            g.board.graph.contains_key(id)
                                && ops.groups.get(*i).is_some_and(|a| {
                                    a.board.page.document.key == g.board.page.document.key
                                })
                        })
                    });
                    ops.selected_light = ops.selected_light.take().filter(|(rid, rrel)| {
                        light_groups
                            .iter()
                            .any(|g| &g.id == rid && g.repos.iter().any(|r| &r.repo_rel == rrel))
                    });
                    ops.filter_req_id = ops.filter_req_id.take().filter(|fid| {
                        groups.iter().any(|g| &g.board.page.document.key.id == fid)
                            || light_groups.iter().any(|g| &g.id == fid)
                    });
                    ops.groups = groups;
                    ops.light_groups = light_groups;
                    ops.current = preferred_current
                        .unwrap_or(ops.current)
                        .min(ops.groups.len().saturating_sub(1));
                    ops.detail_loaded = true;
                    if let (Some(branches), Some(scripts)) = (cicd_branches, cicd_scripts) {
                        ops.cicd.apply_detail_extras(branches, scripts);
                        ops.cicd_extras_loaded = true;
                    }
                }
            }
            Reply::Finished(req_id, round, result) => {
                if let Some(ops) = &mut self.ops {
                    ops.running = None;
                    if let Some(group) = ops.groups.iter_mut().find(|g| {
                        g.board.page.document.key.id == req_id
                            && g.board.page.document.round == round
                    }) {
                        group.result.records.extend(result.records);
                        group.result.states = result.states;
                        group.result.output = result.output;
                    }
                }
            }
            Reply::Reload => self.open_ops(w, cx),
            Reply::File(title, text, offset) => {
                let input = cx.new(|cx| {
                    EditorState::new(w, cx)
                        .line_number(true)
                        .searchable(true)
                        .soft_wrap(false)
                        .default_value(text)
                });
                input.update(cx, |s, cx| {
                    s.set_selections(vec![(offset..offset, false)], cx);
                });
                w.open_dialog(cx, move |dialog, _, _| {
                    dialog
                        .w(px(760.))
                        .title(title.clone())
                        .child(Editor::new(&input).readonly(true).h(px(380.)))
                });
            }
        }
        cx.notify();
    }

    /// 只允许用同一收据、同一输入打开日志位置。不使用仓根拼接或相似文件回退。
    fn diagnostic(
        &mut self,
        i: usize,
        id: &str,
        location: Location,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(group) = self.ops.as_ref().and_then(|p| p.groups.get(i)) else {
            return;
        };
        let Some(rec) = group.result.records.get(id).cloned() else {
            return;
        };
        let page = group.board.page.clone();
        let repo = group.board.graph[id].repo.clone();
        let catalog = self.session.catalog.clone();
        self.run("复核日志位置", None, w, cx, move |db| {
            let port = LocalWorkspace::new(db, catalog);
            let (root, _) = jobs::inspect(&port, page.clone(), &repo)?;
            if root.input != rec.input || root.binding.receipt != rec.tree {
                return Err(io::Error::other("输入或任务树已变，请重新定位"));
            }
            let scope = editor::scope(&port, page, &repo)?;
            if scope.tree != root.binding {
                return Err(io::Error::other("原任务树已改变"));
            }
            let file = port.file(&scope, &location.path)?;
            let text = file.raw.replace("\r\n", "\n");
            let offset = location
                .offset(&text)
                .ok_or_else(|| io::Error::other("行列超出文件范围"))?;
            let title = format!(
                "{} · {} · {}:{}:{}",
                scope.page.document.key.id,
                scope.tree.checkout.relative_path.display(),
                file.path.display(),
                location.line,
                location.column
            );
            Ok(Reply::File(title, text, offset).outcome())
        });
    }

    /// 预览展开后的完整闭包，不因按钮名为编译而隐去前置命令。
    fn ask_jobs(&mut self, i: usize, id: Option<&str>, w: &mut Window, cx: &mut Context<Self>) {
        let Some(group) = self.ops.as_ref().and_then(|p| p.groups.get(i)) else {
            return;
        };
        let targets = id
            .map(|s| BTreeSet::from([s.to_owned()]))
            .unwrap_or_else(|| group.board.graph.keys().cloned().collect());
        let plan = match group.board.plan(targets) {
            Ok(p) => p,
            Err(e) => {
                self.error = Some(e.to_string());
                cx.notify();
                return;
            }
        };
        self.confirm_jobs(Some(i), plan.retry(&group.result.records), w, cx);
    }

    /// 需求内送验与运维使用相同命令核准入口。
    pub(super) fn confirm_jobs(
        &self,
        i: Option<usize>,
        plan: Plan,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let owner = cx.weak_entity();
        let board = plan.board();
        let mut nodes = vec![];
        for key in plan.order() {
            let job = &board.graph[key];
            let root = &board.roots[&job.repo];
            let (label, tone) = if plan.reuse().contains_key(key) {
                ("复用成功收据", shell::Tone::Success)
            } else if job.kind == Kind::Install && root.ready {
                ("复用已有安装", shell::Tone::Success)
            } else if !job.permitted {
                ("未授权", shell::Tone::Danger)
            } else if board.manual && job.kind != Kind::Compile {
                ("受验收保护", shell::Tone::Warning)
            } else {
                ("申请运行", shell::Tone::Primary)
            };
            let short_input: String = root.input.0.chars().take(10).collect();
            nodes.push((
                key.clone(),
                label,
                tone,
                root.binding.branch.clone(),
                root.cwd.display().to_string(),
                job.args.join(" "),
                job.trace.join(" · "),
                short_input,
            ));
        }
        let title = format!(
            "{} · 核准 {} 个节点",
            board.page.document.key.id,
            nodes.len()
        );
        w.open_alert_dialog(cx, move |dialog, _, cx| {
            let (owner, p) = (owner.clone(), plan.clone());
            let t = cx.theme();
            let mut list = v_flex().w_full().gap_2();
            for (idx, (key, label, tone, branch, cwd, cmd, trace, short_in)) in
                nodes.iter().enumerate()
            {
                list = list.child(
                    v_flex()
                        .id(("job-node", idx))
                        .w_full()
                        .rounded_md()
                        .border_1()
                        .border_color(t.border.opacity(0.75))
                        .bg(t.muted.opacity(0.16))
                        .p_2p5()
                        .gap_1()
                        .child(
                            h_flex()
                                .w_full()
                                .items_center()
                                .gap_2()
                                .child(
                                    div()
                                        .text_xs()
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(t.foreground)
                                        .child(key.clone()),
                                )
                                .child(shell::badge(*label, *tone, cx))
                                .child(shell::badge(branch.clone(), shell::Tone::Neutral, cx))
                                .child(div().flex_1())
                                .child(
                                    div()
                                        .font_family(t.mono_font_family.clone())
                                        .text_xs()
                                        .text_color(t.muted_foreground)
                                        .child(short_in.clone()),
                                ),
                        )
                        .child(
                            div()
                                .text_xs()
                                .font_family(t.mono_font_family.clone())
                                .text_color(t.muted_foreground)
                                .whitespace_normal()
                                .child(cwd.clone()),
                        )
                        .child(
                            div()
                                .px_2()
                                .py_1()
                                .rounded(px(5.))
                                .bg(t.background)
                                .border_1()
                                .border_color(t.border.opacity(0.55))
                                .font_family(t.mono_font_family.clone())
                                .text_xs()
                                .whitespace_normal()
                                .child(cmd.clone()),
                        )
                        .when(!trace.is_empty(), |el| {
                            el.child(
                                div()
                                    .text_xs()
                                    .text_color(t.muted_foreground)
                                    .whitespace_normal()
                                    .child(trace.clone()),
                            )
                        }),
                );
            }
            dialog
                .title(title.clone())
                .width(px(690.))
                .child(
                    v_flex()
                        .w_full()
                        .gap_3()
                        .child(shell::dialog_scroll_card("job-preview", px(350.), list, cx))
                        .child(shell::dialog_notice(
                            "triangle-alert",
                            "受信程序可以修改文件、运行项目脚本和访问网络，无法自动撤销。只执行本次授权范围。失败只阻断依赖项。",
                            shell::Tone::Warning,
                            cx,
                        )),
                )
                .footer(DialogFooter::new().child(Button::new("back").small().label("取消").on_click(|_,w,cx|w.close_dialog(cx)))
                    .child(Button::new("run").small().primary().label("批准本次执行").on_click(move|_,w,cx|{
                        w.close_dialog(cx);
                        let _=owner.update(cx,|v,cx|if let Some(index)=i{v.run_jobs(index,p.clone(),w,cx)}else{v.run_verification(p.clone(),w,cx)});
                    })))
        });
    }

    /// 核对并运行轻量跨仓需求中某个工作树的仓库命令，启动后自动切至「服务与终端」查看实时 PTY 输出。
    #[allow(clippy::too_many_arguments)]
    fn confirm_light_req_command(
        &mut self,
        req_id: String,
        repo_rel: String,
        checkout: gitspace_domain::CheckoutIdentity,
        cwd: PathBuf,
        cmd: repo_ops::RepoCommand,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.ops.as_ref().is_some_and(|o| o.manual) && !cmd.allowed_under_manual() {
            self.error = Some("人工验收保护开启中，仅允许运行构建（compile）类命令".into());
            cx.notify();
            return;
        }
        let cmd_text = cmd.args.join(" ");
        let owner = cx.weak_entity();
        w.open_alert_dialog(cx, move |dialog, _, cx| {
            let o_go = owner.clone();
            let co = checkout.clone();
            let dir = cwd.clone();
            let c = cmd.clone();
            let ct = cmd_text.clone();
            let rows = [
                ("关联需求", req_id.clone()),
                ("目标仓库", repo_rel.clone()),
                ("工作目录", cwd.display().to_string()),
                ("命令与参数", cmd_text.clone()),
                ("来源", cmd.source.clone()),
            ];
            dialog
                .title(format!("运行命令 · {}", cmd.name))
                .width(px(580.))
                .child(shell::dialog_kv_card(&rows, true, cx))
                .footer(
                    DialogFooter::new()
                        .child(
                            Button::new("lrc-cancel")
                                .small()
                                .outline()
                                .label("取消")
                                .on_click(|_, w, cx| w.close_dialog(cx)),
                        )
                        .child(
                            Button::new("lrc-run")
                                .small()
                                .primary()
                                .label("启动并查看终端")
                                .on_click(move |_, w, cx| {
                                    w.close_dialog(cx);
                                    let _ = o_go.update(cx, |v, cx| {
                                        let id = v.start_background_run(
                                            Some(c.name.clone()),
                                            ct.clone(),
                                            co.clone(),
                                            dir.clone(),
                                            Ok(c.args.clone()),
                                            w,
                                            cx,
                                        );
                                        if let Some(o) = &mut v.ops {
                                            o.selected_bg_run = Some(id);
                                            o.mode = Mode::Services;
                                        }
                                        cx.notify();
                                    });
                                }),
                        ),
                )
        });
    }

    /// 保留执行器直到后台确认中止或完成。
    fn run_jobs(&mut self, i: usize, plan: Plan, w: &mut Window, cx: &mut Context<Self>) {
        if self.busy() {
            return;
        }
        let Ok(db) = self.workspace_db() else {
            return;
        };
        let Some(ops) = &mut self.ops else {
            return;
        };
        let Some(group) = ops.groups.get(i) else {
            return;
        };
        let req_id = group.board.page.document.key.id.clone();
        let round = group.board.page.document.round;
        let port = LocalWorkspace::new(db, self.session.catalog.clone());
        ops.running = Some(port.clone());
        self.run("运行已批准任务", None, w, cx, move |_| {
            Ok(Reply::Finished(req_id, round, port.execute_jobs(&plan)?).outcome())
        });
    }
}

impl WorkspacePreview {
    /// 按需构建运维需求筛选胶囊栏（仅在远端流水线与需求任务视图中构造）。
    fn ops_req_filter(&self, ops: &Ops, busy: bool, cx: &mut Context<Self>) -> Stateful<Div> {
        let t = cx.theme();
        let active_filter = ops.filter_req_id.as_deref();
        let all_active = active_filter.is_none() && ops.all;
        let mut filter = h_flex()
            .id("ops-context")
            .overflow_x_scroll()
            .flex_shrink_0()
            .items_center()
            .gap_1p5()
            .px_3()
            .py_1p5()
            .bg(t.muted.opacity(0.18))
            .border_b_1()
            .border_color(t.border.opacity(0.65))
            .child(
                shell::segmented_item("all-ops", all_active, cx)
                    .child(format!(
                        "本区 ({})",
                        ops.groups.len() + ops.light_groups.len()
                    ))
                    .when(!busy, |el| {
                        el.on_click(cx.listener(|v, _, _, cx| {
                            if let Some(p) = &mut v.ops {
                                p.all = true;
                                p.filter_req_id = None;
                                cx.notify()
                            }
                        }))
                    }),
            );
        for (i, g) in ops.groups.iter().enumerate() {
            let doc = &g.board.page.document;
            let fid_btn = doc.key.id.clone();
            let selected_pill = active_filter == Some(doc.key.id.as_str())
                || (active_filter.is_none() && !ops.all && ops.current == i);
            filter = filter.child(
                shell::segmented_item(("filter", i), selected_pill, cx)
                    .child(format!("{} ({})", doc.key.id, g.board.graph.len()))
                    .when(busy, |el| el.opacity(0.6))
                    .when(!busy, |el| {
                        el.on_click(cx.listener(move |v, _, _, cx| {
                            if let Some(p) = &mut v.ops {
                                p.current = i;
                                p.all = false;
                                p.filter_req_id = Some(fid_btn.clone());
                                p.selected = None;
                                p.selected_light = None;
                                cx.notify()
                            }
                        }))
                    }),
            );
        }
        for (li, lg) in ops.light_groups.iter().enumerate() {
            let fid_btn = lg.id.clone();
            let selected_pill = active_filter == Some(lg.id.as_str());
            filter = filter.child(
                shell::segmented_item(("filter-light", li), selected_pill, cx)
                    .child(format!("{} ({})", lg.id, lg.repos.len()))
                    .when(busy, |el| el.opacity(0.6))
                    .when(!busy, |el| {
                        el.on_click(cx.listener(move |v, _, _, cx| {
                            if let Some(p) = &mut v.ops {
                                p.all = false;
                                p.filter_req_id = Some(fid_btn.clone());
                                p.selected = None;
                                p.selected_light = None;
                                cx.notify()
                            }
                        }))
                    }),
            );
        }
        filter
    }

    /// 同一列表切换单需求与工作区范围，执行按钮始终标明具体需求；子视图优先早返回避免每帧构造废弃节点。
    pub(super) fn ops_body(&self, ops: &Ops, w: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let busy = self.busy();
        let running_bg = self.running_bg_count();
        let live_managed = ops.live.iter().filter(|v| !v.instance.ended).count();
        let total_bg = self.bg_runs.len();
        let svc_live = running_bg + live_managed;
        let svc_total = total_bg + live_managed;
        let effective_mode = if ops.mode == Mode::Jobs {
            Mode::Repos
        } else {
            ops.mode
        };
        let mode_bar = shell::segmented_wrap(cx).children(
            [
                ("repos-mode", "仓库命令", Mode::Repos),
                ("services-mode", "服务与终端", Mode::Services),
                ("remote-mode", "CI/CD", Mode::Pipelines),
            ]
            .into_iter()
            .map(|(id, label, mode)| {
                shell::segmented_item(id, effective_mode == mode, cx)
                    .gap_1p5()
                    .child(label)
                    .when(mode == Mode::Services && svc_live > 0, |el| {
                        let success = cx.theme().success;
                        el.child(
                            h_flex()
                                .flex_shrink_0()
                                .h(px(16.))
                                .px(px(5.))
                                .gap(px(4.))
                                .items_center()
                                .rounded_full()
                                .bg(success.opacity(0.15))
                                .border_1()
                                .border_color(success.opacity(0.28))
                                .child(shell::pulse_dot("ops-svc-tab-dot", success))
                                .child(
                                    div()
                                        .font_features(shell::tabular_figures())
                                        .text_size(crate::themes::type_scale(cx).micro)
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(success)
                                        .child(svc_live.to_string()),
                                ),
                        )
                    })
                    .when(
                        mode == Mode::Services && svc_live == 0 && svc_total > 0,
                        |el| {
                            let t = cx.theme();
                            el.child(
                                div()
                                    .flex_shrink_0()
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .h(px(16.))
                                    .min_w(px(16.))
                                    .px(px(4.5))
                                    .rounded_full()
                                    .bg(t.muted.opacity(0.9))
                                    .font_features(shell::tabular_figures())
                                    .text_size(crate::themes::type_scale(cx).micro)
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(t.muted_foreground)
                                    .child(svc_total.to_string()),
                            )
                        },
                    )
                    .when(mode == Mode::Pipelines && ops.cicd.running, |el| {
                        el.child(shell::pulse_dot("ops-cicd-tab-dot", cx.theme().primary))
                    })
                    .when(!busy && effective_mode != mode, |el| {
                        el.on_click(cx.listener(move |v, _, w, cx| {
                            let hydrate = if let Some(p) = &mut v.ops {
                                p.mode = mode;
                                let need_detail = matches!(mode, Mode::Pipelines | Mode::Services)
                                    && (!p.detail_loaded
                                        || (mode == Mode::Pipelines && !p.cicd_extras_loaded));
                                (need_detail, !p.cicd_extras_loaded)
                            } else {
                                (false, false)
                            };
                            if hydrate.0 && !v.is_loading(Lane::OpsDetail) {
                                v.hydrate_ops_detail(None, hydrate.1, w, cx);
                            }
                            cx.notify();
                        }))
                    })
            }),
        );
        let top_bar = shell::toolbar(cx)
            .child(mode_bar)
            .child(div().flex_1())
            .when(ops.running.is_some(), |bar| {
                bar.child(
                    Button::new("stop-job")
                        .small()
                        .outline()
                        .label("中止本次")
                        .on_click(cx.listener(|v, _, _, _| {
                            if let Some(port) = v.ops.as_ref().and_then(|o| o.running.as_ref()) {
                                port.cancel()
                            }
                        })),
                )
            })
            .child(
                h_flex()
                    .id("manual")
                    .flex_shrink_0()
                    .h(px(26.))
                    .px_2p5()
                    .gap_1p5()
                    .items_center()
                    .rounded_full()
                    .border_1()
                    .cursor_pointer()
                    .text_xs()
                    .font_weight(FontWeight::MEDIUM)
                    .when(ops.manual, |el| {
                        let warning = cx.theme().warning;
                        el.border_color(warning.opacity(0.55))
                            .bg(warning.opacity(0.14))
                            .text_color(warning)
                            .child(shell::static_dot(warning))
                            .child(shell::icon("shield-check").size(px(13.)))
                            .child("验收保护中 · 点击解除")
                    })
                    .when(!ops.manual, |el| {
                        let t = cx.theme();
                        el.border_color(t.border)
                            .bg(t.muted.opacity(0.45))
                            .text_color(t.foreground)
                            .hover(|s| s.border_color(t.primary.opacity(0.45)).bg(t.list_hover))
                            .child(
                                shell::icon("shield")
                                    .size(px(13.))
                                    .text_color(t.muted_foreground),
                            )
                            .child("开启验收保护")
                    })
                    .when(!busy, |el| {
                        el.on_click(cx.listener(|v, _, w, cx| {
                            if let Some(o) = &v.ops {
                                let (key, manual) = (o.key, o.manual);
                                v.run("切换本区人工验收保护", None, w, cx, move |db| {
                                    db.protect_acceptance(key, manual)?;
                                    Ok(Reply::Reload.outcome())
                                });
                            }
                        }))
                    }),
            )
            .child(
                shell::tool("reload-ops", "refresh-cw", "复核仓库命令、输入和收据")
                    .disabled(busy)
                    .on_click(cx.listener(|v, _, w, cx| v.open_ops(w, cx))),
            );
        if effective_mode == Mode::Repos {
            return self.repo_ops_body(ops, top_bar, cx);
        }
        if ops.mode == Mode::Services {
            return self.service_body(ops, top_bar, cx);
        }
        if ops.mode == Mode::Pipelines {
            let filter =
                (ops.cicd.tab == cicd::CicdTab::Remote).then(|| self.ops_req_filter(ops, busy, cx));
            return self.cicd_body(ops, top_bar, filter, w, cx);
        }
        let filter = self.ops_req_filter(ops, busy, cx);
        let t = cx.theme();
        let active_filter = ops.filter_req_id.as_deref();
        let mut list = v_flex()
            .id("jobs-list")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .p_3()
            .gap_3();
        for (i, g) in ops.groups.iter().enumerate() {
            let doc = &g.board.page.document;
            if let Some(fid) = active_filter {
                if fid != doc.key.id {
                    continue;
                }
            } else if !ops.all && i != ops.current {
                continue;
            }
            let mut card = v_flex()
                .flex_shrink_0()
                .rounded(px(8.))
                .border_1()
                .border_color(t.border.opacity(0.85))
                .bg(shell::elevated_bg(cx))
                .overflow_hidden();
            card = card.child(
                h_flex()
                    .px_3()
                    .py_2()
                    .gap_2()
                    .items_center()
                    .bg(t.muted.opacity(0.38))
                    .border_b_1()
                    .border_color(t.border.opacity(0.65))
                    .child(
                        div()
                            .flex_shrink_0()
                            .px_1p5()
                            .py(px(1.))
                            .rounded(px(4.))
                            .bg(shell::elevated_bg(cx))
                            .border_1()
                            .border_color(t.border.opacity(0.75))
                            .font_family(t.mono_font_family.clone())
                            .text_size(crate::themes::type_scale(cx).caption)
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(t.foreground)
                            .child(doc.key.id.clone()),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_sm()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(t.foreground)
                            .child(doc.title.clone()),
                    )
                    .child(shell::count_badge(g.board.graph.len(), cx))
                    .when(!g.board.graph.is_empty(), |bar| {
                        bar.child(
                            Button::new(("run-all", i))
                                .xsmall()
                                .outline()
                                .label("预览本需求")
                                .disabled(busy)
                                .on_click(
                                    cx.listener(move |v, _, w, cx| v.ask_jobs(i, None, w, cx)),
                                ),
                        )
                    }),
            );
            for (repo, reason) in &g.board.issues {
                card = card.child(
                    div()
                        .px_3()
                        .py_1p5()
                        .text_xs()
                        .text_color(t.danger)
                        .border_t_1()
                        .border_color(t.border.opacity(0.45))
                        .child(format!("{repo} · {reason}")),
                );
            }
            if g.board.graph.is_empty() {
                card = card.child(
                    h_flex()
                        .px_3()
                        .py_2()
                        .gap_2()
                        .items_center()
                        .child(
                            div()
                                .flex_1()
                                .text_xs()
                                .text_color(t.muted_foreground)
                                .child("无已装配任务，可前往设置快速应用 Rust / Maven / pnpm / Go 任务模板。"),
                        )
                        .child(
                            Button::new(("ops-go-set", i))
                                .xsmall()
                                .outline()
                                .icon(shell::icon("settings").size(px(12.)))
                                .label("配置任务")
                                .on_click(cx.listener(|v, _, w, cx| {
                                    v.open_settings_section(
                                        crate::preview::settings::SettingsSection::Automation,
                                        w,
                                        cx,
                                    );
                                })),
                        ),
                );
            }
            for (ji, (id, j)) in g.board.graph.iter().enumerate() {
                let root = &g.board.roots[&j.repo];
                let rec = g.result.records.get(id);
                let status = if let Some(s) = g.result.states.get(id) {
                    s.label()
                } else if let Some(r) = rec {
                    if r.input == root.input {
                        r.state.label()
                    } else {
                        "历史输入已过期".into()
                    }
                } else if j.kind == Kind::Install && root.ready {
                    State::Reused.label()
                } else if !j.permitted {
                    State::Denied.label()
                } else if ops.manual && j.kind != Kind::Compile {
                    State::Protected.label()
                } else {
                    State::Planned.label()
                };
                let key = (i, id.clone());
                let active = ops.selected.as_ref() == Some(&key);
                let item = SharedString::from(format!("job-{i}-{id}"));
                let time = rec.map(|r| format!("{} ms", r.millis)).unwrap_or_default();
                let tone = if status.contains("通过") || status.contains("复用") {
                    shell::Tone::Success
                } else if status.contains("失败")
                    || status.contains("拒绝")
                    || status.contains("未授权")
                    || status.contains("冲突")
                {
                    shell::Tone::Danger
                } else if status.contains("保护")
                    || status.contains("过期")
                    || status.contains("待核")
                {
                    shell::Tone::Warning
                } else {
                    shell::Tone::Neutral
                };
                card = card.child(
                    shell::selectable_row_focused(
                        item.clone(),
                        active,
                        self.focus.is_focused(w),
                        cx,
                    )
                    .min_h(px(36.))
                    .h_auto()
                    .rounded_none()
                    .border_0()
                    .when(ji > 0, |r| {
                        r.border_t_1().border_color(t.border.opacity(0.45))
                    })
                    .px_3()
                    .py_1p5()
                    .gap_2()
                    .items_center()
                    .child(
                        shell::icon("terminal")
                            .size(px(14.))
                            .flex_shrink_0()
                            .text_color(t.muted_foreground),
                    )
                    .child(shell::text(
                        SharedString::from(format!("title-{item}")),
                        id.clone(),
                    ))
                    .when(!time.is_empty(), |row| {
                        row.child(
                            div()
                                .flex_shrink_0()
                                .font_family(t.mono_font_family.clone())
                                .text_xs()
                                .text_color(t.muted_foreground)
                                .child(time),
                        )
                    })
                    .child(shell::badge(status, tone, cx))
                    .on_click(cx.listener(move |v, _, _, cx| {
                        if let Some(p) = &mut v.ops {
                            p.current = i;
                            p.selected = Some(key.clone());
                            p.selected_light = None;
                            v.pinned = Some(true);
                            cx.notify()
                        }
                    })),
                );
            }
            list = list.child(card);
        }
        // 自动聚合的轻量跨仓需求工作树分组
        for (li, lg) in ops.light_groups.iter().enumerate() {
            if let Some(fid) = active_filter
                && fid != lg.id
            {
                continue;
            }
            let st_badge = lg.state.as_deref().map(|s| match s {
                "active" => ("进行中", shell::Tone::Primary),
                "review" => ("待验收", shell::Tone::Warning),
                "new" => ("新建", shell::Tone::Neutral),
                other => (other, shell::Tone::Neutral),
            });
            let id_jump = lg.id.clone();
            let id_view = lg.id.clone();
            let mut hdr = h_flex()
                .px_3()
                .py_2()
                .gap_2()
                .items_center()
                .bg(t.muted.opacity(0.38))
                .border_b_1()
                .border_color(t.border.opacity(0.65))
                .child(
                    div()
                        .flex_shrink_0()
                        .px_1p5()
                        .py(px(1.))
                        .rounded(px(4.))
                        .bg(shell::elevated_bg(cx))
                        .border_1()
                        .border_color(t.border.opacity(0.75))
                        .font_family(t.mono_font_family.clone())
                        .text_size(crate::themes::type_scale(cx).caption)
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(t.foreground)
                        .child(lg.id.clone()),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_sm()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(t.foreground)
                        .child(lg.title.clone()),
                )
                .child(shell::count_badge(lg.repos.len(), cx))
                .when_some(st_badge, |bar, (lbl, tone)| {
                    bar.child(shell::badge(lbl, tone, cx))
                })
                .when(lg.has_draft, |bar| {
                    bar.child(shell::badge("有立项草案", shell::Tone::Primary, cx))
                });
            if lg.has_doc {
                hdr = hdr
                    .child(
                        Button::new(("lg-view", li))
                            .xsmall()
                            .ghost()
                            .label("查看需求")
                            .on_click(cx.listener(move |v, _, w, cx| {
                                v.jump_to_work(
                                    WorkJump {
                                        req_id: Some(id_view.clone()),
                                        repo: None,
                                        kind: WorkJumpKind::View,
                                    },
                                    w,
                                    cx,
                                );
                            })),
                    )
                    .child(
                        Button::new(("lg-adopt", li))
                            .xsmall()
                            .outline()
                            .label(if lg.has_draft {
                                "审核立项草案"
                            } else {
                                "补充立项"
                            })
                            .on_click(cx.listener(move |v, _, w, cx| {
                                v.jump_to_work(
                                    WorkJump {
                                        req_id: Some(id_jump.clone()),
                                        repo: None,
                                        kind: WorkJumpKind::View,
                                    },
                                    w,
                                    cx,
                                );
                            })),
                    );
            }
            let mut card = v_flex()
                .flex_shrink_0()
                .rounded(px(8.))
                .border_1()
                .border_color(t.border.opacity(0.85))
                .bg(shell::elevated_bg(cx))
                .overflow_hidden()
                .child(hdr);

            for (ri, rt) in lg.repos.iter().enumerate() {
                let row_selected = ops
                    .selected_light
                    .as_ref()
                    .is_some_and(|(rid, rr)| rid == &lg.id && rr == &rt.repo_rel);
                let live_on_wt = self
                    .bg_runs
                    .iter()
                    .any(|r| r.is_running() && r.cwd == rt.cwd);
                let sel_req = lg.id.clone();
                let sel_repo = rt.repo_rel.clone();
                let co_git = rt.checkout.clone();
                let ops_rel = rt.repo_rel.clone();
                let ops_cwd = rt.cwd.clone();
                let mut row = shell::selectable_row_focused(
                    SharedString::from(format!("lg-row-{li}-{ri}")),
                    row_selected,
                    self.focus.is_focused(w),
                    cx,
                )
                .min_h(px(38.))
                .h_auto()
                .rounded_none()
                .border_0()
                .when(ri > 0, |r| {
                    r.border_t_1().border_color(t.border.opacity(0.45))
                })
                .px_3()
                .py_1p5()
                .gap_2()
                .items_center()
                .child(
                    shell::icon("folder-git-2")
                        .size(px(14.))
                        .flex_shrink_0()
                        .text_color(if row_selected {
                            shell::selection_accent(cx)
                        } else {
                            t.muted_foreground
                        }),
                )
                .child(
                    div()
                        .flex_shrink_0()
                        .text_xs()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(t.foreground)
                        .child(rt.repo_rel.clone()),
                )
                .child(
                    h_flex().flex_1().min_w_0().items_center().child(
                        h_flex()
                            .max_w_full()
                            .min_w_0()
                            .gap_1()
                            .px_1p5()
                            .py(px(1.))
                            .rounded(px(4.))
                            .bg(t.muted.opacity(0.55))
                            .items_center()
                            .child(
                                shell::icon("git-branch")
                                    .size(px(11.))
                                    .flex_shrink_0()
                                    .text_color(t.muted_foreground),
                            )
                            .child(
                                div()
                                    .truncate()
                                    .font_family(t.mono_font_family.clone())
                                    .text_size(crate::themes::type_scale(cx).caption)
                                    .text_color(t.muted_foreground)
                                    .child(rt.branch.clone()),
                            ),
                    ),
                )
                .when(live_on_wt, |r| {
                    r.child(shell::pulse_dot(
                        SharedString::from(format!("lg-live-{li}-{ri}")),
                        t.success,
                    ))
                })
                .on_click(cx.listener(move |v, _, _, cx| {
                    if let Some(p) = &mut v.ops {
                        p.selected = None;
                        p.selected_light = Some((sel_req.clone(), sel_repo.clone()));
                        v.pinned = Some(true);
                        cx.notify();
                    }
                }));

                for (ci, cmd) in rt.commands.iter().take(3).enumerate() {
                    let blocked = ops.manual && !cmd.allowed_under_manual();
                    let req_c = lg.id.clone();
                    let repo_c = rt.repo_rel.clone();
                    let co_c = rt.checkout.clone();
                    let cwd_c = rt.cwd.clone();
                    let cmd_c = cmd.clone();
                    row = row.child(
                        Button::new(SharedString::from(format!("lg-cmd-{li}-{ri}-{ci}")))
                            .xsmall()
                            .outline()
                            .disabled(blocked)
                            .icon(shell::icon("play").size(px(11.)))
                            .label(cmd.name.clone())
                            .on_click(cx.listener(move |v, _, w, cx| {
                                cx.stop_propagation();
                                v.confirm_light_req_command(
                                    req_c.clone(),
                                    repo_c.clone(),
                                    co_c.clone(),
                                    cwd_c.clone(),
                                    cmd_c.clone(),
                                    w,
                                    cx,
                                );
                            })),
                    );
                }
                if !rt.commands.is_empty() {
                    row = row.child(shell::divider_v(cx));
                }
                row = row
                    .child(
                        Button::new(SharedString::from(format!("lg-git-{li}-{ri}")))
                            .xsmall()
                            .ghost()
                            .label("Git")
                            .on_click(cx.listener(move |v, _, w, cx| {
                                cx.stop_propagation();
                                let q = v.query_for_checkout(co_git.clone());
                                v.open_git(q, w, cx);
                            })),
                    )
                    .child(
                        Button::new(SharedString::from(format!("lg-ops-{li}-{ri}")))
                            .xsmall()
                            .ghost()
                            .label("命令")
                            .on_click(cx.listener(move |v, _, w, cx| {
                                cx.stop_propagation();
                                v.open_ops_for_checkout(ops_rel.clone(), ops_cwd.clone(), w, cx);
                            })),
                    );
                card = card.child(row);
            }
            list = list.child(card);
        }
        let mut main = shell::pane(cx).child(top_bar).child(filter);
        main = if ops.groups.is_empty() && ops.light_groups.is_empty() {
            main.child(
                v_flex()
                    .flex_1()
                    .items_center()
                    .justify_center()
                    .gap_3()
                    .child(shell::empty(
                        "server",
                        "暂无受管研发需求任务",
                        "「需求任务」用于展示受管研发需求（在需求页确认跨仓分工与任务树后自动装配）的依赖执行图与验收证据。日常单仓命令请在「仓库命令」维护，后台快捷命令与终端会话请在「服务与终端」查看。",
                        cx,
                    ))
                    .child(
                        h_flex()
                            .gap_2()
                            .child(
                                Button::new("jobs-goto-repos")
                                    .small()
                                    .outline()
                                    .icon(shell::icon("terminal").size(px(13.)))
                                    .label("前往仓库命令")
                                    .on_click(cx.listener(|v, _, _, cx| {
                                        if let Some(o) = &mut v.ops {
                                            o.mode = Mode::Repos;
                                            cx.notify();
                                        }
                                    })),
                            )
                            .child(
                                Button::new("jobs-goto-services")
                                    .small()
                                    .ghost()
                                    .icon(shell::icon("square-terminal").size(px(13.)))
                                    .label(if svc_total > 0 {
                                        format!("前往服务与终端 ({svc_total})")
                                    } else {
                                        "前往服务与终端".into()
                                    })
                                    .on_click(cx.listener(|v, _, _, cx| {
                                        if let Some(o) = &mut v.ops {
                                            o.mode = Mode::Services;
                                            cx.notify();
                                        }
                                    })),
                            ),
                    ),
            )
        } else {
            main.child(list)
        };
        let docked = self.docked(w);
        let group = h_resizable("ops-columns")
            .with_state(&self.ops_panes)
            .child(
                resizable_panel()
                    .size_range(px(360.)..Pixels::MAX)
                    .child(main),
            )
            .child(
                resizable_panel()
                    .visible(docked)
                    .size(px(360.))
                    .flex_grow_0()
                    .size_range(px(260.)..px(560.))
                    .child(self.job_details(ops, cx)),
            );
        shell::panel(cx)
            .flex_1()
            .w_full()
            .child(group)
            .into_any_element()
    }

    /// 命令参数只给当前操作人预览，结果只引用本仓的运行标识。
    fn job_details(&self, ops: &Ops, cx: &Context<Self>) -> Div {
        let panel = shell::pane(cx);
        let Some((i, id)) = ops.selected.clone() else {
            if let Some((req_id, repo_rel)) = ops.selected_light.as_ref()
                && let Some(lg) = ops.light_groups.iter().find(|g| &g.id == req_id)
                && let Some(rt) = lg.repos.iter().find(|r| &r.repo_rel == repo_rel)
            {
                let mut detail = v_flex()
                    .id("light-job-info")
                    .gap_2()
                    .p_3()
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .child(shell::dialog_kv_card(
                        &[
                            ("关联需求", format!("{} · {}", lg.id, lg.title)),
                            ("目标仓库", rt.repo_rel.clone()),
                            ("分支", rt.branch.clone()),
                            ("工作树路径", rt.cwd.display().to_string()),
                        ],
                        true,
                        cx,
                    ))
                    .child(shell::section_header(
                        "可用仓库命令",
                        Some(rt.commands.len()),
                        cx,
                    ));
                if rt.commands.is_empty() {
                    detail = detail.child(
                        div()
                            .px_2()
                            .py_2()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child("暂无启用命令，可前往「仓库命令」新增或配置。"),
                    );
                } else {
                    for (ci, cmd) in rt.commands.iter().enumerate() {
                        let blocked = ops.manual && !cmd.allowed_under_manual();
                        let req_c = lg.id.clone();
                        let repo_c = rt.repo_rel.clone();
                        let co_c = rt.checkout.clone();
                        let cwd_c = rt.cwd.clone();
                        let cmd_c = cmd.clone();
                        detail = detail.child(
                            h_flex()
                                .w_full()
                                .px_2p5()
                                .py_1p5()
                                .gap_2()
                                .items_center()
                                .rounded(px(6.))
                                .border_1()
                                .border_color(cx.theme().border)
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
                                                        .child(cmd.name.clone()),
                                                )
                                                .child(shell::badge(
                                                    cmd.source.clone(),
                                                    shell::Tone::Neutral,
                                                    cx,
                                                )),
                                        )
                                        .child(
                                            div()
                                                .truncate()
                                                .font_family(cx.theme().mono_font_family.clone())
                                                .text_size(crate::themes::type_scale(cx).caption)
                                                .text_color(cx.theme().muted_foreground)
                                                .child(cmd.args.join(" ")),
                                        ),
                                )
                                .child(
                                    Button::new(("lg-det-run", ci))
                                        .xsmall()
                                        .primary()
                                        .disabled(blocked)
                                        .icon(shell::icon("play").size(px(11.)))
                                        .label("运行")
                                        .on_click(cx.listener(move |v, _, w, cx| {
                                            v.confirm_light_req_command(
                                                req_c.clone(),
                                                repo_c.clone(),
                                                co_c.clone(),
                                                cwd_c.clone(),
                                                cmd_c.clone(),
                                                w,
                                                cx,
                                            );
                                        })),
                                ),
                        );
                    }
                }
                let co_git = rt.checkout.clone();
                let req_jump = lg.id.clone();
                let has_doc = lg.has_doc;
                return panel
                    .child(
                        shell::toolbar(cx)
                            .child(shell::title(format!("{} · {}", lg.id, rt.repo_rel))),
                    )
                    .child(detail)
                    .child(
                        shell::footer_bar(cx)
                            .child(
                                Button::new("lg-det-git")
                                    .xsmall()
                                    .outline()
                                    .icon(shell::icon("git-branch").size(px(12.)))
                                    .label("在 Git 工作树中查看")
                                    .on_click(cx.listener(move |v, _, w, cx| {
                                        let q = v.query_for_checkout(co_git.clone());
                                        v.open_git(q, w, cx);
                                    })),
                            )
                            .when(has_doc, |bar| {
                                bar.child(
                                    Button::new("lg-det-req")
                                        .xsmall()
                                        .ghost()
                                        .icon(shell::icon("book-open").size(px(12.)))
                                        .label("前往需求详情")
                                        .on_click(cx.listener(move |v, _, w, cx| {
                                            v.jump_to_work(
                                                WorkJump {
                                                    req_id: Some(req_jump.clone()),
                                                    repo: None,
                                                    kind: WorkJumpKind::View,
                                                },
                                                w,
                                                cx,
                                            );
                                        })),
                                )
                            }),
                    );
            }
            return panel.child(shell::empty(
                "server",
                "任务详情",
                "选择受管任务或轻量跨仓工作树查看详情、命令与运行入口。",
                cx,
            ));
        };
        let g = &ops.groups[i];
        let job = &g.board.graph[&id];
        let root = &g.board.roots[&job.repo];
        let mut detail = v_flex()
            .id("job-info")
            .gap_2()
            .p_2()
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .child(shell::field(
                0,
                "任务树",
                root.cwd.display().to_string(),
                cx,
            ))
            .child(shell::field(1, "参数", format!("{:?}", job.args), cx))
            .child(shell::field(
                2,
                "前置",
                job.needs.iter().cloned().collect::<Vec<_>>().join(" · "),
                cx,
            ))
            .child(shell::field(3, "来源", job.trace.join(" · "), cx));
        if let Some(rec) = g.result.records.get(&id) {
            if job.kind == Kind::Test {
                detail = detail.child(shell::field(
                    5,
                    "用例统计",
                    rec.tests
                        .map(|c| c.label())
                        .unwrap_or_else(|| "未解析".into()),
                    cx,
                ));
            }
            detail = detail.child(shell::field(
                4,
                "最近执行",
                format!("{} · {}", rec.operation, rec.state.label()),
                cx,
            ));
            if matches!(rec.state, State::Unknown(_) | State::Running) {
                let (record, board) = (rec.clone(), g.board.clone());
                detail = detail.child(
                    Button::new("dismiss")
                        .small()
                        .outline()
                        .disabled(self.busy())
                        .label("已核对现场，记为未通过")
                        .on_click(cx.listener(move |v, _, w, cx| {
                            let (record, board) = (record.clone(), board.clone());
                            v.run("核对中断记录", None, w, cx, move |db| {
                                db.dismiss_job(&board, &record)?;
                                Ok(Reply::Reload.outcome())
                            });
                        })),
                );
            }
            for (n, l) in rec.locations.iter().enumerate() {
                let (name, location) = (id.clone(), l.clone());
                detail = detail.child(
                    Button::new(("location", n))
                        .small()
                        .ghost()
                        .disabled(self.busy() || rec.input != root.input)
                        .label(format!("{}:{}:{}", l.path.display(), l.line, l.column))
                        .on_click(cx.listener(move |v, _, w, cx| {
                            v.diagnostic(i, &name, location.clone(), w, cx)
                        })),
                );
            }
        }
        if let Some(lines) = g.result.output.get(&id) {
            detail = detail
                .child(shell::section_header("本次输出 · 已过滤并截断", None, cx))
                .child(
                    div()
                        .rounded(px(6.))
                        .bg(cx.theme().muted.opacity(0.42))
                        .border_1()
                        .border_color(cx.theme().border)
                        .p_2()
                        .font_family(cx.theme().mono_font_family.clone())
                        .text_xs()
                        .line_height(px(18.))
                        .child(lines.join("\n")),
                );
        }
        panel
            .child(
                shell::toolbar(cx).child(shell::title(id.clone())).child(
                    Button::new("preview-job")
                        .small()
                        .primary()
                        .label("预览依赖与执行")
                        .disabled(
                            self.busy()
                                || !job.permitted
                                || job.kind == Kind::Install && root.ready,
                        )
                        .on_click(cx.listener(move |v, _, w, cx| v.ask_jobs(i, Some(&id), w, cx))),
                ),
            )
            .child(detail)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gitspace_application::{Catalog, Registration, Registry, WorkspaceRef};
    use gitspace_domain::{CheckoutIdentity, DirectoryIdentity, RepoKey, WorkspaceKey};
    use gitspace_workspace::CancelToken;
    use std::process::Command;

    #[::core::prelude::v1::test]
    fn ops_status_text_distinguishes_unhydrated_and_hydrated_states() {
        let fast = Ops::format_status_text(false, 6, 0, false);
        assert!(fast.contains("6 个仓库"));
        assert!(fast.contains("后台同步需求任务中"));
        assert!(fast.contains("本机重任务串行"));

        let hydrated = Ops::format_status_text(true, 6, 4, true);
        assert!(hydrated.contains("4 条研发需求"));
        assert!(hydrated.contains("人工验收保护中"));
        assert!(!hydrated.contains("后台同步需求任务中"));
    }

    #[::core::prelude::v1::test]
    fn scan_worktree_reqs_from_options_groups_and_skips_templates_and_cancels() -> io::Result<()> {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let base = std::env::temp_dir().join(format!(
            "gitspace-ops-wt-test-{}-{nanos}",
            std::process::id()
        ));
        std::fs::create_dir_all(&base)?;
        let res = (|| -> io::Result<()> {
            let ws_root = base.join("ops-wt-ws");
            std::fs::create_dir_all(&ws_root)?;
            let ws_canon = ws_root.canonicalize()?;
            let repo_a = ws_canon.join("repo-a");
            let repo_b = ws_canon.join("repo-b");
            let wt_a = ws_canon.join(".worktrees/REQ-20261226-011__repo-a");
            let wt_tpl = ws_canon.join(".templates/repo-a");
            let wt_b = ws_canon.join(".worktrees/REQ-20261226-011__repo-b");
            std::fs::create_dir_all(&repo_a)?;
            std::fs::create_dir_all(&repo_b)?;
            let git = |cwd: &Path, args: &[&str]| -> io::Result<()> {
                let ok = Command::new("git")
                    .current_dir(cwd)
                    .args(args)
                    .env("GIT_AUTHOR_NAME", "t")
                    .env("GIT_AUTHOR_EMAIL", "t@example.invalid")
                    .env("GIT_COMMITTER_NAME", "t")
                    .env("GIT_COMMITTER_EMAIL", "t@example.invalid")
                    .status()?
                    .success();
                if !ok {
                    return Err(io::Error::other(format!("git {args:?} failed")));
                }
                Ok(())
            };
            for r in [&repo_a, &repo_b] {
                git(r, &["init", "-b", "main"])?;
                std::fs::write(r.join("README.md"), "init\n")?;
                git(r, &["add", "README.md"])?;
                git(r, &["commit", "-m", "init"])?;
            }
            git(
                &repo_a,
                &[
                    "worktree",
                    "add",
                    "-b",
                    "task/REQ-20261226-011__demo-a",
                    wt_a.to_str().ok_or_else(|| io::Error::other("path"))?,
                ],
            )?;
            git(
                &repo_a,
                &[
                    "worktree",
                    "add",
                    "-b",
                    "template/demo",
                    wt_tpl.to_str().ok_or_else(|| io::Error::other("path"))?,
                ],
            )?;
            git(
                &repo_b,
                &[
                    "worktree",
                    "add",
                    "-b",
                    "task/REQ-20261226-011__demo-b",
                    wt_b.to_str().ok_or_else(|| io::Error::other("path"))?,
                ],
            )?;

            let dir_id = |p: &Path| -> io::Result<DirectoryIdentity> {
                use std::os::unix::fs::MetadataExt;
                let path = p.canonicalize()?;
                let meta = path.symlink_metadata()?;
                Ok(DirectoryIdentity {
                    path,
                    inode: meta.ino(),
                    created: meta.created().ok(),
                })
            };
            let db = LocalRegistry::at(base.join("registry"));
            let key = WorkspaceKey::fresh();
            let co_a = CheckoutIdentity {
                repo: RepoKey {
                    workspace: key,
                    common: dir_id(&repo_a.join(".git"))?,
                },
                git_dir: repo_a.join(".git"),
                relative_path: PathBuf::from("repo-a"),
            };
            let co_b = CheckoutIdentity {
                repo: RepoKey {
                    workspace: key,
                    common: dir_id(&repo_b.join(".git"))?,
                },
                git_dir: repo_b.join(".git"),
                relative_path: PathBuf::from("repo-b"),
            };
            let entry = WorkspaceRef {
                key,
                root: dir_id(&ws_canon)?,
                version: WorkspaceKey::fresh().0,
            };
            let profile = Registration {
                workspace: entry.clone(),
                repositories: vec![co_a.clone(), co_b.clone()],
            };
            let before = db.load()?;
            let mut catalog = Catalog {
                active: Some(key),
                workspaces: vec![entry],
            };
            db.publish(&before, &catalog, Some(&profile))?;
            catalog = db.load()?;

            let port = LocalWorkspace::new(db.clone(), catalog.clone());
            let opts_a = port.repo_checkout_options(&co_a)?;
            let opts_b = port.repo_checkout_options(&co_b)?;
            let repo_checkouts = vec![(co_a, opts_a), (co_b, opts_b)];

            let live = CancelToken::new();
            let grouped = super::super::work::scan_worktree_reqs_from_options(
                &db,
                &catalog,
                &ws_canon,
                &repo_checkouts,
                &live,
            )?;
            assert_eq!(grouped.len(), 1);
            let req = grouped
                .get("REQ-20261226-011")
                .ok_or_else(|| io::Error::other("missing REQ-20261226-011"))?;
            assert_eq!(req.worktrees.len(), 2);

            let cancelled = CancelToken::new();
            cancelled.cancel();
            assert_eq!(
                super::super::work::scan_worktree_reqs_from_options(
                    &db,
                    &catalog,
                    &ws_canon,
                    &repo_checkouts,
                    &cancelled,
                )
                .err()
                .map(|e| e.kind()),
                Some(io::ErrorKind::Interrupted)
            );
            Ok(())
        })();
        let _ = std::fs::remove_dir_all(&base);
        res
    }
}
