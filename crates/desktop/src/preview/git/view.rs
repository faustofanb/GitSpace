//! 单仓三栏。引用、提交、文件与代码各自滚动，拖动分隔条与收起面板只改变视图。
use super::diff_selection::{DiffPoint, clamp_char_boundary, word_range_at};
use super::file_menu::{OpenMenuOpts, append_copy_path_items, append_open_and_locate_items};
use super::*;
use gpui_kit::component::{
    animation::ease_out_cubic,
    hover_card::HoverCard,
    resizable::{ResizableState, h_resizable, resizable_panel, v_resizable},
    tooltip::Tooltip,
};
use std::time::Duration;

/// 按 Git 变更状态码返回中文说明，用于悬停提示解释 `?` 等状态徽标含义。
fn git_change_status_label(code: char) -> &'static str {
    match code {
        '?' => "未跟踪新文件（尚未暂存，暂存后变为新增 A）",
        'A' => "新增文件",
        'M' => "已修改",
        'D' => "已删除",
        'R' => "已重命名",
        'C' => "已复制",
        'U' => "合并冲突",
        _ => "已变更",
    }
}

/// 按需求页签组色盘下标返回高对比主题适配强调色。
fn git_tab_group_color(req_id: &str, cx: &App) -> Hsla {
    let dark = cx.theme().is_dark();
    match req_group_color_index(req_id) {
        0 => rgb(if dark { 0x818cf8 } else { 0x4f46e5 }).into(),
        1 => rgb(if dark { 0x34d399 } else { 0x059669 }).into(),
        2 => rgb(if dark { 0xfbbf24 } else { 0xd97706 }).into(),
        3 => rgb(if dark { 0xc084fc } else { 0x9333ea }).into(),
        4 => rgb(if dark { 0x38bdf8 } else { 0x0284c7 }).into(),
        _ => rgb(if dark { 0xfb7185 } else { 0xe11d48 }).into(),
    }
}

/// 按 Git 变更状态返回高对比语义色（徽标色、文件名着色、删除线标记），脱离中性主题的近黑主色。
fn git_change_style(code: char, cx: &App) -> (Hsla, Hsla, bool) {
    let dark = cx.theme().is_dark();
    match code {
        // 暂存新增：翠绿
        'A' => (
            if dark {
                rgb(0x4ade80).into()
            } else {
                rgb(0x15803d).into()
            },
            if dark {
                rgb(0x86efac).into()
            } else {
                rgb(0x166534).into()
            },
            false,
        ),
        // 未跟踪新建：青绿
        '?' => (
            if dark {
                rgb(0x2dd4bf).into()
            } else {
                rgb(0x0d9488).into()
            },
            if dark {
                rgb(0x5eead4).into()
            } else {
                rgb(0x115e59).into()
            },
            false,
        ),
        // 已修改：鲜明琥珀橙
        'M' => (
            if dark {
                rgb(0xfbbf24).into()
            } else {
                rgb(0xd97706).into()
            },
            if dark {
                rgb(0xfcd34d).into()
            } else {
                rgb(0xb45309).into()
            },
            false,
        ),
        // 已删除：危险红 + 删除线
        'D' => (cx.theme().danger, cx.theme().danger, true),
        // 重命名/复制：紫罗兰
        'R' | 'C' => (
            if dark {
                rgb(0xc084fc).into()
            } else {
                rgb(0x7c3aed).into()
            },
            if dark {
                rgb(0xd8b4fe).into()
            } else {
                rgb(0x6d28d9).into()
            },
            false,
        ),
        // 冲突：加粗危险红
        'U' => (cx.theme().danger, cx.theme().danger, false),
        _ => (cx.theme().muted_foreground, cx.theme().foreground, false),
    }
}

/// 将 `YYYY-MM-DD...` 转为简洁相对时间；解析失败时回退原日期前 10 位。
fn format_relative_date(iso: &str) -> String {
    let day = iso.chars().take(10).collect::<String>();
    let parts: Vec<i64> = day.split('-').filter_map(|p| p.parse().ok()).collect();
    if parts.len() != 3 {
        return day;
    }
    let (y, m, d) = (parts[0], parts[1], parts[2]);
    let to_days = |yr: i64, mo: i64, da: i64| -> i64 {
        let y_adj = yr - i64::from(mo <= 2);
        let era = if y_adj >= 0 { y_adj } else { y_adj - 399 } / 400;
        let yoe = (y_adj - era * 400) as u64;
        let mp = (mo + if mo > 2 { -3 } else { 9 }) as u64;
        let doy = (153 * mp + 2) / 5 + da as u64 - 1;
        let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
        era * 146_097 + doe as i64 - 719_468
    };
    let now_days = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |dur| (dur.as_secs() / 86_400) as i64);
    let diff = now_days - to_days(y, m, d);
    match diff {
        d if d <= 0 => "今天".into(),
        1 => "昨天".into(),
        2..=29 => format!("{diff} 天前"),
        30..=364 => format!("{} 个月前", diff / 30),
        _ => format!("{} 年前", diff / 365),
    }
}

/// 内部齐平分栏容器，不画外边框，避免与 `h_resizable` / `v_resizable` 拖拽手柄叠加成双线。
fn pane(cx: &App) -> Div {
    v_flex()
        .flex_1()
        .min_w_0()
        .min_h_0()
        .h_full()
        .overflow_hidden()
        .bg(shell::pane_bg(cx))
}

/// 每个检出位置保留同一组分隔条，缩放时优先让出侧栏。
pub(in crate::preview) struct Layout {
    panes: Entity<ResizableState>,
    files: Entity<ResizableState>,
    dock_split: Entity<ResizableState>,
    changes_split: Entity<ResizableState>,
    _sizing: [Subscription; 4],
    pub(in crate::preview) refs: Option<bool>,
    pub(in crate::preview) focus_diff: bool,
    pub(in crate::preview) split: Option<bool>,
    pub(in crate::preview) full: bool,
    pub(in crate::preview) wrap: bool,
    pub(in crate::preview) bottom: bool,
    hide_files: bool,
}

impl Layout {
    /// 初次进入按窗口宽度决定可见面板，用户切换后尽量保持原选择。
    pub(super) fn new(cx: &mut Context<WorkspacePreview>) -> Self {
        let panes = cx.new(|_| ResizableState::default());
        let files = cx.new(|_| ResizableState::default());
        let dock_split = cx.new(|_| ResizableState::default());
        let changes_split = cx.new(|_| ResizableState::default());
        // 显式传入的状态没有默认 keyed state 的观察者，拖动时同步重排代码和提交列。
        let sizing = [
            cx.observe(&panes, |_, _, cx| cx.notify()),
            cx.observe(&files, |_, _, cx| cx.notify()),
            cx.observe(&dock_split, |_, _, cx| cx.notify()),
            cx.observe(&changes_split, |_, _, cx| cx.notify()),
        ];
        Self {
            panes,
            files,
            dock_split,
            changes_split,
            _sizing: sizing,
            refs: None,
            focus_diff: false,
            split: None,
            full: false,
            wrap: true,
            bottom: false,
            hide_files: false,
        }
    }

    /// 窄屏手动打开详情时让出引用树，三栏总最小宽度小于可用宽度。
    pub(in crate::preview) fn show_refs(&self, w: &Window, docked: bool) -> bool {
        !self.focus_diff
            && self.refs.unwrap_or(true)
            && (!docked || w.viewport_size().width >= px(1120.))
    }

    /// 右栏实际宽度用于双栏和折行，首次布局前按当前模式使用窗口估计。
    pub(super) fn diff_width(&self, changes_mode: bool, w: &Window, cx: &App) -> Pixels {
        if self.focus_diff {
            return w.viewport_size().width - px(78.);
        }
        let width = if changes_mode {
            self.changes_split
                .read(cx)
                .sizes()
                .get(1)
                .copied()
                .filter(|v| *v >= px(320.))
                .unwrap_or((w.viewport_size().width - px(420.)).max(px(400.)))
        } else if self.bottom {
            self.files
                .read(cx)
                .sizes()
                .get(1)
                .copied()
                .filter(|v| *v >= px(320.))
                .unwrap_or((w.viewport_size().width - px(580.)).max(px(400.)))
        } else {
            self.panes
                .read(cx)
                .sizes()
                .get(1)
                .copied()
                .filter(|v| *v >= px(320.))
                .unwrap_or((w.viewport_size().width * 0.435).max(px(350.)))
        };
        width - px(12.)
    }
}

/// 分支泳道按分支持久着色，双亲合并节点空心，拐弯使用平滑贝塞尔过渡。
fn graph(lane: GraphLane, width: Pixels, selected: bool) -> impl IntoElement {
    canvas(
        |_, _, _| (),
        move |bounds, _, w, cx| {
            let x = |i: usize| bounds.origin.x + px(7. + i as f32 * 11.);
            let y = |v| bounds.origin.y + px(v);
            let t = cx.theme();
            let colors = crate::themes::graph_palette(t.is_dark());
            let color = |slot: usize| colors[slot % colors.len()];
            let mut draw = |a, b, from: f32, to: f32, stroke_color: Hsla| {
                let mut path = PathBuilder::stroke(px(1.8));
                path.move_to(point(x(a), y(from)));
                let mid = y((from + to) * 0.5);
                if a == b {
                    path.line_to(point(x(b), y(to)));
                } else {
                    path.cubic_bezier_to(point(x(b), y(to)), point(x(a), mid), point(x(b), mid));
                }
                if let Ok(path) = path.build() {
                    w.paint_path(path, stroke_color);
                }
            };
            if lane.incoming {
                draw(lane.node, lane.node, 0., 15., color(lane.node_color));
            }
            for (idx, (a, b)) in lane.continuing.iter().copied().enumerate() {
                let slot = lane.continuing_colors.get(idx).copied().unwrap_or(b);
                draw(a, b, 0., 30., color(slot));
            }
            for (idx, &b) in lane.parents.iter().enumerate() {
                let slot = lane.parent_colors.get(idx).copied().unwrap_or(b);
                draw(lane.node, b, 15., 30., color(slot));
            }
            if selected {
                let accent = shell::selection_accent(cx);
                w.paint_quad(
                    fill(
                        Bounds::new(
                            point(x(lane.node) - px(6.5), y(15. - 6.5)),
                            size(px(13.), px(13.)),
                        ),
                        accent.opacity(0.26),
                    )
                    .corner_radii(px(6.5)),
                );
            }
            let node_fill = color(lane.node_color);
            let dot = |radius: f32| {
                fill(
                    Bounds::new(
                        point(x(lane.node) - px(radius), y(15. - radius)),
                        size(px(radius * 2.), px(radius * 2.)),
                    ),
                    node_fill,
                )
                .corner_radii(px(radius))
            };
            w.paint_quad(dot(if selected { 4.3 } else { 3.7 }));
            if lane.parents.len() > 1 {
                w.paint_quad(
                    fill(
                        Bounds::new(
                            point(x(lane.node) - px(1.8), y(13.2)),
                            size(px(3.6), px(3.6)),
                        ),
                        t.background,
                    )
                    .corner_radii(px(1.8)),
                );
            }
        },
    )
    .w(width)
    .h(px(30.))
}

/// 同一行同时保留新旧路径，避免把重命名误读为新增。
pub(in crate::preview) fn change_text(change: &Change) -> String {
    let path = change.path.display();
    match &change.previous {
        Some(p) => format!("{} → {path}", p.display()),
        None => path.to_string(),
    }
}

/// 文件树模式的虚拟化扁平行。目录与文件均在后台投影一次，避免渲染时递归建树。
pub(super) enum FileEntry {
    Dir {
        key: String,
        name: String,
        depth: usize,
        count: usize,
        folded: bool,
    },
    File {
        index: usize,
        depth: usize,
    },
}

/// 将变更列表按路径分段组织为可折叠的虚拟行清单。
pub(super) fn build_file_tree(files: &[Change], folded: &BTreeSet<String>) -> Vec<FileEntry> {
    #[derive(Default)]
    struct Node {
        dirs: BTreeMap<String, Node>,
        files: Vec<usize>,
    }
    impl Node {
        fn count(&self) -> usize {
            self.files.len() + self.dirs.values().map(Node::count).sum::<usize>()
        }
        fn flatten(
            &self,
            prefix: &str,
            depth: usize,
            folded: &BTreeSet<String>,
            out: &mut Vec<FileEntry>,
        ) {
            for (name, child) in &self.dirs {
                // 单链空目录自动合并（Compact Folders），避免展示无直接变动的中间空层级。
                let mut compact_name = name.clone();
                let mut node = child;
                while node.files.is_empty() && node.dirs.len() == 1 {
                    let Some((sub_name, sub_node)) = node.dirs.iter().next() else {
                        break;
                    };
                    compact_name.push('/');
                    compact_name.push_str(sub_name);
                    node = sub_node;
                }
                let key = if prefix.is_empty() {
                    compact_name.clone()
                } else {
                    format!("{prefix}/{compact_name}")
                };
                let is_folded = folded.contains(&key);
                out.push(FileEntry::Dir {
                    key: key.clone(),
                    name: compact_name,
                    depth,
                    count: node.count(),
                    folded: is_folded,
                });
                if !is_folded {
                    node.flatten(&key, depth + 1, folded, out);
                }
            }
            for &index in &self.files {
                out.push(FileEntry::File { index, depth });
            }
        }
    }
    let mut root = Node::default();
    for (idx, f) in files.iter().enumerate() {
        let mut cursor = &mut root;
        if let Some(parent) = f.path.parent() {
            for part in parent.components() {
                let seg = part.as_os_str().to_string_lossy().into_owned();
                if !seg.is_empty() && seg != "." {
                    cursor = cursor.dirs.entry(seg).or_default();
                }
            }
        }
        cursor.files.push(idx);
    }
    let mut out = vec![];
    root.flatten("", 0, folded, &mut out);
    out
}

/// 提取提交说明首个非空行，确保历史列表与详情标题单行整洁。
fn first_line(text: &str) -> &str {
    text.lines()
        .find(|l| !l.trim().is_empty())
        .map(str::trim)
        .unwrap_or("")
}

