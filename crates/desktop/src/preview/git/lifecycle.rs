//! Git 标签页生命周期、异步打开、切换、筛选持久化与组装。

use super::*;

impl WorkspacePreview {
    /// 导轨分派前统一检查未保存表单和模态框；切换一级视图保留其他视图内存状态。
    pub(in crate::preview) fn navigate_view(
        &mut self,
        index: usize,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.may_switch_view() || w.has_active_dialog(cx) {
            return;
        }
        let target = match index {
            0 => PrimaryView::Overview,
            1 => PrimaryView::Work,
            2 => PrimaryView::Git,
            3 => PrimaryView::Ops,
            4 => PrimaryView::Documents,
            5 => PrimaryView::Mcp,
            6 => PrimaryView::Settings,
            _ => return,
        };
        if target == self.active_view && self.selection.is_none() && self.policy.is_none() {
            return;
        }
        self.selection = None;
        self.policy = None;
        self.error = None;
        self.set_active_view(target, cx);
        match target {
            PrimaryView::Overview => {
                self.focus_if_active(w, cx);
            }
            PrimaryView::Work => {
                if self.board.is_none() {
                    self.read_work(false, w, cx);
                } else {
                    self.focus_if_active(w, cx);
                }
            }
            PrimaryView::Git => {
                if self.git.is_some() {
                    if self
                        .git
                        .as_ref()
                        .is_some_and(|p| p.mode == GitMode::Changes)
                    {
                        self.refresh_changes_context(w, cx);
                    }
                    self.focus_if_active(w, cx);
                } else {
                    self.restore_or_pick_git(w, cx);
                }
            }
            PrimaryView::Ops => {
                if let Some(ops) = &self.ops {
                    if !ops.detail_loaded && !self.is_loading(Lane::OpsDetail) {
                        self.hydrate_ops_detail(None, false, w, cx);
                    }
                    self.focus_if_active(w, cx);
                } else {
                    self.open_ops(w, cx);
                }
            }
            PrimaryView::Documents => {
                if self.desk.is_some() {
                    self.focus_if_active(w, cx);
                } else {
                    self.open_documents(w, cx);
                }
            }
            PrimaryView::Mcp => {
                if self.mcp.is_some() {
                    self.focus_if_active(w, cx);
                } else {
                    self.open_mcp(w, cx);
                }
            }
            PrimaryView::Settings => {
                self.open_settings(w, cx);
            }
        }
        let _ = self.ingest_external_refresh_signal(cx);
        self.flush_pending_refreshes(w, cx);
        cx.notify();
    }

    /// 解析检出所属物理仓的规范化键（主仓相对路径），使主仓与各工作树共享同一套分支显隐配置。
    pub(in crate::preview) fn canonical_repo_key(
        &self,
        checkout: &CheckoutIdentity,
    ) -> Option<String> {
        if let Some(profile) = &self.session.profile
            && let Some(primary) = profile
                .repositories
                .iter()
                .find(|co| co.repo == checkout.repo)
            && let Some(s) = primary.relative_path.to_str()
        {
            return Some(s.to_owned());
        }
        checkout.relative_path.to_str().map(str::to_owned)
    }

    /// 返回当前工作区偏好的提交历史分页大小（钳制在 50..=1000）。
    pub(in crate::preview) fn default_page_size(&self) -> usize {
        self.app_prefs.git.default_page_size.clamp(50, 1000)
    }

    /// 构造带持久化分支显隐筛选状态的初始查询（合并工作区默认规则与仓库级显隐配置）。
    pub(in crate::preview) fn query_for_checkout(&self, checkout: CheckoutIdentity) -> Query {
        let mut q = Query::with_limit(checkout, self.default_page_size());
        let canonical = self.canonical_repo_key(&q.checkout);
        let legacy = q.checkout.relative_path.to_str();
        let mut excluded: BTreeSet<String> = self
            .ui_state
            .git_workspace_hidden_ref_rules
            .iter()
            .filter(|r| !r.is_empty())
            .cloned()
            .collect();
        if let Some(ref key) = canonical {
            if let Some(hidden) = self
                .ui_state
                .git_ref_hidden_refs
                .get(key)
                .filter(|v| !v.is_empty())
            {
                excluded.extend(hidden.iter().cloned());
            } else if let Some(leg) = legacy
                && leg != key.as_str()
                && let Some(hidden) = self
                    .ui_state
                    .git_ref_hidden_refs
                    .get(leg)
                    .filter(|v| !v.is_empty())
            {
                excluded.extend(hidden.iter().cloned());
            }
            if let Some(prefixes) = self
                .ui_state
                .git_ref_hidden_prefixes
                .get(key)
                .filter(|v| !v.is_empty())
            {
                excluded.extend(prefixes.iter().cloned());
            }
        }
        if !excluded.is_empty() {
            q.excluded_ref_names = excluded;
        } else if let Some(ref key) = canonical {
            if let Some(names) = self.ui_state.git_ref_anchors.get(key) {
                q.pending_anchor_names = names.clone();
            } else if let Some(leg) = legacy
                && leg != key.as_str()
                && let Some(names) = self.ui_state.git_ref_anchors.get(leg)
            {
                q.pending_anchor_names = names.clone();
            }
        }
        q
    }

    /// 持久化指定检出所属仓库的分支显隐筛选状态（精确引用与目录前缀分开保存，并清理旧工作树键）。
    pub(in crate::preview) fn save_git_ref_filter(
        &mut self,
        checkout: &CheckoutIdentity,
        included: Vec<String>,
        excluded: BTreeSet<String>,
        cx: &mut Context<Self>,
    ) {
        let Some(key) = self.canonical_repo_key(checkout) else {
            return;
        };
        if let Some(leg) = checkout.relative_path.to_str()
            && leg != key.as_str()
        {
            self.ui_state.git_ref_hidden_refs.remove(leg);
            self.ui_state.git_ref_anchors.remove(leg);
        }
        if !excluded.is_empty() {
            self.ui_state.git_ref_anchors.remove(&key);
            let ws_rules: BTreeSet<String> = self
                .ui_state
                .git_workspace_hidden_ref_rules
                .iter()
                .cloned()
                .collect();
            let mut exact = Vec::new();
            let mut prefixes = Vec::new();
            for rule in excluded {
                if ws_rules.contains(&rule) {
                    continue;
                }
                if rule.ends_with('/') {
                    prefixes.push(rule);
                } else {
                    exact.push(rule);
                }
            }
            if exact.is_empty() {
                self.ui_state.git_ref_hidden_refs.remove(&key);
            } else {
                self.ui_state.git_ref_hidden_refs.insert(key.clone(), exact);
            }
            if prefixes.is_empty() {
                self.ui_state.git_ref_hidden_prefixes.remove(&key);
            } else {
                self.ui_state.git_ref_hidden_prefixes.insert(key, prefixes);
            }
        } else if !included.is_empty() {
            self.ui_state.git_ref_hidden_refs.remove(&key);
            self.ui_state.git_ref_hidden_prefixes.remove(&key);
            self.ui_state.git_ref_anchors.insert(key, included);
        } else {
            self.ui_state.git_ref_anchors.remove(&key);
            self.ui_state.git_ref_hidden_refs.remove(&key);
            self.ui_state.git_ref_hidden_prefixes.remove(&key);
        }
        self.persist_ui_state(cx);
    }

