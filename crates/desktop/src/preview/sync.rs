//! 工作区目录同步、标签休眠裁剪、全局策略刷新、锚点监听与领域事件投射。

use super::*;

impl WorkspacePreview {
    /// 当另一个标签页完成登记或重登记时同步只读目录清单，保持本标签自己的活动投影不变。
    pub(super) fn sync_catalog(&mut self, catalog: Catalog) {
        self.global_catalog = catalog.clone();
        if let Some(key) = self.workspace_key() {
            if let Ok(scoped) = catalog.scoped(key) {
                self.session.catalog = scoped;
            }
        } else {
            self.session.catalog = catalog;
        }
    }

    /// 若本标签处于后台超过 `max_idle`，回收可重建的重缓存（保留草稿、页签与滚动位置）。
    pub(super) fn trim_inactive_caches_if_stale(&mut self, max_idle: std::time::Duration) {
        if self.tab_active {
            return;
        }
        let stale = self
            .inactive_since
            .is_some_and(|since| since.elapsed() >= max_idle);
        if !stale {
            return;
        }
        self.git_cache.clear_all();
        if let Some(p) = &mut self.git {
            p.trim_inactive_tabs();
        }
        if let Some(d) = &mut self.desk {
            d.trim_render_caches();
        }
        // 避免重复回收；下次重新切回并再次切出时重新计时。
        self.inactive_since = None;
    }

    /// 更新本标签是否当前可见；恢复可见时还原焦点并刷新壳层状态。
    pub(super) fn set_tab_active(
        &mut self,
        active: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.tab_active == active {
            if active {
                window.focus(&self.focus, cx);
            }
            return;
        }
        self.tab_active = active;
        if active {
            self.inactive_since = None;
            window.focus(&self.focus, cx);
            // 若此前休眠释放了 DocumentWatch，恢复标签时在后台重新挂载并复位事件水位。
            if let Some(vault) = self
                .desk
                .as_ref()
                .filter(|d| d.opened.watcher.is_none())
                .map(|d| d.opened.vault.clone())
            {
                let ticket = self.ticket;
                let task = cx.background_spawn(async move { vault.watch().ok() });
                cx.spawn_in(window, async move |owner, cx| {
                    let watcher = task.await;
                    let _ = cx.update(|w, cx| {
                        let _ = owner.update(cx, |v, cx| {
                            if v.ticket == ticket
                                && v.tab_active
                                && let Some(d) = &mut v.desk
                                && d.opened.watcher.is_none()
                            {
                                d.opened.watcher = watcher.map(Arc::new);
                                v.watch.last_doc_watch_seq =
                                    d.opened.watcher.as_ref().map_or(0, |wt| wt.event_seq());
                                v.rebind_anchor_watcher_if_docs_changed(w, cx);
                            }
                        });
                    });
                })
                .detach();
            }
            self.ensure_anchor_watcher(window, cx);
            let _ = self.ingest_external_refresh_signal(cx);
            self.flush_pending_refreshes(window, cx);
            if self.active_view == PrimaryView::Git
                && let Some(page) = &mut self.git
            {
                let show_sign =
                    git::diff::DiffMarkerStyle::from_key(&self.ui_state.git_diff_marker_style)
                        .show_sign();
                let syntax_on = self.ui_state.git_syntax_highlight;
                let tab_width = self.app_prefs.git.default_tab_width.clamp(2, 8);
                page.reflow(show_sign, syntax_on, tab_width, window, cx);
            }
        } else {
            self.inactive_since = Some(std::time::Instant::now());
            // 休眠标签页释放全部文件监听与轮询任务，避免后台空转占用 FSEvents 句柄。
            self.watch.watcher = None;
            self.watch.task = None;
            self.watch.starting = false;
            self.watch.start_gen = self.watch.start_gen.wrapping_add(1);
            if let Some(d) = &mut self.desk {
                d.opened.watcher = None;
            }
        }
        cx.notify();
    }

