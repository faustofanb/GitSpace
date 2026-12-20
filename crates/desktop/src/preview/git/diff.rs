//! 原始两侧走现有审阅模型。显示投影只保留索引、换行和高亮范围，不从屏幕字串构造补丁。
use super::*;
use gitspace_domain::review::{Comparison, Line};
use std::ops::Range;

/// 一个屏幕片段。换行不会生成新源码行号或影响暂存选区。
#[derive(Clone)]
struct Cell {
    index: usize,
    text: Range<usize>,
    mark: Option<Range<usize>>,
}

/// 双栏共用一个虚拟列表，删除与新增数量不等时补空侧。
enum Row {
    Code(Option<Cell>, Option<Cell>),
    Fold(usize, usize),
}

/// 当前文件的不可变比较及可丢弃的视图缓存。
#[derive(Default)]
pub(in crate::preview) struct Patch {
    diff: Option<Arc<Comparison>>,
    pub(super) evidence: Option<gitspace_application::policy::Fingerprint>,
    can_hunk: bool,
    pub(super) note: String,
    conflict: ConflictView,
    rows: Vec<Row>,
    expanded: BTreeSet<usize>,
    layout: Option<(bool, bool, usize)>,
    hunks: Vec<(usize, usize)>,
    cursor: usize,
    added: usize,
    removed: usize,
    widest: usize,
    raw: Option<Arc<str>>,
    origins: Vec<LineOrigin>,
    annotate: bool,
}

/// 对齐行中仅强调首尾公共串之间的部分，索引始终落在 UTF-8 边界。超长压缩行跳过字符级比对以保障流畅度。
fn changed(a: &str, b: &str) -> Range<usize> {
    if a.len() > 4096 || b.len() > 4096 {
        return 0..0;
    }
    let prefix: usize = a
        .chars()
        .zip(b.chars())
        .take_while(|(l, r)| l == r)
        .map(|(c, _)| c.len_utf8())
        .sum();
    let suffix: usize = a[prefix..]
        .chars()
        .rev()
        .zip(b[prefix..].chars().rev())
        .take_while(|(l, r)| l == r)
        .map(|(c, _)| c.len_utf8())
        .sum();
    prefix..a.len() - suffix
}

/// 用等宽字体列数切分长行。双宽字符预留两列，字节区间仍指向原显示行。
fn segments(lines: &[Line], index: Option<usize>, other: Option<usize>, cols: usize) -> Vec<Cell> {
    let Some(index) = index else { return vec![] };
    let text = &lines[index].text;
    let mark = other
        .filter(|i| *i != index)
        .map(|i| changed(text, &lines[i].text));
    let mut parts = vec![];
    let (mut begin, mut width) = (0, 0);
    if cols > 0 {
        for (pos, ch) in text.char_indices() {
            let n = if ch.is_ascii() { 1 } else { 2 };
            if width + n > cols {
                parts.push(Cell {
                    index,
                    text: begin..pos,
                    mark: mark.clone(),
                });
                begin = pos;
                width = 0;
            }
            width += n;
        }
    }
    parts.push(Cell {
        index,
        text: begin..text.len(),
        mark,
    });
    parts
}

impl Patch {
    /// 转换为可跨文件切换复用的不可变缓存载荷。
    pub(super) fn to_cached(&self) -> CachedPatch {
        let diff_bytes = self
            .diff
            .as_ref()
            .map_or(0, |d| d.0.iter().map(|l| l.text.len() + 32).sum());
        let raw_bytes = self.raw.as_ref().map_or(0, |r| r.len());
        CachedPatch {
            diff: self.diff.clone(),
            note: self.note.clone(),
            raw: self.raw.clone(),
            added: self.added,
            removed: self.removed,
            widest: self.widest,
            bytes: diff_bytes + raw_bytes + self.note.len(),
        }
    }

    /// 从有界缓存零拷贝还原不可变差异对象。
    pub(super) fn from_cached(cached: CachedPatch) -> Self {
        Self {
            diff: cached.diff,
            note: cached.note,
            raw: cached.raw,
            added: cached.added,
            removed: cached.removed,
            widest: cached.widest,
            ..Default::default()
        }
    }

