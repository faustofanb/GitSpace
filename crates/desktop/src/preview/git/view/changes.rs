//! Git 工作区变更双栏面板与需求/快捷命令联动栏。

use super::*;
use gpui_kit::component::checkbox::Checkbox;

impl WorkspacePreview {
    /// 成熟双栏式「工作区变更」左栏：树/平铺切换、路径过滤、已暂存与未暂存分组、批量暂存/取消暂存、丢弃修改，底部停靠提交栏或需求工作流联动卡。
    pub(super) fn changes_panel(
        &self,
        p: &GitPage,
        list_focused: bool,
        cx: &Context<Self>,
    ) -> AnyElement {
        let busy = self.busy();
        let tree_mode = p.file_tree_mode;
        let query = p.changes.filter.read(cx).value().trim().to_lowercase();
        let staged: Vec<(usize, &Change)> = p
            .detail
            .files
            .iter()
            .enumerate()
            .filter(|(_, c)| c.side == Side::Index)
            .filter(|(_, c)| {
                query.is_empty() || c.path.display().to_string().to_lowercase().contains(&query)
            })
            .collect();
        let unstaged: Vec<(usize, &Change)> = p
            .detail
            .files
            .iter()
            .enumerate()
            .filter(|(_, c)| c.side != Side::Index)
            .filter(|(_, c)| {
                query.is_empty() || c.path.display().to_string().to_lowercase().contains(&query)
            })
            .collect();
        let all_staged_count = p
            .detail
            .files
            .iter()
            .filter(|c| c.side == Side::Index)
            .count();
        let all_unstaged_count = p
            .detail
            .files
            .iter()
            .filter(|c| c.side != Side::Index)
            .count();
        let total = p.detail.files.len();
        let any_dir_folded = !p.changes.folded_dirs.is_empty();
        let mut all_dir_keys: Vec<String> = Vec::new();
        if tree_mode && query.is_empty() {
            for (prefix, items) in [("s/", &staged), ("u/", &unstaged)] {
                let mut seen = BTreeSet::new();
                for &(_, ch) in items {
                    let mut cur = ch.path.parent();
                    while let Some(d) = cur {
                        let s = d.display().to_string();
                        if !s.is_empty() && seen.insert(s.clone()) {
                            all_dir_keys.push(format!("{prefix}{s}"));
                        }
                        cur = d.parent();
                    }
                }
            }
        }
        let visible_order: Rc<Vec<usize>> = Rc::new(
            staged
                .iter()
                .chain(unstaged.iter())
                .map(|(idx, _)| *idx)
                .collect(),
        );
        let multi_sel: BTreeSet<usize> = p.changes.selected.clone();
        let mut sel_to_stage: Vec<PathBuf> = Vec::new();
        let mut sel_to_unstage: Vec<PathBuf> = Vec::new();
        let mut sel_tracked_discard: Vec<PathBuf> = Vec::new();
        let mut sel_untracked_del: Vec<PathBuf> = Vec::new();
        for &idx in &multi_sel {
            if let Some(ch) = p.detail.files.get(idx) {
                match ch.side {
                    Side::Index => sel_to_unstage.push(ch.path.clone()),
                    Side::Working => {
                        sel_to_stage.push(ch.path.clone());
                        sel_tracked_discard.push(ch.path.clone());
                    }
                    Side::New => {
                        sel_to_stage.push(ch.path.clone());
                        sel_untracked_del.push(ch.path.clone());
                    }
                    Side::Conflict | Side::Commit { .. } => {}
                }
            }
        }

        let header = shell::toolbar(cx)
            .px_2p5()
            .gap_1()
            .child(
                shell::icon("files")
                    .size(px(14.))
                    .text_color(cx.theme().muted_foreground),
            )
            .child(shell::title("变更文件"))
            .child(shell::count_badge(total, cx))
            .when(tree_mode && total > 0 && query.is_empty(), |bar| {
                bar.child(
                    shell::tool(
                        "chg-toggle-all-dirs",
                        if any_dir_folded {
                            "unfold-vertical"
                        } else {
                            "fold-vertical"
                        },
                        if any_dir_folded {
                            "全部展开目录"
                        } else {
                            "全部折叠目录"
                        },
                    )
                    .xsmall()
                    .on_click(cx.listener(move |v, _, _, cx| {
                        if let Some(p) = &mut v.git {
                            if any_dir_folded {
                                p.changes.folded_dirs.clear();
                            } else {
                                p.changes.folded_dirs = all_dir_keys.iter().cloned().collect();
                            }
                            cx.notify();
                        }
                    })),
                )
            })
            .child(
                shell::tool(
                    "chg-toggle-tree",
                    if tree_mode { "list" } else { "list-tree" },
                    if tree_mode {
                        "切换为平铺列表"
                    } else {
                        "切换为目录树"
                    },
                )
                .xsmall()
                .on_click(cx.listener(|v, _, _, cx| {
                    if let Some(p) = &mut v.git {
                        p.file_tree_mode = !p.file_tree_mode;
                        v.persist_ui_state(cx);
                        cx.notify();
                    }
                })),
            )
            .child(
                shell::tool("find-working-file", "file-search", "定位变更文件   ⌘P")
                    .xsmall()
                    .disabled(busy || total == 0)
                    .on_click(cx.listener(|v, _, w, cx| v.git_palette(true, w, cx))),
            );

        let render_file_row = |i: usize, f: &Change, depth: usize| {
            let path = change_text(f);
            let rel_copy = f.path.display().to_string();
            let discard_path = rel_copy.clone();
            let hist_path = f.path.clone();
            let file = f
                .path
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .to_string();
            let parent = if tree_mode && query.is_empty() {
                String::new()
            } else {
                f.path
                    .parent()
                    .map(|d| d.display().to_string())
                    .unwrap_or_default()
            };
            let indent = 8.
                + depth.min(16) as f32 * 14.
                + if tree_mode && query.is_empty() {
                    16.
                } else {
                    0.
                };
            let selected = p.detail.row == Some(i) || multi_sel.contains(&i);
            let in_multi = multi_sel.len() > 1 && multi_sel.contains(&i);
            let is_staged = f.side == Side::Index;
            let stageable = f.side != Side::Conflict;
            let is_working = f.side == Side::Working;
            let is_untracked = f.side == Side::New;
            let is_conflict = f.side == Side::Conflict;
            let is_deleted = f.code == 'D';
            let is_added_uncommitted = f.code == 'A';
            let discardable = matches!(f.side, Side::Working | Side::New);
            let vis_order_row = visible_order.clone();
            let batch_stage = sel_to_stage.clone();
            let batch_unstage = sel_to_unstage.clone();
            let batch_discard = sel_tracked_discard.clone();
            let batch_del = sel_untracked_del.clone();
            let (badge_color, name_color, strike) = git_change_style(f.code, cx);
            let owner = cx.weak_entity();
            shell::selectable_row_focused(("chg-file", i), selected, list_focused, cx)
                .flex_shrink_0()
                .min_w_0()
                .h(px(28.))
                .pl(px(indent))
                .pr_1p5()
                .gap_1p5()
                .text_size(crate::themes::type_scale(cx).compact)
                .child(shell::file_type_icon(&f.path, is_deleted, cx))
                .child(
                    div()
                        .min_w_0()
                        .when(parent.is_empty(), |e| e.flex_1())
                        .when(!parent.is_empty(), |e| e.max_w(relative(0.68)))
                        .text_color(name_color)
                        .when(selected, |e| e.font_weight(FontWeight::SEMIBOLD))
                        .when(strike, |e| e.line_through())
                        .truncate()
                        .child(file),
                )
                .when(!parent.is_empty(), |e| {
                    e.child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_size(crate::themes::type_scale(cx).caption)
                            .text_color(cx.theme().muted_foreground)
                            .truncate()
                            .child(parent),
                    )
                })
                .when(f.side == Side::Conflict, |e| {
                    e.child(shell::badge("冲突", shell::Tone::Danger, cx))
                })
                .when(stageable, |e| {
                    e.child(
                        Button::new(("quick-stage", i))
                            .xsmall()
                            .ghost()
                            .disabled(busy)
                            .icon(
                                shell::icon(if is_staged { "minus" } else { "plus" }).size(px(12.)),
                            )
                            .tooltip(if is_staged {
                                "取消暂存此文件"
                            } else {
                                "暂存此文件"
                            })
                            .on_click(cx.listener(move |v, _, w, cx| {
                                cx.stop_propagation();
                                v.stage_file_row(i, w, cx);
                            })),
                    )
                })
                .child(
                    div()
                        .flex_shrink_0()
                        .w(px(18.))
                        .h(px(18.))
                        .rounded(px(4.))
                        .bg(badge_color.opacity(0.15))
                        .border_1()
                        .border_color(badge_color.opacity(0.34))
                        .text_color(badge_color)
                        .text_center()
                        .line_height(px(16.))
                        .font_family(cx.theme().mono_font_family.clone())
                        .text_size(crate::themes::type_scale(cx).micro)
                        .font_weight(FontWeight::BOLD)
                        .child(f.code.to_string()),
                )
                .tooltip({
                    let status_tip = format!("{path}\n状态：{}", git_change_status_label(f.code));
                    move |w, cx| Tooltip::new(status_tip.clone()).build(w, cx)
                })
                .on_click(cx.listener(move |v, event: &ClickEvent, w, cx| {
                    let mods = event.modifiers();
                    if mods.platform {
                        if let Some(p) = &mut v.git {
                            if p.changes.selected.is_empty()
                                && let Some(prev) = p.detail.row
                                && prev != i
                            {
                                p.changes.selected.insert(prev);
                            }
                            if !p.changes.selected.remove(&i) {
                                p.changes.selected.insert(i);
                            }
                            p.changes.anchor = Some(i);
                            cx.notify();
                        }
                        return;
                    }
                    if mods.shift {
                        if let Some(p) = &mut v.git {
                            let anchor = p.changes.anchor.or(p.detail.row).unwrap_or(i);
                            let a_pos = vis_order_row.iter().position(|x| *x == anchor);
                            let b_pos = vis_order_row.iter().position(|x| *x == i);
                            if let (Some(a), Some(b)) = (a_pos, b_pos) {
                                let (lo, hi) = if a <= b { (a, b) } else { (b, a) };
                                for &idx in &vis_order_row[lo..=hi] {
                                    p.changes.selected.insert(idx);
                                }
                            } else {
                                p.changes.selected.insert(i);
                            }
                            p.changes.anchor = Some(anchor);
                            cx.notify();
                        }
                        return;
                    }
                    if event.click_count() >= 2 && stageable {
                        v.stage_file_row(i, w, cx);
                    } else {
                        if let Some(p) = &mut v.git {
                            p.changes.selected.clear();
                            p.changes.anchor = Some(i);
                        }
                        v.git_patch(i, w, cx);
                    }
                }))
                .context_menu(move |mut menu, w, cx| {
                    let _ = &rel_copy;
                    let disc = discard_path.clone();
                    let hp = hist_path.clone();
                    let o_hist = owner.clone();
                    let o_stage = owner.clone();
                    let o_disc = owner.clone();
                    let o_ign = owner.clone();
                    if in_multi {
                        if !batch_stage.is_empty() {
                            let n = batch_stage.len();
                            let o = owner.clone();
                            let paths = batch_stage.clone();
                            menu = menu.item(
                                PopupMenuItem::new(format!("批量暂存所选 ({n})"))
                                    .icon(shell::menu_icon("plus"))
                                    .on_click(move |_, w, cx| {
                                        let _ = o.update(cx, |v, cx| {
                                            v.run_batch_index_op(
                                                gitspace_workspace::QuickIndexOp::StagePaths(
                                                    paths.clone(),
                                                ),
                                                "正在批量暂存",
                                                Some(true),
                                                w,
                                                cx,
                                            );
                                        });
                                    }),
                            );
                        }
                        if !batch_unstage.is_empty() {
                            let n = batch_unstage.len();
                            let o = owner.clone();
                            let paths = batch_unstage.clone();
                            menu = menu.item(
                                PopupMenuItem::new(format!("批量取消暂存 ({n})"))
                                    .icon(shell::menu_icon("minus"))
                                    .on_click(move |_, w, cx| {
                                        let _ = o.update(cx, |v, cx| {
                                            v.run_batch_index_op(
                                                gitspace_workspace::QuickIndexOp::UnstagePaths(
                                                    paths.clone(),
                                                ),
                                                "正在批量取消暂存",
                                                Some(false),
                                                w,
                                                cx,
                                            );
                                        });
                                    }),
                            );
                        }
                        if !batch_discard.is_empty() {
                            let n = batch_discard.len();
                            let o = owner.clone();
                            let paths = batch_discard.clone();
                            menu = menu.item(
                                PopupMenuItem::new(format!("批量丢弃修改 ({n})"))
                                    .icon(shell::icon("undo-2"))
                                    .danger()
                                    .on_click(move |_, w, cx| {
                                        let _ = o.update(cx, |v, cx| {
                                            v.confirm_batch_dir_destructive(
                                                "已选文件".to_owned(),
                                                paths.clone(),
                                                false,
                                                w,
                                                cx,
                                            );
                                        });
                                    }),
                            );
                        }
                        if !batch_del.is_empty() {
                            let n = batch_del.len();
                            let o = owner.clone();
                            let paths = batch_del.clone();
                            menu = menu.item(
                                PopupMenuItem::new(format!("批量删除未跟踪 ({n})"))
                                    .icon(shell::icon("trash"))
                                    .danger()
                                    .on_click(move |_, w, cx| {
                                        let _ = o.update(cx, |v, cx| {
                                            v.confirm_batch_dir_destructive(
                                                "已选未跟踪文件".to_owned(),
                                                paths.clone(),
                                                true,
                                                w,
                                                cx,
                                            );
                                        });
                                    }),
                            );
                        }
                        menu = menu.separator();
                    }
                    if stageable {
                        menu = menu.item(
                            PopupMenuItem::new(if is_staged {
                                "取消暂存此文件"
                            } else {
                                "暂存此文件"
                            })
                            .icon(shell::icon(if is_staged { "minus" } else { "plus" }))
                            .on_click(move |_, w, cx| {
                                let _ = o_stage.update(cx, |v, cx| v.stage_file_row(i, w, cx));
                            }),
                        );
                    }
                    if is_working {
                        menu = menu.item(
                            PopupMenuItem::new("丢弃工作区修改")
                                .icon(shell::icon("undo-2"))
                                .danger()
                                .on_click(move |_, w, cx| {
                                    let _ = o_disc.update(cx, |v, cx| {
                                        v.choose_action(
                                            GitAction::DiscardFile,
                                            None,
                                            Some(&disc),
                                            w,
                                            cx,
                                        );
                                    });
                                }),
                        );
                    } else if is_untracked {
                        let hp_ign = hp.clone();
                        menu = menu
                            .item(
                                PopupMenuItem::new("删除未跟踪文件")
                                    .icon(shell::icon("trash"))
                                    .danger()
                                    .on_click(move |_, w, cx| {
                                        let _ = o_disc.update(cx, |v, cx| {
                                            v.choose_action(
                                                GitAction::DiscardFile,
                                                None,
                                                Some(&disc),
                                                w,
                                                cx,
                                            );
                                        });
                                    }),
                            )
                            .item(
                                PopupMenuItem::new("添加到 .gitignore")
                                    .icon(shell::icon("eye-off"))
                                    .on_click(move |_, w, cx| {
                                        let _ = o_ign.update(cx, |v, cx| {
                                            v.ignore_untracked_file(hp_ign.clone(), w, cx);
                                        });
                                    }),
                            );
                    } else if is_conflict {
                        let p_ours = hp.clone();
                        let p_theirs = hp.clone();
                        let p_edit = hp.clone();
                        let o_ours = owner.clone();
                        let o_theirs = owner.clone();
                        let o_edit = owner.clone();
                        menu = menu
                            .item(
                                PopupMenuItem::new("采用当前侧 (ours)")
                                    .icon(shell::icon("git-merge"))
                                    .on_click(move |_, w, cx| {
                                        let _ = o_ours.update(cx, |v, cx| {
                                            v.resolve_conflict_side(p_ours.clone(), "ours", w, cx);
                                        });
                                    }),
                            )
                            .item(
                                PopupMenuItem::new("采用对方侧 (theirs)")
                                    .icon(shell::icon("git-merge"))
                                    .on_click(move |_, w, cx| {
                                        let _ = o_theirs.update(cx, |v, cx| {
                                            v.resolve_conflict_side(
                                                p_theirs.clone(),
                                                "theirs",
                                                w,
                                                cx,
                                            );
                                        });
                                    }),
                            )
                            .item(
                                PopupMenuItem::new("手工编辑冲突")
                                    .icon(shell::icon("file-pen-line"))
                                    .on_click(move |_, w, cx| {
                                        let _ = o_edit.update(cx, |v, cx| {
                                            v.open_conflict_editor(p_edit.clone(), w, cx);
                                        });
                                    }),
                            );
                    }
                    if stageable || discardable || is_conflict {
                        menu = menu.separator();
                    }
                    menu = append_open_and_locate_items(
                        menu,
                        &owner,
                        hp.clone(),
                        OpenMenuOpts {
                            is_dir: false,
                            is_deleted,
                            // 工作区尚未进入 HEAD 的新增文件（A / 未跟踪）不展示「在仓库文件中查看」，避免读取 HEAD 失败。
                            allow_repo_files: !is_untracked && !is_added_uncommitted,
                        },
                        w,
                        cx,
                    );
                    menu = menu.separator();
                    menu = append_copy_path_items(
                        menu,
                        &owner,
                        hp.clone(),
                        false,
                        is_deleted,
                        Some(i),
                    );
                    if !is_untracked {
                        menu = menu.separator().item(
                            PopupMenuItem::new("查看此文件历史")
                                .icon(shell::icon("file-clock"))
                                .on_click(move |_, w, cx| {
                                    let _ = o_hist.update(cx, |v, cx| {
                                        v.search_file_history(&hp, w, cx);
                                    });
                                }),
                        );
                    }
                    menu.scrollable(true).max_h(px(460.))
                })
        };

