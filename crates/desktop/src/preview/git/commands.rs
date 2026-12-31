//! Git 操作可从顶栏、引用或提交进入。右键绑定完整对象，入口只打开参数或影响核对。
use super::*;
use GitAction::*;

/// 判断路径是否位于工作区 `.templates` 目录下（本地开发模板工作树）。
pub(in crate::preview) fn is_template_worktree_path(path: &Path) -> bool {
    path.components()
        .any(|c| c.as_os_str() == std::ffi::OsStr::new(".templates"))
}

/// 固定操作与工具栏、菜单使用同一组图标。
fn glyph(a: GitAction) -> &'static str {
    match a {
        Stage => "plus",
        Unstage => "minus",
        StageAll => "plus",
        UnstageAll => "minus",
        DiscardFile => "undo-2",
        CommitIndex => "git-commit-horizontal",
        AmendCommit => "file-pen-line",
        Fetch => "refresh-cw",
        Push => "arrow-up-from-line",
        Pull => "arrow-down-to-line",
        NewBranch => "git-branch-plus",
        DeleteBranch | DeleteTag | DropStash => "trash",
        Switch => "git-branch",
        Merge => "git-merge",
        Rebase => "git-pull-request",
        ResetSoft | ResetMixed | ResetHard => "rotate-ccw",
        Revert => "undo-2",
        Pick => "cherry",
        DropCommit => "trash",
        CreateTag => "tag",
        ApplyStash | PopStash => "archive-restore",
        SaveStash => "archive",
        WorktreeAdd => "folder-plus",
        WorktreeRemove => "folder-minus",
        WorktreePrune => "trash",
    }
}

/// 带对象的菜单只在原仓原请求仍在时打开。新查询期间到达的点击一律丢弃。
fn item(
    owner: &WeakEntity<WorkspacePreview>,
    ticket: u64,
    action: GitAction,
    id: Option<Oid>,
    name: Option<String>,
) -> PopupMenuItem {
    let view = owner.clone();
    PopupMenuItem::new(action.label())
        .icon(shell::menu_icon(glyph(action)))
        .on_click(move |_, w, cx| {
            let _ = view.update(cx, |v, cx| {
                if ticket == v.ticket {
                    v.choose_action(action, id.clone(), name.as_deref(), w, cx);
                }
            });
        })
}

/// 同一提交可以来自分支、标签或图上的节点。仅显示与当前对象匹配的快捷操作。
pub(super) fn object_menu(
    mut menu: PopupMenu,
    owner: WeakEntity<WorkspacePreview>,
    ticket: u64,
    id: Oid,
    name: Option<String>,
    cx: &App,
) -> PopupMenu {
    let Some(view) = owner.upgrade() else {
        return menu;
    };
    let Some(p) = &view.read(cx).git else {
        return menu;
    };
    let short = name
        .as_deref()
        .and_then(|s| s.splitn(3, '/').nth(2))
        .map(str::to_owned);
    let copy = id.clone();
    menu = menu.item(
        PopupMenuItem::new(format!("复制 SHA   {}", id.short()))
            .icon(shell::menu_icon("copy"))
            .on_click(move |_, _, cx| {
                cx.write_to_clipboard(ClipboardItem::new_string(copy.as_str().to_owned()))
            }),
    );
    if let Some(text) = short.clone() {
        menu = menu.item(
            PopupMenuItem::new("复制引用名")
                .icon(shell::menu_icon("git-branch"))
                .on_click(move |_, _, cx| {
                    cx.write_to_clipboard(ClipboardItem::new_string(text.clone()))
                }),
        );
    }
    let can_compare = p.snapshot.commits.iter().any(|c| c.oid == id)
        || p.snapshot
            .refs
            .iter()
            .any(|r| r.commit.as_ref() == Some(&id));
    if can_compare {
        let view = owner.clone();
        let base = id.clone();
        menu = menu.separator().item(
            PopupMenuItem::new("设为比较起点")
                .icon(shell::menu_icon("pin"))
                .on_click(move |_, _, cx| {
                    let _ = view.update(cx, |v, cx| {
                        if ticket == v.ticket
                            && let Some(p) = &mut v.git
                        {
                            p.compare_base = Some(base.clone());
                            cx.notify();
                        }
                    });
                }),
        );
        let origin = p.compare_base.as_ref().or(p.snapshot.oid.as_ref());
        if let Some(left) = origin.filter(|l| **l != id).cloned() {
            let right = id.clone();
            let view = owner.clone();
            menu = menu.item(
                PopupMenuItem::new(format!("比较  {} → {}", left.short(), id.short()))
                    .icon(shell::menu_icon("git-compare"))
                    .on_click(move |_, w, cx| {
                        let _ = view.update(cx, |v, cx| {
                            if ticket == v.ticket {
                                v.compare_git(left.clone(), right.clone(), w, cx);
                            }
                        });
                    }),
            );
        }
    }
    let mut actions = vec![];
    match name.as_deref() {
        Some(n) if n.starts_with("refs/heads/") => {
            actions.extend([Switch, NewBranch, Merge, CreateTag, DeleteBranch]);
        }
        Some(n) if n.starts_with("refs/tags/") => actions.extend([NewBranch, DeleteTag]),
        Some(n) if n.starts_with("refs/remotes/") => actions.extend([NewBranch, Merge]),
        Some(n) if p.snapshot.stashes.iter().any(|s| s.selector == n) => {
            actions.extend([ApplyStash, PopStash, DropStash])
        }
        Some(_) => {}
        None => {
            if p.snapshot.oid.as_ref() == Some(&id) {
                actions.push(AmendCommit);
            }
            actions.extend([
                NewBranch, CreateTag, Merge, Pick, Revert, Rebase, DropCommit, ResetSoft,
                ResetMixed, ResetHard,
            ]);
        }
    }
    for (i, a) in actions.into_iter().enumerate() {
        if i == 0 || a == DropCommit {
            menu = menu.separator();
        }
        let param = match a {
            Switch | DeleteBranch | DeleteTag => short.clone(),
            ApplyStash | PopStash | DropStash => name.clone(),
            _ => None,
        };
        menu = menu.item(item(&owner, ticket, a, Some(id.clone()), param));
    }
    menu.scrollable(true).max_h(px(480.))
}

/// 命令面板仅路由至已有交互入口。回车不能跳过写入前的核对。
#[derive(Clone, Copy)]
enum Destination {
    Checkout,
    Refresh,
    Locate,
    OpenEditor,
    OpenTerminal,
    Files,
    File(usize),
    Write(GitAction),
}

impl WorkspacePreview {
    /// 使用 Kit 的原生命令搜索。过滤后的索引始终指向打开时的文件或类型化操作。
    pub(in crate::preview) fn git_palette(
        &mut self,
        files: bool,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        use gpui_kit::component::command::{Command, CommandItem, CommandState};
        let Some(p) = &self.git else { return };
        if self.git_busy() || w.has_active_dialog(cx) || (files && p.detail.files.is_empty()) {
            return;
        }
        let mut choices = vec![];
        if files {
            for (i, f) in p.detail.files.iter().enumerate() {
                choices.push((
                    Destination::File(i),
                    format!("{}   {}  {}", f.code, f.side.label(), change_text(f)),
                    "file-code",
                    "",
                ));
            }
        } else {
            choices.extend([
                (
                    Destination::Checkout,
                    "切换仓库或工作树".into(),
                    "folder-git-2",
                    "checkout",
                ),
                (
                    Destination::Refresh,
                    "刷新当前仓库".into(),
                    "refresh-cw",
                    "refresh",
                ),
                (
                    Destination::Locate,
                    "定位当前分支".into(),
                    "locate-fixed",
                    "head",
                ),
                (
                    Destination::OpenEditor,
                    "用默认编辑器打开当前检出".into(),
                    "code",
                    "editor ide open",
                ),
                (
                    Destination::OpenTerminal,
                    "在默认终端打开当前检出".into(),
                    "square-terminal",
                    "terminal shell open",
                ),
            ]);
            if !p.detail.files.is_empty() {
                choices.push((
                    Destination::Files,
                    "定位变更文件".into(),
                    "file-search",
                    "files",
                ));
            }
            {
                let side = p
                    .detail
                    .row
                    .and_then(|i| p.detail.files.get(i))
                    .map(|c| &c.side);
                for a in GitAction::ALL {
                    if a == Stage && !matches!(side, Some(Side::Working | Side::New))
                        || a == Unstage && side != Some(&Side::Index)
                        || a == CommitIndex
                            && !p
                                .snapshot
                                .status
                                .changes
                                .iter()
                                .any(|c| c.side == Side::Index)
                    {
                        continue;
                    }
                    choices.push((
                        Destination::Write(a),
                        a.label().to_string(),
                        glyph(a),
                        a.key(),
                    ));
                }
            }
        }
        let items = Rc::new(choices);
        let view = cx.weak_entity();
        let ticket = self.ticket;
        let state = cx.new(|cx| CommandState::new(w, cx));
        let input = state.clone();
        w.open_dialog(cx, move |dialog, _, _| {
            let view = view.clone();
            let selected = items.clone();
            let palette = Command::new(&state)
                .placeholder(if files {
                    "按文件名或目录查找"
                } else {
                    "按名称或 Git 指令查找"
                })
                .highlight_matches(true)
                .items(items.iter().map(|(_, label, icon, keyword)| {
                    CommandItem::new()
                        .label(label.clone())
                        .icon(shell::icon(icon))
                        .keywords([*keyword])
                }))
                .on_confirm(move |index, w, cx| {
                    let Some(&(dest, ..)) = selected.get(index.row) else {
                        return;
                    };
                    w.close_dialog(cx);
                    let _ = view.update(cx, |v, cx| {
                        if ticket != v.ticket || v.git_busy() || v.git.is_none() {
                            return;
                        }
                        match dest {
                            Destination::Checkout => v.pick_checkout(w, cx),
                            Destination::Refresh => v.refresh(w, cx),
                            Destination::Locate => {
                                if let Some(p) = &mut v.git {
                                    p.layout.focus_diff = false;
                                    p.layout.refs = Some(true);
                                    if w.viewport_size().width < px(1120.) {
                                        v.pinned = Some(false);
                                    }
                                }
                                v.locate_head(w, cx);
                            }
                            Destination::Files => v.git_palette(true, w, cx),
                            Destination::OpenEditor => {
                                if let (Some(p), Some(prof)) = (&v.git, &v.session.profile) {
                                    let cwd = prof
                                        .workspace
                                        .root
                                        .path
                                        .join(&p.snapshot.checkout.relative_path);
                                    let rel =
                                        p.snapshot.checkout.relative_path.display().to_string();
                                    let br = match &p.snapshot.head {
                                        gitspace_domain::Head::Branch(name) => Some(name.clone()),
                                        gitspace_domain::Head::Detached(_) => None,
                                    };
                                    v.open_path_in_external(
                                        cwd,
                                        &rel,
                                        br.as_deref(),
                                        None,
                                        false,
                                        cx,
                                    );
                                }
                            }
                            Destination::OpenTerminal => v.open_external_terminal(cx),
                            Destination::File(i) => v.git_patch(i, w, cx),
                            Destination::Write(Stage | Unstage) => v.change_index(false, w, cx),
                            Destination::Write(a) => v.choose_action(a, None, None, w, cx),
                        }
                    });
                });
            dialog
                .w(px(520.))
                .title(if files { "变更文件" } else { "Git 命令" })
                .child(palette)
        });
        w.on_next_frame(move |w, cx| {
            if w.has_active_dialog(cx) {
                input.read(cx).focus_handle(cx).focus(w, cx);
            }
        });
    }