    /// 普通版本和冲突侧共用同一套折叠、换行和行级高亮。
    pub(super) fn read_pair(
        reader: &LocalWorkspace,
        h: &History,
        change: &Change,
        conflict: ConflictView,
    ) -> Self {
        let mut result = Self {
            conflict,
            ..Default::default()
        };
        let sides = if change.side == Side::Conflict {
            reader.conflict_sides(h, change, conflict)
        } else {
            reader.checkout_sides(&h.checkout, h.oid.as_ref(), change)
        };
        let mut built_diff = None;
        match sides {
            Ok(sides) => {
                result.can_hunk = gitspace_domain::review::can_stage_parts(change, sides.ordinary);
                if sides.left != sides.right {
                    built_diff = Comparison::text(&sides.left, &sides.right);
                }
                if matches!(change.side, Side::Working | Side::New | Side::Index) {
                    result.evidence = sides
                        .identity(built_diff.as_ref().filter(|_| result.can_hunk))
                        .ok();
                }
                if built_diff.is_none() || change.side == Side::Conflict {
                    result.note = sides.fallback;
                }
            }
            Err(e) => result.note = e.to_string(),
        }
        if let Some(mut diff) = built_diff {
            for line in &mut diff.0 {
                match line.sign() {
                    '+' => result.added += 1,
                    '-' => result.removed += 1,
                    _ => {}
                }
                // 仅修改投影的显示文本。真实暂存重新取原件，保留行尾、制表符及空行。
                let has_lf = line.text.ends_with('\n');
                line.text = line
                    .text
                    .trim_end_matches('\n')
                    .trim_end_matches('\r')
                    .replace('\t', "    ");
                if !has_lf {
                    line.text.push_str("  〔行尾无换行〕");
                }
                result.widest = result.widest.max(line.text.len());
            }
            result.diff = Some(Arc::new(diff));
        } else if change.side != Side::Conflict
            && let Ok(bytes) = reader.diff(&h.checkout, change)
            && let Ok(raw) = String::from_utf8(bytes)
            && !raw.is_empty()
        {
            if !result.note.is_empty() && raw.starts_with(&result.note) {
                result.note.clear();
            }
            result.raw = Some(Arc::from(raw));
        }
        result
    }

    /// 关闭标注时保留当前文件的缓存，切换文件随整个比较一起释放。
    pub(super) fn show_origins(&mut self, origins: Vec<LineOrigin>) {
        self.origins = origins;
        self.annotate = true;
    }

    /// 只允许普通文本工作区变更在当前比较上定位暂存块。
    pub(super) fn current_hunk(&self) -> Option<usize> {
        if !self.can_hunk {
            return None;
        }
        self.hunks.get(self.cursor).map(|pair| pair.0)
    }

    /// 先折叠相同区间，再按连续增删行配对。保持原 Git 顺序和各侧绝对行号。
    fn project(&mut self, split: bool, full: bool, cols: usize) {
        if self.layout == Some((split, full, cols)) {
            return;
        }
        self.layout = Some((split, full, cols));
        self.rows.clear();
        self.hunks.clear();
        let Some(diff) = &self.diff else { return };
        let mut visible = diff.visible(full);
        let lines = &diff.0;
        visible.push(lines.len());
        let mut at = 0;
        for stop in visible {
            if stop < at {
                continue;
            }
            if stop > at && !self.expanded.contains(&at) {
                self.rows.push(Row::Fold(at, stop));
                at = stop;
            }
            while at <= stop && at < lines.len() {
                if let Some(h) = lines[at].hunk {
                    if self.hunks.last().is_none_or(|(id, _)| *id != h) {
                        self.hunks.push((h, self.rows.len()));
                    }
                    let mut deleted = vec![];
                    let mut added = vec![];
                    while at < lines.len() && lines[at].hunk == Some(h) {
                        if lines[at].sign() == '-' {
                            deleted.push(at);
                        } else {
                            added.push(at);
                        }
                        at += 1;
                    }
                    if !split {
                        // 统一模式按原次序输出，避免把一段连续删除与新增交错排列。
                        for (indices, opposite, left) in
                            [(&deleted, &added, true), (&added, &deleted, false)]
                        {
                            for (n, index) in indices.iter().enumerate() {
                                for c in
                                    segments(lines, Some(*index), opposite.get(n).copied(), cols)
                                {
                                    self.rows.push(if left {
                                        Row::Code(Some(c), None)
                                    } else {
                                        Row::Code(None, Some(c))
                                    });
                                }
                            }
                        }
                        continue;
                    }
                    for n in 0..deleted.len().max(added.len()) {
                        let a = deleted.get(n).copied();
                        let b = added.get(n).copied();
                        let l = segments(lines, a, b, cols);
                        let r = segments(lines, b, a, cols);
                        for i in 0..l.len().max(r.len()) {
                            self.rows
                                .push(Row::Code(l.get(i).cloned(), r.get(i).cloned()));
                        }
                    }
                } else {
                    for cell in segments(lines, Some(at), None, cols) {
                        self.rows.push(Row::Code(Some(cell.clone()), Some(cell)));
                    }
                    at += 1;
                }
            }
        }
        self.cursor = self.cursor.min(self.hunks.len().saturating_sub(1));
    }

