//! Git 搜索、对比、详情、补丁加载、引用导航与快捷命令。

use super::*;

impl WorkspacePreview {
    /// 路径与修改内容筛选需要显式回车。始终在后台处理且可随时取消。
    pub(in crate::preview) fn search_loaded(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let Some(p) = &self.git else { return };
        let Some((mode, term)) = p.search_request(cx) else {
            return;
        };
        if term.is_empty() {
            return;
        }
        let h = p.snapshot.clone();
        let checkout = h.checkout.clone();
        let catalog = self.session.catalog.clone();
        let dedup = Some(format!(
            "{}:{mode:?}:{term}:{}",
            h.checkout.git_dir.display(),
            h.commits.len()
        ));
        self.run_read(
            Lane::GitSearch,
            "搜索已载入提交的变更",
            dedup,
            w,
            cx,
            move |db, cancel| {
                let matches = LocalWorkspace::with_cancel(db, catalog, cancel)
                    .search_history(&h, mode, &term)?;
                Ok(Response::Found(checkout, mode, term, matches).outcome())
            },
        );
    }

    /// 突破当前已加载分页窗口，在全仓范围内按说明/作者/路径/内容执行只读检索（上限 500 条）。
    pub(in crate::preview) fn search_full_history(
        &mut self,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(p) = &self.git else { return };
        let Some((mode, term)) = p.full_search_request(cx) else {
            return;
        };
        let checkout = p.query.checkout.clone();
        let tips = p.query.tips();
        let catalog = self.session.catalog.clone();
        let dedup = Some(format!(
            "full-search:{}:{mode:?}:{term}",
            checkout.git_dir.display(),
        ));
        self.run_read(
            Lane::GitSearch,
            "检索全仓历史",
            dedup,
            w,
            cx,
            move |db, cancel| {
                let (commits, truncated) = LocalWorkspace::with_cancel(db, catalog, cancel)
                    .search_full_history(&checkout, &tips, mode, &term, 500)?;
                Ok(Response::FullSearchFound {
                    checkout,
                    mode,
                    term,
                    commits,
                    truncated,
                }
                .outcome())
            },
        );
    }

    /// 退出全仓历史检索结果，恢复分页拓扑视图。
    pub(in crate::preview) fn clear_full_search(&mut self, cx: &mut Context<Self>) {
        if let Some(p) = &mut self.git {
            p.full_search = None;
            cx.notify();
        }
    }

    /// 在全仓历史检索结果中选中某笔提交并按需读取变更文件列表。
    pub(in crate::preview) fn select_full_search_commit(
        &mut self,
        index: usize,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(p) = &mut self.git else { return };
        let Some(fs) = &mut p.full_search else { return };
        let Some(target) = fs.commits.get(index).cloned() else {
            return;
        };
        fs.selected = Some(index);
        let checkout = p.query.checkout.clone();
        let snapshot_idx = p.snapshot.commits.iter().position(|c| c.oid == target.oid);
        if let Some(idx) = snapshot_idx {
            self.git_detail(Some(idx), 0, w, cx);
            return;
        }
        p.mode = GitMode::History;
        p.detail.commit = None;
        p.detail.parent = 0;
        p.detail.compare = None;
        p.detail.row = None;
        p.detail.patch = Patch::default();
        p.detail.clear_files();
        self.tasks.cancel_lane(Lane::GitDiff);
        self.tasks.cancel_lane(Lane::GitBlame);
        let catalog = self.session.catalog.clone();
        let target_path = PathBuf::new();
        let dedup = Some(format!(
            "full-search-commit:{}:{}",
            checkout.git_dir.display(),
            target.oid.as_str()
        ));
        cx.notify();
        self.run_read(
            Lane::GitCommit,
            "读取检索提交的文件变更",
            dedup,
            w,
            cx,
            move |db, cancel| {
                let files = LocalWorkspace::with_cancel(db, catalog, cancel)
                    .commit_files_for(&checkout, &target, 0)?;
                Ok(Response::FileHistoryFiles {
                    checkout,
                    files,
                    target_path,
                }
                .outcome())
            },
        );
    }

    /// 比较选中的两个真实对象，沿用文件列表缓存与按需单文件差异加载。
    pub(in crate::preview) fn compare_git(
        &mut self,
        left: Oid,
        right: Oid,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(p) = &mut self.git else { return };
        let h = p.snapshot.clone();
        let checkout = h.checkout.clone();
        let index = h.commits.iter().position(|c| c.oid == right);
        p.mode = GitMode::History;
        p.detail.commit = index;
        p.detail.parent = 0;
        p.detail.compare = Some((left.clone(), right.clone()));
        p.detail.clear_files();
        p.detail.row = None;
        p.detail.patch = Patch::default();
        self.tasks.cancel_lane(Lane::GitDiff);
        self.tasks.cancel_lane(Lane::GitBlame);
        let cache_key = FilesKey::Compare {
            repo: checkout.repo.clone(),
            left: left.clone(),
            right: right.clone(),
        };
        if let Some(files) = self.git_cache.get_files(&cache_key) {
            self.tasks.cancel_lane(Lane::GitCommit);
            self.show_git(
                Response::CommitFiles {
                    checkout,
                    commit: index,
                    commit_oid: Some(right.clone()),
                    parent: 0,
                    compare: Some((left, right)),
                    restore_file: None,
                    files,
                    mode: GitMode::History,
                },
                w,
                cx,
            );
            return;
        }
        let catalog = self.session.catalog.clone();
        let dedup = Some(format!(
            "cmp:{}:{}..{}",
            checkout.git_dir.display(),
            left.as_str(),
            right.as_str()
        ));
        self.run_read(
            Lane::GitCommit,
            "比较两个版本",
            dedup,
            w,
            cx,
            move |db, cancel| {
                let reader = LocalWorkspace::with_cancel(db, catalog, cancel);
                let files = Arc::new(reader.compare_commits(&h, &left, &right)?);
                Ok(Response::CommitFiles {
                    checkout,
                    commit: index,
                    commit_oid: Some(right.clone()),
                    parent: 0,
                    compare: Some((left, right)),
                    restore_file: None,
                    files,
                    mode: GitMode::History,
                }
                .outcome())
            },
        );
    }

    /// 立即高亮所选提交并取消旧差异任务；先查不可变缓存，未命中再后台读取变更文件清单。
    pub(in crate::preview) fn git_detail(
        &mut self,
        commit: Option<usize>,
        parent: usize,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.git_detail_with_file(commit, parent, None, w, cx);
    }

    /// 支持在重新加载后按原文件对象尝试恢复选中项。
    pub(in crate::preview) fn git_detail_with_file(
        &mut self,
        commit: Option<usize>,
        parent: usize,
        restore_file: Option<Change>,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(p) = &mut self.git else { return };
        let h = p.snapshot.clone();
        let checkout = h.checkout.clone();
        let mode = if commit.is_some() {
            GitMode::History
        } else {
            GitMode::Changes
        };
        p.mode = mode;
        p.action_modal.close();
        if p.detail.commit != commit {
            p.commit_msg_expanded = false;
            p.focused_ref_key = None;
        }
        p.detail.commit = commit;
        p.detail.parent = parent;
        p.detail.compare = None;
        p.checkpoints.active_diff = None;
        p.detail.row = None;
        p.detail.patch = Patch::default();
        self.tasks.cancel_lane(Lane::GitDiff);
        self.tasks.cancel_lane(Lane::GitBlame);
        let Some(idx) = commit else {
            // 变更模式直接复用状态快照，零 Git 调用，并取消陈旧的提交文件读取。
            self.tasks.cancel_lane(Lane::GitCommit);
            let files = p.status.changes.clone();
            let row = restore_file
                .as_ref()
                .and_then(|f| files.iter().position(|x| x == f))
                .or_else(|| (!files.is_empty()).then_some(0));
            p.detail.set_files(files);
            p.detail.row = row;
            p.files_scroll = UniformListScrollHandle::new();
            p.patch_scroll = UniformListScrollHandle::new();
            cx.notify();
            if let Some(r) = row {
                self.load_patch(r, ConflictView::default(), w, cx);
            }
            return;
        };
        let Some(target) = h.commits.get(idx).cloned() else {
            return;
        };
        let oid = target.oid.clone();
        let cache_key = FilesKey::Commit {
            repo: checkout.repo.clone(),
            oid: oid.clone(),
            parent,
        };
        if let Some(files) = self.git_cache.get_files(&cache_key) {
            self.tasks.cancel_lane(Lane::GitCommit);
            let row = restore_file
                .as_ref()
                .and_then(|f| files.iter().position(|x| x == f))
                .or_else(|| (!files.is_empty()).then_some(0));
            p.detail.set_files((*files).clone());
            p.detail.row = row;
            p.files_scroll = UniformListScrollHandle::new();
            p.patch_scroll = UniformListScrollHandle::new();
            if let Some(pos) = p.visible.iter().position(|i| *i == idx) {
                p.scroll.scroll_to_item(pos, ScrollStrategy::Nearest);
            }
            cx.notify();
            if let Some(r) = row {
                self.load_patch(r, ConflictView::default(), w, cx);
            }
            return;
        }
        p.detail.clear_files();
        if let Some(pos) = p.visible.iter().position(|i| *i == idx) {
            p.scroll.scroll_to_item(pos, ScrollStrategy::Nearest);
        }
        cx.notify();
        let catalog = self.session.catalog.clone();
        let dedup = Some(format!(
            "files:{}:{}:{parent}",
            checkout.git_dir.display(),
            oid.as_str()
        ));
        self.run_read(
            Lane::GitCommit,
            "读取变更文件",
            dedup,
            w,
            cx,
            move |db, cancel| {
                let reader = LocalWorkspace::with_cancel(db, catalog, cancel);
                let files = Arc::new(reader.changed(&checkout, &target, parent)?);
                Ok(Response::CommitFiles {
                    checkout,
                    commit: Some(idx),
                    commit_oid: Some(oid),
                    parent,
                    compare: None,
                    restore_file,
                    files,
                    mode: GitMode::History,
                }
                .outcome())
            },
        );
    }

    /// 点击具体文件只重新请求该文件的差异。
    pub(in crate::preview) fn git_patch(
        &mut self,
        row: usize,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.load_patch(row, ConflictView::default(), w, cx);
    }