    /// 将点击时可见的文件版本和变更块交给快速局部暂存路径或整文件核对流程。
    pub(super) fn change_index(&mut self, by_hunk: bool, w: &mut Window, cx: &mut Context<Self>) {
        use gitspace_domain::review::Selection;
        let Some(p) = &self.git else { return };
        if p.mode != GitMode::Changes || self.git_busy() {
            return;
        }
        if by_hunk {
            let Some(id) = p.detail.patch.current_hunk() else {
                return;
            };
            self.run_partial_index_op(true, Selection::Hunk(id), w, cx);
            return;
        }
        let Some(change) = p.detail.row.and_then(|i| p.detail.files.get(i)).cloned() else {
            return;
        };
        let Some(evidence) = p.detail.patch.evidence.clone() else {
            return;
        };
        let selection = Selection::File;
        let h = p.snapshot_with_status();
        let q = p.query.clone();
        let co = q.checkout.clone();
        let catalog = self.session.catalog.clone();
        let pure_git = self.git_pure_mode();
        self.run_repo_write(&co, "核对暂存区", w, cx, move |db| {
            let plan = LocalWorkspace::new(db, catalog).prepare_index_with_mode(
                h,
                q.tips(),
                q.limit,
                &change,
                selection,
                evidence,
                pure_git,
            )?;
            Ok(Response::Impact(Box::new(plan)).outcome())
        })
    }

    /// 决策 3A：非破坏性 Hunk/行级暂存与取消暂存走轻量快速路径（无弹窗，保留 `Book::accepted` 与证据校验）。
    pub(super) fn run_partial_index_op(
        &mut self,
        stage: bool,
        selection: gitspace_domain::review::Selection,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        use gitspace_workspace::QuickIndexOp;
        if self.git_busy() {
            return;
        }
        let Some(p) = &self.git else { return };
        if p.mode != GitMode::Changes {
            return;
        }
        let Some(change) = p.detail.row.and_then(|i| p.detail.files.get(i)).cloned() else {
            return;
        };
        let Some(evidence) = p.detail.patch.evidence.clone() else {
            self.error = Some("当前差异缺少可核验指纹，请刷新后再试".into());
            cx.notify();
            return;
        };
        if (stage && !p.detail.patch.can_hunk) || (!stage && !p.detail.patch.can_unstage) {
            return;
        }
        let checkout = p.query.checkout.clone();
        let has_head = p.snapshot.oid.is_some();
        let affected_path = change.path.clone();
        let op = if stage {
            QuickIndexOp::StageSelection {
                change,
                selection,
                evidence,
            }
        } else {
            QuickIndexOp::UnstageSelection {
                change,
                selection,
                evidence,
            }
        };
        let verb = if stage {
            "正在局部暂存"
        } else {
            "正在局部取消暂存"
        };
        let catalog = self.session.catalog.clone();
        let pure_git = self.git_pure_mode();
        let co_write = checkout.clone();
        self.run_repo_write(&co_write, verb, w, cx, move |db| {
            let res = LocalWorkspace::new(db, catalog)
                .quick_index_action_with_mode(&checkout, has_head, op, pure_git)?;
            Ok(Response::StatusRefreshed {
                checkout,
                status: res.status,
                message: res.message,
                affected_path: Some(affected_path),
                was_staged: Some(stage),
            }
            .outcome())
        });
    }

    /// 决策 3A：所有局部丢弃（Hunk/行级）均弹出红色 `.danger()` 影响确认弹窗并校验 `ticket`。
    pub(super) fn confirm_discard_selection(
        &mut self,
        selection: gitspace_domain::review::Selection,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        use gitspace_domain::review::Selection;
        if self.git_busy() {
            return;
        }
        let Some(p) = &self.git else { return };
        if p.mode != GitMode::Changes || !p.detail.patch.can_hunk {
            return;
        }
        let Some(change) = p.detail.row.and_then(|i| p.detail.files.get(i)).cloned() else {
            return;
        };
        let Some(evidence) = p.detail.patch.evidence.clone() else {
            self.error = Some("当前差异缺少可核验指纹，请刷新后再试".into());
            cx.notify();
            return;
        };
        let Some((added, removed, preview)) = p.detail.patch.selection_preview(&selection) else {
            return;
        };
        let scope_label = match &selection {
            Selection::Hunk(id) => format!("变更块 {id}"),
            Selection::Lines(rows) => format!("已勾选 {} 行", rows.len()),
            Selection::File => "整个文件".to_owned(),
        };
        let file_label = change.path.display().to_string();
        let checkout = p.query.checkout.clone();
        let has_head = p.snapshot.oid.is_some();
        let ticket = self.ticket;
        let owner = cx.weak_entity();
        w.open_dialog(cx, move |dialog, _, cx| {
            let o_ok = owner.clone();
            let ch_ok = change.clone();
            let sel_ok = selection.clone();
            let ev_ok = evidence.clone();
            let co_ok = checkout.clone();
            let preview_text = preview.join("\n");
            dialog
                .w(px(520.))
                .title("确认丢弃选定变更")
                .child(
                    v_flex()
                        .gap_2()
                        .child(
                            div()
                                .text_sm()
                                .text_color(cx.theme().foreground)
                                .child(format!(
                                    "即将丢弃「{file_label}」中的{scope_label}（+{added} / −{removed}），此操作不可通过 Ctrl+Z 撤销。"
                                )),
                        )
                        .when(!preview_text.is_empty(), |col| {
                            col.child(
                                div()
                                    .id("discard-sel-preview")
                                    .w_full()
                                    .min_w_0()
                                    .max_h(px(220.))
                                    .overflow_y_scroll()
                                    .overflow_x_hidden()
                                    .p_2()
                                    .rounded(px(6.))
                                    .bg(cx.theme().muted.opacity(0.6))
                                    .border_1()
                                    .border_color(cx.theme().border)
                                    .font_family(cx.theme().mono_font_family.clone())
                                    .text_xs()
                                    .whitespace_normal()
                                    .child(preview_text),
                            )
                        }),
                )
                .footer(
                    DialogFooter::new()
                        .child(
                            Button::new("discard-sel-cancel")
                                .small()
                                .ghost()
                                .label("取消")
                                .on_click(|_, w, cx| w.close_dialog(cx)),
                        )
                        .child(
                            Button::new("discard-sel-confirm")
                                .small()
                                .danger()
                                .label("丢弃变更")
                                .on_click(move |_, w, cx| {
                                    w.close_dialog(cx);
                                    let ch = ch_ok.clone();
                                    let sel = sel_ok.clone();
                                    let ev = ev_ok.clone();
                                    let co = co_ok.clone();
                                    let _ = o_ok.update(cx, |v, cx| {
                                        if v.ticket != ticket || v.git_busy() {
                                            return;
                                        }
                                        let affected = ch.path.clone();
                                        let catalog = v.session.catalog.clone();
                                        let pure_git = v.git_pure_mode();
                                        let co_w = co.clone();
                                        v.run_repo_write(&co_w, "正在丢弃选定变更", w, cx, move |db| {
                                            let res = LocalWorkspace::new(db, catalog)
                                                .quick_index_action_with_mode(
                                                    &co,
                                                    has_head,
                                                    gitspace_workspace::QuickIndexOp::DiscardSelection {
                                                        change: ch,
                                                        selection: sel,
                                                        evidence: ev,
                                                    },
                                                    pure_git,
                                                )?;
                                            Ok(Response::StatusRefreshed {
                                                checkout: co,
                                                status: res.status,
                                                message: res.message,
                                                affected_path: Some(affected),
                                                was_staged: None,
                                            }
                                            .outcome())
                                        });
                                    });
                                }),
                        ),
                )
        });
    }

    /// 通过轻量快速路径执行单文件暂存/取消暂存，并原地刷新工作区状态。
    pub(super) fn stage_file_row(&mut self, row: usize, w: &mut Window, cx: &mut Context<Self>) {
        use gitspace_workspace::QuickIndexOp;
        if self.git_busy() {
            return;
        }
        let Some(p) = &self.git else { return };
        if p.mode != GitMode::Changes {
            return;
        }
        let Some(change) = p.detail.files.get(row).cloned() else {
            return;
        };
        if !matches!(change.side, Side::Working | Side::New | Side::Index) {
            return;
        }
        let checkout = p.query.checkout.clone();
        let has_head = p.snapshot.oid.is_some();
        let is_unstage = change.side == Side::Index;
        let affected_path = change.path.clone();
        let op = if is_unstage {
            QuickIndexOp::UnstageFile(change)
        } else {
            QuickIndexOp::StageFile(change)
        };
        let catalog = self.session.catalog.clone();
        let pure_git = self.git_pure_mode();
        let verb = if is_unstage {
            "正在取消暂存"
        } else {
            "正在暂存"
        };
        let co_write = checkout.clone();
        self.run_repo_write(&co_write, verb, w, cx, move |db| {
            let res = LocalWorkspace::new(db, catalog)
                .quick_index_action_with_mode(&checkout, has_head, op, pure_git)?;
            Ok(Response::StatusRefreshed {
                checkout,
                status: res.status,
                message: res.message,
                affected_path: Some(affected_path),
                was_staged: Some(!is_unstage),
            }
            .outcome())
        })
    }