    /// 左右侧的行号和底色独立。统一视图显示两列行号，行来源支持单击定位对应提交。
    #[allow(clippy::too_many_arguments)]
    fn cell(
        &self,
        cell: Option<&Cell>,
        right: bool,
        split: bool,
        lang: syntax::Lang,
        highlight_syntax: bool,
        owner: &WeakEntity<WorkspacePreview>,
        cx: &App,
    ) -> Div {
        let theme = cx.theme();
        let mut area = h_flex()
            .h_full()
            .flex_1()
            .min_w_0()
            .overflow_hidden()
            .when(split && right, |e| {
                e.border_l_1().border_color(theme.border)
            });
        let Some((c, line)) = cell.and_then(|c| Some((c, self.diff.as_ref()?.0.get(c.index)?)))
        else {
            return area.bg(theme.muted.opacity(0.55));
        };
        let sign = line.sign();
        let color = match sign {
            '+' => theme.success,
            '-' => theme.danger,
            _ => theme.muted_foreground,
        };
        if sign != ' ' {
            area = area.bg(color.opacity(if theme.is_dark() { 0.17 } else { 0.105 }));
        }
        let first = c.text.start == 0;
        for n in [
            (!split || !right).then_some(line.old),
            (!split || right).then_some(line.new),
        ]
        .into_iter()
        .flatten()
        {
            area = area.child(
                div()
                    .flex_shrink_0()
                    .w(px(42.))
                    .pr_1()
                    .text_right()
                    .text_size(px(11.))
                    .text_color(theme.muted_foreground)
                    .child(
                        n.filter(|_| first)
                            .map(|x| x.to_string())
                            .unwrap_or_default(),
                    ),
            );
        }
        if self.annotate && (right || !split) {
            let label = if first {
                line.new.and_then(|n| self.origins.get(n.checked_sub(1)?))
            } else {
                None
            };
            let prev_oid = if first {
                line.new
                    .and_then(|n| n.checked_sub(2))
                    .and_then(|idx| self.origins.get(idx))
                    .map(|o| &o.oid)
            } else {
                None
            };
            let same_run = label.is_some_and(|cur| prev_oid == Some(&cur.oid));
            let uncommitted = label.is_some_and(LineOrigin::is_uncommitted);
            let target_oid = label.filter(|o| !o.is_uncommitted()).map(|o| o.oid.clone());
            let display_text = match label {
                Some(_) if same_run => "│".to_owned(),
                Some(origin) if origin.is_uncommitted() => "未提交 · 本地变更".to_owned(),
                Some(origin) => {
                    if origin.time.is_empty() {
                        format!("{} · {}", origin.oid.short(), origin.author)
                    } else {
                        format!("{} · {} · {}", origin.oid.short(), origin.author, origin.time)
                    }
                }
                None => String::new(),
            };
            let hint = label.map(|origin| {
                if origin.is_uncommitted() {
                    "尚未提交的本地修改".to_owned()
                } else {
                    format!(
                        "{}\n{}   {}\n{}\n点击定位该提交",
                        origin.oid.as_str(),
                        origin.author,
                        origin.time,
                        origin.subject
                    )
                }
            });
            let owner = owner.clone();
            area = area.child(
                div()
                    .id(("origin", c.index))
                    .flex_shrink_0()
                    .w(px(212.))
                    .pr_1p5()
                    .truncate()
                    .font_family(theme.mono_font_family.clone())
                    .text_size(px(11.))
                    .text_color(if same_run {
                        theme.muted_foreground.opacity(0.45)
                    } else if uncommitted {
                        theme.warning
                    } else {
                        theme.link
                    })
                    .child(display_text)
                    .when_some(target_oid, |e, oid| {
                        e.cursor_pointer().on_click(move |_, w, cx| {
                            cx.stop_propagation();
                            let _ = owner.update(cx, |v, cx| v.jump_to_commit(oid.clone(), w, cx));
                        })
                    })
                    .when_some(hint, |e, hint| {
                        e.tooltip(move |w, cx| {
                            gpui_kit::component::tooltip::Tooltip::new(hint.clone()).build(w, cx)
                        })
                    }),
            );
        }
        let slice = &line.text[c.text.clone()];
        let mark = c.mark.as_ref().and_then(|r| {
            let (start, end) = (r.start.max(c.text.start), r.end.min(c.text.end));
            (start < end).then_some((start - c.text.start..end - c.text.start, color.opacity(0.24)))
        });
        let syntax_hl = if highlight_syntax {
            syntax::highlight_line(lang, slice, theme.is_dark())
        } else {
            vec![]
        };
        let merged = syntax::merge_with_mark(syntax_hl, mark);
        let text = StyledText::new(slice.to_owned()).with_highlights(merged);
        area.child(
            div()
                .w(px(16.))
                .flex_shrink_0()
                .text_color(color)
                .child(if first {
                    sign.to_string()
                } else {
                    String::new()
                }),
        )
        .child(div().whitespace_nowrap().flex_shrink_0().child(text))
    }
}

