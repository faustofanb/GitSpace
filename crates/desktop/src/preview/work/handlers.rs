//! 需求工作台视图渲染、内联编辑、交接与状态流转处理器。

use super::*;

impl WorkspacePreview {
    /// 在后台线程异步重算需求板三层产物缓存与摘要，避免 UI 线程阻塞；回填前核对工作区与代次。
    pub(in crate::preview) fn refresh_board_summaries_async(&mut self, cx: &mut Context<Self>) {
        let Some(b) = &self.board else {
            return;
        };
        let ws_key = b.data.book.workspace;
        let db = self.workspace_db().ok();
        let mut tmp_snap = Snapshot {
            vault: b.data.vault.clone(),
            shelf: b.data.shelf.clone(),
            approved: b.data.approved.clone(),
            book: b.data.book.clone(),
            worktree_reqs: b.data.worktree_reqs.clone(),
            template_worktrees: b.data.template_worktrees.clone(),
            worktrees_scanned: b.data.worktrees_scanned,
            live_worktrees: b.data.live_worktrees.clone(),
            summaries: BTreeMap::new(),
            handoff_cache: BTreeMap::new(),
            original_cache: BTreeMap::new(),
            artifacts_cache: BTreeMap::new(),
            spec_versions_cache: BTreeMap::new(),
            handoff_state_cache: BTreeMap::new(),
            handoff_staleness_cache: BTreeMap::new(),
            checkpoints_cache: BTreeMap::new(),
            recovery_cache: BTreeMap::new(),
            require_manual_approval: b.data.require_manual_approval,
            approval_policy_source: b.data.approval_policy_source.clone(),
            workflow_mode: b.data.workflow_mode,
            workflow_mode_source: b.data.workflow_mode_source.clone(),
        };
        self.board_summary_seq = self.board_summary_seq.wrapping_add(1);
        let seq = self.board_summary_seq;
        let task = cx.background_spawn(async move {
            populate_summaries_and_caches(&mut tmp_snap, db.as_ref());
            PopulatedCaches {
                summaries: tmp_snap.summaries,
                handoff_cache: tmp_snap.handoff_cache,
                original_cache: tmp_snap.original_cache,
                artifacts_cache: tmp_snap.artifacts_cache,
                spec_versions_cache: tmp_snap.spec_versions_cache,
                handoff_state_cache: tmp_snap.handoff_state_cache,
                handoff_staleness_cache: tmp_snap.handoff_staleness_cache,
                checkpoints_cache: tmp_snap.checkpoints_cache,
                recovery_cache: tmp_snap.recovery_cache,
            }
        });
        cx.spawn(async move |owner, cx| {
            let caches = task.await;
            let _ = owner.update(cx, |v, cx| {
                if v.workspace_key() != Some(ws_key) || v.board_summary_seq != seq {
                    return;
                }
                if let Some(b) = &mut v.board {
                    b.data.summaries = caches.summaries;
                    b.data.handoff_cache = caches.handoff_cache;
                    b.data.original_cache = caches.original_cache;
                    b.data.artifacts_cache = caches.artifacts_cache;
                    b.data.spec_versions_cache = caches.spec_versions_cache;
                    b.data.handoff_state_cache = caches.handoff_state_cache;
                    b.data.handoff_staleness_cache = caches.handoff_staleness_cache;
                    b.data.checkpoints_cache = caches.checkpoints_cache;
                    b.data.recovery_cache = caches.recovery_cache;
                    b.update(cx);
                    let (triage, drafts, idle, active) = b.projection_counts();
                    v.runtime.sync_work_projection(triage, drafts, idle, active);
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// 草稿保护覆盖系统关窗、选择目录和切换客户。
    pub(in crate::preview) fn editing_work(&self) -> bool {
        self.board.as_ref().is_some_and(|b| {
            b.form.is_some()
                || b.inline_editor.is_some()
                || matches!(b.review, Some(Review::Decide(_) | Review::Inspect(_)))
        })
    }

    /// 供全局命令中心一键新建需求。
    pub(in crate::preview) fn trigger_new_requirement(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.set_active_view(PrimaryView::Work, cx);
        if self.board.is_some() {
            if let Some(profile) = &self.session.profile {
                let ws_key = profile.workspace.key;
                self.edit_proposal(Proposal::new(ws_key), window, cx);
            }
        } else {
            self.read_work(true, window, cx);
        }
    }

    /// 供全局命令中心直达「待分诊」队列。
    pub(in crate::preview) fn open_work_triage(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.set_active_view(PrimaryView::Work, cx);
        if let Some(b) = &mut self.board {
            b.view_mode = WorkViewMode::Workbench;
            b.query.queue = WorkQueueFilter::Triage;
            b.update(cx);
            cx.notify();
        } else {
            self.pending_work_triage = true;
            self.read_work(false, window, cx);
        }
    }

    /// 从其他视图（如 Git 受管工作树、总览卡片）直达需求详情、审阅或分轨交付。
    pub(in crate::preview) fn jump_to_work(
        &mut self,
        jump: WorkJump,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.selection = None;
        self.policy = None;
        self.error = None;
        self.set_active_view(PrimaryView::Work, cx);
        if self.board.is_some() {
            self.apply_work_jump(jump, window, cx);
        } else {
            self.pending_work_jump = Some(jump);
            self.read_work(false, window, cx);
        }
        cx.notify();
    }

    /// 在需求文档库已加载的前提下执行跨视图定位与子页跳转。
    pub(in crate::preview) fn apply_work_jump(
        &mut self,
        jump: WorkJump,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(req_id) = jump.req_id else {
            self.focus_if_active(window, cx);
            return;
        };
        let found_repo = self.board.as_mut().and_then(|b| {
            if !b.select_id(&req_id, cx) {
                return None;
            }
            let repo = jump.repo.clone().or_else(|| {
                b.page()
                    .and_then(|p| p.document.project.as_ref())
                    .and_then(|proj| proj.repositories.first())
                    .map(|r| r.repo.clone())
            });
            Some(repo)
        });
        let Some(repo_opt) = found_repo else {
            self.receipt = Some(format!("本区文档库未登记需求 {req_id}，已切至需求页"));
            self.focus_if_active(window, cx);
            return;
        };
        match (jump.kind, repo_opt) {
            (WorkJumpKind::Delivery, Some(repo)) => {
                if self.switch_work_tab_only(WorkTab::Delivery, cx) {
                    self.open_delivery_tab(repo, delivery::DeliveryViewTab::Targets, window, cx);
                }
            }
            _ => {
                self.focus_if_active(window, cx);
            }
        }
    }

    /// 仅切换中栏五层页签（不触发懒加载写任务），供需要指定目标仓的跳转路径避免抢锁。
    pub(in crate::preview) fn switch_work_tab_only(
        &mut self,
        tab: WorkTab,
        cx: &mut Context<Self>,
    ) -> bool {
        if self
            .board
            .as_ref()
            .is_some_and(|b| b.inline_editor.is_some())
            && tab != WorkTab::Spec
        {
            self.receipt = Some("请先保存或取消当前内联编辑".into());
            cx.notify();
            return false;
        }
        let Some(b) = &mut self.board else {
            return false;
        };
        b.active_tab = tab;
        b.view_mode = WorkViewMode::Workbench;
        cx.notify();
        true
    }

    /// 切换中栏五层工作面页签，按需懒加载对应面板数据。
    pub(in crate::preview) fn switch_work_tab(
        &mut self,
        tab: WorkTab,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.switch_work_tab_only(tab, cx) {
            return;
        }
        let repo_opt = {
            let Some(b) = &mut self.board else { return };
            let first_repo = b
                .page()
                .and_then(|p| p.document.project.as_ref())
                .filter(|proj| proj.workflow == Workflow::Development && proj.closure.is_none())
                .and_then(|proj| proj.repositories.first())
                .map(|r| r.repo.clone());
            let need_trees = tab == WorkTab::Execution
                && b.changes.is_none()
                && !matches!(b.review, Some(Review::Trees(_)));
            let need_delivery = matches!(tab, WorkTab::Evidence | WorkTab::Delivery)
                && !matches!(b.review, Some(Review::Delivery(_)));
            let already_delivery = matches!(b.review, Some(Review::Delivery(_)));
            if need_trees {
                first_repo.map(|r| (0u8, r))
            } else if need_delivery || already_delivery {
                first_repo.map(|r| (if need_delivery { 1u8 } else { 2u8 }, r))
            } else {
                None
            }
        };
        match repo_opt {
            Some((0, repo)) => {
                if !self.busy() {
                    self.plan_tree(repo, false, None, window, cx);
                }
            }
            Some((1, repo)) => {
                if !self.busy() {
                    self.open_delivery_tab(
                        repo,
                        if tab == WorkTab::Evidence {
                            delivery::DeliveryViewTab::Validation
                        } else {
                            delivery::DeliveryViewTab::Targets
                        },
                        window,
                        cx,
                    );
                }
            }
            Some((2, _)) => {
                if let Some(Review::Delivery(p)) =
                    self.board.as_mut().and_then(|b| b.review.as_mut())
                {
                    p.set_view_tab(if tab == WorkTab::Evidence {
                        delivery::DeliveryViewTab::Validation
                    } else {
                        delivery::DeliveryViewTab::Targets
                    });
                    cx.notify();
                }
            }
            _ => {}
        }
    }

    /// 统一执行由 `DoDChecklist::primary_action` 推导的顶部唯一主动作 CTA。
    pub(in crate::preview) fn run_suggested_action(
        &mut self,
        action: SuggestedAction,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let first_repo = self
            .board
            .as_ref()
            .and_then(Board::page)
            .and_then(|p| p.document.project.as_ref())
            .and_then(|proj| proj.repositories.first())
            .map(|r| r.repo.clone());
        match action {
            SuggestedAction::ReviewPlanDraft | SuggestedAction::ConcludeInvestigation => {
                self.edit_current(w, cx);
            }
            SuggestedAction::InitiateProject => {
                if let (Some(b), Some(profile)) = (&self.board, &self.session.profile)
                    && let Some(wt_req) = b.worktree_req().cloned()
                {
                    let mut draft = Proposal::new(profile.workspace.key);
                    draft.id = wt_req.id;
                    draft.title = wt_req.title;
                    self.edit_proposal(draft, w, cx);
                } else {
                    self.edit_current(w, cx);
                }
            }
            SuggestedAction::CreateWorktree(repo) => {
                if let Some(r) = repo.or(first_repo)
                    && self.switch_work_tab_only(WorkTab::Execution, cx)
                {
                    self.plan_tree(r, false, None, w, cx);
                }
            }
            SuggestedAction::ClaimWorktree(repo) => {
                let wt = self.board.as_ref().and_then(|b| {
                    let id = b.active_req_id()?;
                    let s = b.summary(&id)?;
                    s.worktrees
                        .iter()
                        .find(|wt| wt.repo == repo && !wt.is_managed)
                        .cloned()
                });
                if let Some(w_live) = wt {
                    self.preview_claim_observed_tree(
                        w_live.repo,
                        PathBuf::from(w_live.path),
                        w_live.branch,
                        w,
                        cx,
                    );
                }
            }
            SuggestedAction::ReviewChanges(repo) => {
                if self.switch_work_tab_only(WorkTab::Execution, cx) {
                    self.open_changes(repo, None, None, w, cx);
                }
            }
            SuggestedAction::SubmitForReview => {
                if self.switch_work_tab_only(WorkTab::Evidence, cx)
                    && let Some(r) = first_repo
                {
                    self.open_delivery_tab(r, delivery::DeliveryViewTab::Validation, w, cx);
                }
            }
            SuggestedAction::RunVerification(repo)
            | SuggestedAction::RecordHumanAcceptance(repo) => {
                let target = (!repo.is_empty()).then_some(repo).or(first_repo);
                if self.switch_work_tab_only(WorkTab::Evidence, cx)
                    && let Some(r) = target
                {
                    self.open_delivery_tab(r, delivery::DeliveryViewTab::Validation, w, cx);
                }
            }
            SuggestedAction::CommitAndDeliver(repo) => {
                if self.switch_work_tab_only(WorkTab::Delivery, cx) {
                    self.open_delivery_tab(repo, delivery::DeliveryViewTab::Targets, w, cx);
                }
            }
            SuggestedAction::CleanupWorktree(repo) => {
                let wt = self.board.as_ref().and_then(|b| {
                    let id = b.active_req_id()?;
                    let s = b.summary(&id)?;
                    s.worktrees
                        .iter()
                        .find(|wt| wt.repo == repo && wt.is_idle_zero_diff)
                        .cloned()
                });
                if let Some(w_live) = wt {
                    if w_live.is_managed {
                        if self.switch_work_tab_only(WorkTab::Delivery, cx) {
                            self.open_delivery_tab(
                                w_live.repo,
                                delivery::DeliveryViewTab::Targets,
                                w,
                                cx,
                            );
                        }
                    } else {
                        self.preview_cleanup_observed_tree(
                            w_live.repo,
                            PathBuf::from(w_live.path),
                            w_live.branch,
                            w,
                            cx,
                        );
                    }
                }
            }
            SuggestedAction::ReopenRound => {
                if let Some(r) = first_repo
                    && self.switch_work_tab_only(WorkTab::Execution, cx)
                {
                    self.plan_tree(r, false, None, w, cx);
                }
            }
            SuggestedAction::InspectBlocker => {
                self.switch_work_tab(WorkTab::Evidence, w, cx);
            }
        }
    }

    /// 已有绑定恢复真实需求，无绑定只在点击新建时复用文档根确认窗口。
    pub(in crate::preview) fn read_work(
        &mut self,
        new: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(profile) = &self.session.profile else {
            return;
        };
        if self.editing_work() {
            return;
        }
        let entry = profile.workspace.clone();
        let catalog = self.session.catalog.clone();
        let prof = profile.clone();
        let prev_shelf = self
            .cached_shelf
            .as_ref()
            .filter(|(k, _)| *k == entry.key)
            .map(|(_, s)| s.clone());
        self.watch.in_flight_work_seq = self.watch.received("work");
        self.watch.in_flight_local_work_gen = self.watch.pending_local_work_gen;
        self.run_read(
            Lane::Work,
            "读取需求",
            Some(format!("{}:{new}", entry.key.0)),
            window,
            cx,
            move |db, cancel| match db.inspect_vault(&entry)? {
                VaultStatus::Ready(vault) => load_with_worktrees(
                    vault,
                    new,
                    &db,
                    &catalog,
                    &prof,
                    prev_shelf.as_deref(),
                    &cancel,
                ),
                VaultStatus::Proposed(plan) if new => {
                    Ok(Response::Ask(plan, db.document_settings(entry.key)).outcome())
                }
                VaultStatus::Proposed(_) => Ok(Response::NoVault.outcome()),
            },
        );
    }

    /// 对当前批量勾选的轻量需求一次性写入新状态，跳过受管需求并仅刷新一次文档快照。
    pub(in crate::preview) fn batch_set_work_state(
        &mut self,
        target: &'static str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some((vault, ids)) = self.board.as_ref().map(|b| {
            (
                b.vault().clone(),
                b.selected_ids.iter().cloned().collect::<Vec<_>>(),
            )
        }) else {
            return;
        };
        if ids.is_empty() {
            return;
        }
        let label = gitspace_domain::documents::requirement_state_label(target);
        self.run("批量更新需求状态", None, window, cx, move |_| {
            let (shelf, summary) = vault.batch_set_requirement_state(&ids, target)?;
            let mut parts = vec![format!("已更新 {} 项为「{label}」", summary.updated.len())];
            if !summary.unchanged.is_empty() {
                parts.push(format!("{} 项未变化", summary.unchanged.len()));
            }
            if !summary.skipped_managed.is_empty() {
                parts.push(format!("跳过 {} 项受管需求", summary.skipped_managed.len()));
            }
            if !summary.failed.is_empty() {
                parts.push(format!("失败 {} 项", summary.failed.len()));
            }
            Ok(Response::BatchStateUpdated(Arc::new(shelf), parts.join(" · ")).outcome())
        });
    }

    /// 工作区结果统一还原焦点与列表。成功发布后先清掉旧确认计划再重新取主记录。
    pub(in crate::preview) fn show_work(
        &mut self,
        response: Response,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match response {
            Response::Reopen(plan) => self.confirm_round(*plan, window, cx),
            Response::Prior(page) => self.prior_detail(&page, window, cx),
            Response::NoVault => {
                self.board = None;
                self.board_rev = self.board_rev.wrapping_add(1);
                let seq = std::mem::take(&mut self.watch.in_flight_work_seq);
                if seq > 0 {
                    self.watch.mark_applied_up_to("work", seq);
                }
                let local_gen = std::mem::take(&mut self.watch.in_flight_local_work_gen);
                if local_gen > 0 {
                    self.watch.mark_local_work_applied_up_to(local_gen);
                }
                if self.pending_work_jump.take().is_some() {
                    self.receipt =
                        Some("本区尚未初始化需求文档库，可在需求页新建或初始化。".into());
                }
            }
            Response::Ask(plan, path) => self.ask_vault(plan, path, true, window, cx),
            Response::Loaded(data, new) => {
                let workspace = data.book.workspace;
                if self.session.catalog.active != Some(workspace) {
                    return;
                }
                let mut b = if let Some(mut b) = self
                    .board
                    .take()
                    .filter(|b| b.data.book.workspace == workspace)
                {
                    let prev_wt = std::mem::take(&mut b.data.worktree_reqs);
                    let prev_tpl = std::mem::take(&mut b.data.template_worktrees);
                    let prev_live = std::mem::take(&mut b.data.live_worktrees);
                    let prev_sum = std::mem::take(&mut b.data.summaries);
                    let prev_rec = std::mem::take(&mut b.data.recovery_cache);
                    b.current = b.current.or_else(|| data.book.selected.clone());
                    b.data = data;
                    if !b.data.worktrees_scanned {
                        b.data.worktree_reqs = prev_wt;
                        b.data.template_worktrees = prev_tpl;
                        b.data.live_worktrees = prev_live;
                        if b.data.summaries.is_empty() {
                            b.data.summaries = prev_sum;
                        }
                        if b.data.recovery_cache.is_empty() {
                            b.data.recovery_cache = prev_rec;
                        }
                    }
                    b
                } else {
                    let search = cx.new(|cx| {
                        InputState::new(window, cx).placeholder("搜索编号、标题、标签或仓库…")
                    });
                    let events = cx.subscribe(&search, |view, source, event: &InputEvent, cx| {
                        if let Some(board) = &mut view.board
                            && board.search == source
                            && matches!(event, InputEvent::Change)
                        {
                            board.update(cx);
                            cx.notify();
                        }
                    });
                    let panes = cx.new(|_| ResizableState::default());
                    let sizing = cx.observe(&panes, |_, _, cx| cx.notify());
                    let review_panes = cx.new(|_| ResizableState::default());
                    let review_sizing = cx.observe(&review_panes, |_, _, cx| cx.notify());
                    let init_group_by = match self.ui_state.work_group_by.as_str() {
                        "status" => WorkGroupBy::Status,
                        "repository" => WorkGroupBy::Repository,
                        "flat" => WorkGroupBy::Flat,
                        _ => WorkGroupBy::DirectoryTree,
                    };
                    let init_view_mode = if self.ui_state.work_view_mode == "board" {
                        WorkViewMode::Board
                    } else {
                        WorkViewMode::Workbench
                    };
                    Board {
                        current: data.book.selected.clone(),
                        selected_worktree: None,
                        data,
                        search,
                        _changes: events,
                        scroll: UniformListScrollHandle::new(),
                        panes,
                        list_focus: cx.focus_handle(),
                        _sizing: sizing,
                        review_panes,
                        _review_sizing: review_sizing,
                        review_notes_open: true,
                        query: WorkQuery {
                            group_by: init_group_by,
                            ..WorkQuery::default()
                        },
                        view_mode: init_view_mode,
                        active_tab: WorkTab::Spec,
                        spec_doc_tab: SpecDocTab::Primary,
                        sidebar_collapsed: false,
                        available_tags: vec![],
                        available_repos: vec![],
                        available_years: vec![],
                        entries: vec![],
                        folded_dirs: BTreeSet::new(),
                        tree_rows: vec![],
                        batch_mode: false,
                        selected_ids: BTreeSet::new(),
                        last_selected_id: None,
                        form: None,
                        inline_editor: None,
                        inline_saving: false,
                        show_workspace_meta: false,
                        show_dod_details: false,
                        show_spec_versions: false,
                        spec_diff_pair: None,
                        show_handoff_l2: false,
                        spec_ver_editor: None,
                        expanded_rounds: BTreeSet::new(),
                        review: None,
                        changes: None,
                        delivery_error: None,
                        md_cache: std::cell::RefCell::new(super::documents::DocLru::new(
                            16,
                            4 * 1024 * 1024,
                        )),
                        active_md: std::cell::RefCell::new(None),
                        selected_images: BTreeMap::new(),
                        selected_images_key: None,
                        repo: 0,
                        pick_seq: 0,
                        _pick_save: None,
                    }
                };
                b.update(cx);
                let doc_count = b.data.shelf.library.pages.len();
                let req_count = b.requirement_counts().total_requirements;
                self.shelf_seq = self.shelf_seq.wrapping_add(1);
                self.board_shelf_seq = self.shelf_seq;
                self.cached_shelf = Some((workspace, b.data.shelf.clone()));
                let work_seq = std::mem::take(&mut self.watch.in_flight_work_seq);
                if work_seq > 0 {
                    self.watch.mark_applied_up_to("work", work_seq);
                }
                let local_gen = std::mem::take(&mut self.watch.in_flight_local_work_gen);
                if local_gen > 0 {
                    self.watch.mark_local_work_applied_up_to(local_gen);
                }
                let (triage, drafts, idle, active) = b.projection_counts();
                self.runtime
                    .sync_work_projection(triage, drafts, idle, active);
                self.runtime.publish(runtime::DomainEvent::DocVaultUpdated {
                    doc_count,
                    req_count,
                });
                self.board = Some(b);
                self.board_summary_seq = self.board_summary_seq.wrapping_add(1);
                self.rebind_anchor_watcher_if_docs_changed(window, cx);
                self.board_rev = self.board_rev.wrapping_add(1);
                if new {
                    self.pending_work_triage = false;
                    self.edit_proposal(Proposal::new(workspace), window, cx)
                } else if let Some(jump) = self.pending_work_jump.take() {
                    self.pending_work_triage = false;
                    self.apply_work_jump(jump, window, cx);
                } else if std::mem::take(&mut self.pending_work_triage) {
                    if let Some(b) = &mut self.board {
                        b.view_mode = WorkViewMode::Workbench;
                        b.query.queue = WorkQueueFilter::Triage;
                        b.update(cx);
                    }
                    cx.notify();
                }
            }
            Response::Changed(book, close) => {
                let mut need_refresh = false;
                if let Some(b) = &mut self.board {
                    let changed = b.form.is_some();
                    b.form = None;
                    b.review = None;
                    b.delivery_error = None;
                    b.current = book.selected.clone();
                    b.data.book = book;
                    if changed {
                        b.query.queue = WorkQueueFilter::All;
                        b.query.clear_extra_filters();
                        b.search
                            .update(cx, |input, cx| input.set_value("", window, cx));
                    }
                    b.update(cx);
                    let (triage, drafts, idle, active) = b.projection_counts();
                    self.runtime
                        .sync_work_projection(triage, drafts, idle, active);
                    need_refresh = true;
                }
                if need_refresh {
                    self.refresh_board_summaries_async(cx);
                }
                if close {
                    self.finish_saved_close(true, window, cx)
                } else {
                    self.focus_if_active(window, cx)
                }
            }
            Response::Verify(plan) => self.confirm_jobs(None, *plan, window, cx),
            Response::DeliveryPlan(plan) => self.confirm_delivery(*plan, window, cx),
            Response::DeliveryBlocked(req_id, err, recovery) => {
                if let Some(b) = &mut self.board {
                    b.review = None;
                    b.delivery_error = Some((req_id.clone(), err));
                    if !recovery.is_empty() {
                        b.data.recovery_cache.insert(req_id, recovery);
                    }
                    cx.notify();
                }
                self.focus_if_active(window, cx);
            }
            Response::Delivered(snapshot, panel, message) => {
                let mut need_refresh = false;
                if let Some(b) = &mut self.board {
                    if b.data.book.workspace != snapshot.book.workspace {
                        return;
                    }
                    let prev_wt = std::mem::take(&mut b.data.worktree_reqs);
                    let prev_tpl = std::mem::take(&mut b.data.template_worktrees);
                    let prev_live = std::mem::take(&mut b.data.live_worktrees);
                    let prev_rec = std::mem::take(&mut b.data.recovery_cache);
                    b.data = snapshot;
                    if !b.data.worktrees_scanned {
                        b.data.worktree_reqs = prev_wt;
                        b.data.template_worktrees = prev_tpl;
                        b.data.live_worktrees = prev_live;
                        if b.data.recovery_cache.is_empty() {
                            b.data.recovery_cache = prev_rec;
                        }
                    }
                    b.review = panel.map(Review::Delivery);
                    b.delivery_error = None;
                    b.update(cx);
                    self.shelf_seq = self.shelf_seq.wrapping_add(1);
                    self.board_shelf_seq = self.shelf_seq;
                    let (triage, drafts, idle, active) = b.projection_counts();
                    self.runtime
                        .sync_work_projection(triage, drafts, idle, active);
                    need_refresh = true;
                }
                if need_refresh {
                    self.refresh_board_summaries_async(cx);
                }
                self.receipt = Some(message);
                self.focus_if_active(window, cx)
            }
            Response::BatchStateUpdated(shelf, message) => {
                let mut need_refresh = false;
                if let Some(b) = &mut self.board {
                    let workspace = b.data.book.workspace;
                    b.data.shelf = shelf.clone();
                    b.selected_ids.clear();
                    b.last_selected_id = None;
                    b.batch_mode = false;
                    b.update(cx);
                    let doc_count = shelf.library.pages.len();
                    let req_count = b.requirement_counts().total_requirements;
                    self.shelf_seq = self.shelf_seq.wrapping_add(1);
                    self.board_shelf_seq = self.shelf_seq;
                    self.cached_shelf = Some((workspace, shelf));
                    let (triage, drafts, idle, active) = b.projection_counts();
                    self.runtime
                        .sync_work_projection(triage, drafts, idle, active);
                    self.runtime.publish(runtime::DomainEvent::DocVaultUpdated {
                        doc_count,
                        req_count,
                    });
                    if let Some(d) = &mut self.desk
                        && d.opened.vault.workspace() == workspace
                    {
                        d.opened.shelf = b.data.shelf.clone();
                        self.desk_shelf_seq = self.shelf_seq;
                        d.filter(cx);
                    }
                    need_refresh = true;
                }
                self.board_rev = self.board_rev.wrapping_add(1);
                if need_refresh {
                    self.refresh_board_summaries_async(cx);
                }
                self.receipt = Some(message);
                self.focus_if_active(window, cx)
            }
            Response::Changes(result) => {
                if let Some(b) = &mut self.board {
                    b.changes = Some(changes::Panel::new(*result, window, cx));
                    b.active_tab = WorkTab::Execution;
                }
                self.focus_if_active(window, cx);
            }
            Response::Review(plan) => {
                let mut should_reload_board = false;
                if let Some(b) = &mut self.board {
                    if let Review::Trees(ref panel) = plan {
                        b.active_tab = WorkTab::Execution;
                        b.changes = None;
                        should_reload_board = panel.applied_ok();
                    }
                    if matches!(plan, Review::Delivery(_)) {
                        b.delivery_error = None;
                    }
                    b.review = Some(plan);
                    b.repo = 0;
                }
                if should_reload_board {
                    self.read_work(false, window, cx);
                }
                self.focus_if_active(window, cx);
            }
            Response::Published(id, warning) => {
                self.board = None;
                self.board_rev = self.board_rev.wrapping_add(1);
                self.focus_if_active(window, cx);
                self.read_work(false, window, cx);
                self.flush_pending_refreshes(window, cx);
                let message = warning.map_or_else(
                    || format!("需求 {id} 已保存"),
                    |e| format!("需求 {id} 已保存，草稿列表未更新 · {e}"),
                );
                self.receipt = Some(message);
            }
        }
    }

    /// 仅经过登记的工作区能建立编辑会话。
    pub(in crate::preview) fn edit_proposal(
        &mut self,
        draft: Proposal,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.busy() || self.editing_work() {
            return;
        }
        let (Some(b), Some(profile)) = (&mut self.board, &self.session.profile) else {
            return;
        };
        if draft.workspace != profile.workspace.key {
            return;
        }
        let default_lightweight = b.data.workflow_mode.defaults_to_lightweight()
            && !b.data.workflow_mode.forbids_lightweight();
        match Form::new(draft, profile, default_lightweight, window, cx) {
            Ok(form) => {
                if form.draft.action == Action::Create {
                    form.title.read(cx).focus_handle(cx).focus(window, cx)
                } else if form.draft.action == Action::Conclude {
                    form.body.read(cx).focus_handle(cx).focus(window, cx)
                } else {
                    window.focus(&self.focus, cx)
                }
                b.form = Some(form);
                b.inline_editor = None;
                b.view_mode = WorkViewMode::Workbench;
                self.error = None;
                self.receipt = None;
            }
            Err(e) => self.error = Some(e.to_string()),
        }
        cx.notify();
    }

    /// 对已有主记录只能采用原文或提交有证据的只读结案。
    pub(in crate::preview) fn edit_current(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(b) = &self.board else { return };
        let draft = if let Some(draft) = b.draft() {
            Ok(draft.clone())
        } else if let Some(page) = b.page() {
            if let Some(existing) = b
                .data
                .book
                .drafts
                .values()
                .find(|d| d.action == Action::Adopt && d.id == page.document.key.id)
                .cloned()
            {
                let mut refreshed = existing;
                refreshed.base = Some(page.version.clone());
                Ok(refreshed)
            } else {
                Proposal::from_page(page)
            }
        } else {
            return;
        };
        match draft {
            Ok(draft) => self.edit_proposal(draft, window, cx),
            Err(e) => {
                self.error = Some(e.to_string());
                cx.notify()
            }
        }
    }

    /// 驳回（删除）指定需求的待审 AI/立项草案（保留需求文档本身不变）。
    pub(in crate::preview) fn reject_adopt_draft(
        &mut self,
        token: gitspace_application::review::Uuid,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(b) = &self.board else { return };
        let mut book = b.data.book.clone();
        book.drafts.remove(&token);
        if book.selected == Some(Focus::Draft(token)) {
            book.selected = None;
        }
        self.change_book(book, false, w, cx);
    }

    /// 开启 `需求.md` 正文内联轻编辑。
    pub(in crate::preview) fn start_edit_primary_body(
        &mut self,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(page) = self.board.as_ref().and_then(Board::page).cloned() else {
            return;
        };
        if page.document.project.is_some() && page.document.state.as_deref() == Some("done") {
            self.receipt = Some("已完成受管轮次已冻结，不可直接编辑正文".into());
            cx.notify();
            return;
        }
        let body_text = page.body().to_owned();
        let editor = cx.new(|cx| TextareaState::new(w, cx).rows(14).default_value(body_text));
        editor.read(cx).focus_handle(cx).focus(w, cx);
        if let Some(b) = &mut self.board {
            b.inline_editor = Some(InlineBodyEditor::PrimaryBody { page, editor });
            b.spec_doc_tab = SpecDocTab::Primary;
        }
        cx.notify();
    }

    /// 条件保存内联编辑的 `需求.md` 正文（复用 `save_document` 端口）。
    pub(in crate::preview) fn save_inline_primary_body(
        &mut self,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some((page, body)) = self.board.as_ref().and_then(|b| {
            if b.inline_saving {
                return None;
            }
            match &b.inline_editor {
                Some(InlineBodyEditor::PrimaryBody { page, editor }) => {
                    Some((page.clone(), editor.read(cx).value().to_string()))
                }
                _ => None,
            }
        }) else {
            return;
        };
        let Some(b) = &mut self.board else { return };
        b.inline_saving = true;
        let vault = b.data.vault.clone();
        let expected_ws = page.document.key.workspace;
        self.inline_save_seq = self.inline_save_seq.wrapping_add(1).max(1);
        let save_seq = self.inline_save_seq;
        let changes = DocChanges {
            title: None,
            body: Some(body),
        };
        cx.notify();
        let task = cx.background_spawn(async move { save_document(&vault, page, &changes) });
        cx.spawn_in(w, async move |owner, cx| {
            let res = task.await;
            let _ = cx.update(|w, cx| {
                let _ = owner.update(cx, |v, cx| {
                    if v.workspace_key() != Some(expected_ws) || v.inline_save_seq != save_seq {
                        return;
                    }
                    if let Some(b) = &mut v.board {
                        b.inline_saving = false;
                    }
                    match res {
                        Ok(_) => {
                            if let Some(b) = &mut v.board {
                                b.inline_editor = None;
                            }
                            v.error = None;
                            v.receipt = Some("已保存需求正文".into());
                            v.desk = None;
                            v.read_work(false, w, cx);
                            v.flush_pending_refreshes(w, cx);
                        }
                        Err(SaveError::Conflict(_)) => {
                            v.error = Some("需求文档在外部已变更，请刷新后再保存".into());
                        }
                        Err(SaveError::Refused(e)) => {
                            v.error = Some(format!("保存需求正文失败 · {e}"));
                        }
                    }
                    cx.notify();
                });
            });
        })
        .detach();
    }

    /// 开启 `handoff.md` 五段紧凑表单内联编辑。
    pub(in crate::preview) fn start_edit_handoff(
        &mut self,
        req_id: String,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let existing_opt = self
            .board
            .as_ref()
            .and_then(|b| b.cached_handoff(&req_id).map(str::to_owned));
        let existing = existing_opt.as_deref().unwrap_or("");
        let goal_val = parse_handoff_section(existing, "目标");
        let goal = cx.new(|cx| {
            InputState::new(w, cx)
                .placeholder("当前目标与范围（必填）")
                .default_value(goal_val)
        });
        let mk_area = |section: &str,
                       hint: &'static str,
                       rows: usize,
                       w: &mut Window,
                       cx: &mut Context<Self>| {
            let val = parse_handoff_section(existing, section);
            cx.new(|cx| {
                TextareaState::new(w, cx)
                    .rows(rows)
                    .placeholder(hint)
                    .default_value(val)
            })
        };
        let completed = mk_area("已完成", "每行一条已完成要点", 3, w, cx);
        let decisions = mk_area("关键决策", "每行一条已敲定决策", 2, w, cx);
        let blockers = mk_area("阻塞与风险", "每行一条阻塞或未决风险", 2, w, cx);
        let next_actions = mk_area("下一步", "每行一条可执行动作", 2, w, cx);
        let evidence_refs = mk_area("证据引用", "每行一条文件/提交/测试引用", 2, w, cx);
        goal.read(cx).focus_handle(cx).focus(w, cx);
        if let Some(b) = &mut self.board {
            b.inline_editor = Some(InlineBodyEditor::HandoffForm {
                req_id,
                expected_before: existing_opt,
                goal,
                completed,
                decisions,
                blockers,
                next_actions,
                evidence_refs,
            });
            b.spec_doc_tab = SpecDocTab::Handoff;
        }
        cx.notify();
    }

    /// 覆盖压缩写入五段 `handoff.md`（带乐观冲突保护，硬上限 120 行）。
    pub(in crate::preview) fn save_inline_handoff(
        &mut self,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let split_lines = |raw: String| -> Vec<String> {
            raw.lines()
                .map(|l| l.trim().trim_start_matches("- ").trim().to_owned())
                .filter(|l| !l.is_empty())
                .collect()
        };
        let Some((req_id, expected_before, digest)) = self.board.as_ref().and_then(|b| {
            if b.inline_saving {
                return None;
            }
            match &b.inline_editor {
                Some(InlineBodyEditor::HandoffForm {
                    req_id,
                    expected_before,
                    goal,
                    completed,
                    decisions,
                    blockers,
                    next_actions,
                    evidence_refs,
                }) => Some((
                    req_id.clone(),
                    expected_before.clone(),
                    HandoffDigest {
                        req_id: req_id.clone(),
                        updated_at: String::new(),
                        goal: goal.read(cx).value().trim().to_owned(),
                        completed: split_lines(completed.read(cx).value().to_string()),
                        decisions: split_lines(decisions.read(cx).value().to_string()),
                        blockers_or_risks: split_lines(blockers.read(cx).value().to_string()),
                        next_actions: split_lines(next_actions.read(cx).value().to_string()),
                        evidence_refs: split_lines(evidence_refs.read(cx).value().to_string()),
                    },
                )),
                _ => None,
            }
        }) else {
            return;
        };
        if digest.goal.is_empty() {
            self.error = Some("请填写 Handoff 当前目标与范围".into());
            cx.notify();
            return;
        }
        let Some(b) = &mut self.board else { return };
        let Some(ws_ref) = self.session.profile.as_ref().map(|p| p.workspace.clone()) else {
            return;
        };
        let registry = match self.registry.clone() {
            Ok(r) => r,
            Err(e) => {
                self.error = Some(e);
                cx.notify();
                return;
            }
        };
        b.inline_saving = true;
        let expected_ws = ws_ref.key;
        self.inline_save_seq = self.inline_save_seq.wrapping_add(1).max(1);
        let save_seq = self.inline_save_seq;
        let expected_version = expected_before
            .as_deref()
            .map(|s| gitspace_application::sha256_hex(s.as_bytes()));
        let req_v2 = gitspace_workspace::HandoffCompactV2Request {
            digest,
            expected_version,
            ..Default::default()
        };
        cx.notify();
        let task = cx.background_spawn(async move {
            let saved = registry.compact_requirement_handoff_v2(&ws_ref, &req_id, &req_v2)?;
            let sig_seq = registry
                .emit_refresh_signal_with_paths(
                    ws_ref.key,
                    &["work", "documents"],
                    None,
                    Some("desktop_handoff"),
                    &[],
                )
                .ok()
                .map(|s| s.seq);
            Ok::<_, io::Error>((saved, sig_seq))
        });
        cx.spawn_in(w, async move |owner, cx| {
            let res = task.await;
            let _ = cx.update(|w, cx| {
                let _ = owner.update(cx, |v, cx| {
                    if v.workspace_key() != Some(expected_ws) || v.inline_save_seq != save_seq {
                        return;
                    }
                    if let Some(b) = &mut v.board {
                        b.inline_saving = false;
                    }
                    match res {
                        Ok((_, sig_seq)) => {
                            if let Some(seq) = sig_seq {
                                v.watch.note_self_signal_seq(seq, &["work", "documents"]);
                            }
                            if let Some(b) = &mut v.board {
                                b.inline_editor = None;
                            }
                            v.error = None;
                            v.receipt = Some("已更新滚动 Handoff 摘要与状态锚点".into());
                            v.desk = None;
                            v.read_work(false, w, cx);
                            v.flush_pending_refreshes(w, cx);
                        }
                        Err(e) => {
                            v.error = Some(format!("写入 handoff.md 失败 · {e}"));
                        }
                    }
                    cx.notify();
                });
            });
        })
        .detach();
    }

    /// 从当前工作树变更、有效规则与已否决方案自动预填五段 `handoff.md` 编辑表单。
    pub(in crate::preview) fn prefill_inline_handoff(
        &mut self,
        req_id: String,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(ws_ref) = self.session.profile.as_ref().map(|p| p.workspace.clone()) else {
            return;
        };
        let registry = match self.registry.clone() {
            Ok(r) => r,
            Err(e) => {
                self.error = Some(e);
                cx.notify();
                return;
            }
        };
        let expected_ws = ws_ref.key;
        self.inline_prefill_seq = self.inline_prefill_seq.wrapping_add(1).max(1);
        let prefill_seq = self.inline_prefill_seq;
        let task =
            cx.background_spawn(async move { registry.prefill_handoff_state(&ws_ref, &req_id) });
        cx.spawn_in(w, async move |owner, cx| {
            let res = task.await;
            let _ = cx.update(|w, cx| {
                let _ = owner.update(cx, |v, cx| {
                    if v.workspace_key() != Some(expected_ws) || v.inline_prefill_seq != prefill_seq
                    {
                        return;
                    }
                    match res {
                        Ok(st) => {
                            let existing_opt = v
                                .board
                                .as_ref()
                                .and_then(|b| b.cached_handoff(&st.req_id).map(str::to_owned));
                            let goal_val = if st.goal.is_empty() {
                                existing_opt
                                    .as_deref()
                                    .map(|raw| parse_handoff_section(raw, "目标"))
                                    .unwrap_or_default()
                            } else {
                                st.goal.clone()
                            };
                            let mk = |items: &[String],
                                      hint: &'static str,
                                      rows: usize,
                                      w: &mut Window,
                                      cx: &mut Context<Self>| {
                                let joined = items.join("\n");
                                cx.new(|cx| {
                                    TextareaState::new(w, cx)
                                        .rows(rows)
                                        .placeholder(hint)
                                        .default_value(joined)
                                })
                            };
                            let goal = cx.new(|cx| {
                                InputState::new(w, cx)
                                    .placeholder("当前目标与范围（必填）")
                                    .default_value(goal_val)
                            });
                            let completed = mk(&st.completed, "每行一条已完成要点", 3, w, cx);
                            let decisions = mk(&st.decisions, "每行一条已敲定决策", 2, w, cx);
                            let blockers =
                                mk(&st.blockers_or_risks, "每行一条阻塞或风险", 2, w, cx);
                            let next_actions = mk(&st.next_actions, "每行一条可执行动作", 2, w, cx);
                            let mut refs = st.evidence_refs.clone();
                            for a in &st.repos {
                                if let Some(cr) = a.coding_round {
                                    refs.push(format!("{} 检查点 CP #{cr}", a.repo));
                                }
                            }
                            let evidence_refs = mk(&refs, "每行一条文件/提交/检查点引用", 2, w, cx);
                            if let Some(b) = &mut v.board {
                                b.inline_editor = Some(InlineBodyEditor::HandoffForm {
                                    req_id: st.req_id,
                                    expected_before: existing_opt,
                                    goal,
                                    completed,
                                    decisions,
                                    blockers,
                                    next_actions,
                                    evidence_refs,
                                });
                                b.spec_doc_tab = SpecDocTab::Handoff;
                            }
                            v.receipt = Some("已从当前工作树与有效规则自动预填交接草稿".into());
                        }
                        Err(e) => {
                            v.error = Some(format!("自动预填交接失败 · {e}"));
                        }
                    }
                    cx.notify();
                });
            });
        })
        .detach();
    }

    /// 打开内联「记录需求业务变更」表单（严禁覆写 `原始需求.md`）。
    pub(in crate::preview) fn start_record_spec_version(
        &mut self,
        req_id: String,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let summary = cx.new(|cx| InputState::new(w, cx).placeholder("本版变更概要（必填）"));
        let reason = cx.new(|cx| InputState::new(w, cx).placeholder("变更原因（可选）"));
        let item_summary =
            cx.new(|cx| InputState::new(w, cx).placeholder("具体规则条目内容（可选）"));
        summary.read(cx).focus_handle(cx).focus(w, cx);
        if let Some(b) = &mut self.board {
            b.show_spec_versions = true;
            b.spec_ver_editor = Some(SpecVersionInlineForm {
                req_id,
                summary,
                reason,
                item_summary,
                item_kind: gitspace_domain::spec_versions::ChangeKind::Modified,
            });
        }
        cx.notify();
    }

    /// 保存一条新的需求业务版本记录（不改写 `原始需求.md`）。
    pub(in crate::preview) fn save_record_spec_version(
        &mut self,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(ws_ref) = self.session.profile.as_ref().map(|p| p.workspace.clone()) else {
            return;
        };
        let Some((req_id, summary, reason, item_summary, item_kind)) =
            self.board.as_ref().and_then(|b| {
                let f = b.spec_ver_editor.as_ref()?;
                Some((
                    f.req_id.clone(),
                    f.summary.read(cx).value().trim().to_owned(),
                    f.reason.read(cx).value().trim().to_owned(),
                    f.item_summary.read(cx).value().trim().to_owned(),
                    f.item_kind,
                ))
            })
        else {
            return;
        };
        if summary.is_empty() {
            self.error = Some("请填写需求变更概要".into());
            cx.notify();
            return;
        }
        let status = match item_kind {
            gitspace_domain::spec_versions::ChangeKind::Cancelled => {
                gitspace_domain::spec_versions::RequirementItemStatus::Cancelled
            }
            gitspace_domain::spec_versions::ChangeKind::Superseded => {
                gitspace_domain::spec_versions::RequirementItemStatus::Superseded
            }
            gitspace_domain::spec_versions::ChangeKind::RejectedOption => {
                gitspace_domain::spec_versions::RequirementItemStatus::Rejected
            }
            _ => gitspace_domain::spec_versions::RequirementItemStatus::Active,
        };
        let changes = if item_summary.is_empty() {
            Vec::new()
        } else {
            vec![gitspace_domain::spec_versions::SpecChangeItem {
                item_id: String::new(),
                kind: item_kind,
                status,
                summary: item_summary,
                previous_summary: None,
                reason: reason.clone(),
                impact_repos: Vec::new(),
                impact_acceptance: Vec::new(),
                replaced_item_id: None,
            }]
        };
        let req = gitspace_application::spec_versions::RecordSpecVersionRequest {
            req_id,
            source: gitspace_domain::spec_versions::ChangeSource::Human,
            summary,
            reason,
            coding_round: None,
            changes,
        };
        let registry = match self.registry.clone() {
            Ok(r) => r,
            Err(e) => {
                self.error = Some(e);
                cx.notify();
                return;
            }
        };
        let expected_ws = ws_ref.key;
        self.spec_version_seq = self.spec_version_seq.wrapping_add(1).max(1);
        let spec_seq = self.spec_version_seq;
        let task = cx.background_spawn(async move {
            let rec = registry.record_spec_version(&ws_ref, &req)?;
            let sig_seq = registry
                .emit_refresh_signal_with_paths(
                    ws_ref.key,
                    &["work", "documents"],
                    None,
                    Some("desktop_spec_version"),
                    &[],
                )
                .ok()
                .map(|s| s.seq);
            Ok::<_, io::Error>((rec, sig_seq))
        });
        cx.spawn_in(w, async move |owner, cx| {
            let res = task.await;
            let _ = cx.update(|w, cx| {
                let _ = owner.update(cx, |v, cx| {
                    if v.workspace_key() != Some(expected_ws) || v.spec_version_seq != spec_seq {
                        return;
                    }
                    match res {
                        Ok((rec, sig_seq)) => {
                            if let Some(seq) = sig_seq {
                                v.watch.note_self_signal_seq(seq, &["work", "documents"]);
                            }
                            if let Some(b) = &mut v.board {
                                b.spec_ver_editor = None;
                            }
                            v.error = None;
                            v.receipt = Some(format!("已记录需求业务版本 v{}", rec.spec_version));
                            v.read_work(false, w, cx);
                        }
                        Err(e) => {
                            v.error = Some(format!("记录需求业务版本失败 · {e}"));
                        }
                    }
                    cx.notify();
                });
            });
        })
        .detach();
    }

    /// 保存选择和草稿均采用相同用户数据版本。关窗请求等待回读成功才真正关闭。
    pub(in crate::preview) fn change_book(
        &mut self,
        book: Notebook,
        close: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(b) = &mut self.board else { return };
        b.pick_seq = b.pick_seq.saturating_add(1);
        b._pick_save = None;
        let vault = b.data.vault.clone();
        self.run("保存草稿与位置", None, window, cx, move |_| {
            Ok(Response::Changed(vault.save_notebook(book)?, close).outcome())
        });
    }

    /// 草稿可包含尚未写完的差量，不会在恢复时自动确认。
    pub(in crate::preview) fn save_work_draft(
        &mut self,
        close: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(b) = &self.board else { return };
        let Some(form) = &b.form else {
            if close {
                self.finish_saved_close(true, window, cx);
            }
            return;
        };
        let mut book = b.data.book.clone();
        book.keep(form.capture(cx));
        self.change_book(book, close, window, cx);
    }

    /// 放弃动作只移除该份用户草稿，原始需求和其他草稿不受影响。
    pub(in crate::preview) fn discard_work(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(b) = &self.board else { return };
        let Some(form) = &b.form else { return };
        let mut book = b.data.book.clone();
        book.drafts.remove(&form.draft.token);
        if book.selected == Some(Focus::Draft(form.draft.token)) {
            book.selected = None;
        }
        self.change_book(book, false, window, cx);
    }

    /// 非阻塞切换需求：内存立即响应与重绘，500ms 代际防抖后台静默持久化 `book.selected`。
    pub(in crate::preview) fn pick_work(
        &mut self,
        entry: ItemFocus,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.busy() || self.editing_work() {
            return;
        }
        let Some(b) = &mut self.board else { return };
        let switching = b.active_focus().as_ref() != Some(&entry);
        match entry {
            ItemFocus::Worktree(id) => {
                b.pick_seq = b.pick_seq.saturating_add(1);
                b._pick_save = None;
                b.current = None;
                b.selected_worktree = Some(id);
                b.form = None;
                b.inline_editor = None;
                b.review = None;
                b.changes = None;
                b.delivery_error = None;
                b.active_tab = WorkTab::Spec;
                b.locate();
                cx.notify();
            }
            ItemFocus::Saved(focus) => {
                b.selected_worktree = None;
                b.current = Some(focus.clone());
                if switching {
                    b.form = None;
                    b.inline_editor = None;
                    b.review = None;
                    b.changes = None;
                    b.delivery_error = None;
                    b.active_tab = WorkTab::Spec;
                }
                b.pick_seq = b.pick_seq.saturating_add(1);
                let my_seq = b.pick_seq;
                let vault = b.data.vault.clone();
                let focus_save = focus.clone();
                let ticket = self.ticket;
                let task = cx.spawn_in(window, async move |owner, cx| {
                    cx.background_executor()
                        .timer(Duration::from_millis(500))
                        .await;
                    let book_opt = cx
                        .update(|_, cx| {
                            owner
                                .update(cx, |v, _| {
                                    if v.ticket != ticket || v.busy() {
                                        return None;
                                    }
                                    let b = v.board.as_ref()?;
                                    if b.pick_seq != my_seq {
                                        return None;
                                    }
                                    let mut latest = b.data.book.clone();
                                    latest.selected = Some(focus_save.clone());
                                    Some(latest)
                                })
                                .ok()
                                .flatten()
                        })
                        .ok()
                        .flatten();
                    let Some(book) = book_opt else {
                        return;
                    };
                    let _ = cx.update(|_, cx| {
                        let _ = owner.update(cx, |v, _| {
                            v.watch.note_self_work_draft_write();
                        });
                    });
                    let bg = cx.background_spawn(async move { vault.save_notebook(book) });
                    let saved = bg.await;
                    let _ = cx.update(|_, cx| {
                        let _ = owner.update(cx, |v, _| {
                            if v.ticket == ticket
                                && let Ok(next_book) = saved
                                && let Some(b) = &mut v.board
                                && b.data.book.workspace == next_book.workspace
                            {
                                b.data.book.revision = next_book.revision;
                                b.data.book.selected = next_book.selected;
                            }
                        });
                    });
                });
                b._pick_save = Some(task);
                // 若点选了此前跳过预读的历史 `done` 需求，后台按需懒加载原始需求与交接摘要。
                if let Focus::Page(req_id, _) = &focus
                    && let Some(art) = b.data.artifacts_cache.get(req_id).cloned()
                {
                    let need_orig = art.has_original && !b.data.original_cache.contains_key(req_id);
                    let need_handoff =
                        art.has_handoff && !b.data.handoff_cache.contains_key(req_id);
                    if need_orig || need_handoff {
                        let req_id_bg = req_id.clone();
                        let req_dir_bg = art.req_dir.clone();
                        let req_dir_rel = b
                            .data
                            .shelf
                            .library
                            .pages
                            .get(req_id)
                            .and_then(|p| p.path.parent().map(Path::to_path_buf));
                        let vault_bg = b.data.vault.clone();
                        let bg_load = cx.background_spawn(async move {
                            let orig = if need_orig {
                                Some(
                                    read_original_capped_with_digest(&req_dir_bg)
                                        .and_then(|(p, _)| p),
                                )
                            } else {
                                None
                            };
                            let handoff = if need_handoff {
                                let text = if let Some(rel) = req_dir_rel.as_deref() {
                                    vault_bg
                                        .read_requirement_handoff_at(&req_id_bg, rel)
                                        .ok()
                                        .flatten()
                                } else {
                                    vault_bg.read_requirement_handoff(&req_id_bg).ok().flatten()
                                };
                                Some(text)
                            } else {
                                None
                            };
                            (req_id_bg, orig, handoff)
                        });
                        cx.spawn(async move |owner, cx| {
                            let (rid, orig, handoff) = bg_load.await;
                            let _ = owner.update(cx, |v, cx| {
                                if v.ticket == ticket
                                    && let Some(b) = &mut v.board
                                {
                                    if let Some(o) = orig {
                                        b.data.original_cache.insert(rid.clone(), o);
                                    }
                                    if let Some(h) = handoff {
                                        b.data.handoff_cache.insert(rid, h);
                                    }
                                    cx.notify();
                                }
                            });
                        })
                        .detach();
                    }
                }
                b.locate();
                cx.notify();
            }
        }
    }

    /// 键盘优先导航：忽略带修饰键的组合键；按可见 `tree_rows` 顺序上下移动。
    pub(in crate::preview) fn navigate_work(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let mods = event.keystroke.modifiers;
        if mods.platform || mods.control || mods.alt {
            return;
        }
        let key = event.keystroke.key.as_str();
        if self
            .board
            .as_ref()
            .is_some_and(|b| b.active_tab == WorkTab::Execution)
            && self.change_panel().is_some()
            && !self.busy()
            && !window.has_active_dialog(cx)
        {
            return self.navigate_changes(key, window, cx);
        }
        if self.busy() || self.editing_work() || window.has_active_dialog(cx) {
            return;
        }
        match key {
            "1" => return self.switch_work_tab(WorkTab::Spec, window, cx),
            "2" => return self.switch_work_tab(WorkTab::Execution, window, cx),
            "3" => return self.switch_work_tab(WorkTab::Evidence, window, cx),
            "4" => return self.switch_work_tab(WorkTab::Delivery, window, cx),
            "5" => return self.switch_work_tab(WorkTab::Rounds, window, cx),
            "n" => return self.trigger_new_requirement(window, cx),
            _ => {}
        }
        let Some(b) = &self.board else { return };
        let visible_indices: Vec<usize> = b
            .tree_rows
            .iter()
            .filter_map(|r| match r {
                WorkTreeRow::Item { entry_idx, .. } => Some(*entry_idx),
                WorkTreeRow::Dir { .. } => None,
            })
            .collect();
        let cur = b.active_focus();
        let Some(pos) = visible_indices.iter().position(|idx| {
            b.entries
                .get(*idx)
                .is_some_and(|r| Some(&r.focus) == cur.as_ref())
        }) else {
            return;
        };
        let next = match key {
            "up" | "k" => pos.saturating_sub(1),
            "down" | "j" => pos + 1,
            "enter" => return self.edit_current(window, cx),
            _ => return,
        };
        if let Some(&entry_idx) = visible_indices.get(next)
            && let Some(entry) = b.entries.get(entry_idx)
        {
            self.pick_work(entry.focus.clone(), window, cx)
        }
    }

    /// 按轻量跟踪模式直接创建需求文档（不写入受管立项收据，后续可随时按工作量升级）。
    pub(in crate::preview) fn create_lightweight_work(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.busy() {
            return;
        }
        let Some(b) = &self.board else { return };
        let Some(form) = &b.form else { return };
        let draft = form.capture(cx);
        let raw_id = draft.id.trim().to_owned();
        let raw_title = draft.title.trim().to_owned();
        let raw_slug = draft.slug.trim().to_owned();
        let tags = draft.tags.clone();
        let raw_body = draft.body.clone();
        if raw_title.is_empty() {
            self.error = Some("请填写需求标题".into());
            cx.notify();
            return;
        }
        if raw_body.trim().is_empty() {
            self.error = Some("请填写原始诉求正文".into());
            cx.notify();
            return;
        }
        let vault = b.data.vault.clone();
        let draft_token = draft.token;
        let expected_catalog = self.session.catalog.clone();
        let Some(ws_key) = self.workspace_key() else {
            return;
        };
        self.run("创建轻量需求", None, window, cx, move |db| {
            let live_catalog = db.load()?;
            if !live_catalog.same_workspace_entry(&expected_catalog, ws_key) {
                return Err(io::Error::other(
                    "当前工作区登记或仓库列表已变化，请先重新核对登记（已保留当前输入）",
                ));
            }
            let shelf = vault.refresh(None, false)?;
            let inputs = gitspace_application::policy::PolicyStore::inputs(
                &db,
                ws_key,
                gitspace_application::policy::Source::Active,
            )?;
            let (wf_mode, wf_origin) = inputs
                .active
                .effective_workflow_mode(Some(&inputs.global))
                .map_err(io::Error::other)?;
            if wf_mode.forbids_lightweight() {
                return Err(io::Error::other(format!(
                    "当前生效策略（来源：{wf_origin}）为严格模式，禁止创建轻量需求"
                )));
            }
            let effective = inputs
                .active
                .resolve_with_global(
                    Some(&inputs.global),
                    ".",
                    None,
                    &gitspace_domain::discovery::Evidence::default(),
                    gitspace_domain::policy::DEFAULT_PROJECT_CEILING,
                )
                .map_err(io::Error::other)?;
            let (style, max_chars) =
                gitspace_domain::trees::slug_policy(&effective).map_err(io::Error::other)?;
            let explicit_slug = (!raw_slug.is_empty()).then_some(raw_slug.as_str());
            let slug =
                if style != gitspace_domain::trees::SlugStyle::DocSlug || explicit_slug.is_some() {
                    Some(
                        gitspace_domain::trees::resolve_slug(
                            explicit_slug,
                            None,
                            Some(&raw_title),
                            style,
                            max_chars,
                        )
                        .map_err(io::Error::other)?,
                    )
                } else {
                    None
                };
            let layout = vault.layout().clone();
            let id = if !raw_id.is_empty() {
                raw_id
            } else {
                next_lightweight_req_id(&shelf.library, &layout)
            };
            if shelf.library.pages.contains_key(&id) {
                return Err(io::Error::other(format!(
                    "需求编号 {id} 已存在，请更换编号或直接编辑原需求"
                )));
            }
            let body = ensure_lightweight_h1(&raw_title, &raw_body);
            let doc_draft = gitspace_domain::documents::Draft {
                id: id.clone(),
                kind: Kind::Requirement,
                title: raw_title,
                slug,
                tags,
                body,
            };
            gitspace_application::documents::create_document(&vault, &doc_draft).map_err(|e| {
                match e {
                    SaveError::Refused(err) => err,
                    SaveError::Conflict(_) => io::Error::other("文档已存在或并发冲突，请刷新核对"),
                }
            })?;
            let warning = vault
                .notebook()
                .and_then(|mut fresh_book| {
                    fresh_book.drafts.remove(&draft_token);
                    fresh_book.selected = Some(Focus::Page(id.clone(), 1));
                    vault.save_notebook(fresh_book)
                })
                .err()
                .map(|e| e.to_string());
            let sig = db.emit_refresh_signal_with_paths(
                ws_key,
                &["work", "documents"],
                None,
                Some("create_lightweight"),
                &[],
            );
            Ok(Response::Published(id, warning)
                .outcome()
                .with_signal(sig, &["work", "documents"]))
        });
    }

    /// 真实重扫与需求级策略预览。自动读取最新目录，无关工作区变化不误阻断当前需求立项。
    pub(in crate::preview) fn review_work(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(b) = &self.board else { return };
        let vault = b.data.vault.clone();
        let page = b.page().cloned();
        let draft = b.form.as_ref().map(|f| f.capture(cx));
        let expected_catalog = self.session.catalog.clone();
        let Some(ws_key) = self.workspace_key() else {
            return;
        };
        self.run("核对需求和仓库", None, window, cx, move |db| {
            let live_catalog = db.load()?;
            if !live_catalog.same_workspace_entry(&expected_catalog, ws_key) {
                return Err(io::Error::other(
                    "当前工作区登记或仓库列表已变化，请先重新核对登记（已保留当前草稿）",
                ));
            }
            let reader = LocalWorkspace::new(db.clone(), live_catalog.clone());
            let shelf = vault.refresh(None, false)?;
            let review = if let Some(draft) = draft {
                Review::Decide(Box::new(prepare_work(
                    &db,
                    &reader,
                    &vault,
                    &live_catalog,
                    &shelf.library,
                    draft,
                )?))
            } else {
                let page = page.ok_or_else(|| io::Error::other("请选择需求"))?;
                if !shelf
                    .library
                    .find(&page.document.key)
                    .is_some_and(|p| p.version == page.version)
                    || !vault.approved(&page)?
                {
                    return Err(io::Error::other("需求原文已变化或无确认记录，请重新核对"));
                }
                let work = page
                    .document
                    .project
                    .as_ref()
                    .ok_or_else(|| io::Error::other("请先立项"))?;
                Review::Inspect(Box::new(project_policy(&db, &reader, &live_catalog, work)?))
            };
            Ok(Response::Review(review).outcome())
        });
    }

    /// 打开「追加分工仓」弹窗：仅展示当前已登记但尚未纳入该受管研发需求分工的仓库。
    pub(super) fn open_append_repo_dialog(
        &mut self,
        req_id: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        use gpui_kit::component::{checkbox::Checkbox, input::Input};
        if self.busy() {
            return;
        }
        let (Some(b), Some(profile)) = (self.board.as_ref(), self.session.profile.as_ref()) else {
            return;
        };
        let Some(page) = b.data.shelf.library.pages.get(&req_id).cloned() else {
            return;
        };
        let Some(proj) = page.document.project.as_ref() else {
            self.error = Some("当前需求尚未正式立项，无法追加分工仓。".into());
            cx.notify();
            return;
        };
        if proj.workflow != Workflow::Development
            || proj.closure.is_some()
            || !b.data.approved.contains(&req_id)
            || page.document.state.as_deref() == Some("done")
        {
            self.error = Some("仅未完成的已核准受管研发需求支持追加分工仓。".into());
            cx.notify();
            return;
        }
        let existing_set: BTreeSet<&str> =
            proj.repositories.iter().map(|r| r.repo.as_str()).collect();
        let candidates: Vec<String> = profile
            .repositories
            .iter()
            .map(|co| co.relative_path.display().to_string())
            .filter(|rel| !existing_set.contains(rel.as_str()))
            .collect();
        if candidates.is_empty() {
            self.receipt = Some("工作区全部已登记仓库均已在当前需求分工内。".into());
            cx.notify();
            return;
        }
        let existing_count = proj.repositories.len();
        let title = page.document.title.clone();
        let init_selected: BTreeSet<String> = if candidates.len() == 1 {
            candidates.iter().cloned().collect()
        } else {
            BTreeSet::new()
        };
        let selected_state = cx.new(|_| init_selected);
        let item_in = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(format!("可选分工说明，留空默认「{title} · <仓名> 实现」"))
        });
        let ticket = self.ticket;
        let owner = cx.weak_entity();
        window.open_alert_dialog(cx, move |dialog, _, cx| {
            let selected = selected_state.read(cx).clone();
            let mut list = v_flex().w_full().gap_1p5();
            for (idx, rel) in candidates.iter().enumerate() {
                let checked = selected.contains(rel);
                let repo_toggle = rel.clone();
                let sel_cb = selected_state.clone();
                list = list.child(
                    Checkbox::new(("append-repo-opt", idx))
                        .small()
                        .checked(checked)
                        .label(rel.clone())
                        .on_change(move |on: &bool, _, cx| {
                            sel_cb.update(cx, |set, cx| {
                                if *on {
                                    set.insert(repo_toggle.clone());
                                } else {
                                    set.remove(&repo_toggle);
                                }
                                cx.notify();
                            });
                        }),
                );
            }
            let body = v_flex()
                .w_full()
                .gap_2p5()
                .child(shell::dialog_kv_card(
                    &[
                        ("需求编号", req_id.clone()),
                        ("已有分工仓", format!("{existing_count} 个")),
                        ("可追加候选", format!("{} 个", candidates.len())),
                    ],
                    false,
                    cx,
                ))
                .child(shell::dialog_scroll_card(
                    "append-repo-list",
                    px(180.),
                    list,
                    cx,
                ))
                .child(Input::new(&item_in).small())
                .child(shell::dialog_notice(
                    "info",
                    "仅追加所选仓库到当前需求分工，不移除或改写既有分工、工作树台账与正文；确认后可在多仓工作树矩阵按需建树。",
                    shell::Tone::Neutral,
                    cx,
                ));
            let o_ok = owner.clone();
            let id_ok = req_id.clone();
            let sel_ok = selected_state.clone();
            let item_ok = item_in.clone();
            let confirm_empty = selected.is_empty();
            dialog
                .width(px(500.))
                .title("追加分工仓")
                .child(body)
                .footer(
                    DialogFooter::new()
                        .child(
                            Button::new("append-repo-cancel")
                                .small()
                                .label("取消")
                                .on_click(|_, w, cx| w.close_dialog(cx)),
                        )
                        .child(
                            Button::new("append-repo-confirm")
                                .small()
                                .primary()
                                .disabled(confirm_empty)
                                .label("预览并核对")
                                .on_click(move |_, w, cx| {
                                    let chosen: Vec<String> =
                                        sel_ok.read(cx).iter().cloned().collect();
                                    if chosen.is_empty() {
                                        return;
                                    }
                                    let desc = item_ok.read(cx).value().trim().to_owned();
                                    w.close_dialog(cx);
                                    let _ = o_ok.update(cx, |v, cx| {
                                        if v.ticket != ticket {
                                            return;
                                        }
                                        v.prepare_append_repositories_ui(
                                            id_ok.clone(),
                                            chosen,
                                            desc,
                                            w,
                                            cx,
                                        );
                                    });
                                }),
                        ),
                )
        });
    }

    /// 第一阶段：后台只读生成追加分工仓预览计划与全责任仓生效策略核对结果，再弹出确认框供用户复核。
    fn prepare_append_repositories_ui(
        &mut self,
        req_id: String,
        selected_repos: Vec<String>,
        item_desc: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.busy() {
            return;
        }
        let Some(b) = &self.board else { return };
        let Ok(db) = self.workspace_db() else { return };
        let vault = b.data.vault.clone();
        let expected_catalog = self.session.catalog.clone();
        let Some(ws_key) = self.workspace_key() else {
            return;
        };
        let ticket = self.ticket;
        let req_id_bg = req_id.clone();
        let task = cx.background_spawn(async move {
            let live_catalog = db.load()?;
            if !live_catalog.same_workspace_entry(&expected_catalog, ws_key) {
                return Err(io::Error::other(
                    "当前工作区登记或仓库列表已变化，请刷新后重试",
                ));
            }
            let entry = live_catalog.find(ws_key)?;
            let profile = db.read(entry)?;
            let reader = LocalWorkspace::new(db.clone(), live_catalog.clone());
            let shelf = vault.refresh(None, false)?;
            let title = shelf
                .library
                .pages
                .get(&req_id_bg)
                .map(|p| p.document.title.clone())
                .ok_or_else(|| io::Error::other(format!("未找到需求 {req_id_bg}")))?;
            let mut added = Vec::with_capacity(selected_repos.len());
            for repo_rel in &selected_repos {
                let co = profile
                    .repositories
                    .iter()
                    .find(|c| c.relative_path.display().to_string() == *repo_rel)
                    .ok_or_else(|| io::Error::other(format!("仓库 {repo_rel} 不在当前登记内")))?;
                let item = if item_desc.is_empty() {
                    format!("{title} · {repo_rel} 实现")
                } else {
                    item_desc.clone()
                };
                added.push(Assignment {
                    repo: repo_rel.clone(),
                    checkout: gitspace_application::policy::Fingerprint::of(co)?.0,
                    item,
                    overrides: gitspace_domain::discovery::Layer::new(),
                });
            }
            prepare_append_repositories(
                &db,
                &reader,
                &vault,
                &live_catalog,
                &shelf.library,
                &req_id_bg,
                added,
                ProjectApproval::Human,
            )
        });
        cx.spawn_in(window, async move |owner, cx| {
            let res = task.await;
            let _ = cx.update(|w, cx| {
                let _ = owner.update(cx, |v, cx| {
                    if v.ticket != ticket
                        || v.workspace_key() != Some(ws_key)
                        || v.busy()
                        || w.has_active_dialog(cx)
                    {
                        return;
                    }
                    match res {
                        Ok(plan) => v.open_append_repo_preview_dialog(req_id, plan, w, cx),
                        Err(e) => {
                            v.error = Some(format!("预览追加分工仓失败 · {e}"));
                            cx.notify();
                        }
                    }
                });
            });
        })
        .detach();
    }

    /// 展示追加分工仓的策略核对与冲突摘要；仅无冲突时允许消费预览计划落盘。
    fn open_append_repo_preview_dialog(
        &mut self,
        req_id: String,
        plan: gitspace_application::work::AppendReposPlan,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let allowed = plan.allowed();
        let added_repos: Vec<String> = plan.added().iter().map(|a| a.repo.clone()).collect();
        let repo_rows: Vec<(String, Option<String>)> = plan
            .policy()
            .repositories()
            .iter()
            .map(|r| {
                let name = r.checkout.relative_path.display().to_string();
                let conflicts: Vec<String> = r
                    .proposed
                    .fields
                    .iter()
                    .filter_map(|(k, f)| f.conflict.as_deref().map(|msg| format!("{k}: {msg}")))
                    .collect();
                let conflict = (!conflicts.is_empty()).then(|| conflicts.join("；"));
                (name, conflict)
            })
            .collect();
        let total_repos = repo_rows.len();
        let added_count = added_repos.len();
        let plan_slot = cx.new(|_| Some(plan));
        let ticket = self.ticket;
        let owner = cx.weak_entity();
        window.open_alert_dialog(cx, move |dialog, _, cx| {
            let mut list = v_flex().w_full().gap_1p5();
            for (name, conflict) in &repo_rows {
                let is_added = added_repos.iter().any(|r| r == name);
                let label = if is_added {
                    format!("{name}（拟追加）")
                } else {
                    name.clone()
                };
                let badge = if conflict.is_some() {
                    shell::badge("策略冲突", shell::Tone::Danger, cx)
                } else {
                    shell::badge("核验通过", shell::Tone::Success, cx)
                };
                let mut item = v_flex()
                    .w_full()
                    .gap_0p5()
                    .child(
                        h_flex()
                            .w_full()
                            .items_center()
                            .justify_between()
                            .gap_2()
                            .child(div().text_xs().child(label))
                            .child(badge),
                    );
                if let Some(msg) = conflict {
                    item = item.child(
                        div()
                            .text_xs()
                            .text_color(cx.theme().danger)
                            .child(msg.clone()),
                    );
                }
                list = list.child(item);
            }
            let notice = if allowed {
                shell::dialog_notice(
                    "check",
                    "全部责任仓策略核验通过。确认后将消费本预览计划原子追加分工并写入人工决策收据。",
                    shell::Tone::Neutral,
                    cx,
                )
            } else {
                shell::dialog_notice(
                    "alert-triangle",
                    "存在策略冲突，已阻止追加分工仓。请先修正策略配置后重新预览。",
                    shell::Tone::Danger,
                    cx,
                )
            };
            let body = v_flex()
                .w_full()
                .gap_2p5()
                .child(shell::dialog_kv_card(
                    &[
                        ("需求编号", req_id.clone()),
                        ("拟追加仓", format!("{added_count} 个")),
                        ("追加后责任仓", format!("{total_repos} 个")),
                        (
                            "策略核验",
                            if allowed {
                                "通过".to_owned()
                            } else {
                                "存在冲突".to_owned()
                            },
                        ),
                    ],
                    !allowed,
                    cx,
                ))
                .child(shell::dialog_scroll_card(
                    "append-repo-preview-list",
                    px(190.),
                    list,
                    cx,
                ))
                .child(notice);
            let o_ok = owner.clone();
            let slot_ok = plan_slot.clone();
            dialog
                .width(px(520.))
                .title("核对追加分工仓计划")
                .child(body)
                .footer(
                    DialogFooter::new()
                        .child(
                            Button::new("append-repo-preview-cancel")
                                .small()
                                .label("取消")
                                .on_click(|_, w, cx| w.close_dialog(cx)),
                        )
                        .child(
                            Button::new("append-repo-preview-confirm")
                                .small()
                                .primary()
                                .disabled(!allowed)
                                .label("确认追加分工仓")
                                .on_click(move |_, w, cx| {
                                    let taken = slot_ok.update(cx, |s, _| s.take());
                                    w.close_dialog(cx);
                                    let Some(plan) = taken else {
                                        return;
                                    };
                                    let _ = o_ok.update(cx, |v, cx| {
                                        if v.ticket != ticket {
                                            return;
                                        }
                                        v.confirm_append_repositories_ui(plan, w, cx);
                                    });
                                }),
                        ),
                )
        });
    }

    /// 第二阶段：仅消费经用户复核的预览计划，原子追加新分工仓并写入人工决策收据。
    fn confirm_append_repositories_ui(
        &mut self,
        plan: gitspace_application::work::AppendReposPlan,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.busy() {
            return;
        }
        let Some(b) = &self.board else { return };
        let vault = b.data.vault.clone();
        let expected_catalog = self.session.catalog.clone();
        let Some(ws_key) = self.workspace_key() else {
            return;
        };
        self.run("追加分工仓", None, window, cx, move |db| {
            let live_catalog = db.load()?;
            if !live_catalog.same_workspace_entry(&expected_catalog, ws_key) {
                return Err(io::Error::other(
                    "当前工作区登记或仓库列表已变化，请刷新后重试",
                ));
            }
            let reader = LocalWorkspace::new(db.clone(), live_catalog.clone());
            let shelf = vault.refresh(None, false)?;
            let saved = confirm_append_repositories(
                &db,
                &reader,
                &vault,
                &live_catalog,
                &shelf.library,
                plan,
                ProjectApproval::Human,
            )
            .map_err(|e| match e {
                SaveError::Refused(e) => e,
                SaveError::Conflict(_) => {
                    io::Error::other("磁盘原文已变化，未修改分工，请刷新后重试")
                }
            })?;
            let id = saved.document.key.id.clone();
            let sig = db.emit_refresh_signal_with_paths(
                ws_key,
                &["work", "documents"],
                None,
                Some("append_repositories"),
                &[],
            );
            Ok(Response::Published(id, None)
                .outcome()
                .with_signal(sig, &["work", "documents"]))
        });
    }

    /// 只有确认按钮可以消费预览。主记录已写入后重新读取最新草稿本再移除已消费令牌，防止覆盖并发草案。
    pub(in crate::preview) fn publish_work(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy() {
            return;
        }
        let Some(b) = &mut self.board else { return };
        let Some(Review::Decide(plan)) = b.review.take() else {
            return;
        };
        let vault = b.data.vault.clone();
        let expected_catalog = self.session.catalog.clone();
        let Some(ws_key) = self.workspace_key() else {
            return;
        };
        self.run("复核并保存需求", None, window, cx, move |db| {
            let live_catalog = db.load()?;
            if !live_catalog.same_workspace_entry(&expected_catalog, ws_key) {
                return Err(io::Error::other(
                    "当前工作区登记或仓库列表已变化，请先重新核对登记（已保留当前草稿）",
                ));
            }
            let reader = LocalWorkspace::new(db.clone(), live_catalog.clone());
            let shelf = vault.refresh(None, false)?;
            let token = plan.draft().token;
            let page = confirm_work(&db, &reader, &vault, &live_catalog, &shelf.library, *plan)
                .map_err(|e| match e {
                    SaveError::Refused(e) => e,
                    SaveError::Conflict(_) => {
                        io::Error::other("磁盘原文已变化，保留草稿，请核对后重新预览")
                    }
                })?;
            let id = page.document.key.id.clone();
            let warning = vault
                .notebook()
                .and_then(|mut fresh_book| {
                    fresh_book.drafts.remove(&token);
                    fresh_book.selected = Some(Focus::Page(
                        id.clone(),
                        page.document.round.unwrap_or_default(),
                    ));
                    vault.save_notebook(fresh_book)
                })
                .err()
                .map(|e| e.to_string());
            let sig = db.emit_refresh_signal_with_paths(
                ws_key,
                &["work", "documents"],
                None,
                Some("confirm_work"),
                &[],
            );
            Ok(Response::Published(id, warning)
                .outcome()
                .with_signal(sig, &["work", "documents"]))
        });
    }

    /// 在生效策略已关闭强制人工审核时，显式按当前策略对历史待审草案执行受管自动立项。
    pub(in crate::preview) fn auto_approve_pending_draft(
        &mut self,
        req_id: String,
        token: gitspace_application::review::Uuid,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.busy() {
            return;
        }
        let Some(b) = &self.board else { return };
        let vault = b.data.vault.clone();
        let expected_catalog = self.session.catalog.clone();
        let Some(ws_key) = self.workspace_key() else {
            return;
        };
        self.run("按当前策略自动立项", None, window, cx, move |db| {
            let (require_manual, source) = db.effective_manual_project_approval(ws_key)?;
            if require_manual {
                return Err(io::Error::other(format!(
                    "当前生效策略（来源：{source}）已启用强制人工审核，请点击「审核立项草案」人工确认"
                )));
            }
            let live_catalog = db.load()?;
            if !live_catalog.same_workspace_entry(&expected_catalog, ws_key) {
                return Err(io::Error::other(
                    "当前工作区登记或仓库列表已变化，请先重新核对登记（已保留草案）",
                ));
            }
            let reader = LocalWorkspace::new(db.clone(), live_catalog.clone());
            let shelf = vault.refresh(None, false)?;
            let page = shelf
                .library
                .pages
                .get(&req_id)
                .ok_or_else(|| io::Error::other(format!("未找到需求 {req_id}")))?
                .clone();
            let draft = vault
                .notebook()?
                .drafts
                .get(&token)
                .cloned()
                .ok_or_else(|| io::Error::other("待审草案已不存在，请刷新列表"))?;
            if draft.id != req_id || draft.action != Action::Adopt {
                return Err(io::Error::other("待审草案与目标需求不匹配，已拒绝自动立项"));
            }
            if draft.workflow == Workflow::Development && draft.tasks.is_empty() {
                return Err(io::Error::other("研发草案缺少仓库分工，请先补充分工"));
            }
            if draft.base.as_ref().is_some_and(|b| b != &page.version) {
                return Err(io::Error::other(
                    "需求原文自草案生成后已发生变化，请点击「审核立项草案」人工复核",
                ));
            }
            let plan = prepare_work_with_approval(
                &db,
                &reader,
                &vault,
                &live_catalog,
                &shelf.library,
                draft,
                ProjectApproval::AutoPolicy,
            )?;
            let saved = confirm_work_with_approval(
                &db,
                &reader,
                &vault,
                &live_catalog,
                &shelf.library,
                plan,
                ProjectApproval::AutoPolicy,
            )
            .map_err(|e| match e {
                SaveError::Refused(e) => e,
                SaveError::Conflict(_) => {
                    io::Error::other("磁盘原文已变化，已保留草案，请刷新后重试")
                }
            })?;
            let id = saved.document.key.id.clone();
            let warning = vault
                .notebook()
                .and_then(|mut fresh_book| {
                    fresh_book
                        .drafts
                        .retain(|_, d| !(d.action == Action::Adopt && d.id == id));
                    fresh_book.selected = Some(Focus::Page(
                        id.clone(),
                        saved.document.round.unwrap_or_default(),
                    ));
                    vault.save_notebook(fresh_book)
                })
                .err()
                .map(|e| e.to_string());
            let sig = db.emit_refresh_signal_with_paths(
                ws_key,
                &["work", "documents"],
                None,
                Some("auto_approve_draft"),
                &[],
            );
            Ok(Response::Published(id, warning)
                .outcome()
                .with_signal(sig, &["work", "documents"]))
        });
    }

    /// 预览并显式确认将历史 `new + managed + 就绪工作树` 异常需求推进至「进行中」（复用 `Event::Start`）。
    pub(in crate::preview) fn preview_and_start_managed_req(
        &mut self,
        req_id: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.busy() {
            return;
        }
        let Some(page) = self
            .board
            .as_ref()
            .and_then(|b| b.data.shelf.library.pages.get(&req_id).cloned())
        else {
            return;
        };
        let Ok(db) = self.workspace_db() else { return };
        let expected_catalog = self.session.catalog.clone();
        let owner = cx.weak_entity();
        let doc_key = page.document.key.clone();
        let expected_ws = doc_key.workspace;
        let expected_ver = page.version.clone();
        let ticket = self.ticket;
        let title = page.document.title.clone();
        let catalog_for_bg = expected_catalog.clone();
        let task = cx.background_spawn(async move {
            let live_catalog = db.load()?;
            if !live_catalog.same_workspace_entry(&catalog_for_bg, expected_ws) {
                return Err(io::Error::other("工作区登记已变化，请刷新后重试"));
            }
            let port = LocalWorkspace::new(db, live_catalog);
            port.preview_managed_start(&page)
        });
        cx.spawn_in(window, async move |_, cx| {
            let res = task.await;
            let _ = cx.update(|w, cx| {
                let _ = owner.update(cx, |v, cx| {
                    if v.workspace_key() != Some(expected_ws) || v.ticket != ticket {
                        return;
                    }
                    match res {
                        Ok(preview) if preview.already_active => {
                            v.receipt = Some(format!("需求 {req_id} 已处于进行中，无需重复操作"));
                            v.read_work(false, w, cx);
                        }
                        Ok(preview) if !preview.can_start => {
                            v.error = Some(format!(
                                "暂不满足进入进行中条件 · {}",
                                preview
                                    .reason
                                    .unwrap_or_else(|| "请先创建并绑定受管工作树".into())
                            ));
                            cx.notify();
                        }
                        Ok(preview) => {
                            let ready_list = preview.managed_ready_repos.join("、");
                            let view = cx.weak_entity();
                            let key_run = doc_key.clone();
                            let req_id_dlg = req_id.clone();
                            let title_dlg = title.clone();
                            let exp_ver_dlg = expected_ver.clone();
                            let exp_cat_dlg = expected_catalog.clone();
                            w.open_alert_dialog(cx, move |dialog, _, cx| {
                                let view_ok = view.clone();
                                let key_ok = key_run.clone();
                                let id_ok = req_id_dlg.clone();
                                let exp_ver_ok = exp_ver_dlg.clone();
                                let exp_cat_ok = exp_cat_dlg.clone();
                                let content = v_flex()
                                    .gap_2()
                                    .child(
                                        div()
                                            .text_sm()
                                            .font_weight(FontWeight::MEDIUM)
                                            .child(format!("{req_id_dlg} · {title_dlg}")),
                                    )
                                    .child(
                                        div()
                                            .text_xs()
                                            .text_color(cx.theme().foreground)
                                            .child("状态变更：新建（new）→ 进行中（active）"),
                                    )
                                    .child(
                                        div()
                                            .text_xs()
                                            .text_color(cx.theme().muted_foreground)
                                            .child(format!("已核验就绪的受管工作树：{ready_list}")),
                                    )
                                    .child(
                                        div()
                                            .text_xs()
                                            .text_color(cx.theme().muted_foreground)
                                            .child("复用正式交付事件 Event::Start 写入受管审定记录，不修改代码、不创建额外工作树。"),
                                    );
                                dialog
                                    .width(px(460.))
                                    .title("确认同步进入进行中")
                                    .child(content)
                                    .footer(
                                        DialogFooter::new()
                                            .child(
                                                Button::new("cancel-start-managed")
                                                    .small()
                                                    .label("取消")
                                                    .on_click(|_, w, cx| w.close_dialog(cx)),
                                            )
                                            .child(
                                                Button::new("confirm-start-managed")
                                                    .small()
                                                    .primary()
                                                    .label("确认进入进行中")
                                                    .on_click(move |_, w, cx| {
                                                        w.close_dialog(cx);
                                                        let _ = view_ok.update(cx, |this, cx| {
                                                            if this.workspace_key() != Some(expected_ws)
                                                                || this.ticket != ticket
                                                            {
                                                                return;
                                                            }
                                                            let k = key_ok.clone();
                                                            let rid = id_ok.clone();
                                                            let ver = exp_ver_ok.clone();
                                                            let cat = exp_cat_ok.clone();
                                                            this.run(
                                                                "同步进入进行中",
                                                                None,
                                                                w,
                                                                cx,
                                                                move |db| {
                                                                    let live = db.load()?;
                                                                    if !live.same_workspace_entry(
                                                                        &cat,
                                                                        k.workspace,
                                                                    ) {
                                                                        return Err(io::Error::other(
                                                                            "工作区登记已变化，请刷新后重新预览",
                                                                        ));
                                                                    }
                                                                    let entry = live.find(k.workspace)?;
                                                                    if let Ok(VaultStatus::Ready(v)) =
                                                                        db.inspect_vault(entry)
                                                                        && let Ok(shelf) =
                                                                            v.refresh(None, false)
                                                                        && shelf
                                                                            .library
                                                                            .find(&k)
                                                                            .is_none_or(|p| {
                                                                                p.version != ver
                                                                            })
                                                                    {
                                                                        return Err(io::Error::other(
                                                                            "需求原文在预览后已变化，请刷新后重新确认",
                                                                        ));
                                                                    }
                                                                    let port = LocalWorkspace::new(
                                                                        db.clone(),
                                                                        live,
                                                                    );
                                                                    let (_, _) = port
                                                                        .start_managed_implementation(
                                                                            k.clone(),
                                                                        )?;
                                                                    let sig = db
                                                                        .emit_refresh_signal_with_paths(
                                                                            k.workspace,
                                                                            &["work", "documents"],
                                                                            None,
                                                                            Some("requirement_start"),
                                                                            &[],
                                                                        );
                                                                    Ok(Response::Published(rid, None)
                                                                        .outcome()
                                                                        .with_signal(
                                                                            sig,
                                                                            &["work", "documents"],
                                                                        ))
                                                                },
                                                            );
                                                        });
                                                    }),
                                            ),
                                    )
                            });
                        }
                        Err(e) => {
                            v.error = Some(format!("预览进入进行中失败 · {e}"));
                            cx.notify();
                        }
                    }
                });
            });
        })
        .detach();
    }

    /// 确认更新轻量需求状态（受管项目需求直接跳往「交付与清理」流程；标为 `done` 时带工作树安全软护栏）。
    pub(in crate::preview) fn confirm_change_req_state(
        &mut self,
        req_id: String,
        next_state: &'static str,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(b) = &self.board else {
            self.receipt = Some("本区尚未加载需求文档库，请先刷新需求".into());
            cx.notify();
            return;
        };
        let Some(page) = b.pages().find(|p| p.document.key.id == req_id).cloned() else {
            self.receipt = Some(format!("未在文档库中找到需求 {req_id}"));
            cx.notify();
            return;
        };
        if page.document.project.is_some() {
            self.jump_to_work(
                WorkJump {
                    req_id: Some(req_id),
                    repo: None,
                    kind: WorkJumpKind::Delivery,
                },
                w,
                cx,
            );
            return;
        }
        let vault = b.vault().clone();
        let title = page.document.title.clone();
        let prev_state = page.document.state.clone().unwrap_or_else(|| "new".into());
        let prev_label = requirement_state_label(&prev_state).to_owned();
        let state_label = requirement_state_label(next_state).to_owned();
        let live_wts: Vec<(String, String, Option<String>)> = b
            .summary(&req_id)
            .map(|s| {
                s.worktrees
                    .iter()
                    .map(|wt| {
                        let flag = if wt.is_idle_zero_diff {
                            Some("零改动闲置".to_owned())
                        } else if wt.dirty_count > 0 || wt.untracked_count > 0 {
                            Some(format!(
                                "脏 {} · 未跟踪 {}",
                                wt.dirty_count, wt.untracked_count
                            ))
                        } else if wt.ahead > 0 {
                            Some(format!("领先 {} 提交", wt.ahead))
                        } else {
                            None
                        };
                        (wt.repo.clone(), wt.branch.clone(), flag)
                    })
                    .collect()
            })
            .filter(|v: &Vec<_>| !v.is_empty())
            .unwrap_or_else(|| {
                b.data
                    .worktree_reqs
                    .get(&req_id)
                    .map(|r| {
                        r.worktrees
                            .iter()
                            .map(|wt| (wt.repo.clone(), wt.branch.clone(), None))
                            .collect()
                    })
                    .unwrap_or_default()
            });
        let warn_done = next_state == "done" && !live_wts.is_empty();
        let ticket = self.ticket;
        let owner = cx.weak_entity();
        w.open_alert_dialog(cx, move |dialog, _, cx| {
            let o_go = owner.clone();
            let o_clean = owner.clone();
            let o_adopt = owner.clone();
            let v_copy = vault.clone();
            let p_copy = page.clone();
            let id_copy = req_id.clone();
            let id_clean = req_id.clone();
            let id_adopt = req_id.clone();
            let mut body = v_flex().w_full().gap_2p5().child(shell::dialog_kv_card(
                &[
                    ("需求编号", req_id.clone()),
                    ("需求标题", title.clone()),
                    ("状态变更", format!("{prev_label}  →  {state_label}")),
                ],
                false,
                cx,
            ));
            if warn_done {
                let mut wt_list = v_flex().w_full().gap_1();
                for (wi, (repo, branch, flag)) in live_wts.iter().enumerate() {
                    wt_list = wt_list.child(
                        h_flex()
                            .w_full()
                            .gap_2()
                            .items_center()
                            .when(wi > 0, |r| {
                                r.pt_1()
                                    .border_t_1()
                                    .border_color(cx.theme().border.opacity(0.4))
                            })
                            .child(shell::badge(repo.clone(), shell::Tone::Warning, cx))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .text_xs()
                                    .font_family(cx.theme().mono_font_family.clone())
                                    .child(branch.clone()),
                            )
                            .when_some(flag.as_ref(), |r, lbl| {
                                r.child(shell::badge(
                                    lbl.clone(),
                                    if lbl.starts_with("脏") {
                                        shell::Tone::Danger
                                    } else {
                                        shell::Tone::Neutral
                                    },
                                    cx,
                                ))
                            }),
                    );
                }
                body = body
                    .child(shell::dialog_notice(
                        "triangle-alert",
                        format!(
                            "检测到该需求仍挂载 {} 棵活跃工作树。轻量标记已完成不会自动删除工作树或检查未提交改动/未合入提交，请先核实清理或升级为受管交付。",
                            live_wts.len()
                        ),
                        shell::Tone::Warning,
                        cx,
                    ))
                    .child(shell::dialog_scroll_card(
                        "chg-req-wts",
                        px(140.),
                        wt_list,
                        cx,
                    ));
            }
            let mut footer = DialogFooter::new().child(
                Button::new("chg-req-cancel")
                    .small()
                    .label("取消")
                    .on_click(|_, w, cx| w.close_dialog(cx)),
            );
            if warn_done {
                footer = footer
                    .child(
                        Button::new("chg-req-clean")
                            .small()
                            .outline()
                            .label("先去查看工作树")
                            .on_click(move |_, w, cx| {
                                w.close_dialog(cx);
                                let _ = o_clean.update(cx, |v, cx| {
                                    if v.ticket != ticket {
                                        return;
                                    }
                                    v.jump_to_work(
                                        WorkJump {
                                            req_id: Some(id_clean.clone()),
                                            repo: None,
                                            kind: WorkJumpKind::View,
                                        },
                                        w,
                                        cx,
                                    );
                                });
                            }),
                    )
                    .child(
                        Button::new("chg-req-adopt")
                            .small()
                            .outline()
                            .label("升级受管交付")
                            .on_click(move |_, w, cx| {
                                w.close_dialog(cx);
                                let _ = o_adopt.update(cx, |v, cx| {
                                    if v.ticket != ticket {
                                        return;
                                    }
                                    v.jump_to_work(
                                        WorkJump {
                                            req_id: Some(id_adopt.clone()),
                                            repo: None,
                                            kind: WorkJumpKind::View,
                                        },
                                        w,
                                        cx,
                                    );
                                    v.edit_current(w, cx);
                                });
                            }),
                    );
            }
            footer = footer.child(
                Button::new("chg-req-confirm")
                    .small()
                    .primary()
                    .label(if warn_done {
                        "已知晓，仅更新轻量状态"
                    } else {
                        "确认标记"
                    })
                    .on_click(move |_, w, cx| {
                        w.close_dialog(cx);
                        let vault = v_copy.clone();
                        let page = p_copy.clone();
                        let id_done = id_copy.clone();
                        let _ = o_go.update(cx, |v, cx| {
                            if v.ticket == ticket {
                                v.apply_req_state_update(
                                    vault, page, id_done, next_state, ticket, w, cx,
                                );
                            }
                        });
                    }),
            );
            dialog
                .width(px(if warn_done { 620. } else { 520. }))
                .title(if warn_done {
                    "风险确认：仍有关联活跃工作树"
                } else {
                    "确认更新需求状态"
                })
                .description("将通过受控文档写入协议仅更新 frontmatter 中的 state 字段。")
                .child(body)
                .footer(footer)
        });
    }