    /// 通过轻量快速路径执行全部暂存或全部取消暂存，并原地刷新工作区状态。
    pub(super) fn stage_all_changes(
        &mut self,
        stage: bool,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        use gitspace_workspace::QuickIndexOp;
        if self.git_busy() {
            return;
        }
        let Some(p) = &self.git else { return };
        if p.mode != GitMode::Changes {
            return;
        }
        let checkout = p.query.checkout.clone();
        let has_head = p.snapshot.oid.is_some();
        let filtered = p.changes.options.category != gitspace_domain::history::ReviewFilter::All
            || !p.changes.filter.read(cx).value().trim().is_empty();
        let op = if filtered {
            let model = p.changes.display_model(
                &p.detail.files,
                p.detail.files_version,
                p.file_tree_mode,
                &p.generated_files,
                cx,
            );
            let paths = filtered_index_paths(
                &p.detail.files,
                &model.visible_order,
                stage,
                &p.generated_files,
            );
            if paths.is_empty() {
                self.receipt = Some("筛选范围内没有可操作文件".into());
                cx.notify();
                return;
            }
            if stage {
                QuickIndexOp::StagePaths(paths)
            } else {
                QuickIndexOp::UnstagePaths(paths)
            }
        } else if stage {
            let gen_pats = &p.generated_files;
            if !self.git_pure_mode() && !gen_pats.is_empty() {
                let non_gen: Vec<PathBuf> = p
                    .detail
                    .files
                    .iter()
                    .filter(|c| {
                        matches!(c.side, Side::Working | Side::New)
                            && !(c.side == Side::Working
                                && gitspace_domain::policy::matches_generated_file(
                                    &c.path.display().to_string().replace('\\', "/"),
                                    gen_pats,
                                ))
                    })
                    .map(|c| c.path.clone())
                    .collect();
                if non_gen.is_empty() {
                    self.receipt = Some("未暂存项均为构建生成文件，已跳过全量暂存".into());
                    cx.notify();
                    return;
                }
                QuickIndexOp::StagePaths(non_gen)
            } else {
                QuickIndexOp::StageAll
            }
        } else {
            QuickIndexOp::UnstageAll
        };
        let catalog = self.session.catalog.clone();
        let pure_git = self.git_pure_mode();
        let verb = if filtered {
            if stage {
                "正在暂存匹配项"
            } else {
                "正在取消暂存匹配项"
            }
        } else if stage {
            "正在全部暂存"
        } else {
            "正在全部取消暂存"
        };
        let co_write = checkout.clone();
        self.run_repo_write(&co_write, verb, w, cx, move |db| {
            let res = LocalWorkspace::new(db, catalog)
                .quick_index_action_with_mode(&checkout, has_head, op, pure_git)?;
            Ok(Response::StatusRefreshed {
                checkout,
                status: res.status,
                message: res.message,
                affected_path: None,
                was_staged: Some(stage),
            }
            .outcome())
        })
    }

    /// 精准还原「构建生成」分组下的已跟踪改动文件，不触碰其他未提交修改。
    pub(super) fn restore_generated_changes(
        &mut self,
        paths: Vec<String>,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.git_busy() || paths.is_empty() {
            return;
        }
        let Some(p) = &self.git else { return };
        let Some(ws_root) = self
            .session
            .profile
            .as_ref()
            .map(|pr| pr.workspace.root.path.clone())
        else {
            return;
        };
        let checkout = p.query.checkout.clone();
        let co_dir = ws_root.join(&checkout.relative_path);
        let co_write = checkout.clone();
        let n_req = paths.len();
        self.run_repo_write(&co_write, "还原构建生成文件", w, cx, move |_| {
            let count = gitspace_workspace::restore_tracked_paths(&co_dir, &paths)?;
            Ok(Response::Executed {
                checkout,
                result: Ok(format!("已还原 {count}/{n_req} 个构建生成文件")),
            }
            .outcome())
        });
    }

    /// 批量执行目录级暂存/取消暂存/丢弃已跟踪修改/删除未跟踪文件操作，并原地刷新工作区状态。
    pub(super) fn run_batch_index_op(
        &mut self,
        op: gitspace_workspace::QuickIndexOp,
        verb: &'static str,
        was_staged: Option<bool>,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.git_busy() {
            return;
        }
        let Some(p) = &self.git else { return };
        if p.mode != GitMode::Changes {
            return;
        }
        let checkout = p.query.checkout.clone();
        let has_head = p.snapshot.oid.is_some();
        let catalog = self.session.catalog.clone();
        let pure_git = self.git_pure_mode();
        let co_write = checkout.clone();
        self.run_repo_write(&co_write, verb, w, cx, move |db| {
            let res = LocalWorkspace::new(db, catalog)
                .quick_index_action_with_mode(&checkout, has_head, op, pure_git)?;
            Ok(Response::StatusRefreshed {
                checkout,
                status: res.status,
                message: res.message,
                affected_path: None,
                was_staged,
            }
            .outcome())
        });
    }

    /// 将指定文件的完整统一差异文本（含 `+/-` 标记）复制到系统剪贴板。
    pub(super) fn copy_file_diff(&mut self, row: usize, w: &mut Window, cx: &mut Context<Self>) {
        let Some(p) = &self.git else { return };
        let Some(change) = p.detail.files.get(row).cloned() else {
            return;
        };
        let file_name = change
            .path
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .to_string();
        if p.detail.row == Some(row)
            && let Some(text) = p.detail.patch.full_diff_text()
        {
            self.copy_with_receipt(text, format!("已复制文件差异 · {file_name}"), cx);
            return;
        }
        let checkout = p.query.checkout.clone();
        let snapshot = p.snapshot.clone();
        let catalog = self.session.catalog.clone();
        let dedup = Some(format!(
            "copy-diff:{}:{}:{:?}",
            checkout.git_dir.display(),
            change.path.display(),
            change.side
        ));
        let tab_width = self.app_prefs.git.default_tab_width.clamp(2, 8);
        self.run_read(
            Lane::GitCopy,
            "读取文件差异",
            dedup,
            w,
            cx,
            move |db, cancel| {
                let reader = LocalWorkspace::with_cancel(db, catalog, cancel);
                let patch = Patch::read_pair(
                    &reader,
                    &snapshot,
                    &change,
                    ConflictView::default(),
                    false,
                    tab_width,
                );
                let text = patch
                    .full_diff_text()
                    .ok_or_else(|| io::Error::other("该文件暂无可复制的文本差异"))?;
                Ok(Response::CopiedText {
                    text,
                    receipt: format!("已复制文件差异 · {file_name}"),
                }
                .outcome())
            },
        );
    }

    /// 将指定未跟踪文件安全追加到仓库 `.gitignore` 并刷新工作区状态。
    pub(super) fn ignore_untracked_file(
        &mut self,
        path: PathBuf,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.run_batch_index_op(
            gitspace_workspace::QuickIndexOp::IgnorePath(path),
            "正在添加到 .gitignore",
            None,
            w,
            cx,
        );
    }

    /// 读取当前检出目录下的工作区文本文件并复制到剪贴板（校验相对路径与 2 MiB 上限）。
    pub(super) fn copy_checkout_file_content(
        &mut self,
        rel_path: PathBuf,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(root) = self.git_checkout_root() else {
            return;
        };
        if !gitspace_domain::history::work_path(&rel_path) {
            self.error = Some("文件路径非法，无法读取".into());
            cx.notify();
            return;
        }
        let file_name = rel_path
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .to_string();
        let dedup = Some(format!(
            "copy-content:{}:{}",
            root.display(),
            rel_path.display()
        ));
        self.run_read(
            Lane::GitCopy,
            "读取文件内容",
            dedup,
            w,
            cx,
            move |_, _| {
                let root_canon = root
                    .canonicalize()
                    .map_err(|e| io::Error::other(format!("无法解析仓库根目录 · {e}")))?;
                let full = root.join(&rel_path);
                let meta = std::fs::symlink_metadata(&full)
                    .map_err(|e| io::Error::other(format!("无法访问文件 · {e}")))?;
                if !meta.file_type().is_file() {
                    return Err(io::Error::other("目标不是普通文件，无法复制全文"));
                }
                let full_canon = full
                    .canonicalize()
                    .map_err(|e| io::Error::other(format!("无法解析文件路径 · {e}")))?;
                if !full_canon.starts_with(&root_canon) {
                    return Err(io::Error::other("目标文件路径超出仓库边界，已拒绝读取"));
                }
                if meta.len() > 2 * 1024 * 1024 {
                    return Err(io::Error::other("文件超过 2 MiB，请用外部编辑器打开复制"));
                }
                let text = std::fs::read_to_string(&full)
                    .map_err(|_| io::Error::other("文件非 UTF-8 文本或包含二进制内容"))?;
                let lines = text.lines().count();
                let chars = text.chars().count();
                Ok(Response::CopiedText {
                    text,
                    receipt: format!("已复制文件全文 · {file_name}（{lines} 行，{chars} 字符）"),
                }
                .outcome())
            },
        );
    }

    /// 切换至「仓库文件」视图并展开祖先目录、清理阻挡过滤、滚动定位并预览目标路径。
    pub(super) fn open_in_repo_files(
        &mut self,
        path: PathBuf,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let mut need_clear_filter = false;
        if let Some(p) = &mut self.git {
            let mut cur = path.parent();
            while let Some(dir) = cur {
                let s = dir.display().to_string();
                if !s.is_empty() {
                    p.repo_files.unfold_dir(&s);
                }
                cur = dir.parent();
            }
            let q = p.repo_files.search.read(cx).value().trim().to_lowercase();
            if !q.is_empty() && !path.display().to_string().to_lowercase().contains(&q) {
                need_clear_filter = true;
            }
        }
        if need_clear_filter && let Some(p) = &mut self.git {
            p.repo_files
                .search
                .update(cx, |s, cx| s.set_value(String::new(), w, cx));
            p.repo_files.filter(cx);
        }
        let need_list = self.git.as_ref().is_some_and(|p| !p.repo_files.loaded);
        if need_list {
            self.load_repo_files(w, cx);
        }
        self.load_repo_file_preview(path.clone(), w, cx);
        if let Some(p) = &mut self.git {
            p.repo_files.scroll_to_file(&path, p.file_tree_mode);
        }
    }

