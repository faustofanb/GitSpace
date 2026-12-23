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
            .items_center()
            .gap(px(3.))
            .px_2()
            .pb_1p5()
            .overflow_x_scroll()
            .border_b_1()
            .border_color(cx.theme().border.opacity(0.65));
        for (id, kind) in [
            ("q-all", WorkQueueFilter::All),
            ("q-triage", WorkQueueFilter::Triage),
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
                        menu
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
                                                cx.notify();
                                            }
                                        });
                                    },
                                ),
                            );
                        }
                        menu
                    }),
            );

        let list_focus = b.list_focus.clone();
        let mut panel = shell::pane(cx)
            .track_focus(&list_focus)
            .child(
                shell::toolbar(cx)
                    .child(shell::title(format!("需求  {}", b.entries.len())))
                    .child(
                        shell::tool("work-board-toggle", "layout-grid", "切换 4 列状态看板")
                            .disabled(busy)
                            .on_click(cx.listener(|v, _, _, cx| {
                                if let Some(b) = &mut v.board {
                                    b.view_mode = match b.view_mode {
                                        WorkViewMode::Workbench => WorkViewMode::Board,
                                        WorkViewMode::Board => WorkViewMode::Workbench,
                                    };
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
            .child(filter_row);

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
                                        let mut row = shell::row(
                                            ("work", i),
                                            selected,
                                            selected
                                                && (b.list_focus.is_focused(w)
                                                    || view.focus.is_focused(w)),
                                            cx,
                                        )
                                        .h(px(30.))
                                        .pl(px(indent))
                                        .pr_2()
                                        .gap_1p5()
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
                                        row = row
                                            .child(shell::badge(
                                                entry.state_label.clone(),
                                                state_tone,
                                                cx,
                                            ))
                                            .tooltip(move |w, cx| {
                                                Tooltip::new(tip.clone()).build(w, cx)
                                            })
                                            .when(busy, |row| row.cursor_default().opacity(0.7))
                                            .when(!busy, |row| {
                                                row.on_click(cx.listener(move |v, _, w, cx| {
                                                    if let Some(b) = &v.board {
                                                        w.focus(&b.list_focus, cx);
                                                    }
                                                    v.pick_work(target.clone(), w, cx)
                                                }))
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

        panel.child(
            shell::footer_bar(cx)
                .child(
                    Button::new("policy")
                        .small()
                        .ghost()
                        .disabled(busy)
                        .label("配置预览")
                        .on_click(cx.listener(|v, _, w, cx| v.load_policy(Source::Active, w, cx))),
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