    /// 切换未合并文件的比较版本与普通文件共用可取消的 `GitDiff` 通道。
    pub(in crate::preview) fn load_patch(
        &mut self,
        row: usize,
        conflict: ConflictView,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(p) = &mut self.git else { return };
        let Some(change) = p.detail.files.get(row).cloned() else {
            return;
        };
        let checkout = p.query.checkout.clone();
        let ignore_ws = p.layout.ignore_ws;
        let tab_width = self.app_prefs.git.default_tab_width.clamp(2, 8);
        let syntax_on = self.ui_state.git_syntax_highlight;
        p.detail.row = Some(row);
        p.files_scroll.scroll_to_item(row, ScrollStrategy::Nearest);
        self.tasks.cancel_lane(Lane::GitBlame);
        let working_stamp = if p.checkpoints.active_diff.is_none()
            && matches!(change.side, Side::Working | Side::Index | Side::New)
        {
            let target_path = if matches!(change.side, Side::Index) {
                Some(checkout.git_dir.join("index"))
            } else {
                self.session.profile.as_ref().map(|pr| {
                    pr.workspace
                        .root
                        .path
                        .join(&checkout.relative_path)
                        .join(&change.path)
                })
            };
            target_path.and_then(|fp| {
                let m = fp.symlink_metadata().ok()?;
                let ns = m
                    .modified()
                    .ok()?
                    .duration_since(std::time::UNIX_EPOCH)
                    .ok()?
                    .as_nanos() as i128;
                Some((m.len(), ns))
            })
        } else {
            None
        };
        let cached_opt = if p.checkpoints.active_diff.is_none() {
            if matches!(change.side, Side::Commit { .. }) {
                self.git_cache.get_patch(&checkout, &change, ignore_ws)
            } else if let Some(stamp) = working_stamp {
                self.git_cache
                    .get_working_patch(&checkout, &change, ignore_ws, stamp)
            } else {
                None
            }
        } else {
            None
        };
        if let Some(cached) = cached_opt {
            self.tasks.cancel_lane(Lane::GitDiff);
            let mut next = Patch::from_cached(cached);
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
                p.reflow(show_sign, syntax_on, tab_width, w, cx);
                if let Some(row_idx) = p.detail.patch.reveal_and_row_for_side_line(left, line_no) {
                    p.patch_scroll
                        .scroll_to_item_strict(row_idx, ScrollStrategy::Center);
                }
            }
            self.focus_if_active(w, cx);
            cx.notify();
            return;
        }
        let snapshot = p.snapshot.clone();
        let catalog = self.session.catalog.clone();
        let active_cp = p.checkpoints.active_diff.clone();
        let entry_opt = self.session.profile.as_ref().map(|pr| pr.workspace.clone());
        let cacheable = active_cp.is_none() && matches!(change.side, Side::Commit { .. });
        let dedup = Some(format!(
            "patch:{}:{}:{:?}:{:?}:{ignore_ws}:{}",
            checkout.git_dir.display(),
            change.path.display(),
            change.side,
            conflict,
            active_cp.is_some()
        ));
        cx.notify();
        self.run_read(
            Lane::GitDiff,
            "读取文件差异",
            dedup,
            w,
            cx,
            move |db, cancel| {
                let mut patch = if let (Some(cp_diff), Some(entry)) = (active_cp, entry_opt) {
                    let sides = db.read_checkpoint_sides(
                        &entry,
                        &cp_diff.repo,
                        &cp_diff.worktree_path,
                        &change,
                    );
                    Patch::from_sides(sides, &change, ignore_ws, tab_width)
                } else {
                    let reader = LocalWorkspace::with_cancel(db, catalog, cancel);
                    Patch::read_pair(&reader, &snapshot, &change, conflict, ignore_ws, tab_width)
                };
                if syntax_on {
                    patch.ensure_syntax_cache(syntax::Lang::from_path(&change.path));
                }
                Ok(Response::Patch {
                    checkout,
                    change,
                    row,
                    patch: Box::new(patch),
                    cacheable,
                    working_stamp,
                }
                .outcome())
            },
        );
    }

    /// 打开或切换至指定磁盘路径的关联工作树（自动核验归属同一物理仓）。
    pub(in crate::preview) fn open_worktree(
        &mut self,
        path: PathBuf,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(p) = &self.git else { return };
        let Some(primary) = self
            .session
            .profile
            .as_ref()
            .and_then(|prof| {
                prof.repositories
                    .iter()
                    .find(|co| co.repo == p.snapshot.checkout.repo)
            })
            .cloned()
        else {
            return;
        };
        self.open_repo_worktree(primary, path, w, cx);
    }

    /// 针对任意已登记主仓打开或切换其主检出或关联工作树（供空间总览等跨仓入口复用）。
    pub(in crate::preview) fn open_repo_worktree(
        &mut self,
        primary: CheckoutIdentity,
        path: PathBuf,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let primary_abs = self
            .session
            .profile
            .as_ref()
            .map(|prof| prof.workspace.root.path.join(&primary.relative_path));
        if primary_abs.as_deref() == Some(path.as_path()) || primary.relative_path == path {
            let q = self.query_for_checkout(primary);
            self.open_or_switch_git(q, w, cx);
            return;
        }
        // 若目标工作树已在页签中打开则直接切换。
        if let Some(p) = &self.git
            && let Some(existing) = p
                .tabs
                .iter()
                .find(|co| {
                    let abs = self
                        .session
                        .profile
                        .as_ref()
                        .map(|prof| prof.workspace.root.path.join(&co.relative_path));
                    abs.as_deref() == Some(path.as_path()) || co.relative_path == path
                })
                .cloned()
        {
            if existing == p.query.checkout {
                self.set_active_view(PrimaryView::Git, cx);
                self.focus_if_active(w, cx);
                cx.notify();
                return;
            }
            let q = self.query_for_checkout(existing);
            self.switch_git_tab(q, w, cx);
            return;
        }
        let catalog = self.session.catalog.clone();
        self.run_read(
            Lane::GitLocate,
            "核验并打开工作树",
            Some(format!("wt:{}", path.display())),
            w,
            cx,
            move |db, cancel| {
                let reader = LocalWorkspace::with_cancel(db, catalog, cancel);
                let checkout = reader.resolve_worktree(&primary, &path)?;
                Ok(Response::WorktreeResolved(checkout).outcome())
            },
        );
    }

    /// 按需读取仓库全部文件清单（基于当前选中提交或工作区索引）。
    pub(in crate::preview) fn load_repo_files(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let Some(p) = &mut self.git else { return };
        p.mode = GitMode::Files;
        self.request_repo_files(w, cx);
    }

    /// 批注文件列表与仓库预览共用同一只读文件树，不隐式切换当前差异视图。
    pub(in crate::preview) fn request_repo_files(
        &mut self,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(p) = &self.git else { return };
        let checkout = p.query.checkout.clone();
        let oid = p
            .detail
            .commit
            .and_then(|i| p.snapshot.commits.get(i))
            .map(|c| c.oid.clone())
            .or_else(|| p.snapshot.oid.clone());
        if p.repo_files.loaded && p.repo_files.loaded_oid == oid {
            cx.notify();
            return;
        }
        let catalog = self.session.catalog.clone();
        let dedup = Some(format!(
            "tree:{}:{}",
            checkout.git_dir.display(),
            oid.as_ref().map_or("working", Oid::as_str)
        ));
        cx.notify();
        self.run_read(
            Lane::GitTree,
            "读取仓库文件",
            dedup,
            w,
            cx,
            move |db, cancel| {
                let reader = LocalWorkspace::with_cancel(db, catalog, cancel);
                let files = Arc::new(reader.repo_files(&checkout, oid.as_ref())?);
                Ok(Response::RepoFiles {
                    checkout,
                    oid,
                    files,
                }
                .outcome())
            },
        );
    }

    /// 只读读取仓库全部文件视图中选中的单个文件。
    pub(in crate::preview) fn load_repo_file_preview(
        &mut self,
        path: PathBuf,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(p) = &mut self.git else { return };
        if p.annotations
            .preview_jump
            .as_ref()
            .is_some_and(|(fp, _)| fp != &path)
        {
            p.annotations.preview_jump = None;
        }
        p.mode = GitMode::Files;
        p.repo_files.selected = Some(path.clone());
        p.repo_files.preview = None;
        p.repo_files.selection.clear();
        p.repo_files.origins = Arc::new(vec![]);
        p.repo_files.annotate = false;
        let checkout = p.query.checkout.clone();
        let oid = p.repo_files.loaded_oid.clone();
        let catalog = self.session.catalog.clone();
        let syntax_on = self.ui_state.git_syntax_highlight;
        let tab_width = self.app_prefs.git.default_tab_width.clamp(2, 8);
        let dedup = Some(format!(
            "file:{}:{}:{}",
            checkout.git_dir.display(),
            oid.as_ref().map_or("working", Oid::as_str),
            path.display()
        ));
        cx.notify();
        self.run_read(
            Lane::GitFile,
            "读取文件内容",
            dedup,
            w,
            cx,
            move |db, cancel| {
                let reader = LocalWorkspace::with_cancel(db, catalog, cancel);
                let preview = reader.read_repo_file(&checkout, oid.as_ref(), &path)?;
                let preview_image = if crate::preview::image_support::is_preview_image_path(&path) {
                    let ext = path
                        .extension()
                        .and_then(|s| s.to_str())
                        .unwrap_or("")
                        .to_ascii_lowercase();
                    reader
                        .read_repo_file_bytes(
                            &checkout,
                            oid.as_ref(),
                            &path,
                            crate::preview::image_support::MAX_PREVIEW_IMAGE_BYTES as usize,
                        )
                        .ok()
                        .and_then(|bytes| {
                            let seed = format!(
                                "rf:{}:{}:{}",
                                checkout.git_dir.display(),
                                oid.as_ref().map_or("working", Oid::as_str),
                                path.display()
                            );
                            crate::preview::image_support::prepare_git_blob_image(
                                &seed, &ext, &bytes,
                            )
                        })
                } else {
                    None
                };
                let syntax_cache = if syntax_on {
                    let lang = syntax::Lang::from_path(&path);
                    if lang != syntax::Lang::Plain
                        && let Some(text) = preview.text.as_deref()
                    {
                        let expanded: Vec<String> = text
                            .lines()
                            .map(|raw| diff_selection::expand_tabs(raw, tab_width as usize))
                            .collect();
                        Some((
                            lang,
                            tab_width,
                            Arc::new(syntax::lex_lines(lang, &expanded)),
                        ))
                    } else {
                        None
                    }
                } else {
                    None
                };
                Ok(Response::RepoFilePreview {
                    checkout,
                    path,
                    preview,
                    syntax_cache,
                    preview_image,
                }
                .outcome())
            },
        );
    }

    /// 切换右侧/下方变动详情停靠位置并持久化。
    pub(in crate::preview) fn toggle_detail_bottom(&mut self, cx: &mut Context<Self>) {
        if let Some(p) = &mut self.git {
            p.layout.bottom = !p.layout.bottom;
            p.layout.focus_diff = false;
            self.persist_ui_state(cx);
            cx.notify();
        }
    }

    /// 拖拽交换左侧分组顺序并即时生效。
    pub(in crate::preview) fn reorder_ref_section(
        &mut self,
        from: &str,
        to: &str,
        _w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if from == to {
            return;
        }
        let mut order: Vec<String> = if self.ui_state.git_ref_order.is_empty() {
            DEFAULT_REF_GROUPS
                .iter()
                .map(|(k, _)| (*k).to_owned())
                .collect()
        } else {
            self.ui_state.git_ref_order.clone()
        };
        for (k, _) in DEFAULT_REF_GROUPS {
            if !order.iter().any(|x| x == k) {
                order.push((*k).to_owned());
            }
        }
        let Some(from_idx) = order.iter().position(|x| x == from) else {
            return;
        };
        let Some(to_idx) = order.iter().position(|x| x == to) else {
            return;
        };
        let item = order.remove(from_idx);
        order.insert(to_idx, item);
        self.ui_state.git_ref_order = order;
        self.persist_ui_state(cx);
        self.rebuild_ref_tree(cx);
    }

    /// 相对移动左侧分组。
    pub(in crate::preview) fn move_ref_section(
        &mut self,
        key: &str,
        delta: isize,
        _w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let mut order: Vec<String> = if self.ui_state.git_ref_order.is_empty() {
            DEFAULT_REF_GROUPS
                .iter()
                .map(|(k, _)| (*k).to_owned())
                .collect()
        } else {
            self.ui_state.git_ref_order.clone()
        };
        for (k, _) in DEFAULT_REF_GROUPS {
            if !order.iter().any(|x| x == k) {
                order.push((*k).to_owned());
            }
        }
        let Some(pos) = order.iter().position(|x| x == key) else {
            return;
        };
        let next = pos as isize + delta;
        if next >= 0 && (next as usize) < order.len() {
            order.swap(pos, next as usize);
            self.ui_state.git_ref_order = order;
            self.persist_ui_state(cx);
            self.rebuild_ref_tree(cx);
        }
    }

    /// 在右侧提交历史中定位指定工作树或引用的最新提交：内存命中即时居中选中，未命中则扩页或临时单分支只读加载。
    pub(in crate::preview) fn locate_ref_commit(
        &mut self,
        row_key: String,
        target_oid: Oid,
        anchor: Option<Anchor>,
        label: String,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let hit = {
            let Some(p) = &mut self.git else { return };
            p.snapshot.commits.iter().position(|c| c.oid == target_oid)
        };
        if let Some(idx) = hit {
            let mut cleared_filter = false;
            if let Some(p) = &mut self.git
                && !p.visible.contains(&idx)
            {
                if let Some(c) = p.snapshot.commits.get(idx)
                    && p.author.as_ref().is_some_and(|a| a != &c.author)
                {
                    p.author = None;
                    cleared_filter = true;
                }
                if !p.search.read(cx).value().is_empty() {
                    p.search.update(cx, |s, cx| s.set_value("", w, cx));
                    cleared_filter = true;
                }
                if p.found.take().is_some() {
                    cleared_filter = true;
                }
                p.filter(cx);
            }
            self.git_detail(Some(idx), 0, w, cx);
            if let Some(p) = &mut self.git {
                p.focused_ref_key = (!row_key.is_empty()).then_some(row_key);
                if let Some(pos) = p.visible.iter().position(|i| *i == idx) {
                    p.scroll.scroll_to_item(pos, ScrollStrategy::Center);
                }
            }
            let suffix = if cleared_filter {
                "（已清空提交筛选）"
            } else {
                ""
            };
            self.receipt = Some(format!(
                "已定位至「{label}」最新提交 {}{suffix}",
                target_oid.short()
            ));
            cx.notify();
            return;
        }
        let (base_query, current_len, can_expand_current) = {
            let Some(p) = &mut self.git else { return };
            p.focused_ref_key = (!row_key.is_empty()).then_some(row_key.clone());
            let expand = p.snapshot.has_more
                && p.snapshot.commits.len() < 2000
                && anchor
                    .as_ref()
                    .is_none_or(|a| refs::ref_included_in_query(&a.name, &p.query));
            (p.query.clone(), p.snapshot.commits.len(), expand)
        };
        let dedup = Some(format!(
            "locate:{}:{}",
            base_query.checkout.git_dir.display(),
            target_oid.as_str()
        ));
        self.tasks.cancel_lane(Lane::GitPageMore);
        self.tasks.cancel_lane(Lane::GitCommit);
        self.tasks.cancel_lane(Lane::GitDiff);
        self.tasks.cancel_lane(Lane::GitBlame);
        self.tasks.cancel_lane(Lane::GitSearch);
        let catalog = self.session.catalog.clone();
        let ref_prefs = self.ui_state.clone();
        let ws_key = self.workspace_key();
        let default_page_size = self.default_page_size();
        let focus_key = (!row_key.is_empty()).then_some(row_key);
        let short_oid = target_oid.short().to_owned();
        cx.notify();
        self.run_read(
            Lane::GitLocate,
            "定位最新提交",
            dedup,
            w,
            cx,
            move |db, cancel| {
                let reader = LocalWorkspace::with_cancel(db.clone(), catalog, cancel);
                let build_loaded = |query: Query,
                                    h: History,
                                    commit_oid: Oid,
                                    receipt: String|
                 -> io::Result<Outcome> {
                    let mut graph_state = GraphState::new();
                    let graph = graph_state.push_commits(&h.commits);
                    let max_lane = graph_state.max_lane();
                    let authors = compute_authors(&h.commits);
                    let (records, annotations) =
                        gitspace_workspace::facade::load_checkout_records_and_annotations(
                            &db,
                            &reader,
                            &h.checkout,
                            ws_key,
                        )?;
                    let managed_review = reader
                        .list_checkout_review_notes(&h.checkout)
                        .ok()
                        .flatten();
                    let tree = tree_with_prefs(&h, records.clone(), &ref_prefs);
                    Ok(Response::Loaded {
                        query: Box::new(query),
                        snapshot: Arc::new(h),
                        graph,
                        graph_state,
                        tree,
                        action_records: records,
                        authors,
                        max_lane,
                        location: Some(Location {
                            mode: GitMode::History,
                            commit: Some(commit_oid),
                            parent: 0,
                            file: None,
                        }),
                        annotations,
                        managed_review,
                        silent: false,
                        locate: Some(LocateHint {
                            ref_key: focus_key.clone(),
                            center_commit: true,
                            receipt: Some(receipt),
                        }),
                    }
                    .outcome())
                };
                if can_expand_current {
                    let mut q = base_query.for_refresh();
                    q.limit = (current_len + 800).clamp(1000, 2000);
                    q.resolve(&reader)?;
                    let h = reader.history_tips(&q.checkout, &q.tips(), q.limit)?;
                    q.validate(&h)?;
                    let effective_oid = anchor
                        .as_ref()
                        .filter(|a| a.name.starts_with("refs/"))
                        .and_then(|a| {
                            h.refs
                                .iter()
                                .find(|r| r.name == a.name)
                                .and_then(|r| r.commit.clone())
                        })
                        .unwrap_or_else(|| target_oid.clone());
                    if h.commits.iter().any(|c| c.oid == effective_oid) {
                        let shown_short = effective_oid.short().to_owned();
                        return build_loaded(
                            q,
                            h,
                            effective_oid,
                            format!("已扩页并定位至「{label}」最新提交 {shown_short}"),
                        );
                    }
                }
                if let Some(mut a) = anchor {
                    let mut q = Query::with_limit(base_query.checkout.clone(), default_page_size);
                    let mut effective_oid = target_oid.clone();
                    if a.name.starts_with("refs/") {
                        let resolved = reader
                            .resolve_ref_anchors(&q.checkout, std::slice::from_ref(&a.name))?;
                        if let Some((name, oid)) = resolved.into_iter().next() {
                            effective_oid = oid.clone();
                            a = Anchor { name, oid };
                        }
                    }
                    q.anchors = vec![a];
                    q.limit = default_page_size;
                    let h = reader.history_tips(&q.checkout, &q.tips(), q.limit)?;
                    q.validate(&h)?;
                    let shown_short = effective_oid.short().to_owned();
                    return build_loaded(
                        q,
                        h,
                        effective_oid,
                        format!("已临时切换至「{label}」视图并定位最新提交 {shown_short}"),
                    );
                }
                Ok(Response::LocateMissed(format!(
                    "工作树「{label}」处于游离提交 {short_oid}，不在当前已载入的 2000 条历史范围内"
                ))
                .outcome())
            },
        );
    }

    /// 按工作区最新的左侧分组排序与显隐配置在内存中同步重建引用树（零 Git/异步往返）。
    pub(in crate::preview) fn rebuild_ref_tree(&mut self, cx: &mut Context<Self>) {
        if let Some(p) = &mut self.git {
            p.tree = tree_with_prefs(&p.snapshot, p.action_records.clone(), &self.ui_state);
            p.tree_version = p.tree_version.wrapping_add(1);
            p.nav.filter(&p.tree, cx);
            cx.notify();
        }
    }

    /// 键盘移动、差异/文件选择复制（`⌘C` / `⌘A`）和单击使用相同的文件及提交选择逻辑。
    pub(in crate::preview) fn navigate_git(
        &mut self,
        event: &KeyDownEvent,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let key = event.keystroke.key.as_str();
        let mods = &event.keystroke.modifiers;
        if mods.platform && !mods.alt && !mods.control {
            match key {
                "c" => {
                    if self.git.as_ref().is_some_and(|p| p.mode == GitMode::Files) {
                        if self.copy_repo_file_selection(cx) {
                            cx.stop_propagation();
                        }
                        return;
                    }
                    if self.copy_diff_selection(false, cx) {
                        cx.stop_propagation();
                        return;
                    }
                    if let Some((line_no, text)) = self.git.as_ref().and_then(|p| {
                        p.detail.patch.selected_line.as_ref().map(|s| {
                            (
                                s.line_no,
                                p.detail
                                    .patch
                                    .line_raw_text(s.index)
                                    .unwrap_or_else(|| s.snippet.clone()),
                            )
                        })
                    }) {
                        self.copy_with_receipt(text, format!("已复制当前行 (L{line_no})"), cx);
                        cx.stop_propagation();
                    }
                    return;
                }
                "a" => {
                    if let Some(p) = &mut self.git {
                        if p.mode == GitMode::Files {
                            let lines: Vec<String> = p
                                .repo_files
                                .preview
                                .as_ref()
                                .filter(|prev| !prev.binary)
                                .and_then(|prev| prev.text.as_deref())
                                .map(|t| t.lines().map(str::to_owned).collect())
                                .unwrap_or_default();
                            if p.repo_files.selection.select_all(
                                &lines,
                                self.app_prefs.git.default_tab_width.clamp(2, 8) as usize,
                            ) {
                                cx.stop_propagation();
                                cx.notify();
                            }
                            return;
                        }
                        let split = p.layout.split.unwrap_or(false);
                        let actual_split = p.detail.patch.layout.map_or(split, |l| l.0);
                        if p.detail.patch.select_all(actual_split) {
                            cx.stop_propagation();
                            cx.notify();
                            return;
                        }
                    }
                    return;
                }
                _ => return,
            }
        }
        if mods.platform || mods.control || mods.alt {
            return;
        }
        let Some(p) = &self.git else { return };
        if key == "space" && p.mode == GitMode::Changes {
            if let Some(row) = p.detail.row {
                self.stage_file_row(row, w, cx);
            }
            return;
        }
        if matches!(key, "[" | "]") {
            self.jump_change(key == "]", cx);
            return;
        }
        if p.mode == GitMode::History && p.layout.detail_focus.is_focused(w) {
            let len = p.detail.files.len();
            if len == 0 {
                return;
            }
            let next = match key {
                "up" => p.detail.row.unwrap_or(0).saturating_sub(1),
                "down" => p.detail.row.map_or(0, |i| (i + 1).min(len - 1)),
                _ => return,
            };
            self.git_patch(next, w, cx);
            return;
        }
        let list_focus = p.layout.list_focus.clone();
        let is_full_search = p.mode == GitMode::History && p.full_search.is_some();
        let (current, len) = match p.mode {
            GitMode::History => {
                if let Some(fs) = &p.full_search {
                    (fs.selected, fs.commits.len())
                } else {
                    (
                        p.visible.iter().position(|i| Some(*i) == p.detail.commit),
                        p.visible.len(),
                    )
                }
            }
            GitMode::Changes => (p.detail.row, p.detail.files.len()),
            GitMode::Files => (
                p.repo_files
                    .selected
                    .as_ref()
                    .and_then(|sel| p.repo_files.filtered.iter().position(|x| x == sel)),
                p.repo_files.filtered.len(),
            ),
        };
        if len == 0 {
            return;
        }
        let next = match key {
            "up" => current.unwrap_or(0).saturating_sub(1),
            "down" => current.map_or(0, |i| (i + 1).min(len - 1)),
            _ => return,
        };
        if !list_focus.is_focused(w) {
            w.focus(&list_focus, cx);
        }
        match p.mode {
            GitMode::History => {
                if is_full_search {
                    self.select_full_search_commit(next, w, cx);
                } else {
                    self.git_detail(Some(p.visible[next]), 0, w, cx);
                }
            }
            GitMode::Changes => self.git_patch(next, w, cx),
            GitMode::Files => {
                if let Some(path) = p.repo_files.filtered.get(next).cloned() {
                    self.load_repo_file_preview(path, w, cx);
                }
            }
        }
    }

    /// 定位并选中指定提交号（用于 Blame 逐行作者点击跳转）。
    pub(in crate::preview) fn jump_to_commit(
        &mut self,
        oid: Oid,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let found = self
            .git
            .as_ref()
            .and_then(|p| p.snapshot.commits.iter().position(|c| c.oid == oid));
        if let Some(index) = found {
            self.git_detail(Some(index), 0, w, cx);
        } else {
            cx.write_to_clipboard(ClipboardItem::new_string(oid.as_str().to_owned()));
            self.receipt = Some(format!(
                "已复制提交号 {}，请载入更多历史或切换引用后定位",
                oid.short()
            ));
            cx.notify();
        }
    }

    /// 在「仓库文件」视图按需切换当前文件的逐行提交信息（Blame）。
    pub(in crate::preview) fn toggle_repo_file_origins(
        &mut self,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(p) = &mut self.git else { return };
        let Some(path) = p.repo_files.selected.clone() else {
            return;
        };
        if !p.repo_files.origins.is_empty() {
            p.repo_files.annotate = !p.repo_files.annotate;
            cx.notify();
            return;
        }
        let checkout = p.query.checkout.clone();
        let oid = p.repo_files.loaded_oid.clone();
        if let Some(id) = &oid
            && let Some(cached) = self.git_cache.get_origins(&checkout, id, &path)
        {
            p.repo_files.origins = cached;
            p.repo_files.annotate = true;
            cx.notify();
            return;
        }
        let catalog = self.session.catalog.clone();
        let dedup = Some(format!(
            "rf-blame:{}:{}:{:?}",
            checkout.git_dir.display(),
            path.display(),
            oid
        ));
        self.run_read(
            Lane::GitBlame,
            "读取文件逐行提交信息 (Blame)",
            dedup,
            w,
            cx,
            move |db, cancel| {
                let items = LocalWorkspace::with_cancel(db, catalog, cancel).file_origins(
                    &checkout,
                    oid.as_ref(),
                    &path,
                )?;
                Ok(Response::RepoFileOrigins {
                    checkout,
                    path,
                    oid,
                    origins: Arc::new(items),
                }
                .outcome())
            },
        );
    }

    /// 切换到历史页并拉取指定相对路径的完整提交历史（`git log --follow` 追踪重命名）。
    pub(in crate::preview) fn search_file_history(
        &mut self,
        path: &Path,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(p) = &mut self.git else { return };
        let checkout = p.query.checkout.clone();
        let path_buf = path.to_path_buf();
        p.mode = GitMode::History;
        p.detail.clear_files();
        p.detail.row = None;
        p.detail.patch = Patch::default();
        p.file_history = Some(FileHistoryState {
            path: path_buf.clone(),
            commits: Vec::new(),
            selected: None,
            loading: true,
        });
        let catalog = self.session.catalog.clone();
        let dedup = Some(format!(
            "file-hist:{}:{}",
            checkout.git_dir.display(),
            path_buf.display()
        ));
        cx.notify();
        self.run_read(
            Lane::GitSearch,
            "读取文件提交历史",
            dedup,
            w,
            cx,
            move |db, cancel| {
                let commits = LocalWorkspace::with_cancel(db, catalog, cancel)
                    .file_history(&checkout, &path_buf, 150)?;
                Ok(Response::FileHistory {
                    checkout,
                    path: path_buf,
                    commits,
                }
                .outcome())
            },
        );
    }

    /// 在文件提交历史视图选中某笔提交并自动打开目标文件差异。
    pub(in crate::preview) fn open_file_history_commit(
        &mut self,
        index: usize,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(p) = &mut self.git else { return };
        let Some(fh) = &mut p.file_history else {
            return;
        };
        let Some(commit) = fh.commits.get(index).cloned() else {
            return;
        };
        fh.selected = Some(index);
        let target_path = fh.path.clone();
        let checkout = p.query.checkout.clone();
        let catalog = self.session.catalog.clone();
        let dedup = Some(format!(
            "file-hist-commit:{}:{}",
            checkout.git_dir.display(),
            commit.oid.as_str()
        ));
        cx.notify();
        self.run_read(
            Lane::GitCommit,
            "读取该提交的文件变更",
            dedup,
            w,
            cx,
            move |db, cancel| {
                let files = LocalWorkspace::with_cancel(db, catalog, cancel)
                    .commit_files_for(&checkout, &commit, 0)?;
                Ok(Response::FileHistoryFiles {
                    checkout,
                    files,
                    target_path,
                }
                .outcome())
            },
        );
    }

    /// 返回当前工作区配置的远端获取/拉取分支同步范围。
    pub(in crate::preview) fn fetch_scope(&self) -> gitspace_domain::history::FetchScope {
        if self.ui_state.git_pull_all_branches {
            gitspace_domain::history::FetchScope::AllRemoteBranches
        } else {
            gitspace_domain::history::FetchScope::CurrentBranch
        }
    }

    /// 返回当前工作区配置的 Git 拉取整合策略（默认变基）。
    pub(in crate::preview) fn pull_strategy(&self) -> gitspace_domain::history::PullStrategy {
        self.ui_state.git_pull_strategy
    }

    /// 当前工作区是否启用了「纯净 Git 模式」（跳过仓库策略、人工验收保护与需求锁定）。
    pub(in crate::preview) fn git_pure_mode(&self) -> bool {
        self.ui_state.git_pure_mode
    }

    /// 切换推送弹窗中的选项开关后，以保留的 `push_options` 重新发起预检。
    pub(in crate::preview) fn repreview_push_action(
        &mut self,
        remote: String,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(p) = &mut self.git {
            p.action_modal.kind = GitAction::Push;
            p.action_modal.parameter = cx.new(|cx| InputState::new(w, cx).default_value(remote));
        }
        self.preview_action_inner(true, w, cx);
    }

    /// 只传送已选对象和参数。外部触发时重置推送强推选项，避免 Esc 关闭后泄漏。
    pub(in crate::preview) fn preview_action(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        self.preview_action_inner(false, w, cx);
    }

    /// 内部预检入口；`preserve_push_opts` 仅在推送弹窗内切换选项重算时为 `true`。
    pub(in crate::preview) fn preview_action_inner(
        &mut self,
        preserve_push_opts: bool,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !preserve_push_opts
            && let Some(p) = &mut self.git
            && p.action_modal.kind == GitAction::Push
        {
            p.action_modal.push_options.force_with_lease = false;
        }
        let Some(p) = &self.git else { return };
        let h = p.snapshot_with_status();
        let q = p.query.clone();
        let catalog = self.session.catalog.clone();
        let fetch_scope = self.fetch_scope();
        let pull_strategy = self.pull_strategy();
        let pure_git = self.git_pure_mode();
        let push_options = p.action_modal.push_options;
        let stash_options = p.action_modal.stash_options.clone();
        let rebase_messages = p.action_modal.rebase_messages.clone();
        let intent = Intent {
            action: p.action_modal.kind,
            parameter: if matches!(
                p.action_modal.kind,
                GitAction::CommitIndex | GitAction::AmendCommit
            ) {
                p.action_modal
                    .multiline
                    .clone()
                    .unwrap_or_else(|| p.action_modal.parameter.read(cx).value().to_string())
            } else {
                p.action_modal.parameter.read(cx).value().to_string()
            },
            commit: p
                .action_modal
                .target
                .clone()
                .or_else(|| p.detail.commit.map(|i| h.commits[i].oid.clone())),
        };
        let co_write = q.checkout.clone();
        let co_for_bg = co_write.clone();
        let transfer = gitspace_domain::history::RemoteTransferOptions {
            fetch_prune: self.app_prefs.git.fetch_prune,
            fetch_tags: self.app_prefs.git.fetch_tags,
            pull_autostash: self.app_prefs.git.pull_autostash,
            push_follow_tags: self.app_prefs.git.push_follow_tags,
        };
        self.run_repo_write(&co_write, "复核引用和权限", w, cx, move |db| {
            let reader = LocalWorkspace::new(db, catalog);
            let options = gitspace_workspace::ActionPlanOptions {
                fetch_scope,
                pull_strategy,
                push_options,
                transfer,
                stash_options,
                rebase_messages,
                pure_git,
            };
            let tips = q.tips();
            match reader.prepare_action_with(
                h.clone(),
                tips.clone(),
                q.limit,
                intent.clone(),
                options.clone(),
            ) {
                Ok(plan) => Ok(Response::Impact(Box::new(plan)).outcome()),
                Err(e)
                    if e.to_string()
                        .contains("仓库状态或引用已变化，请先刷新再预览") =>
                {
                    let fresh = reader.history_tips(&co_for_bg, &tips, q.limit)?;
                    let same_core =
                        fresh.head == h.head && fresh.oid == h.oid && fresh.status == h.status;
                    let ref_target_changed = match intent.action {
                        GitAction::DeleteBranch | GitAction::Switch => {
                            let name = format!("refs/heads/{}", intent.parameter);
                            let old_r = h.refs.iter().find(|r| r.name == name).map(|r| &r.oid);
                            let new_r = fresh.refs.iter().find(|r| r.name == name).map(|r| &r.oid);
                            old_r != new_r
                        }
                        GitAction::DeleteTag => {
                            let name = format!("refs/tags/{}", intent.parameter);
                            let old_r = h.refs.iter().find(|r| r.name == name).map(|r| &r.oid);
                            let new_r = fresh.refs.iter().find(|r| r.name == name).map(|r| &r.oid);
                            old_r != new_r
                        }
                        GitAction::ApplyStash | GitAction::PopStash | GitAction::DropStash => {
                            let old_s = h
                                .stashes
                                .iter()
                                .find(|s| s.selector == intent.parameter)
                                .map(|s| &s.oid);
                            let new_s = fresh
                                .stashes
                                .iter()
                                .find(|s| s.selector == intent.parameter)
                                .map(|s| &s.oid);
                            old_s != new_s
                        }
                        GitAction::Pull => {
                            let old_u = h.status.upstream.as_ref().and_then(|up| {
                                h.refs
                                    .iter()
                                    .find(|r| r.name == format!("refs/remotes/{up}"))
                                    .map(|r| &r.oid)
                            });
                            let new_u = fresh.status.upstream.as_ref().and_then(|up| {
                                fresh
                                    .refs
                                    .iter()
                                    .find(|r| r.name == format!("refs/remotes/{up}"))
                                    .map(|r| &r.oid)
                            });
                            old_u != new_u
                        }
                        _ => false,
                    };
                    if same_core && !ref_target_changed {
                        let plan = reader.prepare_action_with(
                            Arc::new(fresh),
                            tips,
                            q.limit,
                            intent,
                            options,
                        )?;
                        Ok(Response::Impact(Box::new(plan)).outcome())
                    } else {
                        Ok(Response::SnapshotStaleRefresh {
                            checkout: co_for_bg,
                            message:
                                "检测到仓库状态或引用已变化，已自动刷新，请核对最新变更后再操作"
                                    .into(),
                        }
                        .outcome())
                    }
                }
                Err(e) => Err(e),
            }
        });
    }

    /// 原计划消费一次；成功时复用同次后态快照原地刷新，失败仍触发完整重读以核对现场。
    pub(in crate::preview) fn run_action(
        &mut self,
        plan: ActionPlan,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let catalog = self.session.catalog.clone();
        let action = plan.preview().intent.action;
        let index_only = matches!(
            action,
            GitAction::Stage | GitAction::Unstage | GitAction::StageAll | GitAction::UnstageAll
        );
        let Some(page) = self.git.as_ref() else {
            return;
        };
        let checkout = page.query.checkout.clone();
        let refresh_query = (!index_only).then(|| page.query.for_refresh());
        let prev_location = (!index_only).then(|| page.location());
        let ref_prefs = self.ui_state.clone();
        let ws_key = self.workspace_key();
        let affected_path = matches!(action, GitAction::Stage | GitAction::Unstage)
            .then(|| PathBuf::from(plan.preview().intent.parameter.clone()));
        let was_staged = match action {
            GitAction::Stage | GitAction::StageAll => Some(true),
            GitAction::Unstage | GitAction::UnstageAll => Some(false),
            _ => None,
        };
        let co_write = checkout.clone();
        self.run_repo_write(&co_write, "持锁复核并执行 Git", w, cx, move |db| {
            let reader = LocalWorkspace::new(db.clone(), catalog);
            let mut resolved_query: Option<Query> = None;
            let exec_res = reader.execute_action_with_after(&plan, |r, succeeded| {
                if !succeeded || index_only {
                    return None;
                }
                let mut q = refresh_query.clone()?;
                if q.resolve(r).is_err() {
                    return None;
                }
                let h = match r.history_tips(&q.checkout, &q.tips(), q.limit) {
                    Ok(h) => h,
                    Err(_) => return None,
                };
                if q.validate(&h).is_err() {
                    return None;
                }
                resolved_query = Some(q);
                Some(Ok(h))
            });
            match exec_res {
                Ok((msg, after_history)) => {
                    if index_only {
                        return Ok(Response::StatusRefreshed {
                            checkout,
                            status: after_history.status,
                            message: msg,
                            affected_path,
                            was_staged,
                        }
                        .outcome());
                    }
                    if let Some(q) = resolved_query
                        && let Ok(loaded) = assemble_loaded_response(
                            &db,
                            &reader,
                            q,
                            Arc::new(after_history),
                            prev_location,
                            ws_key,
                            &ref_prefs,
                            false,
                            None,
                        )
                    {
                        return Ok(Response::ExecutedLoaded {
                            checkout,
                            message: msg,
                            loaded: Box::new(loaded),
                        }
                        .outcome());
                    }
                    Ok(Response::Executed {
                        checkout,
                        result: Ok(msg),
                    }
                    .outcome())
                }
                Err(e) => Ok(Response::Executed {
                    checkout,
                    result: Err(e.to_string()),
                }
                .outcome()),
            }
        })
    }

    /// 先丢弃当前检出全部未提交变更（保留 `.gitignore` 忽略项），再沿完整审计链路执行拉取。
    pub(in crate::preview) fn discard_all_and_pull(
        &mut self,
        remote: String,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(p) = &self.git else { return };
        let co = p.query.checkout.clone();
        let tips = p.query.tips();
        let limit = p.query.limit;
        let catalog = self.session.catalog.clone();
        let fetch_scope = self.fetch_scope();
        let pull_strategy = self.pull_strategy();
        let pure_git = self.git_pure_mode();
        let co_write = co.clone();
        self.run_repo_write(
            &co_write,
            "丢弃未提交变更并拉取",
            w,
            cx,
            move |db| {
                let reader = LocalWorkspace::new(db, catalog);
                match reader.discard_all_and_pull_with_mode(
                    &co,
                    &remote,
                    &tips,
                    limit,
                    fetch_scope,
                    pull_strategy,
                    pure_git,
                ) {
                    Ok(msg) => Ok(Response::Executed {
                        checkout: co,
                        result: Ok(msg),
                    }
                    .outcome()),
                    Err(e) => Ok(Response::Executed {
                        checkout: co,
                        result: Err(e.to_string()),
                    }
                    .outcome()),
                }
            },
        );
    }

    /// 自动储藏当前未提交变更（含未跟踪文件），执行审计拉取并在成功后恢复储藏。
    pub(in crate::preview) fn auto_stash_and_pull(
        &mut self,
        remote: String,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(p) = &self.git else { return };
        let co = p.query.checkout.clone();
        let tips = p.query.tips();
        let limit = p.query.limit;
        let catalog = self.session.catalog.clone();
        let fetch_scope = self.fetch_scope();
        let pull_strategy = self.pull_strategy();
        let pure_git = self.git_pure_mode();
        let co_write = co.clone();
        self.run_repo_write(&co_write, "自动储藏并拉取", w, cx, move |db| {
            let reader = LocalWorkspace::new(db, catalog);
            match reader.auto_stash_and_pull_with_mode(
                &co,
                &remote,
                &tips,
                limit,
                fetch_scope,
                pull_strategy,
                pure_git,
            ) {
                Ok(msg) => Ok(Response::Executed {
                    checkout: co,
                    result: Ok(msg),
                }
                .outcome()),
                Err(e) => Ok(Response::Executed {
                    checkout: co,
                    result: Err(e.to_string()),
                }
                .outcome()),
            }
        });
    }

    /// 异步读取指定储藏（`stash@{N}`）变更列表后打开只读预览弹窗。
    pub(in crate::preview) fn open_stash_preview(
        &mut self,
        selector: String,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(p) = &self.git else { return };
        let co = p.query.checkout.clone();
        let catalog = self.session.catalog.clone();
        let dedup = Some(format!("stash-preview:{}:{selector}", co.git_dir.display()));
        self.run_read(
            Lane::GitLocate,
            "读取储藏文件预览",
            dedup,
            w,
            cx,
            move |db, _| {
                let changes = LocalWorkspace::new(db, catalog).preview_stash(&co, &selector)?;
                Ok(Response::StashPreviewLoaded {
                    checkout: co,
                    selector,
                    changes,
                }
                .outcome())
            },
        );
    }

    /// 展示指定储藏的只读文件变更列表弹窗。
    pub(in crate::preview) fn show_stash_preview_dialog(
        &mut self,
        checkout: CheckoutIdentity,
        selector: String,
        changes: Vec<Change>,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self
            .git
            .as_ref()
            .is_some_and(|p| Self::same_checkout(&p.query.checkout, &checkout))
        {
            return;
        }
        let title = format!("储藏内容预览 · {selector}（{} 项变更）", changes.len());
        w.open_dialog(cx, move |dialog, _, cx| {
            let t = cx.theme();
            let mut body_inner = v_flex().w_full().min_w_0();
            if changes.is_empty() {
                body_inner =
                    body_inner.child(shell::empty("archive", "该储藏没有文件差异", "", cx));
            } else {
                for (i, c) in changes.iter().enumerate() {
                    let (badge_color, name_color, _) = view::git_change_style(c.code, cx);
                    body_inner = body_inner.child(
                        h_flex()
                            .id(("stash-pv-row", i))
                            .w_full()
                            .min_w_0()
                            .flex_shrink_0()
                            .h(px(28.))
                            .px_2p5()
                            .gap_2()
                            .items_center()
                            .when(i > 0, |r| {
                                r.border_t_1().border_color(t.border.opacity(0.45))
                            })
                            .child(
                                shell::icon(shell::file_icon(&c.path))
                                    .size(px(13.))
                                    .flex_shrink_0(),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .text_xs()
                                    .text_color(name_color)
                                    .child(match &c.previous {
                                        Some(old) => {
                                            format!("{} → {}", old.display(), c.path.display())
                                        }
                                        None => c.path.display().to_string(),
                                    }),
                            )
                            .child(
                                div()
                                    .px_1p5()
                                    .rounded(px(4.))
                                    .bg(badge_color.opacity(0.14))
                                    .text_color(badge_color)
                                    .text_xs()
                                    .child(c.code.to_string()),
                            ),
                    );
                }
            }
            let body = div()
                .id("stash-preview-body")
                .w_full()
                .max_h(px(360.))
                .overflow_y_scroll()
                .overflow_x_hidden()
                .child(body_inner);
            dialog
                .w(px(580.))
                .title(title.clone())
                .child(
                    div()
                        .rounded_md()
                        .border_1()
                        .border_color(t.border)
                        .bg(shell::elevated_bg(cx))
                        .child(body),
                )
                .footer(
                    DialogFooter::new().child(
                        Button::new("stash-pv-close")
                            .small()
                            .label("关闭")
                            .on_click(|_, w, cx| w.close_dialog(cx)),
                    ),
                )
        });
    }

    /// 打开结构化「储藏修改」对话框（支持自定义说明 `-m`、包含未跟踪 `-u` 与 `--keep-index`）。
    pub(in crate::preview) fn open_stash_save_dialog(
        &mut self,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(p) = &self.git else { return };
        let has_untracked = p
            .snapshot
            .status
            .changes
            .iter()
            .any(|c| c.side == Side::New);
        let msg_input = cx.new(|cx| InputState::new(w, cx).placeholder("可选：填写储藏说明 (-m)"));
        let include_untracked = cx.new(|_| has_untracked);
        let keep_index = cx.new(|_| true);
        let owner = cx.weak_entity();
        let ticket = self.ticket;
        w.open_dialog(cx, move |dialog, _, cx| {
            let t = cx.theme();
            let u_on = *include_untracked.read(cx);
            let k_on = *keep_index.read(cx);
            let st_u = include_untracked.clone();
            let st_k = keep_index.clone();
            let st_u_ok = include_untracked.clone();
            let st_k_ok = keep_index.clone();
            let msg_ok = msg_input.clone();
            let o_ok = owner.clone();
            dialog
                .w(px(480.))
                .title("储藏修改")
                .child(
                    v_flex()
                        .w_full()
                        .gap_3()
                        .child(
                            v_flex()
                                .gap_1()
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(t.muted_foreground)
                                        .child("储藏说明（可选）"),
                                )
                                .child(Input::new(&msg_input).small()),
                        )
                        .child(
                            h_flex()
                                .w_full()
                                .items_center()
                                .justify_between()
                                .child(div().text_xs().child("包含未跟踪文件 (-u)"))
                                .child(
                                    Button::new("stash-opt-u")
                                        .xsmall()
                                        .when(u_on, |b| b.primary())
                                        .when(!u_on, |b| b.outline())
                                        .label(if u_on { "已开启" } else { "关闭" })
                                        .on_click(move |_, w, cx| {
                                            st_u.update(cx, |v, cx| {
                                                *v = !*v;
                                                cx.notify();
                                            });
                                            w.refresh();
                                        }),
                                ),
                        )
                        .child(
                            h_flex()
                                .w_full()
                                .items_center()
                                .justify_between()
                                .child(div().text_xs().child("保留暂存区条目 (--keep-index)"))
                                .child(
                                    Button::new("stash-opt-k")
                                        .xsmall()
                                        .when(k_on, |b| b.primary())
                                        .when(!k_on, |b| b.outline())
                                        .label(if k_on { "已开启" } else { "关闭" })
                                        .on_click(move |_, w, cx| {
                                            st_k.update(cx, |v, cx| {
                                                *v = !*v;
                                                cx.notify();
                                            });
                                            w.refresh();
                                        }),
                                ),
                        ),
                )
                .footer(
                    DialogFooter::new()
                        .child(
                            Button::new("stash-cancel")
                                .small()
                                .ghost()
                                .label("取消")
                                .on_click(|_, w, cx| w.close_dialog(cx)),
                        )
                        .child(
                            Button::new("stash-preview")
                                .small()
                                .primary()
                                .label("核对影响并储藏")
                                .on_click(move |_, w, cx| {
                                    let message = msg_ok.read(cx).value().trim().to_owned();
                                    let inc_u = *st_u_ok.read(cx);
                                    let keep_i = *st_k_ok.read(cx);
                                    w.close_dialog(cx);
                                    let _ = o_ok.update(cx, |v, cx| {
                                        if v.ticket == ticket {
                                            if let Some(p) = &mut v.git {
                                                p.action_modal.kind = GitAction::SaveStash;
                                                p.action_modal.target = None;
                                                p.action_modal.multiline = None;
                                                p.action_modal.parameter =
                                                    cx.new(|cx| InputState::new(w, cx));
                                                p.action_modal.stash_options =
                                                    gitspace_domain::history::StashOptions {
                                                        message,
                                                        include_untracked: inc_u,
                                                        keep_index: keep_i,
                                                    };
                                            }
                                            v.preview_action(w, cx);
                                        }
                                    });
                                }),
                        ),
                )
        });
    }

    /// 打开结构化「创建工作树」对话框（分支名 + 自动联动相对目录 + 可选基线）。
    pub(in crate::preview) fn open_worktree_add_dialog(
        &mut self,
        base: Option<Oid>,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let branch_input = cx.new(|cx| InputState::new(w, cx).placeholder("例如 feat/my-task"));
        let path_input = cx.new(|cx| {
            InputState::new(w, cx)
                .placeholder(".worktrees/<slug>")
                .default_value(".worktrees/new-task")
        });
        let base_label = base
            .as_ref()
            .map(|o| o.short().to_owned())
            .unwrap_or_else(|| "当前 HEAD".to_owned());
        let owner = cx.weak_entity();
        let ticket = self.ticket;
        w.open_dialog(cx, move |dialog, _, cx| {
            let t = cx.theme();
            let br_ok = branch_input.clone();
            let pt_ok = path_input.clone();
            let o_ok = owner.clone();
            let base_ok = base.clone();
            dialog
                .w(px(500.))
                .title("创建隔离工作树")
                .child(
                    v_flex()
                        .w_full()
                        .gap_3()
                        .child(
                            h_flex()
                                .gap_2()
                                .items_center()
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(t.muted_foreground)
                                        .child("基线提交"),
                                )
                                .child(shell::badge(base_label.clone(), shell::Tone::Neutral, cx)),
                        )
                        .child(
                            v_flex()
                                .gap_1()
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(t.muted_foreground)
                                        .child("新分支名称"),
                                )
                                .child(Input::new(&branch_input).small()),
                        )
                        .child(
                            v_flex()
                                .gap_1()
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(t.muted_foreground)
                                        .child("目标相对路径"),
                                )
                                .child(Input::new(&path_input).small()),
                        ),
                )
                .footer(
                    DialogFooter::new()
                        .child(
                            Button::new("wt-add-cancel")
                                .small()
                                .ghost()
                                .label("取消")
                                .on_click(|_, w, cx| w.close_dialog(cx)),
                        )
                        .child(
                            Button::new("wt-add-ok")
                                .small()
                                .primary()
                                .label("核对影响并创建")
                                .on_click(move |_, w, cx| {
                                    let br = br_ok.read(cx).value().trim().to_owned();
                                    let rel_raw = pt_ok.read(cx).value().trim().to_owned();
                                    let rel =
                                        if rel_raw.is_empty() || rel_raw == ".worktrees/new-task" {
                                            let slug = br.replace('/', "-");
                                            format!(".worktrees/{slug}")
                                        } else {
                                            rel_raw
                                        };
                                    let param = format!("{rel}|{br}");
                                    w.close_dialog(cx);
                                    let b = base_ok.clone();
                                    let _ = o_ok.update(cx, |v, cx| {
                                        if v.ticket == ticket {
                                            v.choose_action(
                                                GitAction::WorktreeAdd,
                                                b,
                                                Some(&param),
                                                w,
                                                cx,
                                            );
                                        }
                                    });
                                }),
                        ),
                )
        });
    }

    /// 决策 1A：打开「将主检出未提交变更迁移至新工作树」弹窗。
    pub(in crate::preview) fn open_migrate_worktree_dialog(
        &mut self,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(p) = &self.git else { return };
        let co = p.query.checkout.clone();
        let total = p.status.changes.len();
        let branch_input = cx.new(|cx| {
            InputState::new(w, cx)
                .placeholder("例如 feat/migrate-wip")
                .default_value("feat/migrate-wip")
        });
        let path_input = cx.new(|cx| {
            InputState::new(w, cx)
                .placeholder(".worktrees/feat-migrate-wip")
                .default_value(".worktrees/feat-migrate-wip")
        });
        let owner = cx.weak_entity();
        let ticket = self.ticket;
        w.open_dialog(cx, move |dialog, _, cx| {
            let t = cx.theme();
            let br_ok = branch_input.clone();
            let pt_ok = path_input.clone();
            let o_ok = owner.clone();
            let co_ok = co.clone();
            dialog
                .w(px(520.))
                .title("迁移主检出变更至新工作树")
                .child(
                    v_flex()
                        .w_full()
                        .gap_3()
                        .child(shell::dialog_notice(
                            "shield-alert",
                            format!(
                                "将执行「储藏 {total} 项变更 → 新建工作树与分支 → 弹出储藏」。若新建失败自动回滚；若恢复冲突将保留储藏以防丢失。"
                            ),
                            shell::Tone::Warning,
                            cx,
                        ))
                        .child(
                            v_flex()
                                .gap_1()
                                .child(div().text_xs().text_color(t.muted_foreground).child("新分支名称"))
                                .child(Input::new(&branch_input).small()),
                        )
                        .child(
                            v_flex()
                                .gap_1()
                                .child(div().text_xs().text_color(t.muted_foreground).child("工作树相对路径"))
                                .child(Input::new(&path_input).small()),
                        ),
                )
                .footer(
                    DialogFooter::new()
                        .child(
                            Button::new("mig-wt-cancel")
                                .small()
                                .ghost()
                                .label("取消")
                                .on_click(|_, w, cx| w.close_dialog(cx)),
                        )
                        .child(
                            Button::new("mig-wt-ok")
                                .small()
                                .primary()
                                .label("立即迁移至新工作树")
                                .on_click(move |_, w, cx| {
                                    let br = br_ok.read(cx).value().trim().to_owned();
                                    let rel_raw = pt_ok.read(cx).value().trim().to_owned();
                                    let rel = if rel_raw.is_empty() || rel_raw == ".worktrees/feat-migrate-wip" {
                                        format!(".worktrees/{}", br.replace('/', "-"))
                                    } else {
                                        rel_raw
                                    };
                                    w.close_dialog(cx);
                                    let co_run = co_ok.clone();
                                    let _ = o_ok.update(cx, |v, cx| {
                                        if v.ticket != ticket {
                                            return;
                                        }
                                        let catalog = v.session.catalog.clone();
                                        let pure_git = v.git_pure_mode();
                                        let co_write = co_run.clone();
                                        let rel_path = PathBuf::from(rel);
                                        v.run_repo_write(&co_write, "迁移变更至新工作树", w, cx, move |db| {
                                            let res = LocalWorkspace::new(db, catalog)
                                                .migrate_dirty_to_worktree_with_mode(&co_run, &br, &rel_path, pure_git)?;
                                            Ok(Response::WorktreeMigrated {
                                                checkout: res.checkout,
                                                message: res.message,
                                            }
                                            .outcome())
                                        });
                                    });
                                }),
                        ),
                )
        });
    }

    /// 为当前隔离工作树按已激活策略补齐 `init.copy` / `init.link` 初始化配置文件（不覆盖已有文件）。
    pub(in crate::preview) fn sync_worktree_init_files(
        &mut self,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(p) = &self.git else { return };
        let co = p.snapshot.checkout.clone();
        let catalog = self.session.catalog.clone();
        let co_write = co.clone();
        self.run_repo_write(&co_write, "同步初始化配置文件", w, cx, move |db| {
            let report = LocalWorkspace::new(db, catalog).sync_worktree_init_files(&co)?;
            let msg = if report.is_empty() {
                "当前仓库未配置初始化复制/软链白名单（init.copy / init.link），可在「设置 → 分支与工作树」中配置".to_owned()
            } else {
                report
                    .summary()
                    .unwrap_or_else(|| "已完成初始化配置文件检查".to_owned())
            };
            Ok(Response::Executed {
                checkout: co,
                result: Ok(msg),
            }
            .outcome())
        });
    }

    /// 采用冲突文件的当前侧或对方侧并标记已解决。
    pub(in crate::preview) fn resolve_conflict_side(
        &mut self,
        path: PathBuf,
        side: &'static str,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(p) = &self.git else { return };
        let co = p.snapshot.checkout.clone();
        let catalog = self.session.catalog.clone();
        let label = if side == "ours" {
            "采用当前侧解决冲突"
        } else {
            "采用对方侧解决冲突"
        };
        let co_write = co.clone();
        let pure_git = self.git_pure_mode();
        self.run_repo_write(&co_write, label, w, cx, move |db| {
            LocalWorkspace::new(db, catalog)
                .resolve_conflict_side_with_mode(&co, &path, side, pure_git)?;
            Ok(Response::Executed {
                checkout: co,
                result: Ok(format!(
                    "已按{}处理并暂存 {}",
                    if side == "ours" {
                        "当前侧"
                    } else {
                        "对方侧"
                    },
                    path.display()
                )),
            }
            .outcome())
        });
    }

    /// 受控执行进行中 Git 操作的继续、跳过、中止或仅清理状态标记（无论成败均刷新快照）。
    pub(in crate::preview) fn control_git_operation(
        &mut self,
        op_label: String,
        action: gitspace_workspace::OperationAction,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(p) = &self.git else { return };
        let co = p.snapshot.checkout.clone();
        let catalog = self.session.catalog.clone();
        let toolchain = self.load_workspace_toolchain();
        let label: &'static str = match action {
            gitspace_workspace::OperationAction::Continue => "继续进行中的 Git 操作",
            gitspace_workspace::OperationAction::ContinueAllowEmpty => "保留空提交并继续",
            gitspace_workspace::OperationAction::Skip => "跳过当前提交",
            gitspace_workspace::OperationAction::Abort => {
                if op_label == "二分定位" {
                    "退出二分定位"
                } else {
                    "中止进行中的 Git 操作"
                }
            }
            gitspace_workspace::OperationAction::Quit => "清理 Git 操作状态标记",
        };
        let co_write = co.clone();
        let pure_git = self.git_pure_mode();
        self.run_repo_write(&co_write, label, w, cx, move |db| {
            let res = LocalWorkspace::new(db, catalog)
                .control_git_operation_with_mode(&co, action, Some(&toolchain), pure_git)
                .map_err(|e| e.to_string());
            Ok(Response::Executed {
                checkout: co,
                result: res,
            }
            .outcome())
        });
    }

    /// 删除/修改冲突中一键删除文件并标记已解决。
    pub(in crate::preview) fn resolve_conflict_delete(
        &mut self,
        path: PathBuf,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(p) = &self.git else { return };
        let co = p.snapshot.checkout.clone();
        let catalog = self.session.catalog.clone();
        let co_write = co.clone();
        let pure_git = self.git_pure_mode();
        self.run_repo_write(
            &co_write,
            "删除冲突文件并标记已解决",
            w,
            cx,
            move |db| {
                LocalWorkspace::new(db, catalog)
                    .resolve_conflict_delete_with_mode(&co, &path, pure_git)?;
                Ok(Response::Executed {
                    checkout: co,
                    result: Ok(format!("已删除并标记已解决 {}", path.display())),
                }
                .outcome())
            },
        );
    }

    /// 打开三方冲突工作台弹窗：展示 Base/Ours/Theirs 阶段状态、删除/修改引导、逐块采纳卡片与实时合并结果编辑器。
    /// 异步读取三方冲突快照（Base / Ours / Theirs / Working）后打开冲突工作台弹窗。
    pub(in crate::preview) fn open_conflict_editor(
        &mut self,
        path: PathBuf,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(p) = &self.git else { return };
        let co = p.snapshot.checkout.clone();
        let op_external = p.status.operation_external;
        let catalog = self.session.catalog.clone();
        let dedup = Some(format!(
            "conflict-editor:{}:{}",
            co.git_dir.display(),
            path.display()
        ));
        self.run_read(
            Lane::GitLocate,
            "读取三方冲突内容",
            dedup,
            w,
            cx,
            move |db, _| {
                let three_way =
                    LocalWorkspace::new(db, catalog).read_conflict_three_way(&co, &path)?;
                Ok(Response::ConflictEditorLoaded {
                    checkout: co,
                    path,
                    op_external,
                    three_way: Box::new(three_way),
                }
                .outcome())
            },
        );
    }

    /// 展示三方冲突工作台弹窗。
    pub(in crate::preview) fn show_conflict_editor_dialog(
        &mut self,
        co: CheckoutIdentity,
        path: PathBuf,
        op_external: bool,
        three_way: gitspace_workspace::ConflictThreeWay,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self
            .git
            .as_ref()
            .is_some_and(|p| Self::same_checkout(&p.query.checkout, &co))
        {
            return;
        }
        let is_delete_modify =
            !three_way.has_ours || !three_way.has_theirs || three_way.working.is_none();
        let initial = three_way.working.clone().unwrap_or_default();
        let editor = cx.new(|cx| {
            gpui_kit::component::input::EditorState::new(w, cx)
                .line_number(true)
                .default_value(initial)
        });
        let title = format!("三方冲突工作台 · {}", path.display());
        let owner = cx.weak_entity();
        let ticket = self.ticket;
        let has_base = three_way.has_base;
        let has_ours = three_way.has_ours;
        let has_theirs = three_way.has_theirs;
        let bin_or_big = three_way.binary_or_oversize;
        w.open_dialog(cx, move |dialog, _, cx| {
            let t = cx.theme();
            let live_text = editor.read(cx).value().to_string();
            let hunks = gitspace_domain::review::parse_conflict_hunks(&live_text);
            let remaining = hunks.len();
            let has_any = has_conflict_markers(&live_text);
            let ed_ours = editor.clone();
            let ed_theirs = editor.clone();
            let ed_both = editor.clone();
            let ed_next = editor.clone();
            let ed_save = editor.clone();
            let ed_mark = editor.clone();
            let o1 = owner.clone();
            let o2 = owner.clone();
            let o_dm_ours = owner.clone();
            let o_dm_theirs = owner.clone();
            let o_dm_del = owner.clone();
            let p1 = path.clone();
            let p2 = path.clone();
            let p_dm1 = path.clone();
            let p_dm2 = path.clone();
            let p_dm3 = path.clone();
            let co1 = co.clone();
            let co2 = co.clone();

            let stage_bar = h_flex()
                .w_full()
                .pb_2()
                .gap_2()
                .items_center()
                .child(shell::badge(
                    if has_base { "基线 (Base) · 存在" } else { "基线 (Base) · 无" },
                    if has_base { shell::Tone::Neutral } else { shell::Tone::Warning },
                    cx,
                ))
                .child(shell::badge(
                    if has_ours { "当前侧 (Ours) · 存在" } else { "当前侧 (Ours) · 已删除" },
                    if has_ours { shell::Tone::Success } else { shell::Tone::Danger },
                    cx,
                ))
                .child(shell::badge(
                    if has_theirs { "对方侧 (Theirs) · 存在" } else { "对方侧 (Theirs) · 已删除" },
                    if has_theirs { shell::Tone::Primary } else { shell::Tone::Danger },
                    cx,
                ))
                .when(bin_or_big, |r| {
                    r.child(shell::badge("含二进制或超限内容", shell::Tone::Warning, cx))
                });

            let dm_banner = is_delete_modify.then(|| {
                h_flex()
                    .w_full()
                    .mb_2()
                    .px_2p5()
                    .py_2()
                    .gap_2()
                    .items_center()
                    .rounded_md()
                    .border_1()
                    .border_color(t.warning.opacity(0.35))
                    .bg(t.warning.opacity(0.08))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_xs()
                            .text_color(t.foreground)
                            .child("检测到删除/修改冲突：可直接按侧保留，或删除文件并标记已解决。"),
                    )
                    .child(
                        Button::new("cf-dm-ours")
                            .xsmall()
                            .outline()
                            .disabled(op_external)
                            .label("采纳当前侧")
                            .on_click(move |_, w, cx| {
                                w.close_dialog(cx);
                                let p = p_dm1.clone();
                                let _ = o_dm_ours.update(cx, |v, cx| {
                                    if v.ticket == ticket {
                                        v.resolve_conflict_side(p, "ours", w, cx);
                                    }
                                });
                            }),
                    )
                    .child(
                        Button::new("cf-dm-theirs")
                            .xsmall()
                            .outline()
                            .disabled(op_external)
                            .label("采纳对方侧")
                            .on_click(move |_, w, cx| {
                                w.close_dialog(cx);
                                let p = p_dm2.clone();
                                let _ = o_dm_theirs.update(cx, |v, cx| {
                                    if v.ticket == ticket {
                                        v.resolve_conflict_side(p, "theirs", w, cx);
                                    }
                                });
                            }),
                    )
                    .child(
                        Button::new("cf-dm-delete")
                            .xsmall()
                            .danger()
                            .disabled(op_external)
                            .label("删除文件并标记已解决")
                            .on_click(move |_, w, cx| {
                                w.close_dialog(cx);
                                let p = p_dm3.clone();
                                let _ = o_dm_del.update(cx, |v, cx| {
                                    if v.ticket == ticket {
                                        v.resolve_conflict_delete(p, w, cx);
                                    }
                                });
                            }),
                    )
            });

            let toolbar = h_flex()
                .w_full()
                .pb_2()
                .gap_1p5()
                .items_center()
                .child(shell::badge(
                    if remaining > 0 {
                        format!("剩余 {remaining} 处冲突")
                    } else if has_any {
                        "存在残缺冲突标记".to_owned()
                    } else {
                        "已无残留冲突标记".to_owned()
                    },
                    if remaining > 0 || has_any {
                        shell::Tone::Warning
                    } else {
                        shell::Tone::Success
                    },
                    cx,
                ))
                .child(div().flex_1())
                .child(
                    Button::new("cf-ours-all")
                        .xsmall()
                        .outline()
                        .label("全部采纳当前侧")
                        .disabled(op_external || remaining == 0)
                        .on_click(move |_, w, cx| {
                            ed_ours.update(cx, |ed, cx| {
                                let next = resolve_conflict_markers(
                                    ed.value().as_ref(),
                                    ConflictBatchMode::Ours,
                                );
                                ed.set_value(next, w, cx);
                            });
                        }),
                )
                .child(
                    Button::new("cf-theirs-all")
                        .xsmall()
                        .outline()
                        .label("全部采纳对方侧")
                        .disabled(op_external || remaining == 0)
                        .on_click(move |_, w, cx| {
                            ed_theirs.update(cx, |ed, cx| {
                                let next = resolve_conflict_markers(
                                    ed.value().as_ref(),
                                    ConflictBatchMode::Theirs,
                                );
                                ed.set_value(next, w, cx);
                            });
                        }),
                )
                .child(
                    Button::new("cf-both-all")
                        .xsmall()
                        .outline()
                        .label("保留双方合并")
                        .disabled(op_external || remaining == 0)
                        .on_click(move |_, w, cx| {
                            ed_both.update(cx, |ed, cx| {
                                let next = resolve_conflict_markers(
                                    ed.value().as_ref(),
                                    ConflictBatchMode::Both,
                                );
                                ed.set_value(next, w, cx);
                            });
                        }),
                )
                .child(
                    Button::new("cf-next")
                        .xsmall()
                        .ghost()
                        .label("定位下一冲突")
                        .disabled(!has_any)
                        .on_click(move |_, w, cx| {
                            ed_next.update(cx, |ed, cx| {
                                let text = ed.value().to_string();
                                let cur_line = ed.cursor_position().line as usize + 1;
                                if let Some(target) = next_conflict_line(&text, cur_line) {
                                    let mut pos = ed.cursor_position();
                                    pos.line = target.saturating_sub(1) as u32;
                                    pos.character = 0;
                                    ed.set_cursor_position(pos, w, cx);
                                }
                            });
                        }),
                );

            let hunk_cards = (!hunks.is_empty()).then(|| {
                let preview_lines = |s: &str| -> String {
                    let mut out: Vec<&str> = s.lines().take(5).collect();
                    let extra = s.lines().count().saturating_sub(5);
                    let mut joined = out.join("\n");
                    if extra > 0 {
                        out.clear();
                        joined.push_str(&format!("\n… (+{extra} 行)"));
                    }
                    if joined.is_empty() {
                        "（空）".to_owned()
                    } else {
                        joined
                    }
                };
                let mut list = v_flex()
                    .id("cf-hunk-cards")
                    .w_full()
                    .min_w_0()
                    .max_h(px(210.))
                    .overflow_y_scroll()
                    .overflow_x_hidden()
                    .gap_1p5()
                    .mb_2();
                for h in &hunks {
                    let idx = h.index;
                    let has_h_base = h.base.is_some();
                    let ed_h_ours = editor.clone();
                    let ed_h_theirs = editor.clone();
                    let ed_h_both = editor.clone();
                    let ed_h_base = editor.clone();
                    let cols = h_flex()
                        .w_full()
                        .gap_1p5()
                        .child(
                            v_flex()
                                .flex_1()
                                .min_w_0()
                                .p_1p5()
                                .rounded(px(4.))
                                .bg(t.success.opacity(0.08))
                                .border_1()
                                .border_color(t.success.opacity(0.28))
                                .child(
                                    div()
                                        .text_size(px(10.))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(t.success)
                                        .child(format!("Ours · {}", h.ours_label)),
                                )
                                .child(
                                    div()
                                        .font_family(t.mono_font_family.clone())
                                        .text_size(px(11.))
                                        .whitespace_normal()
                                        .child(preview_lines(&h.ours)),
                                ),
                        )
                        .when_some(h.base.as_deref(), |row, b_txt| {
                            row.child(
                                v_flex()
                                    .flex_1()
                                    .min_w_0()
                                    .p_1p5()
                                    .rounded(px(4.))
                                    .bg(t.muted.opacity(0.35))
                                    .border_1()
                                    .border_color(t.border)
                                    .child(
                                        div()
                                            .text_size(px(10.))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(t.muted_foreground)
                                            .child("Base"),
                                    )
                                    .child(
                                        div()
                                            .font_family(t.mono_font_family.clone())
                                            .text_size(px(11.))
                                            .whitespace_normal()
                                            .child(preview_lines(b_txt)),
                                    ),
                            )
                        })
                        .child(
                            v_flex()
                                .flex_1()
                                .min_w_0()
                                .p_1p5()
                                .rounded(px(4.))
                                .bg(t.link.opacity(0.08))
                                .border_1()
                                .border_color(t.link.opacity(0.28))
                                .child(
                                    div()
                                        .text_size(px(10.))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(t.link)
                                        .child(format!("Theirs · {}", h.theirs_label)),
                                )
                                .child(
                                    div()
                                        .font_family(t.mono_font_family.clone())
                                        .text_size(px(11.))
                                        .whitespace_normal()
                                        .child(preview_lines(&h.theirs)),
                                ),
                        );
                    list = list.child(
                        v_flex()
                            .w_full()
                            .p_2()
                            .gap_1p5()
                            .rounded_md()
                            .border_1()
                            .border_color(t.border)
                            .bg(shell::elevated_bg(cx))
                            .child(
                                h_flex()
                                    .w_full()
                                    .gap_1p5()
                                    .items_center()
                                    .child(
                                        div()
                                            .flex_1()
                                            .text_xs()
                                            .font_weight(FontWeight::MEDIUM)
                                            .child(format!(
                                                "冲突 #{}（L{}–L{}）",
                                                idx + 1,
                                                h.start_line,
                                                h.end_line
                                            )),
                                    )
                                    .child(
                                        Button::new(SharedString::from(format!("cf-h-ours-{idx}")))
                                            .xsmall()
                                            .outline()
                                            .disabled(op_external)
                                            .label("采纳当前")
                                            .on_click(move |_, w, cx| {
                                                ed_h_ours.update(cx, |ed, cx| {
                                                    if let Some(next) = gitspace_domain::review::resolve_conflict_hunk(
                                                        ed.value().as_ref(),
                                                        idx,
                                                        gitspace_domain::review::ConflictChoice::Ours,
                                                    ) {
                                                        ed.set_value(next, w, cx);
                                                    }
                                                });
                                            }),
                                    )
                                    .child(
                                        Button::new(SharedString::from(format!("cf-h-theirs-{idx}")))
                                            .xsmall()
                                            .outline()
                                            .disabled(op_external)
                                            .label("采纳对方")
                                            .on_click(move |_, w, cx| {
                                                ed_h_theirs.update(cx, |ed, cx| {
                                                    if let Some(next) = gitspace_domain::review::resolve_conflict_hunk(
                                                        ed.value().as_ref(),
                                                        idx,
                                                        gitspace_domain::review::ConflictChoice::Theirs,
                                                    ) {
                                                        ed.set_value(next, w, cx);
                                                    }
                                                });
                                            }),
                                    )
                                    .child(
                                        Button::new(SharedString::from(format!("cf-h-both-{idx}")))
                                            .xsmall()
                                            .outline()
                                            .disabled(op_external)
                                            .label("保留双方")
                                            .on_click(move |_, w, cx| {
                                                ed_h_both.update(cx, |ed, cx| {
                                                    if let Some(next) = gitspace_domain::review::resolve_conflict_hunk(
                                                        ed.value().as_ref(),
                                                        idx,
                                                        gitspace_domain::review::ConflictChoice::Both,
                                                    ) {
                                                        ed.set_value(next, w, cx);
                                                    }
                                                });
                                            }),
                                    )
                                    .when(has_h_base, |row| {
                                        row.child(
                                            Button::new(SharedString::from(format!("cf-h-base-{idx}")))
                                                .xsmall()
                                                .ghost()
                                                .disabled(op_external)
                                                .label("采纳基线")
                                                .on_click(move |_, w, cx| {
                                                    ed_h_base.update(cx, |ed, cx| {
                                                        if let Some(next) = gitspace_domain::review::resolve_conflict_hunk(
                                                            ed.value().as_ref(),
                                                            idx,
                                                            gitspace_domain::review::ConflictChoice::Base,
                                                        ) {
                                                            ed.set_value(next, w, cx);
                                                        }
                                                    });
                                                }),
                                        )
                                    }),
                            )
                            .child(cols),
                    );
                }
                list
            });

            dialog
                .w(px(960.))
                .title(title.clone())
                .when(op_external, |d| {
                    d.child(
                        div().mb_2().child(shell::dialog_notice(
                            "shield-alert",
                            "检测到归属不明的外部 Git 操作或索引锁，当前冲突工作台为只读模式，请在原外部工具处理。",
                            shell::Tone::Warning,
                            cx,
                        )),
                    )
                })
                .child(stage_bar)
                .when_some(dm_banner, |d, b| d.child(b))
                .child(toolbar)
                .when_some(hunk_cards, |d, cards| d.child(cards))
                .child(gpui_kit::component::input::Editor::new(&editor).h(px(300.)))
                .footer(
                    DialogFooter::new()
                        .child(
                            Button::new("cf-cancel")
                                .small()
                                .ghost()
                                .label("取消")
                                .on_click(|_, w, cx| w.close_dialog(cx)),
                        )
                        .child(
                            Button::new("cf-save")
                                .small()
                                .outline()
                                .disabled(op_external)
                                .label("仅保存文件")
                                .on_click(move |_, w, cx| {
                                    let text = ed_save.read(cx).value().to_string();
                                    w.close_dialog(cx);
                                    let p1 = p1.clone();
                                    let co1 = co1.clone();
                                    let _ = o1.update(cx, |v, cx| {
                                        if v.ticket != ticket {
                                            return;
                                        }
                                        let cat = v.session.catalog.clone();
                                        let pure_git = v.git_pure_mode();
                                        let co_write = co1.clone();
                                        v.run_repo_write(&co_write, "保存冲突文件", w, cx, move |db| {
                                            LocalWorkspace::new(db, cat).save_conflict_file_with_mode(&co1, &p1, &text, false, pure_git)?;
                                            Ok(Response::Executed {
                                                checkout: co1,
                                                result: Ok(format!("已保存 {}", p1.display())),
                                            }
                                            .outcome())
                                        });
                                    });
                                }),
                        )
                        .child(
                            Button::new("cf-resolve")
                                .small()
                                .primary()
                                .disabled(op_external || has_any)
                                .when(has_any && !op_external, |b| {
                                    b.tooltip("仍存在冲突标记（<<<<<<< / ||||||| / ======= / >>>>>>>），清理后方可标记已解决")
                                })
                                .label("保存并标记已解决")
                                .on_click(move |_, w, cx| {
                                    let text = ed_mark.read(cx).value().to_string();
                                    if has_conflict_markers(&text) {
                                        let _ = o2.update(cx, |v, cx| {
                                            v.error = Some("仍包含冲突标记（<<<<<<< / ||||||| / ======= / >>>>>>>），请清理后再标记已解决。".into());
                                            cx.notify();
                                        });
                                        return;
                                    }
                                    w.close_dialog(cx);
                                    let p2 = p2.clone();
                                    let co2 = co2.clone();
                                    let _ = o2.update(cx, |v, cx| {
                                        if v.ticket != ticket {
                                            return;
                                        }
                                        let cat = v.session.catalog.clone();
                                        let pure_git = v.git_pure_mode();
                                        let co_write = co2.clone();
                                        v.run_repo_write(&co_write, "保存并暂存冲突文件", w, cx, move |db| {
                                            LocalWorkspace::new(db, cat).save_conflict_file_with_mode(&co2, &p2, &text, true, pure_git)?;
                                            Ok(Response::Executed {
                                                checkout: co2,
                                                result: Ok(format!("已解决并暂存 {}", p2.display())),
                                            }
                                            .outcome())
                                        });
                                    });
                                }),
                        ),
                )
        });
    }

    /// 确保当前检出拥有已激活的真终端会话（无则自动启动持久交互式 Shell）。
    pub(in crate::preview) fn ensure_active_terminal_shell(
        &mut self,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (Some(p), Some(prof)) = (&self.git, &self.session.profile) else {
            return;
        };
        let existing = p
            .term
            .active_bg_run
            .filter(|id| self.bg_run_by_id(*id).is_some())
            .or_else(|| {
                self.latest_bg_for_checkout(&p.snapshot.checkout)
                    .map(|r| r.id)
            });
        if let Some(id) = existing {
            let focus = self
                .bg_run_by_id(id)
                .map(|r| r.terminal.read(cx).focus_handle());
            if let Some(p) = &mut self.git {
                p.term.active_bg_run = Some(id);
                p.term.open = true;
            }
            if let Some(fh) = focus {
                w.focus(&fh, cx);
            }
            cx.notify();
            return;
        }
        let checkout = p.snapshot.checkout.clone();
        let cwd = prof.workspace.root.path.join(&checkout.relative_path);
        let id = self.start_terminal_session(checkout, cwd, w, cx);
        if let Some(p) = &mut self.git {
            p.term.active_bg_run = Some(id);
            p.term.open = true;
        }
        cx.notify();
    }

    /// 读取当前工作区 CI/CD 工具链配置（失败回退默认继承登录 Shell + mise）。
    pub(in crate::preview) fn load_workspace_toolchain(
        &self,
    ) -> gitspace_workspace::CicdToolchainConfig {
        self.workspace_db()
            .ok()
            .and_then(|db| {
                self.workspace_key()
                    .and_then(|k| db.load_cicd_config(k).ok())
            })
            .map(|c| c.toolchain)
            .unwrap_or_default()
    }

    /// 中止当前正在查看的单仓终端命令。
    pub(in crate::preview) fn stop_repo_terminal(&mut self, cx: &mut Context<Self>) {
        let target = self.git.as_ref().and_then(|p| p.term.active_bg_run);
        if let Some(id) = target {
            self.stop_background_run(id, cx);
        }
    }

    /// 共用的单仓终端流式执行调度：委托工作区级后台 PTY 会话管理器，切标签/视图不丢失进程。
    #[allow(clippy::too_many_arguments)]
    pub(in crate::preview) fn spawn_git_terminal_exec(
        &mut self,
        title: Option<String>,
        display_cmd: String,
        cwd: PathBuf,
        checkout: CheckoutIdentity,
        argv_or_shell: Result<Vec<String>, String>,
        _clear_input: bool,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let id = self.start_background_run(
            title,
            display_cmd.clone(),
            checkout,
            cwd,
            argv_or_shell,
            w,
            cx,
        );
        if let Some(p) = &mut self.git {
            p.term.history.retain(|s| s != &display_cmd);
            p.term.history.insert(0, display_cmd);
            p.term.history.truncate(16);
            p.term.active_bg_run = Some(id);
            p.term.open = true;
        }
        cx.notify();
    }

    /// 解析检出所属主仓的相对路径键（工作树目录映射到主仓配置键，如 `"."`）。
    pub(in crate::preview) fn primary_repo_rel(&self, co: &CheckoutIdentity) -> String {
        self.session
            .profile
            .as_ref()
            .map(|prof| resolve_primary_repo_rel(&prof.repositories, co))
            .unwrap_or_else(|| co.relative_path.display().to_string())
    }

    /// 仅重新读取当前检出的快捷命令列表（后台异步读取，不阻塞 UI 线程且校验检出与代次）。
    pub(in crate::preview) fn reload_git_quick_commands(&mut self, cx: &mut Context<Self>) {
        let (Some(prof), Some(co), Ok(db)) = (
            self.session.profile.as_ref(),
            self.git.as_ref().map(|p| p.snapshot.checkout.clone()),
            self.workspace_db(),
        ) else {
            return;
        };
        let ws_key = prof.workspace.key;
        let checkout_root = prof.workspace.root.path.join(&co.relative_path);
        let repo_rel = self.primary_repo_rel(&co);
        let order = self.ui_state.repo_command_order.get(&repo_rel).cloned();
        self.git_quick_cmds_seq = self.git_quick_cmds_seq.wrapping_add(1);
        let seq = self.git_quick_cmds_seq;
        let task = cx.background_spawn(async move {
            let Ok(policy) = gitspace_workspace::repo_ops::read_ops_policy(&db, ws_key) else {
                return vec![];
            };
            let (mut cmds, _) = gitspace_workspace::repo_ops::assemble_repo_commands_full(
                &db,
                ws_key,
                &checkout_root,
                &repo_rel,
                &policy,
            );
            if let Some(order) = order {
                gitspace_workspace::apply_repo_command_order(&mut cmds, &order);
            }
            cmds.into_iter()
                .filter(|cmd| {
                    cmd.show_in_shortcuts && !cmd.hidden && !cmd.disabled && !cmd.args.is_empty()
                })
                .collect()
        });
        cx.spawn(async move |owner, cx| {
            let cmds = task.await;
            let _ = owner.update(cx, |v, cx| {
                if v.workspace_key() != Some(ws_key) || v.git_quick_cmds_seq != seq {
                    return;
                }
                if let Some(p) = &mut v.git
                    && Self::same_checkout(&p.query.checkout, &co)
                {
                    p.quick_cmds = cmds;
                    cx.notify();
                }
            });
        })
        .detach();
    }
}
