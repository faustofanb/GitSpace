//! 需求左侧高信噪比队列：视图切换（树/平/看板）、搜索、队列快捷筛选、多维筛选与分组下拉。

use super::*;
use gpui_kit::component::{input::Input, tooltip::Tooltip};

impl WorkspacePreview {
    /// 渲染左侧需求队列栏，支持 30px 紧凑虚拟行与 `草案/漂移/闲置/N树` 高信噪比徽标。
    pub(super) fn work_list(&self, b: &Board, cx: &Context<Self>) -> Div {
        let busy = self.busy() || self.editing_work();
        let owner_filter = cx.weak_entity();
        let extra_n = b.query.extra_filter_count();

        let mut pills = h_flex()
            .id("work-queue-pills")
            .w_full()
            .flex_wrap()
            .flex_shrink_0()
            .items_center()
            .gap(px(3.))
            .px_2()
            .pb_1p5()
            .border_b_1()
            .border_color(cx.theme().border.opacity(0.65));
        for (id, kind) in [
            ("q-all", WorkQueueFilter::All),
            ("q-triage", WorkQueueFilter::Triage),
            ("q-ready", WorkQueueFilter::Ready),
            ("q-active", WorkQueueFilter::Active),
            ("q-review", WorkQueueFilter::Review),
            ("q-blocked", WorkQueueFilter::Blocked),
            ("q-done", WorkQueueFilter::Done),
        ] {
            let active = b.query.queue == kind;
            let mut btn = Button::new(id)
                .xsmall()
                .rounded(px(12.))
                .label(kind.label())
                .disabled(busy);
            btn = if active { btn.primary() } else { btn.ghost() };
            pills = pills.child(btn.on_click(cx.listener(move |v, _, _, cx| {
                if let Some(b) = &mut v.board {
                    b.query.queue = kind;
                    b.update(cx);
                    cx.notify();
                }
            })));
        }

        // 多维筛选与分组控制条
        let repos = b.available_repos.clone();
        let years = b.available_years.clone();
        let cur_repo = b.query.repo.clone();
        let cur_year = b.query.year.clone();
        let cur_wt = b.query.worktree_activity;
        let cur_group = b.query.group_by;
        let owner_group = cx.weak_entity();
        let filter_row = h_flex()
            .w_full()
            .items_center()
            .justify_between()
            .gap_1()
            .px_2()
            .py_1()
            .border_b_1()
            .border_color(cx.theme().border.opacity(0.5))
            .child(
                Button::new("work-extra-filter")
                    .xsmall()
                    .when(extra_n > 0, |btn| btn.primary())
                    .when(extra_n == 0, |btn| btn.ghost())
                    .disabled(busy)
                    .icon(shell::icon("sliders-horizontal").size(px(12.)))
                    .label(if extra_n > 0 {
                        format!("筛选 ({extra_n})")
                    } else {
                        "筛选".into()
                    })
                    .dropdown_menu(move |mut menu, _, _| {
                        let o_clr = owner_filter.clone();
                        if extra_n > 0 {
                            menu = menu
                                .item(PopupMenuItem::new("清空全部附加筛选").on_click(
                                    move |_, _, cx| {
                                        let _ = o_clr.update(cx, |v, cx| {
                                            if let Some(b) = &mut v.board {
                                                b.query.clear_extra_filters();
                                                b.update(cx);
                                                cx.notify();
                                            }
                                        });
                                    },
                                ))
                                .separator();
                        }
                        menu = menu.label("工作树活跃度");
                        for wt_kind in [
                            WorktreeActivityFilter::Any,
                            WorktreeActivityFilter::HasActive,
                            WorktreeActivityFilter::DirtyOnly,
                            WorktreeActivityFilter::IdleCleanup,
                            WorktreeActivityFilter::NoWorktree,
                        ] {
                            let o = owner_filter.clone();
                            let mark = if cur_wt == wt_kind { "● " } else { "    " };
                            menu = menu.item(
                                PopupMenuItem::new(format!("{mark}{}", wt_kind.label())).on_click(
                                    move |_, _, cx| {
                                        let _ = o.update(cx, |v, cx| {
                                            if let Some(b) = &mut v.board {
                                                b.query.worktree_activity = wt_kind;
                                                b.update(cx);
                                                cx.notify();
                                            }
                                        });
                                    },
                                ),
                            );
                        }
                        if !repos.is_empty() {
                            menu = menu.separator().label("关联仓库");
                            let o_all = owner_filter.clone();
                            let all_mark = if cur_repo.is_none() { "● " } else { "    " };
                            menu = menu.item(
                                PopupMenuItem::new(format!("{all_mark}全部仓库")).on_click(
                                    move |_, _, cx| {
                                        let _ = o_all.update(cx, |v, cx| {
                                            if let Some(b) = &mut v.board {
                                                b.query.repo = None;
                                                b.update(cx);
                                                cx.notify();
                                            }
                                        });
                                    },
                                ),
                            );
                            for repo in &repos {
                                let o = owner_filter.clone();
                                let r_val = repo.clone();
                                let mark = if cur_repo.as_deref() == Some(repo.as_str()) {
                                    "● "
                                } else {
                                    "    "
                                };
                                menu = menu.item(
                                    PopupMenuItem::new(format!("{mark}{repo}")).on_click(
                                        move |_, _, cx| {
                                            let _ = o.update(cx, |v, cx| {
                                                if let Some(b) = &mut v.board {
                                                    b.query.repo = Some(r_val.clone());
                                                    b.update(cx);
                                                    cx.notify();
                                                }
                                            });
                                        },
                                    ),
                                );
                            }
                        }
                        if !years.is_empty() {
                            menu = menu.separator().label("年份");
                            let o_all = owner_filter.clone();
                            let all_mark = if cur_year.is_none() { "● " } else { "    " };
                            menu = menu.item(
                                PopupMenuItem::new(format!("{all_mark}全部年份")).on_click(
                                    move |_, _, cx| {
                                        let _ = o_all.update(cx, |v, cx| {
                                            if let Some(b) = &mut v.board {
                                                b.query.year = None;
                                                b.update(cx);
                                                cx.notify();
                                            }
                                        });
                                    },
                                ),
                            );
                            for y in &years {
                                let o = owner_filter.clone();
                                let y_val = y.clone();
                                let mark = if cur_year.as_deref() == Some(y.as_str()) {
                                    "● "
                                } else {
                                    "    "
                                };
                                menu =
                                    menu.item(PopupMenuItem::new(format!("{mark}{y}")).on_click(
                                        move |_, _, cx| {
                                            let _ = o.update(cx, |v, cx| {
                                                if let Some(b) = &mut v.board {
                                                    b.query.year = Some(y_val.clone());
                                                    b.update(cx);
                                                    cx.notify();
                                                }
                                            });
                                        },
                                    ));
                            }
                        }
                        menu.scrollable(true).max_h(px(360.))
                    }),
            )
            .when(!b.available_tags.is_empty(), |row| {
                let o_read = cx.weak_entity();
                let o_toggle = cx.weak_entity();
                let o_clear = cx.weak_entity();
                let o_mode = cx.weak_entity();
                row.child(shell::tag_filter_inline(
                    "work-tag-filter",
                    busy,
                    &b.available_tags,
                    &b.query.tags,
                    b.query.tag_match_all,
                    move |cx| {
                        o_read
                            .upgrade()
                            .and_then(|ent| {
                                ent.read(cx).board.as_ref().map(|b| {
                                    (
                                        b.available_tags.clone(),
                                        b.query.tags.clone(),
                                        b.query.tag_match_all,
                                    )
                                })
                            })
                            .unwrap_or_default()
                    },
                    move |key, _, cx| {
                        let _ = o_toggle.update(cx, |v, cx| {
                            if let Some(b) = &mut v.board {
                                if !b.query.tags.remove(&key) {
                                    b.query.tags.insert(key);
                                }
                                b.update(cx);
                                cx.notify();
                            }
                        });
                    },
                    move |_, cx| {
                        let _ = o_clear.update(cx, |v, cx| {
                            if let Some(b) = &mut v.board {
                                b.query.tags.clear();
                                b.update(cx);
                                cx.notify();
                            }
                        });
                    },
                    move |_, cx| {
                        let _ = o_mode.update(cx, |v, cx| {
                            if let Some(b) = &mut v.board {
                                b.query.tag_match_all = !b.query.tag_match_all;
                                b.update(cx);
                                cx.notify();
                            }
                        });
                    },
                    cx,
                ))
            })
            .child(
                Button::new("work-group-by")
                    .xsmall()
                    .ghost()
                    .disabled(busy)
                    .label(format!("{} ▾", cur_group.label()))
                    .dropdown_menu(move |mut menu, _, _| {
                        for grp in [
                            WorkGroupBy::DirectoryTree,
                            WorkGroupBy::Status,
                            WorkGroupBy::Repository,
                            WorkGroupBy::Flat,
                        ] {
                            let o = owner_group.clone();
                            let mark = if cur_group == grp { "● " } else { "    " };
                            menu = menu.item(
                                PopupMenuItem::new(format!("{mark}{}", grp.label())).on_click(
                                    move |_, _, cx| {
                                        let _ = o.update(cx, |v, cx| {
                                            if let Some(b) = &mut v.board {
                                                b.query.group_by = grp;
                                                b.folded_dirs.clear();
                                                b.rebuild_tree(cx);
                                                v.ui_state.work_group_by = match grp {
                                                    WorkGroupBy::Status => "status",
                                                    WorkGroupBy::Repository => "repository",
                                                    WorkGroupBy::Flat => "flat",
                                                    WorkGroupBy::DirectoryTree => "directory_tree",
                                                }
                                                .into();
                                                v.persist_ui_state(cx);
                                                cx.notify();
                                            }
                                        });
                                    },
                                ),
                            );
                        }
                        menu.scrollable(true).max_h(px(360.))
                    }),
            );

        let (_, wt_only_count) = b.entry_doc_and_wt_counts();
        let visible_reqs = b.visible_req_count();
        let req_counts = b.requirement_counts();
        let is_filtered = b.query.queue != WorkQueueFilter::All
            || b.query.extra_filter_count() > 0
            || !b.query.search.trim().is_empty();
        let heading = if is_filtered {
            format!("需求  {visible_reqs}/{}", req_counts.total_requirements)
        } else {
            format!("需求  {}", req_counts.total_requirements)
        };
        let batch_mode = b.batch_mode;
        let selected_count = b.selected_ids.len();
        let selectable_ids = b.selectable_entry_ids();
        let selectable_total = selectable_ids.len();
        let list_focus = b.list_focus.clone();
        let mut panel = shell::pane(cx)
            .track_focus(&list_focus)
            .child(
                shell::toolbar(cx)
                    .child(shell::title(heading))
                    .when(wt_only_count > 0, |bar| {
                        bar.child(shell::badge(
                            format!("+{wt_only_count} 待建档"),
                            shell::Tone::Neutral,
                            cx,
                        ))
                    })
                    .child(
                        Button::new("work-batch-toggle")
                            .xsmall()
                            .when(batch_mode, Button::primary)
                            .when(!batch_mode, Button::ghost)
                            .disabled(busy)
                            .label(if batch_mode { "退出批量" } else { "批量" })
                            .on_click(cx.listener(|v, _, _, cx| {
                                if let Some(b) = &mut v.board {
                                    b.batch_mode = !b.batch_mode;
                                    if !b.batch_mode {
                                        b.selected_ids.clear();
                                        b.last_selected_id = None;
                                    }
                                    cx.notify();
                                }
                            })),
                    )
                    .child(
                        shell::tool("work-board-toggle", "layout-grid", "切换 5 列状态看板")
                            .disabled(busy)
                            .on_click(cx.listener(|v, _, _, cx| {
                                if let Some(b) = &mut v.board {
                                    b.view_mode = match b.view_mode {
                                        WorkViewMode::Workbench => WorkViewMode::Board,
                                        WorkViewMode::Board => WorkViewMode::Workbench,
                                    };
                                    v.ui_state.work_view_mode = match b.view_mode {
                                        WorkViewMode::Board => "board",
                                        WorkViewMode::Workbench => "workbench",
                                    }
                                    .into();
                                    v.persist_ui_state(cx);
                                    cx.notify();
                                }
                            })),
                    )
                    .when(b.query.group_by != WorkGroupBy::Flat, |bar| {
                        bar.child(
                            shell::tool(
                                "work-fold-all",
                                if b.folded_dirs.is_empty() {
                                    "chevrons-down-up"
                                } else {
                                    "chevrons-up-down"
                                },
                                if b.folded_dirs.is_empty() {
                                    "折叠全部"
                                } else {
                                    "展开全部"
                                },
                            )
                            .disabled(busy)
                            .on_click(cx.listener(|v, _, _, cx| {
                                if let Some(b) = &mut v.board {
                                    if b.folded_dirs.is_empty() {
                                        b.folded_dirs = b.all_dir_keys();
                                    } else {
                                        b.folded_dirs.clear();
                                    }
                                    b.rebuild_tree(cx);
                                    cx.notify();
                                }
                            })),
                        )
                    })
                    .child(
                        shell::tool("refresh-work", "refresh-cw", "刷新需求与工作树实况   ⌘R")
                            .disabled(busy)
                            .on_click(cx.listener(|v, _, w, cx| v.read_work(false, w, cx))),
                    )
                    .child(
                        Button::new("new-work")
                            .xsmall()
                            .outline()
                            .disabled(busy)
                            .label("新建")
                            .on_click(cx.listener(|v, _, w, cx| {
                                if let Some(profile) = &v.session.profile {
                                    v.edit_proposal(Proposal::new(profile.workspace.key), w, cx)
                                }
                            })),
                    ),
            )
            .child(
                div().px_2().pt_2().pb_1p5().child(
                    Input::new(&b.search)
                        .small()
                        .prefix(shell::icon("search"))
                        .cleanable(true)
                        .disabled(busy),
                ),
            )
            .child(pills)
            .child(filter_row)
            .when(batch_mode, |p| {
                let all_ids = selectable_ids.clone();
                p.child(
                    h_flex()
                        .w_full()
                        .px_2()
                        .py_1()
                        .gap_1p5()
                        .items_center()
                        .bg(cx.theme().muted.opacity(0.32))
                        .border_b_1()
                        .border_color(cx.theme().border.opacity(0.55))
                        .child(
                            Button::new("work-batch-all")
                                .xsmall()
                                .outline()
                                .disabled(busy || selectable_total == 0)
                                .label(format!("全选筛选 ({selectable_total})"))
                                .on_click(cx.listener(move |v, _, _, cx| {
                                    if let Some(b) = &mut v.board {
                                        b.selected_ids.extend(all_ids.iter().cloned());
                                        cx.notify();
                                    }
                                })),
                        )
                        .child(
                            Button::new("work-batch-clear")
                                .xsmall()
                                .ghost()
                                .disabled(busy || selected_count == 0)
                                .label("清空")
                                .on_click(cx.listener(|v, _, _, cx| {
                                    if let Some(b) = &mut v.board {
                                        b.selected_ids.clear();
                                        b.last_selected_id = None;
                                        cx.notify();
                                    }
                                })),
                        )
                        .child(div().flex_1())
                        .child(
                            div()
                                .text_xs()
                                .text_color(cx.theme().muted_foreground)
                                .child(format!("已选 {selected_count} 项")),
                        ),
                )
            });

        if b.tree_rows.is_empty() {
            panel = panel.child(shell::empty(
                "inbox",
                "无匹配需求",
                "调整筛选条件、清空搜索或新建需求。",
                cx,
            ));
        } else {
            panel = panel.child(
                uniform_list(
                    "work-items",
                    b.tree_rows.len(),
                    cx.processor(move |view, range: std::ops::Range<usize>, w, cx| {
                        let Some(b) = &view.board else {
                            return Vec::new();
                        };
                        range
                            .filter_map(|i| {
                                let row_kind = b.tree_rows.get(i)?;
                                match row_kind {
                                    WorkTreeRow::Dir {
                                        key,
                                        name,
                                        depth,
                                        count,
                                        folded,
                                    } => {
                                        let dir_key = key.clone();
                                        let group_ids = if batch_mode {
                                            b.group_selectable_ids(&dir_key)
                                        } else {
                                            Vec::new()
                                        };
                                        let group_all_sel = !group_ids.is_empty()
                                            && group_ids
                                                .iter()
                                                .all(|id| b.selected_ids.contains(id));
                                        let indent = 8. + (*depth).min(12) as f32 * 14.;
                                        Some(
                                            shell::row(("work-dir", i), false, false, cx)
                                                .h(px(28.))
                                                .pl(px(indent))
                                                .pr_2()
                                                .gap_1p5()
                                                .text_size(crate::themes::type_scale(cx).compact)
                                                .text_color(cx.theme().muted_foreground)
                                                .child(
                                                    shell::icon(if *folded {
                                                        "chevron-right"
                                                    } else {
                                                        "chevron-down"
                                                    })
                                                    .size(px(12.))
                                                    .flex_shrink_0(),
                                                )
                                                .when(batch_mode && !group_ids.is_empty(), |row| {
                                                    let ids_toggle = group_ids.clone();
                                                    row.child(
                                                        Button::new(("work-dir-sel", i))
                                                            .xsmall()
                                                            .ghost()
                                                            .label(if group_all_sel {
                                                                "取消组"
                                                            } else {
                                                                "选组"
                                                            })
                                                            .on_click(cx.listener(
                                                                move |v, _, _, cx| {
                                                                    cx.stop_propagation();
                                                                    if let Some(b) = &mut v.board {
                                                                        if group_all_sel {
                                                                            for id in &ids_toggle {
                                                                                b.selected_ids
                                                                                    .remove(id);
                                                                            }
                                                                        } else {
                                                                            for id in &ids_toggle {
                                                                                b.selected_ids
                                                                                    .insert(
                                                                                        id.clone(),
                                                                                    );
                                                                            }
                                                                        }
                                                                        cx.notify();
                                                                    }
                                                                },
                                                            )),
                                                    )
                                                })
                                                .child(
                                                    div()
                                                        .flex_1()
                                                        .min_w_0()
                                                        .font_weight(FontWeight::MEDIUM)
                                                        .truncate()
                                                        .child(name.clone()),
                                                )
                                                .child(shell::count_badge(*count, cx))
                                                .when(!busy, |row| {
                                                    row.on_click(cx.listener(move |v, _, _, cx| {
                                                        if let Some(b) = &mut v.board {
                                                            if !b.folded_dirs.remove(&dir_key) {
                                                                b.folded_dirs
                                                                    .insert(dir_key.clone());
                                                            }
                                                            b.rebuild_tree(cx);
                                                            cx.notify();
                                                        }
                                                    }))
                                                })
                                                .into_any_element(),
                                        )
                                    }
                                    WorkTreeRow::Item { entry_idx, depth } => {
                                        let entry = b.entries.get(*entry_idx)?;
                                        let target = entry.focus.clone();
                                        let selected = b.active_focus().as_ref() == Some(&target);
                                        let indent = 8. + (*depth).min(12) as f32 * 14.;
                                        let tip = format!(
                                            "{} · {}\n状态：{}{}{}",
                                            entry.id,
                                            entry.title,
                                            entry.state_label,
                                            if entry.wt_count > 0 {
                                                format!("  ·  {} 棵工作树", entry.wt_count)
                                            } else {
                                                String::new()
                                            },
                                            if entry.tags.is_empty() {
                                                String::new()
                                            } else {
                                                format!("\n标签：{}", entry.tags.join("、"))
                                            },
                                        );
                                        let state_tone = if entry.is_blocked {
                                            shell::Tone::Danger
                                        } else {
                                            match entry.state_raw.as_str() {
                                                "done" => shell::Tone::Success,
                                                "review" | "draft" => shell::Tone::Warning,
                                                "active" | "in_progress" => shell::Tone::Primary,
                                                _ => shell::Tone::Neutral,
                                            }
                                        };
                                        let can_batch_select = matches!(
                                            entry.focus,
                                            ItemFocus::Saved(Focus::Page(_, _))
                                        );
                                        let is_checked =
                                            can_batch_select && b.selected_ids.contains(&entry.id);
                                        let batch_id = entry.id.clone();
                                        let mut row = shell::row(
                                            ("work", i),
                                            selected || is_checked,
                                            selected
                                                && (b.list_focus.is_focused(w)
                                                    || view.focus.is_focused(w)),
                                            cx,
                                        )
                                        .h(px(30.))
                                        .pl(px(indent))
                                        .pr_2()
                                        .gap_1p5()
                                        .when(batch_mode, |r| {
                                            r.child(
                                                div()
                                                    .w(px(14.))
                                                    .h(px(14.))
                                                    .flex_shrink_0()
                                                    .flex()
                                                    .items_center()
                                                    .justify_center()
                                                    .rounded(px(3.))
                                                    .border_1()
                                                    .border_color(if is_checked {
                                                        cx.theme().primary
                                                    } else if can_batch_select {
                                                        cx.theme().border
                                                    } else {
                                                        cx.theme().border.opacity(0.35)
                                                    })
                                                    .when(is_checked, |c| {
                                                        c.bg(cx.theme().primary).child(
                                                            shell::icon("check")
                                                                .size(px(10.))
                                                                .text_color(
                                                                    cx.theme().primary_foreground,
                                                                ),
                                                        )
                                                    }),
                                            )
                                        })
                                        .child(shell::text(("work-title", i), entry.title.clone()));
                                        if entry.has_pending_draft {
                                            row = row.child(shell::badge(
                                                "草案",
                                                shell::Tone::Warning,
                                                cx,
                                            ));
                                        } else if entry.drift_count > 0 && entry.is_blocked {
                                            row = row.child(shell::badge(
                                                "漂移",
                                                shell::Tone::Danger,
                                                cx,
                                            ));
                                        } else if entry.is_blocked {
                                            row = row.child(shell::badge(
                                                "受阻",
                                                shell::Tone::Danger,
                                                cx,
                                            ));
                                        } else if entry.idle_wt_count > 0 {
                                            row = row.child(shell::badge(
                                                "闲置",
                                                shell::Tone::Warning,
                                                cx,
                                            ));
                                        } else if entry.wt_count > 0 {
                                            row = row.child(shell::badge(
                                                format!("{}树", entry.wt_count),
                                                shell::Tone::Primary,
                                                cx,
                                            ));
                                        }
                                        let display_state = if entry.bucket() == WorkBucket::Ready
                                            && entry.state_raw == "new"
                                        {
                                            "已立项".to_owned()
                                        } else {
                                            entry.state_label.clone()
                                        };
                                        row = row
                                            .child(shell::badge(display_state, state_tone, cx))
                                            .tooltip(move |w, cx| {
                                                Tooltip::new(tip.clone()).build(w, cx)
                                            })
                                            .when(busy, |row| row.cursor_default().opacity(0.7))
                                            .when(!busy, |row| {
                                                row.on_click(cx.listener(
                                                    move |v, ev: &ClickEvent, w, cx| {
                                                        if batch_mode {
                                                            if can_batch_select
                                                                && let Some(b) = &mut v.board
                                                            {
                                                                b.toggle_batch_selection(
                                                                    &batch_id,
                                                                    ev.modifiers().shift,
                                                                );
                                                                cx.notify();
                                                            }
                                                            return;
                                                        }
                                                        if let Some(b) = &v.board {
                                                            w.focus(&b.list_focus, cx);
                                                        }
                                                        v.pick_work(target.clone(), w, cx)
                                                    },
                                                ))
                                            });
                                        Some(row.into_any_element())
                                    }
                                }
                            })
                            .collect()
                    }),
                )
                .track_scroll(&b.scroll)
                .mx_1()
                .min_h_0()
                .flex_1(),
            );
        }

        panel
            .when(batch_mode && selected_count > 0, |p| {
                p.child(
                    h_flex()
                        .w_full()
                        .flex_wrap()
                        .px_2()
                        .py_1p5()
                        .gap_1()
                        .items_center()
                        .bg(cx.theme().primary.opacity(0.08))
                        .border_t_1()
                        .border_color(cx.theme().primary.opacity(0.28))
                        .child(
                            div()
                                .text_xs()
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(cx.theme().foreground)
                                .child(format!("批量设 {selected_count} 项：")),
                        )
                        .child(
                            Button::new("work-batch-new")
                                .xsmall()
                                .outline()
                                .disabled(busy)
                                .label("新建")
                                .on_click(cx.listener(|v, _, w, cx| {
                                    v.batch_set_work_state("new", w, cx);
                                })),
                        )
                        .child(
                            Button::new("work-batch-active")
                                .xsmall()
                                .outline()
                                .disabled(busy)
                                .label("进行中")
                                .on_click(cx.listener(|v, _, w, cx| {
                                    v.batch_set_work_state("active", w, cx);
                                })),
                        )
                        .child(
                            Button::new("work-batch-review")
                                .xsmall()
                                .outline()
                                .disabled(busy)
                                .label("验收中")
                                .on_click(cx.listener(|v, _, w, cx| {
                                    v.batch_set_work_state("review", w, cx);
                                })),
                        )
                        .child(
                            Button::new("work-batch-done")
                                .xsmall()
                                .primary()
                                .disabled(busy)
                                .label("已完成")
                                .on_click(cx.listener(|v, _, w, cx| {
                                    v.batch_set_work_state("done", w, cx);
                                })),
                        ),
                )
            })
            .child(
                shell::footer_bar(cx)
                    .child(
                        Button::new("policy")
                            .small()
                            .ghost()
                            .disabled(busy)
                            .label("配置预览")
                            .on_click(
                                cx.listener(|v, _, w, cx| v.load_policy(Source::Active, w, cx)),
                            ),
                    )
                    .child(div().flex_1())
                    .child(
                        Button::new("rescan")
                            .small()
                            .ghost()
                            .disabled(busy)
                            .label("核对登记")
                            .on_click(cx.listener(|v, _, w, cx| {
                                if let Some(p) = &v.session.profile {
                                    v.scan(p.workspace.root.path.clone(), w, cx)
                                }
                            })),
                    ),
            )
    }
}