        let append_section = |mut body: Div,
                              prefix: &'static str,
                              items: &[(usize, &Change)],
                              empty_text: &'static str|
         -> Div {
            if items.is_empty() {
                return body.child(
                    div()
                        .px_3()
                        .py_2()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child(empty_text),
                );
            }
            if tree_mode && query.is_empty() {
                let subset: Vec<Change> = items.iter().map(|(_, c)| (*c).clone()).collect();
                let mut folded_local = BTreeSet::new();
                for k in &p.changes.folded_dirs {
                    if let Some(rest) = k.strip_prefix(prefix) {
                        folded_local.insert(rest.to_owned());
                    }
                }
                let entries = build_file_tree(&subset, &folded_local);
                for (pos, entry) in entries.into_iter().enumerate() {
                    match entry {
                        FileEntry::Dir {
                            key,
                            name,
                            depth,
                            count,
                            folded,
                        } => {
                            let store_key = format!("{prefix}{key}");
                            let dir_prefix = format!("{key}/");
                            let is_staged_dir = prefix == "s/";
                            let mut all_paths: Vec<PathBuf> = Vec::new();
                            let mut tracked_unstaged: Vec<PathBuf> = Vec::new();
                            let mut untracked_paths: Vec<PathBuf> = Vec::new();
                            for &(_, ch) in items {
                                let p_str = ch.path.to_string_lossy();
                                if p_str.starts_with(&dir_prefix) {
                                    if ch.side != Side::Conflict {
                                        all_paths.push(ch.path.clone());
                                    }
                                    if ch.side == Side::Working {
                                        tracked_unstaged.push(ch.path.clone());
                                    } else if ch.side == Side::New {
                                        untracked_paths.push(ch.path.clone());
                                    }
                                }
                            }
                            let stage_paths_btn = all_paths.clone();
                            let can_batch = !all_paths.is_empty();
                            let indent = 8. + depth.min(16) as f32 * 14.;
                            let dir_copy = key.clone();
                            let dir_label_d = key.clone();
                            let dir_label_u = key.clone();
                            let o_btn = cx.weak_entity();
                            let o_menu = cx.weak_entity();
                            body = body.child(
                                shell::row(
                                    SharedString::from(format!("cdir-{prefix}{pos}")),
                                    false,
                                    false,
                                    cx,
                                )
                                .flex_shrink_0()
                                .min_w_0()
                                .h(px(26.))
                                .pl(px(indent))
                                .pr_1p5()
                                .gap_1()
                                .text_size(crate::themes::type_scale(cx).compact)
                                .text_color(cx.theme().muted_foreground)
                                .child(
                                    shell::icon(if folded {
                                        "chevron-right"
                                    } else {
                                        "chevron-down"
                                    })
                                    .size(px(12.)),
                                )
                                .child(
                                    shell::icon(if folded { "folder" } else { "folder-open" })
                                        .size(px(14.)),
                                )
                                .child(div().flex_1().min_w_0().truncate().child(name))
                                .when(can_batch, |row| {
                                    row.child(
                                        Button::new(SharedString::from(format!(
                                            "cdir-op-{prefix}{pos}"
                                        )))
                                        .xsmall()
                                        .ghost()
                                        .disabled(busy)
                                        .icon(
                                            shell::icon(if is_staged_dir {
                                                "minus"
                                            } else {
                                                "plus"
                                            })
                                            .size(px(12.)),
                                        )
                                        .tooltip(if is_staged_dir {
                                            "取消暂存此目录"
                                        } else {
                                            "暂存此目录"
                                        })
                                        .on_click(move |_, w, cx| {
                                            cx.stop_propagation();
                                            let paths = stage_paths_btn.clone();
                                            let _ = o_btn.update(cx, |v, cx| {
                                                let (op, verb, flag) = if is_staged_dir {
                                                    (
                                                        gitspace_workspace::QuickIndexOp::UnstagePaths(paths),
                                                        "正在取消暂存目录",
                                                        Some(false),
                                                    )
                                                } else {
                                                    (
                                                        gitspace_workspace::QuickIndexOp::StagePaths(paths),
                                                        "正在暂存目录",
                                                        Some(true),
                                                    )
                                                };
                                                v.run_batch_index_op(op, verb, flag, w, cx);
                                            });
                                        }),
                                    )
                                })
                                .child(shell::count_badge(count, cx))
                                .on_click(cx.listener(move |v, _, _, cx| {
                                    if let Some(p) = &mut v.git {
                                        if !p.changes.folded_dirs.remove(&store_key) {
                                            p.changes.folded_dirs.insert(store_key.clone());
                                        }
                                        cx.notify();
                                    }
                                }))
                                .context_menu(move |mut menu, w, cx| {
                                    let all = all_paths.clone();
                                    let tracked = tracked_unstaged.clone();
                                    let untracked = untracked_paths.clone();
                                    let copy = dir_copy.clone();
                                    let dir_rel = PathBuf::from(&copy);
                                    let lbl_d = dir_label_d.clone();
                                    let lbl_u = dir_label_u.clone();
                                    if is_staged_dir {
                                        if !all.is_empty() {
                                            let n = all.len();
                                            let o = o_menu.clone();
                                            menu = menu
                                                .item(
                                                    PopupMenuItem::new(format!(
                                                        "取消暂存此目录 ({n})"
                                                    ))
                                                    .icon(shell::icon("minus"))
                                                    .on_click(move |_, w, cx| {
                                                        let _ = o.update(cx, |v, cx| {
                                                            v.run_batch_index_op(
                                                                gitspace_workspace::QuickIndexOp::UnstagePaths(all.clone()),
                                                                "正在取消暂存目录",
                                                                Some(false),
                                                                w,
                                                                cx,
                                                            );
                                                        });
                                                    }),
                                                )
                                                .separator();
                                        }
                                    } else {
                                        let mut added_any = false;
                                        if !all.is_empty() {
                                            let n = all.len();
                                            let o = o_menu.clone();
                                            menu = menu.item(
                                                PopupMenuItem::new(format!("暂存此目录 ({n})"))
                                                    .icon(shell::icon("plus"))
                                                    .on_click(move |_, w, cx| {
                                                        let _ = o.update(cx, |v, cx| {
                                                            v.run_batch_index_op(
                                                                gitspace_workspace::QuickIndexOp::StagePaths(all.clone()),
                                                                "正在暂存目录",
                                                                Some(true),
                                                                w,
                                                                cx,
                                                            );
                                                        });
                                                    }),
                                            );
                                            added_any = true;
                                        }
                                        if !tracked.is_empty() {
                                            let m = tracked.len();
                                            let o = o_menu.clone();
                                            menu = menu.item(
                                                PopupMenuItem::new(format!(
                                                    "丢弃此目录修改 ({m})"
                                                ))
                                                .icon(shell::icon("undo-2"))
                                                .danger()
                                                .on_click(move |_, w, cx| {
                                                    let _ = o.update(cx, |v, cx| {
                                                        v.confirm_batch_dir_destructive(
                                                            lbl_d.clone(),
                                                            tracked.clone(),
                                                            false,
                                                            w,
                                                            cx,
                                                        );
                                                    });
                                                }),
                                            );
                                            added_any = true;
                                        }
                                        if !untracked.is_empty() {
                                            let k = untracked.len();
                                            let o = o_menu.clone();
                                            menu = menu.item(
                                                PopupMenuItem::new(format!(
                                                    "删除此目录未跟踪文件 ({k})"
                                                ))
                                                .icon(shell::icon("trash"))
                                                .danger()
                                                .on_click(move |_, w, cx| {
                                                    let _ = o.update(cx, |v, cx| {
                                                        v.confirm_batch_dir_destructive(
                                                            lbl_u.clone(),
                                                            untracked.clone(),
                                                            true,
                                                            w,
                                                            cx,
                                                        );
                                                    });
                                                }),
                                            );
                                            added_any = true;
                                        }
                                        if added_any {
                                            menu = menu.separator();
                                        }
                                    }
                                    menu = append_open_and_locate_items(
                                        menu,
                                        &o_menu,
                                        dir_rel.clone(),
                                        OpenMenuOpts {
                                            is_dir: true,
                                            is_deleted: false,
                                            allow_repo_files: false,
                                        },
                                        w,
                                        cx,
                                    );
                                    menu = menu.separator();
                                    menu = append_copy_path_items(
                                        menu, &o_menu, dir_rel, true, false, None,
                                    );
                                    menu.scrollable(true).max_h(px(460.))
                                }),
                            );
                        }
                        FileEntry::File { index, depth } => {
                            if let Some(&(orig_idx, change)) = items.get(index) {
                                body = body.child(render_file_row(orig_idx, change, depth));
                            }
                        }
                    }
                }
            } else {
                for &(orig_idx, change) in items {
                    body = body.child(render_file_row(orig_idx, change, 0));
                }
            }
            body
        };