impl WorkspacePreview {
    /// 提交行显示实际引用、作者、短号与日期；靠近列表底部时自动预取下一页。
    fn history_list(&self, p: &GitPage, room: Pixels, cx: &Context<Self>) -> AnyElement {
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
                "按回车搜索已载入的提交，范围变更后请重新查询。"
            };
            return shell::empty("search-code", kind, info, cx).into_any_element();
        }
        if p.visible.is_empty() {
            return shell::empty(
                "git-commit-horizontal",
                "没有匹配的提交",
                "调整引用范围或清空筛选。",
                cx,
            )
            .into_any_element();
        }
        let columns = p.max_lane.min(if room < px(490.) { 4 } else { 9 });
        let complete = p.visible.len() == p.snapshot.commits.len() && !p.graph.is_empty();
        let graph_width = if complete {
            px(12. + 11. * columns as f32)
        } else {
            px(0.)
        };
        uniform_list(
            "commits",
            p.visible.len(),
            cx.processor(move |v, range: std::ops::Range<usize>, w, cx| {
                let Some(p) = &v.git else { return vec![] };
                // 接近底部时触发单页增量预取，避免一次性拉取超大历史。
                if range.end + 30 >= p.visible.len()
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
                        let labels = names.map(|v| v.join(", ")).unwrap_or_default();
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
                        let mut line = h_flex()
                            .id(("commit", i))
                            .relative()
                            .h(px(30.))
                            .w_full()
                            .pl(px(6.))
                            .pr_1()
                            .gap_1()
                            .rounded(px(5.))
                            .border_1()
                            .text_size(px(12.))
                            .cursor_pointer()
                            .when(selected, |e| {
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
                                    .when(lane.node < columns, |e| {
                                        e.child(graph(lane.clone(), graph_width, selected))
                                    })
                                    .when(lane.node >= columns, |e| {
                                        e.child(shell::icon("git-commit-horizontal").size(px(14.)))
                                    }),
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
                                    .child(div().text_size(px(11.)).child("当前")),
                            );
                        }
                        if let Some(ref_list) = names {
                            let max_badges = if is_head { 1 } else { 2 };
                            for tag in ref_list.iter().take(max_badges) {
                                let color = cx.theme().link;
                                line = line.child(
                                    h_flex()
                                        .max_w((room * 0.19).min(px(128.)))
                                        .min_w_0()
                                        .gap_1()
                                        .rounded(px(4.))
                                        .px_1()
                                        .h(px(18.))
                                        .bg(color.opacity(0.11))
                                        .text_color(color)
                                        .child(shell::icon("git-branch").size(px(11.)))
                                        .child(
                                            div().text_size(px(11.)).truncate().child(tag.clone()),
                                        ),
                                );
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
                                        .text_size(px(10.))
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
                        let show_author = v.ui_state.git_show_author && room >= px(455.);
                        let show_date = v.ui_state.git_show_date && room >= px(560.);
                        let show_sha = v.ui_state.git_show_sha;
                        let author_w = px(v.ui_state.git_col_author_w as f32);
                        let date_w = px(v.ui_state.git_col_date_w as f32);
                        let sha_w = px(v.ui_state.git_col_sha_w as f32);
                        if show_author {
                            let name = c.author.clone();
                            let initial = name
                                .chars()
                                .next()
                                .unwrap_or('?')
                                .to_uppercase()
                                .to_string();
                            let palette = crate::themes::graph_palette(is_dark);
                            let bucket = name
                                .bytes()
                                .fold(0usize, |acc, b| acc.wrapping_add(b as usize))
                                % palette.len();
                            let avatar_color = palette[bucket];
                            line = line.child(
                                h_flex()
                                    .flex_shrink_0()
                                    .w(author_w)
                                    .gap_1()
                                    .child(
                                        div()
                                            .size(px(17.))
                                            .flex_shrink_0()
                                            .rounded_full()
                                            .text_center()
                                            .text_size(px(10.))
                                            .line_height(px(17.))
                                            .bg(avatar_color.opacity(0.14))
                                            .text_color(avatar_color)
                                            .child(initial),
                                    )
                                    .child(div().truncate().text_xs().child(name)),
                            );
                        }
                        if show_date {
                            let date_str = if v.ui_state.git_relative_time {
                                format_relative_date(&c.time)
                            } else {
                                c.time.chars().take(10).collect::<String>()
                            };
                            line = line.child(
                                div()
                                    .flex_shrink_0()
                                    .w(date_w)
                                    .text_xs()
                                    .text_color(cx.theme().muted_foreground)
                                    .child(date_str),
                            );
                        }
                        let id = c.oid.clone();
                        let owner = cx.weak_entity();
                        let ticket = v.ticket;
                        Some(
                            line.when(show_sha, |e| {
                                e.child(
                                    div()
                                        .text_size(px(11.))
                                        .w(sha_w)
                                        .flex_shrink_0()
                                        .text_right()
                                        .font_family(cx.theme().mono_font_family.clone())
                                        .text_color(cx.theme().muted_foreground)
                                        .child(c.oid.as_str()[..8].to_string()),
                                )
                            })
                            .tooltip(move |w, cx| Tooltip::new(hint.clone()).build(w, cx))
                            .on_click(
                                cx.listener(move |v, _, w, cx| v.git_detail(Some(i), 0, w, cx)),
                            )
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
    fn git_files(&self, p: &GitPage, cx: &Context<Self>) -> AnyElement {
        if self.is_loading(Lane::GitCommit) && p.detail.files.is_empty() {
            return shell::skeleton_list(6, cx).into_any_element();
        }
        if p.detail.files.is_empty() {
            return shell::empty("files", "无文件差异", "当前比较范围内没有可见修改。", cx)
                .into_any_element();
        }
        let tree_mode = p.file_tree_mode;
        let entries: Vec<FileEntry> = if tree_mode {
            build_file_tree(&p.detail.files, &p.folded_dirs)
        } else {
            (0..p.detail.files.len())
                .map(|index| FileEntry::File { index, depth: 0 })
                .collect()
        };
        let entries = Rc::new(entries);
        let row_count = entries.len();
        uniform_list(
            "git-files",
            row_count,
            cx.processor(move |v, range: std::ops::Range<usize>, _, cx| {
                let Some(p) = &v.git else { return vec![] };
                let primary_working = p.mode == GitMode::Changes;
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
                                    .text_size(px(12.))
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
                                shell::selectable_row(("file", i), selected, cx)
                                    .h(px(28.))
                                    .pl(px(indent))
                                    .gap_1p5()
                                    .text_size(px(12.))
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
                                            .text_size(px(10.))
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
                                    .on_click(cx.listener(move |v, _, w, cx| v.git_patch(i, w, cx)))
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

    /// 成熟双栏式「工作区变更」左栏：树/平铺切换、路径过滤、已暂存与未暂存分组、批量暂存/取消暂存、丢弃修改，底部停靠提交栏或需求工作流联动卡。
    fn changes_panel(&self, p: &GitPage, cx: &Context<Self>) -> AnyElement {
        let busy = self.busy();
        let tree_mode = p.file_tree_mode;
        let query = p.changes_filter.read(cx).value().trim().to_lowercase();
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
        let any_dir_folded = !p.changes_folded_dirs.is_empty();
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
        let multi_sel: BTreeSet<usize> = p.changes_selected.clone();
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
                                p.changes_folded_dirs.clear();
                            } else {
                                p.changes_folded_dirs = all_dir_keys.iter().cloned().collect();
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
            shell::selectable_row(("chg-file", i), selected, cx)
                .flex_shrink_0()
                .min_w_0()
                .h(px(28.))
                .pl(px(indent))
                .pr_1p5()
                .gap_1p5()
                .text_size(px(12.))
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
                            .text_size(px(11.))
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
                        .text_size(px(10.))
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
                            if p.changes_selected.is_empty()
                                && let Some(prev) = p.detail.row
                                && prev != i
                            {
                                p.changes_selected.insert(prev);
                            }
                            if !p.changes_selected.remove(&i) {
                                p.changes_selected.insert(i);
                            }
                            p.changes_anchor = Some(i);
                            cx.notify();
                        }
                        return;
                    }
                    if mods.shift {
                        if let Some(p) = &mut v.git {
                            let anchor = p.changes_anchor.or(p.detail.row).unwrap_or(i);
                            let a_pos = vis_order_row.iter().position(|x| *x == anchor);
                            let b_pos = vis_order_row.iter().position(|x| *x == i);
                            if let (Some(a), Some(b)) = (a_pos, b_pos) {
                                let (lo, hi) = if a <= b { (a, b) } else { (b, a) };
                                for &idx in &vis_order_row[lo..=hi] {
                                    p.changes_selected.insert(idx);
                                }
                            } else {
                                p.changes_selected.insert(i);
                            }
                            p.changes_anchor = Some(anchor);
                            cx.notify();
                        }
                        return;
                    }
                    if event.click_count() >= 2 && stageable {
                        v.stage_file_row(i, w, cx);
                    } else {
                        if let Some(p) = &mut v.git {
                            p.changes_selected.clear();
                            p.changes_anchor = Some(i);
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
                for k in &p.changes_folded_dirs {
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
                                .text_size(px(12.))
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
                                        if !p.changes_folded_dirs.remove(&store_key) {
                                            p.changes_folded_dirs.insert(store_key.clone());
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
            body = body.child(shell::empty(
                "circle-check",
                "工作区干净",
                "当前没有未提交的文件变更。",
                cx,
            ));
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
                            p.staged_folded = !p.staged_folded;
                            cx.notify();
                        }
                    }))
                    .child(
                        shell::icon(if p.staged_folded {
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
            if !p.staged_folded {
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
                            p.unstaged_folded = !p.unstaged_folded;
                            cx.notify();
                        }
                    }))
                    .child(
                        shell::icon(if p.unstaged_folded {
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
            if !p.unstaged_folded {
                body = append_section(body, "u/", &unstaged, "暂无未暂存变更");
            }
        }

        let mut container = pane(cx).child(header);
        if let Some(op) = &p.snapshot.status.operation {
            container = container.child(
                h_flex()
                    .px_2p5()
                    .py_1p5()
                    .gap_1p5()
                    .flex_shrink_0()
                    .items_center()
                    .bg(cx.theme().danger.opacity(0.1))
                    .border_b_1()
                    .border_color(cx.theme().danger.opacity(0.28))
                    .text_xs()
                    .text_color(cx.theme().danger)
                    .child(shell::icon("circle-alert").size(px(13.)))
                    .child(format!("仓库状态 · {op}")),
            );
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
                        Input::new(&p.changes_filter)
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
                                        p.changes_selected.clear();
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

    /// 仓库全部文件的可搜索目录列表（虚拟化渲染）。
    fn repo_files_list(&self, p: &GitPage, cx: &Context<Self>) -> AnyElement {
        let mut container = v_flex().flex_1().min_h_0().child(
            div().p_2().flex_shrink_0().child(
                Input::new(&p.repo_files_search)
                    .small()
                    .prefix(shell::icon("search"))
                    .cleanable(true),
            ),
        );
        if self.is_loading(Lane::GitTree) && !p.repo_files_loaded {
            return container
                .child(shell::skeleton_list(8, cx))
                .into_any_element();
        }
        if p.repo_files_filtered.is_empty() {
            return container
                .child(shell::empty(
                    "folder-tree",
                    "无匹配文件",
                    "调整搜索关键词或刷新仓库文件。",
                    cx,
                ))
                .into_any_element();
        }
        let entries: Vec<FileEntry> = {
            let synthetic: Vec<Change> = p
                .repo_files_filtered
                .iter()
                .map(|path| Change {
                    side: Side::Working,
                    code: ' ',
                    path: path.clone(),
                    previous: None,
                })
                .collect();
            let searching = !p.repo_files_search.read(cx).value().trim().is_empty();
            if p.file_tree_mode && !searching {
                build_file_tree(&synthetic, &p.repo_files_folded)
            } else {
                (0..synthetic.len())
                    .map(|index| FileEntry::File { index, depth: 0 })
                    .collect()
            }
        };
        let entries = Rc::new(entries);
        let count = entries.len();
        container = container.child(
            uniform_list(
                "repo-all-files",
                count,
                cx.processor(move |v, range: std::ops::Range<usize>, _, cx| {
                    let Some(p) = &v.git else { return vec![] };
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
                                    shell::row(("rdir", pos), false, false, cx)
                                        .h(px(26.))
                                        .pl(px(indent))
                                        .gap_1()
                                        .text_size(px(12.))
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
                                        .child(shell::count_badge(*count, cx))
                                        .on_click(cx.listener(move |v, _, _, cx| {
                                            if let Some(p) = &mut v.git {
                                                if !p.repo_files_folded.remove(&toggle_key) {
                                                    p.repo_files_folded.insert(toggle_key.clone());
                                                }
                                                cx.notify();
                                            }
                                        }))
                                        .into_any_element(),
                                )
                            }
                            FileEntry::File { index, depth } => {
                                let path = p.repo_files_filtered.get(*index)?.clone();
                                let selected = p.repo_file_selected.as_ref() == Some(&path);
                                let display = path.display().to_string();
                                let copy = display.clone();
                                let hist_path = path.clone();
                                let label = if p.file_tree_mode {
                                    path.file_name()
                                        .unwrap_or_default()
                                        .to_string_lossy()
                                        .into_owned()
                                } else {
                                    display.clone()
                                };
                                let indent = 8.
                                    + (*depth).min(16) as f32 * 14.
                                    + if p.file_tree_mode { 16. } else { 0. };
                                let owner = cx.weak_entity();
                                Some(
                                    shell::selectable_row(("rfile", *index), selected, cx)
                                        .h(px(26.))
                                        .pl(px(indent))
                                        .gap_1p5()
                                        .text_size(px(12.))
                                        .child(shell::file_type_icon(&path, false, cx))
                                        .child(
                                            div()
                                                .flex_1()
                                                .min_w_0()
                                                .when(selected, |e| {
                                                    e.font_weight(FontWeight::SEMIBOLD)
                                                })
                                                .truncate()
                                                .child(label),
                                        )
                                        .tooltip(move |w, cx| {
                                            Tooltip::new(display.clone()).build(w, cx)
                                        })
                                        .on_click(cx.listener(move |v, _, w, cx| {
                                            v.load_repo_file_preview(path.clone(), w, cx);
                                        }))
                                        .context_menu(move |menu, w, cx| {
                                            let _ = &copy;
                                            let hp = hist_path.clone();
                                            let o = owner.clone();
                                            let menu = append_open_and_locate_items(
                                                menu,
                                                &o,
                                                hp.clone(),
                                                OpenMenuOpts {
                                                    is_dir: false,
                                                    is_deleted: false,
                                                    allow_repo_files: false,
                                                },
                                                w,
                                                cx,
                                            );
                                            let menu = menu.separator();
                                            let menu = append_copy_path_items(
                                                menu,
                                                &o,
                                                hp.clone(),
                                                false,
                                                false,
                                                None,
                                            );
                                            menu.separator()
                                                .item(
                                                    PopupMenuItem::new("查看此文件历史")
                                                        .icon(shell::icon("file-clock"))
                                                        .on_click(move |_, w, cx| {
                                                            let _ = o.update(cx, |v, cx| {
                                                                v.search_file_history(&hp, w, cx);
                                                            });
                                                        }),
                                                )
                                                .scrollable(true)
                                                .max_h(px(460.))
                                        })
                                        .into_any_element(),
                                )
                            }
                        })
                        .collect()
                }),
            )
            .track_scroll(&p.repo_files_scroll)
            .flex_1()
            .min_h_0()
            .mx_1(),
        );
        container
            .child(
                shell::footer_bar(cx)
                    .child(
                        div()
                            .flex_1()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child(format!("共 {} 个文件", p.repo_files_filtered.len())),
                    )
                    .child(
                        shell::tool(
                            "toggle-repo-tree",
                            if p.file_tree_mode {
                                "list"
                            } else {
                                "list-tree"
                            },
                            if p.file_tree_mode {
                                "切换平铺列表"
                            } else {
                                "切换目录树"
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
                    ),
            )
            .into_any_element()
    }

    /// 复制「仓库文件」预览面板中当前选中的文本（保留原始 `\t`）。
    pub(super) fn copy_repo_file_selection(&mut self, cx: &mut Context<Self>) -> bool {
        let extracted = self.git.as_ref().and_then(|p| {
            if !p.repo_file_sel.has_selection() {
                return None;
            }
            let raw_lines: Vec<String> = p
                .repo_file_preview
                .as_ref()
                .filter(|prev| !prev.binary)
                .and_then(|prev| prev.text.as_deref())
                .map(|t| t.lines().map(str::to_owned).collect())?;
            let text = p.repo_file_sel.selected_text(&raw_lines)?;
            let count = p.repo_file_sel.selected_line_count(raw_lines.len());
            Some((text, count))
        });
        let Some((text, lines)) = extracted else {
            return false;
        };
        let chars = text.chars().count();
        self.copy_with_receipt(
            text,
            format!("已复制选中内容 · {lines} 行（{chars} 字符）"),
            cx,
        );
        true
    }

    /// 清空「仓库文件」预览面板中的文本选区。
    pub(in crate::preview) fn clear_repo_file_selection(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(p) = &mut self.git else {
            return false;
        };
        if p.repo_file_sel.clear() {
            cx.notify();
            true
        } else {
            false
        }
    }

    /// 结束「仓库文件」预览面板的左键拖选。
    fn end_repo_file_drag(&mut self, cx: &mut Context<Self>) {
        if let Some(p) = &mut self.git
            && p.repo_file_sel.end_drag()
        {
            cx.notify();
        }
    }

    /// 仓库文件只读代码预览面板（带等宽行号、语法高亮、选择复制、全部复制、二进制检测与截断提示）。
    fn repo_file_panel(&self, p: &GitPage, cx: &Context<Self>) -> Div {
        let panel = pane(cx)
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|v, _, _, cx| v.end_repo_file_drag(cx)),
            )
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(|v, _, _, cx| v.end_repo_file_drag(cx)),
            );
        let Some(path) = &p.repo_file_selected else {
            return panel
                .child(shell::toolbar(cx).child(shell::title("文件预览")))
                .child(shell::empty(
                    "file-text",
                    "选择文件",
                    "从中间文件树点击任意文件进行只读预览。",
                    cx,
                ));
        };
        let file_name = path
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned();
        let full = path.display().to_string();
        let hist_path = path.clone();
        let ed_rel_path = path.clone();
        let reveal_rel_path = path.clone();
        let copy_all_text = p
            .repo_file_preview
            .as_ref()
            .filter(|prev| !prev.binary)
            .and_then(|prev| prev.text.clone());
        let copy_all_name = file_name.clone();
        let rf_has_sel = p.repo_file_sel.has_selection();
        let rf_sel_lines = p
            .repo_file_preview
            .as_ref()
            .and_then(|prev| prev.text.as_deref())
            .map_or(0, |t| {
                p.repo_file_sel.selected_line_count(t.lines().count())
            });
        let header = shell::toolbar(cx)
            .px_2()
            .gap_1()
            .child(
                shell::icon(shell::file_icon(path))
                    .size(px(15.))
                    .text_color(cx.theme().muted_foreground),
            )
            .child(shell::text("rf-title", file_name))
            .when_some(p.repo_file_preview.as_ref(), |bar, prev| {
                bar.child(shell::badge(
                    if prev.bytes >= 1024 {
                        format!("{:.1} KB", prev.bytes as f64 / 1024.0)
                    } else {
                        format!("{} B", prev.bytes)
                    },
                    shell::Tone::Neutral,
                    cx,
                ))
            })
            .when(rf_has_sel, |bar| {
                bar.child(
                    Button::new("rf-copy-sel")
                        .xsmall()
                        .primary()
                        .icon(shell::icon("copy").size(px(13.)))
                        .label(if rf_sel_lines > 1 {
                            format!("复制选中 ({rf_sel_lines} 行)")
                        } else {
                            "复制选中".to_owned()
                        })
                        .tooltip("复制当前选中内容   ⌘C")
                        .on_click(cx.listener(|v, _, _, cx| {
                            v.copy_repo_file_selection(cx);
                        })),
                )
            })
            .when_some(copy_all_text, |bar, text| {
                bar.child(
                    Button::new("rf-copy-all")
                        .xsmall()
                        .ghost()
                        .icon(shell::icon("clipboard-copy").size(px(13.)))
                        .label("全部复制")
                        .tooltip("复制当前文件全部预览文本")
                        .on_click(cx.listener(move |v, _, _, cx| {
                            let lines = text.lines().count();
                            let chars = text.chars().count();
                            v.copy_with_receipt(
                                text.clone(),
                                format!(
                                    "已复制全部内容 · {copy_all_name}（{lines} 行，{chars} 字符）"
                                ),
                                cx,
                            );
                        })),
                )
            })
            .child(
                Button::new("rf-open-editor")
                    .xsmall()
                    .ghost()
                    .icon(shell::icon("code").size(px(13.)))
                    .tooltip("用默认编辑器打开")
                    .on_click(cx.listener(move |v, _, _, cx| {
                        if let (Some((_, repo_rel, _)), Some(abs)) = (
                            v.git_checkout_open_context(),
                            v.resolve_checkout_path(&ed_rel_path),
                        ) {
                            v.open_file_in_external(abs, &repo_rel, None, false, cx);
                        }
                    })),
            )
            .child(
                Button::new("rf-reveal")
                    .xsmall()
                    .ghost()
                    .icon(shell::icon("folder-open").size(px(13.)))
                    .tooltip("在访达中显示")
                    .on_click(cx.listener(move |v, _, _, cx| {
                        if let Some(abs) = v.resolve_checkout_path(&reveal_rel_path) {
                            v.reveal_path_in_finder(abs, cx);
                        }
                    })),
            )
            .child(
                Button::new("rf-blame")
                    .xsmall()
                    .when(p.repo_file_annotate, Button::primary)
                    .when(!p.repo_file_annotate, Button::ghost)
                    .icon(shell::icon("user-round-search").size(px(13.)))
                    .label("Blame")
                    .tooltip("显示或隐藏逐行提交信息（Blame），悬停看详情、点击跳提交")
                    .disabled(self.busy())
                    .on_click(cx.listener(|v, _, w, cx| {
                        v.toggle_repo_file_origins(w, cx);
                    })),
            )
            .child(
                Button::new("rf-history")
                    .xsmall()
                    .ghost()
                    .icon(shell::icon("file-clock").size(px(13.)))
                    .label("文件历史")
                    .on_click(cx.listener(move |v, _, w, cx| {
                        v.search_file_history(&hist_path, w, cx);
                    })),
            )
            .child(
                Button::new("rf-copy")
                    .xsmall()
                    .ghost()
                    .icon(shell::icon("copy").size(px(13.)))
                    .tooltip("复制相对路径")
                    .on_click(cx.listener(move |v, _, _, cx| {
                        v.copy_with_receipt(full.clone(), format!("已复制相对路径 · {full}"), cx);
                    })),
            )
            .child(
                shell::tool(
                    "rf-dock",
                    if p.layout.bottom {
                        "panel-right"
                    } else {
                        "panel-bottom"
                    },
                    if p.layout.bottom {
                        "停靠右侧"
                    } else {
                        "停靠下方"
                    },
                )
                .xsmall()
                .on_click(cx.listener(|v, _, _, cx| v.toggle_detail_bottom(cx))),
            );
        if self.is_loading(Lane::GitFile) && p.repo_file_preview.is_none() {
            return panel.child(header).child(shell::skeleton_list(10, cx));
        }
        let Some(preview) = &p.repo_file_preview else {
            return panel.child(header).child(shell::empty(
                "file-text",
                "等待读取",
                "文件尚未加载。",
                cx,
            ));
        };
        if preview.binary {
            return panel.child(header).child(shell::empty(
                "file-code",
                "二进制文件",
                "当前文件包含二进制内容，不支持文本预览。",
                cx,
            ));
        }
        let raw_lines: Arc<Vec<String>> = Arc::new(
            preview
                .text
                .as_deref()
                .unwrap_or_default()
                .lines()
                .map(str::to_owned)
                .collect(),
        );
        let line_count = raw_lines.len();
        let lang = syntax::Lang::from_path(path);
        let syntax_on = self.ui_state.git_syntax_highlight;
        let code_size = cx.theme().mono_font_size;
        let code_px = f32::from(code_size).clamp(10.0, 20.0);
        let row_h = px((code_px * 1.65).round().max(18.0));
        let mut out = panel.child(header);
        if preview.truncated {
            out = out.child(
                div()
                    .px_3()
                    .py_1()
                    .bg(cx.theme().warning.opacity(0.1))
                    .text_xs()
                    .text_color(cx.theme().warning)
                    .child("文件较大，仅展示前 512 KB 内容。"),
            );
        }
        let annotate = p.repo_file_annotate;
        let origins: Arc<Vec<LineOrigin>> = if annotate {
            Arc::new(p.repo_file_origins.clone())
        } else {
            Arc::new(Vec::new())
        };
        let owner_rf = cx.weak_entity();
        let raw_for_list = raw_lines.clone();
        out.child(
            uniform_list(
                "repo-file-lines",
                line_count,
                cx.processor(move |v, range: std::ops::Range<usize>, _, cx| {
                    let Some(p) = &v.git else { return vec![] };
                    let dark = cx.theme().is_dark();
                    let theme = cx.theme();
                    let sel = &p.repo_file_sel;
                    let raw_for_list_outer = raw_for_list.clone();
                    range
                        .filter_map(|i| {
                            let raw = raw_for_list_outer.get(i)?;
                            let disp = if raw.contains('\t') {
                                raw.replace('\t', "    ")
                            } else {
                                raw.clone()
                            };
                            let (sel_range, empty_sel_bg) = sel.selection_range_for_line(i, &disp);
                            let sel_mark = sel_range.map(|r| (r, theme.selection));
                            let syntax_hl = if syntax_on && lang != syntax::Lang::Plain {
                                syntax::highlight_line(lang, &disp, dark)
                            } else {
                                vec![]
                            };
                            let merged = syntax::merge_highlights(syntax_hl, None, sel_mark);
                            let styled = StyledText::new(disp.clone()).with_highlights(merged);
                            let layout_down = styled.layout().clone();
                            let layout_move = styled.layout().clone();
                            let disp_len = disp.len();
                            let disp_down = disp.clone();
                            let disp_move = disp;
                            let o_ln_down = owner_rf.clone();
                            let o_ln_move = owner_rf.clone();
                            let o_code_down = owner_rf.clone();
                            let o_code_move = owner_rf.clone();
                            let o_ctx = owner_rf.clone();
                            let has_sel_row = sel.has_selection();
                            let raw_line_copy = raw.clone();
                            let raw_all_ln = raw_for_list_outer.clone();
                            let raw_all_code = raw_for_list_outer.clone();
                            let raw_all_ctx = raw_for_list_outer.clone();
                            let blame_cell = annotate.then(|| {
                                let origin = origins.get(i);
                                let prev_oid = i
                                    .checked_sub(1)
                                    .and_then(|k| origins.get(k))
                                    .map(|o| &o.oid);
                                let same_run = origin.is_some_and(|cur| prev_oid == Some(&cur.oid));
                                diff::blame_gutter_cell(
                                    "rf-origin",
                                    i,
                                    origin,
                                    same_run,
                                    true,
                                    i > 0,
                                    &owner_rf,
                                    cx,
                                )
                            });
                            Some(
                                h_flex()
                                    .id(("rf-row", i))
                                    .h(row_h)
                                    .font_family(theme.mono_font_family.clone())
                                    .text_size(code_size)
                                    .line_height(row_h)
                                    .child(
                                        h_flex()
                                            .id(("rf-ln", i))
                                            .w(px(48.))
                                            .h_full()
                                            .pr_2()
                                            .justify_end()
                                            .items_center()
                                            .flex_shrink_0()
                                            .cursor_pointer()
                                            .text_color(theme.muted_foreground)
                                            .on_mouse_down(
                                                MouseButton::Left,
                                                move |ev: &MouseDownEvent, w, cx| {
                                                    cx.stop_propagation();
                                                    let _ = o_ln_down.update(cx, |v, cx| {
                                                        w.focus(&v.focus, cx);
                                                        if let Some(p) = &mut v.git {
                                                            let rs = &mut p.repo_file_sel;
                                                            rs.selected_line = Some(i);
                                                            let s_pt = DiffPoint {
                                                                line_idx: i,
                                                                byte_offset: 0,
                                                            };
                                                            let e_pt = DiffPoint {
                                                                line_idx: i,
                                                                byte_offset: disp_len,
                                                            };
                                                            let anchor = if ev.modifiers.shift
                                                                && let Some((a, _)) = rs.selection
                                                            {
                                                                DiffPoint {
                                                                    line_idx: a.line_idx,
                                                                    byte_offset: 0,
                                                                }
                                                            } else {
                                                                s_pt
                                                            };
                                                            let focus = if anchor.line_idx <= i {
                                                                e_pt
                                                            } else {
                                                                s_pt
                                                            };
                                                            rs.selection = Some((anchor, focus));
                                                            rs.dragging = true;
                                                            rs.line_drag = true;
                                                            cx.notify();
                                                        }
                                                    });
                                                },
                                            )
                                            .on_mouse_move(move |ev: &MouseMoveEvent, _, cx| {
                                                let dragging = o_ln_move.upgrade().is_some_and(|v| {
                                                    v.read(cx)
                                                        .git
                                                        .as_ref()
                                                        .is_some_and(|p| p.repo_file_sel.dragging)
                                                });
                                                if !dragging {
                                                    return;
                                                }
                                                if ev.pressed_button != Some(MouseButton::Left) {
                                                    let _ = o_ln_move.update(cx, |v, cx| {
                                                        v.end_repo_file_drag(cx)
                                                    });
                                                    return;
                                                }
                                                let _ = o_ln_move.update(cx, |v, cx| {
                                                    if let Some(p) = &mut v.git {
                                                        let rs = &mut p.repo_file_sel;
                                                        if let Some((a, f)) = &mut rs.selection {
                                                            let target = if i >= a.line_idx {
                                                                (
                                                                    0,
                                                                    DiffPoint {
                                                                        line_idx: i,
                                                                        byte_offset: disp_len,
                                                                    },
                                                                )
                                                            } else {
                                                                let al = raw_all_ln
                                                                    .get(a.line_idx)
                                                                    .map_or(0, |s| {
                                                                        s.replace('\t', "    ").len()
                                                                    });
                                                                (
                                                                    al,
                                                                    DiffPoint {
                                                                        line_idx: i,
                                                                        byte_offset: 0,
                                                                    },
                                                                )
                                                            };
                                                            if a.byte_offset != target.0
                                                                || *f != target.1
                                                            {
                                                                a.byte_offset = target.0;
                                                                *f = target.1;
                                                                cx.notify();
                                                            }
                                                        }
                                                    }
                                                });
                                            })
                                            .child((i + 1).to_string()),
                                    )
                                    .when_some(blame_cell, |row, cell| row.child(cell))
                                    .child(
                                        h_flex()
                                            .id(("rf-code", i))
                                            .flex_1()
                                            .min_w_0()
                                            .h_full()
                                            .pl_2p5()
                                            .items_center()
                                            .cursor_text()
                                            .when(empty_sel_bg, |e| {
                                                e.bg(theme.selection.opacity(0.65))
                                            })
                                            .on_mouse_down(
                                                MouseButton::Left,
                                                move |ev: &MouseDownEvent, w, cx| {
                                                    cx.stop_propagation();
                                                    let rel = if disp_len == 0 {
                                                        0
                                                    } else {
                                                        let ix = match layout_down
                                                            .index_for_position(ev.position)
                                                        {
                                                            Ok(k) | Err(k) => k,
                                                        };
                                                        clamp_char_boundary(&disp_down, ix)
                                                    };
                                                    let pt = DiffPoint {
                                                        line_idx: i,
                                                        byte_offset: rel,
                                                    };
                                                    let _ = o_code_down.update(cx, |v, cx| {
                                                        w.focus(&v.focus, cx);
                                                        if let Some(p) = &mut v.git {
                                                            let rs = &mut p.repo_file_sel;
                                                            rs.selected_line = Some(i);
                                                            if ev.click_count >= 3 {
                                                                rs.selection = Some((
                                                                    DiffPoint {
                                                                        line_idx: i,
                                                                        byte_offset: 0,
                                                                    },
                                                                    DiffPoint {
                                                                        line_idx: i,
                                                                        byte_offset: disp_len,
                                                                    },
                                                                ));
                                                                rs.dragging = false;
                                                                rs.line_drag = false;
                                                            } else if ev.click_count == 2 {
                                                                let wr =
                                                                    word_range_at(&disp_down, rel);
                                                                rs.selection = Some((
                                                                    DiffPoint {
                                                                        line_idx: i,
                                                                        byte_offset: wr.start,
                                                                    },
                                                                    DiffPoint {
                                                                        line_idx: i,
                                                                        byte_offset: wr.end,
                                                                    },
                                                                ));
                                                                rs.dragging = false;
                                                                rs.line_drag = false;
                                                            } else if ev.modifiers.shift {
                                                                let anchor = rs
                                                                    .selection
                                                                    .map(|(a, _)| a)
                                                                    .unwrap_or(pt);
                                                                rs.selection = Some((anchor, pt));
                                                                rs.dragging = true;
                                                                rs.line_drag = false;
                                                            } else {
                                                                rs.selection = Some((pt, pt));
                                                                rs.dragging = true;
                                                                rs.line_drag = false;
                                                            }
                                                            cx.notify();
                                                        }
                                                    });
                                                },
                                            )
                                            .on_mouse_move(move |ev: &MouseMoveEvent, _, cx| {
                                                let state = o_code_move.upgrade().and_then(|v| {
                                                    let p = v.read(cx).git.as_ref()?;
                                                    let rs = &p.repo_file_sel;
                                                    if !rs.dragging {
                                                        return None;
                                                    }
                                                    Some((rs.line_drag, rs.selection?.0.line_idx))
                                                });
                                                let Some((line_drag, anchor_line)) = state else {
                                                    return;
                                                };
                                                if ev.pressed_button != Some(MouseButton::Left) {
                                                    let _ = o_code_move.update(cx, |v, cx| {
                                                        v.end_repo_file_drag(cx)
                                                    });
                                                    return;
                                                }
                                                let rel = if line_drag {
                                                    if i >= anchor_line { disp_len } else { 0 }
                                                } else if disp_len == 0 {
                                                    0
                                                } else {
                                                    let ix = match layout_move
                                                        .index_for_position(ev.position)
                                                    {
                                                        Ok(k) | Err(k) => k,
                                                    };
                                                    clamp_char_boundary(&disp_move, ix)
                                                };
                                                let pt = DiffPoint {
                                                    line_idx: i,
                                                    byte_offset: rel,
                                                };
                                                let _ = o_code_move.update(cx, |v, cx| {
                                                    if let Some(p) = &mut v.git {
                                                        let rs = &mut p.repo_file_sel;
                                                        if let Some((a, f)) = &mut rs.selection {
                                                            if line_drag {
                                                                let new_ao = if i >= a.line_idx {
                                                                    0
                                                                } else {
                                                                    raw_all_code
                                                                        .get(a.line_idx)
                                                                        .map_or(0, |s| {
                                                                            s.replace('\t', "    ")
                                                                                .len()
                                                                        })
                                                                };
                                                                if a.byte_offset != new_ao
                                                                    || *f != pt
                                                                {
                                                                    a.byte_offset = new_ao;
                                                                    *f = pt;
                                                                    cx.notify();
                                                                }
                                                            } else if *f != pt {
                                                                *f = pt;
                                                                cx.notify();
                                                            }
                                                        }
                                                    }
                                                });
                                            })
                                            .child(div().whitespace_nowrap().child(styled)),
                                    )
                                    .context_menu(move |mut menu, _, _| {
                                        let o_sel = o_ctx.clone();
                                        let o_line = o_ctx.clone();
                                        let o_all = o_ctx.clone();
                                        let o_sa = o_ctx.clone();
                                        let lc = raw_line_copy.clone();
                                        let all_ref = raw_all_ctx.clone();
                                        let all_ref2 = raw_all_ctx.clone();
                                        if has_sel_row {
                                            menu = menu
                                                .item(
                                                    PopupMenuItem::new("复制选中内容   ⌘C")
                                                        .icon(shell::icon("copy"))
                                                        .on_click(move |_, _, cx| {
                                                            let _ = o_sel.update(cx, |v, cx| {
                                                                v.copy_repo_file_selection(cx);
                                                            });
                                                        }),
                                                )
                                                .separator();
                                        }
                                        menu.item(
                                            PopupMenuItem::new("复制当前行")
                                                .icon(shell::icon("copy"))
                                                .on_click(move |_, _, cx| {
                                                    let _ = o_line.update(cx, |v, cx| {
                                                        v.copy_with_receipt(
                                                            lc.clone(),
                                                            format!("已复制当前行 (L{})", i + 1),
                                                            cx,
                                                        );
                                                    });
                                                }),
                                        )
                                        .item(
                                            PopupMenuItem::new("全部复制")
                                                .icon(shell::icon("clipboard-copy"))
                                                .on_click(move |_, _, cx| {
                                                    let _ = o_all.update(cx, |v, cx| {
                                                        let text = all_ref.join("\n");
                                                        let chars = text.chars().count();
                                                        v.copy_with_receipt(
                                                            text,
                                                            format!(
                                                                "已复制全部内容（{} 行，{chars} 字符）",
                                                                all_ref.len()
                                                            ),
                                                            cx,
                                                        );
                                                    });
                                                }),
                                        )
                                        .item(
                                            PopupMenuItem::new("全选   ⌘A")
                                                .icon(shell::icon("check"))
                                                .on_click(move |_, _, cx| {
                                                    let _ = o_sa.update(cx, |v, cx| {
                                                        if let Some(p) = &mut v.git
                                                            && p.repo_file_sel.select_all(&all_ref2)
                                                        {
                                                            cx.notify();
                                                        }
                                                    });
                                                }),
                                        )
                                    }),
                            )
                        })
                        .collect()
                }),
            )
            .track_scroll(&p.repo_file_scroll)
            .flex_1()
            .min_h_0(),
        )
    }

    /// 对比状态区分父对象和用户指定的两端，交换版本也必须重新读取。
    fn git_details(&self, p: &GitPage, cx: &Context<Self>) -> Div {
        if p.mode == GitMode::Files {
            return self.repo_file_panel(p, cx);
        }
        let mut panel = pane(cx);
        let mut header = shell::toolbar(cx).flex_shrink_0().gap_1().px_2();
        if let Some((left, right)) = &p.detail.compare {
            let (a, b) = (left.clone(), right.clone());
            header = header
                .child(shell::icon("git-compare").size(px(15.)))
                .child(shell::text(
                    "compare",
                    format!("{}  →  {}", a.short(), b.short()),
                ))
                .child(
                    shell::tool("reverse-compare", "arrow-left-right", "交换比较方向")
                        .disabled(self.busy())
                        .on_click(cx.listener(move |v, _, w, cx| {
                            v.compare_git(b.clone(), a.clone(), w, cx)
                        })),
                );
        } else if let Some(i) = p.detail.commit {
            let c = &p.snapshot.commits[i];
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
            if c.parents.len() > 1 {
                let list = c.parents.clone();
                let owner = cx.weak_entity();
                header = header.child(
                    Button::new("parents")
                        .xsmall()
                        .ghost()
                        .disabled(self.busy())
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
                                                v.git_detail(Some(i), n, w, cx)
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
                let mut body_el = v_flex()
                    .id("commit-msg-body")
                    .w_full()
                    .pl(px(19.))
                    .max_h(px(260.))
                    .overflow_y_scroll()
                    .gap(px(2.))
                    .text_xs()
                    .line_height(px(17.))
                    .text_color(t.foreground.opacity(0.88));
                for line_text in full_body.lines() {
                    body_el = body_el.child(div().w_full().whitespace_normal().child(
                        if line_text.is_empty() {
                            " ".to_owned()
                        } else {
                            line_text.to_owned()
                        },
                    ));
                }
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

    /// 展示计划指纹、IDEA 风格文件清单、阻断卡片与可折叠审计指纹。
    pub(super) fn impact(&self, action: ActionPlan, w: &mut Window, cx: &mut Context<Self>) {
        let owner = cx.weak_entity();
        let plan = action.preview().clone();
        let Some(p) = &self.git else { return };
        let has_conflict = p
            .snapshot
            .status
            .changes
            .iter()
            .any(|c| c.side == Side::Conflict);
        let is_dirty_only_pull = plan.intent.action == GitAction::Pull
            && !p.snapshot.status.changes.is_empty()
            && p.snapshot.status.operation.is_none()
            && !has_conflict
            && plan.reasons.len() == 1
            && plan.reasons[0] == gitspace_domain::history::DIRTY_WORKTREE_REASON;
        if is_dirty_only_pull {
            self.open_dirty_pull_dialog(action, w, cx);
            return;
        }
        let full_repo_title = p.title_with_root(self.workspace_root_path());
        let repo_name_only = match self.workspace_root_path() {
            Some(root) => super::format_repo_display(root, &p.snapshot.checkout.relative_path),
            None => p.snapshot.checkout.relative_path.display().to_string(),
        };
        let head_short = p
            .snapshot
            .oid
            .as_ref()
            .map_or("无提交", Oid::short)
            .to_owned();
        let is_linked_wt = p.snapshot.checkout.git_dir != p.snapshot.checkout.repo.common.path;
        let branch_label = head(&p.snapshot.head);
        let staged_n = p
            .snapshot
            .status
            .changes
            .iter()
            .filter(|c| c.side == Side::Index)
            .count();
        let unstaged_n = p
            .snapshot
            .status
            .changes
            .iter()
            .filter(|c| matches!(c.side, Side::Working | Side::New))
            .count();
        let occupied_n = p.snapshot.occupied.len();
        let counts = if staged_n > 0 || unstaged_n > 0 {
            format!("已暂存 {staged_n} · 未暂存 {unstaged_n} · {occupied_n} 处其他检出")
        } else {
            format!(
                "{} 条变更 · {occupied_n} 处其他检出",
                p.snapshot.status.changes.len()
            )
        };
        let is_commit_op = matches!(
            plan.intent.action,
            GitAction::CommitIndex | GitAction::AmendCommit
        );
        let is_drop_commit = plan.intent.action == GitAction::DropCommit;
        let is_dirty_wt_remove =
            plan.intent.action == GitAction::WorktreeRemove && !action.worktree_dirty().is_empty();
        let wt_dirty_rows: Vec<Change> = if is_dirty_wt_remove {
            action.worktree_dirty().to_vec()
        } else {
            vec![]
        };
        let show_file_list = is_dirty_wt_remove
            || matches!(
                plan.intent.action,
                GitAction::CommitIndex
                    | GitAction::AmendCommit
                    | GitAction::StageAll
                    | GitAction::UnstageAll
            );
        let parameter = plan.intent.parameter.clone();
        let target_oid = plan.target.as_ref().map(|o| o.as_str().to_owned());
        let target_short = plan
            .target
            .as_ref()
            .map(|o| o.short().to_owned())
            .unwrap_or_else(|| "无本地目标".into());
        let file_rows: Vec<Change> = if is_dirty_wt_remove {
            wt_dirty_rows
        } else if show_file_list {
            action
                .shown()
                .status
                .changes
                .iter()
                .filter(|c| {
                    if plan.intent.action == GitAction::StageAll {
                        matches!(c.side, Side::Working | Side::New)
                    } else {
                        c.side == Side::Index
                    }
                })
                .cloned()
                .collect()
        } else {
            vec![]
        };
        let list_title = if is_dirty_wt_remove {
            format!("待丢弃的工作树变更 · {}", file_rows.len())
        } else if plan.intent.action == GitAction::StageAll {
            format!("待暂存文件 · {}", file_rows.len())
        } else if plan.intent.action == GitAction::UnstageAll {
            format!("待取消暂存文件 · {}", file_rows.len())
        } else {
            format!("待提交文件 · {}", file_rows.len())
        };
        // 过滤掉已结构化渲染的文件裸行与 40 位指纹行，常规区域仅留可读提示。
        let mut readable_details = Vec::new();
        let mut tech_lines = plan.trace.clone();
        for line in action.detail() {
            let is_raw_file = show_file_list
                && line.contains("   ")
                && line
                    .chars()
                    .next()
                    .is_some_and(|ch| matches!(ch, 'M' | 'A' | 'D' | 'R' | 'C' | '?' | 'U' | 'T'));
            let is_raw_hash_line =
                line.starts_with("HEAD ") && (line.contains("索引 ") || line.contains("工作区 "));
            if is_raw_file {
                continue;
            } else if is_raw_hash_line {
                tech_lines.push(line.clone());
            } else {
                readable_details.push(line.clone());
            }
        }
        let is_fetch_or_pull = matches!(plan.intent.action, GitAction::Fetch | GitAction::Pull);
        let cur_fetch_scope = action.fetch_scope();
        let show_tech = cx.new(|_| false);
        w.open_dialog(cx, move |dialog, _, cx| {
            let owner = owner.clone();
            let action = action.clone();
            let expanded = *show_tech.read(cx);
            let t = cx.theme();

            // 1. 顶部概览卡片
            let tip_full_title = full_repo_title.clone();
            let mut summary = v_flex()
                .w_full()
                .min_w_0()
                .flex_shrink_0()
                .overflow_hidden()
                .rounded_md()
                .border_1()
                .border_color(t.border)
                .bg(t.muted.opacity(0.22))
                .p_3()
                .gap_2()
                .child(
                    h_flex()
                        .w_full()
                        .min_w_0()
                        .items_center()
                        .gap_2()
                        .child(
                            div()
                                .flex_shrink_0()
                                .text_xs()
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(t.muted_foreground)
                                .child("Git"),
                        )
                        .child(
                            div()
                                .id("impact-repo-path")
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_sm()
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(t.foreground)
                                .child(repo_name_only.clone())
                                .tooltip(move |w, cx| {
                                    Tooltip::new(tip_full_title.clone()).build(w, cx)
                                }),
                        )
                        .when(is_linked_wt, |r| {
                            r.child(shell::badge("工作树", shell::Tone::Neutral, cx))
                        })
                        .child(shell::badge(head_short.clone(), shell::Tone::Neutral, cx)),
                )
                .child(
                    h_flex()
                        .w_full()
                        .min_w_0()
                        .items_center()
                        .gap_2()
                        .child(
                            div()
                                .max_w(px(340.))
                                .min_w_0()
                                .truncate()
                                .h(px(19.))
                                .px(px(6.))
                                .rounded(px(5.))
                                .bg(t.link.opacity(0.12))
                                .text_color(t.link)
                                .text_size(px(11.))
                                .line_height(px(19.))
                                .font_weight(FontWeight::MEDIUM)
                                .child(branch_label.clone()),
                        )
                        .child(div().flex_1())
                        .child(
                            div()
                                .flex_shrink_0()
                                .text_xs()
                                .text_color(t.muted_foreground)
                                .child(counts.clone()),
                        ),
                );
            if is_commit_op {
                let msg_trimmed = parameter.trim();
                let mut lines = msg_trimmed.lines();
                let title_line = lines.next().unwrap_or("").trim().to_owned();
                let body_text: String = lines.collect::<Vec<_>>().join("\n").trim().to_owned();
                let copy_msg = msg_trimmed.to_owned();
                summary = summary.child(
                    v_flex()
                        .w_full()
                        .min_w_0()
                        .overflow_hidden()
                        .rounded_md()
                        .border_1()
                        .border_color(t.border.opacity(0.8))
                        .bg(shell::elevated_bg(cx))
                        .px_3()
                        .py_2()
                        .gap_1()
                        .child(
                            h_flex()
                                .w_full()
                                .min_w_0()
                                .items_start()
                                .gap_2()
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .whitespace_normal()
                                        .text_sm()
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(if title_line.is_empty() {
                                            t.muted_foreground
                                        } else {
                                            t.foreground
                                        })
                                        .child(if title_line.is_empty() {
                                            "（沿用原提交说明）".to_owned()
                                        } else {
                                            title_line
                                        }),
                                )
                                .when(!copy_msg.is_empty(), |r| {
                                    r.child(
                                        Button::new("impact-copy-msg")
                                            .xsmall()
                                            .ghost()
                                            .icon(shell::icon("copy").size(px(12.)))
                                            .tooltip("复制完整提交说明")
                                            .on_click(move |_, _, cx| {
                                                cx.write_to_clipboard(ClipboardItem::new_string(
                                                    copy_msg.clone(),
                                                ));
                                            }),
                                    )
                                }),
                        )
                        .when(!body_text.is_empty(), |b| {
                            b.child(
                                div()
                                    .w_full()
                                    .pt_1()
                                    .border_t_1()
                                    .border_color(t.border.opacity(0.5))
                                    .text_xs()
                                    .line_height(px(18.))
                                    .text_color(t.muted_foreground)
                                    .whitespace_normal()
                                    .child(body_text),
                            )
                        }),
                );
            } else {
                let copy_target = target_oid.clone().unwrap_or_else(|| parameter.clone());
                summary = summary.child(
                    h_flex()
                        .w_full()
                        .items_center()
                        .gap_2()
                        .child(
                            div()
                                .text_xs()
                                .text_color(t.muted_foreground)
                                .flex_shrink_0()
                                .child("目标"),
                        )
                        .when(!parameter.trim().is_empty(), |r| {
                            r.child(
                                div()
                                    .min_w_0()
                                    .truncate()
                                    .text_xs()
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(t.foreground)
                                    .child(parameter.clone()),
                            )
                        })
                        .child(shell::badge(target_short.clone(), shell::Tone::Neutral, cx))
                        .child(div().flex_1())
                        .when(!copy_target.is_empty(), |r| {
                            r.child(
                                Button::new("impact-copy-target")
                                    .xsmall()
                                    .ghost()
                                    .icon(shell::icon("copy").size(px(12.)))
                                    .tooltip("复制完整目标标识")
                                    .on_click(move |_, _, cx| {
                                        cx.write_to_clipboard(ClipboardItem::new_string(
                                            copy_target.clone(),
                                        ));
                                    }),
                            )
                        }),
                );
            }

            let mut data = v_flex()
                .w_full()
                .min_w_0()
                .overflow_hidden()
                .px_1()
                .py_1()
                .gap_3()
                .child(summary);

            if is_fetch_or_pull {
                let all_on = cur_fetch_scope
                    == gitspace_domain::history::FetchScope::AllRemoteBranches;
                let owner_cur = owner.clone();
                let owner_all = owner.clone();
                data = data.child(
                    h_flex()
                        .w_full()
                        .px_3()
                        .py_2()
                        .gap_2()
                        .items_center()
                        .justify_between()
                        .rounded_md()
                        .border_1()
                        .border_color(t.border)
                        .bg(t.muted.opacity(0.18))
                        .child(
                            div()
                                .text_xs()
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(t.foreground)
                                .child("同步分支范围"),
                        )
                        .child(
                            shell::segmented_wrap(cx)
                                .child(
                                    shell::segmented_item("impact-scope-current", !all_on, cx)
                                        .child("仅检出分支")
                                        .when(all_on, |el| {
                                            el.on_click(move |_, w, cx| {
                                                w.close_dialog(cx);
                                                let _ = owner_cur.update(cx, |v, cx| {
                                                    v.ui_state.git_pull_all_branches = false;
                                                    v.persist_ui_state(cx);
                                                    v.preview_action(w, cx);
                                                });
                                            })
                                        }),
                                )
                                .child(
                                    shell::segmented_item("impact-scope-all", all_on, cx)
                                        .child("全部远端分支")
                                        .when(!all_on, |el| {
                                            el.on_click(move |_, w, cx| {
                                                w.close_dialog(cx);
                                                let _ = owner_all.update(cx, |v, cx| {
                                                    v.ui_state.git_pull_all_branches = true;
                                                    v.persist_ui_state(cx);
                                                    v.preview_action(w, cx);
                                                });
                                            })
                                        }),
                                ),
                        ),
                );
            }

            if is_dirty_wt_remove {
                data = data.child(shell::dialog_notice(
                    "triangle-alert",
                    format!(
                        "该工作树包含 {} 项未提交或未跟踪变更。选择「丢弃变更并强制移除」将永久丢弃这些变更并移除工作树（保留分支）；如需保留请点击取消。",
                        file_rows.len()
                    ),
                    shell::Tone::Danger,
                    cx,
                ));
            } else if is_drop_commit && plan.reasons.is_empty() {
                data = data.child(shell::dialog_notice(
                    "triangle-alert",
                    "将改写当前本地分支历史并永久移除选中提交（仅限未推送提交）。若后续提交依赖该提交，可能触发冲突并中止保留现场。",
                    shell::Tone::Danger,
                    cx,
                ));
            }

            // 2. 阻断警告卡片
            if !plan.reasons.is_empty() {
                let mut warn = v_flex()
                    .w_full()
                    .flex_shrink_0()
                    .rounded_md()
                    .border_1()
                    .border_color(t.danger.opacity(0.35))
                    .bg(t.danger.opacity(0.08))
                    .p_3()
                    .gap_1p5();
                for msg in &plan.reasons {
                    warn = warn.child(
                        h_flex()
                            .w_full()
                            .items_start()
                            .gap_2()
                            .child(
                                shell::icon("triangle-alert")
                                    .size(px(14.))
                                    .mt(px(2.))
                                    .flex_shrink_0()
                                    .text_color(t.danger),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .text_xs()
                                    .line_height(px(18.))
                                    .text_color(t.danger)
                                    .whitespace_normal()
                                    .child(msg.clone()),
                            ),
                    );
                }
                data = data.child(warn);
            }

            // 3. 影响说明条
            let mut info_box = v_flex()
                .w_full()
                .min_w_0()
                .overflow_hidden()
                .flex_shrink_0()
                .rounded_md()
                .border_1()
                .border_color(t.border.opacity(0.75))
                .bg(t.muted.opacity(0.16))
                .px_3()
                .py_2()
                .gap_1()
                .child(
                    h_flex()
                        .w_full()
                        .items_start()
                        .gap_2()
                        .child(
                            shell::icon("info")
                                .size(px(13.))
                                .mt(px(2.))
                                .flex_shrink_0()
                                .text_color(t.muted_foreground),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .text_xs()
                                .line_height(px(17.))
                                .text_color(t.foreground)
                                .whitespace_normal()
                                .child(plan.intent.action.effect()),
                        ),
                );
            for line in &readable_details {
                info_box = info_box.child(
                    div()
                        .w_full()
                        .min_w_0()
                        .pl(px(21.))
                        .text_xs()
                        .line_height(px(17.))
                        .text_color(t.muted_foreground)
                        .whitespace_normal()
                        .child(line.clone()),
                );
            }
            data = data.child(info_box);

            // 4. IDEA 风格文件变更列表
            if show_file_list && !file_rows.is_empty() {
                let mut list = v_flex().w_full();
                for (i, file) in file_rows.iter().enumerate() {
                    let name_color = match file.code {
                        'A' | '?' => t.success,
                        'D' => t.danger,
                        'M' => t.link,
                        'R' | 'C' => t.info,
                        _ => t.foreground,
                    };
                    let tone = match file.code {
                        'A' | '?' => shell::Tone::Success,
                        'D' => shell::Tone::Danger,
                        'M' => shell::Tone::Primary,
                        'R' | 'C' => shell::Tone::Warning,
                        _ => shell::Tone::Neutral,
                    };
                    let fname = file
                        .path
                        .file_name()
                        .map(|s| s.to_string_lossy().into_owned())
                        .unwrap_or_else(|| file.path.display().to_string());
                    let display_name = match &file.previous {
                        Some(prev) => {
                            let old_name = prev
                                .file_name()
                                .map(|s| s.to_string_lossy().into_owned())
                                .unwrap_or_else(|| prev.display().to_string());
                            format!("{old_name} → {fname}")
                        }
                        None => fname,
                    };
                    let dir_label = file
                        .path
                        .parent()
                        .filter(|p| !p.as_os_str().is_empty())
                        .map(|p| p.display().to_string())
                        .unwrap_or_default();
                    let has_dir = !dir_label.is_empty();
                    let row = h_flex()
                        .id(("impact-f", i))
                        .w_full()
                        .h(px(28.))
                        .px_2p5()
                        .gap_2()
                        .items_center()
                        .when(i > 0, |r| {
                            r.border_t_1().border_color(t.border.opacity(0.45))
                        })
                        .hover(|s| s.bg(t.list_hover))
                        .child(
                            shell::icon(shell::file_icon(&file.path))
                                .size(px(14.))
                                .flex_shrink_0(),
                        )
                        .child(
                            div()
                                .flex_shrink_0()
                                .max_w(px(260.))
                                .truncate()
                                .text_xs()
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(name_color)
                                .child(display_name),
                        )
                        .when(has_dir, |r| {
                            r.child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .text_xs()
                                    .text_color(t.muted_foreground)
                                    .child(dir_label),
                            )
                        })
                        .when(!has_dir, |r| r.child(div().flex_1()))
                        .child(div().flex_shrink_0().child(shell::badge(
                            file.code.to_string(),
                            tone,
                            cx,
                        )));
                    list = list.child(row);
                }
                data = data.child(
                    v_flex()
                        .w_full()
                        .flex_shrink_0()
                        .gap_1p5()
                        .child(
                            div()
                                .px_0p5()
                                .text_xs()
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(t.muted_foreground)
                                .child(list_title.clone()),
                        )
                        .child(
                            div()
                                .id(if is_dirty_wt_remove {
                                    "impact-wt-dirty"
                                } else {
                                    "impact-file-list"
                                })
                                .w_full()
                                .max_h(px(if is_dirty_wt_remove { 220. } else { 210. }))
                                .overflow_y_scroll()
                                .rounded_md()
                                .border_1()
                                .border_color(t.border)
                                .bg(shell::elevated_bg(cx))
                                .child(list),
                        ),
                );
            }

            // 5. 默认折叠的技术核对与审计指纹区
            let show_tech_btn = show_tech.clone();
            let mut tech_card = v_flex()
                .w_full()
                .min_w_0()
                .flex_shrink_0()
                .rounded_md()
                .border_1()
                .border_color(t.border.opacity(0.7))
                .overflow_hidden()
                .child(
                    h_flex()
                        .id("impact-tech-toggle")
                        .w_full()
                        .h(px(30.))
                        .px_3()
                        .gap_1p5()
                        .items_center()
                        .bg(t.muted.opacity(0.2))
                        .cursor_pointer()
                        .hover(|s| s.bg(t.muted.opacity(0.35)))
                        .on_click(move |_, w, cx| {
                            show_tech_btn.update(cx, |open, cx| {
                                *open = !*open;
                                cx.notify();
                            });
                            w.refresh();
                        })
                        .child(
                            shell::icon(if expanded {
                                "chevron-down"
                            } else {
                                "chevron-right"
                            })
                            .size(px(12.))
                            .text_color(t.muted_foreground),
                        )
                        .child(
                            div()
                                .text_xs()
                                .text_color(t.muted_foreground)
                                .child("技术核对与审计指纹"),
                        ),
                );
            if expanded {
                let mut body = v_flex()
                    .w_full()
                    .p_2()
                    .gap_1()
                    .border_t_1()
                    .border_color(t.border.opacity(0.6))
                    .bg(shell::elevated_bg(cx));
                for line in &tech_lines {
                    body = body.child(
                        div()
                            .px_2()
                            .text_xs()
                            .font_family(t.mono_font_family.clone())
                            .text_color(t.muted_foreground)
                            .whitespace_normal()
                            .child(line.clone()),
                    );
                }
                body = body
                    .child(shell::field(3, "快照摘要", plan.before.0.clone(), cx))
                    .child(shell::field(4, "生效配置", plan.config.0.clone(), cx))
                    .child(shell::field(5, "预览摘要", plan.digest.0.clone(), cx));
                tech_card = tech_card.child(body);
            }
            data = data.child(tech_card);

            dialog
                .title(format!("{} · 核对影响", plan.intent.action.label()))
                .w(px(640.))
                .child(
                    div()
                        .id("git-impact")
                        .w_full()
                        .max_h(px(460.))
                        .overflow_y_scroll()
                        .child(data),
                )
                .child(
                    div()
                        .pt_2()
                        .text_xs()
                        .text_color(t.muted_foreground)
                        .child("批准仅本次有效，五分钟内复核现场。冲突或远端状态不明时保留原状。"),
                )
                .footer(
                    DialogFooter::new()
                        .child(
                            Button::new("git-back")
                                .small()
                                .label("取消")
                                .on_click(|_, w, cx| w.close_dialog(cx)),
                        )
                        .when(
                            plan.intent.action == GitAction::Pull && !plan.reasons.is_empty(),
                            |f| {
                                let owner_go = owner.clone();
                                f.child(
                                    Button::new("git-pull-goto-changes")
                                        .small()
                                        .outline()
                                        .label("前往工作区变更")
                                        .on_click(move |_, w, cx| {
                                            w.close_dialog(cx);
                                            let _ = owner_go.update(cx, |v, cx| {
                                                v.switch_git_mode(GitMode::Changes, w, cx);
                                            });
                                        }),
                                )
                            },
                        )
                        .when(plan.reasons.is_empty(), |f| {
                            let btn = Button::new("git-approved").small();
                            let btn = if is_dirty_wt_remove {
                                btn.danger().label("丢弃变更并强制移除")
                            } else if is_drop_commit {
                                btn.danger().label("本人确认删除提交")
                            } else {
                                btn.primary()
                                    .label(format!("本人确认{}", plan.intent.action.label()))
                            };
                            f.child(btn.on_click(move |_, w, cx| {
                                w.close_dialog(cx);
                                let _ = owner.update(cx, |v, cx| {
                                    v.run_action(action.clone(), w, cx)
                                });
                            }))
                        }),
                )
        });
    }

    /// 仅因本地存在未提交变更阻断拉取时，直接提供「前往未提交窗口核对」与「丢弃全部变更并拉取」选项。
    fn open_dirty_pull_dialog(&self, action: ActionPlan, w: &mut Window, cx: &mut Context<Self>) {
        use gitspace_application::policy::{PolicyStore, Source};
        let Some(p) = &self.git else { return };
        let plan = action.preview();
        let remote = plan.intent.parameter.clone();
        let changes = p.snapshot.status.changes.clone();
        let full_repo_title = p.title_with_root(self.workspace_root_path());
        let repo_name_only = match self.workspace_root_path() {
            Some(root) => super::format_repo_display(root, &p.snapshot.checkout.relative_path),
            None => p.snapshot.checkout.relative_path.display().to_string(),
        };
        let branch_label = head(&p.snapshot.head);
        let staged_n = changes.iter().filter(|c| c.side == Side::Index).count();
        let unstaged_n = changes.iter().filter(|c| c.side == Side::Working).count();
        let untracked_n = changes.iter().filter(|c| c.side == Side::New).count();

        let discard_block_reason: Option<String> = (|| {
            let db = self.workspace_db().ok()?;
            let ws_key = p.query.checkout.repo.workspace;
            if db.manual(ws_key).unwrap_or(false) {
                return Some("当前工作区处于人工验收保护期，已禁止自动丢弃变更".into());
            }
            let profile = self.session.profile.as_ref()?;
            let primary_name = profile
                .repositories
                .iter()
                .find(|r| r.repo == p.query.checkout.repo)
                .and_then(|r| r.relative_path.to_str())?;
            let inputs = db.inputs(ws_key, Source::Active).ok()?;
            inputs
                .active
                .allows_git_action(primary_name, GitAction::DiscardFile)
                .err()
                .map(|e| format!("策略不允许丢弃变更：{e}"))
        })();

        let all_branches_state = cx.new(|_| self.ui_state.git_pull_all_branches);
        let owner = cx.weak_entity();
        w.open_dialog(cx, move |dialog, _, cx| {
            let t = cx.theme();
            let owner_go = owner.clone();
            let owner_discard = owner.clone();
            let owner_scope_cur = owner.clone();
            let owner_scope_all = owner.clone();
            let st_cur = all_branches_state.clone();
            let st_all = all_branches_state.clone();
            let all_on = *all_branches_state.read(cx);
            let remote_for_pull = remote.clone();
            let tip_full_title = full_repo_title.clone();
            let block_tip = discard_block_reason.clone();
            let summary = h_flex()
                .w_full()
                .min_w_0()
                .items_center()
                .gap_2()
                .rounded_md()
                .border_1()
                .border_color(t.border)
                .bg(t.muted.opacity(0.22))
                .px_3()
                .py_2()
                .child(
                    div()
                        .id("dirty-pull-repo")
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_sm()
                        .font_weight(FontWeight::SEMIBOLD)
                        .tooltip(move |w, cx| Tooltip::new(tip_full_title.clone()).build(w, cx))
                        .child(repo_name_only.clone()),
                )
                .child(shell::badge(branch_label.clone(), shell::Tone::Primary, cx))
                .child(shell::badge(
                    format!("远程 {remote}"),
                    shell::Tone::Neutral,
                    cx,
                ));

            let mut list = v_flex().w_full();
            for (i, file) in changes.iter().enumerate() {
                let (badge_color, name_color, _) = git_change_style(file.code, cx);
                let side_label = match file.side {
                    Side::Index => "已暂存",
                    Side::Working => "未暂存",
                    Side::New => "未跟踪",
                    Side::Conflict => "冲突",
                    Side::Commit { .. } => "已提交",
                };
                let fname = file
                    .path
                    .file_name()
                    .map(|s| s.to_string_lossy().into_owned())
                    .unwrap_or_else(|| file.path.display().to_string());
                let dir_label = file
                    .path
                    .parent()
                    .filter(|dir| !dir.as_os_str().is_empty())
                    .map(|dir| dir.display().to_string())
                    .unwrap_or_default();
                let has_dir = !dir_label.is_empty();
                list = list.child(
                    h_flex()
                        .id(("dirty-pull-f", i))
                        .w_full()
                        .h(px(28.))
                        .px_2p5()
                        .gap_2()
                        .items_center()
                        .when(i > 0, |r| {
                            r.border_t_1().border_color(t.border.opacity(0.45))
                        })
                        .hover(|s| s.bg(t.list_hover))
                        .child(
                            shell::icon(shell::file_icon(&file.path))
                                .size(px(14.))
                                .flex_shrink_0(),
                        )
                        .child(
                            div()
                                .flex_shrink_0()
                                .max_w(px(240.))
                                .truncate()
                                .text_xs()
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(name_color)
                                .child(fname),
                        )
                        .when(has_dir, |r| {
                            r.child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .text_xs()
                                    .text_color(t.muted_foreground)
                                    .child(dir_label),
                            )
                        })
                        .when(!has_dir, |r| r.child(div().flex_1()))
                        .child(
                            div()
                                .flex_shrink_0()
                                .text_xs()
                                .text_color(t.muted_foreground)
                                .child(side_label),
                        )
                        .child(
                            div()
                                .flex_shrink_0()
                                .px_1p5()
                                .rounded(px(4.))
                                .bg(badge_color.opacity(0.14))
                                .text_color(badge_color)
                                .text_xs()
                                .font_weight(FontWeight::MEDIUM)
                                .child(file.code.to_string()),
                        ),
                );
            }

            let mut discard_btn = Button::new("dirty-pull-discard")
                .small()
                .danger()
                .label("丢弃全部变更并拉取")
                .disabled(discard_block_reason.is_some());
            if let Some(reason) = block_tip {
                discard_btn = discard_btn.tooltip(reason);
            } else {
                discard_btn = discard_btn.on_click(move |_, w, cx| {
                    w.close_dialog(cx);
                    let remote = remote_for_pull.clone();
                    let _ = owner_discard.update(cx, |v, cx| {
                        v.discard_all_and_pull(remote, w, cx);
                    });
                });
            }

            dialog
                .title("工作区存在未提交变更，请选择处理方式")
                .width(px(620.))
                .child(
                    v_flex()
                        .w_full()
                        .min_w_0()
                        .gap_3()
                        .child(summary)
                        .child(
                            h_flex()
                                .w_full()
                                .px_3()
                                .py_2()
                                .gap_2()
                                .items_center()
                                .justify_between()
                                .rounded_md()
                                .border_1()
                                .border_color(t.border)
                                .bg(t.muted.opacity(0.18))
                                .child(
                                    div()
                                        .text_xs()
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(t.foreground)
                                        .child("同步分支范围"),
                                )
                                .child(
                                    shell::segmented_wrap(cx)
                                        .child(
                                            shell::segmented_item("dirty-pull-scope-current", !all_on, cx)
                                                .child("仅检出分支")
                                                .on_click(move |_, w, cx| {
                                                    st_cur.update(cx, |v, cx| {
                                                        *v = false;
                                                        cx.notify();
                                                    });
                                                    let _ = owner_scope_cur.update(cx, |v, cx| {
                                                        v.ui_state.git_pull_all_branches = false;
                                                        v.persist_ui_state(cx);
                                                    });
                                                    w.refresh();
                                                }),
                                        )
                                        .child(
                                            shell::segmented_item("dirty-pull-scope-all", all_on, cx)
                                                .child("全部远端分支")
                                                .on_click(move |_, w, cx| {
                                                    st_all.update(cx, |v, cx| {
                                                        *v = true;
                                                        cx.notify();
                                                    });
                                                    let _ = owner_scope_all.update(cx, |v, cx| {
                                                        v.ui_state.git_pull_all_branches = true;
                                                        v.persist_ui_state(cx);
                                                    });
                                                    w.refresh();
                                                }),
                                        ),
                                ),
                        )
                        .child(shell::dialog_notice(
                            "triangle-alert",
                            format!(
                                "当前有 {} 项未提交变更（已暂存 {staged_n} · 未暂存 {unstaged_n} · 未跟踪 {untracked_n}）。选择「丢弃全部变更并拉取」会永久清空这些变更并严格保留 .gitignore 忽略目录与文件。",
                                changes.len()
                            ),
                            shell::Tone::Warning,
                            cx,
                        ))
                        .child(
                            div()
                                .id("dirty-pull-list")
                                .w_full()
                                .max_h(px(240.))
                                .overflow_y_scroll()
                                .rounded_md()
                                .border_1()
                                .border_color(t.border)
                                .bg(shell::elevated_bg(cx))
                                .child(list),
                        )
                        .when_some(discard_block_reason.clone(), |v, reason| {
                            v.child(shell::dialog_notice(
                                "shield-alert",
                                reason,
                                shell::Tone::Danger,
                                cx,
                            ))
                        }),
                )
                .footer(
                    DialogFooter::new()
                        .child(
                            Button::new("dirty-pull-cancel")
                                .small()
                                .label("取消")
                                .on_click(|_, w, cx| w.close_dialog(cx)),
                        )
                        .child(
                            Button::new("dirty-pull-goto-changes")
                                .small()
                                .outline()
                                .label("前往未提交窗口核对")
                                .on_click(move |_, w, cx| {
                                    w.close_dialog(cx);
                                    let _ = owner_go.update(cx, |v, cx| {
                                        v.switch_git_mode(GitMode::Changes, w, cx);
                                    });
                                }),
                        )
                        .child(discard_btn),
                )
        });
    }

    /// 作者筛选值取自后台预计算的统计表，清除后仍保留搜索串和分支范围。
    fn author_filter(&self, p: &GitPage, cx: &Context<Self>) -> impl IntoElement + use<> {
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
    fn middle(&self, p: &GitPage, room: Pixels, cx: &Context<Self>) -> Div {
        let busy = self.busy();
        let mut bar = shell::toolbar(cx).px_2().gap_1().flex_shrink_0();
        bar = bar.child(shell::title(if p.mode == GitMode::Files {
            format!("仓库文件 · {}", p.repo_files_filtered.len())
        } else {
            format!("提交历史 · {}", p.visible.len())
        }));
        if !p.query.anchors.is_empty() || !p.query.excluded_ref_names.is_empty() {
            let mut reset_q = p.query.clone();
            reset_q.anchors.clear();
            reset_q.pending_anchor_names.clear();
            reset_q.excluded_ref_names.clear();
            reset_q.limit = 200;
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
        if p.mode == GitMode::Files {
            return center.child(self.repo_files_list(p, cx));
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
                                    p.detail.files.clear();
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
                .px_2()
                .gap_1()
                .flex_shrink_0()
                .items_center()
                .border_b_1()
                .border_color(cx.theme().border.opacity(0.7))
                .bg(cx.theme().muted.opacity(0.24))
                .text_size(px(11.))
                .font_weight(FontWeight::MEDIUM)
                .text_color(cx.theme().muted_foreground)
                .child(div().flex_1().min_w_0().child("提交"))
                .when(col_author && room >= px(455.), |bar| {
                    bar.child(make_col_grip("col-grip-author", 0, author_w_u, cx))
                        .child(div().w(px(author_w_u as f32)).flex_shrink_0().child("作者"))
                })
                .when(col_date && room >= px(560.), |bar| {
                    bar.child(make_col_grip("col-grip-date", 1, date_w_u, cx))
                        .child(div().w(px(date_w_u as f32)).flex_shrink_0().child("日期"))
                })
                .when(col_sha, |bar| {
                    bar.child(make_col_grip("col-grip-sha", 2, sha_w_u, cx))
                        .child(
                            div()
                                .w(px(sha_w_u as f32))
                                .flex_shrink_0()
                                .text_right()
                                .child("提交号"),
                        )
                })
                .child(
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
                                            v.ui_state.git_show_date = !v.ui_state.git_show_date;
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
        );
        center = center.child(self.history_list(p, room, cx));
        let loading_more = self.is_loading(Lane::GitPageMore);
        if p.snapshot.has_more || loading_more || p.page_error.is_some() {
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
                footer.child(
                    Button::new("more")
                        .small()
                        .ghost()
                        .disabled(limit)
                        .label(if limit {
                            "已达一万条，请选择引用".into()
                        } else {
                            format!("再载入 {} 条", self.ui_state.git_page_size.clamp(50, 1000))
                        })
                        .on_click(cx.listener(|v, _, w, cx| v.load_more_commits(w, cx))),
                )
            };
            center = center.child(footer);
        }
        center
    }

    /// 次级仓库页签条：支持同需求工作树自动归组（可折叠彩色边框组容器），与顶部应用级工作区标签明确区分视觉层级。
    fn git_tabs(&self, p: &GitPage, cx: &Context<Self>) -> impl IntoElement + use<> {
        let dark = cx.theme().is_dark();
        let items = plan_tab_strip(&p.tabs, |co| self.checkout_req_group(p, co));
        let mut row = h_flex()
            .id("git-tabs")
            .w_full()
            .h(px(34.))
            .px_1p5()
            .flex_shrink_0()
            .items_center()
            .gap(px(4.))
            .bg(cx.theme().muted.opacity(0.32))
            .border_b_1()
            .border_color(cx.theme().border)
            .overflow_x_scroll();

        for (item_idx, item) in items.into_iter().enumerate() {
            match item {
                TabStripItem::Group {
                    req_id,
                    title,
                    members,
                } => {
                    let color = git_tab_group_color(&req_id, cx);
                    let collapsed = p.collapsed_tab_groups.contains(&req_id);
                    let contains_active = members
                        .iter()
                        .any(|&idx| p.tabs.get(idx) == Some(&p.query.checkout));
                    let has_inactive_member = members
                        .iter()
                        .any(|&idx| p.tabs.get(idx) != Some(&p.query.checkout));
                    let group_label = short_req_group_label(&req_id, &title);
                    let member_count = members.len();
                    let header_tip = if title.trim().is_empty() {
                        format!(
                            "{req_id}\n包含 {member_count} 个工作树页签 · 点击折叠/展开 · 右键管理"
                        )
                    } else {
                        format!(
                            "{req_id} · {title}\n包含 {member_count} 个工作树页签 · 点击折叠/展开 · 右键管理"
                        )
                    };
                    let req_toggle = req_id.clone();
                    let req_menu_toggle = req_id.clone();
                    let req_menu_open = req_id.clone();
                    let req_menu_close = req_id.clone();
                    let owner_menu = cx.weak_entity();
                    let header = h_flex()
                        .id(("git-tab-grp", item_idx))
                        .h_full()
                        .px(px(7.))
                        .gap(px(4.))
                        .flex_shrink_0()
                        .items_center()
                        .cursor_pointer()
                        .bg(color.opacity(if dark { 0.22 } else { 0.14 }))
                        .hover(|s| s.bg(color.opacity(if dark { 0.30 } else { 0.20 })))
                        .when(!collapsed, |h| {
                            h.border_r_1()
                                .border_color(color.opacity(if dark { 0.38 } else { 0.26 }))
                        })
                        .child(
                            shell::icon(if collapsed {
                                "chevron-right"
                            } else {
                                "chevron-down"
                            })
                            .size(px(11.))
                            .flex_shrink_0()
                            .text_color(color),
                        )
                        .when(collapsed && contains_active, |h| {
                            h.child(div().size(px(6.)).flex_shrink_0().rounded_full().bg(color))
                        })
                        .child(
                            div()
                                .max_w(px(124.))
                                .truncate()
                                .text_size(px(11.))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(color)
                                .child(group_label),
                        )
                        .child(
                            div()
                                .flex_shrink_0()
                                .px(px(4.))
                                .h(px(15.))
                                .line_height(px(15.))
                                .rounded_full()
                                .bg(color.opacity(if dark { 0.26 } else { 0.18 }))
                                .text_size(px(10.))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(color)
                                .child(member_count.to_string()),
                        )
                        .tooltip(move |w, cx| Tooltip::new(header_tip.clone()).build(w, cx))
                        .on_click(cx.listener(move |v, _, _, cx| {
                            v.toggle_git_tab_group(&req_toggle, cx);
                        }))
                        .context_menu(move |mut menu, _, _| {
                            let o1 = owner_menu.clone();
                            let t1 = req_menu_toggle.clone();
                            let o2 = owner_menu.clone();
                            let t2 = req_menu_open.clone();
                            let o3 = owner_menu.clone();
                            let t3 = req_menu_close.clone();
                            menu = menu
                                .item(
                                    PopupMenuItem::new(if collapsed {
                                        "展开页签组"
                                    } else {
                                        "折叠页签组"
                                    })
                                    .icon(shell::menu_icon(if collapsed {
                                        "chevron-down"
                                    } else {
                                        "chevron-right"
                                    }))
                                    .on_click(move |_, _, cx| {
                                        let _ = o1.update(cx, |v, cx| {
                                            v.toggle_git_tab_group(&t1, cx);
                                        });
                                    }),
                                )
                                .item(
                                    PopupMenuItem::new("查看需求详情")
                                        .icon(shell::menu_icon("book-open"))
                                        .on_click(move |_, w, cx| {
                                            let _ = o2.update(cx, |v, cx| {
                                                v.jump_to_work(
                                                    WorkJump {
                                                        req_id: Some(t2.clone()),
                                                        repo: None,
                                                        kind: WorkJumpKind::View,
                                                    },
                                                    w,
                                                    cx,
                                                );
                                            });
                                        }),
                                );
                            if has_inactive_member {
                                menu = menu.separator().item(
                                    PopupMenuItem::new(if contains_active {
                                        "关闭组内其他页签"
                                    } else {
                                        "关闭整组页签"
                                    })
                                    .icon(shell::menu_icon("x"))
                                    .on_click(move |_, _, cx| {
                                        let _ = o3.update(cx, |v, cx| {
                                            v.close_git_tab_group(&t3, cx);
                                        });
                                    }),
                                );
                            }
                            menu
                        });

                    let mut frame = h_flex()
                        .h(px(26.))
                        .flex_shrink_0()
                        .items_center()
                        .rounded(px(7.))
                        .border_1()
                        .border_color(color.opacity(if dark { 0.42 } else { 0.30 }))
                        .bg(color.opacity(if dark { 0.12 } else { 0.07 }))
                        .overflow_hidden()
                        .child(header);

                    if !collapsed {
                        let mut members_row = h_flex()
                            .h_full()
                            .px(px(2.))
                            .gap(px(2.))
                            .items_center()
                            .flex_shrink_0();
                        for &i in &members {
                            let Some(co) = p.tabs.get(i) else { continue };
                            let active = co == &p.query.checkout;
                            let path = self.repo_full_display(co.relative_path.as_path());
                            let label = self.repo_short_name(co.relative_path.as_path());
                            let tip = if title.trim().is_empty() {
                                format!("{req_id}\n{path}")
                            } else {
                                format!("{req_id} · {title}\n{path}")
                            };
                            let query = p
                                .inactive
                                .iter()
                                .find(|t| &t.query.checkout == co)
                                .map(|t| t.query.clone());
                            let closed = co.clone();
                            let closed_mid = co.clone();
                            members_row = members_row.child(
                                h_flex()
                                    .id(("checkout-tab", i))
                                    .relative()
                                    .h(px(22.))
                                    .px(px(7.))
                                    .gap_1()
                                    .rounded(px(5.))
                                    .text_size(px(12.))
                                    .flex_shrink_0()
                                    .items_center()
                                    .when(active, |e| {
                                        e.bg(cx.theme().background)
                                            .border_1()
                                            .border_color(color.opacity(0.45))
                                            .text_color(cx.theme().foreground)
                                            .font_weight(FontWeight::MEDIUM)
                                            .child(
                                                div()
                                                    .absolute()
                                                    .bottom_0()
                                                    .left(px(6.))
                                                    .right(px(6.))
                                                    .h(px(2.))
                                                    .rounded_t(px(2.))
                                                    .bg(color)
                                                    .with_animation(
                                                        ("git-tab-bar", i),
                                                        Animation::new(Duration::from_millis(150))
                                                            .with_easing(ease_out_cubic),
                                                        |bar, t| bar.opacity(t),
                                                    ),
                                            )
                                    })
                                    .when(!active, |e| {
                                        e.text_color(cx.theme().muted_foreground)
                                            .hover(|s| s.bg(color.opacity(0.14)))
                                    })
                                    .child(
                                        shell::icon("panels-top-left")
                                            .size(px(12.))
                                            .text_color(if active {
                                                color
                                            } else {
                                                color.opacity(0.75)
                                            }),
                                    )
                                    .child(div().max_w(px(184.)).truncate().child(label))
                                    .when(self.running_bg_for_checkout(co).is_some(), |e| {
                                        e.child(shell::pulse_dot(
                                            ("git-tab-live", i),
                                            cx.theme().success,
                                        ))
                                    })
                                    .when(self.is_ai_generating_for(co), |e| {
                                        e.child(
                                            gpui_kit::component::spinner::Spinner::new().xsmall(),
                                        )
                                    })
                                    .when(
                                        !self.is_ai_generating_for(co)
                                            && self.has_ready_ai_commit_for(co),
                                        |e| {
                                            e.child(
                                                div()
                                                    .size(px(6.))
                                                    .flex_shrink_0()
                                                    .rounded_full()
                                                    .bg(cx.theme().primary),
                                            )
                                        },
                                    )
                                    .tooltip(move |w, cx| Tooltip::new(tip.clone()).build(w, cx))
                                    .when_some(query, |e, query| {
                                        e.cursor_pointer()
                                            .on_mouse_down(
                                                MouseButton::Middle,
                                                cx.listener(move |v, _, _, cx| {
                                                    cx.stop_propagation();
                                                    v.close_git_tab(&closed_mid, cx);
                                                }),
                                            )
                                            .on_click(cx.listener(move |v, _, w, cx| {
                                                v.switch_git_tab(query.clone(), w, cx)
                                            }))
                                            .child(
                                                Button::new(("close-tab", i))
                                                    .ghost()
                                                    .xsmall()
                                                    .icon(shell::icon("x").size(px(11.)))
                                                    .tooltip("关闭后台工作树页签")
                                                    .on_click(cx.listener(move |v, _, _, cx| {
                                                        cx.stop_propagation();
                                                        v.close_git_tab(&closed, cx)
                                                    })),
                                            )
                                    }),
                            );
                        }
                        frame = frame.child(members_row);
                    }
                    row = row.child(frame);
                }
                TabStripItem::Standalone(i) => {
                    let Some(co) = p.tabs.get(i) else { continue };
                    let active = co == &p.query.checkout;
                    let path = self.repo_full_display(co.relative_path.as_path());
                    let label = self.repo_short_name(co.relative_path.as_path());
                    let tip = match self.checkout_req_group(p, co) {
                        Some((req_id, title)) if !title.trim().is_empty() => {
                            format!("{req_id} · {title}\n{path}")
                        }
                        Some((req_id, _)) => format!("{req_id}\n{path}"),
                        None => path,
                    };
                    let query = p
                        .inactive
                        .iter()
                        .find(|t| &t.query.checkout == co)
                        .map(|t| t.query.clone());
                    let closed = co.clone();
                    let closed_mid = co.clone();
                    row = row.child(
                        h_flex()
                            .id(("checkout-tab", i))
                            .relative()
                            .h(px(26.))
                            .px_2()
                            .gap_1()
                            .rounded(px(6.))
                            .text_size(px(12.))
                            .flex_shrink_0()
                            .items_center()
                            .when(active, |e| {
                                e.bg(cx.theme().background)
                                    .border_1()
                                    .border_color(cx.theme().border.opacity(0.85))
                                    .text_color(cx.theme().foreground)
                                    .font_weight(FontWeight::MEDIUM)
                                    .child(
                                        div()
                                            .absolute()
                                            .bottom_0()
                                            .left(px(6.))
                                            .right(px(6.))
                                            .h(px(2.))
                                            .rounded_t(px(2.))
                                            .bg(cx.theme().primary)
                                            .with_animation(
                                                ("git-tab-bar", i),
                                                Animation::new(Duration::from_millis(150))
                                                    .with_easing(ease_out_cubic),
                                                |bar, t| bar.opacity(t),
                                            ),
                                    )
                            })
                            .when(!active, |e| {
                                e.text_color(cx.theme().muted_foreground)
                                    .hover(|s| s.bg(cx.theme().list_hover))
                            })
                            .child(
                                shell::icon(if co.git_dir == co.repo.common.path {
                                    "folder-git-2"
                                } else {
                                    "panels-top-left"
                                })
                                .size(px(13.)),
                            )
                            .child(div().max_w(px(206.)).truncate().child(label))
                            .when(self.running_bg_for_checkout(co).is_some(), |e| {
                                e.child(shell::pulse_dot(("git-tab-live", i), cx.theme().success))
                            })
                            .when(self.is_ai_generating_for(co), |e| {
                                e.child(gpui_kit::component::spinner::Spinner::new().xsmall())
                            })
                            .when(
                                !self.is_ai_generating_for(co) && self.has_ready_ai_commit_for(co),
                                |e| {
                                    e.child(
                                        div()
                                            .size(px(6.))
                                            .flex_shrink_0()
                                            .rounded_full()
                                            .bg(cx.theme().primary),
                                    )
                                },
                            )
                            .when(co.git_dir != co.repo.common.path, |e| {
                                e.child(
                                    div()
                                        .px(px(4.))
                                        .h(px(15.))
                                        .line_height(px(15.))
                                        .rounded(px(4.))
                                        .bg(cx.theme().link.opacity(0.14))
                                        .text_size(px(10.))
                                        .text_color(cx.theme().link)
                                        .child("树"),
                                )
                            })
                            .tooltip(move |w, cx| Tooltip::new(tip.clone()).build(w, cx))
                            .when_some(query, |e, query| {
                                e.cursor_pointer()
                                    .on_mouse_down(
                                        MouseButton::Middle,
                                        cx.listener(move |v, _, _, cx| {
                                            cx.stop_propagation();
                                            v.close_git_tab(&closed_mid, cx);
                                        }),
                                    )
                                    .on_click(cx.listener(move |v, _, w, cx| {
                                        v.switch_git_tab(query.clone(), w, cx)
                                    }))
                                    .child(
                                        Button::new(("close-tab", i))
                                            .ghost()
                                            .xsmall()
                                            .icon(shell::icon("x").size(px(11.)))
                                            .tooltip("关闭后台仓库页签")
                                            .on_click(cx.listener(move |v, _, _, cx| {
                                                cx.stop_propagation();
                                                v.close_git_tab(&closed, cx)
                                            })),
                                    )
                            }),
                    );
                }
            }
        }
        row.child(
            shell::tool("add-repo-tab", "plus", "打开其他仓库或受管工作树")
                .xsmall()
                .on_click(cx.listener(|v, _, w, cx| v.pick_checkout(w, cx))),
        )
    }

    /// 分隔条由 Kit 管理拖动、指针和约束，三个槽位保持稳定，面板收起时保留宽度。
    /// 工作区变更页快捷联动栏：左侧关联需求状态流转，右侧已配置仓库命令快捷入口。
    fn changes_quick_bar(&self, p: &GitPage, cx: &Context<Self>) -> Stateful<Div> {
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
                    .text_size(px(11.))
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

    pub(in crate::preview) fn git_body(
        &self,
        p: &GitPage,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let docked = self.docked(w);
        let refs = p.layout.show_refs(w, docked);
        let focus =
            docked && p.layout.focus_diff && (p.detail.row.is_some() || p.mode == GitMode::Files);
        let width = w.viewport_size().width - px(64.);
        let right = (width * 0.435).max(px(360.));
        let left = (width * 0.185).clamp(px(218.), px(304.));
        let refs_target_w = if refs && !focus { left.as_f32() } else { 0.0 };
        let refs_cur_w = shell::spring_f32("git-refs-w", refs_target_w, 240, 0.90, 0.5, w, cx);
        let room = if p.layout.bottom {
            width - px(refs_cur_w)
        } else {
            p.layout
                .panes
                .read(cx)
                .sizes()
                .first()
                .copied()
                .filter(|v| *v >= px(300.))
                .unwrap_or(width - px(refs_cur_w) - if docked { right } else { px(0.) })
        };
        let inner_group = if p.mode == GitMode::Changes {
            let right_pane = pane(cx).child(self.diff_panel(p, cx));
            h_resizable("git-changes-split")
                .with_state(&p.layout.changes_split)
                .child(
                    resizable_panel()
                        .visible(!focus)
                        .size(px(340.))
                        .flex_grow_0()
                        .size_range(px(260.)..px(540.))
                        .child(self.changes_panel(p, cx)),
                )
                .child(
                    resizable_panel()
                        .size_range(px(360.)..Pixels::MAX)
                        .child(right_pane),
                )
                .into_any_element()
        } else if p.layout.bottom {
            let vertical = v_resizable("git-bottom-split")
                .with_state(&p.layout.dock_split)
                .child(
                    resizable_panel()
                        .visible(!focus)
                        .size_range(px(160.)..Pixels::MAX)
                        .child(self.middle(p, room, cx)),
                )
                .child(
                    resizable_panel()
                        .visible(docked)
                        .size((w.viewport_size().height * 0.42).max(px(240.)))
                        .size_range(px(170.)..Pixels::MAX)
                        .child(self.git_details(p, cx)),
                );
            h_flex()
                .size_full()
                .min_h_0()
                .when(refs_cur_w > 1.0, |row| {
                    row.child(
                        div()
                            .w(px(refs_cur_w))
                            .h_full()
                            .flex_shrink_0()
                            .overflow_hidden()
                            .border_r_1()
                            .border_color(cx.theme().border)
                            .opacity((refs_cur_w / left.as_f32()).clamp(0.0, 1.0))
                            .child(div().w(left).h_full().child(self.reference_bar(p, w, cx))),
                    )
                })
                .child(div().flex_1().min_w_0().h_full().min_h_0().child(vertical))
                .into_any_element()
        } else {
            let main_split = h_resizable("git-columns")
                .with_state(&p.layout.panes)
                .child(
                    resizable_panel()
                        .visible(!focus)
                        .size_range(px(316.)..Pixels::MAX)
                        .child(self.middle(p, room, cx)),
                )
                .child(
                    resizable_panel()
                        .visible(docked)
                        .size(right)
                        .size_range(px(346.)..Pixels::MAX)
                        .child(self.git_details(p, cx)),
                );
            h_flex()
                .size_full()
                .min_h_0()
                .when(refs_cur_w > 1.0, |row| {
                    row.child(
                        div()
                            .w(px(refs_cur_w))
                            .h_full()
                            .flex_shrink_0()
                            .overflow_hidden()
                            .border_r_1()
                            .border_color(cx.theme().border)
                            .opacity((refs_cur_w / left.as_f32()).clamp(0.0, 1.0))
                            .child(div().w(left).h_full().child(self.reference_bar(p, w, cx))),
                    )
                })
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .h_full()
                        .min_h_0()
                        .child(main_split),
                )
                .into_any_element()
        };
        let group = shell::enter_fade(
            ("git-mode-stage", p.mode as usize),
            div().size_full().min_h_0().min_w_0().child(inner_group),
        );
        let main_panel = if p.term_open {
            let active_run = p
                .active_bg_run
                .and_then(|id| self.bg_run_by_id(id))
                .or_else(|| self.latest_bg_for_checkout(&p.snapshot.checkout));
            let active_run_id = active_run.map(|r| r.id);
            let active_term = active_run.map(|r| r.terminal.clone());
            let term_alive = active_run.is_some_and(|r| r.is_running());
            let term_is_shell = active_run.is_some_and(|r| r.is_shell);
            let term_running = active_run.is_some_and(|r| r.is_active_command());
            let term_cancelled = active_run.is_some_and(|r| r.is_cancelled(cx));
            let term_exit_code = active_run.and_then(|r| r.exit_code(cx));
            let term_elapsed_ms = active_run.map(|r| r.elapsed_ms(cx));
            let term_cmd_label = active_run
                .filter(|r| !r.is_shell && !r.display_cmd.trim().is_empty())
                .map(|r| r.display_cmd.clone());
            let cwd_full = active_run
                .map(|r| r.cwd.clone())
                .or_else(|| {
                    self.workspace_root_path()
                        .map(|r| r.join(&p.snapshot.checkout.relative_path))
                })
                .unwrap_or_else(|| p.snapshot.checkout.relative_path.clone());
            let cwd_full_str = cwd_full.display().to_string();
            let cwd_short_str = self
                .workspace_root_path()
                .and_then(|root| cwd_full.strip_prefix(root).ok())
                .map(|rel| {
                    let s = rel.display().to_string();
                    if s.is_empty() { ".".to_owned() } else { s }
                })
                .unwrap_or_else(|| cwd_full_str.clone());
            let term_status_badge = if term_running {
                let txt = term_elapsed_ms.map_or_else(
                    || "运行中".to_owned(),
                    |ms| format!("运行中 · {}", super::super::bg_jobs::format_bg_elapsed(ms)),
                );
                Some(shell::badge(txt, shell::Tone::Primary, cx))
            } else if term_is_shell && term_alive {
                Some(shell::badge("终端就绪", shell::Tone::Neutral, cx))
            } else if term_cancelled {
                Some(shell::badge("已中止", shell::Tone::Warning, cx))
            } else {
                term_exit_code.map(|code| {
                    let base = if code == 0 {
                        "退出 0".to_owned()
                    } else {
                        format!("退出 {code}")
                    };
                    let txt = term_elapsed_ms.map_or(base.clone(), |ms| {
                        format!("{base} · {}", super::super::bg_jobs::format_bg_elapsed(ms))
                    });
                    shell::badge(
                        txt,
                        if code == 0 {
                            shell::Tone::Success
                        } else {
                            shell::Tone::Danger
                        },
                        cx,
                    )
                })
            };

            // 当前检出的会话标签列表（若当前激活会话属于其他检出也一并展示）。
            let cur_co = &p.snapshot.checkout;
            let mut local_tabs: Vec<(u64, String, bool, bool, bool, Option<i32>)> = Vec::new();
            let mut other_sessions: Vec<(u64, bool, String, String, u64)> = Vec::new();
            for r in &self.bg_runs {
                let same_co = Self::same_checkout(&r.checkout, cur_co);
                let is_active_tab = active_run_id == Some(r.id);
                if same_co || is_active_tab {
                    local_tabs.push((
                        r.id,
                        r.title.clone(),
                        r.is_shell,
                        r.is_active_command(),
                        r.is_cancelled(cx),
                        r.exit_code(cx),
                    ));
                } else {
                    other_sessions.push((
                        r.id,
                        r.is_active_command(),
                        r.checkout_label.clone(),
                        r.title.clone(),
                        r.elapsed_ms(cx),
                    ));
                }
            }
            other_sessions.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| b.0.cmp(&a.0)));

            let term_body = if let Some(term_entity) = active_term.clone() {
                div()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .overflow_hidden()
                    .child(term_entity)
                    .into_any_element()
            } else {
                v_flex()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .items_center()
                    .justify_center()
                    .gap_2p5()
                    .bg(cx.theme().muted.opacity(0.14))
                    .child(
                        shell::icon("terminal")
                            .size(px(22.))
                            .text_color(cx.theme().muted_foreground.opacity(0.7)),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child("暂无活跃终端会话"),
                    )
                    .child(
                        Button::new("tm-start-shell")
                            .small()
                            .primary()
                            .icon(shell::icon("terminal").size(px(13.)))
                            .label("启动交互终端")
                            .on_click(cx.listener(|v, _, w, cx| {
                                v.ensure_active_terminal_shell(w, cx);
                            })),
                    )
                    .into_any_element()
            };

            let copy_term = active_term.clone();
            let expanded = p.term_expanded;
            let mut tab_strip = h_flex()
                .id("tm-tab-strip")
                .flex_1()
                .min_w_0()
                .h_full()
                .gap_1()
                .items_center()
                .overflow_x_scroll();
            if local_tabs.is_empty() {
                tab_strip = tab_strip.child(
                    h_flex()
                        .gap_1p5()
                        .px_1()
                        .items_center()
                        .child(
                            shell::icon("terminal")
                                .size(px(13.))
                                .text_color(cx.theme().muted_foreground),
                        )
                        .child(shell::title("单仓终端")),
                );
            } else {
                for (tid, t_title, t_is_shell, t_running, t_cancelled, t_exit) in local_tabs {
                    let is_act = active_run_id == Some(tid);
                    let dot_el: AnyElement = if t_running {
                        shell::pulse_dot(("tm-tab-dot", tid as usize), cx.theme().success)
                            .into_any_element()
                    } else if t_cancelled {
                        div()
                            .size(px(6.))
                            .flex_shrink_0()
                            .rounded_full()
                            .bg(cx.theme().warning)
                            .into_any_element()
                    } else if let Some(code) = t_exit {
                        div()
                            .size(px(6.))
                            .flex_shrink_0()
                            .rounded_full()
                            .bg(if code == 0 {
                                cx.theme().success
                            } else {
                                cx.theme().danger
                            })
                            .into_any_element()
                    } else if t_is_shell {
                        shell::icon("terminal")
                            .size(px(11.))
                            .flex_shrink_0()
                            .text_color(if is_act {
                                cx.theme().primary
                            } else {
                                cx.theme().muted_foreground
                            })
                            .into_any_element()
                    } else {
                        div()
                            .size(px(6.))
                            .flex_shrink_0()
                            .rounded_full()
                            .bg(cx.theme().muted_foreground.opacity(0.5))
                            .into_any_element()
                    };
                    let t_tab_border = cx.theme().border;
                    let t_tab_bg = cx.theme().background;
                    let t_tab_hover = cx.theme().list_hover;
                    let t_tab_fg = if is_act {
                        cx.theme().foreground
                    } else {
                        cx.theme().muted_foreground
                    };
                    tab_strip = tab_strip.child(
                        h_flex()
                            .id(("tm-tab", tid as usize))
                            .flex_shrink_0()
                            .h(px(24.))
                            .pl_2()
                            .pr_1()
                            .gap_1p5()
                            .items_center()
                            .rounded(px(6.))
                            .border_1()
                            .border_color(if is_act {
                                t_tab_border
                            } else {
                                transparent_black()
                            })
                            .when(is_act, |el| el.bg(t_tab_bg))
                            .when(!is_act, |el| el.hover(move |s| s.bg(t_tab_hover)))
                            .cursor_pointer()
                            .text_xs()
                            .text_color(t_tab_fg)
                            .when(is_act, |el| el.font_weight(FontWeight::MEDIUM))
                            .on_click(cx.listener(move |v, _, w, cx| {
                                v.focus_bg_run(tid, w, cx);
                            }))
                            .child(dot_el)
                            .child(div().max_w(px(140.)).truncate().child(t_title))
                            .child(
                                div()
                                    .id(("tm-tab-close", tid as usize))
                                    .size(px(16.))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .rounded(px(4.))
                                    .text_color(cx.theme().muted_foreground)
                                    .hover(|s| {
                                        s.bg(cx.theme().muted).text_color(cx.theme().foreground)
                                    })
                                    .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                        cx.stop_propagation();
                                    })
                                    .on_click(cx.listener(move |v, _, _, cx| {
                                        cx.stop_propagation();
                                        v.close_background_run(tid, cx);
                                    }))
                                    .child(shell::icon("x").size(px(10.))),
                            ),
                    );
                }
            }
            tab_strip = tab_strip.child(
                Button::new("tm-new")
                    .xsmall()
                    .ghost()
                    .icon(shell::icon("plus").size(px(12.)))
                    .tooltip("保持当前任务后台运行，新建交互式终端会话")
                    .on_click(cx.listener(|v, _, w, cx| {
                        let (Some(p), Some(prof)) = (&v.git, &v.session.profile) else {
                            return;
                        };
                        let checkout = p.snapshot.checkout.clone();
                        let cwd = prof.workspace.root.path.join(&checkout.relative_path);
                        let id = v.start_terminal_session(checkout, cwd, w, cx);
                        if let Some(p) = &mut v.git {
                            p.active_bg_run = Some(id);
                            p.term_open = true;
                        }
                        cx.notify();
                    })),
            );
            if !other_sessions.is_empty() {
                let owner_sess = cx.weak_entity();
                tab_strip = tab_strip.child(
                    Button::new("tm-sessions")
                        .xsmall()
                        .ghost()
                        .icon(shell::icon("chevron-down").size(px(11.)))
                        .label(format!("其他 {}", other_sessions.len()))
                        .tooltip("切换查看其他检出的后台会话或中止运行中任务")
                        .dropdown_menu(move |mut menu, _, _| {
                            for (id, running, co_label, title, ms) in &other_sessions {
                                let st = if *running {
                                    format!(
                                        "运行中 {}",
                                        super::super::bg_jobs::format_bg_elapsed(*ms)
                                    )
                                } else {
                                    "已结束".into()
                                };
                                let o_sw = owner_sess.clone();
                                let sw_id = *id;
                                menu = menu.item(
                                    PopupMenuItem::new(format!("[{st}] {co_label} · {title}"))
                                        .icon(shell::icon("terminal"))
                                        .on_click(move |_, w, cx| {
                                            let _ = o_sw.update(cx, |v, cx| {
                                                v.focus_bg_run(sw_id, w, cx);
                                            });
                                        }),
                                );
                                if *running {
                                    let o_st = owner_sess.clone();
                                    let st_id = *id;
                                    menu =
                                        menu.item(
                                            PopupMenuItem::new(format!(
                                                "    停止 · {co_label} / {title}"
                                            ))
                                            .icon(shell::icon("x"))
                                            .on_click(move |_, _, cx| {
                                                let _ = o_st.update(cx, |v, cx| {
                                                    v.stop_background_run(st_id, cx);
                                                });
                                            }),
                                        );
                                }
                            }
                            menu
                        }),
                );
            }

            let top_bar = h_flex()
                .h(px(34.))
                .flex_shrink_0()
                .px_2()
                .gap_1p5()
                .items_center()
                .border_t_1()
                .border_b_1()
                .border_color(cx.theme().border)
                .bg(cx.theme().muted.opacity(0.32))
                .child(tab_strip)
                .child(
                    h_flex()
                        .flex_shrink_0()
                        .gap_1()
                        .items_center()
                        .when_some(term_status_badge, |b, badge| b.child(badge))
                        .when(term_running, |b| b.child(Spinner::new().xsmall()))
                        .when(active_run_id.is_some(), |b| b.child(shell::divider_v(cx)))
                        .when(term_running, |b| {
                            b.child(
                                Button::new("tm-stop")
                                    .xsmall()
                                    .outline()
                                    .icon(shell::icon("x").size(px(11.)))
                                    .label("中止")
                                    .tooltip("向当前进程组发送中止信号")
                                    .on_click(cx.listener(|v, _, _, cx| v.stop_repo_terminal(cx))),
                            )
                        })
                        .when_some(active_run_id, |b, rid| {
                            b.child(
                                shell::tool(
                                    "tm-restart",
                                    "rotate-ccw",
                                    "中止当前会话并按原目录与命令重新启动",
                                )
                                .xsmall()
                                .on_click(cx.listener(
                                    move |v, _, w, cx| {
                                        v.restart_background_run(rid, w, cx);
                                    },
                                )),
                            )
                        })
                        .child(
                            shell::tool("tm-copy", "copy", "复制选区或当前终端屏幕内容")
                                .xsmall()
                                .on_click(cx.listener(move |v, _, _, cx| {
                                    if let Some(t) = &copy_term {
                                        let text = t.read(cx).copy_selection_or_screen();
                                        if !text.is_empty() {
                                            v.copy_with_receipt(text, "已复制终端内容", cx);
                                        }
                                    }
                                })),
                        )
                        .child(
                            shell::tool("tm-clear", "trash", "清空终端画面与回滚缓冲")
                                .xsmall()
                                .on_click(cx.listener(move |v, _, _, cx| {
                                    if let Some(id) = active_run_id {
                                        v.clear_bg_run_lines(id, cx);
                                    }
                                })),
                        )
                        .child(
                            shell::tool("tm-ext", "external-link", "在外部终端打开当前目录")
                                .xsmall()
                                .on_click(cx.listener(|v, _, _, cx| v.open_external_terminal(cx))),
                        )
                        .child(
                            shell::tool(
                                "tm-expand",
                                if expanded {
                                    "chevron-down"
                                } else {
                                    "chevron-up"
                                },
                                if expanded {
                                    "还原终端面板高度"
                                } else {
                                    "最大化终端面板"
                                },
                            )
                            .xsmall()
                            .on_click(cx.listener(|v, _, _, cx| {
                                if let Some(p) = &mut v.git {
                                    p.term_expanded = !p.term_expanded;
                                    cx.notify();
                                }
                            })),
                        )
                        .child(
                            shell::tool(
                                "tm-close",
                                "x",
                                "收起终端（运行中任务将在后台持续运行，可从底部状态栏随时找回）",
                            )
                            .xsmall()
                            .on_click(cx.listener(|v, _, _, cx| {
                                if let Some(p) = &mut v.git {
                                    p.term_open = false;
                                    p.term_expanded = false;
                                    cx.notify();
                                }
                            })),
                        ),
                );

            let cwd_copy_val = cwd_full_str.clone();
            let cwd_tip_val = cwd_full_str;
            let meta_bar = active_run.is_some().then(|| {
                h_flex()
                    .h(px(24.))
                    .flex_shrink_0()
                    .px_3()
                    .gap_2()
                    .items_center()
                    .border_b_1()
                    .border_color(cx.theme().border.opacity(0.5))
                    .bg(cx.theme().muted.opacity(0.16))
                    .child(
                        h_flex()
                            .id("tm-cwd-copy")
                            .min_w_0()
                            .flex_1()
                            .gap_1()
                            .items_center()
                            .cursor_pointer()
                            .text_size(px(11.))
                            .text_color(cx.theme().muted_foreground)
                            .hover(|s| s.text_color(cx.theme().foreground))
                            .tooltip(move |w, cx| {
                                Tooltip::new(format!("{cwd_tip_val}\n点击复制完整路径"))
                                    .build(w, cx)
                            })
                            .on_click(cx.listener(move |v, _, _, cx| {
                                v.copy_with_receipt(cwd_copy_val.clone(), "已复制终端工作目录", cx);
                            }))
                            .child(shell::icon("folder-open").size(px(11.)).flex_shrink_0())
                            .child(
                                div()
                                    .font_family(cx.theme().mono_font_family.clone())
                                    .truncate()
                                    .child(cwd_short_str),
                            ),
                    )
                    .when_some(term_cmd_label, |row, cmd_txt| {
                        let cmd_tip = cmd_txt.clone();
                        row.child(
                            div()
                                .id("tm-cmd-pill")
                                .flex_shrink_0()
                                .max_w(px(420.))
                                .h(px(17.))
                                .px_1p5()
                                .rounded(px(4.))
                                .bg(cx.theme().muted.opacity(0.75))
                                .font_family(cx.theme().mono_font_family.clone())
                                .text_size(px(10.5))
                                .line_height(px(17.))
                                .text_color(cx.theme().foreground.opacity(0.82))
                                .truncate()
                                .tooltip(move |w, cx| Tooltip::new(cmd_tip.clone()).build(w, cx))
                                .child(format!("$ {cmd_txt}")),
                        )
                    })
            });

            let term_pane = shell::pane(cx)
                .child(top_bar)
                .when_some(meta_bar, |pane, bar| pane.child(bar))
                .child(term_body);
            div().flex_1().min_h_0().w_full().overflow_hidden().child(
                v_resizable("git-term-split")
                    .with_state(&self.git_term_split)
                    .child(
                        resizable_panel()
                            .visible(!expanded)
                            .size_range(px(160.)..Pixels::MAX)
                            .child(shell::pane(cx).child(group)),
                    )
                    .child(
                        resizable_panel()
                            .size(px(260.))
                            .size_range(px(130.)..px(720.))
                            .child(term_pane),
                    ),
            )
        } else {
            div()
                .flex_1()
                .min_h_0()
                .w_full()
                .overflow_hidden()
                .child(group)
        };
        shell::panel(cx)
            .flex_1()
            .w_full()
            .child(self.git_tabs(p, cx))
            .child(self.git_toolbar(p, w, cx))
            .when(p.action_open, |e| {
                e.child(shell::enter_slide(
                    SharedString::from(format!("action-bar-{}", p.action.key())),
                    self.action_bar(p, cx),
                ))
            })
            .when(p.mode == GitMode::Changes, |e| {
                e.child(self.changes_quick_bar(p, cx))
            })
            .child(main_panel)
            .into_any_element()
    }
}