    /// 弹出目录级破坏性操作（批量丢弃修改或删除未跟踪文件）确认弹窗，展示受影响路径清单。
    pub(super) fn confirm_batch_dir_destructive(
        &self,
        dir_label: String,
        paths: Vec<PathBuf>,
        delete_untracked: bool,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if paths.is_empty() || self.git_busy() {
            return;
        }
        let owner = cx.weak_entity();
        let ticket = self.ticket;
        let count = paths.len();
        let title = if delete_untracked {
            format!("删除目录未跟踪文件 · {count} 个")
        } else {
            format!("丢弃目录修改 · {count} 个")
        };
        let notice_text = if delete_untracked {
            format!("将永久删除「{dir_label}」下的 {count} 个未跟踪文件，此操作不可恢复。")
        } else {
            format!("将丢弃「{dir_label}」下 {count} 个已跟踪文件的工作区修改，此操作不可恢复。")
        };
        let confirm_label = if delete_untracked {
            "确认删除未跟踪文件"
        } else {
            "确认丢弃修改"
        };
        let verb = if delete_untracked {
            "正在删除未跟踪文件"
        } else {
            "正在丢弃目录修改"
        };
        let list_paths = paths.clone();
        w.open_dialog(cx, move |dialog, _, cx| {
            let t = cx.theme();
            let owner = owner.clone();
            let action_paths = paths.clone();
            let mut list = v_flex().w_full();
            for (i, p) in list_paths.iter().enumerate() {
                list = list.child(
                    h_flex()
                        .id(("batch-dir-f", i))
                        .w_full()
                        .h(px(26.))
                        .px_2p5()
                        .gap_2()
                        .items_center()
                        .when(i > 0, |r| {
                            r.border_t_1().border_color(t.border.opacity(0.45))
                        })
                        .child(
                            shell::icon(shell::file_icon(p))
                                .size(px(13.))
                                .flex_shrink_0(),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_xs()
                                .text_color(if delete_untracked {
                                    t.danger
                                } else {
                                    t.foreground
                                })
                                .child(p.display().to_string()),
                        ),
                );
            }
            dialog
                .title(title.clone())
                .w(px(540.))
                .child(
                    v_flex()
                        .w_full()
                        .gap_3()
                        .child(shell::dialog_notice(
                            "triangle-alert",
                            notice_text.clone(),
                            shell::Tone::Danger,
                            cx,
                        ))
                        .child(
                            div()
                                .id("batch-dir-paths")
                                .w_full()
                                .max_h(px(240.))
                                .overflow_y_scroll()
                                .rounded_md()
                                .border_1()
                                .border_color(t.border)
                                .bg(shell::elevated_bg(cx))
                                .child(list),
                        ),
                )
                .footer(
                    DialogFooter::new()
                        .child(
                            Button::new("batch-dir-cancel")
                                .small()
                                .label("取消")
                                .on_click(|_, w, cx| w.close_dialog(cx)),
                        )
                        .child(
                            Button::new("batch-dir-ok")
                                .small()
                                .danger()
                                .label(confirm_label)
                                .on_click(move |_, w, cx| {
                                    w.close_dialog(cx);
                                    let op = if delete_untracked {
                                        gitspace_workspace::QuickIndexOp::DeleteUntrackedPaths(
                                            action_paths.clone(),
                                        )
                                    } else {
                                        gitspace_workspace::QuickIndexOp::DiscardTrackedPaths(
                                            action_paths.clone(),
                                        )
                                    };
                                    let _ = owner.update(cx, |v, cx| {
                                        if v.ticket == ticket {
                                            v.run_batch_index_op(op, verb, None, w, cx);
                                        }
                                    });
                                }),
                        ),
                )
        });
    }

    /// 单一有效远端或已明确的引用可以直接进入复核。需要填写的操作保留可编辑参数栏。
    pub(in crate::preview) fn choose_action(
        &mut self,
        action: GitAction,
        id: Option<Oid>,
        param: Option<&str>,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.git_busy() {
            return;
        }
        if param.is_none() {
            match action {
                SaveStash => {
                    self.open_stash_save_dialog(w, cx);
                    return;
                }
                WorktreeAdd => {
                    self.open_worktree_add_dialog(id, w, cx);
                    return;
                }
                _ => {}
            }
        }
        let Some(p) = &mut self.git else { return };
        p.action_modal.kind = action;
        if !(action == Rebase && param.is_some()) {
            p.action_modal.rebase_messages.clear();
        }
        p.action_modal.push_options = gitspace_domain::history::PushOptions::default();
        if action == Push && param.is_none() && p.status.upstream.is_none() {
            p.action_modal.push_options.set_upstream = true;
        }
        if action != SaveStash {
            p.action_modal.stash_options = gitspace_domain::history::StashOptions::default();
        }
        p.action_modal.target =
            id.or_else(|| p.detail.commit.map(|i| p.snapshot.commits[i].oid.clone()));
        if matches!(action, CommitIndex | AmendCommit)
            && let Some(raw) = param
        {
            let normalized = raw.replace("\r\n", "\n").replace('\r', "\n");
            let first = normalized.lines().next().unwrap_or("").trim().to_owned();
            p.action_modal.multiline = Some(normalized);
            p.action_modal.parameter = cx.new(|cx| InputState::new(w, cx).default_value(first));
        } else {
            p.action_modal.multiline = None;
            p.action_modal.parameter = if let Some(name) = param {
                cx.new(|cx| InputState::new(w, cx).default_value(name.to_owned()))
            } else {
                GitPage::input(&p.snapshot, &p.query, action, w, cx)
            };
        }
        p.action_modal.open = action.parameter().is_some()
            && param.is_none()
            && !(matches!(action, Fetch | Pull | Push) && p.snapshot.remotes.len() == 1);
        cx.notify();
        if !p.action_modal.open {
            self.preview_action(w, cx)
        } else {
            p.action_modal
                .parameter
                .read(cx)
                .focus_handle(cx)
                .focus(w, cx);
        }
    }