    /// 计算当前应当监听的文档根路径（当 `DocumentWatch` 已启用递归监听时返回 `None` 避免重复挂载）。
    fn desired_docs_root(&self) -> Option<PathBuf> {
        if self
            .desk
            .as_ref()
            .is_some_and(|d| d.opened.watcher.is_some())
        {
            return None;
        }
        let ws_root = &self.session.profile.as_ref()?.workspace.root.path;
        self.desk
            .as_ref()
            .map(documents::Desk::vault_root)
            .or_else(|| {
                self.board
                    .as_ref()
                    .map(|b| b.vault_root_path().to_path_buf())
            })
            .or_else(|| {
                let k = ws_root.join("knowledge");
                k.is_dir().then_some(k)
            })
    }

    /// 文档库首次打开或变更根路径后重绑递归 `.md` 安全网监听器。
    pub(super) fn rebind_anchor_watcher_if_docs_changed(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.tab_active || self.onboarding {
            return;
        }
        let want = self.desired_docs_root();
        if want != self.watch.watched_docs_root {
            self.watch.watcher = None;
            self.watch.task = None;
            self.watch.starting = false;
            self.watch.start_gen = self.watch.start_gen.wrapping_add(1);
            self.ensure_anchor_watcher(window, cx);
        }
    }

    /// 从磁盘重新同步全局策略与当前工作区生效审批状态（供跨标签页广播与 `policy-head.json` 监听复用）。
    pub(super) fn sync_global_policy_from_disk(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (Some(key), Ok(db)) = (self.workspace_key(), self.workspace_db()) else {
            return;
        };
        self.global_sync_seq = self.global_sync_seq.wrapping_add(1);
        let sync_seq = self.global_sync_seq;
        let ticket = self.ticket;
        let task = cx.background_spawn(async move {
            let wf_mode_pair = match db.effective_workflow_mode(key) {
                Ok(pair) => pair,
                Err(e) => (
                    gitspace_domain::policy::WorkflowMode::Standard,
                    format!("策略异常（已收紧为标准模式）：{e}"),
                ),
            };
            let approval_pair = match db.effective_manual_project_approval(key) {
                Ok(pair) => pair,
                Err(e) => (true, format!("策略异常（已保护）：{e}")),
            };
            let cmd_policy_pair = match db.effective_ops_command_policy(key, ".") {
                Ok(pair) => pair,
                Err(e) => (
                    gitspace_domain::jobs::CommandPolicy::Strict,
                    format!("策略异常：{e}"),
                ),
            };
            let cmd_act_pair = match db.effective_ops_require_command_activation(key) {
                Ok(pair) => pair,
                Err(e) => (true, format!("策略异常（已保护）：{e}")),
            };
            let global_res = db.load_global_policy_layer_with_fingerprint();
            (
                wf_mode_pair,
                approval_pair,
                cmd_policy_pair,
                cmd_act_pair,
                global_res,
            )
        });
        cx.spawn_in(window, async move |owner, cx| {
            let (wf_mode_pair, approval_pair, cmd_policy_pair, cmd_act_pair, global_res) =
                task.await;
            let _ = cx.update(|window, cx| {
                let _ = owner.update(cx, |v, cx| {
                    if v.workspace_key() != Some(key)
                        || v.ticket != ticket
                        || v.global_sync_seq != sync_seq
                    {
                        return;
                    }
                    if let Some(b) = &mut v.board {
                        b.set_workflow_mode(wf_mode_pair.0, wf_mode_pair.1.clone());
                        b.set_approval_policy(approval_pair.0, approval_pair.1.clone());
                    }
                    let had_settings = v.settings.is_some();
                    if let Some(s) = &mut v.settings {
                        if settings::global_dirty_count(s) == 0 {
                            match global_res {
                                Ok((layer, fp)) => {
                                    s.global_policy_baseline = layer.clone();
                                    s.global_policy = layer;
                                    s.global_policy_fp = Some(fp);
                                    s.global_policy_error = None;
                                }
                                Err(e) => {
                                    s.global_policy_error = Some(e.to_string());
                                }
                            }
                        } else {
                            s.notice = Some((
                                "全局默认策略已在外部或另一标签更新；已保留当前未保存草稿，请核对后再保存或撤销"
                                    .into(),
                                true,
                            ));
                        }
                        s.effective_workflow_mode = wf_mode_pair;
                        s.effective_manual_approval = approval_pair;
                        s.effective_ops_command_policy = cmd_policy_pair;
                        s.effective_ops_require_activation = cmd_act_pair;
                    }
                    if had_settings {
                        v.refresh_settings_preview(window, cx);
                    }
                    cx.notify();
                });
            });
        })
        .detach();
    }