    /// 在后台线程执行轻量需求状态更新并在原会话上下文内回写提示。
    #[allow(clippy::too_many_arguments)]
    pub(in crate::preview) fn apply_req_state_update(
        &mut self,
        vault: LocalVault,
        page: Arc<Page>,
        id_done: String,
        next_state: &'static str,
        ticket: u64,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let task = cx.background_spawn(async move {
            gitspace_application::documents::set_requirement_state(&vault, page, next_state)
        });
        cx.spawn_in(w, async move |owner, cx| {
            let res = task.await;
            let _ = cx.update(|w, cx| {
                let _ = owner.update(cx, |v, cx| {
                    if v.ticket != ticket {
                        return;
                    }
                    match res {
                        Ok(_) => {
                            let label = requirement_state_label(next_state);
                            v.error = None;
                            v.receipt = Some(format!("已将需求 {id_done} 状态更新为 {label}"));
                            v.desk = None;
                            v.read_work(false, w, cx);
                        }
                        Err(SaveError::Conflict(_)) => {
                            v.error = Some(format!("需求 {id_done} 在外部已变更，请刷新后重试"));
                        }
                        Err(SaveError::Refused(e)) => {
                            v.error = Some(format!("更新需求状态失败 · {e}"));
                        }
                    }
                    cx.notify();
                });
            });
        })
        .detach();
    }