    /// 按作用域分组，远端常用动作在同一条工具栏呈现。数量来自本机跟踪引用。
    pub(super) fn git_toolbar(&self, p: &GitPage, w: &Window, cx: &Context<Self>) -> Div {
        let busy = self.git_busy();
        let (ahead, behind) = p.status.ahead_behind.unwrap_or_default();
        let owner = cx.weak_entity();
        let ticket = self.ticket;
        let show_refs = p.layout.show_refs(w, self.docked(w));
        let changes_count = p.status.changes.len();
        let mode_switch = shell::segmented_wrap(cx)
            .child(
                shell::segmented_item("mode-history", p.mode == GitMode::History, cx)
                    .child(shell::icon("clock-arrow-left").size(px(13.)))
                    .child("提交历史")
                    .when(p.mode != GitMode::History && !busy, |e| {
                        e.on_click(
                            cx.listener(|v, _, w, cx| v.switch_git_mode(GitMode::History, w, cx)),
                        )
                    }),
            )
            .child(
                shell::segmented_item("mode-changes", p.mode == GitMode::Changes, cx)
                    .child(
                        shell::icon("files")
                            .size(px(13.))
                            .when(changes_count > 0, |i| i.text_color(cx.theme().warning)),
                    )
                    .child("工作区变更")
                    .when(changes_count > 0, |e| {
                        e.child(
                            div()
                                .px(px(4.))
                                .h((crate::themes::type_scale(cx).micro + px(5.)).max(px(15.)))
                                .rounded_full()
                                .bg(cx.theme().warning.opacity(0.18))
                                .text_color(cx.theme().warning)
                                .text_size(crate::themes::type_scale(cx).micro)
                                .line_height(
                                    (crate::themes::type_scale(cx).micro + px(5.)).max(px(15.)),
                                )
                                .child(changes_count.to_string()),
                        )
                    })
                    .when(p.mode != GitMode::Changes && !busy, |e| {
                        e.on_click(
                            cx.listener(|v, _, w, cx| v.switch_git_mode(GitMode::Changes, w, cx)),
                        )
                    }),
            )
            .child(
                shell::segmented_item("mode-files", p.mode == GitMode::Files, cx)
                    .child(shell::icon("folder-tree").size(px(13.)))
                    .child("仓库文件")
                    .when(p.mode != GitMode::Files && !busy, |e| {
                        e.on_click(
                            cx.listener(|v, _, w, cx| v.switch_git_mode(GitMode::Files, w, cx)),
                        )
                    }),
            );
        let t = cx.theme();
        let branch_name = head(&p.snapshot.head);
        let branch_tip = format!(
            "当前检出：{}\n分支：{}\n点击切换仓库或工作树",
            p.snapshot.checkout.relative_path.display(),
            branch_name
        );
        let branch_pill = h_flex()
            .id("checkout")
            .h(px(24.))
            .px_2()
            .gap_1p5()
            .flex_shrink_1()
            .min_w_0()
            .items_center()
            .rounded(px(6.))
            .border_1()
            .border_color(t.border.opacity(0.6))
            .bg(t.muted.opacity(0.45))
            .cursor_pointer()
            .text_xs()
            .font_weight(FontWeight::MEDIUM)
            .text_color(t.foreground)
            .hover(|s| s.bg(t.muted.opacity(0.75)))
            .tooltip(move |w, cx| Tooltip::new(branch_tip.clone()).build(w, cx))
            .when(!busy, |el| {
                el.on_click(cx.listener(|v, _, w, cx| v.pick_checkout(w, cx)))
            })
            .child(
                shell::icon("git-branch")
                    .size(px(12.))
                    .flex_shrink_0()
                    .text_color(t.muted_foreground),
            )
            .child(div().max_w(px(240.)).truncate().child(branch_name))
            .child(
                shell::icon("chevron-down")
                    .size(px(11.))
                    .flex_shrink_0()
                    .text_color(t.muted_foreground),
            );

        let is_primary_checkout = p.primary();
        let checkout_kind_badge = if is_primary_checkout {
            h_flex()
                .flex_shrink_0()
                .h(px(20.))
                .px_1p5()
                .gap_1()
                .items_center()
                .rounded(px(5.))
                .border_1()
                .border_color(t.warning.opacity(0.4))
                .bg(t.warning.opacity(0.12))
                .text_size(px(10.5))
                .font_weight(FontWeight::MEDIUM)
                .text_color(t.warning)
                .child(shell::icon("shield-alert").size(px(11.)))
                .child("主检出")
        } else {
            h_flex()
                .flex_shrink_0()
                .h(px(20.))
                .px_1p5()
                .gap_1()
                .items_center()
                .rounded(px(5.))
                .border_1()
                .border_color(t.border.opacity(0.6))
                .bg(t.muted.opacity(0.45))
                .text_size(px(10.5))
                .font_weight(FontWeight::MEDIUM)
                .text_color(t.muted_foreground)
                .child(shell::icon("git-fork").size(px(11.)))
                .child("工作树")
        };
        let mut bar = h_flex()
            .id("git-toolbar-left")
            .flex_1()
            .min_w_0()
            .overflow_x_scroll()
            .gap_1p5()
            .items_center()
            .when(p.mode != GitMode::Changes, |b| {
                b.child(
                    shell::tool("toggle-refs", "panel-left", "显示或收起引用树")
                        .xsmall()
                        .on_click(cx.listener(move |v, _, w, cx| {
                            if let Some(p) = &mut v.git {
                                p.layout.focus_diff = false;
                                p.layout.refs = Some(!show_refs);
                                if !show_refs && w.viewport_size().width < px(1120.) {
                                    v.pinned = Some(false);
                                }
                                v.persist_ui_state(cx);
                                cx.notify();
                            }
                        })),
                )
            })
            .child(mode_switch)
            .child(shell::divider_v(cx))
            .child(branch_pill)
            .child(checkout_kind_badge);
        let primary_abs_path = self.session.profile.as_ref().and_then(|prof| {
            prof.repositories
                .iter()
                .find(|co| co.repo == p.snapshot.checkout.repo)
                .map(|co| prof.workspace.root.path.join(&co.relative_path))
        });
        let ws_root_for_term = self
            .session
            .profile
            .as_ref()
            .map(|prof| prof.workspace.root.path.clone());
        let wt_repo_key = p.snapshot.checkout.repo.clone();
        let worktree_items: Vec<(PathBuf, String, Option<String>, bool, bool, bool)> = p
            .snapshot
            .occupied
            .iter()
            .filter(|wt| !wt.prunable)
            .map(|wt| {
                let is_primary_wt = primary_abs_path.as_ref().is_some_and(|abs| abs == &wt.path);
                let is_tpl = !is_primary_wt && is_template_worktree_path(&wt.path);
                let is_cur = self
                    .session
                    .profile
                    .as_ref()
                    .map(|prof| {
                        prof.workspace
                            .root
                            .path
                            .join(&p.snapshot.checkout.relative_path)
                    })
                    .is_some_and(|abs| abs == wt.path)
                    || p.snapshot.checkout.relative_path == wt.path;
                let branch_string = wt
                    .head
                    .as_ref()
                    .map(head)
                    .unwrap_or_else(|| "分离 HEAD".to_owned());
                let branch_label = branch_string.as_str();
                let req_tag = if is_tpl {
                    None
                } else {
                    super::super::work::extract_req_from_worktree(branch_label, &wt.path).map(
                        |(id, extracted_title)| {
                            let title = self
                                .board
                                .as_ref()
                                .and_then(|b| {
                                    b.pages()
                                        .find(|pg| pg.document.key.id == id)
                                        .map(|pg| pg.document.title.clone())
                                })
                                .unwrap_or(extracted_title);
                            if title.is_empty() {
                                id
                            } else {
                                let short_title = title.lines().next().unwrap_or(&title);
                                format!("{id} · {short_title}")
                            }
                        },
                    )
                };
                let label = if is_primary_wt {
                    format!("主检出 · {branch_label}")
                } else if is_tpl {
                    format!("模板环境 · {branch_label}")
                } else if let Some(ref rt) = req_tag {
                    format!("{rt} ({branch_label})")
                } else {
                    let dir = wt
                        .path
                        .file_name()
                        .and_then(|s| s.to_str())
                        .unwrap_or("工作树");
                    format!("{dir} · {branch_label}")
                };
                (
                    wt.path.clone(),
                    label,
                    req_tag,
                    is_tpl,
                    is_cur,
                    is_primary_wt,
                )
            })
            .collect();
        let template_wt = worktree_items
            .iter()
            .find(|(_, _, _, is_tpl, is_cur, _)| *is_tpl && !*is_cur)
            .map(|(path, _, _, _, _, _)| path.clone());
        if !worktree_items.is_empty() {
            let owner_wt = cx.weak_entity();
            let wt_count = worktree_items.len();
            let wt_menu_items = worktree_items.clone();
            let is_linked_wt = p.snapshot.checkout.git_dir != p.snapshot.checkout.repo.common.path;
            let pure_git = self.git_pure_mode();
            let wt_primary_rel = self
                .session
                .profile
                .as_ref()
                .and_then(|prof| {
                    prof.repositories
                        .iter()
                        .find(|co| co.repo == p.snapshot.checkout.repo)
                        .map(|co| co.relative_path.display().to_string())
                })
                .unwrap_or_else(|| p.snapshot.checkout.relative_path.display().to_string());
            bar = bar.child(
                Button::new("git-wt-dropdown")
                    .xsmall()
                    .ghost()
                    .disabled(busy)
                    .icon(shell::icon("folder-open").size(px(12.)))
                    .label(format!("工作树 {wt_count}"))
                    .child(shell::icon("chevron-down").size(px(10.)))
                    .tooltip("快速跳转主检出、本地模板环境或需求关联工作树")
                    .dropdown_menu(move |mut menu, _, _| {
                        let primary_item = wt_menu_items
                            .iter()
                            .find(|(_, _, _, _, _, is_pri)| *is_pri);
                        let templates: Vec<_> = wt_menu_items
                            .iter()
                            .filter(|(_, _, _, is_tpl, _, is_pri)| !*is_pri && *is_tpl)
                            .collect();
                        let req_wts: Vec<_> = wt_menu_items
                            .iter()
                            .filter(|(_, _, req, is_tpl, _, is_pri)| !*is_pri && !*is_tpl && req.is_some())
                            .collect();
                        let other_wts: Vec<_> = wt_menu_items
                            .iter()
                            .filter(|(_, _, req, is_tpl, _, is_pri)| !*is_pri && !*is_tpl && req.is_none())
                            .collect();
                        if let Some((path, label, _, _, is_cur, _)) = primary_item {
                            let o = owner_wt.clone();
                            let p_open = path.clone();
                            menu = menu.label("主检出").item(
                                PopupMenuItem::new(label.clone())
                                    .icon(shell::menu_icon("folder-git-2"))
                                    .checked(*is_cur)
                                    .on_click(move |_, w, cx| {
                                        let _ = o.update(cx, |v, cx| {
                                            v.open_worktree(p_open.clone(), w, cx);
                                        });
                                    }),
                            )
                            .scrollable(true)
                            .max_h(px(380.));
                        }
                        if !templates.is_empty() {
                            menu = menu.separator().label("模板工作树（本地开发）");
                            for (path, label, _, _, is_cur, _) in templates {
                                let o_git = owner_wt.clone();
                                let p_git = path.clone();
                                let o_ops = owner_wt.clone();
                                let p_ops = path.clone();
                                let o_term = owner_wt.clone();
                                let p_term = path.clone();
                                let rel_ops = wt_primary_rel.clone();
                                let ws_root_term = ws_root_for_term.clone();
                                let repo_key_term = wt_repo_key.clone();
                                menu = menu
                                    .item(
                                        PopupMenuItem::new(label.clone())
                                            .icon(shell::menu_icon("folder-open"))
                                            .checked(*is_cur)
                                            .on_click(move |_, w, cx| {
                                                let _ = o_git.update(cx, |v, cx| {
                                                    v.open_worktree(p_git.clone(), w, cx);
                                                });
                                            }),
                                    )
                                    .item(
                                        PopupMenuItem::new("   ↳ 在运维中启动 / 执行命令")
                                            .icon(shell::menu_icon("play"))
                                            .on_click(move |_, w, cx| {
                                                let _ = o_ops.update(cx, |v, cx| {
                                                    v.open_ops_for_checkout(
                                                        rel_ops.clone(),
                                                        p_ops.clone(),
                                                        w,
                                                        cx,
                                                    );
                                                });
                                            }),
                                    )
                                    .item(
                                        PopupMenuItem::new("   ↳ 打开模板环境终端")
                                            .icon(shell::menu_icon("square-terminal"))
                                            .on_click(move |_, w, cx| {
                                                let _ = o_term.update(cx, |v, cx| {
                                                    let resolved_co = ws_root_term
                                                        .as_ref()
                                                        .and_then(|root| {
                                                            let rel = p_term
                                                                .strip_prefix(root)
                                                                .ok()
                                                                .map(PathBuf::from)?;
                                                            let git_dir = gitspace_workspace::resolve_git_dir(&p_term).ok()?;
                                                            Some(CheckoutIdentity {
                                                                repo: repo_key_term.clone(),
                                                                relative_path: rel,
                                                                git_dir,
                                                            })
                                                        });
                                                    match resolved_co {
                                                        Some(co_term) => {
                                                            let id = v.start_terminal_session(
                                                                co_term,
                                                                p_term.clone(),
                                                                w,
                                                                cx,
                                                            );
                                                            v.focus_bg_run(id, w, cx);
                                                        }
                                                        None => {
                                                            v.error = Some("无法解析模板工作树 Git 控制目录，已拒绝绑定错误检出。".into());
                                                            cx.notify();
                                                        }
                                                    }
                                                });
                                            }),
                                    );
                            }
                        }
                        if !req_wts.is_empty() {
                            menu = menu.separator().label("需求关联工作树");
                            for (path, label, _, _, is_cur, _) in req_wts {
                                let o = owner_wt.clone();
                                let p_open = path.clone();
                                menu = menu.item(
                                    PopupMenuItem::new(label.clone())
                                        .icon(shell::menu_icon("link"))
                                        .checked(*is_cur)
                                        .on_click(move |_, w, cx| {
                                            let _ = o.update(cx, |v, cx| {
                                                v.open_worktree(p_open.clone(), w, cx);
                                            });
                                        }),
                                );
                            }
                        }
                        if !other_wts.is_empty() {
                            menu = menu.separator().label("其他工作树");
                            for (path, label, _, _, is_cur, _) in other_wts {
                                let o = owner_wt.clone();
                                let p_open = path.clone();
                                menu = menu.item(
                                    PopupMenuItem::new(label.clone())
                                        .icon(shell::menu_icon("folder-open"))
                                        .checked(*is_cur)
                                        .on_click(move |_, w, cx| {
                                            let _ = o.update(cx, |v, cx| {
                                                v.open_worktree(p_open.clone(), w, cx);
                                            });
                                        }),
                                );
                            }
                        }
                        let o_pick = owner_wt.clone();
                        let o_add = owner_wt.clone();
                        let o_sync = owner_wt.clone();
                        let mut menu = menu
                            .separator()
                            .item(
                                PopupMenuItem::new("切换其他仓库…")
                                    .icon(shell::menu_icon("git-branch"))
                                    .on_click(move |_, w, cx| {
                                        let _ = o_pick.update(cx, |v, cx| {
                                            v.pick_checkout(w, cx);
                                        });
                                    }),
                            )
                            .scrollable(true)
                            .max_h(px(380.))
                            .item(
                                PopupMenuItem::new("新建工作树…")
                                    .icon(shell::menu_icon("folder-plus"))
                                    .on_click(move |_, w, cx| {
                                        let _ = o_add.update(cx, |v, cx| {
                                            v.choose_action(
                                                GitAction::WorktreeAdd,
                                                None,
                                                None,
                                                w,
                                                cx,
                                            );
                                        });
                                    }),
                            );
                        if is_linked_wt && !pure_git {
                            menu = menu.item(
                                PopupMenuItem::new("同步初始化配置文件")
                                    .icon(shell::menu_icon("copy"))
                                    .on_click(move |_, w, cx| {
                                        let _ = o_sync.update(cx, |v, cx| {
                                            v.sync_worktree_init_files(w, cx);
                                        });
                                    }),
                            );
                        }
                        menu.scrollable(true).max_h(px(380.))
                    }),
            );
        }
        if let Some(tpl_path) = template_wt {
            bar = bar.child(
                Button::new("open-template-wt")
                    .xsmall()
                    .ghost()
                    .disabled(busy)
                    .icon(shell::icon("cpu").size(px(12.)))
                    .label("模板环境")
                    .tooltip("打开本仓本地开发模板工作树（.templates）")
                    .on_click(cx.listener(move |v, _, w, cx| {
                        v.open_worktree(tpl_path.clone(), w, cx);
                    })),
            );
        }
        if !p.primary()
            && let Some(primary) = self
                .session
                .profile
                .as_ref()
                .and_then(|profile| {
                    profile
                        .repositories
                        .iter()
                        .find(|co| co.repo == p.snapshot.checkout.repo)
                })
                .cloned()
        {
            bar = bar.child(
                Button::new("open-primary")
                    .xsmall()
                    .ghost()
                    .disabled(busy)
                    .icon(shell::icon("folder-git-2").size(px(12.)))
                    .label("主仓")
                    .tooltip(if self.ui_state.git_reuse_tab {
                        "切回该仓已打开的主检出页签并保留状态（未打开则新建）"
                    } else {
                        "重置筛选与滚动重新打开该仓主检出页签"
                    })
                    .on_click(cx.listener(move |v, _, w, cx| {
                        let q = v.query_for_checkout(primary.clone());
                        v.open_or_switch_git(q, w, cx)
                    })),
            );
        }
        if p.mode != GitMode::Changes
            && let Some((req_id, _, req_repo, _)) =
                self.find_linked_requirement(&p.snapshot.checkout, &p.snapshot.head)
        {
            bar = bar.child(
                Button::new("git-linked-req")
                    .xsmall()
                    .ghost()
                    .icon(shell::icon("link").size(px(12.)))
                    .label(req_id.clone())
                    .tooltip("查看关联需求（不限制本仓直接 Git 操作）")
                    .on_click(cx.listener(move |v, _, w, cx| {
                        v.jump_to_work(
                            WorkJump {
                                req_id: Some(req_id.clone()),
                                repo: req_repo.clone(),
                                kind: WorkJumpKind::View,
                            },
                            w,
                            cx,
                        );
                    })),
            );
        }
        bar = bar.child(div().w(px(1.)));

        let mut git_group = h_flex()
            .flex_shrink_0()
            .gap(px(2.))
            .p(px(2.))
            .items_center()
            .rounded(px(6.))
            .bg(t.muted.opacity(0.30));
        let scope_label = if self.ui_state.git_pull_all_branches {
            "全部远端分支"
        } else {
            "仅当前分支"
        };
        let pull_strategy = self.ui_state.git_pull_strategy;
        for (a, n) in [(Fetch, 0), (Pull, behind), (Push, ahead)] {
            let text = match a {
                Fetch => "获取",
                Pull => "拉取",
                Push => "推送",
                _ => a.label(),
            };
            let label = if n > 0 {
                format!("{text} {n}")
            } else {
                text.to_owned()
            };
            let tip = match a {
                Fetch => format!("获取远端跟踪引用 · {scope_label}"),
                Pull => format!(
                    "拉取上游变更 · {}拉取 · {scope_label}",
                    pull_strategy.label(),
                ),
                _ => a.effect().to_owned(),
            };
            git_group = git_group.child(
                Button::new(a.key())
                    .xsmall()
                    .ghost()
                    .when(n > 0, |b| b.outline())
                    .disabled(busy)
                    .label(label)
                    .icon(shell::icon(glyph(a)).size(px(12.)))
                    .tooltip(tip)
                    .on_click(
                        cx.listener(move |v, _, w, cx| v.choose_action(a, None, None, w, cx)),
                    ),
            );
        }
        let active_op_menu = p.status.operation.clone().map(|op| {
            let has_conflict = p.status.changes.iter().any(|c| c.side == Side::Conflict);
            (op, has_conflict, p.status.operation_external)
        });
        git_group = git_group.child(
            Button::new("git-actions")
                .xsmall()
                .ghost()
                .disabled(busy)
                .icon(shell::icon("git-pull-request").size(px(12.)))
                .label("操作")
                .child(shell::icon("chevron-down").size(px(11.)))
                .dropdown_menu(move |mut menu, _, _| {
                    if let Some((op, has_conflict, op_external)) = &active_op_menu {
                        let caps = gitspace_workspace::operation_capabilities(op);
                        if *op_external {
                            menu = menu.label(format!("外部占用 · {op}（仅提示不接管）"));
                        } else if caps.can_continue || caps.can_skip || caps.can_abort || caps.can_quit {
                            menu = menu.label(format!("进行中 · {op}"));
                            if caps.can_continue {
                                let o_c = owner.clone();
                                let op_c = op.clone();
                                menu = menu.item(
                                    PopupMenuItem::new(format!("继续{op}"))
                                        .icon(shell::menu_icon("play"))
                                        .disabled(*has_conflict)
                                        .on_click(move |_, w, cx| {
                                            let op_c = op_c.clone();
                                            let _ = o_c.update(cx, |v, cx| {
                                                if ticket == v.ticket {
                                                    v.control_git_operation(
                                                        op_c,
                                                        gitspace_workspace::OperationAction::Continue,
                                                        w,
                                                        cx,
                                                    );
                                                }
                                            });
                                        }),
                                );
                            }
                            if caps.can_skip {
                                let o_s = owner.clone();
                                let op_s = op.clone();
                                menu = menu.item(
                                    PopupMenuItem::new("跳过提交")
                                        .icon(shell::menu_icon("skip-forward"))
                                        .on_click(move |_, w, cx| {
                                            let op_s = op_s.clone();
                                            let _ = o_s.update(cx, |v, cx| {
                                                if ticket == v.ticket {
                                                    v.control_git_operation(
                                                        op_s,
                                                        gitspace_workspace::OperationAction::Skip,
                                                        w,
                                                        cx,
                                                    );
                                                }
                                            });
                                        }),
                                );
                            }
                            if caps.can_abort {
                                let o_a = owner.clone();
                                let op_a = op.clone();
                                let lbl = if op == "二分定位" {
                                    "退出二分".to_owned()
                                } else {
                                    format!("中止{op}")
                                };
                                menu = menu.item(
                                    PopupMenuItem::new(lbl)
                                        .icon(shell::menu_icon("x"))
                                        .on_click(move |_, w, cx| {
                                            let op_a = op_a.clone();
                                            let _ = o_a.update(cx, |v, cx| {
                                                if ticket == v.ticket {
                                                    v.control_git_operation(
                                                        op_a,
                                                        gitspace_workspace::OperationAction::Abort,
                                                        w,
                                                        cx,
                                                    );
                                                }
                                            });
                                        }),
                                );
                            }
                            if caps.can_quit {
                                let o_q = owner.clone();
                                let op_q = op.clone();
                                menu = menu.item(
                                    PopupMenuItem::new("清理状态")
                                        .icon(shell::menu_icon("eraser"))
                                        .on_click(move |_, w, cx| {
                                            let op_q = op_q.clone();
                                            let _ = o_q.update(cx, |v, cx| {
                                                if ticket == v.ticket {
                                                    v.control_git_operation(
                                                        op_q,
                                                        gitspace_workspace::OperationAction::Quit,
                                                        w,
                                                        cx,
                                                    );
                                                }
                                            });
                                        }),
                                );
                            }
                        }
                    }
                    for (name, list) in [
                        (
                            "分支",
                            &[NewBranch, Switch, Merge, Rebase, DeleteBranch][..],
                        ),
                        (
                            "提交与历史",
                            &[
                                AmendCommit,
                                Pick,
                                Revert,
                                DropCommit,
                                ResetSoft,
                                ResetMixed,
                                ResetHard,
                            ][..],
                        ),
                        ("储藏", &[SaveStash, ApplyStash, PopStash, DropStash][..]),
                        ("标签", &[CreateTag, DeleteTag][..]),
                    ] {
                        menu = menu.separator().label(name);
                        for &action in list {
                            menu = menu.item(item(&owner, ticket, action, None, None));
                        }
                    }
                    menu.max_h(px(480.)).scrollable(true)
                }),
        );

        let term_active = p.term.open;
        let term_btn = shell::tool("git-term", "terminal", "切换单仓内置终端")
            .xsmall()
            .when(term_active, |el| {
                el.bg(t.primary.opacity(0.12)).text_color(t.primary)
            })
            .on_click(cx.listener(|v, _, w, cx| {
                let opening = match &mut v.git {
                    Some(p) => {
                        p.term.open = !p.term.open;
                        p.term.open
                    }
                    None => return,
                };
                if opening {
                    v.ensure_active_terminal_shell(w, cx);
                } else {
                    cx.notify();
                }
            }));

        let pure_on = self.git_pure_mode();
        let pure_btn = Button::new("toggle-pure-git")
            .xsmall()
            .when(pure_on, |b| b.primary())
            .when(!pure_on, |b| b.ghost())
            .icon(shell::icon("shield-off").size(px(12.)))
            .label("纯净 Git")
            .tooltip(if pure_on {
                "纯净 Git 模式已开启：跳过仓库策略、构建生成文件过滤、人工验收保护与需求锁定（点击关闭）"
            } else {
                "开启纯净 Git 模式：单仓 Git 操作不受仓库策略、人工验收保护与需求锁定影响"
            })
            .on_click(cx.listener(|v, _, _, cx| {
                v.ui_state.git_pure_mode = !v.ui_state.git_pure_mode;
                v.receipt = Some(if v.ui_state.git_pure_mode {
                    "已开启纯净 Git 模式（不受仓库策略与需求锁定影响）".into()
                } else {
                    "已关闭纯净 Git 模式（恢复受管策略与需求保护）".into()
                });
                v.persist_ui_state(cx);
                cx.notify();
            }));

        let right = h_flex()
            .flex_shrink_0()
            .gap_1p5()
            .items_center()
            .when(self.is_loading(Lane::GitRepo), |b| {
                b.child(Spinner::new().xsmall())
            })
            .child(git_group)
            .child(pure_btn)
            .child(shell::divider_v(cx))
            .when_some(self.session.profile.as_ref(), |b, prof| {
                let cwd = prof
                    .workspace
                    .root
                    .path
                    .join(&p.snapshot.checkout.relative_path);
                let rel = p.snapshot.checkout.relative_path.display().to_string();
                let primary_rel = prof
                    .repositories
                    .iter()
                    .find(|co| co.repo == p.snapshot.checkout.repo)
                    .map(|co| co.relative_path.display().to_string())
                    .unwrap_or_else(|| rel.clone());
                let cwd_ops = cwd.clone();
                let br = match &p.snapshot.head {
                    gitspace_domain::Head::Branch(name) => Some(name.clone()),
                    gitspace_domain::Head::Detached(_) => None,
                };
                b.child(
                    Button::new("git-open-ops")
                        .xsmall()
                        .ghost()
                        .icon(shell::icon("cpu").size(px(12.)))
                        .label("运维")
                        .tooltip("在运维中针对当前仓库与工作树执行命令与构建")
                        .on_click(cx.listener(move |v, _, w, cx| {
                            v.open_ops_for_checkout(primary_rel.clone(), cwd_ops.clone(), w, cx);
                        })),
                )
                .child(self.open_menu_button(
                    "git-open-external",
                    cwd,
                    rel,
                    br,
                    true,
                    cx,
                ))
            })
            .when(p.mode != GitMode::Changes, |b| {
                b.child(
                    shell::tool(
                        "toggle-dock-bottom",
                        if p.layout.bottom {
                            "panel-right"
                        } else {
                            "panel-bottom"
                        },
                        if p.layout.bottom {
                            "详情停靠右侧"
                        } else {
                            "详情停靠下方"
                        },
                    )
                    .xsmall()
                    .on_click(cx.listener(|v, _, _, cx| v.toggle_detail_bottom(cx))),
                )
            })
            .child(term_btn)
            .child(
                shell::tool("git-palette", "command", "查找 Git 命令   ⌘⇧K")
                    .xsmall()
                    .disabled(busy)
                    .on_click(cx.listener(|v, _, w, cx| v.git_palette(false, w, cx))),
            )
            .child(
                shell::tool("git-refresh", "refresh-cw", "重新核对 Git   ⌘R")
                    .xsmall()
                    .disabled(busy)
                    .on_click(cx.listener(|v, _, w, cx| v.refresh(w, cx))),
            );
        h_flex()
            .h(px(38.))
            .w_full()
            .min_w_0()
            .px_3()
            .gap_2()
            .flex_shrink_0()
            .items_center()
            .border_b_1()
            .border_color(t.border.opacity(0.65))
            .child(bar)
            .child(right)
    }

