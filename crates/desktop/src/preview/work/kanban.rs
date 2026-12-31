//! 5 列状态看板（待分诊 / 已立项 / 进行中 / 验收中 / 已完成）。
//! 与左侧筛选、分组、概览、底栏及 MCP 共用 `WorkBucket` 口径；严禁拖拽绕过交付门禁。

use super::*;

impl WorkspacePreview {
    /// 渲染 5 列状态看板视图。
    pub(super) fn work_kanban(&self, b: &Board, cx: &Context<Self>) -> Div {
        let mut cols: [(&'static str, shell::Tone, Vec<&Entry>); 5] = [
            ("待分诊", shell::Tone::Warning, Vec::new()),
            ("已立项", shell::Tone::Neutral, Vec::new()),
            ("进行中", shell::Tone::Primary, Vec::new()),
            ("验收中", shell::Tone::Warning, Vec::new()),
            ("已完成", shell::Tone::Success, Vec::new()),
        ];
        for e in &b.entries {
            match e.bucket() {
                WorkBucket::Triage => cols[0].2.push(e),
                WorkBucket::Ready => cols[1].2.push(e),
                WorkBucket::InProgress => cols[2].2.push(e),
                WorkBucket::Review => cols[3].2.push(e),
                WorkBucket::Done => cols[4].2.push(e),
            }
        }

        let has_active_filter = b.query.queue != WorkQueueFilter::All
            || b.query.extra_filter_count() > 0
            || !b.query.search.trim().is_empty();
        let bar = shell::toolbar(cx)
            .child(shell::title(format!(
                "状态看板  ·  {} 项可见",
                b.entries.len()
            )))
            .when(has_active_filter, |t| {
                t.child(shell::badge("已应用筛选", shell::Tone::Primary, cx))
                    .child(
                        Button::new("kanban-clear-filters")
                            .xsmall()
                            .ghost()
                            .label("清空筛选")
                            .on_click(cx.listener(|v, _, w, cx| {
                                if let Some(b) = &mut v.board {
                                    b.query.queue = WorkQueueFilter::All;
                                    b.query.clear_extra_filters();
                                    b.query.search.clear();
                                    b.search.update(cx, |s, cx| s.set_value("", w, cx));
                                    b.update(cx);
                                    cx.notify();
                                }
                            })),
                    )
            })
            .child(
                div()
                    .min_w_0()
                    .truncate()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child("点击卡片进入三栏工作台（不支持拖拽绕过审批门禁）"),
            )
            .child(
                Button::new("kanban-back-workbench")
                    .small()
                    .outline()
                    .icon(shell::icon("columns-3").size(px(13.)))
                    .label("返回三栏工作台")
                    .on_click(cx.listener(|v, _, w, cx| {
                        if let Some(b) = &mut v.board {
                            b.view_mode = WorkViewMode::Workbench;
                            w.focus(&b.list_focus, cx);
                            cx.notify();
                        }
                    })),
            )
            .child(
                Button::new("kanban-new-work")
                    .small()
                    .primary()
                    .icon(shell::icon("plus").size(px(13.)))
                    .label("新建")
                    .on_click(cx.listener(|v, _, w, cx| v.trigger_new_requirement(w, cx))),
            );

        let mut grid = h_flex()
            .id("kanban-grid")
            .flex_1()
            .min_h_0()
            .min_w_0()
            .w_full()
            .gap_3()
            .p_3()
            .overflow_x_scroll();

        for (ci, (title, tone, items)) in cols.into_iter().enumerate() {
            let col_count = items.len();
            let mut list = v_flex()
                .id(SharedString::from(format!("kanban-col-{ci}")))
                .flex_1()
                .min_h_0()
                .gap_2()
                .p_2()
                .overflow_y_scroll();
            if items.is_empty() {
                list = list.child(
                    div()
                        .py_6()
                        .text_center()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child("暂无条目"),
                );
            } else {
                const MAX_VISIBLE_CARDS: usize = 100;
                let total_items = items.len();
                for (ri, e) in items.into_iter().take(MAX_VISIBLE_CARDS).enumerate() {
                    let focus = e.focus.clone();
                    let id_str = e.id.clone();
                    let title_str = e.title.clone();
                    let card = v_flex()
                        .id(SharedString::from(format!("kb-card-{ci}-{ri}")))
                        .w_full()
                        .flex_shrink_0()
                        .p_2p5()
                        .gap_1p5()
                        .rounded(px(8.))
                        .border_1()
                        .border_color(crate::themes::elevated_border(cx))
                        .bg(shell::card_bg(cx))
                        .shadow(shell::card_shadow(cx))
                        .cursor_pointer()
                        .hover(|s| s.border_color(cx.theme().primary.opacity(0.6)))
                        .child(
                            h_flex()
                                .w_full()
                                .items_center()
                                .justify_between()
                                .gap_1()
                                .child(
                                    div()
                                        .text_size(crate::themes::type_scale(cx).caption)
                                        .font_family(cx.theme().mono_font_family.clone())
                                        .text_color(cx.theme().muted_foreground)
                                        .truncate()
                                        .child(id_str),
                                )
                                .when(e.has_pending_draft, |r| {
                                    r.child(shell::badge("草案", shell::Tone::Warning, cx))
                                })
                                .when(!e.has_pending_draft && e.is_blocked, |r| {
                                    r.child(shell::badge("阻断", shell::Tone::Danger, cx))
                                })
                                .when(
                                    !e.has_pending_draft && !e.is_blocked && e.idle_wt_count > 0,
                                    |r| r.child(shell::badge("闲置", shell::Tone::Warning, cx)),
                                ),
                        )
                        .child(
                            div()
                                .text_xs()
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(cx.theme().foreground)
                                .line_height(px(17.))
                                .child(title_str),
                        )
                        .child(
                            h_flex()
                                .w_full()
                                .flex_wrap()
                                .items_center()
                                .gap_1()
                                .when_some(e.governance, |r, g| {
                                    r.child(shell::badge(g.label(), shell::Tone::Neutral, cx))
                                })
                                .when(e.wt_count > 0, |r| {
                                    r.child(shell::badge(
                                        format!("{} 树", e.wt_count),
                                        shell::Tone::Primary,
                                        cx,
                                    ))
                                })
                                .children(e.tags.iter().take(2).map(|tag| {
                                    shell::badge(tag.clone(), shell::Tone::Neutral, cx)
                                })),
                        )
                        .on_click(cx.listener(move |v, _, w, cx| {
                            if let Some(b) = &mut v.board {
                                b.view_mode = WorkViewMode::Workbench;
                                w.focus(&b.list_focus, cx);
                            }
                            v.pick_work(focus.clone(), w, cx);
                        }));
                    list = list.child(card);
                }
                if total_items > MAX_VISIBLE_CARDS {
                    list = list.child(
                        div()
                            .py_2()
                            .text_center()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child(format!(
                                "仅展示前 {MAX_VISIBLE_CARDS} 项（共 {total_items} 项），请使用筛选收窄"
                            )),
                    );
                }
            }
            grid = grid.child(
                v_flex()
                    .flex_1()
                    .min_w(px(240.))
                    .h_full()
                    .rounded(px(9.))
                    .border_1()
                    .border_color(cx.theme().border)
                    .bg(shell::pane_bg(cx))
                    .overflow_hidden()
                    .child(
                        h_flex()
                            .w_full()
                            .px_3()
                            .py_2()
                            .items_center()
                            .justify_between()
                            .border_b_1()
                            .border_color(cx.theme().border.opacity(0.65))
                            .child(shell::status_pill(title, tone, true, cx))
                            .child(shell::count_badge(col_count, cx)),
                    )
                    .child(list),
            );
        }

        shell::panel(cx)
            .flex_1()
            .w_full()
            .h_full()
            .child(bar)
            .child(grid)
    }
}