    /// 异步预热当前选中需求的 `需求.md`、`handoff.md`、`原始需求.md` 图片引用与 `assets/` 缩略图。
    pub(in crate::preview) fn ensure_work_images(
        &mut self,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let dark = cx.theme().is_dark();
        let Some(b) = &mut self.board else { return };
        let Some(Focus::Page(id, _)) = b.current.clone() else {
            b.selected_images.clear();
            b.selected_images_key = None;
            return;
        };
        let Some(page) = b.data.shelf.library.pages.get(&id).cloned() else {
            return;
        };
        let art = b.cached_artifacts(&id).cloned();
        let art_len = art.as_ref().map_or(0, |a| a.assets.len());
        let handoff = b.cached_handoff(&id).map(str::to_owned);
        let original = b.cached_original(&id).map(str::to_owned);
        let sig = format!(
            "{}:{art_len}:{}:{}",
            page.version.0,
            handoff.is_some(),
            original.is_some()
        );
        let key = (id.clone(), sig);
        if b.selected_images_key.as_ref() == Some(&key) {
            return;
        }
        let mut refs: Vec<(PathBuf, String)> = Vec::new();
        let spec_md = b.compiled_markdown(&format!("work-md-{id}"), page.body(), dark);
        for r in spec_md.image_refs() {
            refs.push((page.path.clone(), r));
        }
        if let Some(parent) = page.path.parent() {
            if let Some(ref raw) = handoff {
                let h_path = parent.join("handoff.md");
                let h_md = b.compiled_markdown(&format!("work-handoff-{id}"), raw, dark);
                for r in h_md.image_refs() {
                    refs.push((h_path.clone(), r));
                }
            }
            if let Some(ref raw) = original {
                let o_path = parent.join("原始需求.md");
                let o_md = b.compiled_markdown(&format!("work-orig-{id}"), raw, dark);
                for r in o_md.image_refs() {
                    refs.push((o_path.clone(), r));
                }
            }
        }
        let assets: Vec<(String, PathBuf)> = art
            .map(|a| {
                a.assets
                    .into_iter()
                    .map(|name| {
                        let full = a.req_dir.join("assets").join(&name);
                        (format!("assets/{name}"), full)
                    })
                    .collect()
            })
            .unwrap_or_default();
        b.selected_images_key = Some(key.clone());
        b.selected_images.clear();
        let vault = b.data.vault.clone();
        let expected_ws = vault.workspace();
        let task = cx.background_spawn(async move {
            let mut map = BTreeMap::new();
            for (doc_path, raw_rel) in refs {
                if let Some(abs) = vault.resolve_local_image(&doc_path, &raw_rel) {
                    let display = crate::preview::image_support::prepare_display_image_path(&abs);
                    map.insert(raw_rel, display);
                }
            }
            for (asset_key, full) in assets {
                if let std::collections::btree_map::Entry::Vacant(e) = map.entry(asset_key)
                    && full.symlink_metadata().is_ok_and(|m| m.is_file())
                {
                    let display = crate::preview::image_support::prepare_display_image_path(&full);
                    e.insert(display);
                }
            }
            map
        });
        cx.spawn_in(w, async move |owner, cx| {
            let map = task.await;
            let _ = cx.update(|_, cx| {
                let _ = owner.update(cx, |v, cx| {
                    if v.workspace_key() != Some(expected_ws) {
                        return;
                    }
                    if let Some(b) = &mut v.board
                        && b.selected_images_key.as_ref() == Some(&key)
                    {
                        b.selected_images = map;
                        cx.notify();
                    }
                });
            });
        })
        .detach();
    }
}