/// 标明每个状态实际比较的两端，未跟踪和根提交从空文件开始。
fn captions(side: &Side) -> (String, String) {
    match side {
        Side::Commit { parent, oid } => (
            parent.as_ref().map_or("空树", Oid::short).into(),
            oid.short().into(),
        ),
        Side::Index => ("HEAD".into(), "暂存区".into()),
        Side::Working => ("暂存区".into(), "工作区".into()),
        Side::New => ("未跟踪".into(), "工作区".into()),
        Side::Conflict => ("未合并索引".into(), "工作区".into()),
    }
}

impl GitPage {
    /// 拖动分隔条时按可见栏宽重排显示行，不重读 Git。
    pub(in crate::preview) fn reflow(&mut self, w: &Window, cx: &App) {
        let width = self.layout.diff_width(self.mode == GitMode::Changes, w, cx);
        let split = self.layout.split.unwrap_or(width >= px(548.));
        let gutter =
            if split { 70. } else { 114. } + if self.detail.patch.annotate { 212. } else { 0. };
        let usable = f32::from(width) / if split { 2. } else { 1. };
        let cols = if self.layout.wrap {
            ((usable - gutter) / 7.7).max(8.) as usize
        } else {
            0
        };
        self.detail.patch.project(split, self.layout.full, cols);
    }
}

impl WorkspacePreview {
    /// 由用户显式请求一次行来源（支持已提交、工作区、冲突与暂存区；仅缓存已提交版本）。
    fn toggle_origins(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let Some(p) = &mut self.git else { return };
        let Some(file) = p.detail.row.and_then(|i| p.detail.files.get(i)).cloned() else {
            return;
        };
        if file.side == Side::New || file.code == 'D' {
            return;
        }
        let patch = &mut p.detail.patch;
        if !patch.origins.is_empty() {
            patch.annotate = !patch.annotate;
            cx.notify();
            return;
        }
        let checkout = p.query.checkout.clone();
        let side_oid = match &file.side {
            Side::Commit { oid, .. } => Some(oid.clone()),
            _ => None,
        };
        if let Some(oid) = &side_oid
            && let Some(cached) = self.git_cache.get_origins(&checkout, oid, &file.path)
        {
            patch.show_origins((*cached).clone());
            cx.notify();
            return;
        }
        let count = patch
            .diff
            .as_ref()
            .and_then(|d| d.0.iter().rev().find_map(|l| l.new))
            .unwrap_or(0);
        let h = p.snapshot.clone();
        let catalog = self.session.catalog.clone();
        let dedup = Some(format!(
            "blame:{}:{}:{:?}",
            checkout.git_dir.display(),
            file.path.display(),
            side_oid
        ));
        self.run_read(
            Lane::GitBlame,
            "读取逐行提交信息 (Blame)",
            dedup,
            w,
            cx,
            move |db, cancel| {
                let items = LocalWorkspace::with_cancel(db, catalog, cancel)
                    .line_origins(&h, &file)?;
                if count > 0 && items.is_empty() {
                    return Err(io::Error::other("未获取到该文件的逐行来源信息"));
                }
                Ok(Response::Origins {
                    checkout,
                    file,
                    oid: side_oid,
                    origins: Arc::new(items),
                }
                .outcome())
            },
        );
    }

