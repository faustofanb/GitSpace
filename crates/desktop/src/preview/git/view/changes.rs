//! Git 工作区变更双栏面板与需求/快捷命令联动栏。

use super::*;
use gpui_kit::component::checkbox::Checkbox;

#[derive(Default)]
struct SelectedBatchPaths {
    stage: Vec<PathBuf>,
    unstage: Vec<PathBuf>,
    discard: Vec<PathBuf>,
    del_untracked: Vec<PathBuf>,
}

/// 渲染「工作区变更」虚拟列表中的单条文件行，复用预先聚合的多选批量路径以避免 O(N²) 克隆。
#[allow(clippy::too_many_arguments)]
fn render_changes_file_row(
    p: &GitPage,
    i: usize,
    f: &Change,
    depth: usize,
    tree_no_filter: bool,
    busy: bool,
    list_focused: bool,
    multi_sel: &Arc<BTreeSet<usize>>,
    sel_batch: &Arc<SelectedBatchPaths>,
    visible_order: &Arc<Vec<usize>>,
    cx: &mut Context<WorkspacePreview>,
) -> impl IntoElement {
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
    let parent = if tree_no_filter {
        String::new()
    } else {
        f.path
            .parent()
            .map(|d| d.display().to_string())
            .unwrap_or_default()
    };
    let indent = 8. + depth.min(16) as f32 * 14. + if tree_no_filter { 16. } else { 0. };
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
    let batch_row = sel_batch.clone();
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
                    .icon(shell::icon(if is_staged { "minus" } else { "plus" }).size(px(12.)))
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
                    let fh = p.layout.list_focus.clone();
                    w.focus(&fh, cx);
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
                if !batch_row.stage.is_empty() {
                    let n = batch_row.stage.len();
                    let o = owner.clone();
                    let paths = batch_row.stage.clone();
                    menu = menu.item(
                        PopupMenuItem::new(format!("批量暂存所选 ({n})"))
                            .icon(shell::menu_icon("plus"))
                            .on_click(move |_, w, cx| {
                                let _ = o.update(cx, |v, cx| {
                                    v.run_batch_index_op(
                                        gitspace_workspace::QuickIndexOp::StagePaths(paths.clone()),
                                        "正在批量暂存",
                                        Some(true),
                                        w,
                                        cx,
                                    );
                                });
                            }),
                    );
                }
                if !batch_row.unstage.is_empty() {
                    let n = batch_row.unstage.len();
                    let o = owner.clone();
                    let paths = batch_row.unstage.clone();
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
                if !batch_row.discard.is_empty() {
                    let n = batch_row.discard.len();
                    let o = owner.clone();
                    let paths = batch_row.discard.clone();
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
                if !batch_row.del_untracked.is_empty() {
                    let n = batch_row.del_untracked.len();
                    let o = owner.clone();
                    let paths = batch_row.del_untracked.clone();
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
                let rel_gen = hp.display().to_string().replace('\\', "/");
                let o_gen = owner.clone();
                menu = menu
                    .item(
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
                    )
                    .item(
                        PopupMenuItem::new("标记为构建生成文件")
                            .icon(shell::icon("sparkles"))
                            .on_click(move |_, w, cx| {
                                let _ = o_gen.update(cx, |v, cx| {
                                    v.append_repo_generated_file(rel_gen.clone(), w, cx);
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
                                    v.resolve_conflict_side(p_theirs.clone(), "theirs", w, cx);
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
                    allow_repo_files: !is_untracked && !is_added_uncommitted,
                },
                w,
                cx,
            );
            menu = menu.separator();
            menu = append_copy_path_items(menu, &owner, hp.clone(), false, is_deleted, Some(i));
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
}

impl WorkspacePreview {
    /// 成熟双栏式「工作区变更」左栏：树/平铺切换、路径过滤、已暂存与未暂存分组、批量暂存/取消暂存、丢弃修改，底部停靠提交栏或需求工作流联动卡。
    pub(super) fn changes_panel(
        &self,
        p: &GitPage,
        list_focused: bool,
        cx: &Context<Self>,
    ) -> AnyElement {
        let busy = self.git_busy();
        let tree_mode = p.file_tree_mode;
        let query = p.changes.filter.read(cx).value().trim().to_lowercase();
        use gitspace_domain::history::ReviewFilter;
        let category = p.changes.options.category;
        let filtered = category != ReviewFilter::All || !query.is_empty();
        let total = p.detail.files.len();
        let model = p.changes.display_model(
            &p.detail.files,
            p.detail.files_version,
            tree_mode,
            &p.generated_files,
            cx,
        );
        let all_staged_count = model.all_staged_count;
        let all_generated_count = model.all_generated_count;
        let generated_paths = model.generated_paths.clone();
        let any_dir_folded = !p.changes.folded_dirs.is_empty();
        let all_dir_keys = model.all_dir_keys.clone();
        let visible_order = model.visible_order.clone();
        let multi_sel: Arc<BTreeSet<usize>> = Arc::new(p.changes.selected.clone());
        let mut sel_batch = SelectedBatchPaths::default();
        for &idx in multi_sel.iter() {
            if let Some(ch) = p.detail.files.get(idx) {
                match ch.side {
                    Side::Index => sel_batch.unstage.push(ch.path.clone()),
                    Side::Working => {
                        sel_batch.stage.push(ch.path.clone());
                        sel_batch.discard.push(ch.path.clone());
                    }
                    Side::New => {
                        sel_batch.stage.push(ch.path.clone());
                        sel_batch.del_untracked.push(ch.path.clone());
                    }
                    Side::Conflict | Side::Commit { .. } | Side::TreeToWorking { .. } => {}
                }
            }
        }
        let sel_batch = Arc::new(sel_batch);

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
                                p.changes.set_folded_dirs(BTreeSet::new());
                            } else {
                                p.changes
                                    .set_folded_dirs(all_dir_keys.iter().cloned().collect());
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

        let mut empty_body: Option<AnyElement> = None;
        if total == 0 {
            if let Some(op) = &p.status.operation {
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
                empty_body = Some(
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
                        )
                        .into_any_element(),
                );
            } else {
                empty_body = Some(
                    shell::empty(
                        "circle-check",
                        "工作区干净",
                        "当前没有未提交的文件变更。",
                        cx,
                    )
                    .into_any_element(),
                );
            }
        }

        let mut container = pane(cx).child(header);
        if let Some(op) = &p.status.operation {
            let conflict_count = p
                .detail
                .files
                .iter()
                .filter(|c| c.side == Side::Conflict)
                .count();
            let caps = gitspace_workspace::operation_capabilities(op);
            let op_external = p.status.operation_external;
            let op_owned = op.clone();
            let hint = if op_external {
                format!(
                    "检测到归属不明的外部 Git 操作或锁状态（{op}），GitSpace 仅提示占用而不擅自接管，请在原外部工具处理后刷新"
                )
            } else if conflict_count > 0 {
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
            let op_tone_color = if op_external {
                cx.theme().warning
            } else {
                cx.theme().danger
            };
            let mut op_bar = v_flex()
                .w_full()
                .px_2p5()
                .py_2()
                .gap_1p5()
                .flex_shrink_0()
                .bg(op_tone_color.opacity(0.1))
                .border_b_1()
                .border_color(op_tone_color.opacity(0.28))
                .child(
                    h_flex()
                        .w_full()
                        .gap_1p5()
                        .items_start()
                        .text_xs()
                        .text_color(op_tone_color)
                        .child(
                            shell::icon(if op_external {
                                "shield-alert"
                            } else {
                                "circle-alert"
                            })
                            .size(px(13.))
                            .mt(px(2.))
                            .flex_shrink_0(),
                        )
                        .child(
                            v_flex()
                                .flex_1()
                                .min_w_0()
                                .gap(px(1.))
                                .child(div().font_weight(FontWeight::SEMIBOLD).child(
                                    if op_external {
                                        format!("外部占用 ·「{op}」")
                                    } else {
                                        format!("正在进行「{op}」")
                                    },
                                ))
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
            if has_any_action && !op_external {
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
                    let btn = Button::new("op-skip")
                        .xsmall()
                        .disabled(busy)
                        .label("跳过提交");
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
        let real_total = total.saturating_sub(all_generated_count);
        if p.primary() && total > 0 && p.status.operation.is_none() {
            let t = cx.theme();
            if real_total == 0 && all_generated_count > 0 {
                let gen_restore = (*generated_paths).clone();
                container = container.child(
                    h_flex()
                        .w_full()
                        .px_2p5()
                        .py_1p5()
                        .gap_1p5()
                        .items_center()
                        .flex_shrink_0()
                        .bg(t.muted.opacity(0.35))
                        .border_b_1()
                        .border_color(t.border.opacity(0.55))
                        .child(
                            shell::icon("sparkles")
                                .size(px(12.))
                                .text_color(t.muted_foreground),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .text_size(crate::themes::type_scale(cx).caption)
                                .text_color(t.muted_foreground)
                                .child(format!("仅 {all_generated_count} 项构建生成文件变动")),
                        )
                        .child(
                            Button::new("primary-restore-gen")
                                .xsmall()
                                .outline()
                                .disabled(busy)
                                .label("一键还原")
                                .on_click(cx.listener(move |v, _, w, cx| {
                                    v.restore_generated_changes(gen_restore.clone(), w, cx);
                                })),
                        ),
                );
            } else {
                container = container.child(
                    v_flex()
                        .w_full()
                        .px_2p5()
                        .py_2()
                        .gap_1p5()
                        .flex_shrink_0()
                        .bg(t.warning.opacity(0.1))
                        .border_b_1()
                        .border_color(t.warning.opacity(0.3))
                        .child(
                            h_flex()
                                .w_full()
                                .gap_1p5()
                                .items_start()
                                .child(
                                    shell::icon("shield-alert")
                                        .size(px(13.))
                                        .mt(px(2.))
                                        .flex_shrink_0()
                                        .text_color(t.warning),
                                )
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .text_size(crate::themes::type_scale(cx).caption)
                                        .line_height(px(15.))
                                        .whitespace_normal()
                                        .text_color(t.foreground.opacity(0.88))
                                        .child(format!(
                                            "当前位于主检出目录（{real_total} 项未提交变更），建议迁移至隔离工作树开发"
                                        )),
                                ),
                        )
                        .child(
                            h_flex().w_full().justify_end().child(
                                Button::new("primary-migrate-wt")
                                    .xsmall()
                                    .outline()
                                    .disabled(busy)
                                    .label("迁移至新工作树…")
                                    .on_click(cx.listener(|v, _, w, cx| {
                                        v.open_migrate_worktree_dialog(w, cx);
                                    })),
                            ),
                        ),
                );
            }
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
            let owner = cx.weak_entity();
            let categories = [
                ReviewFilter::All,
                ReviewFilter::WithoutTests,
                ReviewFilter::Tests,
                ReviewFilter::Docs,
                ReviewFilter::Config,
                ReviewFilter::Other,
            ];
            let current = categories.iter().position(|v| *v == category).unwrap_or(0);
            container = container.child(
                h_flex()
                    .w_full()
                    .min_w_0()
                    .px_2()
                    .py_1p5()
                    .flex_shrink_0()
                    .border_b_1()
                    .border_color(cx.theme().border.opacity(0.6))
                    .child(
                        shell::segmented_bar(
                            "change-review-category",
                            &["全部", "排除测试", "测试", "文档", "配置", "其他"],
                            current,
                            move |ix, w, cx| {
                                let Some(&category) = categories.get(ix) else {
                                    return;
                                };
                                let _ = owner.update(cx, |v, cx| {
                                    let Some(p) = &mut v.git else { return };
                                    p.changes.options.category = category;
                                    p.changes.reset_selection();
                                    let model = p.changes.display_model(
                                        &p.detail.files,
                                        p.detail.files_version,
                                        p.file_tree_mode,
                                        &p.generated_files,
                                        cx,
                                    );
                                    // 避免过滤后右栏仍停留在被隐藏的测试文件。
                                    if !p
                                        .detail
                                        .row
                                        .is_some_and(|i| model.visible_order.contains(&i))
                                    {
                                        if let Some(first) = model.visible_order.first() {
                                            v.git_patch(*first, w, cx);
                                        } else {
                                            p.detail.row = None;
                                        }
                                    }
                                    cx.notify();
                                });
                            },
                        )
                        .fill_width(true),
                    ),
            );
            if filtered {
                container = container.child(
                    div()
                        .px_2()
                        .py_1()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child(format!(
                            "显示 {} / {total} · 提交仍包含全部 {all_staged_count} 个已暂存项",
                            visible_order.len()
                        )),
                );
            }
            if multi_sel.len() > 1 {
                let n = multi_sel.len();
                let st_paths = sel_batch.stage.clone();
                let un_paths = sel_batch.unstage.clone();
                let ds_paths = sel_batch.discard.clone();
                let dl_paths = sel_batch.del_untracked.clone();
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
        if let Some(empty) = empty_body {
            container = container.child(
                v_flex()
                    .id("changes-sections")
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .overflow_hidden()
                    .child(empty),
            );
        } else {
            let model_for_list = model.clone();
            let row_count = model_for_list.rows.len();
            let multi_sel_list = multi_sel.clone();
            let sel_batch_list = sel_batch.clone();
            let visible_order_list = visible_order.clone();
            let query_empty = query.is_empty();
            container = container.child(
                uniform_list(
                    "changes-list",
                    row_count,
                    cx.processor(move |v, range: std::ops::Range<usize>, _, cx| {
                        let Some(p) = &v.git else { return vec![] };
                        let busy = v.git_busy();
                        range
                            .filter_map(|pos| {
                                let entry = model_for_list.rows.get(pos)?;
                                let el = match entry {
                                    ChangesRow::SectionHeader {
                                        staged,
                                        count,
                                        all_count,
                                        folded,
                                    } => {
                                        let is_staged = *staged;
                                        let accent = if is_staged { cx.theme().success } else { cx.theme().warning };
                                        h_flex()
                                            .id(if is_staged {
                                                "grp-staged"
                                            } else {
                                                "grp-unstaged"
                                            })
                                            .w_full()
                                            .min_w_0()
                                            .h(px(28.))
                                            .px_2()
                                            .gap_1p5()
                                            .items_center()
                                            .cursor_pointer()
                                            .border_l_2().border_color(accent)
                                            .bg(accent.opacity(0.14))
                                            .child(shell::icon(if is_staged { "check" } else { "pencil" }).size(px(13.)).text_color(accent))
                                            .hover(|s| s.bg(cx.theme().list_hover))
                                            .on_click(cx.listener(move |v, _, _, cx| {
                                                if let Some(p) = &mut v.git {
                                                    if is_staged {
                                                        p.changes.staged_folded =
                                                            !p.changes.staged_folded;
                                                    } else {
                                                        p.changes.unstaged_folded =
                                                            !p.changes.unstaged_folded;
                                                    }
                                                    cx.notify();
                                                }
                                            }))
                                            .child(
                                                shell::icon(if *folded {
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
                                                    .child(if is_staged {
                                                        "已暂存 · 将提交"
                                                    } else {
                                                        "未暂存 · 含未跟踪"
                                                    }),
                                            )
                                            .when(*all_count > 0, |bar| {
                                                bar.child(
                                                    Button::new(if is_staged {
                                                        "unstage-all"
                                                    } else {
                                                        "stage-all"
                                                    })
                                                    .xsmall()
                                                    .ghost()
                                                    .disabled(busy)
                                                    .icon(
                                                        shell::icon(if is_staged {
                                                            "minus"
                                                        } else {
                                                            "plus"
                                                        })
                                                        .size(px(12.)),
                                                    )
                                                    .tooltip(match (filtered,is_staged) {
                                                        (true,true) => "仅取消暂存匹配的文件",
                                                        (true,false) => "仅暂存匹配的文件（不含生成物和冲突）",
                                                        (false,true) => "全部取消暂存",
                                                        (false,false) => "全部暂存",
                                                    })
                                                    .on_click(cx.listener(move |v, _, w, cx| {
                                                        cx.stop_propagation();
                                                        v.stage_all_changes(!is_staged, w, cx);
                                                    })),
                                                )
                                            })
                                            .child(shell::count_badge(*count, cx))
                                            .into_any_element()
                                    }
                                    ChangesRow::GeneratedHeader {
                                        count,
                                        all_count,
                                        folded,
                                    } => {
                                        let gen_restore = (*model_for_list.generated_paths).clone();
                                        h_flex()
                                            .id("grp-generated")
                                            .w_full()
                                            .min_w_0()
                                            .h(px(28.))
                                            .px_2()
                                            .gap_1p5()
                                            .items_center()
                                            .cursor_pointer()
                                            .border_t_1()
                                            .border_color(cx.theme().border.opacity(0.6))
                                            .bg(cx.theme().muted.opacity(0.32))
                                            .hover(|s| s.bg(cx.theme().list_hover))
                                            .on_click(cx.listener(|v, _, _, cx| {
                                                if let Some(p) = &mut v.git {
                                                    p.changes.generated_folded =
                                                        !p.changes.generated_folded;
                                                    cx.notify();
                                                }
                                            }))
                                            .child(
                                                shell::icon(if *folded {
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
                                                    .font_weight(FontWeight::MEDIUM)
                                                    .text_color(cx.theme().muted_foreground)
                                                    .child("构建生成"),
                                            )
                                            .when(*all_count > 0, |bar| {
                                                bar.child(
                                                    Button::new("restore-all-generated")
                                                        .xsmall()
                                                        .ghost()
                                                        .disabled(busy)
                                                        .label("全部还原")
                                                        .on_click(cx.listener(
                                                            move |v, _, w, cx| {
                                                                cx.stop_propagation();
                                                                v.restore_generated_changes(
                                                                    gen_restore.clone(),
                                                                    w,
                                                                    cx,
                                                                );
                                                            },
                                                        )),
                                                )
                                            })
                                            .child(shell::count_badge(*count, cx))
                                            .into_any_element()
                                    }
                                    ChangesRow::EmptyHint(text) => div()
                                        .w_full()
                                        .h(px(28.))
                                        .px_3()
                                        .flex()
                                        .items_center()
                                        .text_xs()
                                        .text_color(cx.theme().muted_foreground)
                                        .child(*text)
                                        .into_any_element(),
                                    ChangesRow::Dir {
                                        prefix,
                                        store_key,
                                        name,
                                        depth,
                                        count,
                                        folded,
                                        paths,
                                    } => {
                                        let is_staged_dir = *prefix == "s/";
                                        let toggle_key = store_key.clone();
                                        let key_stripped = store_key
                                            .strip_prefix(*prefix)
                                            .unwrap_or(store_key)
                                            .to_owned();
                                        let can_batch = !paths.all.is_empty();
                                        let indent = 8. + (*depth).min(16) as f32 * 14.;
                                        let o_btn = cx.weak_entity();
                                        let o_menu = cx.weak_entity();
                                        let paths_btn = paths.clone();
                                        let paths_menu = paths.clone();
                                        shell::row(
                                            SharedString::from(format!("cdir-{prefix}{pos}")),
                                            false,
                                            false,
                                            cx,
                                        )
                                        .flex_shrink_0()
                                        .min_w_0()
                                        .h(px(28.))
                                        .pl(px(indent))
                                        .pr_1p5()
                                        .gap_1()
                                        .text_size(crate::themes::type_scale(cx).compact)
                                        .text_color(cx.theme().muted_foreground)
                                        .child(
                                            shell::icon(if *folded {
                                                "chevron-right"
                                            } else {
                                                "chevron-down"
                                            })
                                            .size(px(12.)),
                                        )
                                        .child(
                                            shell::icon(if *folded {
                                                "folder"
                                            } else {
                                                "folder-open"
                                            })
                                            .size(px(14.)),
                                        )
                                        .child(
                                            div().flex_1().min_w_0().truncate().child(name.clone()),
                                        )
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
                                                    let list = paths_btn.all.clone();
                                                    let _ = o_btn.update(cx, |v, cx| {
                                                        let (op, verb, flag) = if is_staged_dir {
                                                            (
                                                                gitspace_workspace::QuickIndexOp::UnstagePaths(list),
                                                                "正在取消暂存目录",
                                                                Some(false),
                                                            )
                                                        } else {
                                                            (
                                                                gitspace_workspace::QuickIndexOp::StagePaths(list),
                                                                "正在暂存目录",
                                                                Some(true),
                                                            )
                                                        };
                                                        v.run_batch_index_op(op, verb, flag, w, cx);
                                                    });
                                                }),
                                            )
                                        })
                                        .child(shell::count_badge(*count, cx))
                                        .on_click(cx.listener(move |v, _, _, cx| {
                                            if let Some(p) = &mut v.git {
                                                p.changes.toggle_dir(toggle_key.clone());
                                                cx.notify();
                                            }
                                        }))
                                        .context_menu(move |mut menu, w, cx| {
                                            let dir_rel = PathBuf::from(&key_stripped);
                                            if is_staged_dir {
                                                if !paths_menu.all.is_empty() {
                                                    let n = paths_menu.all.len();
                                                    let o = o_menu.clone();
                                                    let all = paths_menu.all.clone();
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
                                                if !paths_menu.all.is_empty() {
                                                    let n = paths_menu.all.len();
                                                    let o = o_menu.clone();
                                                    let all = paths_menu.all.clone();
                                                    menu = menu.item(
                                                        PopupMenuItem::new(format!(
                                                            "暂存此目录 ({n})"
                                                        ))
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
                                                if !paths_menu.tracked.is_empty() {
                                                    let m = paths_menu.tracked.len();
                                                    let o = o_menu.clone();
                                                    let tracked = paths_menu.tracked.clone();
                                                    let lbl = key_stripped.clone();
                                                    menu = menu.item(
                                                        PopupMenuItem::new(format!(
                                                            "丢弃此目录修改 ({m})"
                                                        ))
                                                        .icon(shell::icon("undo-2"))
                                                        .danger()
                                                        .on_click(move |_, w, cx| {
                                                            let _ = o.update(cx, |v, cx| {
                                                                v.confirm_batch_dir_destructive(
                                                                    lbl.clone(),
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
                                                if !paths_menu.untracked.is_empty() {
                                                    let k = paths_menu.untracked.len();
                                                    let o = o_menu.clone();
                                                    let untracked = paths_menu.untracked.clone();
                                                    let lbl = key_stripped.clone();
                                                    menu = menu.item(
                                                        PopupMenuItem::new(format!(
                                                            "删除此目录未跟踪文件 ({k})"
                                                        ))
                                                        .icon(shell::icon("trash"))
                                                        .danger()
                                                        .on_click(move |_, w, cx| {
                                                            let _ = o.update(cx, |v, cx| {
                                                                v.confirm_batch_dir_destructive(
                                                                    lbl.clone(),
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
                                        })
                                        .into_any_element()
                                    }
                                    ChangesRow::File { orig_idx, depth } => {
                                        let f = p.detail.files.get(*orig_idx)?;
                                        render_changes_file_row(
                                            p,
                                            *orig_idx,
                                            f,
                                            *depth,
                                            tree_mode && query_empty,
                                            busy,
                                            list_focused,
                                            &multi_sel_list,
                                            &sel_batch_list,
                                            &visible_order_list,
                                            cx,
                                        )
                                        .into_any_element()
                                    }
                                };
                                Some(el)
                            })
                            .collect()
                    }),
                )
                .track_scroll(&p.changes.scroll)
                .flex_1()
                .min_h_0()
                .w_full()
                .px_1p5(),
            );
        }

        let msg_entity = p.commit_msg.clone();
        let amend = p.commit_amend;
        let ai_generating = self.is_ai_generating_for(&p.snapshot.checkout);
        let stream_preview = self.ai_stream_preview_for(&p.snapshot.checkout);
        let risk_state = self.risk_job_for(&p.snapshot.checkout).cloned();
        let risk_running = matches!(risk_state, Some(RiskCheckJobState::Running { .. }));
        let (risk_ready, risk_failed) = match risk_state {
            Some(RiskCheckJobState::Ready(report)) => (Some(report), None),
            Some(RiskCheckJobState::Failed(err)) => (None, Some(err)),
            _ => (None, None),
        };
        let risk_tooltip = match risk_failed {
            Some(err) => format!("上次 AI 自检失败：{err}\n点击重新对已暂存且脱敏的 Diff 执行自检"),
            None => "显式按需对已暂存且脱敏的 Diff 执行风险自检，绝不自动提交或推送".to_owned(),
        };
        let cur_template = self.commit_hub.commit_template;
        let cur_agent_id = self.commit_hub.selected_agent_id.clone();
        let has_draft_text = !msg_entity.read(cx).value().trim().is_empty();
        let head_oid = p.snapshot.oid.clone();
        let owner_ai = cx.weak_entity();
        let db_for_menu = self.workspace_db().ok();
        let mut prefix_bar = h_flex().gap_1().flex_wrap().items_center();
        for pfx in ["feat: ", "fix: ", "refactor: ", "docs: ", "chore: "] {
            let ent = msg_entity.clone();
            prefix_bar = prefix_bar.child(
                Button::new(SharedString::from(format!("cpfx-{pfx}")))
                    .xsmall()
                    .ghost()
                    .disabled(busy)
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
        prefix_bar = prefix_bar
            .child(div().flex_1())
            .child(
                Button::new("ai-commit-opts")
                    .xsmall()
                    .ghost()
                    .disabled(busy)
                    .icon(shell::icon("sliders-horizontal").size(px(11.)))
                    .tooltip("切换 AI Agent、提交说明模板或对当前草稿一键微调")
                    .dropdown_menu(move |mut menu, _, _| {
                        menu = menu.label("提交说明模板");
                        for tpl in [
                            gitspace_workspace::CommitTemplate::ConventionalZh,
                            gitspace_workspace::CommitTemplate::ConventionalEn,
                            gitspace_workspace::CommitTemplate::Concise,
                            gitspace_workspace::CommitTemplate::Detailed,
                        ] {
                            let o = owner_ai.clone();
                            menu = menu.item(
                                PopupMenuItem::new(tpl.label())
                                    .checked(cur_template == tpl)
                                    .on_click(move |_, _, cx| {
                                        let _ = o.update(cx, |v, cx| {
                                            v.commit_hub.commit_template = tpl;
                                            cx.notify();
                                        });
                                    }),
                            );
                        }
                        if has_draft_text && !ai_generating {
                            menu = menu.separator().label("一键微调当前草稿");
                            for (label, instr) in [
                                ("精简为一两句", "请将提交说明精简为 1 至 2 句简洁中文摘要"),
                                (
                                    "补充变更要点",
                                    "请保留首行主题并补充 2 至 4 条 `- ` 变更要点",
                                ),
                                (
                                    "改为英文 Conventional",
                                    "请改写为英文 Conventional Commits 格式",
                                ),
                            ] {
                                let o = owner_ai.clone();
                                menu = menu.item(
                                    PopupMenuItem::new(label)
                                        .icon(shell::menu_icon("sparkles"))
                                        .on_click(move |_, w, cx| {
                                            let _ = o.update(cx, |v, cx| {
                                                v.generate_commit_message_with_options(
                                                    Some(instr),
                                                    w,
                                                    cx,
                                                );
                                            });
                                        }),
                                );
                            }
                        }
                        if let Some(ref db) = db_for_menu
                            && let Ok(cfg) = db.load_ai_agents()
                        {
                            let agents = gitspace_workspace::merge_available_agents(&cfg);
                            if !agents.is_empty() {
                                menu = menu.separator().label("选择 AI Agent");
                                let o_def = owner_ai.clone();
                                menu = menu.item(
                                    PopupMenuItem::new("跟随默认配置")
                                        .checked(cur_agent_id.is_none())
                                        .on_click(move |_, _, cx| {
                                            let _ = o_def.update(cx, |v, cx| {
                                                v.commit_hub.selected_agent_id = None;
                                                cx.notify();
                                            });
                                        }),
                                );
                                for ag in agents {
                                    let o_ag = owner_ai.clone();
                                    let id_ag = ag.id.clone();
                                    let selected = cur_agent_id.as_deref() == Some(ag.id.as_str());
                                    menu =
                                        menu.item(
                                            PopupMenuItem::new(format!(
                                                "{} ({})",
                                                ag.name,
                                                ag.kind.label()
                                            ))
                                            .checked(selected)
                                            .on_click(move |_, _, cx| {
                                                let id = id_ag.clone();
                                                let _ = o_ag.update(cx, |v, cx| {
                                                    v.commit_hub.selected_agent_id = Some(id);
                                                    cx.notify();
                                                });
                                            }),
                                        );
                                }
                            }
                        }
                        menu
                    }),
            )
            .child(
                Button::new("ai-risk-check")
                    .xsmall()
                    .outline()
                    .disabled(busy || (!risk_running && all_staged_count == 0))
                    .when(!risk_running, |b| {
                        b.icon(shell::icon("shield-check").size(px(12.)))
                    })
                    .when(risk_running, |b| {
                        b.child(gpui_kit::component::spinner::Spinner::new().xsmall())
                    })
                    .label(if risk_running {
                        "停止自检"
                    } else {
                        "AI 自检"
                    })
                    .tooltip(risk_tooltip)
                    .on_click(cx.listener(move |v, _, w, cx| {
                        if risk_running {
                            v.cancel_risk_check_job(cx);
                        } else {
                            v.run_pre_commit_risk_check(w, cx);
                        }
                    })),
            )
            .when_some(risk_ready.clone(), |bar, rep| {
                let count = rep.findings.len();
                let label = if count == 0 {
                    "自检通过".to_owned()
                } else {
                    format!("风险 {count}")
                };
                bar.child(
                    Button::new("ai-risk-open")
                        .xsmall()
                        .ghost()
                        .label(label)
                        .tooltip("重新查看最近一次提交前 AI 风险自检报告")
                        .on_click(cx.listener(move |v, _, w, cx| {
                            v.open_risk_report_dialog(rep.clone(), w, cx);
                        })),
                )
            })
            .child(
                Button::new("ai-gen-commit-msg")
                    .xsmall()
                    .outline()
                    .disabled(busy || (!ai_generating && total == 0))
                    .when(!ai_generating, |b| b.icon(shell::icon("bot").size(px(12.))))
                    .when(ai_generating, |b| {
                        b.child(gpui_kit::component::spinner::Spinner::new().xsmall())
                    })
                    .label(if ai_generating { "停止" } else { "AI 生成" })
                    .tooltip(if ai_generating {
                        "点击立即停止后台 AI 生成（提交框仍可随时手动编辑）"
                    } else {
                        "调用已选 AI Agent 基于脱敏差异流式生成提交说明（绝不自动提交或推送）"
                    })
                    .on_click(cx.listener(move |v, _, w, cx| {
                        if ai_generating {
                            v.cancel_commit_message_job(cx);
                        } else {
                            v.generate_commit_message(w, cx);
                        }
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
                        .disabled(busy)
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
                    .disabled(busy || (!amend && all_staged_count == 0))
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
        let stream_bar = stream_preview.map(|txt| {
            let single_line: String = txt
                .lines()
                .rev()
                .take(2)
                .collect::<Vec<_>>()
                .into_iter()
                .rev()
                .collect::<Vec<_>>()
                .join(" ");
            h_flex()
                .w_full()
                .px_2()
                .py_1()
                .gap_2()
                .items_center()
                .rounded(px(5.))
                .border_1()
                .border_color(cx.theme().primary.opacity(0.3))
                .bg(cx.theme().primary.opacity(0.08))
                .child(gpui_kit::component::spinner::Spinner::new().xsmall())
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_size(crate::themes::type_scale(cx).caption)
                        .text_color(cx.theme().foreground.opacity(0.88))
                        .child(single_line),
                )
        });
        let collapsed = p.changes.options.composer_collapsed;
        let toggle = Button::new("toggle-commit-composer")
            .small()
            .ghost()
            .icon(shell::icon(if collapsed {
                "chevron-up"
            } else {
                "chevron-down"
            }))
            .label(if collapsed && has_draft_text {
                "提交说明 · 已保留草稿"
            } else {
                "提交说明"
            })
            .tooltip(if collapsed {
                "展开提交说明"
            } else {
                "折叠并保留提交草稿"
            })
            .on_click(cx.listener(|v, _, _, cx| {
                if let Some(p) = &mut v.git {
                    p.changes.options.composer_collapsed = !p.changes.options.composer_collapsed;
                    cx.notify();
                }
            }));
        let composer = v_flex()
            .flex_shrink_0()
            .p_2p5()
            .gap_2()
            .border_t_1()
            .border_color(cx.theme().border)
            .bg(cx.theme().muted.opacity(0.24))
            .child(
                h_flex()
                    .child(toggle)
                    .child(div().flex_1())
                    .child(shell::count_badge(all_staged_count, cx)),
            )
            .when(!collapsed, |col| {
                col.child(prefix_bar)
                    .when_some(stream_bar, |col, bar| col.child(bar))
                    .child(Textarea::new(&msg_entity).h(px(124.)).disabled(busy))
                    .child(action_row)
            });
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
            .px_3()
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
                            menu.separator()
                                .item(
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
                                .scrollable(true)
                                .max_h(px(360.))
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
