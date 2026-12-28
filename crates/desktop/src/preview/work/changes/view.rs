//! 沿用 Git 页的单行文件名、旧新路径、虚拟代码列表和停靠栏。
use super::*;

/// 审批按钮保存当前值，不从后续点击时的行号重建原指令。
fn approve(id: &'static str, edit: Edit, disabled: bool, cx: &Context<WorkspacePreview>) -> Button {
    Button::new(id)
        .small()
        .outline()
        .label(edit.label())
        .disabled(disabled)
        .on_click(cx.listener(move |v, _, w, cx| v.ask_change(edit.clone(), w, cx)))
}

/// 提取适合窄栏展示的文件名（改名项保留 `旧文件名 → 新文件名`），完整路径通过 Tooltip 展示。
fn change_short_name(change: &Change) -> String {
    let base = |path: &std::path::Path| {
        path.file_name()
            .and_then(|s| s.to_str())
            .map(ToOwned::to_owned)
            .unwrap_or_else(|| path.display().to_string())
    };
    let name = base(&change.path);
    match &change.previous {
        Some(prev) => format!("{} → {name}", base(prev)),
        None => name,
    }
}

impl WorkspacePreview {
    /// 同一需求内按分工仓切换，不把一仓的选区或批注带到另一仓。
    fn review_files(&self, b: &Board, p: &Panel, cx: &Context<Self>) -> Div {
        let r = &p.data.review;
        let mut repos_inner = v_flex().w_full().min_w_0();
        if let Some(project) = b.page().and_then(|page| page.document.project.as_ref()) {
            for (i, scope) in project.repositories.iter().enumerate() {
                let repo = scope.repo.clone();
                let selected = p.data.repo == repo;
                repos_inner = repos_inner.child(
                    shell::row(("review-repo", i), selected, false, cx)
                        .child(shell::text(("review-name", i), repo.clone()))
                        .when(!selected && !self.busy(), |row| {
                            row.on_click(cx.listener(move |v, _, w, cx| {
                                v.open_changes(repo.clone(), None, None, w, cx)
                            }))
                        }),
                );
            }
        }
        let repos = div()
            .id("review-repos")
            .flex_shrink_0()
            .w_full()
            .max_h(px(154.))
            .overflow_y_scroll()
            .overflow_x_hidden()
            .p_1()
            .child(repos_inner);
        let mut panel = shell::panel(cx)
            .size_full()
            .min_w_0()
            .overflow_hidden()
            .child(
                shell::toolbar(cx)
                    .child(shell::title(r.task.key.id.clone()))
                    .child(
                        Button::new("close-review")
                            .small()
                            .ghost()
                            .label("返回")
                            .disabled(self.busy())
                            .on_click(cx.listener(|v, _, w, cx| v.cancel(w, cx))),
                    ),
            )
            .child(repos)
            .child(
                shell::toolbar(cx)
                    .child(shell::title(format!("变更   {}", r.facts.changes.len())))
                    .child(
                        shell::tool("reload-review", "refresh-cw", "重新读取本仓 · ⌘R")
                            .disabled(self.busy())
                            .on_click(cx.listener(|v, _, w, cx| v.reload_changes(w, cx))),
                    ),
            );
        if r.facts.changes.is_empty() {
            return panel.child(shell::empty(
                "inbox",
                "暂无变更",
                "可在批注中复查已还原的文件。",
                cx,
            ));
        }
        let files = uniform_list(
            "review-changes",
            r.facts.changes.len(),
            cx.processor(|v, range: std::ops::Range<usize>, _, cx| {
                let Some(p) = v.change_panel() else {
                    return vec![];
                };
                let r = &p.data.review;
                range
                    .filter_map(|i| {
                        let file = r.facts.changes.get(i)?.clone();
                        let full_name = crate::preview::git::change_text(&file);
                        let short_name = change_short_name(&file);
                        let active = r.current.as_ref() == Some(&file);
                        let side = if matches!(file.side, Side::Commit { .. }) {
                            "基线 → HEAD"
                        } else {
                            file.side.label()
                        };
                        let tag = if r.book.accepted.contains(&file) && !r.stale() {
                            "已审"
                        } else {
                            side
                        };
                        let repo = p.data.repo.clone();
                        let note = r.rework.as_ref().map(|n| n.note);
                        let color = match file.code {
                            'A' | '?' => cx.theme().success,
                            'D' | 'U' => cx.theme().danger,
                            'R' => cx.theme().primary,
                            _ => cx.theme().link,
                        };
                        let icon_name = if file.code == 'D' {
                            "file-minus"
                        } else {
                            shell::file_icon(&file.path)
                        };
                        Some(
                            shell::row(("change", i), active, false, cx)
                                .h(px(28.))
                                .px_1p5()
                                .gap_1p5()
                                .child(
                                    shell::icon(icon_name)
                                        .size(px(14.))
                                        .flex_shrink_0()
                                        .text_color(color),
                                )
                                .child(div().flex_1().min_w_0().truncate().child(short_name))
                                .tooltip(move |w, cx| {
                                    gpui_kit::component::tooltip::Tooltip::new(full_name.clone())
                                        .build(w, cx)
                                })
                                .child(
                                    div()
                                        .flex_shrink_0()
                                        .text_size(crate::themes::type_scale(cx).micro)
                                        .text_color(cx.theme().muted_foreground)
                                        .child(tag),
                                )
                                .child(
                                    div()
                                        .flex_shrink_0()
                                        .w(px(17.))
                                        .h(px(17.))
                                        .rounded(px(4.))
                                        .bg(color.opacity(0.14))
                                        .text_color(color)
                                        .text_center()
                                        .line_height(px(17.))
                                        .font_family(cx.theme().mono_font_family.clone())
                                        .text_size(crate::themes::type_scale(cx).micro)
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .child(file.code.to_string()),
                                )
                                .when(!v.busy(), |row| {
                                    row.on_click(cx.listener(move |v, _, w, cx| {
                                        v.open_changes(
                                            repo.clone(),
                                            Some(file.clone()),
                                            note,
                                            w,
                                            cx,
                                        )
                                    }))
                                }),
                        )
                    })
                    .collect()
            }),
        )
        .flex_1()
        .w_full()
        .min_w_0()
        .min_h_0();
        panel = panel.child(
            v_flex()
                .flex_1()
                .w_full()
                .min_w_0()
                .min_h_0()
                .px_1()
                .overflow_hidden()
                .child(files),
        );
        if r.rework.is_some() {
            panel = panel.child(
                Button::new("exit-thread")
                    .small()
                    .ghost()
                    .label("退出批注定位")
                    .disabled(self.busy())
                    .on_click(cx.listener(|v, _, w, cx| {
                        if let Some(p) = v.change_panel() {
                            v.open_changes(
                                p.data.repo.clone(),
                                p.data.review.current.clone(),
                                None,
                                w,
                                cx,
                            )
                        }
                    })),
            );
        }
        panel
    }