        let mut body = v_flex()
            .w_full()
            .min_w_0()
            .pl_1p5()
            .pr_2p5()
            .py_1p5()
            .gap(px(2.));

        if total == 0 {
            if let Some(op) = &p.snapshot.status.operation {
                let t = cx.theme();
                let caps = gitspace_workspace::operation_capabilities(op);
                let empty_hint = if op == "索引被锁定" {
                    "仓库存在 index.lock 锁文件，请确认没有其他 Git 进程在运行后再刷新核对。"
                        .to_owned()
                } else if op == "二分定位" {
                    "排查完成后可在上方点击「退出二分」回到原分支。".to_owned()
                } else if !caps.can_skip {
                    format!("当前无待提交变更，请在上方选择继续{op}、中止或清理状态。")
                } else {
                    "当前无待提交变更，可能是空提交、改动已合入或残留状态；请在上方选择跳过、中止或清理状态。"
                        .to_owned()
                };
                body = body.child(
                    v_flex()
                        .flex_1()
                        .min_h_0()
                        .items_center()
                        .justify_center()
                        .gap_2()
                        .px_4()
                        .py_8()
                        .text_color(t.muted_foreground)
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .justify_center()
                                .size(px(40.))
                                .rounded_full()
                                .bg(t.warning.opacity(0.12))
                                .border_1()
                                .border_color(t.warning.opacity(0.35))
                                .child(
                                    shell::icon("triangle-alert")
                                        .size(px(18.))
                                        .text_color(t.warning),
                                ),
                        )
                        .child(
                            div()
                                .text_sm()
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(t.foreground)
                                .child(format!("{op}进行中，暂无变更")),
                        )
                        .child(
                            div()
                                .text_xs()
                                .line_height(px(17.))
                                .whitespace_normal()
                                .text_color(t.muted_foreground)
                                .child(empty_hint),
                        ),
                );
            } else {
                body = body.child(shell::empty(
                    "circle-check",
                    "工作区干净",
                    "当前没有未提交的文件变更。",
                    cx,
                ));
            }
        } else {
            body = body.child(
                h_flex()
                    .id("grp-staged")
                    .flex_shrink_0()
                    .min_w_0()
                    .h(px(28.))
                    .px_2()
                    .gap_1p5()
                    .items_center()
                    .rounded(px(6.))
                    .cursor_pointer()
                    .bg(cx.theme().muted.opacity(0.45))
                    .hover(|s| s.bg(cx.theme().list_hover))
                    .on_click(cx.listener(|v, _, _, cx| {
                        if let Some(p) = &mut v.git {
                            p.changes.staged_folded = !p.changes.staged_folded;
                            cx.notify();
                        }
                    }))
                    .child(
                        shell::icon(if p.changes.staged_folded {
                            "chevron-right"
                        } else {
                            "chevron-down"
                        })
                        .size(px(12.)),
                    )
                    .child(
                        div()
                            .flex_1()
                            .text_xs()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child("已暂存"),
                    )
                    .when(all_staged_count > 0, |bar| {
                        bar.child(
                            Button::new("unstage-all")
                                .xsmall()
                                .ghost()
                                .disabled(busy)
                                .icon(shell::icon("minus").size(px(12.)))
                                .tooltip("全部取消暂存")
                                .on_click(cx.listener(|v, _, w, cx| {
                                    cx.stop_propagation();
                                    v.stage_all_changes(false, w, cx);
                                })),
                        )
                    })
                    .child(shell::count_badge(staged.len(), cx)),
            );
            if !p.changes.staged_folded {
                body = append_section(body, "s/", &staged, "暂无已暂存文件");
            }
            body = body.child(
                h_flex()
                    .id("grp-unstaged")
                    .flex_shrink_0()
                    .min_w_0()
                    .mt_1p5()
                    .h(px(28.))
                    .px_2()
                    .gap_1p5()
                    .items_center()
                    .rounded(px(6.))
                    .cursor_pointer()
                    .bg(cx.theme().muted.opacity(0.45))
                    .hover(|s| s.bg(cx.theme().list_hover))
                    .on_click(cx.listener(|v, _, _, cx| {
                        if let Some(p) = &mut v.git {
                            p.changes.unstaged_folded = !p.changes.unstaged_folded;
                            cx.notify();
                        }
                    }))
                    .child(
                        shell::icon(if p.changes.unstaged_folded {
                            "chevron-right"
                        } else {
                            "chevron-down"
                        })
                        .size(px(12.)),
                    )
                    .child(
                        div()
                            .flex_1()
                            .text_xs()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child("未暂存与未跟踪"),
                    )
                    .when(all_unstaged_count > 0, |bar| {
                        bar.child(
                            Button::new("stage-all")
                                .xsmall()
                                .ghost()
                                .disabled(busy)
                                .icon(shell::icon("plus").size(px(12.)))
                                .tooltip("全部暂存")
                                .on_click(cx.listener(|v, _, w, cx| {
                                    cx.stop_propagation();
                                    v.stage_all_changes(true, w, cx);
                                })),
                        )
                    })
                    .child(shell::count_badge(unstaged.len(), cx)),
            );
            if !p.changes.unstaged_folded {
                body = append_section(body, "u/", &unstaged, "暂无未暂存变更");
            }
        }

        let mut container = pane(cx).child(header);
        if let Some(op) = &p.snapshot.status.operation {
            let conflict_count = p
                .detail
                .files
                .iter()
                .filter(|c| c.side == Side::Conflict)
                .count();
            let caps = gitspace_workspace::operation_capabilities(op);
            let op_owned = op.clone();
            let hint = if conflict_count > 0 {
                format!("剩余 {conflict_count} 个冲突文件，请先解决冲突后再继续")
            } else if op == "索引被锁定" {
                "请确认没有其他 Git 进程在运行后再刷新核对".to_owned()
            } else if op == "二分定位" {
                "排查完成后可退出二分定位并回到原分支".to_owned()
            } else if total == 0 {
                if caps.can_skip {
                    "当前无变更，可能是空提交或残留状态，可跳过、中止或清理状态".to_owned()
                } else {
                    format!("当前无待提交变更，可继续完成{op}、中止或清理状态")
                }
            } else {
                "已无未解决冲突，可继续完成、跳过或中止".to_owned()
            };
            let has_any_action =
                caps.can_continue || caps.can_skip || caps.can_abort || caps.can_quit;
            let mut op_bar = v_flex()
                .w_full()
                .px_2p5()
                .py_2()
                .gap_1p5()
                .flex_shrink_0()
                .bg(cx.theme().danger.opacity(0.1))
                .border_b_1()
                .border_color(cx.theme().danger.opacity(0.28))
                .child(
                    h_flex()
                        .w_full()
                        .gap_1p5()
                        .items_start()
                        .text_xs()
                        .text_color(cx.theme().danger)
                        .child(shell::icon("circle-alert").size(px(13.)).mt(px(2.)).flex_shrink_0())
                        .child(
                            v_flex()
                                .flex_1()
                                .min_w_0()
                                .gap(px(1.))
                                .child(
                                    div()
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .child(format!("正在进行「{op}」")),
                                )
                                .child(
                                    div()
                                        .text_size(crate::themes::type_scale(cx).caption)
                                        .line_height(px(15.))
                                        .whitespace_normal()
                                        .text_color(cx.theme().foreground.opacity(0.85))
                                        .child(hint),
                                ),
                        ),
                );
            if has_any_action {
                let mut btns = h_flex().w_full().gap_1p5().flex_wrap().items_center();
                if caps.can_continue {
                    let op_c = op_owned.clone();
                    let btn = Button::new("op-continue")
                        .xsmall()
                        .disabled(busy || conflict_count > 0)
                        .label(format!("继续{op}"));
                    let btn = if total == 0 && conflict_count == 0 && caps.can_skip {
                        btn.outline()
                    } else {
                        btn.primary()
                    };
                    btns = btns.child(btn.on_click(cx.listener(move |v, _, w, cx| {
                        v.control_git_operation(
                            op_c.clone(),
                            gitspace_workspace::OperationAction::Continue,
                            w,
                            cx,
                        );
                    })));
                }
                if caps.can_skip {
                    let op_s = op_owned.clone();
                    let btn = Button::new("op-skip").xsmall().disabled(busy).label("跳过提交");
                    let btn = if total == 0 && conflict_count == 0 {
                        btn.primary()
                    } else {
                        btn.outline()
                    };
                    btns = btns.child(btn.on_click(cx.listener(move |v, _, w, cx| {
                        v.control_git_operation(
                            op_s.clone(),
                            gitspace_workspace::OperationAction::Skip,
                            w,
                            cx,
                        );
                    })));
                }
                if caps.can_abort {
                    let op_a = op_owned.clone();
                    let abort_label = if op == "二分定位" {
                        "退出二分".to_owned()
                    } else {
                        format!("中止{op}")
                    };
                    btns = btns.child(
                        Button::new("op-abort")
                            .xsmall()
                            .danger()
                            .disabled(busy)
                            .label(abort_label)
                            .on_click(cx.listener(move |v, _, w, cx| {
                                v.control_git_operation(
                                    op_a.clone(),
                                    gitspace_workspace::OperationAction::Abort,
                                    w,
                                    cx,
                                );
                            })),
                    );
                }
                if caps.can_quit {
                    let op_q = op_owned.clone();
                    btns = btns.child(
                        Button::new("op-quit")
                            .xsmall()
                            .ghost()
                            .disabled(busy)
                            .label("清理状态")
                            .tooltip("仅移除 Git 操作状态标记，保留当前提交与工作区改动")
                            .on_click(cx.listener(move |v, _, w, cx| {
                                v.control_git_operation(
                                    op_q.clone(),
                                    gitspace_workspace::OperationAction::Quit,
                                    w,
                                    cx,
                                );
                            })),
                    );
                }
                op_bar = op_bar.child(btns);
            }
            container = container.child(op_bar);
        }
        if total > 0 {
            container = container.child(
                div()
                    .px_2()
                    .py_1p5()
                    .flex_shrink_0()
                    .border_b_1()
                    .border_color(cx.theme().border.opacity(0.6))
                    .child(
                        Input::new(&p.changes.filter)
                            .small()
                            .prefix(shell::icon("search"))
                            .cleanable(true),
                    ),
            );
            if multi_sel.len() > 1 {
                let n = multi_sel.len();
                let st_paths = sel_to_stage;
                let un_paths = sel_to_unstage;
                let ds_paths = sel_tracked_discard;
                let dl_paths = sel_untracked_del;
                container = container.child(
                    h_flex()
                        .px_2()
                        .py_1()
                        .gap_1()
                        .flex_shrink_0()
                        .items_center()
                        .flex_wrap()
                        .bg(cx.theme().primary.opacity(0.08))
                        .border_b_1()
                        .border_color(cx.theme().primary.opacity(0.25))
                        .child(
                            div()
                                .text_xs()
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(cx.theme().primary)
                                .child(format!("已选 {n} 个")),
                        )
                        .when(!st_paths.is_empty(), |bar| {
                            bar.child(
                                Button::new("ms-stage")
                                    .xsmall()
                                    .outline()
                                    .label("暂存")
                                    .disabled(busy)
                                    .on_click(cx.listener(move |v, _, w, cx| {
                                        v.run_batch_index_op(
                                            gitspace_workspace::QuickIndexOp::StagePaths(
                                                st_paths.clone(),
                                            ),
                                            "正在批量暂存",
                                            Some(true),
                                            w,
                                            cx,
                                        );
                                    })),
                            )
                        })
                        .when(!un_paths.is_empty(), |bar| {
                            bar.child(
                                Button::new("ms-unstage")
                                    .xsmall()
                                    .outline()
                                    .label("取消暂存")
                                    .disabled(busy)
                                    .on_click(cx.listener(move |v, _, w, cx| {
                                        v.run_batch_index_op(
                                            gitspace_workspace::QuickIndexOp::UnstagePaths(
                                                un_paths.clone(),
                                            ),
                                            "正在批量取消暂存",
                                            Some(false),
                                            w,
                                            cx,
                                        );
                                    })),
                            )
                        })
                        .when(!ds_paths.is_empty(), |bar| {
                            bar.child(
                                Button::new("ms-discard")
                                    .xsmall()
                                    .ghost()
                                    .label("丢弃")
                                    .disabled(busy)
                                    .on_click(cx.listener(move |v, _, w, cx| {
                                        v.confirm_batch_dir_destructive(
                                            "已选文件".to_owned(),
                                            ds_paths.clone(),
                                            false,
                                            w,
                                            cx,
                                        );
                                    })),
                            )
                        })
                        .when(!dl_paths.is_empty(), |bar| {
                            bar.child(
                                Button::new("ms-del")
                                    .xsmall()
                                    .ghost()
                                    .label("删除")
                                    .disabled(busy)
                                    .on_click(cx.listener(move |v, _, w, cx| {
                                        v.confirm_batch_dir_destructive(
                                            "已选未跟踪文件".to_owned(),
                                            dl_paths.clone(),
                                            true,
                                            w,
                                            cx,
                                        );
                                    })),
                            )
                        })
                        .child(div().flex_1())
                        .child(
                            Button::new("ms-clear")
                                .xsmall()
                                .ghost()
                                .label("取消")
                                .on_click(cx.listener(|v, _, _, cx| {
                                    if let Some(p) = &mut v.git {
                                        p.changes.selected.clear();
                                        cx.notify();
                                    }
                                })),
                        ),
                );
            }
        }
        container = container.child(
            div()
                .id("changes-sections")
                .flex_1()
                .min_h_0()
                .w_full()
                .overflow_y_scroll()
                .child(body),
        );

        let msg_entity = p.commit_msg.clone();
        let amend = p.commit_amend;
        let ai_generating = self.is_ai_generating_for(&p.snapshot.checkout);
        let head_oid = p.snapshot.oid.clone();
        let mut prefix_bar = h_flex().gap_1().flex_wrap().items_center();
        for pfx in ["feat: ", "fix: ", "refactor: ", "docs: ", "chore: "] {
            let ent = msg_entity.clone();
            prefix_bar = prefix_bar.child(
                Button::new(SharedString::from(format!("cpfx-{pfx}")))
                    .xsmall()
                    .ghost()
                    .disabled(busy || ai_generating)
                    .label(pfx.trim_end_matches(' '))
                    .on_click(cx.listener(move |_, _, w, cx| {
                        ent.update(cx, |s, cx| {
                            let cur = s.value().to_string();
                            if !cur.starts_with(pfx) {
                                s.set_value(format!("{pfx}{cur}"), w, cx);
                            }
                        });
                    })),
            );
        }
        prefix_bar = prefix_bar.child(div().flex_1()).child(
            Button::new("ai-gen-commit-msg")
                .xsmall()
                .outline()
                .disabled(busy || ai_generating || total == 0)
                .when(!ai_generating, |b| b.icon(shell::icon("bot").size(px(12.))))
                .when(ai_generating, |b| {
                    b.child(gpui_kit::component::spinner::Spinner::new().xsmall())
                })
                .label(if ai_generating {
                    "生成中…"
                } else {
                    "AI 生成"
                })
                .tooltip(if ai_generating {
                    "AI 正在后台异步生成提交说明，可自由切换其他仓库或视图，完成后自动回填"
                } else {
                    "调用默认第三方 AI Agent 根据当前变更生成多行提交说明（后台异步运行）"
                })
                .on_click(cx.listener(|v, _, w, cx| {
                    v.generate_commit_message(w, cx);
                })),
        );
        let msg_submit = msg_entity.clone();
        let action_row = h_flex()
            .gap_2()
            .items_center()
            .when_some(head_oid.as_ref(), |row, _| {
                row.child(
                    Checkbox::new("git-commit-amend")
                        .small()
                        .checked(amend)
                        .disabled(busy || ai_generating)
                        .label("修补末次提交")
                        .on_change(cx.listener(|v, on: &bool, _, cx| {
                            if let Some(p) = &mut v.git {
                                p.commit_amend = *on;
                                cx.notify();
                            }
                        })),
                )
            })
            .child(div().flex_1())
            .child(
                Button::new("commit-index")
                    .small()
                    .primary()
                    .icon(shell::icon(if amend {
                        "file-pen-line"
                    } else {
                        "git-commit-horizontal"
                    }))
                    .label(if amend {
                        "修补提交".into()
                    } else {
                        format!("提交 {all_staged_count}")
                    })
                    .tooltip(if amend {
                        "核对并修补末次未推送提交（合入已暂存改动）"
                    } else {
                        "核对已暂存清单与提交说明后执行本地提交"
                    })
                    .disabled(busy || ai_generating || (!amend && all_staged_count == 0))
                    .on_click(cx.listener(move |v, _, w, cx| {
                        let combined = msg_submit.read(cx).value().trim().to_owned();
                        let param = (!combined.is_empty()).then_some(combined.as_str());
                        if amend {
                            v.choose_action(GitAction::AmendCommit, head_oid.clone(), param, w, cx);
                        } else {
                            v.choose_action(GitAction::CommitIndex, None, param, w, cx);
                        }
                    })),
            );
        let composer = v_flex()
            .flex_shrink_0()
            .p_2p5()
            .gap_2()
            .border_t_1()
            .border_color(cx.theme().border)
            .bg(cx.theme().muted.opacity(0.24))
            .child(prefix_bar)
            .child(
                Textarea::new(&msg_entity)
                    .h(px(124.))
                    .disabled(busy || ai_generating),
            )
            .child(action_row);
        container = container.child(composer);
        container.into_any_element()
    }
    /// 工作区变更页快捷联动栏：左侧关联需求状态流转，右侧已配置仓库命令快捷入口。
    pub(super) fn changes_quick_bar(&self, p: &GitPage, cx: &Context<Self>) -> Stateful<Div> {
        let mut req_pages: Vec<Arc<gitspace_application::documents::Page>> = self
            .board
            .as_ref()
            .map(|b| {
                b.pages()
                    .filter(|pg| pg.document.kind == gitspace_domain::documents::Kind::Requirement)
                    .cloned()
                    .collect()
            })
            .unwrap_or_default();
        req_pages.sort_by(|a, b| {
            let a_done = a.document.state.as_deref() == Some("done");
            let b_done = b.document.state.as_deref() == Some("done");
            a_done
                .cmp(&b_done)
                .then_with(|| b.document.key.id.cmp(&a.document.key.id))
        });

        let linked = self.find_linked_requirement(&p.snapshot.checkout, &p.snapshot.head);
        let active_page = p
            .selected_req_id
            .as_deref()
            .and_then(|id| {
                req_pages
                    .iter()
                    .find(|pg| pg.document.key.id == id)
                    .cloned()
            })
            .or_else(|| {
                linked.as_ref().and_then(|(id, _, _, _)| {
                    req_pages
                        .iter()
                        .find(|pg| &pg.document.key.id == id)
                        .cloned()
                })
            });
        let active_req_id = active_page
            .as_ref()
            .map(|pg| pg.document.key.id.clone())
            .or_else(|| linked.as_ref().map(|(id, _, _, _)| id.clone()));
        let active_req_title = active_page
            .as_ref()
            .map(|pg| pg.document.title.clone())
            .or_else(|| linked.as_ref().map(|(_, title, _, _)| title.clone()));
        let active_req_state = active_page
            .as_ref()
            .and_then(|pg| pg.document.state.clone());
        let active_req_managed = active_page
            .as_ref()
            .is_some_and(|pg| pg.document.project.is_some());
        let active_req_repo = linked.as_ref().and_then(|(_, _, r, _)| r.clone());

        let picker_label = active_req_id.clone().unwrap_or_else(|| "关联需求".into());
        let picker_tip = match (&active_req_id, &active_req_title) {
            (Some(id), Some(title)) => format!("当前关联需求：{id} · {title}"),
            _ => "选择要在本仓变更页联动查看或标记完成的需求".into(),
        };
        let owner_pick = cx.weak_entity();
        let req_items: Vec<(String, String, String)> = req_pages
            .iter()
            .map(|pg| {
                let st = match pg.document.state.as_deref() {
                    Some("done") => "已完成",
                    Some("review") => "待验收",
                    Some("active") => "进行中",
                    Some("new") => "新建",
                    Some(other) => other,
                    None => "未标",
                };
                (
                    pg.document.key.id.clone(),
                    pg.document.title.clone(),
                    st.to_owned(),
                )
            })
            .collect();

        let mut req_group = h_flex()
            .flex_shrink_0()
            .h(px(24.))
            .items_center()
            .rounded(px(6.))
            .border_1()
            .border_color(cx.theme().border.opacity(0.75))
            .bg(shell::elevated_bg(cx))
            .px(px(2.))
            .child(
                Button::new("chg-req-picker")
                    .xsmall()
                    .ghost()
                    .icon(shell::icon("list-checks").size(px(12.)))
                    .label(picker_label)
                    .tooltip(picker_tip)
                    .dropdown_menu(move |mut menu, _, _| {
                        if req_items.is_empty() {
                            let o_ref = owner_pick.clone();
                            menu = menu.item(
                                PopupMenuItem::new("刷新需求列表")
                                    .icon(shell::icon("refresh-cw"))
                                    .on_click(move |_, w, cx| {
                                        let _ = o_ref.update(cx, |v, cx| {
                                            v.read_work(false, w, cx);
                                        });
                                    }),
                            );
                        } else {
                            for (id, title, st) in &req_items {
                                let o_sel = owner_pick.clone();
                                let id_sel = id.clone();
                                menu = menu.item(
                                    PopupMenuItem::new(format!("[{st}] {id} · {title}")).on_click(
                                        move |_, _, cx| {
                                            let _ = o_sel.update(cx, |v, cx| {
                                                if let Some(p) = &mut v.git {
                                                    p.selected_req_id = Some(id_sel.clone());
                                                    cx.notify();
                                                }
                                            });
                                        },
                                    ),
                                );
                            }
                            let o_ref = owner_pick.clone();
                            menu = menu.separator().item(
                                PopupMenuItem::new("刷新需求列表")
                                    .icon(shell::icon("refresh-cw"))
                                    .on_click(move |_, w, cx| {
                                        let _ = o_ref.update(cx, |v, cx| {
                                            v.read_work(false, w, cx);
                                        });
                                    }),
                            );
                        }
                        menu
                    }),
            );

        if let Some(req_id) = active_req_id {
            let id_open = req_id.clone();
            let repo_open = active_req_repo.clone();
            req_group = req_group
                .child(
                    div()
                        .w(px(1.))
                        .h(px(12.))
                        .flex_shrink_0()
                        .bg(cx.theme().border.opacity(0.75)),
                )
                .child(
                    Button::new("chg-req-open")
                        .xsmall()
                        .ghost()
                        .icon(shell::icon("book-open").size(px(12.)))
                        .label("查看")
                        .tooltip("跳转至需求详情")
                        .on_click(cx.listener(move |v, _, w, cx| {
                            v.jump_to_work(
                                WorkJump {
                                    req_id: Some(id_open.clone()),
                                    repo: repo_open.clone(),
                                    kind: WorkJumpKind::View,
                                },
                                w,
                                cx,
                            );
                        })),
                );
            if active_page.is_some() {
                req_group = req_group.child(
                    div()
                        .w(px(1.))
                        .h(px(12.))
                        .flex_shrink_0()
                        .bg(cx.theme().border.opacity(0.75)),
                );
                if active_req_state.as_deref() == Some("done") {
                    req_group = req_group.child(div().px_1().child(shell::badge(
                        "已完成",
                        shell::Tone::Success,
                        cx,
                    )));
                } else {
                    let id_done = req_id.clone();
                    let tip = if active_req_managed {
                        "受管项目需求：跳转「交付与结案」完成验收"
                    } else {
                        "将关联需求状态更新为已完成（done）"
                    };
                    req_group = req_group.child(
                        Button::new("chg-req-done")
                            .xsmall()
                            .ghost()
                            .icon(shell::icon("circle-check").size(px(12.)))
                            .label(if active_req_managed {
                                "交付结案"
                            } else {
                                "标记完成"
                            })
                            .tooltip(tip)
                            .on_click(cx.listener(move |v, _, w, cx| {
                                v.confirm_change_req_state(id_done.clone(), "done", w, cx);
                            })),
                    );
                }
            }
        }

        let mut bar = h_flex()
            .id("changes-quick-bar")
            .w_full()
            .h(px(32.))
            .flex_shrink_0()
            .px_2p5()
            .gap_1p5()
            .items_center()
            .border_b_1()
            .border_color(cx.theme().border.opacity(0.75))
            .bg(cx.theme().sidebar.opacity(0.45))
            .overflow_x_scroll()
            .child(req_group);

        // 分隔线 + 右侧已配置仓库命令快捷入口
        bar = bar
            .child(
                div()
                    .w(px(1.))
                    .h(px(16.))
                    .mx_1()
                    .flex_shrink_0()
                    .bg(cx.theme().border),
            )
            .child(
                div()
                    .flex_shrink_0()
                    .text_size(crate::themes::type_scale(cx).caption)
                    .text_color(cx.theme().muted_foreground)
                    .child("快捷命令"),
            );

        let repo_rel = self.primary_repo_rel(&p.snapshot.checkout);
        let checkout_path = self
            .workspace_root_path()
            .map(|r| r.join(&p.snapshot.checkout.relative_path))
            .unwrap_or_default();

        if p.quick_cmds.is_empty() {
            let rel_cfg = repo_rel.clone();
            let path_cfg = checkout_path.clone();
            bar = bar.child(
                Button::new("chg-cfg-cmds")
                    .xsmall()
                    .ghost()
                    .icon(shell::icon("terminal").size(px(12.)))
                    .label("配置命令")
                    .tooltip("前往运维页配置本仓构建、测试或检查命令")
                    .on_click(cx.listener(move |v, _, w, cx| {
                        v.open_ops_for_checkout(rel_cfg.clone(), path_cfg.clone(), w, cx);
                    })),
            );
        } else {
            for (idx, cmd) in p.quick_cmds.iter().take(4).enumerate() {
                let cmd_go = cmd.clone();
                let cmd_text = cmd.args.join(" ");
                let running_id = self
                    .bg_runs
                    .iter()
                    .find(|r| r.is_running() && r.cwd == checkout_path && r.display_cmd == cmd_text)
                    .map(|r| r.id);
                let tip = if running_id.is_some() {
                    format!(
                        "运行中 · 点击查看实时日志（可拖拽调整顺序）\n{} · {}\n{}",
                        cmd.kind_label(),
                        cmd.source,
                        cmd_text
                    )
                } else {
                    format!(
                        "{} · {}（可拖拽调整顺序）\n{}",
                        cmd.kind_label(),
                        cmd.source,
                        cmd_text
                    )
                };
                let mut btn = Button::new(("chg-cmd", idx))
                    .xsmall()
                    .ghost()
                    .label(cmd.name.clone())
                    .tooltip(tip);
                if running_id.is_none() {
                    btn = btn.icon(shell::icon("play").size(px(11.)));
                }
                let btn = btn.on_click(cx.listener(move |v, _, w, cx| {
                    if let Some(id) = running_id {
                        v.focus_bg_run(id, w, cx);
                    } else {
                        v.confirm_git_quick_command(cmd_go.clone(), w, cx);
                    }
                }));
                let drag_payload = super::super::ops::repo_ops::DragRepoCommand {
                    repo_rel: repo_rel.clone(),
                    key: cmd.key.clone(),
                    name: cmd.name.clone(),
                    kind_label: cmd.kind_label(),
                };
                let drop_repo = repo_rel.clone();
                let drop_key = cmd.key.clone();
                let slot = h_flex()
                    .id(("chg-cmd-slot", idx))
                    .flex_shrink_0()
                    .h(px(22.))
                    .px(px(1.))
                    .items_center()
                    .gap(px(2.))
                    .rounded(px(5.))
                    .border_1()
                    .border_color(if running_id.is_some() {
                        cx.theme().success.opacity(0.4)
                    } else {
                        cx.theme().border.opacity(0.6)
                    })
                    .bg(if running_id.is_some() {
                        cx.theme().success.opacity(0.08)
                    } else {
                        cx.theme().background.opacity(0.85)
                    })
                    .on_drag(drag_payload, |drag, _, _, cx| {
                        cx.stop_propagation();
                        cx.new(|_| super::super::ops::repo_ops::DragRepoCommandPreview {
                            name: drag.name.clone(),
                            kind_label: drag.kind_label,
                        })
                    })
                    .drag_over::<super::super::ops::repo_ops::DragRepoCommand>(|style, _, _, cx| {
                        style.border_l_2().border_color(cx.theme().primary)
                    })
                    .on_drop(cx.listener(
                        move |v, drag: &super::super::ops::repo_ops::DragRepoCommand, w, cx| {
                            if drag.repo_rel == drop_repo {
                                v.reorder_repo_command(&drag.repo_rel, &drag.key, &drop_key, w, cx);
                            }
                        },
                    ))
                    .when(running_id.is_some(), |el| {
                        el.child(shell::pulse_dot(("chg-cmd-live", idx), cx.theme().success))
                    })
                    .child(btn);
                bar = bar.child(slot);
            }
            if p.quick_cmds.len() > 4 {
                let rest: Vec<_> = p.quick_cmds.iter().skip(4).cloned().collect();
                let rest_len = rest.len();
                let owner_more = cx.weak_entity();
                let rel_more = repo_rel.clone();
                let path_more = checkout_path.clone();
                bar = bar.child(
                    Button::new("chg-more-cmds")
                        .xsmall()
                        .ghost()
                        .icon(shell::icon("chevron-down").size(px(12.)))
                        .label(format!("更多 ({rest_len})"))
                        .tooltip("查看更多已配置仓库命令或前往运维管理")
                        .dropdown_menu(move |mut menu, _, _| {
                            for cmd in &rest {
                                let o_cmd = owner_more.clone();
                                let c_cmd = cmd.clone();
                                menu = menu.item(
                                    PopupMenuItem::new(format!(
                                        "{} · {}",
                                        cmd.name,
                                        cmd.kind_label()
                                    ))
                                    .icon(shell::icon("play"))
                                    .on_click(
                                        move |_, w, cx| {
                                            let _ = o_cmd.update(cx, |v, cx| {
                                                v.confirm_git_quick_command(c_cmd.clone(), w, cx);
                                            });
                                        },
                                    ),
                                );
                            }
                            let o_ops = owner_more.clone();
                            let r_ops = rel_more.clone();
                            let p_ops = path_more.clone();
                            menu.separator().item(
                                PopupMenuItem::new("管理仓库命令")
                                    .icon(shell::icon("terminal"))
                                    .on_click(move |_, w, cx| {
                                        let _ = o_ops.update(cx, |v, cx| {
                                            v.open_ops_for_checkout(
                                                r_ops.clone(),
                                                p_ops.clone(),
                                                w,
                                                cx,
                                            );
                                        });
                                    }),
                            )
                        }),
                );
            }
        }
        {
            let all_cmds: Vec<_> = p.quick_cmds.iter().take(8).cloned().collect();
            let owner_mgr = cx.weak_entity();
            let rel_mgr = repo_rel.clone();
            let path_mgr = checkout_path.clone();
            let has_custom_order = self.ui_state.repo_command_order.contains_key(&rel_mgr);
            bar = bar.child(div().flex_1().min_w_0()).child(
                Button::new("chg-manage-cmds")
                    .xsmall()
                    .ghost()
                    .icon(shell::icon("settings").size(px(12.)))
                    .label("管理")
                    .tooltip("新增、编辑或管理本仓快捷命令")
                    .dropdown_menu(move |mut menu, _, _| {
                        let o_add = owner_mgr.clone();
                        let r_add = rel_mgr.clone();
                        menu = menu.item(
                            PopupMenuItem::new("新增快捷命令")
                                .icon(shell::icon("plus"))
                                .on_click(move |_, w, cx| {
                                    let _ = o_add.update(cx, |v, cx| {
                                        v.open_repo_cmd_dialog(r_add.clone(), None, w, cx);
                                    });
                                }),
                        );
                        if !all_cmds.is_empty() {
                            menu = menu.separator();
                            for cmd in &all_cmds {
                                let o_ed = owner_mgr.clone();
                                let r_ed = rel_mgr.clone();
                                let c_ed = cmd.clone();
                                menu = menu.item(
                                    PopupMenuItem::new(format!("编辑 · {}", cmd.name))
                                        .icon(shell::icon("file-pen-line"))
                                        .on_click(move |_, w, cx| {
                                            let _ = o_ed.update(cx, |v, cx| {
                                                v.open_repo_cmd_dialog(
                                                    r_ed.clone(),
                                                    Some(c_ed.clone()),
                                                    w,
                                                    cx,
                                                );
                                            });
                                        }),
                                );
                            }
                        }
                        let o_ops = owner_mgr.clone();
                        let r_ops = rel_mgr.clone();
                        let p_ops = path_mgr.clone();
                        if has_custom_order {
                            let o_rst = owner_mgr.clone();
                            let r_rst = rel_mgr.clone();
                            menu = menu.separator().item(
                                PopupMenuItem::new("恢复默认命令排序")
                                    .icon(shell::icon("rotate-ccw"))
                                    .on_click(move |_, w, cx| {
                                        let _ = o_rst.update(cx, |v, cx| {
                                            v.reset_repo_command_order(&r_rst, w, cx);
                                        });
                                    }),
                            );
                        }
                        menu.separator().item(
                            PopupMenuItem::new("前往运维管理全部命令")
                                .icon(shell::icon("terminal"))
                                .on_click(move |_, w, cx| {
                                    let _ = o_ops.update(cx, |v, cx| {
                                        v.open_ops_for_checkout(
                                            r_ops.clone(),
                                            p_ops.clone(),
                                            w,
                                            cx,
                                        );
                                    });
                                }),
                        )
                    }),
            );
        }

        bar
    }
}
