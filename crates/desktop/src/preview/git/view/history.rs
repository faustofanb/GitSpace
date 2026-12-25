//! Git 提交历史列表、提交文件清单、差异详情、作者筛选与中栏视图。

use super::*;

/// 提交历史表头与每一行共享的列布局参数，确保拖拽列宽后严格像素对齐。
#[derive(Clone, Copy)]
struct CommitCols {
    show_author: bool,
    show_date: bool,
    show_sha: bool,
    author_w: Pixels,
    date_w: Pixels,
    sha_w: Pixels,
}

impl CommitCols {
    fn from_state(ui: &WorkspaceUiState, room: Pixels) -> Self {
        Self {
            show_author: ui.git_show_author && room >= px(455.),
            show_date: ui.git_show_date && room >= px(560.),
            show_sha: ui.git_show_sha,
            author_w: px(ui.git_col_author_w as f32),
            date_w: px(ui.git_col_date_w as f32),
            sha_w: px(ui.git_col_sha_w as f32),
        }
    }
}

/// 按引用类别渲染结构化徽标（当前分支、工作树、本地分支、标签、远端）。
fn render_ref_badge_chip(badge: &RefBadge, max_w: Pixels, cx: &App) -> AnyElement {
    let t = cx.theme();
    let (icon, color, bg, bold) = match badge.kind {
        RefBadgeKind::CurrentBranch => ("git-branch", t.success, t.success.opacity(0.14), true),
        RefBadgeKind::WorktreeBranch => ("folder-git-2", t.warning, t.warning.opacity(0.14), false),
        RefBadgeKind::LocalBranch => ("git-branch", t.link, t.link.opacity(0.11), false),
        RefBadgeKind::Tag => ("tag", t.warning, t.warning.opacity(0.10), false),
        RefBadgeKind::RemoteBranch => ("cloud", t.muted_foreground, t.muted.opacity(0.75), false),
    };
    h_flex()
        .max_w(max_w)
        .min_w_0()
        .gap_1()
        .rounded(px(4.))
        .px_1()
        .h(px(18.))
        .bg(bg)
        .text_color(color)
        .child(shell::icon(icon).size(px(11.)))
        .child(
            div()
                .text_size(crate::themes::type_scale(cx).caption)
                .when(bold, |d| d.font_weight(FontWeight::SEMIBOLD))
                .truncate()
                .child(badge.label.clone()),
        )
        .into_any_element()
}

/// 渲染提交行的作者、日期、提交号列，精确镜像表头的 7px 拖拽把手与右侧 22px 列配置按钮占位。
fn append_commit_meta_cols(
    mut line: Stateful<Div>,
    c: &Commit,
    cols: CommitCols,
    relative_time: bool,
    is_dark: bool,
    cx: &App,
) -> Stateful<Div> {
    let _ = is_dark;
    if cols.show_author {
        let name = c.author.clone();
        let initial = name
            .chars()
            .next()
            .unwrap_or('?')
            .to_uppercase()
            .to_string();
        let palette = crate::themes::graph_palette_for(cx);
        let bucket = name
            .bytes()
            .fold(0usize, |acc, b| acc.wrapping_add(b as usize))
            % palette.len();
        let avatar_color = palette[bucket];
        line = line.child(div().w(px(7.)).flex_shrink_0()).child(
            h_flex()
                .flex_shrink_0()
                .w(cols.author_w)
                .gap_1()
                .child(
                    div()
                        .size(px(17.))
                        .flex_shrink_0()
                        .rounded_full()
                        .text_center()
                        .text_size(crate::themes::type_scale(cx).micro)
                        .line_height(px(17.))
                        .bg(avatar_color.opacity(0.14))
                        .text_color(avatar_color)
                        .child(initial),
                )
                .child(div().truncate().text_xs().child(name)),
        );
    }
    if cols.show_date {
        let date_str = if relative_time {
            format_relative_date(&c.time)
        } else {
            c.time.chars().take(10).collect::<String>()
        };
        line = line.child(div().w(px(7.)).flex_shrink_0()).child(
            div()
                .flex_shrink_0()
                .w(cols.date_w)
                .font_family(cx.theme().mono_font_family.clone())
                .font_features(shell::tabular_figures())
                .text_xs()
                .text_color(cx.theme().muted_foreground)
                .child(date_str),
        );
    }
    if cols.show_sha {
        line = line.child(div().w(px(7.)).flex_shrink_0()).child(
            div()
                .text_size(crate::themes::type_scale(cx).caption)
                .w(cols.sha_w)
                .flex_shrink_0()
                .text_right()
                .font_family(cx.theme().mono_font_family.clone())
                .font_features(shell::tabular_figures())
                .text_color(cx.theme().muted_foreground)
                .child(c.oid.short().to_owned()),
        );
    }
    line.child(div().w(px(22.)).flex_shrink_0())
}