    /// 为当前可见工作区在后台异步启动高信号非递归锚点监听与 500ms 防抖轮询。
    pub(super) fn ensure_anchor_watcher(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.tab_active || self.onboarding {
            return;
        }
        let Some(profile) = &self.session.profile else {
            return;
        };
        if (self.watch.watcher.is_some() && self.watch.task.is_some()) || self.watch.starting {
            return;
        }
        let expected_ws = profile.workspace.key;
        let ws_root = &profile.workspace.root.path;
        let repos: Vec<(String, PathBuf)> = profile
            .repositories
            .iter()
            .map(|co| {
                (
                    co.relative_path.display().to_string(),
                    ws_root.join(&co.relative_path),
                )
            })
            .collect();
        let docs_root = self.desired_docs_root();
        let cfg_dir = ws_root.join(".gitspace");
        let db_opt = self.workspace_db().ok();
        let ws_key = self.workspace_key();
        self.watch.starting = true;
        self.watch.start_gen = self.watch.start_gen.wrapping_add(1);
        let start_gen = self.watch.start_gen;
        let task = cx.spawn_in(window, async move |this, cx| {
            let docs_bg = docs_root.clone();
            let started = cx
                .background_executor()
                .spawn(async move {
                    let cfg_opt = cfg_dir.is_dir().then_some(cfg_dir.as_path());
                    let signal_dir = db_opt
                        .zip(ws_key)
                        .and_then(|(db, k)| db.workspace_data_dir(k).ok());
                    gitspace_workspace::WorkspaceAnchorWatcher::start(
                        &repos,
                        docs_bg.as_deref(),
                        cfg_opt,
                        signal_dir.as_deref(),
                    )
                })
                .await;
            let bound = cx
                .update(|_, cx| {
                    this.update(cx, |v, _| {
                        if v.watch.start_gen != start_gen {
                            return false;
                        }
                        v.watch.starting = false;
                        if !v.tab_active || v.onboarding || v.workspace_key() != Some(expected_ws) {
                            return false;
                        }
                        match started {
                            Ok(w) => {
                                v.watch.watched_docs_root = docs_root;
                                v.watch.watcher = Some(w);
                                true
                            }
                            Err(_) => false,
                        }
                    })
                    .unwrap_or(false)
                })
                .unwrap_or(false);
            if !bound {
                return;
            }
            loop {
                cx.background_executor()
                    .timer(std::time::Duration::from_millis(500))
                    .await;
                let cont = cx
                    .update(|window, cx| {
                        this.update(cx, |v, cx| {
                            if !v.tab_active || v.watch.start_gen != start_gen {
                                if v.watch.start_gen == start_gen {
                                    v.watch.watcher = None;
                                }
                                return false;
                            }
                            // 始终先摄入防抖信号再判断是否繁忙/弹窗/编辑，绝不丢弃事件。
                            if let Some(signals) = v.watch.watcher.as_ref().and_then(|wt| {
                                wt.take_debounced(std::time::Duration::from_millis(250))
                            }) {
                                if signals.refresh_signaled {
                                    let _ = v.ingest_external_refresh_signal(cx);
                                }
                                if signals.work_meta_changed && !v.watch.is_self_work_draft_write()
                                {
                                    v.watch.mark_local_work_dirty();
                                }
                                if signals.policy_changed {
                                    v.watch.pending_config = true;
                                    v.sync_global_policy_from_disk(window, cx);
                                }
                                for rel in signals.git_repos {
                                    if !v.watch.is_self_git_write(&rel) {
                                        v.watch.pending_git_repos.insert(rel);
                                    }
                                }
                                for rel in signals.git_index_repos {
                                    if !v.watch.is_self_git_write(&rel) {
                                        v.watch.pending_git_index_repos.insert(rel);
                                    }
                                }
                                if signals.docs_changed && !v.watch.is_self_doc_write() {
                                    v.watch.pending_doc_watch = true;
                                }
                                if signals.config_changed {
                                    v.watch.pending_config = true;
                                }
                            }
                            // 统一消费 DocumentWatch 增量事件水位，避免与独立轮询循环重复扫描。
                            if let Some(seq) = v
                                .desk
                                .as_ref()
                                .and_then(|d| d.opened.watcher.as_ref())
                                .map(|w| w.event_seq())
                                && seq > v.watch.last_doc_watch_seq
                            {
                                v.watch.last_doc_watch_seq = seq;
                                v.watch.pending_doc_watch = true;
                            }
                            v.flush_pending_refreshes(window, cx);
                            true
                        })
                        .unwrap_or(false)
                    })
                    .unwrap_or(false);
                if !cont {
                    break;
                }
            }
        });
        self.watch.task = Some(task);
    }

