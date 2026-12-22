//! 需求首页的可滚动列表、分工输入与就地复核。所有主操作均有可执行命令。

use super::*;
use gpui_kit::component::{
    checkbox::Checkbox,
    input::{Input, Textarea},
    tooltip::Tooltip,
};

/// 单行或多行输入统一使用紧凑标签。
fn field(label: &'static str, control: impl IntoElement, cx: &App) -> Div {
    v_flex()
        .flex_shrink_0()
        .gap_1()
        .child(
            div()
                .text_xs()
                .text_color(cx.theme().muted_foreground)
                .child(label),
        )
        .child(control)
}

impl WorkspacePreview {
    /// 只构造可见行，详情伸缩时复用滚动位置。
    fn work_list(&self, b: &Board, cx: &Context<Self>) -> Div {
        let busy = self.busy() || self.editing_work();
        let mut status_group = h_flex().flex_shrink_0().items_center().gap(px(3.));
        for (id, label, kind) in [
            ("all-work", "全部", Filter::All),
            ("pending", "进行中", Filter::Pending),
            ("drafts", "草稿", Filter::Drafts),
            ("done", "完成", Filter::Closed),
        ] {
            let mut btn = Button::new(id)
                .xsmall()
                .rounded(px(12.))
                .label(label)
                .disabled(busy);
            btn = if b.filter == kind {
                btn.primary()
            } else {
                btn.outline()
            };
            status_group = status_group.child(btn.on_click(cx.listener(move |v, _, _, cx| {
                if let Some(b) = &mut v.board {
                    b.filter = kind;
                    b.update(cx);
                    cx.notify()
                }
            })));
        }
        let mut pills = h_flex()
            .w_full()
            .items_center()
            .gap(px(4.))
            .px_2()
            .pb_1p5()
            .border_b_1()
            .border_color(cx.theme().border.opacity(0.7))
            .child(status_group);
        if !b.available_tags.is_empty() {
            let owner_read = cx.weak_entity();
            let owner_toggle = cx.weak_entity();
            let owner_clear = cx.weak_entity();
            let owner_mode = cx.weak_entity();
            pills = pills.child(
                h_flex()
                    .flex_1()
                    .min_w_0()
                    .justify_end()
                    .child(shell::tag_filter_inline(
                        "work-tag-filter",
                        busy,
                        &b.available_tags,
                        &b.tag_filters,
                        b.tag_match_all,
                        move |cx| {
                            owner_read
                                .upgrade()
                                .and_then(|ent| {
                                    ent.read(cx).board.as_ref().map(|b| {
                                        (
                                            b.available_tags.clone(),
                                            b.tag_filters.clone(),
                                            b.tag_match_all,
                                        )
                                    })
                                })
                                .unwrap_or_default()
                        },
                        move |key, _, cx| {
                            let _ = owner_toggle.update(cx, |v, cx| {
                                if let Some(b) = &mut v.board {
                                    if !b.tag_filters.remove(&key) {
                                        b.tag_filters.insert(key);
                                    }
                                    b.update(cx);
                                    cx.notify();
                                }
                            });
                        },
                        move |_, cx| {
                            let _ = owner_clear.update(cx, |v, cx| {
                                if let Some(b) = &mut v.board {
                                    b.tag_filters.clear();
                                    b.update(cx);
                                    cx.notify();
                                }
                            });
                        },
                        move |_, cx| {
                            let _ = owner_mode.update(cx, |v, cx| {
                                if let Some(b) = &mut v.board {
                                    b.tag_match_all = !b.tag_match_all;
                                    b.update(cx);
                                    cx.notify();
                                }
                            });
                        },
                        cx,
                    )),
            );
        }
        let list_focus = b.list_focus.clone();
        let mut panel = shell::pane(cx)
            .track_focus(&list_focus)
            .child(
                shell::toolbar(cx)
                    .child(shell::title(format!("需求  {}", b.entries.len())))
                    .child(
                        shell::tool(
                            "work-tree-toggle",
                            if b.tree_mode { "list-tree" } else { "list" },
                            if b.tree_mode {
                                "切换为平铺列表"
                            } else {
                                "切换为目录树"
                            },
                        )
                        .disabled(busy)
                        .on_click(cx.listener(|v, _, _, cx| {
                            if let Some(b) = &mut v.board {
                                b.tree_mode = !b.tree_mode;
                                b.rebuild_tree(cx);
                                cx.notify();
                            }
                        })),
                    )
                    .when(b.tree_mode, |bar| {
                        bar.child(
                            shell::tool(
                                "work-fold-all",
                                if b.folded_dirs.is_empty() {
                                    "chevrons-down-up"
                                } else {
                                    "chevrons-up-down"
                                },
                                if b.folded_dirs.is_empty() {
                                    "折叠全部目录"
                                } else {
                                    "展开全部目录"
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
                        shell::tool("refresh-work", "refresh-cw", "从磁盘核对本区主记录   ⌘R")
                            .disabled(busy)
                            .on_click(cx.listener(|v, _, w, cx| v.read_work(false, w, cx))),
                    )
                    .child(
                        Button::new("new-work")
                            .small()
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
                div().p_2().child(
                    Input::new(&b.search)
                        .small()
                        .prefix(shell::icon("search"))
                        .cleanable(true)
                        .disabled(busy),
                ),
            )
            .child(pills);
        if b.tree_rows.is_empty() {
            panel = panel.child(shell::empty(
                "inbox",
                "无匹配项",
                "检查筛选条件或新建需求。",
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
                                                    shell::icon(if *folded {
                                                        "folder"
                                                    } else {
                                                        "folder-open"
                                                    })
                                                    .size(px(14.))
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
                                        let tags_line = if entry.tags.is_empty() {
                                            String::new()
                                        } else {
                                            format!("\n标签：{}", entry.tags.join("、"))
                                        };
                                        let tip = match &entry.rel_path {
                                            Some(rel) => format!(
                                                "{} · {}{tags_line}\n{}",
                                                entry.id,
                                                entry.title,
                                                rel.display()
                                            ),
                                            None => {
                                                format!("{} · {}{tags_line}", entry.id, entry.title)
                                            }
                                        };
                                        Some(
                                            shell::row(
                                                ("work", *entry_idx),
                                                selected,
                                                selected
                                                    && (b.list_focus.is_focused(w)
                                                        || view.focus.is_focused(w)),
                                                cx,
                                            )
                                            .h(px(28.))
                                            .pl(px(indent))
                                            .pr_2()
                                            .gap_1p5()
                                            .child(shell::text(
                                                ("work-title", *entry_idx),
                                                entry.title.clone(),
                                            ))
                                            .children(entry.tags.iter().take(2).map(|tag| {
                                                div()
                                                    .flex_shrink_0()
                                                    .max_w(px(68.))
                                                    .truncate()
                                                    .px_1()
                                                    .h((crate::themes::type_scale(cx).micro + px(6.)).max(px(16.)))
                                                    .line_height((crate::themes::type_scale(cx).micro + px(6.)).max(px(16.)))
                                                    .rounded(px(4.))
                                                    .bg(cx.theme().primary.opacity(0.11))
                                                    .text_size(crate::themes::type_scale(cx).micro)
                                                    .text_color(cx.theme().primary)
                                                    .child(tag.clone())
                                            }))
                                            .child({
                                                let tone = match entry.state {
                                                    "待核实" => shell::Tone::Danger,
                                                    "完成" => shell::Tone::Success,
                                                    "草稿" | "验收中" => shell::Tone::Warning,
                                                    "进行中" => shell::Tone::Primary,
                                                    _ => shell::Tone::Neutral,
                                                };
                                                shell::badge(entry.state, tone, cx)
                                            })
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
                                            })
                                            .into_any_element(),
                                        )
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

    /// 原始诉求、分工与调查结果互不混用。仓外事项只进入正文。
    fn work_editor(&self, form: &Form, cx: &Context<Self>) -> Div {
        let busy = self.busy();
        let draft = &form.draft;
        let close = draft.action == Action::Conclude;
        let mut body = v_flex()
            .id("work-input")
            .min_h_0()
            .flex_1()
            .overflow_y_scroll()
            .p_3()
            .gap_3();
        if close {
            body = body
                .child(shell::title(draft.title.clone()))
                .child(field(
                    "调查结论",
                    Textarea::new(&form.body).h(px(130.)).disabled(busy),
                    cx,
                ))
                .child(field(
                    "证据",
                    Input::new(&form.evidence).small().disabled(busy),
                    cx,
                ))
                .child(field(
                    "未验证项",
                    Input::new(&form.remaining).small().disabled(busy),
                    cx,
                ));
        } else {
            let mut modes = h_flex().gap_2().flex_shrink_0();
            for (id, kind) in [
                ("dev", Workflow::Development),
                ("investigation", Workflow::Investigation),
            ] {
                modes = modes.child(
                    shell::pill(id, kind.label().into(), draft.workflow == kind)
                        .disabled(busy)
                        .on_click(cx.listener(move |v, _, _, cx| {
                            if let Some(form) = v.board.as_mut().and_then(|b| b.form.as_mut()) {
                                form.draft.workflow = kind;
                                cx.notify()
                            }
                        })),
                );
            }
            body = body.child(modes);
            if draft.action == Action::Create {
                body = body
                    .child(
                        h_flex()
                            .gap_2()
                            .flex_shrink_0()
                            .child(
                                field("需求编号", Input::new(&form.id).small().disabled(busy), cx)
                                    .w(px(164.)),
                            )
                            .child(
                                field("标题", Input::new(&form.title).small().disabled(busy), cx)
                                    .flex_1()
                                    .min_w_0(),
                            ),
                    )
                    .child(field(
                        "简短概述 · 用于目录、工作树与分支 {slug}，留空按标题推导",
                        Input::new(&form.slug).small().disabled(busy),
                        cx,
                    ))
                    .child({
                        let mut tag_field = field(
                            "业务标签 · 逗号分隔（方便后续搜索与同业务需求关联）",
                            Input::new(&form.tags)
                                .small()
                                .cleanable(true)
                                .disabled(busy),
                            cx,
                        );
                        let existing_tags: Vec<(String, usize)> = self
                            .board
                            .as_ref()
                            .map(|b| b.available_tags().iter().take(12).cloned().collect())
                            .unwrap_or_default();
                        if !existing_tags.is_empty() {
                            let cur_val = form.tags.read(cx).value().to_string();
                            let mut chips = h_flex().flex_wrap().gap_1().pt_1();
                            for (ti, (tag, count)) in existing_tags.into_iter().enumerate() {
                                let active = cur_val
                                    .split([',', '，', ';', '；'])
                                    .any(|p| p.trim().eq_ignore_ascii_case(&tag));
                                let inp = form.tags.clone();
                                let t_toggle = tag.clone();
                                chips = chips.child(
                                    shell::pill(
                                        SharedString::from(format!("form-tag-chip-{ti}")),
                                        format!("{tag} {count}"),
                                        active,
                                    )
                                    .disabled(busy)
                                    .on_click(
                                        move |_, w, cx| {
                                            inp.update(cx, |state, cx| {
                                                let mut list =
                                                    gitspace_domain::documents::normalize_tags(
                                                        state
                                                            .value()
                                                            .split([',', '，', ';', '；'])
                                                            .map(str::to_owned),
                                                    );
                                                if let Some(pos) = list
                                                    .iter()
                                                    .position(|x| x.eq_ignore_ascii_case(&t_toggle))
                                                {
                                                    list.remove(pos);
                                                } else {
                                                    list.push(t_toggle.clone());
                                                }
                                                state.set_value(list.join(", "), w, cx);
                                            });
                                        },
                                    ),
                                );
                            }
                            tag_field = tag_field.child(chips);
                        }
                        tag_field
                    })
                    .child(field(
                        "原始诉求 · 可用 Markdown，标题由上方生成",
                        Textarea::new(&form.body).h(px(114.)).disabled(busy),
                        cx,
                    ));
            } else {
                body = body.child(shell::title(format!("采用原文   ·   {}", draft.title)));
            }
            body = body.child(
                div()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child(if draft.workflow == Workflow::Development {
                        "勾选研发仓并填写各仓分工"
                    } else {
                        "调查范围可选 · 不创建工作树"
                    }),
            );
            for (i, row) in form.rows.iter().enumerate() {
                let stale = row
                    .current
                    .as_ref()
                    .is_none_or(|item| item.checkout != row.chosen.checkout);
                if row.current.is_none() && !row.checked {
                    continue;
                }
                let mut line = v_flex().gap_1().flex_shrink_0().child(
                    h_flex()
                        .gap_2()
                        .h(px(28.))
                        .child(
                            Checkbox::new(("task", i))
                                .small()
                                .checked(row.checked)
                                .accessibility_label(format!("选仓 {}", row.name))
                                .disabled(busy)
                                .on_change(cx.listener(move |v, on: &bool, _, cx| {
                                    if let Some(r) = v
                                        .board
                                        .as_mut()
                                        .and_then(|b| b.form.as_mut())
                                        .and_then(|f| f.rows.get_mut(i))
                                    {
                                        r.checked = *on;
                                        if *on && let Some(current) = &r.current {
                                            r.chosen = current.clone()
                                        }
                                        cx.notify();
                                    }
                                })),
                        )
                        .child(shell::text(("task-name", i), row.name.clone()))
                        .when(stale, |bar| {
                            bar.child(div().text_xs().text_color(cx.theme().danger).child(
                                if row.current.is_none() {
                                    "已移出登记，请取消勾选"
                                } else {
                                    "仓身份变化，须明确重新勾选"
                                },
                            ))
                        }),
                );
                if row.checked {
                    line = line
                        .child(Input::new(&row.item).small().disabled(busy))
                        .child(Input::new(&row.overrides).small().disabled(busy));
                }
                body = body.child(line);
            }
        }
        shell::pane(cx)
            .child(
                shell::toolbar(cx)
                    .child(shell::title(if close {
                        "调查结案"
                    } else {
                        "需求立项"
                    }))
                    .child(
                        Button::new("discard-work")
                            .small()
                            .ghost()
                            .disabled(busy)
                            .label("放弃草稿")
                            .on_click(cx.listener(|v, _, w, cx| v.discard_work(w, cx))),
                    )
                    .child(
                        Button::new("save-work")
                            .small()
                            .outline()
                            .disabled(busy)
                            .label("暂存并返回")
                            .on_click(cx.listener(|v, _, w, cx| v.save_work_draft(false, w, cx))),
                    )
                    .child(
                        Button::new("review-work")
                            .small()
                            .primary()
                            .disabled(busy)
                            .label("核对计划")
                            .on_click(cx.listener(|v, _, w, cx| v.review_work(w, cx))),
                    ),
            )
            .child(body)
    }

    /// 渲染需求关联的活跃工作树列表卡片，提供 Git、运维与终端一键直达入口。
    fn render_linked_worktrees(&self, links: &[WorktreeLink], cx: &Context<Self>) -> Div {
        let busy = self.busy();
        let mut card = v_flex()
            .flex_shrink_0()
            .overflow_hidden()
            .rounded(px(8.))
            .border_1()
            .border_color(cx.theme().border)
            .bg(shell::elevated_bg(cx))
            .child(shell::section_header("关联工作树", Some(links.len()), cx));
        for (idx, wt) in links.iter().enumerate() {
            let co_git = wt.checkout.clone();
            let repo_ops = wt.repo.clone();
            let path_ops = wt.path.clone();
            let path_term = wt.path.clone();
            let repo_term = wt.repo.clone();
            let br_term = wt.branch.clone();
            card = card.child(
                h_flex()
                    .w_full()
                    .px_3()
                    .py_2()
                    .gap_2()
                    .items_center()
                    .when(idx > 0, |r| {
                        r.border_t_1().border_color(cx.theme().border.opacity(0.6))
                    })
                    .child(shell::badge(wt.repo.clone(), shell::Tone::Primary, cx))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_xs()
                            .font_family(cx.theme().mono_font_family.clone())
                            .child(wt.branch.clone()),
                    )
                    .child(
                        Button::new(("wt-to-git", idx))
                            .xsmall()
                            .outline()
                            .disabled(busy)
                            .icon(shell::icon("git-branch").size(px(12.)))
                            .label("Git")
                            .tooltip("在 Git 视图打开该工作树")
                            .on_click(cx.listener(move |v, _, w, cx| {
                                let q = v.query_for_checkout(co_git.clone());
                                v.open_git(q, w, cx)
                            })),
                    )
                    .child(
                        Button::new(("wt-to-ops", idx))
                            .xsmall()
                            .outline()
                            .disabled(busy)
                            .icon(shell::icon("cpu").size(px(12.)))
                            .label("运维")
                            .tooltip("在运维视图切换至该仓库与工作树执行命令")
                            .on_click(cx.listener(move |v, _, w, cx| {
                                v.open_ops_for_checkout(repo_ops.clone(), path_ops.clone(), w, cx)
                            })),
                    )
                    .child(
                        Button::new(("wt-to-term", idx))
                            .xsmall()
                            .ghost()
                            .icon(shell::icon("square-terminal").size(px(12.)))
                            .label("终端")
                            .tooltip("在外部默认终端打开该工作树目录")
                            .on_click(cx.listener(move |v, _, _, cx| {
                                v.open_path_in_external(
                                    path_term.clone(),
                                    &repo_term,
                                    Some(&br_term),
                                    None,
                                    true,
                                    cx,
                                )
                            })),
                    ),
            );
        }
        card
    }

    /// 渲染本地模板开发环境工作树卡片（无强关联需求工作树时也可一键启停、开终端或查看 Git）。
    fn render_template_worktrees_card(&self, links: &[WorktreeLink], cx: &Context<Self>) -> Div {
        let busy = self.busy();
        let mut card = v_flex()
            .w_full()
            .flex_shrink_0()
            .overflow_hidden()
            .rounded(px(8.))
            .border_1()
            .border_color(cx.theme().border)
            .bg(shell::elevated_bg(cx))
            .child(shell::section_header(
                "本地模板开发环境",
                Some(links.len()),
                cx,
            ));
        for (idx, wt) in links.iter().enumerate() {
            let co_git = wt.checkout.clone();
            let co_term = wt.checkout.clone();
            let repo_ops = wt.repo.clone();
            let path_ops = wt.path.clone();
            let path_term = wt.path.clone();
            let br_tip = wt.branch.clone();
            card = card.child(
                v_flex()
                    .w_full()
                    .px_2p5()
                    .py_2()
                    .gap_1p5()
                    .when(idx > 0, |r| {
                        r.border_t_1().border_color(cx.theme().border.opacity(0.6))
                    })
                    .child(
                        h_flex()
                            .w_full()
                            .gap_1p5()
                            .items_center()
                            .child(shell::badge("模板", shell::Tone::Primary, cx))
                            .child(shell::badge(wt.repo.clone(), shell::Tone::Neutral, cx))
                            .child(
                                div()
                                    .id(("tpl-wt-br", idx))
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .text_xs()
                                    .font_family(cx.theme().mono_font_family.clone())
                                    .tooltip(move |w, cx| Tooltip::new(br_tip.clone()).build(w, cx))
                                    .child(wt.branch.clone()),
                            ),
                    )
                    .child(
                        h_flex()
                            .w_full()
                            .gap_1()
                            .items_center()
                            .child(
                                Button::new(("tpl-wt-ops", idx))
                                    .xsmall()
                                    .outline()
                                    .disabled(busy)
                                    .icon(shell::icon("play").size(px(12.)))
                                    .label("运维启动")
                                    .tooltip("在运维视图切换至该模板工作树执行命令")
                                    .on_click(cx.listener(move |v, _, w, cx| {
                                        v.open_ops_for_checkout(
                                            repo_ops.clone(),
                                            path_ops.clone(),
                                            w,
                                            cx,
                                        )
                                    })),
                            )
                            .child(
                                Button::new(("tpl-wt-term", idx))
                                    .xsmall()
                                    .ghost()
                                    .icon(shell::icon("square-terminal").size(px(12.)))
                                    .label("终端")
                                    .tooltip("在内置终端打开该模板工作树")
                                    .on_click(cx.listener(move |v, _, w, cx| {
                                        let id = v.start_terminal_session(
                                            co_term.clone(),
                                            path_term.clone(),
                                            w,
                                            cx,
                                        );
                                        v.focus_bg_run(id, w, cx);
                                    })),
                            )
                            .child(
                                Button::new(("tpl-wt-git", idx))
                                    .xsmall()
                                    .ghost()
                                    .disabled(busy)
                                    .icon(shell::icon("git-branch").size(px(12.)))
                                    .label("Git")
                                    .tooltip("在 Git 视图打开该模板工作树")
                                    .on_click(cx.listener(move |v, _, w, cx| {
                                        let q = v.query_for_checkout(co_git.clone());
                                        v.open_git(q, w, cx)
                                    })),
                            ),
                    ),
            );
        }
        card
    }

    /// 渲染基于共享业务标签自动推荐的同业务关联需求（最多 6 条，按重合数降序）。
    fn render_tag_related_reqs(&self, b: &Board, page: &Page, cx: &Context<Self>) -> Option<Div> {
        if page.document.tags.is_empty() {
            return None;
        }
        let my_tags: BTreeSet<String> = page
            .document
            .tags
            .iter()
            .map(|t| t.to_lowercase())
            .collect();
        let mut hits: Vec<(usize, String, String, Vec<String>, u64)> = Vec::new();
        for other in b.library().pages.values() {
            if other.document.kind != Kind::Requirement
                || other.document.key.id == page.document.key.id
            {
                continue;
            }
            let shared: Vec<String> = other
                .document
                .tags
                .iter()
                .filter(|t| my_tags.contains(&t.to_lowercase()))
                .cloned()
                .collect();
            if !shared.is_empty() {
                hits.push((
                    shared.len(),
                    other.document.key.id.clone(),
                    other.document.title.clone(),
                    shared,
                    other.document.round.unwrap_or_default(),
                ));
            }
        }
        if hits.is_empty() {
            return None;
        }
        hits.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| b.1.cmp(&a.1)));
        let mut box_el = v_flex()
            .w_full()
            .gap_1()
            .pt_1p5()
            .border_t_1()
            .border_color(cx.theme().border.opacity(0.55))
            .child(
                div()
                    .text_xs()
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(cx.theme().muted_foreground)
                    .child(format!("同标签业务关联 ({})", hits.len())),
            );
        for (idx, (_, oid, otitle, shared, round)) in hits.into_iter().take(6).enumerate() {
            let focus = Focus::Page(oid.clone(), round);
            box_el = box_el.child(
                shell::row(("tag-rel-req", idx), false, false, cx)
                    .gap_1p5()
                    .child(shell::badge(shared.join("·"), shell::Tone::Primary, cx))
                    .child(shell::text(
                        ("tag-rel-title", idx),
                        format!("{oid} · {otitle}"),
                    ))
                    .on_click(cx.listener(move |v, _, w, cx| {
                        if let Some(b) = &mut v.board {
                            b.filter = Filter::All;
                            b.tag_filters.clear();
                            b.search.update(cx, |s, cx| s.set_value("", w, cx));
                        }
                        v.pick_work(ItemFocus::Saved(focus.clone()), w, cx);
                    })),
            );
        }
        Some(box_el)
    }

    /// 渲染侧栏紧凑版「关联工作树」卡片（两行布局，避免在 300px 侧栏内挤压按钮）。
    fn render_linked_worktrees_sidebar(&self, links: &[WorktreeLink], cx: &Context<Self>) -> Div {
        let busy = self.busy();
        let mut card = v_flex()
            .w_full()
            .flex_shrink_0()
            .overflow_hidden()
            .rounded(px(8.))
            .border_1()
            .border_color(cx.theme().border)
            .bg(shell::elevated_bg(cx))
            .child(shell::section_header("关联工作树", Some(links.len()), cx));
        for (idx, wt) in links.iter().enumerate() {
            let co_git = wt.checkout.clone();
            let repo_ops = wt.repo.clone();
            let path_ops = wt.path.clone();
            let path_term = wt.path.clone();
            let repo_term = wt.repo.clone();
            let br_term = wt.branch.clone();
            let br_tip = wt.branch.clone();
            card = card.child(
                v_flex()
                    .w_full()
                    .px_2p5()
                    .py_2()
                    .gap_1p5()
                    .when(idx > 0, |r| {
                        r.border_t_1().border_color(cx.theme().border.opacity(0.6))
                    })
                    .child(
                        h_flex()
                            .w_full()
                            .gap_1p5()
                            .items_center()
                            .child(shell::badge(wt.repo.clone(), shell::Tone::Primary, cx))
                            .child(
                                div()
                                    .id(("wt-side-br", idx))
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .text_xs()
                                    .font_family(cx.theme().mono_font_family.clone())
                                    .tooltip(move |w, cx| {
                                        gpui_kit::component::tooltip::Tooltip::new(br_tip.clone())
                                            .build(w, cx)
                                    })
                                    .child(wt.branch.clone()),
                            ),
                    )
                    .child(
                        h_flex()
                            .w_full()
                            .gap_1()
                            .items_center()
                            .child(
                                Button::new(("wt-side-git", idx))
                                    .xsmall()
                                    .outline()
                                    .disabled(busy)
                                    .icon(shell::icon("git-branch").size(px(12.)))
                                    .label("Git")
                                    .tooltip("在 Git 视图打开该工作树")
                                    .on_click(cx.listener(move |v, _, w, cx| {
                                        let q = v.query_for_checkout(co_git.clone());
                                        v.open_git(q, w, cx)
                                    })),
                            )
                            .child(
                                Button::new(("wt-side-ops", idx))
                                    .xsmall()
                                    .outline()
                                    .disabled(busy)
                                    .icon(shell::icon("cpu").size(px(12.)))
                                    .label("运维")
                                    .tooltip("在运维视图切换至该仓库与工作树执行命令")
                                    .on_click(cx.listener(move |v, _, w, cx| {
                                        v.open_ops_for_checkout(
                                            repo_ops.clone(),
                                            path_ops.clone(),
                                            w,
                                            cx,
                                        )
                                    })),
                            )
                            .child(
                                Button::new(("wt-side-term", idx))
                                    .xsmall()
                                    .ghost()
                                    .icon(shell::icon("square-terminal").size(px(12.)))
                                    .label("终端")
                                    .tooltip("在外部默认终端打开该工作树目录")
                                    .on_click(cx.listener(move |v, _, _, cx| {
                                        v.open_path_in_external(
                                            path_term.clone(),
                                            &repo_term,
                                            Some(&br_term),
                                            None,
                                            true,
                                            cx,
                                        )
                                    })),
                            ),
                    ),
            );
        }
        card
    }

    /// 渲染「会话目录文档」卡片（右侧栏使用紧凑铺满宽度，窄屏回退到正文上方）。
    fn render_session_docs_card(
        &self,
        b: &Board,
        page: &Page,
        compact_sidebar: bool,
        cx: &Context<Self>,
    ) -> Option<Div> {
        let doc = &page.document;
        let req_dir = page.path.parent().map(Path::to_path_buf)?;
        let session_docs = b.library().requirement_docs(&doc.key.id);
        let req_id_md = doc.key.id.clone();
        let req_dir_md = req_dir.clone();
        let req_id_sql = doc.key.id.clone();
        let req_dir_sql = req_dir;
        let id_prefix = if compact_sidebar { "side" } else { "work" };
        let mut card = v_flex()
            .w_full()
            .flex_shrink_0()
            .when(!compact_sidebar, |el| el.max_w(px(760.)))
            .gap_1p5()
            .p_2p5()
            .rounded(px(8.))
            .border_1()
            .border_color(cx.theme().border)
            .bg(if compact_sidebar {
                cx.theme().background
            } else {
                cx.theme().muted.opacity(0.22)
            })
            .child(
                h_flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(
                        h_flex()
                            .items_center()
                            .gap_1p5()
                            .min_w_0()
                            .child(shell::icon("folder-open").size(px(13.)).flex_shrink_0())
                            .child(
                                div()
                                    .text_xs()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .truncate()
                                    .child("会话目录文档"),
                            )
                            .child(shell::count_badge(session_docs.len(), cx)),
                    )
                    .child(
                        h_flex()
                            .flex_shrink_0()
                            .gap_1()
                            .child(
                                Button::new(SharedString::from(format!("{id_prefix}-add-subdoc")))
                                    .xsmall()
                                    .ghost()
                                    .icon(shell::icon("file-plus").size(px(12.)))
                                    .label("+ 子文档")
                                    .disabled(self.busy())
                                    .on_click(cx.listener(move |v, _, w, cx| {
                                        v.open_new_session_doc_from_work(
                                            crate::preview::documents::EditorMode::Markdown,
                                            req_id_md.clone(),
                                            req_dir_md.clone(),
                                            "md",
                                            w,
                                            cx,
                                        );
                                    })),
                            )
                            .child(
                                Button::new(SharedString::from(format!("{id_prefix}-add-script")))
                                    .xsmall()
                                    .ghost()
                                    .icon(shell::icon("file-code").size(px(12.)))
                                    .label("+ 脚本")
                                    .disabled(self.busy())
                                    .on_click(cx.listener(move |v, _, w, cx| {
                                        v.open_new_session_doc_from_work(
                                            crate::preview::documents::EditorMode::Script,
                                            req_id_sql.clone(),
                                            req_dir_sql.clone(),
                                            "sql",
                                            w,
                                            cx,
                                        );
                                    })),
                            ),
                    ),
            );
        if !session_docs.is_empty() {
            let mut list = h_flex().flex_wrap().gap_1p5();
            for (idx, sub_page) in session_docs.iter().enumerate() {
                let open_id = sub_page.document.key.id.clone();
                let fname = sub_page
                    .path
                    .file_name()
                    .and_then(|s| s.to_str())
                    .unwrap_or(&sub_page.document.title)
                    .to_owned();
                let badge = if sub_page.document.format.is_markdown() {
                    if sub_page.document.kind == Kind::Requirement {
                        "主".to_owned()
                    } else {
                        "MD".to_owned()
                    }
                } else {
                    sub_page.document.format.badge_label()
                };
                let is_primary = open_id == doc.key.id;
                list = list.child(
                    Button::new(SharedString::from(format!("{id_prefix}-session-doc-{idx}")))
                        .xsmall()
                        .outline()
                        .when(is_primary, |btn| btn.primary())
                        .icon(shell::icon(shell::file_icon(&sub_page.path)).size(px(12.)))
                        .label(format!("[{badge}] {fname}"))
                        .disabled(self.busy())
                        .on_click(cx.listener(move |v, _, w, cx| {
                            v.open_document_by_id(open_id.clone(), w, cx);
                        })),
                );
            }
            card = card.child(list);
        }
        Some(card)
    }

    /// 只读声明须先核对凭据，不能单凭 YAML 已写 done 显示业务完成。
    fn work_reader(&self, b: &Board, docked: bool, cx: &Context<Self>) -> Div {
        let panel = shell::pane(cx);
        let mut bar = shell::toolbar(cx);
        let mut body = v_flex()
            .id("work-content")
            .min_h_0()
            .flex_1()
            .overflow_y_scroll()
            .p_3()
            .gap_3();
        let mut action = None;
        if let Some(draft) = b.draft() {
            bar = bar.child(shell::title(format!(
                "{}   ·   {}",
                draft.action.label(),
                draft.title
            )));
            body = body
                .child(draft.body.clone())
                .child(draft.conclusion.clone());
            for (name, input) in &draft.tasks {
                body = body.child(format!("{name}   ·   {}", input.item))
            }
            action = Some("继续编辑");
        } else if let Some(page) = b.page() {
            let doc = &page.document;
            bar = bar.child(shell::title(doc.title.clone()));
            let approved = b.data.approved.contains(&doc.key.id);
            if let Some(work) = &doc.project
                && approved
            {
                bar = bar.child(
                    Button::new("project-policy")
                        .small()
                        .outline()
                        .disabled(self.busy())
                        .label("需求策略")
                        .on_click(cx.listener(|v, _, w, cx| v.review_work(w, cx))),
                );
                let mut meta = h_flex()
                    .flex_wrap()
                    .flex_shrink_0()
                    .gap(px(6.))
                    .items_center()
                    .child(shell::badge(
                        work.workflow.label(),
                        shell::Tone::Primary,
                        cx,
                    ))
                    .child(shell::badge(
                        format!("第 {} 轮", doc.round.unwrap_or_default()),
                        shell::Tone::Neutral,
                        cx,
                    ))
                    .child(shell::badge(
                        format!("{} 仓", work.repositories.len()),
                        shell::Tone::Neutral,
                        cx,
                    ));
                if let Some(state) = doc.state.as_deref() {
                    let (label, tone) = match state {
                        "done" => ("已完成", shell::Tone::Success),
                        "new" => ("待准备", shell::Tone::Warning),
                        other => (other, shell::Tone::Primary),
                    };
                    meta = meta.child(shell::badge(label, tone, cx));
                }
                body = body.child(meta);
                // 工作流步骤进度条：直观展示当前所处阶段与下一步。
                let steps: Vec<(&str, u8)> = if work.workflow == Workflow::Investigation {
                    vec![("1 拆解", 1), ("2 立项调查", 2), ("3 结论结案", 3)]
                } else {
                    vec![
                        ("1 拆解", 1),
                        ("2 立项", 2),
                        ("3 建树", 3),
                        ("4 变更", 4),
                        ("5 审阅", 5),
                        ("6 验收", 6),
                        ("7 交付", 7),
                        ("8 清理", 8),
                    ]
                };
                let current_step: u8 = if work.workflow == Workflow::Investigation {
                    if work.closure.is_some() || doc.state.as_deref() == Some("done") {
                        4
                    } else {
                        2
                    }
                } else if doc.state.as_deref() == Some("done") {
                    9
                } else if work
                    .delivery
                    .as_ref()
                    .is_some_and(|f| f.repos.values().any(|r| r.finish.is_some()))
                {
                    8
                } else if work
                    .delivery
                    .as_ref()
                    .is_some_and(|f| f.repos.values().any(|r| !r.targets.is_empty()))
                {
                    7
                } else if work
                    .delivery
                    .as_ref()
                    .is_some_and(|f| f.repos.values().any(|r| !r.evidence.is_empty()))
                {
                    6
                } else if doc.state.as_deref() == Some("verifying") {
                    5
                } else if doc.state.as_deref() == Some("new") {
                    3
                } else {
                    4
                };
                let mut stepper = h_flex()
                    .flex_wrap()
                    .flex_shrink_0()
                    .p_2()
                    .gap_1()
                    .rounded(px(7.))
                    .border_1()
                    .border_color(cx.theme().border)
                    .bg(cx.theme().muted.opacity(0.22));
                for (idx, (label, step_no)) in steps.into_iter().enumerate() {
                    let done = step_no < current_step;
                    let active = step_no == current_step;
                    let tone = if done {
                        shell::Tone::Success
                    } else if active {
                        shell::Tone::Primary
                    } else {
                        shell::Tone::Neutral
                    };
                    if idx > 0 {
                        stepper = stepper.child(
                            div()
                                .text_xs()
                                .text_color(cx.theme().muted_foreground)
                                .child("→"),
                        );
                    }
                    stepper = stepper.child(shell::badge(label, tone, cx));
                }
                body = body.child(stepper);
                if let Some(c) = &work.closure {
                    for (name, value) in [
                        ("调查结论", &c.conclusion),
                        ("证据", &c.evidence),
                        ("未验证项", &c.remaining),
                    ] {
                        body = body.child(field(name, div().child(value.clone()), cx));
                    }
                } else if work.workflow == Workflow::Investigation {
                    action = Some("填写结论")
                } else if doc.state.as_deref() != Some("done")
                    && let Some(first) = work.repositories.first()
                {
                    let repo = first.repo.clone();
                    let release = repo.clone();
                    let new = doc.state.as_deref() == Some("new");
                    bar = bar
                        .child(
                            Button::new("task-tree")
                                .when(new, |b| b.primary())
                                .small()
                                .label("工作树")
                                .disabled(self.busy())
                                .on_click(cx.listener(move |v, _, w, cx| {
                                    v.plan_tree(repo.clone(), false, None, w, cx)
                                })),
                        )
                        .child(
                            Button::new("workflow-delivery")
                                .small()
                                .when(!new, |b| b.primary())
                                .label("验收与交付")
                                .disabled(self.busy())
                                .on_click(cx.listener(move |v, _, w, cx| {
                                    v.open_delivery(release.clone(), w, cx)
                                })),
                        );
                }
                if doc.state.as_deref() == Some("done")
                    && work.delivery.is_some()
                    && let Some(first) = work.repositories.first()
                {
                    let repo = first.repo.clone();
                    bar = bar.child(
                        Button::new("preview-round")
                            .small()
                            .primary()
                            .label("预览重开")
                            .disabled(self.busy())
                            .on_click(cx.listener(move |v, _, w, cx| {
                                v.plan_tree(repo.clone(), false, None, w, cx)
                            })),
                    );
                }
                for (i, round) in work.history.iter().enumerate() {
                    let record = round.clone();
                    body = body.child(
                        Button::new(("previous-round", i))
                            .small()
                            .outline()
                            .disabled(self.busy())
                            .label(format!("第 {} 轮 · 查看冻结原文与交付结果", record.round))
                            .on_click(
                                cx.listener(move |v, _, w, cx| v.open_prior(record.clone(), w, cx)),
                            ),
                    );
                }
                if let Some(flow) = &work.delivery {
                    let has_logs =
                        !flow.log.is_empty() || flow.repos.values().any(|d| d.finish.is_some());
                    if has_logs {
                        let section = v_flex()
                            .flex_shrink_0()
                            .overflow_hidden()
                            .rounded(px(7.))
                            .border_1()
                            .border_color(cx.theme().border)
                            .child(shell::section_header("交付记录", None, cx));
                        let mut rows = v_flex().p_2().gap_1();
                        for note in flow.log.iter().rev().take(12) {
                            rows = rows.child(
                                div()
                                    .text_xs()
                                    .text_color(cx.theme().muted_foreground)
                                    .child(note.clone()),
                            );
                        }
                        for (repo, data) in &flow.repos {
                            if let Some(done) = &data.finish {
                                rows = rows.child(
                                    h_flex()
                                        .flex_wrap()
                                        .gap_2()
                                        .items_center()
                                        .pt_1()
                                        .border_t_1()
                                        .border_color(cx.theme().border.opacity(0.6))
                                        .child(shell::badge(repo.clone(), shell::Tone::Success, cx))
                                        .child(
                                            div()
                                                .text_xs()
                                                .font_family(cx.theme().mono_font_family.clone())
                                                .child(format!(
                                                    "{} · {}",
                                                    done.branch,
                                                    done.head.short()
                                                )),
                                        )
                                        .child(
                                            div()
                                                .text_xs()
                                                .text_color(cx.theme().muted_foreground)
                                                .child(done.reason.clone()),
                                        ),
                                );
                            }
                        }
                        body = body.child(section.child(rows));
                    }
                }
                if !work.repositories.is_empty() {
                    let group = v_flex()
                        .flex_shrink_0()
                        .overflow_hidden()
                        .rounded(px(7.))
                        .border_1()
                        .border_color(cx.theme().border)
                        .child(shell::section_header(
                            "仓库分工",
                            Some(work.repositories.len()),
                            cx,
                        ));
                    let mut items = v_flex().p_1().gap(px(2.));
                    for item in &work.repositories {
                        items = items.child(
                            h_flex()
                                .px_2()
                                .py_1()
                                .gap_2()
                                .items_center()
                                .child(
                                    shell::icon("git-branch")
                                        .size(px(14.))
                                        .text_color(cx.theme().muted_foreground),
                                )
                                .child(
                                    div()
                                        .flex_shrink_0()
                                        .text_xs()
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .child(item.repo.clone()),
                                )
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .text_xs()
                                        .text_color(cx.theme().muted_foreground)
                                        .child(item.item.clone()),
                                ),
                        );
                    }
                    body = body.child(group.child(items));
                }
            } else if doc.project.is_none() {
                let doc_id_for_edit = doc.key.id.clone();
                let doc_id_for_state = doc.key.id.clone();
                let current_raw_state = doc.state.clone();
                let state_text = match current_raw_state.as_deref() {
                    Some("done") => "已完成",
                    Some("review") => "验收中",
                    Some("active") => "进行中",
                    Some("new") => "新建",
                    _ => "待立项",
                };
                let state_icon = if current_raw_state.as_deref() == Some("done") {
                    "circle-check"
                } else {
                    "list-checks"
                };
                let owner_state = cx.weak_entity();
                bar = bar
                    .child(
                        Button::new("req-state-picker")
                            .small()
                            .outline()
                            .disabled(self.busy())
                            .icon(shell::icon(state_icon).size(px(13.)))
                            .label(format!("状态：{state_text}"))
                            .tooltip("手动变更轻量需求状态")
                            .dropdown_menu(move |mut menu, _, _| {
                                for (code, label) in [
                                    ("new", "新建 (new)"),
                                    ("active", "进行中 (active)"),
                                    ("review", "验收中 (review)"),
                                    ("done", "已完成 (done)"),
                                ] {
                                    let same = current_raw_state.as_deref() == Some(code);
                                    let o = owner_state.clone();
                                    let id_sel = doc_id_for_state.clone();
                                    let prefix = if same { "● " } else { "    " };
                                    menu = menu.item(
                                        PopupMenuItem::new(format!("{prefix}{label}")).on_click(
                                            move |_, w, cx| {
                                                if same {
                                                    return;
                                                }
                                                let _ = o.update(cx, |v, cx| {
                                                    v.confirm_change_req_state(
                                                        id_sel.clone(),
                                                        code,
                                                        w,
                                                        cx,
                                                    );
                                                });
                                            },
                                        ),
                                    );
                                }
                                menu
                            }),
                    )
                    .child(
                        Button::new("open-req-in-docs")
                            .small()
                            .outline()
                            .icon(shell::icon("book-open").size(px(13.)))
                            .label("在文档中编辑")
                            .disabled(self.busy())
                            .on_click(cx.listener(move |v, _, w, cx| {
                                v.open_document_by_id(doc_id_for_edit.clone(), w, cx)
                            })),
                    )
                    .child(
                        Button::new("open-req-in-git")
                            .small()
                            .outline()
                            .icon(shell::icon("git-branch").size(px(13.)))
                            .label("前往 Git 开发")
                            .disabled(self.busy())
                            .on_click(cx.listener(|v, _, w, cx| v.restore_or_pick_git(w, cx))),
                    );
                if doc.state.as_deref() != Some("done") {
                    let has_adopt_draft = b.data.book.drafts.values().any(|d| {
                        d.action == gitspace_application::work::Action::Adopt && d.id == doc.key.id
                    });
                    if has_adopt_draft {
                        bar = bar.child(shell::badge("有立项草案", shell::Tone::Primary, cx));
                        action = Some("审核立项草案");
                    } else {
                        action = Some("补充立项");
                    }
                }
            } else {
                body = body.child(
                    div()
                        .text_color(cx.theme().danger)
                        .child("声明与证据不符 · 请核对主记录及确认收据"),
                );
            }
            if !docked {
                if let Some(req) = b.data.worktree_reqs.get(&doc.key.id)
                    && !req.worktrees.is_empty()
                {
                    body = body.child(self.render_linked_worktrees(&req.worktrees, cx));
                }
                if !b.template_worktrees().is_empty() {
                    body =
                        body.child(self.render_template_worktrees_card(b.template_worktrees(), cx));
                }
                if let Some(card) = self.render_session_docs_card(b, page, false, cx) {
                    body = body.child(card);
                }
                body = body.child(self.relations(b, page, cx));
                if let Some(same_tags) = self.render_tag_related_reqs(b, page, cx) {
                    body = body.child(same_tags);
                }
            }
            {
                let is_sealed_managed = page.document.project.as_ref().is_some_and(|proj| {
                    page.document.state.as_deref() == Some("done") || proj.closure.is_some()
                });
                let can_edit_tags = !is_sealed_managed;
                let edit_id = doc.key.id.clone();
                let mut tag_row = h_flex()
                    .w_full()
                    .flex_wrap()
                    .gap_1p5()
                    .items_center()
                    .child(
                        div()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child("业务标签："),
                    );
                if doc.tags.is_empty() {
                    tag_row = tag_row.child(
                        div()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child("未标记"),
                    );
                } else {
                    for tag in &doc.tags {
                        tag_row =
                            tag_row.child(shell::badge(tag.clone(), shell::Tone::Primary, cx));
                    }
                }
                if can_edit_tags {
                    tag_row = tag_row.child(
                        Button::new("edit-req-tags-btn")
                            .xsmall()
                            .ghost()
                            .disabled(self.busy())
                            .icon(shell::icon("tag").size(px(12.)))
                            .label(if doc.tags.is_empty() {
                                "添加标签"
                            } else {
                                "编辑标签"
                            })
                            .tooltip("将业务标签写入本需求 Markdown 文档的 YAML Frontmatter (tags)")
                            .on_click(cx.listener(move |v, _, w, cx| {
                                v.edit_requirement_tags_dialog(edit_id.clone(), w, cx);
                            })),
                    );
                }
                body = body.child(tag_row);
            }
            let owner_md = cx.weak_entity();
            let from_id_md = doc.key.id.clone();
            let link_handler: crate::preview::documents::LinkHandler =
                std::rc::Rc::new(move |link, w, cx| {
                    let from = from_id_md.clone();
                    let _ = owner_md.update(cx, |v, cx| {
                        v.follow_markdown_link(link, Some(from), true, w, cx);
                    });
                });
            body = body.child(
                div()
                    .w_full()
                    .max_w(px(760.))
                    .when(!docked, |el| {
                        el.border_t_1().border_color(cx.theme().border).pt_3()
                    })
                    .when(docked, |el| el.pt_1())
                    .child(crate::preview::documents::render_markdown_interactive(
                        &format!("work-md-{}", doc.key.id),
                        page.body(),
                        link_handler,
                        cx,
                    )),
            );
        } else if let Some(req) = b.worktree_req() {
            bar = bar.child(shell::title(req.title.clone()));
            let req_id = req.id.clone();
            let req_title = req.title.clone();
            let req_repos: Vec<String> = req.worktrees.iter().map(|w| w.repo.clone()).collect();
            let ws_key = b.data.book.workspace;
            bar = bar.child(
                Button::new("create-doc-from-wt")
                    .small()
                    .primary()
                    .disabled(self.busy())
                    .icon(shell::icon("plus").size(px(12.)))
                    .label("补建需求文档")
                    .on_click(cx.listener(move |v, _, w, cx| {
                        let mut draft = Proposal::new(ws_key);
                        draft.id = req_id.clone();
                        draft.title = req_title.clone();
                        if let Some(profile) = &v.session.profile {
                            for co in &profile.repositories {
                                let name = co.relative_path.display().to_string();
                                if req_repos.contains(&name)
                                    && let Ok(input) = TaskInput::for_checkout(co)
                                {
                                    draft.tasks.insert(name, input);
                                }
                            }
                        }
                        v.edit_proposal(draft, w, cx);
                    })),
            );
            body = body
                .child(
                    h_flex()
                        .flex_wrap()
                        .gap_1p5()
                        .items_center()
                        .child(shell::badge(req.id.clone(), shell::Tone::Primary, cx))
                        .child(shell::badge("工作树自动识别 · 尚未建档", shell::Tone::Warning, cx))
                        .child(shell::badge(
                            format!("{} 个关联工作树", req.worktrees.len()),
                            shell::Tone::Neutral,
                            cx,
                        )),
                )
                .child(self.render_linked_worktrees(&req.worktrees, cx))
                .child(
                    div()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child("该需求已存在本地活跃工作树，但文档库中尚未创建对应 Markdown。可直接点击上方按钮进入 Git、运维或终端继续开发，也可点击「补建需求文档」纳入完整需求工作流。"),
                );
        } else {
            return panel
                .child(bar.child(shell::title("需求工作流")))
                .child(shell::empty(
                    "inbox",
                    "尚未选择需求",
                    "从左侧选择本区需求或新建。",
                    cx,
                ));
        }
        if let Some(label) = action {
            bar = bar.child(
                Button::new("current-work")
                    .small()
                    .primary()
                    .label(label)
                    .disabled(self.busy())
                    .on_click(cx.listener(|v, _, w, cx| v.edit_current(w, cx))),
            );
        }
        panel.child(bar).child(body)
    }

    /// 确认前显示目标、原文和实际仓策略。任何冲突都会使唯一写按钮失效。
    fn work_review(&self, b: &Board, review: &Review, window: &Window, cx: &Context<Self>) -> Div {
        let plan = match review {
            Review::Delivery(page) => return self.delivery_body(page, cx),
            Review::Trees(page) => return self.trees_body(b, page, window, cx),
            Review::Inspect(plan) => plan,
            Review::Decide(plan) => plan.policy(),
        };
        let mut bar = shell::toolbar(cx)
            .child(shell::title("本需求生效策略"))
            .child(
                Button::new("review-back")
                    .small()
                    .ghost()
                    .label("返回")
                    .disabled(self.busy())
                    .on_click(cx.listener(|v, _, w, cx| v.cancel(w, cx))),
            );
        let mut data = v_flex()
            .id("verify-work")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .p_2()
            .gap_2();
        if let Review::Decide(work) = review {
            let label = work.draft().action.label();
            bar = bar.child(
                Button::new("apply-work")
                    .primary()
                    .small()
                    .label(format!("确认{label}"))
                    .disabled(self.busy() || !work.allowed())
                    .on_click(cx.listener(|v, _, w, cx| v.publish_work(w, cx))),
            );
            let page = work.result();
            if let Some(project) = &page.document.project {
                data = data.child(div().px_2().child(format!(
                    "{}   ·   {}   ·   {} 仓",
                    page.document.title,
                    project.workflow.label(),
                    project.repositories.len()
                )));
                if let Some(c) = &project.closure {
                    data = data
                        .child(shell::field(8001, "结论", c.conclusion.clone(), cx))
                        .child(shell::field(8002, "证据", c.evidence.clone(), cx))
                        .child(shell::field(8003, "未验证项", c.remaining.clone(), cx));
                }
                for (i, assignment) in project.repositories.iter().enumerate() {
                    data = data.child(shell::field(
                        8100 + i,
                        &assignment.repo,
                        assignment.item.clone(),
                        cx,
                    ));
                }
            }
            data = data
                .child(shell::field(
                    8004,
                    "即将保存",
                    b.data.vault.root().join(&page.path).display().to_string(),
                    cx,
                ))
                .child(div().px_2().text_xs().child(page.body().to_owned()));
        }
        if plan.repositories().is_empty() {
            data = data.child(div().px_2().child("未选择仓库 · 只保存本区主记录"));
        }
        for (i, row) in plan.repositories().iter().enumerate() {
            let head = match &row.head {
                gitspace_domain::Head::Branch(s) => s.clone(),
                gitspace_domain::Head::Detached(s) => format!("游离 {s}"),
            };
            data = data.child(
                shell::row(("scope", i), b.repo == i, false, cx)
                    .flex_shrink_0()
                    .child(shell::text(
                        ("scope-repo", i),
                        format!(
                            "{}  ·  {head}",
                            self.repo_display_name(&row.checkout.relative_path)
                        ),
                    ))
                    .child(shell::text(("scope-summary", i), policy::summary(row)))
                    .when(row.proposed.conflicted(), |r| {
                        r.child(div().text_color(cx.theme().danger).child("冲突"))
                    })
                    .on_click(cx.listener(move |v, _, _, cx| {
                        if let Some(b) = &mut v.board {
                            b.repo = i;
                            v.pinned = Some(true);
                            cx.notify()
                        }
                    })),
            );
        }
        let mut body = h_flex()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .h_full()
            .gap_2()
            .child(shell::panel(cx).flex_1().child(bar).child(data));
        if let Some(row) = plan.repositories().get(b.repo)
            && self.docked(window)
        {
            body = body.child(
                shell::panel(cx)
                    .w(px(282.))
                    .flex_shrink_0()
                    .child(shell::toolbar(cx).child(shell::title("配置来源")))
                    .child(policy::details(plan, b.repo, row, cx)),
            );
        }
        body
    }

    /// 与登记首页共用工作区快捷操作。进入分工时收起低频详情给窄屏正文留出空间。
    pub(in crate::preview) fn work_body(
        &self,
        b: &Board,
        window: &Window,
        cx: &Context<Self>,
    ) -> AnyElement {
        if let Some(p) = &b.changes {
            return self.changes_body(b, p, window, cx).into_any_element();
        }
        if let Some(Review::Delivery(p)) = &b.review {
            return self.delivery_body(p, cx).into_any_element();
        }
        let docked = self.docked(window) && b.review.is_none() && b.form.is_none();
        let center = if let Some(review) = &b.review {
            self.work_review(b, review, window, cx)
        } else if let Some(form) = &b.form {
            self.work_editor(form, cx)
        } else {
            self.work_reader(b, docked, cx)
        };
        let mut group = h_resizable("work-columns")
            .with_state(&b.panes)
            .child(
                resizable_panel()
                    .size(px(264.))
                    .flex_grow_0()
                    .size_range(px(210.)..px(420.))
                    .child(self.work_list(b, cx)),
            )
            .child(
                resizable_panel()
                    .size_range(px(340.)..Pixels::MAX)
                    .child(center),
            );
        if docked {
            let mut details_inner = v_flex().w_full().p_2p5().gap_2p5();
            // 顶部功能区：关联工作树、会话目录文档、关联需求
            if let Some(page) = b.page() {
                if let Some(req) = b.data.worktree_reqs.get(&page.document.key.id)
                    && !req.worktrees.is_empty()
                {
                    details_inner = details_inner
                        .child(self.render_linked_worktrees_sidebar(&req.worktrees, cx));
                }
                if !b.template_worktrees().is_empty() {
                    details_inner = details_inner
                        .child(self.render_template_worktrees_card(b.template_worktrees(), cx));
                }
                if let Some(session_card) = self.render_session_docs_card(b, page, true, cx) {
                    details_inner = details_inner.child(session_card);
                }
                let active_id = &page.document.key.id;
                let rel_count = b
                    .data
                    .shelf
                    .library
                    .edges
                    .iter()
                    .filter(|e| &e.from == active_id || &e.to == active_id)
                    .count();
                let mut rel_body = v_flex()
                    .w_full()
                    .p_2()
                    .gap_2()
                    .child(self.relations(b, page, cx));
                if let Some(same_tags) = self.render_tag_related_reqs(b, page, cx) {
                    rel_body = rel_body.child(same_tags);
                }
                let rel_card = v_flex()
                    .w_full()
                    .flex_shrink_0()
                    .overflow_hidden()
                    .rounded(px(8.))
                    .border_1()
                    .border_color(cx.theme().border)
                    .bg(shell::elevated_bg(cx))
                    .child(shell::section_header(
                        "关联需求",
                        (rel_count > 0).then_some(rel_count),
                        cx,
                    ))
                    .child(rel_body);
                details_inner = details_inner.child(rel_card);
            } else if !b.template_worktrees().is_empty() {
                details_inner = details_inner
                    .child(self.render_template_worktrees_card(b.template_worktrees(), cx));
            }

            let mut meta_card = v_flex()
                .w_full()
                .flex_shrink_0()
                .py_1()
                .rounded(px(8.))
                .border_1()
                .border_color(cx.theme().border)
                .bg(shell::elevated_bg(cx))
                .overflow_hidden()
                .child(shell::field(
                    0,
                    "文档根",
                    b.data.vault.root().display().to_string(),
                    cx,
                ));
            if let Some(page) = b.page() {
                meta_card = meta_card
                    .child(shell::field(1, "需求 ID", page.document.key.id.clone(), cx))
                    .child(shell::field(
                        2,
                        "主记录",
                        page.path.display().to_string(),
                        cx,
                    ))
                    .child(shell::field(3, "Obsidian 双链", page.wiki(), cx));
                let lib = b.library();
                for (back, title) in [(false, "链接"), (true, "反链")] {
                    let links = lib.links(&page.document.key, back);
                    if links.is_empty() {
                        continue;
                    }
                    meta_card =
                        meta_card.child(shell::section_header(title, Some(links.len()), cx));
                    for target_id in links {
                        let Some(target) = lib.pages.get(&target_id) else {
                            continue;
                        };
                        let from_id = page.document.key.id.clone();
                        let jump_id = target_id.clone();
                        let row_el_id = SharedString::from(format!(
                            "work-rel-link-{}-{}-{}",
                            page.document.key.id,
                            if back { "in" } else { "out" },
                            target_id
                        ));
                        let tip = format!("{} · {}", target.document.title, target.path.display());
                        let badge_label = if target.document.format.is_markdown() {
                            match target.document.kind {
                                Kind::Requirement => "需求".to_owned(),
                                Kind::Knowledge => "知识".to_owned(),
                                Kind::Project => "项目".to_owned(),
                            }
                        } else {
                            target.document.format.badge_label()
                        };
                        let arrow_icon = if back {
                            "corner-down-right"
                        } else {
                            "arrow-up-right"
                        };
                        meta_card = meta_card.child(
                            shell::row(row_el_id, false, false, cx)
                                .flex_shrink_0()
                                .gap_1p5()
                                .child(
                                    shell::icon(arrow_icon)
                                        .size(px(12.))
                                        .flex_shrink_0()
                                        .text_color(cx.theme().muted_foreground),
                                )
                                .child(shell::badge(badge_label, shell::Tone::Neutral, cx))
                                .child(
                                    div()
                                        .min_w_0()
                                        .flex_1()
                                        .truncate()
                                        .text_xs()
                                        .child(target.document.title.clone()),
                                )
                                .tooltip(move |w, cx| {
                                    gpui_kit::component::tooltip::Tooltip::new(tip.clone())
                                        .build(w, cx)
                                })
                                .on_click(cx.listener(move |v, _, w, cx| {
                                    v.jump_internal_target(
                                        &jump_id,
                                        None,
                                        Some(&from_id),
                                        true,
                                        w,
                                        cx,
                                    );
                                })),
                        );
                    }
                }
            }
            if let Some(profile) = &self.session.profile {
                meta_card = meta_card
                    .child(shell::field(
                        4,
                        "客户目录",
                        profile.workspace.root.path.display().to_string(),
                        cx,
                    ))
                    .child(
                        h_flex()
                            .flex_shrink_0()
                            .px_3()
                            .py_2()
                            .items_center()
                            .justify_between()
                            .gap_2()
                            .border_t_1()
                            .border_b_1()
                            .border_color(cx.theme().border.opacity(0.6))
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(cx.theme().muted_foreground)
                                    .child("发现与策略配置"),
                            )
                            .child(
                                Button::new("work-open-settings")
                                    .xsmall()
                                    .ghost()
                                    .icon(shell::icon("settings").size(px(13.)))
                                    .label("前往设置")
                                    .on_click(cx.listener(|v, _, w, cx| v.open_settings(w, cx))),
                            ),
                    );
                for (i, row) in profile.repositories.iter().enumerate() {
                    meta_card = meta_card.child(shell::field(
                        6 + i,
                        "已登记仓",
                        self.repo_display_name(&row.relative_path),
                        cx,
                    ));
                }
            }
            details_inner = details_inner.child(meta_card);
            let details = div()
                .id("work-details")
                .flex_1()
                .min_h_0()
                .w_full()
                .overflow_y_scroll()
                .child(details_inner);
            group = group.child(
                resizable_panel()
                    .size(px(316.))
                    .flex_grow_0()
                    .size_range(px(250.)..px(500.))
                    .child(
                        shell::pane(cx)
                            .child(shell::toolbar(cx).child(shell::title("工作与详情")))
                            .child(details),
                    ),
            );
        }
        shell::panel(cx)
            .flex_1()
            .w_full()
            .child(group)
            .into_any_element()
    }
}