impl WorkspacePreview {
    /// 提交行显示实际引用、作者、短号与日期；未过滤时靠近底部自动预取下一页，也支持全仓检索结果视图。
    pub(super) fn history_list(&self, p: &GitPage, room: Pixels, cx: &Context<Self>) -> AnyElement {
        if let Some(fs) = &p.full_search {
            if fs.commits.is_empty() {
                return v_flex()
                    .flex_1()
                    .min_h_0()
                    .items_center()
                    .justify_center()
                    .gap_2()
                    .child(shell::empty(
                        "search-x",
                        "全仓未找到匹配提交",
                        "尝试调整关键词或切换检索前缀（path: / diff: / author:）。",
                        cx,
                    ))
                    .child(
                        Button::new("fs-empty-back")
                            .xsmall()
                            .outline()
                            .label("返回拓扑历史")
                            .on_click(cx.listener(|v, _, _, cx| v.clear_full_search(cx))),
                    )
                    .into_any_element();
            }
            let count = fs.commits.len();
            let cols = CommitCols::from_state(&self.ui_state, room);
            let rel_time = self.ui_state.git_relative_time;
            return uniform_list(
                "full-search-commits",
                count,
                cx.processor(move |v, range: std::ops::Range<usize>, w, cx| {
                    let Some(p) = &v.git else { return vec![] };
                    let Some(fs) = &p.full_search else {
                        return vec![];
                    };
                    let is_dark = cx.theme().is_dark();
                    let sel_accent = shell::selection_accent(cx);
                    let list_focused = p.layout.list_focus.is_focused(w) || v.focus.is_focused(w);
                    let list_focus_cb = p.layout.list_focus.clone();
                    let sel_bg = if list_focused {
                        cx.theme().list_active
                    } else {
                        crate::themes::list_active_unfocused(cx)
                    };
                    range
                        .filter_map(|row| {
                            let c = fs.commits.get(row)?;
                            let selected = fs.selected == Some(row);
                            let is_head = p.snapshot.oid.as_ref() == Some(&c.oid);
                            let names = p.badges.get(&c.oid);
                            let labels = names
                                .map(|list| {
                                    list.iter()
                                        .map(|b| b.label.as_str())
                                        .collect::<Vec<_>>()
                                        .join(", ")
                                })
                                .unwrap_or_default();
                            let hint = format!(
                                "{}\n{}   {}\n{}  {}",
                                c.subject,
                                c.author,
                                c.time,
                                c.oid.as_str(),
                                labels
                            );
                            let fl = gitspace_domain::history::FilteredLane {
                                node: 0,
                                color: row % 8,
                                up_dashed: row > 0,
                                down_dashed: row + 1 < fs.commits.len(),
                                down_direct: false,
                                kind: if c.parents.is_empty() {
                                    gitspace_domain::history::NodeKind::Root
                                } else if c.parents.len() > 1 {
                                    gitspace_domain::history::NodeKind::Merge
                                } else {
                                    gitspace_domain::history::NodeKind::Regular
                                },
                            };
                            let mut line = h_flex()
                                .id(("fs-commit", row))
                                .relative()
                                .h(px(30.))
                                .w_full()
                                .pl(px(8.))
                                .pr(px(8.))
                                .gap(px(4.))
                                .rounded(px(5.))
                                .border_1()
                                .text_size(crate::themes::type_scale(cx).compact)
                                .cursor_pointer()
                                .when(selected, |e| {
                                    e.bg(sel_bg)
                                        .when(list_focused, |e| {
                                            e.border_color(sel_accent.opacity(if is_dark {
                                                0.40
                                            } else {
                                                0.32
                                            }))
                                            .child(
                                                div()
                                                    .absolute()
                                                    .left_0()
                                                    .top(px(5.))
                                                    .bottom(px(5.))
                                                    .w(px(3.))
                                                    .rounded_r(px(2.))
                                                    .bg(sel_accent),
                                            )
                                        })
                                        .when(!list_focused, |e| {
                                            e.border_color(transparent_black())
                                        })
                                })
                                .when(!selected, |e| {
                                    e.border_color(transparent_black())
                                        .hover(|s| s.bg(cx.theme().list_hover))
                                })
                                .child(
                                    div()
                                        .w(px(20.))
                                        .h(px(30.))
                                        .flex_shrink_0()
                                        .overflow_hidden()
                                        .child(filtered_graph(
                                            fl,
                                            row > 0,
                                            px(20.),
                                            selected,
                                            is_head,
                                        )),
                                );
                            if let Some(ref_list) = names {
                                let max_badges = if is_head { 1 } else { 2 };
                                let max_w = (room * 0.19).min(px(128.));
                                for badge in ref_list.iter().take(max_badges) {
                                    line = line.child(render_ref_badge_chip(badge, max_w, cx));
                                }
                                if ref_list.len() > max_badges {
                                    let extra = ref_list.len() - max_badges;
                                    line = line.child(
                                        div()
                                            .flex_shrink_0()
                                            .rounded(px(4.))
                                            .px_1()
                                            .h(px(18.))
                                            .line_height(px(18.))
                                            .bg(cx.theme().muted)
                                            .text_size(crate::themes::type_scale(cx).micro)
                                            .text_color(cx.theme().muted_foreground)
                                            .child(format!("+{extra}")),
                                    );
                                }
                            }
                            line = line.child(
                                div()
                                    .min_w_0()
                                    .flex_1()
                                    .truncate()
                                    .when(selected, |el| el.font_weight(FontWeight::SEMIBOLD))
                                    .child(first_line(&c.subject).to_owned()),
                            );
                            let id = c.oid.clone();
                            let owner = cx.weak_entity();
                            let ticket = v.ticket;
                            Some(
                                append_commit_meta_cols(line, c, cols, rel_time, is_dark, cx)
                                    .tooltip(move |w, cx| Tooltip::new(hint.clone()).build(w, cx))
                                    .on_click(cx.listener({
                                        let list_focus_row = list_focus_cb.clone();
                                        move |v, _, w, cx| {
                                            w.focus(&list_focus_row, cx);
                                            v.select_full_search_commit(row, w, cx);
                                        }
                                    }))
                                    .context_menu(move |menu, _, cx| {
                                        super::commands::object_menu(
                                            menu,
                                            owner.clone(),
                                            ticket,
                                            id.clone(),
                                            None,
                                            cx,
                                        )
                                    }),
                            )
                        })
                        .collect()
                }),
            )
            .track_scroll(&p.scroll)
            .flex_1()
            .min_h_0()
            .mx_1()
            .into_any_element();
        }
        let search_text_non_empty = !p.search.read(cx).value().trim().is_empty();
        if let Some((mode, term)) = p.search_request(cx)
            && p.found.is_none()
        {
            if self.is_loading(Lane::GitSearch) {
                return v_flex()
                    .flex_1()
                    .min_h_0()
                    .child(
                        h_flex()
                            .px_3()
                            .pt_2()
                            .gap_2()
                            .items_center()
                            .child(Spinner::new().xsmall())
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(cx.theme().muted_foreground)
                                    .child("正在后台检索提交历史…"),
                            ),
                    )
                    .child(shell::skeleton_list(6, cx))
                    .into_any_element();
            }
            let kind = match mode {
                HistorySearch::Path => "文件路径",
                HistorySearch::Delta => "增删行文字",
            };
            let info = if term.is_empty() {
                "在前缀后输入搜索文字，回车查询。"
            } else {
                "按回车搜索已载入提交，或直接检索全仓历史。"
            };
            return v_flex()
                .flex_1()
                .min_h_0()
                .items_center()
                .justify_center()
                .gap_2()
                .child(shell::empty("search-code", kind, info, cx))
                .when(!term.is_empty(), |el| {
                    el.child(
                        Button::new("search-full-pending")
                            .xsmall()
                            .outline()
                            .icon(shell::icon("search").size(px(12.)))
                            .label("搜索全仓历史")
                            .on_click(cx.listener(|v, _, w, cx| v.search_full_history(w, cx))),
                    )
                })
                .into_any_element();
        }
        if p.visible.is_empty() {
            return v_flex()
                .flex_1()
                .min_h_0()
                .items_center()
                .justify_center()
                .gap_2()
                .child(shell::empty(
                    "git-commit-horizontal",
                    "没有匹配的提交",
                    "调整引用范围、清空筛选，或突破当前分页搜索全仓。",
                    cx,
                ))
                .when(search_text_non_empty, |el| {
                    el.child(
                        Button::new("search-full-empty")
                            .xsmall()
                            .outline()
                            .icon(shell::icon("search").size(px(12.)))
                            .label("搜索全仓历史")
                            .on_click(cx.listener(|v, _, w, cx| v.search_full_history(w, cx))),
                    )
                })
                .into_any_element();
        }
        let columns = p.max_lane.min(if room < px(490.) { 4 } else { 9 });
        let complete = p.visible.len() == p.snapshot.commits.len() && !p.graph.is_empty();
        let graph_width = if complete {
            px(12. + 11. * columns as f32)
        } else {
            px(20.)
        };
        let cols = CommitCols::from_state(&self.ui_state, room);
        let rel_time = self.ui_state.git_relative_time;
        let filtered_arc = p.filtered_graph.clone();
        uniform_list(
            "commits",
            p.visible.len(),
            cx.processor(move |v, range: std::ops::Range<usize>, w, cx| {
                let Some(p) = &v.git else { return vec![] };
                // 仅在未过滤的完整拓扑视图靠近底部时自动预取，避免过滤命中 <30 条时无限连环拉取至 10,000 条。
                let unfiltered = p.visible.len() == p.snapshot.commits.len()
                    && p.full_search.is_none()
                    && p.author.is_none()
                    && p.search.read(cx).value().trim().is_empty();
                if unfiltered
                    && range.end + 30 >= p.visible.len()
                    && p.snapshot.has_more
                    && p.snapshot.commits.len() < 10_000
                    && p.page_error.is_none()
                    && !v.is_loading(Lane::GitPageMore)
                    && !v.is_loading(Lane::GitRepo)
                {
                    cx.defer_in(w, |view, window, cx| {
                        view.load_more_commits(window, cx);
                    });
                }
                range
                    .filter_map(|row| {
                        let i = *p.visible.get(row)?;
                        let c = p.snapshot.commits.get(i)?;
                        let selected = Some(i) == p.detail.commit;
                        let is_head = p.snapshot.oid.as_ref() == Some(&c.oid);
                        let names = p.badges.get(&c.oid);
                        let labels = names
                            .map(|list| {
                                list.iter()
                                    .map(|b| b.label.as_str())
                                    .collect::<Vec<_>>()
                                    .join(", ")
                            })
                            .unwrap_or_default();
                        let hint = format!(
                            "{}\n{}   {}\n{}  {}",
                            c.subject,
                            c.author,
                            c.time,
                            c.oid.as_str(),
                            labels
                        );
                        let is_dark = cx.theme().is_dark();
                        let sel_accent = shell::selection_accent(cx);
                        let list_focused =
                            p.layout.list_focus.is_focused(w) || v.focus.is_focused(w);
                        let list_focus_cb = p.layout.list_focus.clone();
                        let mut line = h_flex()
                            .id(("commit", i))
                            .relative()
                            .h(px(30.))
                            .w_full()
                            .pl(px(8.))
                            .pr(px(8.))
                            .gap(px(4.))
                            .rounded(px(5.))
                            .border_1()
                            .text_size(crate::themes::type_scale(cx).compact)
                            .cursor_pointer()
                            .when(selected && list_focused, |e| {
                                e.bg(cx.theme().list_active)
                                    .border_color(sel_accent.opacity(if is_dark {
                                        0.40
                                    } else {
                                        0.32
                                    }))
                                    .child(
                                        div()
                                            .absolute()
                                            .left_0()
                                            .top(px(5.))
                                            .bottom(px(5.))
                                            .w(px(3.))
                                            .rounded_r(px(2.))
                                            .bg(sel_accent),
                                    )
                            })
                            .when(selected && !list_focused, |e| {
                                e.bg(crate::themes::list_active_unfocused(cx))
                                    .border_color(cx.theme().border.opacity(0.85))
                                    .child(
                                        div()
                                            .absolute()
                                            .left_0()
                                            .top(px(6.))
                                            .bottom(px(6.))
                                            .w(px(2.))
                                            .rounded_r(px(2.))
                                            .bg(cx.theme().muted_foreground.opacity(0.55)),
                                    )
                            })
                            .when(!selected, |e| {
                                e.border_color(transparent_black())
                                    .hover(|s| s.bg(cx.theme().list_hover))
                            });
                        if complete && let Some(lane) = p.graph.get(i) {
                            line = line.child(
                                div()
                                    .w(graph_width)
                                    .h(px(30.))
                                    .flex_shrink_0()
                                    .overflow_hidden()
                                    .child(graph(
                                        lane.clone(),
                                        columns,
                                        graph_width,
                                        selected,
                                        is_head,
                                        false,
                                    )),
                            );
                        } else if !complete && let Some(&fl) = filtered_arc.get(row) {
                            line = line.child(
                                div()
                                    .w(graph_width)
                                    .h(px(30.))
                                    .flex_shrink_0()
                                    .overflow_hidden()
                                    .child(filtered_graph(
                                        fl,
                                        row > 0,
                                        graph_width,
                                        selected,
                                        is_head,
                                    )),
                            );
                        }
                        if is_head {
                            let color = cx.theme().success;
                            line = line.child(
                                h_flex()
                                    .flex_shrink_0()
                                    .gap_1()
                                    .rounded(px(4.))
                                    .px_1()
                                    .h(px(18.))
                                    .bg(color.opacity(0.13))
                                    .text_color(color)
                                    .child(shell::icon("circle-dot").size(px(11.)))
                                    .child(
                                        div()
                                            .text_size(crate::themes::type_scale(cx).caption)
                                            .child("当前"),
                                    ),
                            );
                        }
                        if let Some(ref_list) = names {
                            let max_badges = if is_head { 1 } else { 2 };
                            let max_w = (room * 0.19).min(px(128.));
                            for badge in ref_list.iter().take(max_badges) {
                                line = line.child(render_ref_badge_chip(badge, max_w, cx));
                            }
                            if ref_list.len() > max_badges {
                                let extra = ref_list.len() - max_badges;
                                line = line.child(
                                    div()
                                        .flex_shrink_0()
                                        .rounded(px(4.))
                                        .px_1()
                                        .h(px(18.))
                                        .line_height(px(18.))
                                        .bg(cx.theme().muted)
                                        .text_size(crate::themes::type_scale(cx).micro)
                                        .text_color(cx.theme().muted_foreground)
                                        .child(format!("+{extra}")),
                                );
                            }
                        }
                        line = line.child(
                            div()
                                .min_w_0()
                                .flex_1()
                                .truncate()
                                .when(selected, |el| el.font_weight(FontWeight::SEMIBOLD))
                                .child(first_line(&c.subject).to_owned()),
                        );
                        let id = c.oid.clone();
                        let owner = cx.weak_entity();
                        let ticket = v.ticket;
                        Some(
                            append_commit_meta_cols(line, c, cols, rel_time, is_dark, cx)
                                .tooltip(move |w, cx| Tooltip::new(hint.clone()).build(w, cx))
                                .on_click(cx.listener(move |v, _, w, cx| {
                                    w.focus(&list_focus_cb, cx);
                                    v.git_detail(Some(i), 0, w, cx);
                                }))
                                .context_menu(move |menu, _, cx| {
                                    super::commands::object_menu(
                                        menu,
                                        owner.clone(),
                                        ticket,
                                        id.clone(),
                                        None,
                                        cx,
                                    )
                                }),
                        )
                    })
                    .collect()
            }),
        )
        .track_scroll(&p.scroll)
        .flex_1()
        .min_h_0()
        .mx_1()
        .into_any_element()
    }

    /// 变更清单支持列表与折叠目录树两种虚拟化视图，右键可复制路径、查文件历史或预览暂存。
    pub(super) fn git_files(&self, p: &GitPage, cx: &Context<Self>) -> AnyElement {
        if self.is_loading(Lane::GitCommit) && p.detail.files.is_empty() {
            return shell::skeleton_list(6, cx).into_any_element();
        }
        if p.detail.files.is_empty() {
            return shell::empty("files", "无文件差异", "当前比较范围内没有可见修改。", cx)
                .into_any_element();
        }
        let tree_mode = p.file_tree_mode;
        let entries: Rc<Vec<FileEntry>> = if tree_mode {
            p.detail.cached_file_tree(&p.folded_dirs)
        } else {
            Rc::new(
                (0..p.detail.files.len())
                    .map(|index| FileEntry::File { index, depth: 0 })
                    .collect(),
            )
        };
        let row_count = entries.len();
        uniform_list(
            "git-files",
            row_count,
            cx.processor(move |v, range: std::ops::Range<usize>, w, cx| {
                let Some(p) = &v.git else { return vec![] };
                let primary_working = p.mode == GitMode::Changes;
                let detail_focused = p.layout.detail_focus.is_focused(w);
                range
                    .filter_map(|pos| match entries.get(pos)? {
                        FileEntry::Dir {
                            key,
                            name,
                            depth,
                            count,
                            folded,
                        } => {
                            let toggle_key = key.clone();
                            let indent = 8. + (*depth).min(16) as f32 * 14.;
                            Some(
                                shell::row(("fdir", pos), false, false, cx)
                                    .h(px(26.))
                                    .pl(px(indent))
                                    .gap_1()
                                    .text_size(crate::themes::type_scale(cx).compact)
                                    .text_color(cx.theme().muted_foreground)
                                    .child(
                                        shell::icon(if *folded {
                                            "chevron-right"
                                        } else {
                                            "chevron-down"
                                        })
                                        .size(px(13.)),
                                    )
                                    .child(
                                        shell::icon(if *folded { "folder" } else { "folder-open" })
                                            .size(px(14.)),
                                    )
                                    .child(div().flex_1().min_w_0().truncate().child(name.clone()))
                                    .child(shell::count_badge(*count, cx))
                                    .on_click(cx.listener(move |v, _, _, cx| {
                                        if let Some(p) = &mut v.git {
                                            if !p.folded_dirs.remove(&toggle_key) {
                                                p.folded_dirs.insert(toggle_key.clone());
                                            }
                                            cx.notify();
                                        }
                                    }))
                                    .into_any_element(),
                            )
                        }
                        FileEntry::File { index, depth } => {
                            let i = *index;
                            let f = p.detail.files.get(i)?;
                            let path = change_text(f);
                            let rel_copy = f.path.display().to_string();
                            let hist_path = f.path.clone();
                            let file = f
                                .path
                                .file_name()
                                .unwrap_or_default()
                                .to_string_lossy()
                                .to_string();
                            let parent = if tree_mode {
                                String::new()
                            } else {
                                f.path
                                    .parent()
                                    .map(|p| p.display().to_string())
                                    .unwrap_or_default()
                            };
                            let indent = 8.
                                + (*depth).min(16) as f32 * 14.
                                + if tree_mode { 16. } else { 0. };
                            let selected = p.detail.row == Some(i);
                            let is_staged = f.side == Side::Index;
                            let stageable = primary_working && f.side != Side::Conflict;
                            let (badge_color, name_color, strike) = git_change_style(f.code, cx);
                            let is_deleted = f.code == 'D';
                            let is_untracked = f.side == Side::New;
                            let owner = cx.weak_entity();
                            Some(
                                shell::selectable_row_focused(
                                    ("file", i),
                                    selected,
                                    detail_focused,
                                    cx,
                                )
                                .h(px(28.))
                                .pl(px(indent))
                                .gap_1p5()
                                .text_size(crate::themes::type_scale(cx).compact)
                                .child(shell::file_type_icon(&f.path, is_deleted, cx))
                                .when(p.mode == GitMode::Changes, |e| {
                                    e.child(
                                        div()
                                            .text_xs()
                                            .w(px(44.))
                                            .text_color(cx.theme().muted_foreground)
                                            .child(f.side.label()),
                                    )
                                })
                                .child(
                                    div()
                                        .min_w_0()
                                        .when(!tree_mode, |e| e.max_w(relative(0.64)))
                                        .when(tree_mode, |e| e.flex_1())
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
                                            .text_xs()
                                            .text_color(cx.theme().muted_foreground)
                                            .truncate()
                                            .child(parent),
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
                                        .border_color(badge_color.opacity(0.32))
                                        .text_color(badge_color)
                                        .text_center()
                                        .line_height(px(16.))
                                        .font_family(cx.theme().mono_font_family.clone())
                                        .text_size(crate::themes::type_scale(cx).micro)
                                        .font_weight(FontWeight::BOLD)
                                        .child(f.code.to_string()),
                                )
                                .tooltip({
                                    let status_tip = format!(
                                        "{path}\n状态：{}",
                                        git_change_status_label(f.code)
                                    );
                                    move |w, cx| Tooltip::new(status_tip.clone()).build(w, cx)
                                })
                                .on_click(cx.listener(move |v, _, w, cx| {
                                    if let Some(fh) =
                                        v.git.as_ref().map(|p| p.layout.detail_focus.clone())
                                    {
                                        w.focus(&fh, cx);
                                    }
                                    v.git_patch(i, w, cx);
                                }))
                                .context_menu(move |mut menu, w, cx| {
                                    let _ = &rel_copy;
                                    let hp = hist_path.clone();
                                    let o_hist = owner.clone();
                                    let o_stage = owner.clone();
                                    if stageable {
                                        menu = menu
                                            .item(
                                                PopupMenuItem::new(if is_staged {
                                                    "预览取消暂存"
                                                } else {
                                                    "预览暂存文件"
                                                })
                                                .icon(shell::icon(if is_staged {
                                                    "minus"
                                                } else {
                                                    "plus"
                                                }))
                                                .on_click(move |_, w, cx| {
                                                    let _ = o_stage.update(cx, |v, cx| {
                                                        v.stage_file_row(i, w, cx);
                                                    });
                                                }),
                                            )
                                            .separator();
                                    }
                                    menu = append_open_and_locate_items(
                                        menu,
                                        &owner,
                                        hp.clone(),
                                        OpenMenuOpts {
                                            is_dir: false,
                                            is_deleted,
                                            allow_repo_files: !is_untracked,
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
                                                .icon(shell::menu_icon("file-clock"))
                                                .on_click(move |_, w, cx| {
                                                    let _ = o_hist.update(cx, |v, cx| {
                                                        v.search_file_history(&hp, w, cx);
                                                    });
                                                }),
                                        );
                                    }
                                    menu.scrollable(true).max_h(px(460.))
                                })
                                .into_any_element(),
                            )
                        }
                    })
                    .collect()
            }),
        )
        .flex_1()
        .min_h_0()
        .mx_1()
        .track_scroll(&p.files_scroll)
        .into_any_element()
    }
    /// 对比状态区分父对象和用户指定的两端，交换版本也必须重新读取。
    pub(super) fn git_details(&self, p: &GitPage, cx: &Context<Self>) -> Div {
        if p.mode == GitMode::Files {
            return self.repo_file_panel(p, cx);
        }
        let mut panel = pane(cx);
        let mut header = shell::toolbar(cx).flex_shrink_0().gap_1().px_2();
        if let Some(cp_diff) = &p.checkpoints.active_diff {
            header = header
                .child(shell::icon("history").size(px(15.)))
                .child(shell::badge(
                    format!("检查点 · {}", cp_diff.req_id),
                    shell::Tone::Primary,
                    cx,
                ))
                .child(shell::text(
                    "cp-compare",
                    format!("{}  →  {}", cp_diff.left_label, cp_diff.right_label),
                ))
                .child(
                    Button::new("exit-cp-diff")
                        .xsmall()
                        .ghost()
                        .label("退出检查点对比")
                        .on_click(cx.listener(|v, _, w, cx| {
                            if let Some(p) = &mut v.git {
                                p.checkpoints.active_diff = None;
                                p.detail.files.clear();
                                p.detail.row = None;
                                p.detail.patch = Patch::default();
                            }
                            v.switch_git_mode(GitMode::History, w, cx);
                        })),
                );
        } else if let Some((left, right)) = &p.detail.compare {
            let (a, b) = (left.clone(), right.clone());
            header = header
                .child(shell::icon("git-compare").size(px(15.)))
                .child(shell::text(
                    "compare",
                    format!("{}  →  {}", a.short(), b.short()),
                ))
                .child(
                    shell::tool("reverse-compare", "arrow-left-right", "交换比较方向")
                        .disabled(self.git_busy())
                        .on_click(cx.listener(move |v, _, w, cx| {
                            v.compare_git(b.clone(), a.clone(), w, cx)
                        })),
                );
        } else if let Some(c) = p.active_commit() {
            let id = c.oid.clone();
            let hc_sha = id.as_str().to_owned();
            let hc_author = c.author.clone();
            let hc_time = c.time.clone();
            let hc_subject = c.subject.clone();
            let hc_body = c.body.clone();
            header =
                header
                    .child(
                        HoverCard::new("commit-sha-hc")
                            .anchor(gpui_kit::Anchor::TopLeft)
                            .open_delay(Duration::from_millis(260))
                            .close_delay(Duration::from_millis(120))
                            .trigger(
                                Button::new("copy-sha")
                                    .xsmall()
                                    .ghost()
                                    .icon(shell::icon("git-commit-horizontal"))
                                    .label(id.short().to_owned())
                                    .on_click(move |_, _, cx| {
                                        cx.write_to_clipboard(ClipboardItem::new_string(
                                            id.as_str().to_owned(),
                                        ))
                                    }),
                            )
                            .content(move |_, _, cx| {
                                let t = cx.theme();
                                v_flex()
                                    .w(px(380.))
                                    .p_2p5()
                                    .gap_1p5()
                                    .child(
                                        div()
                                            .text_xs()
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .whitespace_normal()
                                            .child(hc_subject.clone()),
                                    )
                                    .when(!hc_body.trim().is_empty(), |el| {
                                        el.child(
                                            div()
                                                .id("commit-sha-hc-body")
                                                .max_h(px(140.))
                                                .overflow_y_scroll()
                                                .text_xs()
                                                .text_color(t.foreground.opacity(0.85))
                                                .whitespace_normal()
                                                .line_height(px(17.))
                                                .child(hc_body.clone()),
                                        )
                                    })
                                    .child(div().text_xs().text_color(t.muted_foreground).child(
                                        format!("{} · {}（点击复制 SHA）", hc_author, hc_time),
                                    ))
                                    .child(
                                        div()
                                            .p_1p5()
                                            .rounded(px(5.))
                                            .bg(t.muted.opacity(0.35))
                                            .font_family(t.mono_font_family.clone())
                                            .text_xs()
                                            .child(hc_sha.clone()),
                                    )
                            }),
                    )
                    .child(shell::text(
                        "compare",
                        format!("{}  ·  {}", c.author, first_line(&c.subject)),
                    ));
            let parent = p.detail.parent;
            if c.parents.len() > 1
                && let Some(commit_idx) = p.detail.commit
            {
                let list = c.parents.clone();
                let owner = cx.weak_entity();
                header = header.child(
                    Button::new("parents")
                        .xsmall()
                        .ghost()
                        .disabled(self.git_busy())
                        .label(format!("父 {}", parent + 1))
                        .child(shell::icon("chevron-down"))
                        .dropdown_menu(move |mut menu, _, _| {
                            for (n, id) in list.iter().enumerate() {
                                let view = owner.clone();
                                menu = menu.item(
                                    PopupMenuItem::new(format!("父 {}   {}", n + 1, id.as_str()))
                                        .checked(n == parent)
                                        .on_click(move |_, w, cx| {
                                            let _ = view.update(cx, |v, cx| {
                                                v.git_detail(Some(commit_idx), n, w, cx)
                                            });
                                        }),
                                );
                            }
                            menu.scrollable(true)
                        }),
                );
            }
        } else if p.mode == GitMode::History {
            return panel.child(shell::empty(
                "git-commit-horizontal",
                "选择提交",
                "点选提交查看差异，右键可设定比较端点。",
                cx,
            ));
        } else {
            return panel.child(self.diff_panel(p, cx));
        }
        header = header
            .when(self.is_loading(Lane::GitCommit), |h| {
                h.child(Spinner::new().xsmall())
            })
            .child(
                shell::tool(
                    "detail-dock-toggle",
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
            .child(
                shell::tool(
                    "toggle-file-tree",
                    if p.file_tree_mode {
                        "list"
                    } else {
                        "list-tree"
                    },
                    if p.file_tree_mode {
                        "切换为平铺文件列表"
                    } else {
                        "切换为目录树视图"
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
                shell::tool("find-commit-file", "file-search", "定位变更文件   ⌘P")
                    .xsmall()
                    .disabled(p.detail.files.is_empty())
                    .on_click(cx.listener(|v, _, w, cx| v.git_palette(true, w, cx))),
            )
            .child(
                Button::new("toggle-files")
                    .xsmall()
                    .ghost()
                    .label(format!("{} 文件", p.detail.files.len()))
                    .tooltip("收起或展开变更清单")
                    .icon(shell::icon(if p.layout.hide_files {
                        "chevron-down"
                    } else {
                        "chevron-up"
                    }))
                    .on_click(cx.listener(|v, _, _, cx| {
                        if let Some(p) = &mut v.git {
                            p.layout.hide_files = !p.layout.hide_files;
                            cx.notify();
                        }
                    })),
            );
        panel = panel.child(header);
        if p.detail.compare.is_none()
            && let Some(i) = p.detail.commit
            && let Some(c) = p.snapshot.commits.get(i)
        {
            let full_subject = c.subject.clone();
            let full_body = c.body.trim_end().to_owned();
            let has_body = !full_body.is_empty();
            let body_lines = full_body.lines().count();
            let full_msg = if has_body {
                format!("{full_subject}\n\n{full_body}")
            } else {
                full_subject.clone()
            };
            let expanded = p.commit_msg_expanded;
            let t = cx.theme();
            let mut msg_box = v_flex()
                .flex_shrink_0()
                .w_full()
                .px_3()
                .py_1p5()
                .gap_1()
                .border_b_1()
                .border_color(t.border.opacity(0.75))
                .bg(t.muted.opacity(if t.is_dark() { 0.25 } else { 0.35 }));
            let mut top_row = h_flex()
                .id("commit-msg-header")
                .w_full()
                .items_center()
                .gap_1p5()
                .when(has_body, |el| {
                    el.cursor_pointer().on_click(cx.listener(|v, _, _, cx| {
                        if let Some(p) = &mut v.git {
                            p.commit_msg_expanded = !p.commit_msg_expanded;
                            cx.notify();
                        }
                    }))
                });
            if has_body {
                top_row = top_row.child(
                    shell::icon(if expanded {
                        "chevron-down"
                    } else {
                        "chevron-right"
                    })
                    .size(px(13.))
                    .flex_shrink_0()
                    .text_color(t.muted_foreground),
                );
            }
            top_row = top_row
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_xs()
                        .font_weight(FontWeight::SEMIBOLD)
                        .line_height(px(18.))
                        .when(!has_body || expanded, |d| d.whitespace_normal())
                        .when(has_body && !expanded, |d| d.truncate())
                        .text_color(t.foreground)
                        .child(full_subject),
                )
                .when(has_body, |el| {
                    el.child(
                        Button::new("commit-msg-expand")
                            .xsmall()
                            .ghost()
                            .label(if expanded {
                                "收起".to_owned()
                            } else {
                                format!("展开正文 ({body_lines} 行)")
                            })
                            .on_click(cx.listener(|v, _, _, cx| {
                                cx.stop_propagation();
                                if let Some(p) = &mut v.git {
                                    p.commit_msg_expanded = !p.commit_msg_expanded;
                                    cx.notify();
                                }
                            })),
                    )
                })
                .child(
                    Button::new("commit-msg-copy")
                        .xsmall()
                        .ghost()
                        .icon(shell::icon("copy").size(px(12.)))
                        .label("复制")
                        .tooltip("复制完整提交消息（标题与正文）")
                        .on_click(cx.listener(move |v, _, _, cx| {
                            cx.stop_propagation();
                            v.copy_with_receipt(
                                full_msg.clone(),
                                "已复制完整提交消息".to_owned(),
                                cx,
                            );
                        })),
                );
            msg_box = msg_box.child(top_row);
            if has_body && expanded {
                let mut body_inner = v_flex()
                    .w_full()
                    .min_w_0()
                    .gap(px(2.))
                    .text_xs()
                    .line_height(px(17.))
                    .text_color(t.foreground.opacity(0.88));
                for line_text in full_body.lines() {
                    body_inner = body_inner.child(
                        div()
                            .w_full()
                            .min_w_0()
                            .flex_shrink_0()
                            .whitespace_normal()
                            .child(if line_text.is_empty() {
                                " ".to_owned()
                            } else {
                                line_text.to_owned()
                            }),
                    );
                }
                let body_el = div()
                    .id("commit-msg-body")
                    .w_full()
                    .min_w_0()
                    .pl(px(19.))
                    .max_h(px(260.))
                    .overflow_y_scroll()
                    .overflow_x_hidden()
                    .child(body_inner);
                msg_box = msg_box.child(body_el);
            }
            panel = panel.child(msg_box);
        }
        if p.detail.files.is_empty() {
            return panel.child(self.git_files(p, cx));
        }
        if p.layout.bottom {
            let split = h_resizable("git-detail-split-h")
                .with_state(&p.layout.files)
                .child(
                    resizable_panel()
                        .size(px(280.))
                        .flex_grow_0()
                        .size_range(px(180.)..px(520.))
                        .visible(!p.layout.hide_files && !p.layout.focus_diff)
                        .child(
                            v_flex()
                                .size_full()
                                .min_h_0()
                                .py_1()
                                .overflow_hidden()
                                .child(self.git_files(p, cx)),
                        ),
                )
                .child(
                    resizable_panel()
                        .size_range(px(280.)..Pixels::MAX)
                        .child(self.diff_panel(p, cx)),
                );
            return panel.child(div().flex_1().min_h_0().w_full().child(split));
        }
        let height = px((p.detail.files.len().min(6) as f32 * 28. + 8.).max(42.));
        let split = v_resizable("git-detail-split")
            .with_state(&p.layout.files)
            .child(
                resizable_panel()
                    .size(height)
                    .flex_grow_0()
                    .size_range(px(36.)..Pixels::MAX)
                    .visible(!p.layout.hide_files && !p.layout.focus_diff)
                    .child(
                        v_flex()
                            .size_full()
                            .min_h_0()
                            .py_1()
                            .overflow_hidden()
                            .child(self.git_files(p, cx)),
                    ),
            )
            .child(
                resizable_panel()
                    .size_range(px(172.)..Pixels::MAX)
                    .child(self.diff_panel(p, cx)),
            );
        panel.child(div().flex_1().min_h_0().w_full().child(split))
    }
    /// 作者筛选值取自后台预计算的统计表，清除后仍保留搜索串和分支范围。
    pub(super) fn author_filter(
        &self,
        p: &GitPage,
        cx: &Context<Self>,
    ) -> impl IntoElement + use<> {
        let owner = cx.weak_entity();
        let author = p.author.clone();
        let authors = p.authors.clone();
        let total = p.snapshot.commits.len();
        Button::new("by-author")
            .small()
            .outline()
            .rounded(px(14.))
            .icon(shell::icon("user").size(px(14.)))
            .label(
                author
                    .as_ref()
                    .map(|a| a.chars().take(10).collect::<String>())
                    .unwrap_or_else(|| "作者".into()),
            )
            .child(shell::icon("chevron-down").size(px(12.)))
            .dropdown_menu(move |mut menu, _, _| {
                for (a, n) in std::iter::once((None, total))
                    .chain(authors.iter().map(|(a, n)| (Some(a.clone()), *n)))
                {
                    let view = owner.clone();
                    menu = menu.item(
                        PopupMenuItem::new(format!(
                            "{}    {n}",
                            a.as_deref().unwrap_or("全部作者")
                        ))
                        .checked(a == author)
                        .on_click(move |_, _, cx| {
                            let _ = view.update(cx, |v, cx| {
                                if let Some(p) = &mut v.git {
                                    p.author = a.clone();
                                    p.filter(cx);
                                    p.scroll.scroll_to_item(0, ScrollStrategy::Top);
                                    cx.notify();
                                }
                            });
                        }),
                    );
                }
                menu.max_h(px(400.)).scrollable(true)
            })
    }

    /// 选中的页面仍然可读。禁用状态只表示暂时不可操作。
    pub(super) fn middle(
        &self,
        p: &GitPage,
        room: Pixels,
        list_focused: bool,
        cx: &Context<Self>,
    ) -> Div {
        let busy = self.git_busy();
        let mut bar = shell::toolbar(cx).px_2().gap_1().flex_shrink_0();
        bar = bar.child(shell::title(if p.mode == GitMode::Files {
            format!("仓库文件 · {}", p.repo_files.filtered.len())
        } else if let Some(fs) = &p.full_search {
            format!("全仓检索 · {}", fs.commits.len())
        } else {
            format!("提交历史 · {}", p.visible.len())
        }));
        if !p.query.anchors.is_empty() || !p.query.excluded_ref_names.is_empty() {
            let mut reset_q = p.query.clone();
            reset_q.anchors.clear();
            reset_q.pending_anchor_names.clear();
            reset_q.excluded_ref_names.clear();
            reset_q.limit = self.default_page_size();
            let scope = if !p.query.excluded_ref_names.is_empty() {
                format!("已隐藏 {} 个引用", p.query.excluded_ref_names.len())
            } else {
                match p.query.anchors.as_slice() {
                    [a] => a.name.splitn(3, '/').nth(2).unwrap_or(&a.name).to_owned(),
                    list => format!("已选 {} 个引用", list.len()),
                }
            };
            bar = bar.child(
                Button::new("clear-ref-filter")
                    .xsmall()
                    .outline()
                    .rounded(px(12.))
                    .label(scope)
                    .icon(shell::icon("x").size(px(11.)))
                    .tooltip("清除引用筛选，查看全部历史")
                    .disabled(busy)
                    .on_click(cx.listener(move |v, _, w, cx| {
                        v.save_git_ref_filter(&reset_q.checkout, Vec::new(), BTreeSet::new(), cx);
                        v.open_git(reset_q.clone(), w, cx);
                    })),
            );
        }
        bar = bar.child(div().flex_1());
        bar = bar.child(
            Button::new("toggle-git-checkpoints")
                .xsmall()
                .when(p.checkpoints.open, |b| b.primary())
                .when(!p.checkpoints.open, |b| b.outline())
                .icon(shell::icon("history").size(px(12.)))
                .label("检查点")
                .tooltip("展开/收起 AI 编码检查点面板")
                .on_click(cx.listener(|v, _, w, cx| v.toggle_git_checkpoints_drawer(w, cx))),
        );
        if p.mode == GitMode::History && p.primary() {
            bar = bar.child(
                shell::tool("new-branch", "git-branch-plus", "从选中提交创建分支")
                    .disabled(busy || p.detail.commit.is_none())
                    .on_click(cx.listener(|v, _, w, cx| {
                        v.choose_action(GitAction::NewBranch, None, None, w, cx)
                    })),
            );
        }
        let mut center = pane(cx).child(bar);
        if p.checkpoints.open {
            center = center.child(self.render_checkpoints_panel(p, cx));
        }
        if p.mode == GitMode::Files {
            return center.child(self.repo_files_list(p, list_focused, cx));
        }
        let input = p.search.clone();
        let prefix = Button::new("search-in")
            .xsmall()
            .ghost()
            .disabled(busy)
            .icon(shell::icon("search").size(px(14.)))
            .child(shell::icon("chevron-down").size(px(11.)))
            .tooltip("选择搜索范围，路径和增删行需回车查询")
            .dropdown_menu(move |mut menu, _, _| {
                for (name, prefix) in [
                    ("提交、作者、引用或提交号", ""),
                    ("文件路径   path:", "path:"),
                    ("增删行文字   diff:", "diff:"),
                ] {
                    let input = input.clone();
                    menu = menu.item(PopupMenuItem::new(name).on_click(move |_, w, cx| {
                        let value = input.read(cx).value();
                        let term = value
                            .strip_prefix("path:")
                            .or_else(|| value.strip_prefix("diff:"))
                            .unwrap_or(&value);
                        input.update(cx, |s, cx| s.set_value(format!("{prefix}{term}"), w, cx));
                        input.read(cx).focus_handle(cx).focus(w, cx);
                    }));
                }
                menu
            });
        center = center.child(
            h_flex()
                .p_2()
                .gap_1()
                .flex_shrink_0()
                .child(
                    div().flex_1().min_w_0().child(
                        Input::new(&p.search)
                            .small()
                            .prefix(prefix)
                            .cleanable(true)
                            .disabled(busy),
                    ),
                )
                .child(self.author_filter(p, cx)),
        );
        if let Some(base) = &p.compare_base {
            let left = base.clone();
            let right = p.detail.commit.map(|i| p.snapshot.commits[i].oid.clone());
            center = center.child(shell::enter_slide(
                "compare-base-bar",
                h_flex()
                    .px_2()
                    .gap_1()
                    .h(px(30.))
                    .flex_shrink_0()
                    .items_center()
                    .bg(cx.theme().link.opacity(0.06))
                    .border_b_1()
                    .border_color(cx.theme().border)
                    .child(shell::icon("pin").size(px(14.)).text_color(cx.theme().link))
                    .child(shell::text("base", format!("起点 {}", base.short())))
                    .child(
                        Button::new("compare-commits")
                            .xsmall()
                            .outline()
                            .label("与选择比较")
                            .disabled(busy || right.as_ref().is_none_or(|r| r == base))
                            .on_click(cx.listener(move |v, _, w, cx| {
                                if let Some(b) = &right {
                                    v.compare_git(left.clone(), b.clone(), w, cx);
                                }
                            })),
                    )
                    .child(
                        shell::tool("clear-base", "x", "清除比较起点")
                            .xsmall()
                            .on_click(cx.listener(|v, _, _, cx| {
                                if let Some(p) = &mut v.git {
                                    p.compare_base = None;
                                    cx.notify();
                                }
                            })),
                    ),
                cx,
            ));
        }
        if let Some(fh) = &p.file_history {
            let banner_title = if fh.loading {
                format!("文件历史 · {} · 正在读取…", fh.path.display())
            } else {
                format!(
                    "文件历史 · {} · 共 {} 笔提交（--follow）",
                    fh.path.display(),
                    fh.commits.len()
                )
            };
            center = center.child(
                h_flex()
                    .px_2()
                    .h(px(28.))
                    .gap_2()
                    .flex_shrink_0()
                    .items_center()
                    .bg(cx.theme().primary.opacity(0.07))
                    .border_b_1()
                    .border_color(cx.theme().border)
                    .child(
                        shell::icon("file-clock")
                            .size(px(13.))
                            .text_color(cx.theme().primary),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_xs()
                            .child(banner_title),
                    )
                    .child(
                        Button::new("clear-file-history")
                            .xsmall()
                            .ghost()
                            .label("返回全仓历史")
                            .on_click(cx.listener(|v, _, _, cx| {
                                if let Some(p) = &mut v.git {
                                    p.file_history = None;
                                    p.detail.clear_files();
                                    p.detail.row = None;
                                    p.detail.patch = Patch::default();
                                    cx.notify();
                                }
                            })),
                    ),
            );
            if fh.loading {
                return center.child(shell::skeleton_list(8, cx));
            }
            if fh.commits.is_empty() {
                return center.child(shell::empty(
                    "file-clock",
                    "暂无提交记录",
                    "未找到该文件的历史提交（可能为新建未提交文件）。",
                    cx,
                ));
            }
            let commits_arc = Arc::new(fh.commits.clone());
            let selected_fh = fh.selected;
            let count_fh = commits_arc.len();
            return center.child(
                uniform_list(
                    "file-history-list",
                    count_fh,
                    cx.processor(move |_, range: std::ops::Range<usize>, _, cx| {
                        range
                            .filter_map(|i| {
                                let c = commits_arc.get(i)?;
                                let selected = selected_fh == Some(i);
                                let date: String = c.time.chars().take(10).collect();
                                let sha = c.oid.short().to_owned();
                                Some(
                                    shell::row(("fh-row", i), selected, false, cx)
                                        .px_2()
                                        .gap_2()
                                        .text_xs()
                                        .child(
                                            div()
                                                .flex_1()
                                                .min_w_0()
                                                .truncate()
                                                .child(first_line(&c.subject).to_owned()),
                                        )
                                        .child(
                                            div()
                                                .w(px(90.))
                                                .flex_shrink_0()
                                                .truncate()
                                                .text_color(cx.theme().muted_foreground)
                                                .child(c.author.clone()),
                                        )
                                        .child(
                                            div()
                                                .w(px(78.))
                                                .flex_shrink_0()
                                                .text_color(cx.theme().muted_foreground)
                                                .child(date),
                                        )
                                        .child(
                                            div()
                                                .w(px(62.))
                                                .flex_shrink_0()
                                                .text_right()
                                                .font_family(cx.theme().mono_font_family.clone())
                                                .text_color(cx.theme().muted_foreground)
                                                .child(sha),
                                        )
                                        .on_click(cx.listener(move |v, _, w, cx| {
                                            v.open_file_history_commit(i, w, cx);
                                        })),
                                )
                            })
                            .collect()
                    }),
                )
                .flex_1()
                .min_h_0()
                .mx_1(),
            );
        }
        if let Some(raw_path) = p
            .search
            .read(cx)
            .value()
            .trim()
            .strip_prefix("path:")
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
        {
            let search_ent = p.search.clone();
            center = center.child(
                h_flex()
                    .px_2()
                    .h(px(28.))
                    .gap_2()
                    .flex_shrink_0()
                    .items_center()
                    .bg(cx.theme().primary.opacity(0.07))
                    .border_b_1()
                    .border_color(cx.theme().border)
                    .child(
                        shell::icon("file-clock")
                            .size(px(13.))
                            .text_color(cx.theme().primary),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_xs()
                            .child(format!("文件历史 · {raw_path}")),
                    )
                    .child(
                        Button::new("clear-file-history")
                            .xsmall()
                            .ghost()
                            .label("返回全仓历史")
                            .on_click(cx.listener(move |v, _, w, cx| {
                                search_ent.update(cx, |s, cx| s.set_value("", w, cx));
                                if let Some(p) = &mut v.git {
                                    p.found = None;
                                    p.filter(cx);
                                    cx.notify();
                                }
                            })),
                    ),
            );
        }
        if let Some(fs) = &p.full_search {
            let mode_label = match fs.mode {
                gitspace_domain::history::FullHistorySearch::Message => "说明",
                gitspace_domain::history::FullHistorySearch::Author => "作者",
                gitspace_domain::history::FullHistorySearch::Path => "路径",
                gitspace_domain::history::FullHistorySearch::Delta => "内容",
            };
            let banner = if fs.truncated {
                format!(
                    "全仓{mode_label}检索「{}」· 命中 {} 条（已达上限 500）",
                    fs.term,
                    fs.commits.len()
                )
            } else {
                format!(
                    "全仓{mode_label}检索「{}」· 命中 {} 条",
                    fs.term,
                    fs.commits.len()
                )
            };
            center = center.child(
                h_flex()
                    .px_2()
                    .h(px(28.))
                    .gap_2()
                    .flex_shrink_0()
                    .items_center()
                    .bg(cx.theme().primary.opacity(0.08))
                    .border_b_1()
                    .border_color(cx.theme().border)
                    .child(
                        shell::icon("search")
                            .size(px(13.))
                            .text_color(cx.theme().primary),
                    )
                    .child(div().flex_1().min_w_0().truncate().text_xs().child(banner))
                    .child(
                        Button::new("clear-full-search")
                            .xsmall()
                            .ghost()
                            .label("返回拓扑历史")
                            .on_click(cx.listener(|v, _, _, cx| v.clear_full_search(cx))),
                    ),
            );
        }
        let cols = CommitCols::from_state(&self.ui_state, room);
        let col_author = self.ui_state.git_show_author;
        let col_date = self.ui_state.git_show_date;
        let col_sha = self.ui_state.git_show_sha;
        let author_w_u = self.ui_state.git_col_author_w;
        let date_w_u = self.ui_state.git_col_date_w;
        let sha_w_u = self.ui_state.git_col_sha_w;
        let owner_cols = cx.weak_entity();
        let make_col_grip = |id: &'static str, col: u8, start_w: u16, cx: &Context<Self>| {
            div()
                .id(id)
                .w(px(7.))
                .h(px(16.))
                .flex_shrink_0()
                .flex()
                .items_center()
                .justify_center()
                .cursor_col_resize()
                .hover(|s| s.bg(cx.theme().primary.opacity(0.18)))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |v, ev: &MouseDownEvent, _, cx| {
                        cx.stop_propagation();
                        v.dragging_commit_col = Some((col, ev.position.x.as_f32(), start_w));
                    }),
                )
                .child(div().w(px(1.)).h(px(11.)).bg(cx.theme().border))
        };
        center = center.child(
            h_flex()
                .h(px(24.))
                .pl(px(8.))
                .pr(px(8.))
                .gap(px(4.))
                .flex_shrink_0()
                .items_center()
                .border_b_1()
                .border_color(cx.theme().border.opacity(0.7))
                .bg(cx.theme().muted.opacity(0.24))
                .text_size(crate::themes::type_scale(cx).caption)
                .font_weight(FontWeight::MEDIUM)
                .text_color(cx.theme().muted_foreground)
                .child(div().flex_1().min_w_0().child("提交"))
                .when(cols.show_author, |bar| {
                    bar.child(make_col_grip("col-grip-author", 0, author_w_u, cx))
                        .child(div().w(cols.author_w).flex_shrink_0().child("作者"))
                })
                .when(cols.show_date, |bar| {
                    bar.child(make_col_grip("col-grip-date", 1, date_w_u, cx))
                        .child(div().w(cols.date_w).flex_shrink_0().child("日期"))
                })
                .when(cols.show_sha, |bar| {
                    bar.child(make_col_grip("col-grip-sha", 2, sha_w_u, cx))
                        .child(
                            div()
                                .w(cols.sha_w)
                                .flex_shrink_0()
                                .text_right()
                                .child("提交号"),
                        )
                })
                .child(
                    div().w(px(22.)).flex_shrink_0().flex().justify_end().child(
                        Button::new("commit-columns")
                            .xsmall()
                            .ghost()
                            .icon(shell::icon("columns-3").size(px(12.)))
                            .tooltip("配置显示列")
                            .dropdown_menu(move |menu, _, _| {
                                let o1 = owner_cols.clone();
                                let o2 = owner_cols.clone();
                                let o3 = owner_cols.clone();
                                menu.label("提交列表列")
                                    .item(PopupMenuItem::new("作者").checked(col_author).on_click(
                                        move |_, _, cx| {
                                            let _ = o1.update(cx, |v, cx| {
                                                v.ui_state.git_show_author =
                                                    !v.ui_state.git_show_author;
                                                v.persist_ui_state(cx);
                                                cx.notify();
                                            });
                                        },
                                    ))
                                    .item(PopupMenuItem::new("日期").checked(col_date).on_click(
                                        move |_, _, cx| {
                                            let _ = o2.update(cx, |v, cx| {
                                                v.ui_state.git_show_date =
                                                    !v.ui_state.git_show_date;
                                                v.persist_ui_state(cx);
                                                cx.notify();
                                            });
                                        },
                                    ))
                                    .item(PopupMenuItem::new("提交号").checked(col_sha).on_click(
                                        move |_, _, cx| {
                                            let _ = o3.update(cx, |v, cx| {
                                                v.ui_state.git_show_sha = !v.ui_state.git_show_sha;
                                                v.persist_ui_state(cx);
                                                cx.notify();
                                            });
                                        },
                                    ))
                            }),
                    ),
                ),
        );
        center = center.child(self.history_list(p, room, cx));
        let loading_more = self.is_loading(Lane::GitPageMore);
        let search_active = !p.search.read(cx).value().trim().is_empty();
        if p.full_search.is_none()
            && (p.snapshot.has_more || loading_more || p.page_error.is_some())
        {
            let limit = p.snapshot.commits.len() >= 10_000;
            let footer = h_flex()
                .h(px(30.))
                .px_2()
                .flex_shrink_0()
                .justify_center()
                .gap_2()
                .border_t_1()
                .border_color(cx.theme().border);
            let footer = if loading_more {
                footer.child(Spinner::new().xsmall()).child(
                    div()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child("正在增量加载更多提交…"),
                )
            } else if let Some(err) = &p.page_error {
                footer
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_xs()
                            .text_color(cx.theme().danger)
                            .child(format!("加载失败 · {err}")),
                    )
                    .child(
                        Button::new("more-retry")
                            .xsmall()
                            .outline()
                            .label("重试")
                            .on_click(cx.listener(|v, _, w, cx| v.load_more_commits(w, cx))),
                    )
            } else {
                footer
                    .child(
                        Button::new("more")
                            .small()
                            .ghost()
                            .disabled(limit)
                            .label(if limit {
                                "已达一万条，请选择引用".into()
                            } else {
                                format!("再载入 {} 条", self.default_page_size())
                            })
                            .on_click(cx.listener(|v, _, w, cx| v.load_more_commits(w, cx))),
                    )
                    .when(search_active && p.snapshot.has_more, |f| {
                        f.child(
                            Button::new("search-full-footer")
                                .xsmall()
                                .outline()
                                .icon(shell::icon("search").size(px(12.)))
                                .label("搜索全仓历史")
                                .on_click(cx.listener(|v, _, w, cx| v.search_full_history(w, cx))),
                        )
                    })
            };
            center = center.child(footer);
        }
        center
    }
}