    /// 将当前仓库生效的分支隐藏规则提升为工作区默认规则，供工作区内全部仓库继承。
    pub(in crate::preview) fn promote_ref_filter_to_workspace(
        &mut self,
        _w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(p) = &self.git else { return };
        let current = p.query.excluded_ref_names.clone();
        if current.is_empty() {
            cx.emit(WorkspaceEvent::Notify {
                level: spatial::NotifyLevel::Warning,
                title: "无可用隐藏规则".into(),
                message: "请先在左侧引用栏通过眼睛图标隐藏分支或目录，再保存为工作区默认。".into(),
                action: spatial::NotifyAction::None,
            });
            return;
        }
        let mut merged: BTreeSet<String> = self
            .ui_state
            .git_workspace_hidden_ref_rules
            .iter()
            .cloned()
            .collect();
        merged.extend(current);
        let count = merged.len();
        self.ui_state.git_workspace_hidden_ref_rules = merged.into_iter().collect();
        self.persist_ui_state(cx);
        self.rebuild_ref_tree(cx);
        cx.emit(WorkspaceEvent::Notify {
            level: spatial::NotifyLevel::Success,
            title: "已保存为工作区默认".into(),
            message: format!("共 {count} 条隐藏规则，工作区内全部仓库与工作树自动继承。"),
            action: spatial::NotifyAction::None,
        });
    }

    /// 切换单条工作区级分支/目录隐藏规则（存在则移除，不存在则添加），并按当前视图决定是否静默刷新历史。
    pub(in crate::preview) fn toggle_workspace_hidden_ref_rule(
        &mut self,
        rule: String,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let trimmed = rule.trim().to_owned();
        if trimmed.is_empty() {
            return;
        }
        let silent = self.active_view != PrimaryView::Git;
        let exists = self
            .ui_state
            .git_workspace_hidden_ref_rules
            .iter()
            .any(|r| r == &trimmed);
        if !exists && let Some(p) = &self.git {
            let mut trial = p.query.excluded_ref_names.clone();
            if trimmed.ends_with('/') {
                trial.retain(|r| !r.starts_with(&trimmed));
            }
            trial.insert(trimmed.clone());
            let any_visible = p.tree.iter().any(|x| {
                x.key.starts_with("refs/")
                    && x.target.as_ref().is_some_and(|a| {
                        !gitspace_workspace::ref_matches_exclusion(&a.name, &trial)
                    })
            });
            if !any_visible {
                cx.emit(WorkspaceEvent::Notify {
                    level: spatial::NotifyLevel::Warning,
                    title: "需保留至少一个可见引用".into(),
                    message: "当前仓库应用该规则后将无可见引用，未加入工作区隐藏规则。".into(),
                    action: spatial::NotifyAction::None,
                });
                return;
            }
        }
        let added = if exists {
            self.ui_state
                .git_workspace_hidden_ref_rules
                .retain(|r| r != &trimmed);
            for list in self.ui_state.git_ref_hidden_refs.values_mut() {
                list.retain(|r| r != &trimmed);
            }
            self.ui_state
                .git_ref_hidden_refs
                .retain(|_, v| !v.is_empty());
            for list in self.ui_state.git_ref_hidden_prefixes.values_mut() {
                list.retain(|r| r != &trimmed);
            }
            self.ui_state
                .git_ref_hidden_prefixes
                .retain(|_, v| !v.is_empty());
            false
        } else {
            if trimmed.ends_with('/') {
                self.ui_state
                    .git_workspace_hidden_ref_rules
                    .retain(|r| !r.starts_with(&trimmed));
            }
            self.ui_state
                .git_workspace_hidden_ref_rules
                .push(trimmed.clone());
            true
        };
        self.persist_ui_state(cx);
        if let Some(p) = &self.git {
            let mut q = p.query.clone();
            if added {
                if trimmed.ends_with('/') {
                    q.excluded_ref_names.retain(|r| !r.starts_with(&trimmed));
                }
                q.excluded_ref_names.insert(trimmed.clone());
                q.anchors.clear();
                q.pending_anchor_names.clear();
            } else {
                q.excluded_ref_names.remove(&trimmed);
            }
            q.limit = self.default_page_size();
            self.open_git_with_silence(q.for_refresh(), silent, w, cx);
        }
        cx.emit(WorkspaceEvent::Notify {
            level: spatial::NotifyLevel::Info,
            title: if added {
                "已加入工作区隐藏规则"
            } else {
                "已移除工作区隐藏规则"
            }
            .into(),
            message: trimmed,
            action: spatial::NotifyAction::None,
        });
    }

    /// 清空全部工作区级分支/目录隐藏规则，并同步清理各仓库映射中遗留的同名规则与当前视图筛选。
    pub(in crate::preview) fn clear_workspace_hidden_ref_rules(
        &mut self,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let removed: BTreeSet<String> = self
            .ui_state
            .git_workspace_hidden_ref_rules
            .drain(..)
            .collect();
        if removed.is_empty() {
            return;
        }
        let silent = self.active_view != PrimaryView::Git;
        for list in self.ui_state.git_ref_hidden_refs.values_mut() {
            list.retain(|r| !removed.contains(r));
        }
        self.ui_state
            .git_ref_hidden_refs
            .retain(|_, v| !v.is_empty());
        for list in self.ui_state.git_ref_hidden_prefixes.values_mut() {
            list.retain(|r| !removed.contains(r));
        }
        self.ui_state
            .git_ref_hidden_prefixes
            .retain(|_, v| !v.is_empty());
        self.persist_ui_state(cx);
        if let Some(p) = &self.git {
            let mut q = p.query.clone();
            for r in &removed {
                q.excluded_ref_names.remove(r);
            }
            q.limit = self.default_page_size();
            self.open_git_with_silence(q.for_refresh(), silent, w, cx);
        }
        cx.emit(WorkspaceEvent::Notify {
            level: spatial::NotifyLevel::Info,
            title: "已清空工作区默认隐藏规则".into(),
            message: "各仓库可重新按需隐藏或继承。".into(),
            action: spatial::NotifyAction::None,
        });
    }

    /// 首次进入 Git 视图时优先恢复本区上次打开的多仓/工作树页签（含关联工作树），否则弹出选仓列表。
    pub(in crate::preview) fn restore_or_pick_git(
        &mut self,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(profile) = self.session.profile.clone() else {
            return;
        };
        let mut saved_tabs = self.ui_state.git_tabs.clone();
        let saved_active = self.ui_state.git_active.clone();
        if let Some(ref act) = saved_active
            && !saved_tabs.iter().any(|t| t == act)
        {
            saved_tabs.push(act.clone());
        }
        if saved_tabs.is_empty() {
            self.pick_checkout(w, cx);
            return;
        }
        let primaries = profile.repositories.clone();
        let ws_root = profile.workspace.root.path.clone();
        let catalog = self.session.catalog.clone();
        self.run_read(
            Lane::GitLocate,
            "恢复 Git 页签",
            Some(format!("restore-tabs:{}", profile.workspace.key.0)),
            w,
            cx,
            move |db, cancel| {
                let reader = LocalWorkspace::with_cancel(db.clone(), catalog, cancel);
                let mut resolved: Vec<CheckoutIdentity> = Vec::new();
                let mut seen_git_dirs: BTreeSet<PathBuf> = BTreeSet::new();
                let mut active: Option<CheckoutIdentity> = None;
                for rel in &saved_tabs {
                    if let Some(co) = primaries
                        .iter()
                        .find(|r| r.relative_path.to_str() == Some(rel.as_str()))
                        .cloned()
                    {
                        if seen_git_dirs.insert(co.git_dir.clone()) {
                            if saved_active.as_deref() == Some(rel.as_str()) {
                                active = Some(co.clone());
                            }
                            resolved.push(co);
                        }
                        continue;
                    }
                    let abs = ws_root.join(rel);
                    if !abs.exists() {
                        continue;
                    }
                    for primary in &primaries {
                        if let Ok(co) = reader.resolve_worktree(primary, &abs) {
                            if seen_git_dirs.insert(co.git_dir.clone()) {
                                if saved_active.as_deref() == Some(rel.as_str()) {
                                    active = Some(co.clone());
                                }
                                resolved.push(co);
                            }
                            break;
                        }
                    }
                }
                if let Some(first) = resolved.first().cloned() {
                    let chosen = active.unwrap_or(first);
                    Ok(Response::RestoredTabs {
                        tabs: resolved,
                        active: chosen,
                    }
                    .outcome())
                } else if primaries.len() == 1 {
                    let items = Self::ordered_checkout_items(
                        &db,
                        &reader,
                        profile.workspace.key,
                        &primaries,
                        &ws_root,
                    );
                    Ok(Response::Choices(items).outcome())
                } else {
                    let items = Self::registered_repo_choices(&primaries);
                    Ok(Response::Choices(items).outcome())
                }
            },
        );
    }