/// 委派应用层 `count_requirements`，保证桌面端、概览、底栏与 MCP 统计口径完全唯一。
pub(in crate::preview) fn compute_requirement_counts(
    pages: &BTreeMap<String, Arc<Page>>,
    drafts: &BTreeMap<gitspace_application::review::Uuid, Proposal>,
    summaries: &BTreeMap<String, RequirementSummary>,
    worktree_reqs: &BTreeMap<String, DiscoveredReq>,
) -> RequirementCounts {
    let wt_counts: BTreeMap<String, usize> = summaries
        .iter()
        .filter(|(_, s)| !s.worktrees.is_empty())
        .map(|(id, s)| (id.clone(), s.worktrees.len()))
        .collect();
    let wt_only_ids: BTreeSet<String> = worktree_reqs.keys().cloned().collect();
    gitspace_application::work::count_requirements(pages, drafts, &wt_counts, &wt_only_ids)
}

/// 按当前文档库前缀与 UTC+8 当日日期扫描递增生成下一个轻量需求 ID（如 `REQ-20261229-003`）。
fn next_lightweight_req_id(
    library: &gitspace_application::documents::Library,
    layout: &gitspace_domain::documents::Layout,
) -> String {
    let prefix = if layout.id_prefix.trim().is_empty() {
        "REQ"
    } else {
        layout.id_prefix.trim()
    };
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs()) as i64
        + 8 * 3600;
    let z = secs.div_euclid(86_400) + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = y + i64::from(m <= 2);
    let head = format!("{prefix}-{year:04}{m:02}{d:02}-");
    let max_seq = library
        .pages
        .keys()
        .filter_map(|id| id.strip_prefix(&head))
        .filter_map(|tail| tail.parse::<u32>().ok())
        .max()
        .unwrap_or(0);
    format!("{head}{:03}", max_seq + 1)
}

/// 若正文代码块外不含一级标题，则在顶部补齐 `# {title}` 并保证末尾换行。
fn ensure_lightweight_h1(title: &str, body: &str) -> String {
    let mut in_fence = false;
    let has_h1 = body.lines().any(|line| {
        let trimmed = line.trim_start();
        if trimmed.starts_with("```") || trimmed.starts_with("~~~") {
            in_fence = !in_fence;
            return false;
        }
        !in_fence && trimmed.starts_with("# ")
    });
    if has_h1 {
        if body.ends_with('\n') {
            body.to_owned()
        } else {
            format!("{body}\n")
        }
    } else {
        format!("# {}\n\n{}\n", title.trim(), body.trim_end())
    }
}