    /// 仅摄入外部工具（如 MCP）写入的 `refresh-signal.json` 至待刷新状态，不提前标记为已应用。
    pub(super) fn ingest_external_refresh_signal(&mut self, cx: &mut Context<Self>) -> bool {
        let (Ok(db), Some(ws_key)) = (self.workspace_db(), self.workspace_key()) else {
            return false;
        };
        let Ok(Some(sig)) = db.load_refresh_signal(ws_key) else {
            return false;
        };
        let prev_seq = self.watch.last_signal_seq;
        if sig.seq <= prev_seq {
            return false;
        }
        let mut new_paths: Vec<String> = if !sig.recent_paths.is_empty() {
            sig.recent_paths
                .iter()
                .filter(|ev| ev.seq > prev_seq)
                .map(|ev| ev.path.clone())
                .collect()
        } else {
            sig.paths.clone()
        };
        new_paths.sort();
        new_paths.dedup();

        let mut touches_docs = false;
        if !sig.scope_seqs.is_empty() {
            for (scope, &seq) in &sig.scope_seqs {
                if seq <= prev_seq {
                    continue;
                }
                if scope == "all" {
                    for s in WorkspaceWatchState::SCOPES {
                        self.watch.bump_received(s, seq);
                    }
                    touches_docs = true;
                } else if WorkspaceWatchState::SCOPES.contains(&scope.as_str()) {
                    self.watch.bump_received(scope, seq);
                    if scope == "documents" {
                        touches_docs = true;
                    }
                    if scope == "git" {
                        self.watch.pending_git_repo_hint = sig.repo.clone();
                    }
                }
            }
        } else {
            for scope in &sig.scopes {
                if scope == "all" {
                    for s in WorkspaceWatchState::SCOPES {
                        self.watch.bump_received(s, sig.seq);
                    }
                    touches_docs = true;
                } else if WorkspaceWatchState::SCOPES.contains(&scope.as_str()) {
                    self.watch.bump_received(scope, sig.seq);
                    if scope == "documents" {
                        touches_docs = true;
                    }
                    if scope == "git" {
                        self.watch.pending_git_repo_hint = sig.repo.clone();
                    }
                }
            }
        }
        if touches_docs
            && !new_paths.is_empty()
            && let Some(desk) = &mut self.desk
            && desk.flag_disk_changed_for_paths(&new_paths)
        {
            cx.notify();
        }
        self.watch.last_signal_seq = sig.seq;
        true
    }

