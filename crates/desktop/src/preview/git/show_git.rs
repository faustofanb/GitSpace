//! Git 异步响应应用与视图状态更新（`show_git`）。

use super::*;

impl WorkspacePreview {
    /// 将提交图、增量页、文件清单与单文件差异分别按原身份合入，避免异步响应串错对象。
    pub(in crate::preview) fn show_git(
        &mut self,
        response: Response,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match response {
            Response::Choices(items) => self.show_choices(items, w, cx),
            Response::RestoredTabs { tabs, active } => {
                self.pending_restored_tabs = tabs;
                self.open_git(self.query_for_checkout(active), w, cx);
            }
            Response::Loaded {
                query,
                snapshot,
                graph,
                graph_state,
                tree,
                action_records,
                authors,
                max_lane,
                location,
                annotations,
                managed_review,
                silent,
                locate,
            } => {
                let query = *query;
                let unchanged_silent = silent
                    && self.git.as_ref().is_some_and(|p| {
                        Self::same_checkout(&p.query.checkout, &query.checkout)
                            && p.snapshot.head == snapshot.head
                            && p.snapshot.oid == snapshot.oid
                            && p.snapshot.remotes == snapshot.remotes
                            && p.snapshot.occupied == snapshot.occupied
                            && p.snapshot.refs == snapshot.refs
                            && p.snapshot.stashes == snapshot.stashes
                            && p.snapshot.reflog == snapshot.reflog
                            && p.status == snapshot.status
                            && p.snapshot.commits.len() <= snapshot.commits.len()
                    });
                if unchanged_silent {
                    let mut path_healed = false;
                    if let Some(p) = &mut self.git {
                        let new_badges = GitPage::build_badges(&snapshot, &query.anchors);
                        if p.query.checkout.relative_path != query.checkout.relative_path
                            || p.snapshot.checkout.relative_path != snapshot.checkout.relative_path
                        {
                            path_healed = true;
                            p.snapshot = snapshot.clone();
                        }
                        if let Some(existing) = p
                            .tabs
                            .iter_mut()
                            .find(|co| Self::same_checkout(co, &query.checkout))
                            && existing.relative_path != query.checkout.relative_path
                        {
                            *existing = query.checkout.clone();
                            path_healed = true;
                        }
                        p.query = query;
                        p.tree = tree;
                        p.tree_version = p.tree_version.wrapping_add(1);
                        p.action_records = action_records;
                        p.nav.filter(&p.tree, cx);
                        p.badges = new_badges;
                        p.annotations.saved = annotations.clone();
                        p.annotations.items = annotations;
                        match managed_review {
                            Some((req_id, notes)) => {
                                p.annotations.managed_req_id = Some(req_id);
                                p.annotations.req_review_notes = notes;
                            }
                            None => {
                                p.annotations.managed_req_id = None;
                                p.annotations.req_review_notes.clear();
                            }
                        }
                        if snapshot.commits.len() > p.snapshot.commits.len()
                            || p.snapshot.status != snapshot.status
                        {
                            let grew = snapshot.commits.len() > p.snapshot.commits.len();
                            p.snapshot = snapshot;
                            if grew {
                                p.graph = graph;
                                p.graph_state = graph_state;
                                p.authors = authors;
                                p.max_lane = max_lane;
                                p.filter(cx);
                            }
                        }
                        let snap_for_bus = p.snapshot.clone();
                        let status_for_bus = p.status.clone();
                        self.publish_git_projection(&snap_for_bus, &status_for_bus);
                    }
                    if path_healed {
                        self.persist_ui_state(cx);
                    }
                    if self
                        .git
                        .as_ref()
                        .is_some_and(|p| p.mode == GitMode::Changes)
                    {
                        self.reload_git_quick_commands(cx);
                        // 兜底保护：若当前选中行仍无 Diff 内容且没有在途读取任务，立即补载。
                        if let Some(row) = self.git.as_ref().and_then(|p| {
                            p.detail
                                .patch
                                .is_unloaded()
                                .then_some(p.detail.row)
                                .flatten()
                        }) && !self.tasks.is_lane_active(Lane::GitDiff)
                        {
                            self.load_patch(row, ConflictView::default(), w, cx);
                        }
                    }
                    cx.notify();
                    return;
                }
                struct PreservedCheckoutUi {
                    mode: GitMode,
                    location: Location,
                    commit_msg: Entity<TextareaState>,
                    commit_amend: bool,
                    changes_filter: Entity<InputState>,
                    changes_folded_dirs: BTreeSet<String>,
                    review_options: ReviewOptions,
                    staged_folded: bool,
                    unstaged_folded: bool,
                    generated_folded: bool,
                    changes_scroll: UniformListScrollHandle,
                    files_scroll: UniformListScrollHandle,
                    patch_scroll: UniformListScrollHandle,
                    focused_ref_key: Option<String>,
                    repo_files_search: Entity<InputState>,
                    repo_files_folded: BTreeSet<String>,
                    repo_files_selected: Option<PathBuf>,
                    repo_files_list_scroll: UniformListScrollHandle,
                    repo_files_preview_scroll: UniformListScrollHandle,
                    repo_files_all: Arc<Vec<PathBuf>>,
                    repo_files_loaded_oid: Option<Oid>,
                    repo_files_loaded: bool,
                    repo_files_preview: Option<gitspace_workspace::RepoFilePreview>,
                    repo_files_preview_lines: Arc<Vec<String>>,
                    file_history: Option<FileHistoryState>,
                    diff_find_input: Entity<InputState>,
                    diff_find_open: bool,
                    selected_req_id: Option<String>,
                    annotations_open: bool,
                    annotations_scope_all: bool,
                    checkpoints_open: bool,
                    checkpoints_entries: Vec<gitspace_domain::checkpoints::CheckpointEntry>,
                    checkpoints_active_diff: Option<checkpoints::ActiveCheckpointDiff>,
                    checkpoints_compare_from: Option<gitspace_application::review::Uuid>,
                    quick_cmds: Vec<super::ops::repo_ops::RepoCommand>,
                }
                let (mut tabs, mut inactive, mut collapsed_tab_groups) =
                    (vec![], vec![], BTreeSet::new());
                let mut prev_term = None;
                let mut prev_live: Option<PreservedCheckoutUi> = None;
                if let Some(mut page) = self
                    .git
                    .take()
                    .filter(|p| p.query.checkout.repo.workspace == query.checkout.repo.workspace)
                {
                    if Self::same_checkout(&page.query.checkout, &query.checkout) {
                        let head_changed = page.snapshot.oid != snapshot.oid;
                        let (keep_msg, keep_amend) = if head_changed {
                            self.commit_hub.drafts.remove(&query.checkout.git_dir);
                            (
                                cx.new(|cx| {
                                    TextareaState::new(w, cx).rows(5).placeholder(
                                        "输入提交说明（首行为标题，空一行后可写多行正文）",
                                    )
                                }),
                                false,
                            )
                        } else {
                            (page.commit_msg.clone(), page.commit_amend)
                        };
                        prev_term = Some((
                            page.term.open,
                            page.term.active_bg_run,
                            std::mem::take(&mut page.term.history),
                        ));
                        let repo_files_same_oid = !head_changed;
                        prev_live = Some(PreservedCheckoutUi {
                            mode: page.mode,
                            location: page.location(),
                            commit_msg: keep_msg,
                            commit_amend: keep_amend,
                            changes_filter: page.changes.filter.clone(),
                            changes_folded_dirs: std::mem::take(&mut page.changes.folded_dirs),
                            review_options: page.changes.options,
                            staged_folded: page.changes.staged_folded,
                            unstaged_folded: page.changes.unstaged_folded,
                            generated_folded: page.changes.generated_folded,
                            changes_scroll: page.changes.scroll.clone(),
                            files_scroll: page.files_scroll.clone(),
                            patch_scroll: page.patch_scroll.clone(),
                            focused_ref_key: page.focused_ref_key.clone(),
                            repo_files_search: page.repo_files.search.clone(),
                            repo_files_folded: std::mem::take(&mut page.repo_files.folded),
                            repo_files_selected: page.repo_files.selected.clone(),
                            repo_files_list_scroll: page.repo_files.list_scroll.clone(),
                            repo_files_preview_scroll: page.repo_files.preview_scroll.clone(),
                            repo_files_all: if repo_files_same_oid {
                                page.repo_files.all.clone()
                            } else {
                                Arc::new(vec![])
                            },
                            repo_files_loaded_oid: if repo_files_same_oid {
                                page.repo_files.loaded_oid.clone()
                            } else {
                                None
                            },
                            repo_files_loaded: repo_files_same_oid && page.repo_files.loaded,
                            repo_files_preview: if repo_files_same_oid {
                                page.repo_files.preview.clone()
                            } else {
                                None
                            },
                            repo_files_preview_lines: if repo_files_same_oid {
                                page.repo_files.preview_lines.clone()
                            } else {
                                Arc::new(vec![])
                            },
                            file_history: page.file_history.clone(),
                            diff_find_input: page.diff_find.input.clone(),
                            diff_find_open: page.diff_find.open,
                            selected_req_id: page.selected_req_id.clone(),
                            annotations_open: page.annotations.open,
                            annotations_scope_all: page.annotations.scope_all,
                            checkpoints_open: page.checkpoints.open,
                            checkpoints_entries: std::mem::take(&mut page.checkpoints.entries),
                            checkpoints_active_diff: page.checkpoints.active_diff.take(),
                            checkpoints_compare_from: page.checkpoints.compare_from,
                            quick_cmds: std::mem::take(&mut page.quick_cmds),
                        });
                    } else {
                        self.save_commit_draft(
                            &page.query.checkout,
                            &page.commit_msg,
                            page.commit_amend,
                            cx,
                        );
                    }
                    tabs = std::mem::take(&mut page.tabs);
                    inactive = std::mem::take(&mut page.inactive);
                    collapsed_tab_groups = std::mem::take(&mut page.collapsed_tab_groups);
                    inactive.push(page.save_tab());
                }
                let excess = inactive.len().saturating_sub(MAX_CACHED_REPO_TABS);
                for slot in inactive.iter_mut().take(excess) {
                    slot.cached = None;
                }
                let board = self.board.as_ref();
                let incoming_head = Some(&snapshot.head);
                let req_of = |co: &CheckoutIdentity| -> Option<String> {
                    let head = if co == &query.checkout {
                        incoming_head
                    } else {
                        inactive
                            .iter()
                            .find(|t| &t.query.checkout == co)
                            .and_then(|t| t.cached.as_ref())
                            .map(|c| &c.snapshot.head)
                    };
                    resolve_req_for_checkout(board, co, head).map(|(id, _)| id)
                };
                for restored in std::mem::take(&mut self.pending_restored_tabs) {
                    if !tabs.iter().any(|co| Self::same_checkout(co, &restored)) {
                        insert_tab_grouped(&mut tabs, restored, req_of);
                    }
                }
                if let Some(req_id) = req_of(&query.checkout) {
                    collapsed_tab_groups.remove(&req_id);
                }
                let mut loaded_path_healed = false;
                if let Some(existing) = tabs
                    .iter_mut()
                    .find(|co| Self::same_checkout(co, &query.checkout))
                {
                    if existing.relative_path != query.checkout.relative_path {
                        *existing = query.checkout.clone();
                        loaded_path_healed = true;
                    }
                } else {
                    insert_tab_grouped(&mut tabs, query.checkout.clone(), req_of);
                }
                let old = inactive
                    .iter()
                    .position(|t| Self::same_checkout(&t.query.checkout, &query.checkout))
                    .map(|i| inactive.remove(i));
                let ui = self.ui_state.clone();
                let (search, scroll, mut nav, layout, author, compare_base, old_quick_cmds) =
                    if let Some(p) = old {
                        let scroll = if p.query.filter_identity() == query.filter_identity() {
                            p.scroll
                        } else {
                            UniformListScrollHandle::new()
                        };
                        let old_quick_cmds = p.cached.map(|c| c.quick_cmds).unwrap_or_default();
                        (
                            p.search,
                            scroll,
                            p.nav,
                            p.layout,
                            p.author,
                            p.compare_base,
                            old_quick_cmds,
                        )
                    } else {
                        let mut layout = Layout::new(cx);
                        layout.refs = ui.git_refs_visible;
                        layout.split = ui.git_split;
                        layout.wrap = ui.git_wrap.unwrap_or(true);
                        layout.full = ui.git_full.unwrap_or(false);
                        layout.ignore_ws = self.app_prefs.git.diff_ignore_whitespace;
                        layout.bottom = ui.git_detail_bottom;
                        (
                            cx.new(|cx| {
                                InputState::new(w, cx).placeholder("搜索提交、作者、分支或提交号")
                            }),
                            UniformListScrollHandle::new(),
                            Navigator::new(&tree, w, cx),
                            layout,
                            None,
                            None,
                            vec![],
                        )
                    };
                nav.filter(&tree, cx);
                let badges = GitPage::build_badges(&snapshot, &query.anchors);
                let (
                    live_mode,
                    live_location,
                    commit_msg,
                    commit_amend,
                    changes_filter,
                    changes_folded_dirs,
                    review_options,
                    staged_folded,
                    unstaged_folded,
                    generated_folded,
                    changes_scroll,
                    files_scroll,
                    patch_scroll,
                    focused_ref_key,
                    repo_files_search,
                    repo_files_folded,
                    repo_files_selected,
                    repo_files_list_scroll,
                    repo_files_preview_scroll,
                    repo_files_all,
                    repo_files_loaded_oid,
                    repo_files_loaded,
                    repo_files_preview,
                    repo_files_preview_lines,
                    file_history,
                    diff_find_input,
                    diff_find_open,
                    selected_req_id,
                    annotations_open,
                    annotations_scope_all,
                    checkpoints_open,
                    checkpoints_entries,
                    checkpoints_active_diff,
                    checkpoints_compare_from,
                    quick_cmds,
                ) = if let Some(keep) = prev_live {
                    (
                        Some(keep.mode),
                        Some(keep.location),
                        keep.commit_msg,
                        keep.commit_amend,
                        keep.changes_filter,
                        keep.changes_folded_dirs,
                        keep.review_options,
                        keep.staged_folded,
                        keep.unstaged_folded,
                        keep.generated_folded,
                        keep.changes_scroll,
                        keep.files_scroll,
                        keep.patch_scroll,
                        keep.focused_ref_key,
                        Some(keep.repo_files_search),
                        keep.repo_files_folded,
                        keep.repo_files_selected,
                        keep.repo_files_list_scroll,
                        keep.repo_files_preview_scroll,
                        keep.repo_files_all,
                        keep.repo_files_loaded_oid,
                        keep.repo_files_loaded,
                        keep.repo_files_preview,
                        keep.repo_files_preview_lines,
                        keep.file_history,
                        Some(keep.diff_find_input),
                        keep.diff_find_open,
                        keep.selected_req_id,
                        keep.annotations_open,
                        keep.annotations_scope_all,
                        keep.checkpoints_open,
                        keep.checkpoints_entries,
                        keep.checkpoints_active_diff,
                        keep.checkpoints_compare_from,
                        keep.quick_cmds,
                    )
                } else {
                    (
                        None,
                        None,
                        cx.new(|cx| {
                            TextareaState::new(w, cx)
                                .rows(5)
                                .placeholder("输入提交说明（首行为标题，空一行后可写多行正文）")
                        }),
                        false,
                        cx.new(|cx| InputState::new(w, cx).placeholder("过滤变更文件…")),
                        BTreeSet::new(),
                        ReviewOptions::default(),
                        false,
                        false,
                        true,
                        UniformListScrollHandle::new(),
                        UniformListScrollHandle::new(),
                        UniformListScrollHandle::new(),
                        None,
                        None,
                        BTreeSet::new(),
                        None,
                        UniformListScrollHandle::new(),
                        UniformListScrollHandle::new(),
                        Arc::new(vec![]),
                        None,
                        false,
                        None,
                        Arc::new(vec![]),
                        None,
                        None,
                        false,
                        None,
                        false,
                        false,
                        false,
                        vec![],
                        None,
                        None,
                        old_quick_cmds,
                    )
                };
                let effective_loc = if silent {
                    live_location.or(location)
                } else {
                    location
                };
                let pending_mode = if self
                    .pending_initial_mode
                    .as_ref()
                    .is_some_and(|(co, _)| Self::same_checkout(co, &query.checkout))
                {
                    self.pending_initial_mode.take().map(|(_, m)| m)
                } else {
                    None
                };
                let mode = pending_mode
                    .or_else(|| {
                        if silent {
                            live_mode.or_else(|| effective_loc.as_ref().map(|p| p.mode))
                        } else {
                            effective_loc.as_ref().map(|p| p.mode)
                        }
                    })
                    .unwrap_or(GitMode::History);
                let selected_oid = effective_loc.as_ref().and_then(|p| p.commit.clone());
                let prev_parent = effective_loc.as_ref().map_or(0, |p| p.parent);
                let prev_file = effective_loc.and_then(|p| p.file);
                let commit_index = if mode == GitMode::History && !snapshot.commits.is_empty() {
                    Some(
                        selected_oid
                            .as_ref()
                            .and_then(|oid| snapshot.commits.iter().position(|c| c.oid == *oid))
                            .unwrap_or(0),
                    )
                } else {
                    None
                };
                let parent = if commit_index
                    .is_some_and(|i| Some(&snapshot.commits[i].oid) == selected_oid.as_ref())
                {
                    prev_parent
                } else {
                    0
                };
                let pending_bg = self.pending_bg_run.take();
                let (term_open, active_bg_run, term_history) =
                    if let Some(id) = pending_bg.filter(|id| self.bg_run_by_id(*id).is_some()) {
                        let (_, _, hist) = prev_term.unwrap_or((false, None, vec![]));
                        (true, Some(id), hist)
                    } else if let Some((open, active, hist)) = prev_term {
                        let resolved = active
                            .filter(|id| self.bg_run_by_id(*id).is_some())
                            .or_else(|| self.latest_bg_for_checkout(&query.checkout).map(|r| r.id));
                        (open, resolved, hist)
                    } else {
                        let resolved = self.latest_bg_for_checkout(&query.checkout).map(|r| r.id);
                        let open = resolved
                            .and_then(|id| self.bg_run_by_id(id))
                            .is_some_and(|r| r.is_running());
                        (open, resolved, vec![])
                    };
                let mut page = self.assemble_git_page(
                    GitPageInit {
                        query,
                        tabs,
                        inactive,
                        collapsed_tab_groups,
                        status: snapshot.status.clone(),
                        snapshot,
                        tree,
                        action_records,
                        nav,
                        layout,
                        badges,
                        authors,
                        max_lane,
                        author,
                        compare_base,
                        file_tree_mode: ui.git_file_tree,
                        graph,
                        graph_state,
                        mode,
                        search,
                        detail: {
                            let mut d = Details::default();
                            d.patch
                                .set_context_lines(self.app_prefs.git.diff_context_lines);
                            d
                        },
                        scroll,
                        files_scroll,
                        patch_scroll,
                        focused_ref_key,
                        commit_msg,
                        commit_amend,
                        changes_filter,
                        changes_folded_dirs,
                        review_options,
                        staged_folded,
                        unstaged_folded,
                        generated_folded,
                        changes_scroll,
                        repo_files_search,
                        repo_files_folded,
                        repo_files_selected,
                        repo_files_list_scroll,
                        repo_files_preview_scroll,
                        repo_files_all,
                        repo_files_loaded_oid,
                        repo_files_loaded,
                        repo_files_preview,
                        repo_files_preview_lines,
                        file_history,
                        diff_find_input,
                        diff_find_open,
                        term: TermDrawerState {
                            open: term_open,
                            expanded: false,
                            active_bg_run,
                            history: term_history,
                        },
                        selected_req_id,
                        annotations: {
                            let mut st = AnnotationPaneState::new(
                                annotations,
                                annotations_open,
                                annotations_scope_all,
                                w,
                                cx,
                            );
                            if let Some((req_id, notes)) = managed_review {
                                st.managed_req_id = Some(req_id);
                                st.req_review_notes = notes;
                            }
                            st
                        },
                        checkpoints_open,
                        checkpoints_entries,
                        checkpoints_active_diff,
                        checkpoints_compare_from,
                        quick_cmds,
                    },
                    w,
                    cx,
                );
                self.restore_or_apply_commit_draft(
                    &page.query.checkout,
                    &page.commit_msg,
                    &mut page.commit_amend,
                    w,
                    cx,
                );
                page.filter(cx);
                let mut cleared_filter = false;
                if let Some(hint) = locate.as_ref()
                    && hint.center_commit
                    && let Some(idx) = commit_index
                    && !page.visible.contains(&idx)
                {
                    if let Some(c) = page.snapshot.commits.get(idx)
                        && page.author.as_ref().is_some_and(|a| a != &c.author)
                    {
                        page.author = None;
                        cleared_filter = true;
                    }
                    if !page.search.read(cx).value().is_empty() {
                        page.search.update(cx, |s, cx| s.set_value("", w, cx));
                        cleared_filter = true;
                    }
                    if page.found.take().is_some() {
                        cleared_filter = true;
                    }
                    page.filter(cx);
                }
                let snap_for_bus = page.snapshot.clone();
                let status_for_bus = page.status.clone();
                self.git = Some(page);
                self.publish_git_projection(&snap_for_bus, &status_for_bus);
                if loaded_path_healed {
                    self.persist_ui_state(cx);
                }
                if !silent {
                    self.set_active_view(PrimaryView::Git, cx);
                    self.focus_if_active(w, cx);
                }
                match mode {
                    GitMode::Changes => {
                        self.refresh_changes_context(w, cx);
                        self.git_detail_with_file(None, 0, prev_file, w, cx);
                    }
                    GitMode::History => {
                        if let Some(i) = commit_index {
                            self.git_detail_with_file(Some(i), parent, prev_file, w, cx);
                        }
                    }
                    GitMode::Files => self.load_repo_files(w, cx),
                }
                if let Some(hint) = locate {
                    if let Some(p) = &mut self.git {
                        p.focused_ref_key = hint.ref_key;
                        if hint.center_commit
                            && let Some(idx) = commit_index
                            && let Some(pos) = p.visible.iter().position(|i| *i == idx)
                        {
                            p.scroll.scroll_to_item(pos, ScrollStrategy::Center);
                        }
                    }
                    if let Some(msg) = hint.receipt {
                        self.receipt = Some(if cleared_filter {
                            format!("{msg}（已清空提交筛选）")
                        } else {
                            msg
                        });
                    }
                    cx.notify();
                }
            }
            Response::LocateMissed(msg) => {
                self.receipt = Some(msg);
                cx.notify();
            }
            Response::MoreCommits {
                checkout,
                anchors,
                excluded_ref_names,
                new_commits,
                more_lanes,
                has_more,
                graph_state,
                max_lane,
            } => {
                if let Some(p) = &mut self.git
                    && p.query.checkout == checkout
                    && p.query.anchors == anchors
                    && p.query.excluded_ref_names == excluded_ref_names
                {
                    let snap = Arc::make_mut(&mut p.snapshot);
                    let existing: BTreeSet<Oid> =
                        snap.commits.iter().map(|c| c.oid.clone()).collect();
                    let mut appended = false;
                    for (commit, lane) in new_commits.into_iter().zip(more_lanes) {
                        if !existing.contains(&commit.oid) {
                            snap.commits.push(commit);
                            p.graph.push(lane);
                            appended = true;
                        }
                    }
                    snap.has_more = has_more && snap.commits.len() < 10_000;
                    p.graph_state = graph_state;
                    p.max_lane = max_lane;
                    p.query.limit = snap.commits.len();
                    if appended {
                        p.authors = compute_authors(&snap.commits);
                    }
                    p.page_error = None;
                    let snap_for_bus = p.snapshot.clone();
                    let status_for_bus = p.status.clone();
                    p.filter(cx);
                    self.publish_git_projection(&snap_for_bus, &status_for_bus);
                }
            }
            Response::MoreError {
                checkout,
                anchors,
                error,
            } => {
                if let Some(p) = &mut self.git
                    && p.query.checkout == checkout
                    && p.query.anchors == anchors
                {
                    p.page_error = Some(error);
                }
            }
            Response::CommitFiles {
                checkout,
                commit,
                commit_oid,
                parent,
                compare,
                restore_file,
                files,
                mode,
            } => {
                if let Some((left, right)) = &compare {
                    self.git_cache.insert_files(
                        FilesKey::Compare {
                            repo: checkout.repo.clone(),
                            left: left.clone(),
                            right: right.clone(),
                        },
                        files.clone(),
                    );
                } else if let Some(oid) = &commit_oid {
                    self.git_cache.insert_files(
                        FilesKey::Commit {
                            repo: checkout.repo.clone(),
                            oid: oid.clone(),
                            parent,
                        },
                        files.clone(),
                    );
                }
                let first_match = if let Some(p) = &mut self.git {
                    if p.query.checkout != checkout || p.detail.parent != parent {
                        return;
                    }
                    let same_commit = match (&compare, commit_oid.as_ref()) {
                        (Some(_), _) => p.detail.compare == compare,
                        (None, Some(oid)) => {
                            p.detail
                                .commit
                                .and_then(|i| p.snapshot.commits.get(i))
                                .map(|c| &c.oid)
                                == Some(oid)
                        }
                        (None, None) => mode == GitMode::Changes,
                    };
                    if !same_commit {
                        return;
                    }
                    p.mode = mode;
                    p.detail.commit = commit;
                    p.detail.parent = parent;
                    p.detail.compare = compare;
                    let selected_row = restore_file
                        .as_ref()
                        .and_then(|f| files.iter().position(|x| x == f))
                        .or_else(|| (!files.is_empty()).then_some(0));
                    p.detail.set_files((*files).clone());
                    p.detail.row = selected_row;
                    p.detail.patch = Patch::default();
                    if p.detail.row.is_none() {
                        p.layout.focus_diff = false;
                    }
                    p.files_scroll = UniformListScrollHandle::new();
                    p.patch_scroll = UniformListScrollHandle::new();
                    selected_row
                } else {
                    return;
                };
                if let Some(row) = first_match {
                    self.load_patch(row, ConflictView::default(), w, cx);
                }
            }
            Response::Patch {
                checkout,
                change,
                row,
                patch,
                cacheable,
                working_stamp,
            } => {
                let ignore_ws = patch.ignore_ws;
                if cacheable {
                    self.git_cache.insert_patch(
                        &checkout,
                        &change,
                        ignore_ws,
                        (*patch).to_cached(),
                    );
                } else if let Some(stamp) = working_stamp {
                    self.git_cache.insert_working_patch(
                        &checkout,
                        &change,
                        ignore_ws,
                        stamp,
                        (*patch).to_cached(),
                    );
                }
                if let Some(p) = &mut self.git
                    && p.query.checkout == checkout
                    && p.detail.row == Some(row)
                    && p.detail.files.get(row) == Some(&change)
                {
                    let tab_width = self.app_prefs.git.default_tab_width.clamp(2, 8);
                    let mut next = *patch;
                    next.apply_tab_width(tab_width);
                    p.detail.patch = next;
                    p.patch_scroll = UniformListScrollHandle::new();
                    p.recompute_diff_find(cx);
                    if let Some((target_fp, left, line_no)) = p.annotations.pending_jump.clone()
                        && target_fp == change.path.display().to_string()
                    {
                        p.annotations.pending_jump = None;
                        let show_sign =
                            diff::DiffMarkerStyle::from_key(&self.ui_state.git_diff_marker_style)
                                .show_sign();
                        let syntax_on = self.ui_state.git_syntax_highlight;
                        p.reflow(show_sign, syntax_on, tab_width, w, cx);
                        if let Some(row_idx) =
                            p.detail.patch.reveal_and_row_for_side_line(left, line_no)
                        {
                            p.patch_scroll
                                .scroll_to_item_strict(row_idx, ScrollStrategy::Center);
                        }
                    }
                    p.files_scroll.scroll_to_item(row, ScrollStrategy::Nearest);
                    self.focus_if_active(w, cx);
                }
            }
            Response::Found(checkout, mode, term, ids) => {
                if let Some(p) = &mut self.git
                    && p.query.checkout == checkout
                    && p.search_request(cx) == Some((mode, term))
                {
                    p.found = Some(ids);
                    p.full_search = None;
                    p.filter(cx);
                    p.scroll.scroll_to_item(0, ScrollStrategy::Top);
                }
            }
            Response::FullSearchFound {
                checkout,
                mode,
                term,
                commits,
                truncated,
            } => {
                if let Some(p) = &mut self.git
                    && p.query.checkout == checkout
                    && p.full_search_request(cx) == Some((mode, term.clone()))
                {
                    p.full_search = Some(FullSearchState {
                        mode,
                        term,
                        commits,
                        truncated,
                        selected: None,
                    });
                    p.scroll.scroll_to_item(0, ScrollStrategy::Top);
                }
            }
            Response::Origins {
                checkout,
                file,
                oid,
                origins,
            } => {
                if let Some(id) = oid {
                    self.git_cache.insert_origins(
                        &checkout,
                        id,
                        file.path.clone(),
                        origins.clone(),
                    );
                }
                if let Some(p) = &mut self.git
                    && p.query.checkout == checkout
                    && p.detail.row.and_then(|i| p.detail.files.get(i)) == Some(&file)
                {
                    p.detail.patch.show_origins((*origins).clone());
                    self.focus_if_active(w, cx);
                }
            }
            Response::RepoFileOrigins {
                checkout,
                path,
                oid,
                origins,
            } => {
                if let Some(id) = oid {
                    self.git_cache
                        .insert_origins(&checkout, id, path.clone(), origins.clone());
                }
                if let Some(p) = &mut self.git
                    && p.query.checkout == checkout
                    && p.repo_files.selected.as_ref() == Some(&path)
                {
                    p.repo_files.origins = origins;
                    p.repo_files.annotate = true;
                }
            }
            Response::FileHistory {
                checkout,
                path,
                commits,
            } => {
                let first_ready = !commits.is_empty();
                let mut matched = false;
                if let Some(p) = &mut self.git
                    && p.query.checkout == checkout
                    && let Some(fh) = &mut p.file_history
                    && fh.path == path
                {
                    fh.commits = commits;
                    fh.loading = false;
                    fh.selected = first_ready.then_some(0);
                    matched = true;
                }
                if matched && first_ready {
                    self.open_file_history_commit(0, w, cx);
                }
            }
            Response::FileHistoryFiles {
                checkout,
                files,
                target_path,
            } => {
                let selected_row = if files.is_empty() {
                    None
                } else if target_path.as_os_str().is_empty() {
                    Some(0)
                } else {
                    files.iter().position(|c| c.path == target_path).or(Some(0))
                };
                let mut matched = false;
                if let Some(p) = &mut self.git
                    && p.query.checkout == checkout
                    && (p.file_history.is_some() || p.full_search.is_some())
                {
                    p.detail.set_files(files);
                    p.detail.row = selected_row;
                    p.detail.patch = Patch::default();
                    matched = true;
                }
                if matched && let Some(row) = selected_row {
                    self.load_patch(row, ConflictView::default(), w, cx);
                }
            }
            Response::RepoFiles {
                checkout,
                oid,
                files,
            } => {
                if let Some(p) = &mut self.git
                    && p.query.checkout == checkout
                {
                    p.repo_files.all = files;
                    p.repo_files.loaded_oid = oid;
                    p.repo_files.loaded = true;
                    p.repo_files.filter(cx);
                    if let Some(sel) = p.repo_files.selected.clone() {
                        p.repo_files.scroll_to_file(&sel, p.file_tree_mode);
                    } else {
                        p.repo_files
                            .list_scroll
                            .scroll_to_item(0, ScrollStrategy::Top);
                    }
                }
            }
            Response::RepoFilePreview {
                checkout,
                path,
                preview,
                syntax_cache,
                preview_image,
            } => {
                if let Some(p) = &mut self.git
                    && p.query.checkout == checkout
                    && p.repo_files.selected.as_ref() == Some(&path)
                {
                    p.repo_files.set_preview(Some(preview));
                    p.repo_files.preview_syntax = syntax_cache;
                    p.repo_files.preview_image = preview_image;
                    p.repo_files.preview_svg_source = false;
                    p.repo_files.selection.clear();
                    let row = p
                        .annotations
                        .preview_jump
                        .take()
                        .filter(|(fp, _)| fp == &path)
                        .map_or(0, |(_, line)| {
                            line.saturating_sub(1)
                                .min(p.repo_files.preview_lines.len().saturating_sub(1))
                        });
                    p.repo_files.preview_scroll.scroll_to_item(
                        row,
                        if row == 0 {
                            ScrollStrategy::Top
                        } else {
                            ScrollStrategy::Center
                        },
                    );
                }
            }
            Response::CopiedText { text, receipt } => {
                self.copy_with_receipt(text, receipt, cx);
            }
            Response::WorktreeResolved(checkout) => {
                let q = self.query_for_checkout(checkout);
                self.open_or_switch_git(q, w, cx);
            }
            Response::WorktreeMigrated { checkout, message } => {
                self.receipt = Some(message);
                self.pending_initial_mode = Some((checkout.clone(), GitMode::Changes));
                let q = self.query_for_checkout(checkout);
                self.open_or_switch_git(q, w, cx);
            }
            Response::Impact(plan) => self.impact(*plan, w, cx),
            Response::SnapshotStaleRefresh { checkout, message } => {
                if let Some(page) = &self.git
                    && Self::same_checkout(&page.query.checkout, &checkout)
                {
                    let q = page.query.for_refresh();
                    self.receipt = Some(message);
                    self.open_git(q, w, cx);
                }
            }
            Response::StatusRefreshed {
                checkout,
                status,
                message,
                affected_path,
                was_staged,
            } => {
                if !message.is_empty() {
                    self.receipt = Some(message);
                }
                let mut reload_row = None;
                let mut snap_for_bus = None;
                let mut status_for_bus = None;
                if let Some(p) = &mut self.git
                    && p.query.checkout == checkout
                {
                    let status_changed = p.status != status;
                    p.status = status;
                    snap_for_bus = Some(p.snapshot.clone());
                    status_for_bus = Some(p.status.clone());
                    if p.mode == GitMode::Changes && (status_changed || affected_path.is_some()) {
                        let prev_row = p.detail.row;
                        let prev_change = prev_row.and_then(|i| p.detail.files.get(i)).cloned();
                        let next_files = p.status.changes.clone();
                        p.detail.patch.gutter_selected.clear();
                        p.detail.patch.gutter_last_line = None;
                        p.detail.set_files(next_files);
                        p.changes.reset_selection();
                        // 暂存后按筛选后的相邻行继续审阅，不能跳回已排除的测试或其他隐藏文件。
                        let visible = p
                            .changes
                            .display_model(
                                &p.detail.files,
                                p.detail.files_version,
                                p.file_tree_mode,
                                &p.generated_files,
                                cx,
                            )
                            .visible_order
                            .clone();
                        if visible.is_empty() {
                            p.detail.row = None;
                            p.detail.patch = Patch::default();
                        } else if let Some(prev) = &prev_change
                            && let Some(idx) = visible
                                .iter()
                                .copied()
                                .find(|&i| &p.detail.files[i] == prev)
                        {
                            p.detail.row = Some(idx);
                            let should_reload = affected_path
                                .as_deref()
                                .is_none_or(|path| path == prev.path.as_path());
                            if should_reload {
                                reload_row = Some(idx);
                            }
                        } else {
                            let target_staged = prev_change
                                .as_ref()
                                .map(|c| c.side == Side::Index)
                                .or_else(|| was_staged.map(|s| !s));
                            let next = next_review_row(
                                &p.detail.files,
                                &visible,
                                prev_row.unwrap_or(0),
                                target_staged,
                                prev_change.as_ref(),
                            );
                            p.detail.row = next;
                            reload_row = next;
                        }
                    }
                    cx.notify();
                }
                if let (Some(snap), Some(st)) = (snap_for_bus, status_for_bus) {
                    let co_rel = checkout.relative_path.display().to_string();
                    self.watch.note_self_git_write(&co_rel);
                    if let Some(prof) = &self.session.profile {
                        for repo in &prof.repositories {
                            if repo.repo.common.path == checkout.repo.common.path {
                                self.watch
                                    .note_self_git_write(&repo.relative_path.display().to_string());
                            }
                        }
                    }
                    self.publish_git_projection(&snap, &st);
                }
                if let Some(row) = reload_row {
                    self.load_patch(row, ConflictView::default(), w, cx);
                }
            }
            Response::Executed { checkout, result } => {
                let co_rel = checkout.relative_path.display().to_string();
                self.watch.note_self_git_write(&co_rel);
                if let Some(prof) = &self.session.profile {
                    for repo in &prof.repositories {
                        if repo.repo.common.path == checkout.repo.common.path {
                            self.watch
                                .note_self_git_write(&repo.relative_path.display().to_string());
                        }
                    }
                }
                if let Some(page) = &mut self.git {
                    if Self::same_checkout(&page.query.checkout, &checkout) {
                        let query = page.query.for_refresh();
                        self.open_git(query, w, cx);
                    } else {
                        for slot in &mut page.inactive {
                            if Self::same_checkout(&slot.query.checkout, &checkout) {
                                slot.cached = None;
                            }
                        }
                    }
                }
                match result {
                    Ok(msg) => {
                        self.receipt = Some(msg);
                        self.invalidate_ops_cache(w, cx);
                    }
                    Err(err) => self.error = Some(err),
                }
            }
            Response::ExecutedLoaded {
                checkout,
                message,
                loaded,
            } => {
                let same_active = self
                    .git
                    .as_ref()
                    .is_some_and(|page| Self::same_checkout(&page.query.checkout, &checkout));
                if same_active {
                    self.show_git(*loaded, w, cx);
                } else if let Some(page) = &mut self.git {
                    for slot in &mut page.inactive {
                        if Self::same_checkout(&slot.query.checkout, &checkout) {
                            slot.cached = None;
                        }
                    }
                }
                self.receipt = Some(message);
                self.invalidate_ops_cache(w, cx);
            }
            Response::AnnotationSynced {
                checkout,
                local_id,
                req_id,
                note_id,
            } => {
                let next_items = if let Some(p) = &mut self.git
                    && Self::same_checkout(&p.query.checkout, &checkout)
                {
                    if let Some(slot) = p.annotations.items.iter_mut().find(|n| n.id == local_id) {
                        slot.linked_req_id = Some(req_id.clone());
                        slot.linked_note_id = Some(note_id);
                        slot.sync_state = gitspace_workspace::AnnotationSyncState::Synced;
                        slot.sync_error = None;
                    }
                    Some(p.annotations.items.clone())
                } else {
                    None
                };
                if let Some(items) = next_items
                    && self.persist_git_annotations(&items, cx)
                {
                    self.receipt = Some(format!("批注已同步至需求 {req_id} · review-notes.md"));
                }
            }
            Response::AnnotationSyncFailed {
                checkout,
                local_id,
                message,
                diverged,
            } => {
                let next_items = if let Some(p) = &mut self.git
                    && Self::same_checkout(&p.query.checkout, &checkout)
                {
                    if let Some(slot) = p.annotations.items.iter_mut().find(|n| n.id == local_id) {
                        slot.sync_state = if diverged {
                            gitspace_workspace::AnnotationSyncState::Diverged
                        } else {
                            gitspace_workspace::AnnotationSyncState::Failed
                        };
                        slot.sync_error = Some(message.clone());
                    }
                    Some(p.annotations.items.clone())
                } else {
                    None
                };
                let saved_ok = match next_items {
                    Some(items) => self.persist_git_annotations(&items, cx),
                    None => true,
                };
                if saved_ok {
                    self.receipt = Some(message);
                } else {
                    self.error = Some(format!("批注状态本地保存失败；{message}"));
                }
            }
            Response::AnnotationSyncNotice { checkout, message } => {
                if self
                    .git
                    .as_ref()
                    .is_some_and(|p| Self::same_checkout(&p.query.checkout, &checkout))
                {
                    self.receipt = Some(message);
                }
            }
            Response::RebaseEditorLoaded {
                checkout,
                base,
                commits,
            } => {
                self.show_rebase_editor_dialog(checkout, base, commits, w, cx);
            }
            Response::StashPreviewLoaded {
                checkout,
                selector,
                changes,
            } => {
                self.show_stash_preview_dialog(checkout, selector, changes, w, cx);
            }
            Response::ConflictEditorLoaded {
                checkout,
                path,
                op_external,
                three_way,
            } => {
                self.show_conflict_editor_dialog(checkout, path, op_external, *three_way, w, cx);
            }
            resp @ (Response::CheckpointsLoaded { .. }
            | Response::CheckpointCreated { .. }
            | Response::CheckpointDiffLoaded { .. }) => {
                self.handle_checkpoint_response(resp, w, cx);
            }
        }
    }
}