    /// 键盘和工具栏共用同一组可见变更块，循环跳转。
    pub(super) fn jump_change(&mut self, forward: bool, cx: &mut Context<Self>) {
        let Some(p) = &mut self.git else { return };
        let patch = &mut p.detail.patch;
        let count = patch.hunks.len();
        if count == 0 {
            return;
        }
        patch.cursor = (patch.cursor + if forward { 1 } else { count - 1 }) % count;
        p.patch_scroll
            .scroll_to_item_strict(patch.hunks[patch.cursor].1, ScrollStrategy::Center);
        cx.notify();
    }

    /// 顶栏切换单栏、双栏、折叠和换行。文件夹层级仅作提示，保留文件名可见。
    pub(super) fn diff_panel(&self, p: &GitPage, cx: &Context<Self>) -> Div {
        let mut panel = v_flex().flex_1().min_w_0().min_h_0().overflow_hidden();
        let Some(file) = p.detail.row.and_then(|i| p.detail.files.get(i)) else {
            return panel.child(shell::empty(
                "file-diff",
                "没有文件差异",
                "选择提交或有变化的文件后查看。",
                cx,
            ));
        };
        let patch = &p.detail.patch;
        let split = patch.layout.is_some_and(|s| s.0);
        let file_name = file
            .path
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .to_string();
        let full_path = change_text(file);
        let path = file.path.display().to_string();
        let count = patch.hunks.len();
        let loading_diff = self.is_loading(Lane::GitDiff);
        let loading_blame = self.is_loading(Lane::GitBlame);
        let bar = shell::toolbar(cx)
            .gap_1()
            .px_2()
            .flex_shrink_0()
            .child(shell::icon(shell::file_icon(&file.path)).size(px(15.)).text_color(cx.theme().muted_foreground))
            .when(loading_diff || loading_blame, |bar| {
                bar.child(Spinner::new().xsmall())
            })
            .child(
                div()
                    .id("patch-path")
                    .min_w_0()
                    .flex_1()
                    .truncate()
                    .font_weight(FontWeight::MEDIUM)
                    .child(file_name)
                    .tooltip(move |w, cx| {
                        gpui_kit::component::tooltip::Tooltip::new(full_path.clone()).build(w, cx)
                    }),
            )
            .child(
                Button::new("copy-file")
                    .xsmall()
                    .ghost()
                    .icon(shell::icon("copy"))
                    .tooltip("复制相对路径")
                    .on_click(move |_, _, cx| {
                        cx.write_to_clipboard(ClipboardItem::new_string(path.clone()))
                    }),
            )
            .when(patch.diff.is_some(), |bar| {
                bar.child(
                    div()
                        .flex_shrink_0()
                        .h(px(18.))
                        .px(px(5.))
                        .rounded(px(4.))
                        .bg(cx.theme().success.opacity(0.12))
                        .font_family(cx.theme().mono_font_family.clone())
                        .text_xs()
                        .line_height(px(18.))
                        .text_color(cx.theme().success)
                        .child(format!("+{}", patch.added)),
                )
                .child(
                    div()
                        .flex_shrink_0()
                        .h(px(18.))
                        .px(px(5.))
                        .rounded(px(4.))
                        .bg(cx.theme().danger.opacity(0.12))
                        .font_family(cx.theme().mono_font_family.clone())
                        .text_xs()
                        .line_height(px(18.))
                        .text_color(cx.theme().danger)
                        .child(format!("−{}", patch.removed)),
                )
                .child(
                    Button::new("prev-hunk")
                        .xsmall()
                        .ghost()
                        .icon(shell::icon("chevron-up"))
                        .tooltip("上一变更块   [")
                        .on_click(cx.listener(|v, _, _, cx| v.jump_change(false, cx))),
                )
                .child(
                    div()
                        .font_family(cx.theme().mono_font_family.clone())
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child(format!("{}/{}", patch.cursor + 1, count)),
                )
                .child(
                    Button::new("next-hunk")
                        .xsmall()
                        .ghost()
                        .icon(shell::icon("chevron-down"))
                        .tooltip("下一变更块   ]")
                        .on_click(cx.listener(|v, _, _, cx| v.jump_change(true, cx))),
                )
            })
            .child(
                shell::tool(
                    "focus-diff",
                    if p.layout.focus_diff {
                        "minimize"
                    } else {
                        "maximize"
                    },
                    "放大差异或还原布局",
                )
                .xsmall()
                .on_click(cx.listener(|v, _, _, cx| {
                    if let Some(p) = &mut v.git {
                        p.layout.focus_diff = !p.layout.focus_diff;
                        cx.notify();
                    }
                })),
            );
        panel = panel.child(bar);
        if file.side == Side::Conflict
            && let Some(row) = p.detail.row
        {
            let owner = cx.weak_entity();
            let ticket = self.ticket;
            let current = patch.conflict;
            panel = panel.child(
                h_flex()
                    .h(px(32.))
                    .px_2()
                    .gap_1()
                    .flex_shrink_0()
                    .child(
                        shell::icon("circle-alert")
                            .size(px(14.))
                            .text_color(cx.theme().danger),
                    )
                    .child(
                        Button::new("conflict-versions")
                            .xsmall()
                            .outline()
                            .disabled(self.busy())
                            .label(current.label())
                            .child(shell::icon("chevron-down"))
                            .dropdown_menu(move |mut menu, _, _| {
                                use ConflictView::*;
                                for pair in [OursTheirs, BaseOurs, BaseTheirs, OursWorking] {
                                    let view = owner.clone();
                                    menu = menu.item(
                                        PopupMenuItem::new(pair.label())
                                            .checked(current == pair)
                                            .on_click(move |_, w, cx| {
                                                let _ = view.update(cx, |v, cx| {
                                                    if v.ticket == ticket {
                                                        v.load_patch(row, pair, w, cx)
                                                    }
                                                });
                                            }),
                                    );
                                }
                                menu
                            }),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child("未合并 · 只读"),
                    ),
            );
        }
        if patch.diff.is_none() {
            return panel.child(
                v_flex()
                    .id("diff-fallback")
                    .flex_1()
                    .min_h_0()
                    .overflow_scroll()
                    .p_2()
                    .font_family(cx.theme().mono_font_family.clone())
                    .text_xs()
                    .child(patch.note.clone())
                    .when_some(patch.raw.as_ref().filter(|s| s.as_ref() != patch.note.as_str()), |e, s| {
                        e.child(SharedString::from(s.to_string()))
                    }),
            );
        }
        let versions = if file.side == Side::Conflict {
            patch.note.clone()
        } else {
            let (l, r) = captions(&file.side);
            format!("{l}  →  {r}")
        };
        panel = panel.child(
            h_flex()
                .px_2()
                .h(px(30.))
                .flex_shrink_0()
                .gap_1()
                .bg(cx.theme().muted.opacity(0.6))
                .text_xs()
                .text_color(cx.theme().muted_foreground)
                .child(shell::text("diff-from", versions))
                .when(
                    file.side != Side::New
                        && file.code != 'D'
                        && patch
                            .diff
                            .as_ref()
                            .is_some_and(|c| c.0.iter().any(|l| l.new.is_some())),
                    |bar| {
                        bar.child(
                            Button::new("annotate")
                                .xsmall()
                                .when(patch.annotate, Button::primary)
                                .when(!patch.annotate, Button::ghost)
                                .icon(shell::icon("user-round-search"))
                                .label("Blame")
                                .tooltip("显示或隐藏逐行提交信息（Blame），悬停看详情、点击跳提交")
                                .disabled(self.busy())
                                .on_click(cx.listener(|v, _, w, cx| v.toggle_origins(w, cx))),
                        )
                    },
                )
                .when(file.side != Side::New, |bar| {
                    let hist_path = file.path.clone();
                    bar.child(
                        Button::new("diff-file-history")
                            .xsmall()
                            .ghost()
                            .icon(shell::icon("file-clock"))
                            .label("文件历史")
                            .tooltip("查看此文件的完整提交历史（追踪重命名）")
                            .disabled(self.busy())
                            .on_click(cx.listener(move |v, _, w, cx| {
                                v.search_file_history(&hist_path, w, cx);
                            })),
                    )
                })
                .when(
                    file.side == Side::Conflict && p.mode == GitMode::Changes,
                    |bar| {
                        let p_ours = file.path.clone();
                        let p_theirs = file.path.clone();
                        let p_edit = file.path.clone();
                        bar.child(
                            Button::new("conflict-ours")
                                .xsmall()
                                .outline()
                                .label("采用当前侧")
                                .disabled(self.busy())
                                .on_click(cx.listener(move |v, _, w, cx| {
                                    v.resolve_conflict_side(p_ours.clone(), "ours", w, cx);
                                })),
                        )
                        .child(
                            Button::new("conflict-theirs")
                                .xsmall()
                                .outline()
                                .label("采用对方侧")
                                .disabled(self.busy())
                                .on_click(cx.listener(move |v, _, w, cx| {
                                    v.resolve_conflict_side(p_theirs.clone(), "theirs", w, cx);
                                })),
                        )
                        .child(
                            Button::new("conflict-edit")
                                .xsmall()
                                .primary()
                                .label("手工编辑冲突")
                                .disabled(self.busy())
                                .on_click(cx.listener(move |v, _, w, cx| {
                                    v.open_conflict_editor(p_edit.clone(), w, cx);
                                })),
                        )
                    },
                )
                .when_some(
                    patch.current_hunk().filter(|_| p.mode == GitMode::Changes),
                    |bar, h| {
                        bar.child(
                            Button::new("stage-hunk")
                                .xsmall()
                                .outline()
                                .icon(shell::icon("plus"))
                                .label(format!("暂存块 {h}"))
                                .tooltip("点选高亮行后核对这一块的暂存内容")
                                .disabled(self.busy())
                                .on_click(cx.listener(|v, _, w, cx| v.change_index(true, w, cx))),
                        )
                    },
                )
                .child(
                    shell::tool(
                        "layout-diff",
                        if split { "rows-2" } else { "columns-2" },
                        if split {
                            "切换统一差异"
                        } else {
                            "左右对比"
                        },
                    )
                    .xsmall()
                    .on_click(cx.listener(move |v, _, _, cx| {
                        if let Some(p) = &mut v.git {
                            p.layout.split = Some(!split);
                            v.persist_ui_state(cx);
                            cx.notify();
                        }
                    })),
                )
                .child(
                    shell::tool(
                        "full-diff",
                        if p.layout.full {
                            "fold-vertical"
                        } else {
                            "unfold-vertical"
                        },
                        "折叠或展开未修改行",
                    )
                    .xsmall()
                    .on_click(cx.listener(|v, _, _, cx| {
                        if let Some(p) = &mut v.git {
                            p.layout.full = !p.layout.full;
                            p.detail.patch.expanded.clear();
                            p.detail.patch.layout = None;
                            v.persist_ui_state(cx);
                            cx.notify();
                        }
                    })),
                )
                .child(
                    shell::tool(
                        "wrap-diff",
                        if p.layout.wrap {
                            "text-wrap"
                        } else {
                            "move-horizontal"
                        },
                        "切换自动换行与水平滚动",
                    )
                    .xsmall()
                    .on_click(cx.listener(|v, _, _, cx| {
                        if let Some(p) = &mut v.git {
                            p.layout.wrap = !p.layout.wrap;
                            v.persist_ui_state(cx);
                            cx.notify();
                        }
                    })),
                ),
        );
        let wide = !p.layout.wrap;
        let lang = syntax::Lang::from_path(&file.path);
        let syntax_on = self.ui_state.git_syntax_highlight;
        let width =
            px(((patch.widest as f32 * 8. + 220.) * if split { 2. } else { 1. }).min(1_000_000.));
        let list = uniform_list(
            "git-patch",
            patch.rows.len(),
            cx.processor(move |v, range: std::ops::Range<usize>, _, cx| {
                let Some(p) = &v.git else { return vec![] };
                let patch = &p.detail.patch;
                range
                    .filter_map(|i| {
                        let mut row = h_flex()
                            .h(px(20.))
                            .w_full()
                            .when(wide, |e| e.min_w(width))
                            .font_family(cx.theme().mono_font_family.clone())
                            .text_size(px(12.))
                            .line_height(px(20.));
                        match patch.rows.get(i)? {
                            Row::Fold(start, end) => {
                                let start = *start;
                                row = row.child(
                                    h_flex()
                                        .id(("fold", i))
                                        .size_full()
                                        .pl_3()
                                        .gap_2()
                                        .cursor_pointer()
                                        .bg(cx.theme().muted.opacity(0.7))
                                        .border_y_1()
                                        .border_color(cx.theme().border.opacity(0.6))
                                        .hover(|s| s.bg(cx.theme().list_hover))
                                        .text_color(cx.theme().muted_foreground)
                                        .text_xs()
                                        .child(shell::icon("unfold-vertical").size(px(13.)))
                                        .child(format!("展开 {} 行未更改代码", end - start))
                                        .on_click(cx.listener(move |v, _, _, cx| {
                                            if let Some(p) = &mut v.git {
                                                p.detail.patch.expanded.insert(start);
                                                p.detail.patch.layout = None;
                                                cx.notify();
                                            }
                                        })),
                                );
                            }
                            Row::Code(l, r) if split => {
                                let owner = cx.weak_entity();
                                row = row
                                    .child(patch.cell(l.as_ref(), false, true, lang, syntax_on, &owner, cx))
                                    .child(patch.cell(r.as_ref(), true, true, lang, syntax_on, &owner, cx));
                            }
                            Row::Code(l, r) => {
                                let owner = cx.weak_entity();
                                row = row.child(patch.cell(
                                    l.as_ref().or(r.as_ref()),
                                    false,
                                    false,
                                    lang,
                                    syntax_on,
                                    &owner,
                                    cx,
                                ))
                            }
                        }
                        let selected = match patch.rows.get(i)? {
                            Row::Code(l, r) => l
                                .as_ref()
                                .or(r.as_ref())
                                .and_then(|c| patch.diff.as_ref()?.0.get(c.index)?.hunk),
                            Row::Fold(..) => None,
                        };
                        Some(row.id(("diff-row", i)).when_some(selected, |row, h| {
                            let active = patch
                                .hunks
                                .get(patch.cursor)
                                .is_some_and(|(id, _)| *id == h);
                            row.cursor_pointer()
                                .border_l_2()
                                .border_color(if active {
                                    cx.theme().primary
                                } else {
                                    cx.theme().border
                                })
                                .on_click(cx.listener(move |v, _, _, cx| {
                                    if let Some(p) = &mut v.git
                                        && let Some(pos) =
                                            p.detail.patch.hunks.iter().position(|(id, _)| *id == h)
                                    {
                                        p.detail.patch.cursor = pos;
                                        cx.notify();
                                    }
                                }))
                        }))
                    })
                    .collect()
            }),
        )
        .track_scroll(&p.patch_scroll)
        .min_h_0()
        .flex_1()
        .when(wide, |e| {
            e.with_horizontal_sizing_behavior(ListHorizontalSizingBehavior::Unconstrained)
        });
        panel.child(list)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 单双栏和折叠转换都必须保留变更块身份。左右行数不同时补空侧。
    #[::core::prelude::v1::test]
    fn projection_preserves_hunks_and_order() {
        let mut patch = Patch {
            diff: Comparison::text(
                b"a\nb\nc\n1\n2\n3\n4\n5\n6\n7\ne\n",
                b"d\n1\n2\n3\n4\n5\n6\n7\nf\n",
            )
            .map(Arc::new),
            can_hunk: true,
            ..Default::default()
        };
        patch.project(true, false, 0);
        assert_eq!(patch.hunks.len(), 2);
        assert!(patch.rows.iter().any(|r| matches!(r, Row::Fold(..))));
        assert!(
            patch
                .rows
                .iter()
                .any(|r| matches!(r, Row::Code(Some(_), None)))
        );
        patch.cursor = 1;
        patch.project(false, true, 0);
        assert_eq!(patch.current_hunk(), Some(2));
        let ids = patch
            .rows
            .iter()
            .filter_map(|r| match r {
                Row::Code(a, b) => a.as_ref().or(b.as_ref()).map(|c| c.index),
                Row::Fold(..) => None,
            })
            .collect::<Vec<_>>();
        assert!(ids.windows(2).all(|p| p[0] < p[1]));
    }

    /// 行内标记在汉字边界截断，公共尾部不能覆盖已确认的前缀。
    #[::core::prelude::v1::test]
    fn emphasis_preserves_unicode_boundaries() {
        let old = "前缀中文后缀";
        assert_eq!(&old[changed(old, "前缀英文后缀")], "中");
        assert_eq!(changed("aa", "aaa"), 2..2);
    }
}