    /// 以未折叠的原始下标勾选。上下文行可以定位和批注，不能作为增删行暂存。
    fn review_code(&self, b: &Board, p: &Panel, docked: bool, cx: &Context<Self>) -> Div {
        let r = &p.data.review;
        let mut panel = shell::panel(cx).size_full().min_w_0().overflow_hidden();
        let title = if p.delta {
            "返工前 → 当前".into()
        } else {
            r.current.as_ref().map_or_else(
                || "审阅".into(),
                |c| {
                    let label = match c.side {
                        Side::Commit { .. } => "初始基线 → HEAD",
                        Side::Index => "HEAD → 索引",
                        Side::Working if c.code == '=' => "原路径核对",
                        Side::Working => "索引 → 工作文件",
                        _ => c.side.label(),
                    };
                    format!("{label}   ·   {}", crate::preview::git::change_text(c))
                },
            )
        };
        let mut bar = shell::toolbar(cx).child(shell::text("current-side", title));
        for (id, label, active) in [
            ("full-file", "展开全文", p.full),
            ("rework-diff", "返工增量", p.delta),
        ] {
            let delta = id == "rework-diff";
            if delta && r.rework.as_ref().is_none_or(|r| r.delta.is_none()) {
                continue;
            }
            bar = bar.child(
                shell::pill(id, label.into(), active)
                    .disabled(self.busy())
                    .on_click(cx.listener(move |v, _, _, cx| {
                        if let Some(p) = v.board.as_mut().and_then(|b| b.changes.as_mut()) {
                            if delta {
                                p.delta = !p.delta
                            } else {
                                p.full = !p.full
                            }
                            p.rebuild();
                            cx.notify();
                        }
                    })),
            );
        }
        if docked {
            let pending_notes = r
                .comments()
                .filter(|n| n.state != NoteState::Resolved)
                .count();
            let notes_label = if b.review_notes_open {
                "收起批注".to_owned()
            } else {
                format!("批注 ({pending_notes})")
            };
            bar = bar.child(
                Button::new("toggle-review-notes")
                    .xsmall()
                    .when(b.review_notes_open, |btn| btn.outline())
                    .when(!b.review_notes_open, |btn| btn.ghost())
                    .icon(shell::icon("message-square").size(px(12.)))
                    .label(notes_label)
                    .on_click(cx.listener(|v, _, _, cx| {
                        if let Some(b) = &mut v.board {
                            b.review_notes_open = !b.review_notes_open;
                            cx.notify();
                        }
                    })),
            );
        }
        panel = panel.child(bar);
        if p.dirty() {
            panel = panel.child(shell::feedback("检测到外部变化，请刷新。".into(), true, cx))
        } else if r.stale() {
            panel = panel.child(shell::toolbar(cx).child(shell::title("原批准失效")).child(
                approve("restart-check", Edit::Recheck, self.busy() || p.delta, cx),
            ))
        } else if !p.delta
            && let Some(c) = &r.current
        {
            let blocked = self.busy() || r.facts.operation.is_some();
            let mut bar = shell::toolbar(cx);
            if matches!(c.side, Side::New | Side::Working) && c.code != '=' {
                let mixed = r.partial_required();
                bar = bar.child(approve(
                    "stage-file",
                    Edit::Stage(Portion::File),
                    blocked || mixed,
                    cx,
                ));
                if let Some(hunk) = p.target.and_then(|i| p.lines()?.0.get(i)?.hunk) {
                    bar = bar.child(approve(
                        "stage-hunk",
                        Edit::Stage(Portion::Hunk(hunk)),
                        blocked,
                        cx,
                    ));
                }
                if !p.selected.is_empty() {
                    bar = bar
                        .child(approve(
                            "stage-rows",
                            Edit::Stage(Portion::Lines(p.selected.clone())),
                            blocked,
                            cx,
                        ))
                        .child(div().text_xs().child(format!("{} 行", p.selected.len())));
                } else if mixed {
                    bar = bar.child(shell::text("mixed", "已有暂存，请选行或块".into()))
                }
            } else if matches!(c.side, Side::Commit { .. } | Side::Index) {
                bar = bar.child(approve(
                    "accept-change",
                    Edit::Accept,
                    blocked || r.book.accepted.contains(c),
                    cx,
                ));
            }
            if let Some(i) = p.target {
                bar = bar.child(approve(
                    "reject-change",
                    Edit::Reject(i, String::new()),
                    self.busy(),
                    cx,
                ));
            } else {
                bar = bar.child(shell::text("line-help", "点选行以批注或部分暂存".into()))
            }
            panel = panel.child(bar)
        }
        if p.visible.is_empty() {
            let hint = if p.delta {
                "前像与当前内容相同".into()
            } else if r.fallback.is_empty() {
                "无可显示差异，可展开全文核对".into()
            } else {
                r.fallback.clone()
            };
            return panel.child(shell::field(0, "差异", hint, cx));
        }
        let code_size = cx.theme().mono_font_size;
        let code_px = f32::from(code_size).clamp(10.0, 20.0);
        let row_h = px((code_px * 1.65).round().max(20.0));
        let row_min_w = px((p.widest_cols as f32 * (code_px * 0.64) + 98. + 48.).min(1_000_000.));
        let list = uniform_list(
            "review-code",
            p.visible.len(),
            cx.processor(move |v, range: std::ops::Range<usize>, _, cx| {
                let Some(p) = v.change_panel() else {
                    return vec![];
                };
                range
                    .filter_map(|row| {
                        let i = *p.visible.get(row)?;
                        let line = p.lines()?.0.get(i)?;
                        let sign = line.sign();
                        let color = match sign {
                            '+' => cx.theme().success,
                            '-' => cx.theme().danger,
                            _ => cx.theme().foreground,
                        };
                        let sign_color = match sign {
                            '+' => cx.theme().success,
                            '-' => cx.theme().danger,
                            _ => cx.theme().muted_foreground,
                        };
                        let checked = !p.delta && p.selected.contains(&i);
                        let active = !p.delta && p.target == Some(i);
                        let old_num = line.old.map_or_else(String::new, |v| v.to_string());
                        let new_num = line.new.map_or_else(String::new, |v| v.to_string());
                        let mark = if checked {
                            "*"
                        } else if row > 0 && p.visible[row - 1] + 1 < i {
                            "…"
                        } else {
                            ""
                        };
                        let row_bg = match sign {
                            '+' => cx.theme().success.opacity(0.08),
                            '-' => cx.theme().danger.opacity(0.08),
                            _ => transparent_black(),
                        };
                        let text = line
                            .text
                            .trim_end_matches(['\n', '\r'])
                            .replace('\t', "    ");
                        Some(
                            shell::row(("review-line", i), checked, active, cx)
                                .h(row_h)
                                .w_full()
                                .min_w(row_min_w)
                                .px_0()
                                .gap_0()
                                .rounded_none()
                                .when(!checked && !active && sign != ' ', |row| row.bg(row_bg))
                                .font_family(cx.theme().mono_font_family.clone())
                                .text_size(code_size)
                                .line_height((row_h - px(2.)).max(px(16.)))
                                .child(
                                    h_flex()
                                        .w(px(98.))
                                        .h_full()
                                        .flex_shrink_0()
                                        .px_1()
                                        .items_center()
                                        .border_r_1()
                                        .border_color(cx.theme().border.opacity(0.4))
                                        .bg(cx.theme().muted.opacity(0.28))
                                        .font_features(shell::tabular_figures())
                                        .text_color(cx.theme().muted_foreground)
                                        .child(
                                            div()
                                                .w(px(10.))
                                                .flex_shrink_0()
                                                .text_center()
                                                .child(mark),
                                        )
                                        .child(
                                            div()
                                                .w(px(33.))
                                                .flex_shrink_0()
                                                .text_right()
                                                .child(old_num),
                                        )
                                        .child(
                                            div()
                                                .w(px(33.))
                                                .flex_shrink_0()
                                                .text_right()
                                                .child(new_num),
                                        )
                                        .child(
                                            div()
                                                .w(px(14.))
                                                .flex_shrink_0()
                                                .text_center()
                                                .text_color(sign_color)
                                                .child(sign.to_string()),
                                        ),
                                )
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .px_2()
                                        .whitespace_nowrap()
                                        .text_color(color)
                                        .child(text),
                                )
                                .when(!p.delta && !v.busy(), |row| {
                                    row.on_click(
                                        cx.listener(move |v, _, w, cx| v.mark_line(i, true, w, cx)),
                                    )
                                }),
                        )
                    })
                    .collect()
            }),
        )
        .track_scroll(&p.scroll)
        .with_horizontal_sizing_behavior(ListHorizontalSizingBehavior::Unconstrained)
        .flex_1()
        .w_full()
        .min_w_0()
        .min_h_0();
        panel.child(
            v_flex()
                .relative()
                .flex_1()
                .w_full()
                .min_w_0()
                .min_h_0()
                .child(list)
                .child(
                    div().absolute().inset_0().child(
                        gpui_kit::component::scroll::Scrollbar::new(&p.scroll)
                            .id("review-code-scrollbar")
                            .mode(gpui_kit::component::scroll::ScrollbarMode::Always)
                            .viewport_from_layout(),
                    ),
                ),
        )
    }

    /// 批注与阻因独立停靠。即使相关文件消失也保留对话和人工重定位入口。
    fn review_notes(&self, p: &Panel, cx: &Context<Self>) -> Div {
        let r = &p.data.review;
        let mut list = v_flex()
            .id("review-threads")
            .children(self.inline_collaboration(r, &p.data.repo, cx))
            .flex_1()
            .w_full()
            .min_w_0()
            .min_h_0()
            .overflow_y_scroll()
            .gap_1()
            .p_1p5();
        for (i, n) in r.comments().enumerate() {
            let id = n.id;
            let status = match n.state {
                NoteState::Open => "打回",
                NoteState::Answered => "待复查",
                NoteState::Resolved => "已核销",
            };
            let repo = p.data.repo.clone();
            let rework = r.rework.as_ref().filter(|re| re.note == id);
            list = list.child(
                shell::row(("thread", i), rework.is_some(), false, cx)
                    .flex_shrink_0()
                    .child(shell::text(
                        ("thread-title", i),
                        format!("{status} · {}  L{}", n.change.path.display(), n.start),
                    ))
                    .when(!self.busy(), |row| {
                        row.on_click(cx.listener(move |v, _, w, cx| {
                            v.open_changes(repo.clone(), None, Some(id), w, cx)
                        }))
                    }),
            );
            if let Some(re) = rework {
                for msg in &n.messages {
                    list = list.child(div().px_2().text_sm().child(msg.clone()))
                }
                let message = match re.position {
                    Position::Ambiguous => "位置不唯一，请在完整差异中重选行".into(),
                    Position::At(at) => format!("当前第 {at} 行"),
                    Position::Empty => "原路径已还原为空或移除，请核对改名".into(),
                };
                list = list.child(div().px_2().text_xs().child(message));
                if re.delta.is_none() {
                    list = list.child(div().px_2().text_xs().child("无可用前像，请复审完整差异"))
                }
                if n.state != NoteState::Resolved {
                    let locked = p.dirty() || self.busy() || p.delta || r.stale();
                    if let Some(i) = p.target {
                        list = list.child(approve("move-note", Edit::Move(id, i), locked, cx));
                    }
                    if n.state == NoteState::Open {
                        list = list.child(approve(
                            "answer-note",
                            Edit::Respond(id, String::new()),
                            locked,
                            cx,
                        ));
                    }
                    if matches!(re.position, Position::At(_)) {
                        list = list.child(approve(
                            "again-note",
                            Edit::Again(id, String::new()),
                            locked,
                            cx,
                        ))
                    }
                    list = list.child(approve(
                        "resolve-note",
                        Edit::Resolve(id),
                        locked || re.position == Position::Ambiguous,
                        cx,
                    ));
                }
            }
        }
        for (i, msg) in r.blockers().into_iter().enumerate() {
            list = list.child(shell::field(i, "待处理", msg, cx))
        }
        for (i, msg) in r.facts.overlap.iter().enumerate() {
            list = list.child(shell::field(i + 100, "同仓路径重叠", msg.clone(), cx))
        }
        shell::panel(cx)
            .size_full()
            .min_w_0()
            .overflow_hidden()
            .child(shell::toolbar(cx).child(shell::title(format!(
                    "批注   {} 待核销",
                    r.comments()
                        .filter(|n| n.state != NoteState::Resolved)
                        .count()
                ))))
            .child(list)
    }

    /// 使用与 Git 页相同的停靠开关并支持三栏拖拽缩放。切换详情不会丢弃输入或重置位置。
    pub(in crate::preview::work) fn changes_body(
        &self,
        b: &Board,
        p: &Panel,
        w: &Window,
        cx: &Context<Self>,
    ) -> Div {
        let docked = self.docked(w);
        let group = h_resizable("work-review-split")
            .with_state(&b.review_panes)
            .child(
                resizable_panel()
                    .size(px(248.))
                    .flex_grow_0()
                    .size_range(px(190.)..px(420.))
                    .child(self.review_files(b, p, cx)),
            )
            .child(
                resizable_panel()
                    .size_range(px(320.)..Pixels::MAX)
                    .child(self.review_code(b, p, docked, cx)),
            )
            .child(
                resizable_panel()
                    .visible(docked && b.review_notes_open)
                    .size(px(248.))
                    .flex_grow_0()
                    .size_range(px(180.)..px(420.))
                    .child(self.review_notes(p, cx)),
            );
        v_flex()
            .flex_1()
            .w_full()
            .min_w_0()
            .min_h_0()
            .overflow_hidden()
            .child(group)
    }
}
