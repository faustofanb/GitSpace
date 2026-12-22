//! 单仓三栏。引用、提交、文件与代码各自滚动，拖动分隔条与收起面板只改变视图。

mod changes;
mod files;
mod history;
mod layout;
mod modals;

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