    /// 仅在需要参数时展开，不让常驻表单挤占提交列表。
    pub(super) fn action_bar(&self, p: &GitPage, cx: &Context<Self>) -> Div {
        let mut bar = shell::toolbar(cx)
            .flex_shrink_0()
            .bg(cx.theme().muted.opacity(0.38))
            .child(shell::icon(glyph(p.action_modal.kind)))
            .child(shell::title(p.action_modal.kind.label()));
        if let Some(id) = p.action_modal.target.as_ref().filter(|_| {
            !matches!(
                p.action_modal.kind,
                Fetch
                    | Pull
                    | Push
                    | SaveStash
                    | Switch
                    | DeleteBranch
                    | DeleteTag
                    | ApplyStash
                    | PopStash
                    | DropStash
            )
        }) {
            bar = bar.child(div().text_xs().child(id.short().to_owned()));
        }
        if p.action_modal.kind.parameter().is_some() {
            bar = bar.child(
                div().flex_1().min_w_0().child(
                    Input::new(&p.action_modal.parameter)
                        .small()
                        .disabled(self.git_busy()),
                ),
            );
        }
        bar.child(
            Button::new("preview-action")
                .small()
                .outline()
                .label("核对影响")
                .disabled(self.git_busy())
                .on_click(cx.listener(|v, _, w, cx| v.preview_action(w, cx))),
        )
        .when(p.action_modal.kind == Rebase, |b| {
            b.child(
                Button::new("visual-rebase")
                    .small()
                    .primary()
                    .label("可视化编排")
                    .disabled(self.git_busy())
                    .on_click(cx.listener(|v, _, w, cx| v.open_rebase_editor(w, cx))),
            )
        })
        .child(
            shell::tool("cancel-action", "x", "收起操作栏").on_click(cx.listener(|v, _, w, cx| {
                if let Some(p) = &mut v.git {
                    p.action_modal.open = false;
                    p.action_modal.target = None;
                    w.focus(&v.focus, cx);
                    cx.notify();
                }
            })),
        )
    }