    /// 返回仅含已登记主仓库的去重列表（不混入 `.worktrees/` 关联工作树，工作树在单仓内切换）。
    pub(in crate::preview) fn registered_repo_choices(
        primaries: &[CheckoutIdentity],
    ) -> Vec<CheckoutIdentity> {
        let mut items = vec![];
        let mut seen_git_dirs: BTreeSet<PathBuf> = BTreeSet::new();
        for primary in primaries {
            if seen_git_dirs.insert(primary.git_dir.clone()) {
                items.push(primary.clone());
            }
        }
        items
    }

    /// 按工作区 `checkout.default` 规则为单仓自动打开解析默认检出项（去重）。
    pub(in crate::preview) fn ordered_checkout_items(
        db: &LocalRegistry,
        reader: &LocalWorkspace,
        ws_key: gitspace_domain::WorkspaceKey,
        primaries: &[CheckoutIdentity],
        ws_root: &Path,
    ) -> Vec<CheckoutIdentity> {
        let pol = db.load_active_policy_checked(ws_key).unwrap_or_default();
        let global = db.load_global_policy_layer().ok();
        let mut items = vec![];
        let mut seen_git_dirs: BTreeSet<PathBuf> = BTreeSet::new();
        for primary in primaries {
            let rel = primary.relative_path.display().to_string();
            let tpl_path = gitspace_domain::policy::resolved_template_path_with_global(
                &pol,
                global.as_ref(),
                &rel,
            );
            let default_spec = gitspace_domain::policy::resolved_default_checkout_with_global(
                &pol,
                global.as_ref(),
                &rel,
            );
            if let Ok(opts) =
                reader.repo_checkout_options_with_template(primary, tpl_path.as_deref())
                && !opts.is_empty()
            {
                let primary_abs = ws_root.join(&primary.relative_path);
                let idx = gitspace_workspace::pick_default_checkout(
                    &primary_abs,
                    Some(ws_root),
                    &opts,
                    default_spec.as_deref(),
                );
                if let Some(chosen) = opts.get(idx) {
                    let chosen_co = if chosen.is_primary {
                        Ok(primary.clone())
                    } else {
                        reader.resolve_worktree(primary, &chosen.path)
                    };
                    if let Ok(co) = chosen_co
                        && seen_git_dirs.insert(co.git_dir.clone())
                    {
                        items.push(co);
                    }
                }
            }
            if seen_git_dirs.insert(primary.git_dir.clone()) {
                items.push(primary.clone());
            }
            if let Ok(scope) = reader.managed(primary) {
                for b in scope {
                    if seen_git_dirs.insert(b.checkout.git_dir.clone()) {
                        items.push(b.checkout);
                    }
                }
            }
        }
        items
    }

    /// 初次进入有多个仓时先选已登记主仓（不混入关联工作树），离线仓不能妨碍打开其他仓。
    pub(in crate::preview) fn pick_checkout(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let Some(profile) = &self.session.profile else {
            return;
        };
        let items = Self::registered_repo_choices(&profile.repositories);
        self.show_choices(items, w, cx);
    }