    /// 补偿调度尚未应用的刷新范围；繁忙、弹窗或处于对应编辑态时保留待处理状态，失败按退避节奏重试。
    pub(super) fn flush_pending_refreshes(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.tab_active || self.onboarding || self.busy() || window.has_active_dialog(cx) {
            return;
        }
        let doc_watch = self.watch.pending_doc_watch;
        let mut doc_watch_handled_work = true;
        let mut doc_watch_handled_docs = true;

        if self.watch.pending_work() {
            if self.editing_work() || !self.watch.can_retry_now("work") {
                doc_watch_handled_work = false;
            } else if self.board.is_some() || self.active_view == PrimaryView::Overview {
                self.read_work(false, window, cx);
            } else {
                doc_watch_handled_work = false;
            }
        }

        if self.watch.pending("documents") || doc_watch {
            if self.has_active_doc_editor() || !self.watch.can_retry_now("documents") {
                doc_watch_handled_docs = false;
            } else if self.desk.is_some() {
                let has_incremental_watcher = self
                    .desk
                    .as_ref()
                    .is_some_and(|d| d.opened.watcher.is_some());
                // 有增量监听时优先增量刷新，仅无监听器时才退回全量扫库。
                let full = !has_incremental_watcher;
                self.refresh_documents(full, false, window, cx);
            }
        }

        if doc_watch && doc_watch_handled_work && doc_watch_handled_docs {
            self.watch.pending_doc_watch = false;
        }

        if !self.watch.pending_git_index_repos.is_empty() {
            let idx_repos = std::mem::take(&mut self.watch.pending_git_index_repos);
            let active_matches = self.git.as_ref().is_some_and(|page| {
                idx_repos.iter().any(|hint| {
                    git::checkout_matches_hint(&page.snapshot.checkout, hint)
                        || self.session.profile.as_ref().is_some_and(|prof| {
                            prof.repositories.iter().any(|repo| {
                                repo.repo.common.path == page.snapshot.checkout.repo.common.path
                                    && repo.relative_path.display().to_string() == *hint
                            })
                        })
                })
            });
            if active_matches {
                self.refresh_active_git_background(window, cx);
            }
        }

        if self.watch.pending("git") || !self.watch.pending_git_repos.is_empty() {
            let git_target_seq = self.watch.received("git");
            let repos = std::mem::take(&mut self.watch.pending_git_repos);
            for rel in repos {
                self.dispatch_domain_event(
                    runtime::DomainEvent::GitHeadChanged { repo_rel: rel },
                    window,
                    cx,
                );
            }
            if self.watch.pending("git") {
                let repo_hint = self.watch.pending_git_repo_hint.take();
                self.dispatch_domain_event(
                    runtime::DomainEvent::ExternalRefreshSignaled {
                        seq: git_target_seq,
                        scopes: vec!["git".into()],
                        repo_hint,
                    },
                    window,
                    cx,
                );
                self.watch.mark_applied_up_to("git", git_target_seq);
            }
        }

        if self.watch.pending("ops") {
            let ops_target_seq = self.watch.received("ops");
            let ops_active = self.ops.is_some() && self.active_view == PrimaryView::Ops;
            let git_changes = self.git.as_ref().is_some_and(git::GitPage::is_changes_mode);
            if ops_active {
                self.open_ops(window, cx);
            }
            if git_changes {
                self.reload_git_quick_commands(cx);
            }
            if ops_active || self.ops.is_none() {
                self.watch.mark_applied_up_to("ops", ops_target_seq);
            }
        }

        if std::mem::take(&mut self.watch.pending_config) {
            self.dispatch_domain_event(runtime::DomainEvent::ConfigUpdated, window, cx);
        }
    }