    /// 异步读取指定基线至 HEAD 的线性单父链后打开可视化交互式变基编排弹窗。
    pub(super) fn open_rebase_editor(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let Some(p) = &self.git else { return };
        let co = p.query.checkout.clone();
        let Some(base) = p
            .action_modal
            .target
            .clone()
            .or_else(|| p.detail.commit.map(|i| p.snapshot.commits[i].oid.clone()))
        else {
            return;
        };
        let catalog = self.session.catalog.clone();
        let dedup = Some(format!(
            "rebase-editor:{}:{}",
            co.git_dir.display(),
            base.as_str()
        ));
        self.run_read(
            Lane::GitLocate,
            "读取线性变基提交链",
            dedup,
            w,
            cx,
            move |db, _| {
                let commits =
                    LocalWorkspace::new(db, catalog).first_parent_rebase_commits(&co, &base)?;
                Ok(Response::RebaseEditorLoaded {
                    checkout: co,
                    base,
                    commits,
                }
                .outcome())
            },
        );
    }

    /// 展示可视化交互式变基编排弹窗：支持上/下移与逐笔切换 `保留/改说明/合并/压缩/丢弃`。
    pub(super) fn show_rebase_editor_dialog(
        &mut self,
        checkout: CheckoutIdentity,
        base: Oid,
        raw_commits: Vec<(Oid, String, bool)>,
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
        if raw_commits.is_empty() {
            self.error = Some("基线与当前提交之间没有可编排的线性本地提交。".into());
            cx.notify();
            return;
        }
        let original_oids: Vec<Oid> = raw_commits.iter().map(|(oid, _, _)| oid.clone()).collect();
        let items: Vec<RebaseRow> = raw_commits
            .into_iter()
            .map(|(oid, subject, shared)| {
                let custom_msg = cx.new(|cx| {
                    InputState::new(w, cx)
                        .placeholder("输入新提交说明（reword 必填，squash 留空将沿用合并说明）")
                });
                RebaseRow {
                    op: "pick".into(),
                    oid,
                    subject,
                    shared,
                    custom_msg,
                }
            })
            .collect();
        let state = cx.new(|_| items);
        let owner = cx.weak_entity();
        let ticket = self.ticket;
        w.open_dialog(cx, move |dialog, _, cx| {
            let st_view = state.clone();
            let st_ok = state.clone();
            let st_reset = state.clone();
            let st_fixup = state.clone();
            let o_ok = owner.clone();
            let base_ok = base.clone();
            let checkout_ok = checkout.clone();
            let rows = st_view.read_with(cx, |list, _| list.clone());
            let row_count = rows.len();
            let checks: Vec<(String, Oid, String)> = rows
                .iter()
                .map(|r| {
                    let msg = if r.op == "reword" {
                        r.custom_msg.read(cx).value().to_string()
                    } else {
                        String::new()
                    };
                    (r.op.clone(), r.oid.clone(), msg)
                })
                .collect();
            let counts = count_rebase_ops(&checks);
            let plan_check = validate_rebase_plan(&checks);
            let has_shared = rows.iter().any(|r| r.shared);
            let plan_unchanged = rows.len() == original_oids.len()
                && rows
                    .iter()
                    .zip(original_oids.iter())
                    .all(|(r, orig)| r.op == "pick" && &r.oid == orig);
            let summary = h_flex()
                .w_full()
                .pb_2()
                .gap_2()
                .items_center()
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child(format!(
                            "保留 {} · 改说明 {} · 合并 {} · 压缩 {} · 丢弃 {}",
                            counts.0, counts.1, counts.2, counts.3, counts.4
                        )),
                )
                .child(
                    Button::new("rb-reset-pick")
                        .xsmall()
                        .outline()
                        .label("重置为保留")
                        .on_click(move |_, w, cx| {
                            st_reset.update(cx, |list, cx| {
                                for entry in list.iter_mut() {
                                    entry.op = "pick".into();
                                }
                                cx.notify();
                            });
                            w.refresh();
                        }),
                )
                .child(
                    Button::new("rb-fixup-all")
                        .xsmall()
                        .outline()
                        .label("全部压缩至首笔")
                        .disabled(row_count <= 1)
                        .on_click(move |_, w, cx| {
                            st_fixup.update(cx, |list, cx| {
                                for (i, entry) in list.iter_mut().enumerate() {
                                    entry.op = if i == 0 {
                                        "pick".into()
                                    } else {
                                        "fixup".into()
                                    };
                                }
                                cx.notify();
                            });
                            w.refresh();
                        }),
                );
            let warning_banner = plan_check.err().map(|msg| {
                div()
                    .mb_2()
                    .px_2()
                    .py_1()
                    .rounded(px(6.))
                    .bg(cx.theme().danger.opacity(0.1))
                    .border_1()
                    .border_color(cx.theme().danger.opacity(0.35))
                    .text_xs()
                    .text_color(cx.theme().danger)
                    .child(msg)
            });
            let mut body_inner = v_flex().w_full().min_w_0().gap_1();
            for (idx, row) in rows.into_iter().enumerate() {
                let st_up = state.clone();
                let st_dn = state.clone();
                let st_op = state.clone();
                let op_label = match row.op.as_str() {
                    "reword" => "改说明",
                    "squash" => "合并",
                    "fixup" => "压缩",
                    "drop" => "丢弃",
                    _ => "保留",
                };
                let show_msg_input = matches!(row.op.as_str(), "reword" | "squash");
                body_inner = body_inner.child(
                    v_flex()
                        .flex_shrink_0()
                        .w_full()
                        .min_w_0()
                        .px_2()
                        .py_1()
                        .gap_1()
                        .rounded(px(6.))
                        .border_1()
                        .border_color(cx.theme().border)
                        .child(
                            h_flex()
                                .gap_2()
                                .items_center()
                                .child(
                                    Button::new(SharedString::from(format!("rb-op-{idx}")))
                                        .xsmall()
                                        .outline()
                                        .label(op_label)
                                        .on_click(move |_, w, cx| {
                                            st_op.update(cx, |list, cx| {
                                                if let Some(entry) = list.get_mut(idx) {
                                                    let next_op = match entry.op.as_str() {
                                                        "pick" => "reword",
                                                        "reword" => "squash",
                                                        "squash" => "fixup",
                                                        "fixup" => "drop",
                                                        _ => "pick",
                                                    };
                                                    if next_op == "reword"
                                                        && entry
                                                            .custom_msg
                                                            .read(cx)
                                                            .value()
                                                            .trim()
                                                            .is_empty()
                                                    {
                                                        let subj = entry.subject.clone();
                                                        entry.custom_msg.update(cx, |inp, cx| {
                                                            inp.set_value(subj, w, cx);
                                                        });
                                                    } else if entry.op == "reword"
                                                        && next_op == "squash"
                                                        && entry.custom_msg.read(cx).value().trim()
                                                            == entry.subject.trim()
                                                    {
                                                        entry.custom_msg.update(cx, |inp, cx| {
                                                            inp.set_value(String::new(), w, cx);
                                                        });
                                                    }
                                                    entry.op = next_op.into();
                                                }
                                                cx.notify();
                                            });
                                            w.refresh();
                                        }),
                                )
                                .child(
                                    div()
                                        .font_family(cx.theme().mono_font_family.clone())
                                        .text_xs()
                                        .text_color(cx.theme().muted_foreground)
                                        .child(row.oid.short().to_owned()),
                                )
                                .when(row.shared, |r| {
                                    r.child(shell::badge("已共享", shell::Tone::Warning, cx))
                                })
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .truncate()
                                        .text_xs()
                                        .child(row.subject),
                                )
                                .child(
                                    Button::new(SharedString::from(format!("rb-up-{idx}")))
                                        .xsmall()
                                        .ghost()
                                        .icon(shell::icon("arrow-up").size(px(12.)))
                                        .on_click(move |_, w, cx| {
                                            st_up.update(cx, |list, cx| {
                                                if idx > 0 {
                                                    list.swap(idx, idx - 1);
                                                    cx.notify();
                                                }
                                            });
                                            w.refresh();
                                        }),
                                )
                                .child(
                                    Button::new(SharedString::from(format!("rb-dn-{idx}")))
                                        .xsmall()
                                        .ghost()
                                        .icon(shell::icon("arrow-down").size(px(12.)))
                                        .on_click(move |_, w, cx| {
                                            st_dn.update(cx, |list, cx| {
                                                if idx + 1 < list.len() {
                                                    list.swap(idx, idx + 1);
                                                    cx.notify();
                                                }
                                            });
                                            w.refresh();
                                        }),
                                ),
                        )
                        .when(show_msg_input, |col| {
                            col.child(Input::new(&row.custom_msg).small())
                        }),
                );
            }
            dialog
                .w(px(680.))
                .title("可视化交互式变基（线性单父链，从旧到新）")
                .child(summary)
                .when(has_shared, |d| {
                    d.child(div().mb_2().child(shell::dialog_notice(
                        "triangle-alert",
                        "检测到列表包含已推送或被远端/标签引用的提交，预检阶段将被安全阻断。",
                        shell::Tone::Warning,
                        cx,
                    )))
                })
                .when_some(warning_banner, |d, b| d.child(b))
                .when(plan_unchanged && plan_check.is_ok() && !has_shared, |d| {
                    d.child(
                        div()
                            .mb_2()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child("请至少调整一笔提交的顺序或操作类型后再生成变基计划。"),
                    )
                })
                .child(
                    div()
                        .id("rebase-body")
                        .w_full()
                        .max_h(px(380.))
                        .overflow_y_scroll()
                        .overflow_x_hidden()
                        .child(body_inner),
                )
                .footer(
                    DialogFooter::new()
                        .child(
                            Button::new("rb-cancel")
                                .small()
                                .ghost()
                                .label("取消")
                                .on_click(|_, w, cx| w.close_dialog(cx)),
                        )
                        .child(
                            Button::new("rb-preview")
                                .small()
                                .primary()
                                .label("生成变基预检计划")
                                .disabled(plan_check.is_err() || has_shared || plan_unchanged)
                                .on_click(move |_, w, cx| {
                                    let snapshot = st_ok.read(cx).clone();
                                    let plan_str = snapshot
                                        .iter()
                                        .map(|r| format!("{}:{}", r.op, r.oid.as_str()))
                                        .collect::<Vec<_>>()
                                        .join(",");
                                    let mut msgs = BTreeMap::new();
                                    for r in &snapshot {
                                        if matches!(r.op.as_str(), "reword" | "squash") {
                                            let val =
                                                r.custom_msg.read(cx).value().trim().to_owned();
                                            if !val.is_empty() {
                                                msgs.insert(r.oid.clone(), val);
                                            }
                                        }
                                    }
                                    w.close_dialog(cx);
                                    let b = base_ok.clone();
                                    let eco = checkout_ok.clone();
                                    let _ = o_ok.update(cx, |v, cx| {
                                        if v.ticket == ticket
                                            && v.git.as_ref().is_some_and(|p| {
                                                Self::same_checkout(&p.query.checkout, &eco)
                                            })
                                        {
                                            if let Some(p) = &mut v.git {
                                                p.action_modal.rebase_messages = msgs;
                                            }
                                            v.choose_action(
                                                Rebase,
                                                Some(b),
                                                Some(&plan_str),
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
}

/// 可视化交互式变基编排中的单笔第一父链提交状态。
#[derive(Clone)]
struct RebaseRow {
    op: String,
    oid: Oid,
    subject: String,
    shared: bool,
    custom_msg: Entity<InputState>,
}

/// 统计交互式变基编排中 `(pick, reword, squash, fixup, drop)` 五类操作数量。
fn count_rebase_ops(items: &[(String, Oid, String)]) -> (usize, usize, usize, usize, usize) {
    let mut pick = 0usize;
    let mut reword = 0usize;
    let mut squash = 0usize;
    let mut fixup = 0usize;
    let mut drop_n = 0usize;
    for (op, _, _) in items {
        match op.as_str() {
            "reword" => reword += 1,
            "squash" => squash += 1,
            "fixup" => fixup += 1,
            "drop" => drop_n += 1,
            _ => pick += 1,
        }
    }
    (pick, reword, squash, fixup, drop_n)
}

/// 校验变基编排计划是否合法：不能全部丢弃、首笔未丢弃必须为 `pick`/`reword`，且 `reword` 说明不能为空。
fn validate_rebase_plan(
    items: &[(String, Oid, String)],
) -> Result<(usize, usize, usize, usize, usize), &'static str> {
    let counts = count_rebase_ops(items);
    if counts.0 + counts.1 + counts.2 + counts.3 == 0 {
        return Err("不能丢弃全部提交，至少保留 1 笔提交");
    }
    if let Some((first_op, _, _)) = items.iter().find(|(op, _, _)| op != "drop")
        && matches!(first_op.as_str(), "squash" | "fixup")
    {
        return Err("首笔未丢弃的提交必须为「保留」或「改说明」，不能设为合并或压缩");
    }
    if items
        .iter()
        .any(|(op, _, msg)| op == "reword" && msg.trim().is_empty())
    {
        return Err("「改说明」的提交必须填写新的提交说明");
    }
    Ok(counts)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 验证交互式变基计划统计与非法组合拦截规则（含 `reword`）。
    #[::core::prelude::v1::test]
    fn validates_rebase_plans_and_counts() {
        let Some(id) = Oid::parse(&"a".repeat(40)) else {
            return;
        };
        let row = |op: &str, msg: &str| (op.to_owned(), id.clone(), msg.to_owned());
        assert_eq!(
            validate_rebase_plan(&[
                row("pick", ""),
                row("reword", "new title"),
                row("squash", ""),
                row("fixup", ""),
                row("drop", "")
            ]),
            Ok((1, 1, 1, 1, 1))
        );
        assert!(validate_rebase_plan(&[row("drop", ""), row("drop", "")]).is_err());
        assert!(validate_rebase_plan(&[row("squash", ""), row("pick", "")]).is_err());
        assert!(validate_rebase_plan(&[row("fixup", ""), row("pick", "")]).is_err());
        assert!(validate_rebase_plan(&[row("reword", "   ")]).is_err());
        assert_eq!(
            validate_rebase_plan(&[row("drop", ""), row("reword", "renamed"), row("fixup", "")]),
            Ok((0, 1, 0, 1, 1))
        );
    }
}