    /// 选择范围限原窗口内已登记的主仓库；关联工作树可在打开仓库后经侧栏或工具栏「工作树」切换。
    pub(in crate::preview) fn show_choices(
        &mut self,
        checkouts: Vec<CheckoutIdentity>,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let [only] = checkouts.as_slice() {
            self.open_or_switch_git(self.query_for_checkout(only.clone()), w, cx);
            return;
        }
        let owner = cx.weak_entity();
        let ticket = self.ticket;
        let ws_root = self.workspace_root_path().map(Path::to_path_buf);
        let open_commons: BTreeSet<PathBuf> = self
            .git
            .as_ref()
            .map(|p| p.tabs.iter().map(|t| t.repo.common.path.clone()).collect())
            .unwrap_or_default();
        let filter_input = (checkouts.len() > 6).then(|| {
            cx.new(|cx| InputState::new(w, cx).placeholder("筛选已登记仓库名或相对路径…"))
        });
        let filter_sub = filter_input.as_ref().map(|inp| {
            cx.subscribe(inp, |_, _, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change) {
                    cx.notify();
                }
            })
        });
        let filter_holder = std::rc::Rc::new(filter_sub);
        w.open_dialog(cx, move |dialog, _, cx| {
            let _keep_sub = filter_holder.clone();
            let needle = filter_input
                .as_ref()
                .map(|inp| inp.read(cx).value().trim().to_ascii_lowercase())
                .unwrap_or_default();
            let mut rows_col = v_flex().w_full().min_w_0().gap_0p5();
            let mut shown = 0usize;
            for (i, item) in checkouts.iter().enumerate() {
                let rel_raw = item.relative_path.display().to_string();
                let display = match &ws_root {
                    Some(root) => super::format_repo_display(root, &item.relative_path),
                    None => rel_raw.clone(),
                };
                if !needle.is_empty()
                    && !display.to_ascii_lowercase().contains(&needle)
                    && !rel_raw.to_ascii_lowercase().contains(&needle)
                {
                    continue;
                }
                shown += 1;
                let chosen = item.clone();
                let owner = owner.clone();
                let is_open = open_commons.contains(&item.repo.common.path);
                let show_sub = rel_raw != display && !rel_raw.is_empty() && rel_raw != ".";
                let tip = if show_sub {
                    format!("{display}\n{rel_raw}")
                } else {
                    display.clone()
                };
                rows_col = rows_col.child(
                    shell::row(("pick", i), false, false, cx)
                        .h(if show_sub { px(42.) } else { px(34.) })
                        .tooltip(move |w, cx| Tooltip::new(tip.clone()).build(w, cx))
                        .child(
                            shell::icon("folder-git-2")
                                .size(px(14.))
                                .flex_shrink_0()
                                .text_color(cx.theme().muted_foreground),
                        )
                        .child(
                            v_flex()
                                .flex_1()
                                .min_w_0()
                                .gap(px(1.))
                                .child(
                                    div()
                                        .w_full()
                                        .min_w_0()
                                        .truncate()
                                        .text_xs()
                                        .font_weight(FontWeight::MEDIUM)
                                        .child(display),
                                )
                                .when(show_sub, |c| {
                                    c.child(
                                        div()
                                            .w_full()
                                            .min_w_0()
                                            .truncate()
                                            .text_size(crate::themes::type_scale(cx).caption)
                                            .font_family(cx.theme().mono_font_family.clone())
                                            .text_color(cx.theme().muted_foreground)
                                            .child(rel_raw),
                                    )
                                }),
                        )
                        .when(is_open, |r| {
                            r.child(shell::badge("已打开", shell::Tone::Primary, cx))
                        })
                        .on_click(move |_, w, cx| {
                            w.close_dialog(cx);
                            let _ = owner.update(cx, |view, cx| {
                                if ticket == view.ticket && view.may_switch_view() {
                                    let q = view.query_for_checkout(chosen.clone());
                                    view.open_or_switch_git(q, w, cx)
                                }
                            });
                        }),
                );
            }
            if shown == 0 {
                rows_col = rows_col.child(
                    div()
                        .w_full()
                        .py_6()
                        .text_center()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child("未找到匹配的已登记仓库"),
                );
            }
            let list = div()
                .id("pick-checkout")
                .w_full()
                .max_h(px(410.))
                .overflow_y_scroll()
                .overflow_x_hidden()
                .child(rows_col);
            let mut body = v_flex().w_full().min_w_0().gap_2();
            if let Some(inp) = &filter_input {
                body = body.child(Input::new(inp).small());
            }
            body = body.child(list);
            dialog
                .title("选择已登记的仓库")
                .width(px(540.))
                .child(
                    div()
                        .w_full()
                        .pb_1p5()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child("仅列出已登记主仓；关联工作树可在打开仓库后经侧栏或工具栏「工作树」切换。"),
                )
                .child(body)
        });
    }

    /// 收起后台页签不操作仓库。重新进入显式保留多分支选择，过期引用允许关闭后重新选仓。
    pub(in crate::preview) fn close_git_tab(
        &mut self,
        co: &CheckoutIdentity,
        cx: &mut Context<Self>,
    ) {
        if let Some(p) = &mut self.git
            && !Self::same_checkout(&p.query.checkout, co)
        {
            p.inactive
                .retain(|t| !Self::same_checkout(&t.query.checkout, co));
            p.tabs.retain(|t| !Self::same_checkout(t, co));
            let board = self.board.as_ref();
            let mut counts: BTreeMap<String, usize> = BTreeMap::new();
            for tab in &p.tabs {
                let head = Self::head_for_tab(p, tab);
                if let Some((id, _)) = resolve_req_for_checkout(board, tab, head) {
                    *counts.entry(id).or_insert(0) += 1;
                }
            }
            p.collapsed_tab_groups
                .retain(|id| counts.get(id).copied().unwrap_or(0) >= 2);
            self.persist_ui_state(cx);
            cx.notify();
        }
    }

    /// 折叠或展开指定需求的页签组。
    pub(in crate::preview) fn toggle_git_tab_group(
        &mut self,
        req_id: &str,
        cx: &mut Context<Self>,
    ) {
        if let Some(p) = &mut self.git {
            if !p.collapsed_tab_groups.remove(req_id) {
                p.collapsed_tab_groups.insert(req_id.to_owned());
            }
            cx.notify();
        }
    }

    /// 关闭指定需求页签组内全部非当前激活的工作树页签，不足 2 项时自动解散组折叠状态。
    pub(in crate::preview) fn close_git_tab_group(&mut self, req_id: &str, cx: &mut Context<Self>) {
        if let Some(p) = &mut self.git {
            let board = self.board.as_ref();
            let active = p.query.checkout.clone();
            let to_close: Vec<CheckoutIdentity> = p
                .tabs
                .iter()
                .filter(|tab| !Self::same_checkout(tab, &active))
                .filter(|tab| {
                    let head = Self::head_for_tab(p, tab);
                    resolve_req_for_checkout(board, tab, head).is_some_and(|(id, _)| id == req_id)
                })
                .cloned()
                .collect();
            if to_close.is_empty() {
                return;
            }
            p.inactive.retain(|t| {
                !to_close
                    .iter()
                    .any(|c| Self::same_checkout(c, &t.query.checkout))
            });
            p.tabs
                .retain(|t| !to_close.iter().any(|c| Self::same_checkout(c, t)));
            p.collapsed_tab_groups.remove(req_id);
            self.persist_ui_state(cx);
            cx.notify();
        }
    }

    /// 解析指定检出页签的已知 HEAD（优先当前快照，其次后台缓存快照）。
    pub(in crate::preview) fn head_for_tab<'a>(
        p: &'a GitPage,
        co: &CheckoutIdentity,
    ) -> Option<&'a gitspace_domain::Head> {
        if Self::same_checkout(co, &p.query.checkout) {
            Some(&p.snapshot.head)
        } else {
            p.inactive
                .iter()
                .find(|t| Self::same_checkout(&t.query.checkout, co))
                .and_then(|t| t.cached.as_ref())
                .map(|c| &c.snapshot.head)
        }
    }

    /// 获取某页签对应的需求组信息（供渲染与右键菜单使用）。
    pub(in crate::preview) fn checkout_req_group(
        &self,
        p: &GitPage,
        co: &CheckoutIdentity,
    ) -> Option<(String, String)> {
        let head = Self::head_for_tab(p, co);
        resolve_req_for_checkout(self.board.as_ref(), co, head)
    }

    /// 统一创建子状态订阅并组装 `GitPage`，避免页签切换与异步加载重复维护字段初始化。
    pub(in crate::preview) fn assemble_git_page(
        &mut self,
        init: GitPageInit,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> GitPage {
        let events = self.subscribe_git_search(&init.search, w, cx);
        let action_kind = GitAction::Fetch;
        let parameter = GitPage::input(&init.snapshot, &init.query, action_kind, w, cx);
        let changes_filter_sub = self.subscribe_changes_filter(&init.changes_filter, cx);
        let mut changes = ChangesPaneState::new(init.changes_filter, changes_filter_sub);
        changes.folded_dirs = init.changes_folded_dirs;
        changes.options = init.review_options;
        changes.staged_folded = init.staged_folded;
        changes.unstaged_folded = init.unstaged_folded;
        changes.generated_folded = init.generated_folded;
        changes.scroll = init.changes_scroll;
        let generated_files = match self.workspace_key().and_then(|key| {
            let db = self.workspace_db().ok()?;
            Some((key, db))
        }) {
            Some((key, db)) => match db.load_active_policy_checked(key) {
                Ok(pol) => {
                    let rel = init.query.checkout.relative_path.display().to_string();
                    let global = db.load_global_policy_layer().ok();
                    gitspace_domain::policy::resolved_generated_files_with_global(
                        &pol,
                        global.as_ref(),
                        &rel,
                    )
                }
                Err(e) => {
                    self.error = Some(format!("读取生效策略失败：{e}"));
                    vec![]
                }
            },
            None => vec![],
        };
        let repo_files_search = init.repo_files_search.unwrap_or_else(|| {
            cx.new(|cx| InputState::new(w, cx).placeholder("搜索仓库文件路径…"))
        });
        let repo_files_sub = self.subscribe_repo_files_search(&repo_files_search, cx);
        let mut repo_files = RepoFilesState::new(repo_files_search, repo_files_sub);
        repo_files.folded = init.repo_files_folded;
        repo_files.selected = init.repo_files_selected;
        repo_files.list_scroll = init.repo_files_list_scroll;
        repo_files.preview_scroll = init.repo_files_preview_scroll;
        repo_files.all = init.repo_files_all;
        repo_files.loaded_oid = init.repo_files_loaded_oid;
        repo_files.loaded = init.repo_files_loaded;
        repo_files.preview = init.repo_files_preview;
        repo_files.preview_lines = init.repo_files_preview_lines;
        if repo_files.loaded {
            repo_files.filter(cx);
        }
        let diff_find_input = init.diff_find_input.unwrap_or_else(|| {
            cx.new(|cx| InputState::new(w, cx).placeholder("在差异内容中查找…"))
        });
        let diff_find_sub = self.subscribe_diff_find(&diff_find_input, cx);
        let mut diff_find = DiffFindState::new(diff_find_input, diff_find_sub);
        diff_find.open = init.diff_find_open;
        if diff_find.open {
            diff_find.recompute(&init.detail.patch, cx);
        }
        GitPage {
            query: init.query,
            tabs: init.tabs,
            inactive: init.inactive,
            collapsed_tab_groups: init.collapsed_tab_groups,
            snapshot: init.snapshot,
            status: init.status,
            tree: init.tree,
            tree_version: 1,
            action_records: init.action_records,
            nav: init.nav,
            layout: init.layout,
            badges: init.badges,
            authors: init.authors,
            max_lane: init.max_lane,
            found: None,
            author: init.author,
            compare_base: init.compare_base,
            file_tree_mode: init.file_tree_mode,
            folded_dirs: BTreeSet::new(),
            page_error: None,
            commit_msg_expanded: false,
            focused_ref_key: init.focused_ref_key,
            graph: init.graph,
            graph_state: init.graph_state,
            filtered_graph: Arc::new(vec![]),
            full_search: None,
            mode: init.mode,
            search: init.search,
            _events: events,
            visible: vec![],
            detail: init.detail,
            scroll: init.scroll,
            files_scroll: init.files_scroll,
            patch_scroll: init.patch_scroll,
            commit_msg: init.commit_msg,
            commit_amend: init.commit_amend,
            file_history: init.file_history,
            quick_cmds: init.quick_cmds,
            selected_req_id: init.selected_req_id,
            action_modal: ActionModalState::new(action_kind, parameter),
            changes,
            repo_files,
            diff_find,
            term: init.term,
            annotations: init.annotations,
            checkpoints: {
                let mut cp = checkpoints::CheckpointDrawerState::new(w, cx);
                cp.open = init.checkpoints_open;
                cp.entries = init.checkpoints_entries;
                cp.active_diff = init.checkpoints_active_diff;
                cp.compare_from = init.checkpoints_compare_from;
                cp
            },
            generated_files,
        }
    }

    /// 订阅当前仓库全部文件过滤输入框事件。
    pub(in crate::preview) fn subscribe_repo_files_search(
        &self,
        input: &Entity<InputState>,
        cx: &mut Context<Self>,
    ) -> Subscription {
        cx.subscribe(input, |v, src, e: &InputEvent, cx| {
            if matches!(e, InputEvent::Change)
                && let Some(p) = &mut v.git
                && src == p.repo_files.search
            {
                p.repo_files.filter(cx);
                p.repo_files
                    .list_scroll
                    .scroll_to_item(0, ScrollStrategy::Top);
                cx.notify();
            }
        })
    }

    /// 当前检出是否正在后台执行 AI 提交说明生成。
    pub(in crate::preview) fn is_ai_generating_for(&self, co: &CheckoutIdentity) -> bool {
        matches!(
            self.commit_hub.jobs.get(&co.git_dir),
            Some(AiCommitJobState::Running { .. })
        )
    }

    /// 当前检出是否已有在后台生成完毕、待切回自动回填的 AI 提交说明。
    pub(in crate::preview) fn has_ready_ai_commit_for(&self, co: &CheckoutIdentity) -> bool {
        matches!(
            self.commit_hub.jobs.get(&co.git_dir),
            Some(AiCommitJobState::Ready { .. })
        )
    }

    /// 返回当前正在后台运行中的 AI 提交说明状态文案（供顶部状态胶囊展示）。
    pub(in crate::preview) fn running_ai_commit_label(&self) -> Option<String> {
        format_running_ai_commit_label(&self.commit_hub.jobs)
    }

    /// 将当前提交框草稿按 `git_dir` 持久化到工作区内存缓存，避免切仓或刷新丢失。
    pub(in crate::preview) fn save_commit_draft(
        &mut self,
        co: &CheckoutIdentity,
        msg: &Entity<TextareaState>,
        amend: bool,
        cx: &App,
    ) {
        let text = msg.read(cx).value().to_string();
        if text.is_empty() && !amend {
            self.commit_hub.drafts.remove(&co.git_dir);
        } else {
            self.commit_hub
                .drafts
                .insert(co.git_dir.clone(), (text, amend));
        }
    }

    /// 读取指定检出当前在途的 AI 流式预览文本（若无或为空则返回 `None`）。
    pub(in crate::preview) fn ai_stream_preview_for(
        &self,
        co: &CheckoutIdentity,
    ) -> Option<String> {
        match self.commit_hub.jobs.get(&co.git_dir) {
            Some(AiCommitJobState::Running { stream_preview, .. }) => {
                let raw = stream_preview.lock().ok()?.clone();
                let trimmed = raw.trim();
                (!trimmed.is_empty()).then(|| trimmed.to_owned())
            }
            _ => None,
        }
    }

    /// 主动取消指定检出当前正在运行的 AI 提交说明生成任务。
    pub(in crate::preview) fn cancel_commit_message_job(&mut self, cx: &mut Context<Self>) {
        let Some(key) = self
            .git
            .as_ref()
            .map(|p| p.snapshot.checkout.git_dir.clone())
        else {
            return;
        };
        if let Some(AiCommitJobState::Running { cancel, .. }) = self.commit_hub.jobs.remove(&key) {
            cancel.cancel();
            self.receipt = Some("已停止 AI 生成提交说明".into());
            cx.notify();
        }
    }

    /// 返回指定检出的提交前 Diff 风险自检状态。
    pub(in crate::preview) fn risk_job_for(
        &self,
        co: &CheckoutIdentity,
    ) -> Option<&RiskCheckJobState> {
        self.commit_hub.risk_jobs.get(&co.git_dir)
    }

    /// 主动取消指定检出当前正在运行的提交前 AI 自检任务。
    pub(in crate::preview) fn cancel_risk_check_job(&mut self, cx: &mut Context<Self>) {
        let Some(key) = self
            .git
            .as_ref()
            .map(|p| p.snapshot.checkout.git_dir.clone())
        else {
            return;
        };
        if let Some(RiskCheckJobState::Running { cancel, .. }) =
            self.commit_hub.risk_jobs.remove(&key)
        {
            cancel.cancel();
            self.receipt = Some("已停止提交前 AI 自检".into());
            cx.notify();
        }
    }

    /// 切回检出时优先回填后台已完成的 AI 提交说明，其次恢复之前保存的草稿。
    pub(in crate::preview) fn restore_or_apply_commit_draft(
        &mut self,
        co: &CheckoutIdentity,
        msg: &Entity<TextareaState>,
        amend: &mut bool,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let cloned_state = match self.commit_hub.jobs.get(&co.git_dir) {
            Some(AiCommitJobState::Ready {
                agent_name,
                message,
            }) => Some(Ok((agent_name.clone(), message.clone()))),
            Some(AiCommitJobState::Failed(err)) => Some(Err(err.clone())),
            Some(AiCommitJobState::Running { .. }) | None => None,
        };
        match cloned_state {
            Some(Ok((agent_name, message))) => {
                self.commit_hub.jobs.remove(&co.git_dir);
                let saved_amend = self
                    .commit_hub
                    .drafts
                    .get(&co.git_dir)
                    .map_or(*amend, |(_, a)| *a);
                *amend = saved_amend;
                msg.update(cx, |s, cx| s.set_value(message.clone(), w, cx));
                self.commit_hub
                    .drafts
                    .insert(co.git_dir.clone(), (message, saved_amend));
                self.receipt = Some(format!("已回填 {agent_name} 生成的提交说明"));
                self.error = None;
                return;
            }
            Some(Err(err)) => {
                self.commit_hub.jobs.remove(&co.git_dir);
                self.error = Some(format!("AI 生成失败 · {err}"));
            }
            None => {}
        }
        if msg.read(cx).value().is_empty()
            && let Some((draft, saved_amend)) = self.commit_hub.drafts.get(&co.git_dir).cloned()
        {
            msg.update(cx, |s, cx| s.set_value(draft, w, cx));
            *amend = saved_amend;
        }
    }

    /// 切到已有缓存的仓库页签时零延迟显示，并在后台静默核验最新引用与状态。
    pub(in crate::preview) fn switch_git_tab(
        &mut self,
        query: Query,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(page) = &mut self.git
            && let Some(pos) = page.inactive.iter().position(|t| {
                Self::same_checkout(&t.query.checkout, &query.checkout) && t.cached.is_some()
            })
        {
            let target = page.inactive.remove(pos);
            if let Some(cached) = target.cached {
                let mut tabs = std::mem::take(&mut page.tabs);
                let mut inactive = std::mem::take(&mut page.inactive);
                let mut collapsed_tab_groups = std::mem::take(&mut page.collapsed_tab_groups);
                let old_page = self.git.take();
                if let Some(old) = old_page {
                    self.save_commit_draft(
                        &old.query.checkout,
                        &old.commit_msg,
                        old.commit_amend,
                        cx,
                    );
                    inactive.push(old.save_tab());
                }
                // 限制后台缓存的仓库快照数量，防止长会话内存无限增长。
                let excess = inactive.len().saturating_sub(MAX_CACHED_REPO_TABS);
                for slot in inactive.iter_mut().take(excess) {
                    slot.cached = None;
                }
                let board = self.board.as_ref();
                let target_head = Some(&cached.snapshot.head);
                let req_of = |co: &CheckoutIdentity| -> Option<String> {
                    let head = if co == &query.checkout {
                        target_head
                    } else {
                        inactive
                            .iter()
                            .find(|t| &t.query.checkout == co)
                            .and_then(|t| t.cached.as_ref())
                            .map(|c| &c.snapshot.head)
                    };
                    resolve_req_for_checkout(board, co, head).map(|(id, _)| id)
                };
                if let Some(req_id) = req_of(&query.checkout) {
                    collapsed_tab_groups.remove(&req_id);
                }
                if !tabs
                    .iter()
                    .any(|co| Self::same_checkout(co, &query.checkout))
                {
                    insert_tab_grouped(&mut tabs, query.checkout.clone(), req_of);
                }
                let badges = cached.badges;
                let commit_msg = cx.new(|cx| {
                    TextareaState::new(w, cx)
                        .rows(5)
                        .placeholder("输入提交说明（首行为标题，空一行后可写多行正文）")
                });
                let pending_bg = self.pending_bg_run.take();
                let active_bg_run = pending_bg
                    .filter(|id| self.bg_run_by_id(*id).is_some())
                    .or_else(|| self.latest_bg_for_checkout(&query.checkout).map(|r| r.id));
                let term_open = pending_bg.is_some()
                    || active_bg_run
                        .and_then(|id| self.bg_run_by_id(id))
                        .is_some_and(|r| r.is_running());
                let restored_query = target.query.clone();
                let mut next = self.assemble_git_page(
                    GitPageInit {
                        query: restored_query.clone(),
                        tabs,
                        inactive,
                        collapsed_tab_groups,
                        snapshot: cached.snapshot,
                        status: cached.status,
                        tree: cached.tree,
                        action_records: cached.action_records,
                        nav: target.nav,
                        layout: target.layout,
                        badges,
                        authors: cached.authors,
                        max_lane: cached.max_lane,
                        author: target.author,
                        compare_base: target.compare_base,
                        file_tree_mode: self.ui_state.git_file_tree,
                        graph: cached.graph,
                        graph_state: cached.graph_state,
                        mode: cached.mode,
                        search: target.search,
                        detail: cached.detail,
                        scroll: target.scroll,
                        files_scroll: target.files_scroll,
                        patch_scroll: target.patch_scroll,
                        focused_ref_key: target.focused_ref_key,
                        commit_msg,
                        commit_amend: false,
                        changes_filter: target.changes_filter,
                        changes_folded_dirs: target.changes_folded_dirs,
                        review_options: target.review_options,
                        staged_folded: target.staged_folded,
                        unstaged_folded: target.unstaged_folded,
                        generated_folded: target.generated_folded,
                        changes_scroll: target.changes_scroll,
                        repo_files_search: Some(target.repo_files_search),
                        repo_files_folded: target.repo_files_folded,
                        repo_files_selected: target.repo_files_selected,
                        repo_files_list_scroll: target.repo_files_list_scroll,
                        repo_files_preview_scroll: target.repo_files_preview_scroll,
                        repo_files_all: cached.repo_files_all,
                        repo_files_loaded_oid: cached.repo_files_loaded_oid,
                        repo_files_loaded: cached.repo_files_loaded,
                        repo_files_preview: cached.repo_files_preview,
                        repo_files_preview_lines: cached.repo_files_preview_lines,
                        file_history: target.file_history,
                        diff_find_input: Some(target.diff_find_input),
                        diff_find_open: target.diff_find_open,
                        term: TermDrawerState {
                            open: term_open,
                            expanded: target.term_expanded,
                            active_bg_run,
                            history: target.term_history,
                        },
                        selected_req_id: target.selected_req_id,
                        annotations: target.annotations,
                        checkpoints_open: target.checkpoints_open,
                        checkpoints_entries: target.checkpoints_entries,
                        checkpoints_active_diff: target.checkpoints_active_diff,
                        checkpoints_compare_from: target.checkpoints_compare_from,
                        quick_cmds: cached.quick_cmds,
                    },
                    w,
                    cx,
                );
                self.restore_or_apply_commit_draft(
                    &next.query.checkout,
                    &next.commit_msg,
                    &mut next.commit_amend,
                    w,
                    cx,
                );
                next.filter(cx);
                let snap_for_bus = next.snapshot.clone();
                let status_for_bus = next.status.clone();
                self.git = Some(next);
                self.publish_git_projection(&snap_for_bus, &status_for_bus);
                self.persist_ui_state(cx);
                self.set_active_view(PrimaryView::Git, cx);
                let pending_mode = if self
                    .pending_initial_mode
                    .as_ref()
                    .is_some_and(|(co, _)| Self::same_checkout(co, &query.checkout))
                {
                    self.pending_initial_mode.take().map(|(_, m)| m)
                } else {
                    None
                };
                if let Some(mode) = pending_mode {
                    self.switch_git_mode(mode, w, cx);
                }
                if pending_mode != Some(GitMode::Changes)
                    && self
                        .git
                        .as_ref()
                        .is_some_and(|p| p.mode == GitMode::Changes)
                {
                    self.refresh_changes_context(w, cx);
                }
                cx.notify();
                self.open_git_with_silence(restored_query.for_refresh(), true, w, cx);
                return;
            }
        }
        self.open_git(query.for_refresh(), w, cx);
    }

    /// 订阅变更文件过滤框。
    pub(in crate::preview) fn subscribe_changes_filter(
        &self,
        input: &Entity<InputState>,
        cx: &mut Context<Self>,
    ) -> Subscription {
        cx.subscribe(input, |v, src, event: &InputEvent, cx| {
            if let Some(p) = &mut v.git
                && src == p.changes.filter
                && matches!(event, InputEvent::Change)
            {
                p.changes.reset_selection();
                cx.notify();
            }
        })
    }

    /// 订阅差异页内搜索框（实时匹配、回车跳下一处、`Shift+Enter` 跳上一处）。
    pub(in crate::preview) fn subscribe_diff_find(
        &self,
        input: &Entity<InputState>,
        cx: &mut Context<Self>,
    ) -> Subscription {
        cx.subscribe(input, |v, src, event: &InputEvent, cx| {
            let is_match = v.git.as_ref().is_some_and(|p| src == p.diff_find.input);
            if !is_match {
                return;
            }
            match event {
                InputEvent::Change => {
                    if let Some(p) = &mut v.git {
                        p.recompute_diff_find(cx);
                    }
                    cx.notify();
                }
                InputEvent::PressEnter { secondary, .. } => {
                    v.step_diff_find(!*secondary, cx);
                }
                _ => {}
            }
        })
    }

    /// 打开并聚焦差异页内搜索条。
    pub(in crate::preview) fn open_diff_find(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if let Some(p) = &mut self.git {
            p.diff_find.open = true;
            p.recompute_diff_find(cx);
            let input = p.diff_find.input.clone();
            input.update(cx, |s, cx| s.focus(w, cx));
            cx.notify();
        }
    }

    /// 关闭差异页内搜索条并恢复焦点。
    pub(in crate::preview) fn close_diff_find(
        &mut self,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let was_open = self.git.as_ref().is_some_and(|p| p.diff_find.open);
        if !was_open {
            return false;
        }
        if let Some(p) = &mut self.git {
            p.diff_find.close();
        }
        w.focus(&self.focus, cx);
        cx.notify();
        true
    }

    /// 在差异页内搜索命中项间循环跳转，必要时自动展开所在折叠区间并居中滚动。
    pub(in crate::preview) fn step_diff_find(&mut self, forward: bool, cx: &mut Context<Self>) {
        let Some(p) = &mut self.git else { return };
        let count = p.diff_find.matches.len();
        if count == 0 {
            return;
        }
        p.diff_find.cursor = (p.diff_find.cursor + if forward { 1 } else { count - 1 }) % count;
        if let Some(line_idx) = p.diff_find.matches.get(p.diff_find.cursor).map(|(i, _)| *i)
            && let Some(row_idx) = p.detail.patch.reveal_and_row_for_line_idx(line_idx)
        {
            p.patch_scroll
                .scroll_to_item_strict(row_idx, ScrollStrategy::Center);
        }
        cx.notify();
    }

    /// 根据检出路径和分支名匹配已加载需求文档库中的对应需求及分工仓。
    pub(in crate::preview) fn find_linked_requirement(
        &self,
        co: &CheckoutIdentity,
        head: &gitspace_domain::Head,
    ) -> Option<(String, String, Option<String>, Option<String>)> {
        let branch = match head {
            gitspace_domain::Head::Branch(b) => b.as_str(),
            gitspace_domain::Head::Detached(_) => "",
        };
        let path_str = co.relative_path.display().to_string();
        if let Some(b) = &self.board {
            for page in b.pages() {
                let id = &page.document.key.id;
                if branch.contains(id) || path_str.contains(id) {
                    let repo_rel = page.document.project.as_ref().and_then(|proj| {
                        proj.repositories
                            .iter()
                            .find(|r| {
                                path_str.ends_with(&r.repo)
                                    || co.relative_path.file_name().and_then(|s| s.to_str())
                                        == Some(r.repo.as_str())
                            })
                            .map(|r| r.repo.clone())
                            .or_else(|| proj.repositories.first().map(|r| r.repo.clone()))
                    });
                    return Some((
                        id.clone(),
                        page.document.title.clone(),
                        repo_rel,
                        page.document.state.clone(),
                    ));
                }
            }
        }
        // 未加载需求库或尚无文档时，复用工作树通用需求编号提取规则。
        if let Some((id, title)) = super::work::extract_req_from_worktree(branch, &co.relative_path)
        {
            return Some((id, title, None, None));
        }
        None
    }

    /// 切换 Git 顶层模式（提交历史 / 工作区变更 / 仓库文件）。
    pub(in crate::preview) fn switch_git_mode(
        &mut self,
        target: GitMode,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match target {
            GitMode::Changes => {
                self.refresh_changes_context(w, cx);
                self.git_detail(None, 0, w, cx);
                // 切入「工作区变更」后仅轻量重扫工作区状态，避免重扫全仓历史提交与引用树。
                self.refresh_active_status_background(w, cx);
            }
            GitMode::History => {
                if let Some(i) = self.git.as_ref().and_then(|p| p.visible.first().copied()) {
                    self.git_detail(Some(i), 0, w, cx);
                } else if let Some(p) = &mut self.git {
                    p.mode = GitMode::History;
                    p.detail = Details::default();
                    cx.notify();
                }
            }
            GitMode::Files => self.load_repo_files(w, cx),
        }
    }

    /// 轻量后台刷新当前激活检出的工作区与暂存区状态（不重扫提交历史）。
    pub(in crate::preview) fn refresh_active_status_background(
        &mut self,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.tab_active || self.git_busy() || w.has_active_dialog(cx) {
            return;
        }
        let Some(checkout) = self.git.as_ref().map(|p| p.query.checkout.clone()) else {
            return;
        };
        let catalog = self.session.catalog.clone();
        let dedup = Some(format!("status:{}", checkout.git_dir.display()));
        self.watch.last_git_auto_refresh = Some(std::time::Instant::now());
        self.run_read(
            Lane::GitStatus,
            "刷新变更状态",
            dedup,
            w,
            cx,
            move |db, cancel| {
                let reader = LocalWorkspace::with_cancel(db, catalog, cancel);
                let status = reader.checkout_status(&checkout)?;
                Ok(Response::StatusRefreshed {
                    checkout,
                    status,
                    message: String::new(),
                    affected_path: None,
                    was_staged: None,
                }
                .outcome())
            },
        );
    }

    /// 静默刷新当前激活 Git 检出，保留未提交草稿、筛选条件与当前所处模式。
    pub(in crate::preview) fn refresh_active_git_background(
        &mut self,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.tab_active || self.git_busy() || w.has_active_dialog(cx) {
            return;
        }
        let Some(q) = self.git.as_ref().map(|p| p.query.for_refresh()) else {
            return;
        };
        self.watch.last_git_auto_refresh = Some(std::time::Instant::now());
        self.open_git_with_silence(q, true, w, cx);
    }

    /// 使匹配提示（或全部）的后台非激活 Git 页签缓存失效，确保切换回去时拉取最新实况。
    /// 不可变提交对象缓存（`GitCache`）以 `RepoKey` + 完整对象号寻址，无需随工作区刷新清空。
    pub(in crate::preview) fn invalidate_inactive_git_tabs(&mut self, repo_hint: Option<&str>) {
        let Some(p) = &mut self.git else {
            return;
        };
        for slot in &mut p.inactive {
            let matched = match repo_hint {
                None => true,
                Some(hint) => checkout_matches_hint(&slot.query.checkout, hint),
            };
            if matched {
                slot.cached = None;
            }
        }
    }

    /// 订阅当前 Git 页的历史搜索输入框事件。输入变动时取消进行中的内容搜索。
    pub(in crate::preview) fn subscribe_git_search(
        &self,
        search: &Entity<InputState>,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> Subscription {
        cx.subscribe_in(search, w, |v, src, e: &InputEvent, w, cx| {
            if matches!(e, InputEvent::PressEnter { .. })
                && v.git.as_ref().is_some_and(|p| src == &p.search)
            {
                v.search_loaded(w, cx);
                return;
            }
            if let Some(p) = &mut v.git
                && src == &p.search
                && matches!(e, InputEvent::Change)
            {
                v.tasks.cancel_lane(Lane::GitSearch);
                if p.mode != GitMode::History && !src.read(cx).value().is_empty() {
                    p.mode = GitMode::History;
                    p.detail = Details::default();
                }
                p.found = None;
                p.full_search = None;
                p.filter(cx);
                p.scroll.scroll_to_item(0, ScrollStrategy::Top);
                cx.notify()
            }
        })
    }

    /// 判断两个检出身份是否指向同一物理检出位置（支持主仓与同一工作树路径归一化比对）。
    pub(in crate::preview) fn same_checkout(a: &CheckoutIdentity, b: &CheckoutIdentity) -> bool {
        if a.repo != b.repo {
            return false;
        }
        a.git_dir == b.git_dir
            || (a.git_dir == a.repo.common.path && b.git_dir == b.repo.common.path)
            || a.relative_path == b.relative_path
    }

    /// 打开或切换检出（按 `git_reuse_tab` 设置决定复用已有同检出页签还是新开）。
    pub(in crate::preview) fn open_or_switch_git(
        &mut self,
        query: Query,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.ui_state.git_reuse_tab
            && let Some(p) = &self.git
        {
            if Self::same_checkout(&p.query.checkout, &query.checkout) {
                self.set_active_view(PrimaryView::Git, cx);
                let pending_mode = if self
                    .pending_initial_mode
                    .as_ref()
                    .is_some_and(|(co, _)| Self::same_checkout(co, &query.checkout))
                {
                    self.pending_initial_mode.take().map(|(_, m)| m)
                } else {
                    None
                };
                if let Some(mode) = pending_mode {
                    self.switch_git_mode(mode, w, cx);
                }
                if pending_mode != Some(GitMode::Changes)
                    && self
                        .git
                        .as_ref()
                        .is_some_and(|p| p.mode == GitMode::Changes)
                {
                    self.refresh_changes_context(w, cx);
                }
                if let Some(bg_id) = self.pending_bg_run.take() {
                    let focus = self
                        .bg_run_by_id(bg_id)
                        .map(|r| r.terminal.read(cx).focus_handle());
                    if let Some(p) = &mut self.git {
                        p.term.active_bg_run = Some(bg_id);
                        p.term.open = true;
                    }
                    if let Some(fh) = focus {
                        w.focus(&fh, cx);
                    }
                } else {
                    self.focus_if_active(w, cx);
                }
                cx.notify();
                return;
            }
            if let Some(existing) = p
                .tabs
                .iter()
                .find(|co| Self::same_checkout(co, &query.checkout))
                .cloned()
            {
                let target_q = p
                    .inactive
                    .iter()
                    .find(|t| Self::same_checkout(&t.query.checkout, &existing))
                    .map(|t| t.query.clone())
                    .unwrap_or_else(|| self.query_for_checkout(existing));
                self.switch_git_tab(target_q, w, cx);
                return;
            }
        }
        if !self.ui_state.git_reuse_tab
            && let Some(p) = &mut self.git
        {
            p.inactive
                .retain(|t| !Self::same_checkout(&t.query.checkout, &query.checkout));
        }
        self.open_git(query, w, cx);
    }

    /// 切仓、切换引用、刷新使用分阶段读取：先载入引用与提交图，再按需异步加载文件清单与单文件差异。
    pub(in crate::preview) fn open_git(
        &mut self,
        query: Query,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_git_with_silence(query, false, w, cx);
    }

    /// 打开或刷新 Git 视图；`silent == true` 时在后台更新快照而不抢占当前主视图焦点。
    pub(in crate::preview) fn open_git_with_silence(
        &mut self,
        query: Query,
        silent: bool,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.may_switch_view() {
            return;
        }
        let catalog = self.session.catalog.clone();
        let query_id = query.filter_identity();
        let prev = self.git.as_ref().and_then(|p| {
            if p.query.checkout == query.checkout {
                (p.query.filter_identity() == query_id
                    || p.mode == GitMode::Changes && query_id.1.is_empty())
                .then(|| p.location())
            } else {
                p.inactive
                    .iter()
                    .find(|t| {
                        t.query.checkout == query.checkout && t.query.filter_identity() == query_id
                    })
                    .map(|t| t.location.clone())
            }
        });
        let dedup = Some(format!(
            "{}:{}:{}",
            query.checkout.git_dir.display(),
            query.dedup_anchor_key(),
            query.limit
        ));
        let same_silent_checkout = silent
            && self
                .git
                .as_ref()
                .is_some_and(|p| Self::same_checkout(&p.query.checkout, &query.checkout));
        self.tasks.cancel_lane(Lane::GitPageMore);
        self.tasks.cancel_lane(Lane::GitCommit);
        // 后台静默重扫同一检出时保留在途的 Diff/Blame 读取，避免切入变更视图首帧把刚发起的 Diff 误杀。
        if !same_silent_checkout {
            self.tasks.cancel_lane(Lane::GitDiff);
            self.tasks.cancel_lane(Lane::GitBlame);
        }
        self.tasks.cancel_lane(Lane::GitSearch);
        let ref_prefs = self.ui_state.clone();
        let ws_key = self.workspace_key();
        self.run_read(
            Lane::GitRepo,
            "读取本地 Git",
            dedup,
            w,
            cx,
            move |db, cancel| {
                let mut query = query;
                let reader = LocalWorkspace::with_cancel(db.clone(), catalog, cancel);
                query.resolve(&reader)?;
                let h = reader.history_tips(&query.checkout, &query.tips(), query.limit)?;
                query.validate(&h)?;
                Ok(assemble_loaded_response(
                    &db,
                    &reader,
                    query,
                    Arc::new(h),
                    prev,
                    ws_key,
                    &ref_prefs,
                    silent,
                    None,
                )?
                .outcome())
            },
        );
    }

    /// 增量分页加载下一批拓扑提交，仅对新增提交续算泳道，避免全量重算与覆盖最新状态。
    pub(in crate::preview) fn load_more_commits(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let Some(p) = &mut self.git else { return };
        if !p.snapshot.has_more
            || p.snapshot.commits.len() >= 10_000
            || self.tasks.is_loading(Lane::GitRepo)
        {
            return;
        }
        p.page_error = None;
        let h = p.snapshot.clone();
        let checkout = p.query.checkout.clone();
        let anchors = p.query.anchors.clone();
        let excluded_ref_names = p.query.excluded_ref_names.clone();
        let mut graph_state = p.graph_state.clone();
        let tips = p.query.tips();
        let skip = h.commits.len();
        let page_size = self.default_page_size();
        let step = page_size.min(10_000usize.saturating_sub(skip));
        if step == 0 {
            return;
        }
        let dedup = Some(format!(
            "more:{}:{}:{skip}",
            checkout.git_dir.display(),
            anchors_key(&anchors)
        ));
        let catalog = self.session.catalog.clone();
        self.run_read(
            Lane::GitPageMore,
            "加载更多提交",
            dedup,
            w,
            cx,
            move |db, cancel| {
                let reader = LocalWorkspace::with_cancel(db, catalog, cancel);
                match reader.history_page(&h, &tips, skip, step) {
                    Ok((more, has_more)) => {
                        let seen: BTreeSet<&Oid> = h.commits.iter().map(|c| &c.oid).collect();
                        let new_commits: Vec<Commit> = more
                            .into_iter()
                            .filter(|c| !seen.contains(&c.oid))
                            .collect();
                        let more_lanes = graph_state.push_commits(&new_commits);
                        let max_lane = graph_state.max_lane();
                        Ok(Response::MoreCommits {
                            checkout,
                            anchors,
                            excluded_ref_names,
                            new_commits,
                            more_lanes,
                            has_more,
                            graph_state,
                            max_lane,
                        }
                        .outcome())
                    }
                    Err(e) if e.kind() == io::ErrorKind::Interrupted => Err(e),
                    Err(e) => Ok(Response::MoreError {
                        checkout,
                        anchors,
                        error: e.to_string(),
                    }
                    .outcome()),
                }
            },
        );
    }
}