    /// 统一经工作区事件总线更新读投影并执行跨视图反应计划（Mediator）。
    pub(super) fn dispatch_domain_event(
        &mut self,
        event: runtime::DomainEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let is_external = matches!(event, runtime::DomainEvent::ExternalRefreshSignaled { .. });
        let reactions = self.runtime.publish_and_plan(event);
        if let Some(hint_opt) = reactions.refresh_active_git.as_ref() {
            let active_matches = self
                .git
                .as_ref()
                .is_some_and(|page| match hint_opt.as_deref() {
                    None => true,
                    Some(hint) => {
                        if git::checkout_matches_hint(&page.snapshot.checkout, hint) {
                            return true;
                        }
                        let cur_common = &page.snapshot.checkout.repo.common.path;
                        self.session.profile.as_ref().is_some_and(|prof| {
                            prof.repositories.iter().any(|repo| {
                                &repo.repo.common.path == cur_common
                                    && repo.relative_path.display().to_string() == hint
                            })
                        })
                    }
                });
            if is_external && let Some(inv_opt) = reactions.invalidate_git_repo.as_ref() {
                self.invalidate_inactive_git_tabs(inv_opt.as_deref());
            }
            if active_matches {
                self.refresh_active_git_background(window, cx);
            } else if !is_external && let Some(inv_opt) = reactions.invalidate_git_repo.as_ref() {
                self.invalidate_inactive_git_tabs(inv_opt.as_deref());
            }
        } else if let Some(inv_opt) = reactions.invalidate_git_repo.as_ref() {
            self.invalidate_inactive_git_tabs(inv_opt.as_deref());
        }
        if reactions.refresh_work && self.board.is_some() && !self.editing_work() {
            self.read_work(false, window, cx);
        }
        if reactions.refresh_documents && self.desk.is_some() && !self.has_active_doc_editor() {
            self.refresh_documents(true, false, window, cx);
        }
        if reactions.refresh_ops
            && self.ops.is_some()
            && self.active_view == PrimaryView::Ops
            && !self.busy()
        {
            self.open_ops(window, cx);
        }
        if reactions.refresh_ops && self.git.as_ref().is_some_and(git::GitPage::is_changes_mode) {
            self.reload_git_quick_commands(cx);
        }
        if reactions.notify_view {
            cx.notify();
        }
    }

    /// 窗口重新切回前台时消费刷新信号；若当前处于 Git 视图且超过节流窗口，则静默核对最新变更。
    pub(super) fn on_window_activated(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !window.is_window_active()
            || !self.tab_active
            || self.onboarding
            || window.has_active_dialog(cx)
        {
            return;
        }
        let refreshed_by_signal = self.ingest_external_refresh_signal(cx);
        self.flush_pending_refreshes(window, cx);
        if !refreshed_by_signal
            && self.active_view == PrimaryView::Git
            && self.git.is_some()
            && !self.busy()
            && self
                .watch
                .last_git_auto_refresh
                .is_none_or(|t| t.elapsed() >= std::time::Duration::from_millis(1500))
        {
            self.refresh_active_git_background(window, cx);
        }
    }

    /// 将最新 Git 快照同步至事件总线与读投影。
    pub(super) fn publish_git_projection(
        &mut self,
        snapshot: &gitspace_domain::history::History,
        status: &gitspace_domain::history::Status,
    ) {
        let repo_rel = snapshot.checkout.relative_path.display().to_string();
        let branch = crate::repositories::head(&snapshot.head);
        let dirty_count = status.changes.len();
        let (last_short, last_subject) = snapshot
            .commits
            .first()
            .map(|c| (Some(c.oid.short().to_owned()), Some(c.subject.clone())))
            .unwrap_or((None, None));
        let ops_wt_count = self
            .ops
            .as_ref()
            .and_then(|o| o.cicd.choices.get(&repo_rel).map(|c| c.checkouts.len()))
            .unwrap_or(1);
        let wt_count = snapshot.occupied.len().saturating_add(1).max(ops_wt_count);
        let (ahead, behind) = status
            .ahead_behind
            .map(|(a, b)| {
                (
                    usize::try_from(a).unwrap_or(usize::MAX),
                    usize::try_from(b).unwrap_or(usize::MAX),
                )
            })
            .unwrap_or((0, 0));
        self.runtime.sync_repo_snapshot(
            repo_rel.clone(),
            branch,
            dirty_count,
            ahead,
            behind,
            last_short,
            last_subject,
            wt_count,
        );
        self.runtime
            .publish(runtime::DomainEvent::GitWorkingTreeChanged {
                repo_rel,
                dirty_count,
            });
    }

    /// 将最新后台命令/终端数量同步至事件总线。
    pub(super) fn publish_bg_projection(&mut self) {
        let running_count = self.running_bg_count();
        let open_shells = self.open_shell_count();
        self.runtime.publish(runtime::DomainEvent::BgJobChanged {
            running_count,
            open_shells,
        });
    }
}
