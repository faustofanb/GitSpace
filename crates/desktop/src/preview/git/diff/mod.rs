//! 原始两侧走现有审阅模型。显示投影只保留索引、换行和高亮范围，不从屏幕字串构造补丁。
use super::diff_selection::{
    DiffPoint, DiffSelSide, DiffSelection, PlainSelectionState, clamp_char_boundary,
    display_slice_to_raw, expand_tabs, line_visible_on_side, word_range_at,
};
use super::*;
use gitspace_domain::review::{AnchorStatus, Comparison, Line, Selection, relocate_anchor};
use std::ops::Range;

/// Blame 列固定宽度（与文件视图共用）。
pub(super) const BLAME_GUTTER_WIDTH: f32 = 224.0;

/// 差异增删行标记方式：颜色 + ±号、仅行颜色、仅 ±号。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(in crate::preview) enum DiffMarkerStyle {
    #[default]
    Both,
    ColorOnly,
    SignOnly,
}

impl DiffMarkerStyle {
    /// 从持久化配置键解析标记样式，未知值回退到 `Both`。
    pub(in crate::preview) fn from_key(key: &str) -> Self {
        match key {
            "color" => Self::ColorOnly,
            "sign" => Self::SignOnly,
            _ => Self::Both,
        }
    }

    /// 持久化配置键。
    pub(in crate::preview) fn as_key(self) -> &'static str {
        match self {
            Self::Both => "both",
            Self::ColorOnly => "color",
            Self::SignOnly => "sign",
        }
    }

    /// 界面显示文案。
    pub(in crate::preview) fn label(self) -> &'static str {
        match self {
            Self::Both => "颜色 + ±号",
            Self::ColorOnly => "仅行颜色",
            Self::SignOnly => "仅 ±号",
        }
    }

    /// 是否渲染增删行背景色与字符级高亮。
    pub(in crate::preview) fn show_row_bg(self) -> bool {
        matches!(self, Self::Both | Self::ColorOnly)
    }

    /// 是否渲染独立 `+-` 符号列。
    pub(in crate::preview) fn show_sign(self) -> bool {
        matches!(self, Self::Both | Self::SignOnly)
    }
}

/// 渲染 Diff 与仓库文件共用的美化 Blame 列（左色条 + 短 SHA/作者/日期 + 悬停详情 + 单击跳转）。
#[allow(clippy::too_many_arguments)]
pub(super) fn blame_gutter_cell(
    id_prefix: &'static str,
    row_id: usize,
    origin: Option<&LineOrigin>,
    same_run: bool,
    first_segment: bool,
    has_prev_visible: bool,
    owner: &WeakEntity<WorkspacePreview>,
    cx: &App,
) -> Stateful<Div> {
    let theme = cx.theme();
    let uncommitted = origin.is_some_and(LineOrigin::is_uncommitted);
    let target_oid = origin
        .filter(|o| !o.is_uncommitted())
        .map(|o| o.oid.clone());
    let strip_color = match origin {
        None => None,
        Some(o) if o.is_uncommitted() => Some(theme.warning.opacity(0.78)),
        Some(o) => {
            let bytes = o.oid.as_str().as_bytes();
            let b0 = bytes.first().copied().unwrap_or(0) as usize;
            let b1 = bytes.get(1).copied().unwrap_or(0) as usize;
            let base = match (b0.wrapping_mul(31).wrapping_add(b1)) % 6 {
                0 => theme.primary,
                1 => theme.info,
                2 => theme.success,
                3 => theme.warning,
                4 => theme.accent_foreground,
                _ => theme.muted_foreground,
            };
            Some(base.opacity(if theme.is_dark() { 0.50 } else { 0.55 }))
        }
    };
    let hint = origin.map(|o| {
        if o.is_uncommitted() {
            "尚未提交的本地修改".to_owned()
        } else {
            format!(
                "{}\n{}   {}\n{}\n点击定位该提交",
                o.oid.as_str(),
                o.author,
                o.time,
                o.subject
            )
        }
    });
    let show_meta = first_segment && !same_run;
    let owner = owner.clone();
    let inner = h_flex().flex_1().min_w_0().px_2().gap_1p5().items_center();
    let inner = if let Some(o) = origin.filter(|_| show_meta) {
        if o.is_uncommitted() {
            inner
                .child(
                    div()
                        .w(px(5.))
                        .h(px(5.))
                        .rounded_full()
                        .flex_shrink_0()
                        .bg(theme.warning),
                )
                .child(
                    div()
                        .truncate()
                        .text_size(crate::themes::type_scale(cx).caption)
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(theme.warning)
                        .child("本地未提交"),
                )
        } else {
            let raw = o.oid.as_str();
            let short_sha = &raw[..7.min(raw.len())];
            inner
                .child(
                    div()
                        .flex_shrink_0()
                        .font_family(theme.mono_font_family.clone())
                        .text_size(crate::themes::type_scale(cx).caption)
                        .text_color(theme.primary.opacity(0.85))
                        .child(short_sha.to_owned()),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_size(crate::themes::type_scale(cx).caption)
                        .text_color(theme.foreground.opacity(0.88))
                        .child(o.author.clone()),
                )
                .when(!o.time.is_empty(), |e| {
                    e.child(
                        div()
                            .flex_shrink_0()
                            .font_family(theme.mono_font_family.clone())
                            .text_size(crate::themes::type_scale(cx).caption)
                            .text_color(theme.muted_foreground.opacity(0.85))
                            .child(o.time.clone()),
                    )
                })
        }
    } else {
        inner
    };
    h_flex()
        .id((id_prefix, row_id))
        .h_full()
        .w(px(BLAME_GUTTER_WIDTH))
        .flex_shrink_0()
        .items_center()
        .overflow_hidden()
        .bg(theme
            .muted
            .opacity(if theme.is_dark() { 0.34 } else { 0.42 }))
        .border_x_1()
        .border_color(theme.border.opacity(0.55))
        .when(origin.is_some() && show_meta && has_prev_visible, |e| {
            e.border_t_1().border_color(theme.border.opacity(0.4))
        })
        .when_some(target_oid, |e, oid| {
            e.cursor_pointer()
                .hover(|s| s.bg(theme.list_hover))
                .on_click(move |_, w, cx| {
                    cx.stop_propagation();
                    let _ = owner.update(cx, |v, cx| v.jump_to_commit(oid.clone(), w, cx));
                })
        })
        .when(uncommitted, |e| {
            e.bg(theme
                .warning
                .opacity(if theme.is_dark() { 0.08 } else { 0.06 }))
        })
        .child(
            div()
                .w(px(3.))
                .h_full()
                .flex_shrink_0()
                .when_some(strip_color, |e, c| e.bg(c)),
        )
        .child(inner)
        .when_some(hint, |e, hint| {
            e.tooltip(move |w, cx| {
                gpui_kit::component::tooltip::Tooltip::new(hint.clone()).build(w, cx)
            })
        })
}

/// 一个屏幕片段。换行不会生成新源码行号或影响暂存选区。
#[derive(Clone)]
pub(super) struct Cell {
    index: usize,
    text: Range<usize>,
    marks: Vec<Range<usize>>,
}

/// 双栏共用一个虚拟列表，删除与新增数量不等时补空侧。
pub(super) enum Row {
    Code(Option<Cell>, Option<Cell>),
    Fold(usize, usize),
    /// 变更块标题行（含可选块号与增删行数统计，供内联块级操作与跳转）。
    HunkHeader {
        hunk_id: Option<usize>,
        label: String,
        added: usize,
        removed: usize,
    },
}

/// 将字节大小格式化为简短可读字符串（如 `1.36 MB`、`420 KB`、`512 B`）。
pub(super) fn format_byte_size(bytes: usize) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = 1024.0 * 1024.0;
    if bytes as f64 >= MB {
        format!("{:.2} MB", bytes as f64 / MB)
    } else if bytes as f64 >= KB {
        format!("{:.1} KB", bytes as f64 / KB)
    } else {
        format!("{bytes} B")
    }
}

/// 有界解析 Git 统一差异文本（委托领域层纯解析器）。
pub(super) fn parse_unified_diff(raw: &str) -> Option<(Comparison, BTreeMap<usize, String>)> {
    gitspace_domain::review::parse_unified_diff(raw)
}

/// 当前在差异面板选中的源码行（供写批注工具栏按钮直接锚定）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct SelectedDiffLine {
    pub(super) index: usize,
    pub(super) left: bool,
    pub(super) line_no: usize,
    pub(super) snippet: String,
}

/// 将 `Side` 转换为稳定的批注持久化侧键。
pub(super) fn side_key(side: &Side) -> String {
    match side {
        Side::Working => "working".into(),
        Side::Index => "index".into(),
        Side::New => "new".into(),
        Side::Conflict => "conflict".into(),
        Side::Commit { oid, .. } => format!("commit:{}", oid.short()),
        Side::TreeToWorking { base } => format!("cp-wt:{}", base.short()),
    }
}

pub(super) type FallbackLinesCache =
    std::cell::RefCell<Option<(usize, Option<usize>, Arc<Vec<String>>)>>;
pub(super) type AnchorSidesCache =
    std::cell::RefCell<Option<(usize, Arc<Vec<String>>, Arc<Vec<String>>)>>;
pub(super) type InlineSpansCache = std::cell::RefCell<
    std::collections::HashMap<(usize, usize), (Vec<Range<usize>>, Vec<Range<usize>>)>,
>;

/// 当前文件的不可变比较及可丢弃的视图缓存。
pub(in crate::preview) struct Patch {
    diff: Option<Arc<Comparison>>,
    pub(super) evidence: Option<gitspace_application::policy::Fingerprint>,
    pub(super) can_hunk: bool,
    pub(super) can_unstage: bool,
    pub(super) ignore_ws: bool,
    tab_width: u8,
    context_lines: usize,
    pub(super) note: String,
    conflict: ConflictView,
    rows: Vec<Row>,
    /// 已通过增量展开按钮打开的半开源码行区间 `[start, end)`（有序不重叠）。
    revealed: Vec<(usize, usize)>,
    pub(super) layout: Option<(bool, bool, usize, usize)>,
    hunks: Vec<(usize, usize)>,
    cursor: usize,
    added: usize,
    removed: usize,
    widest: usize,
    raw: Option<Arc<str>>,
    /// 大文件基于统一差异补丁渲染的仅变更块模式（不支持整文件展开与分块暂存）。
    hunk_only: bool,
    /// 仅变更块模式下对应 `Comparison` 起始行下标的 `@@ ... @@` 补丁头映射。
    hunk_headers: Arc<BTreeMap<usize, String>>,
    /// 行尾缺少换行符的源码行索引（仅作视觉标注，不写入 `line.text`）。
    no_eof_newline: Arc<BTreeSet<usize>>,
    /// 包含原始 `\t` 的行文本映射（仅在文件含 Tab 时非空，供复制保真与动态 Tab 宽度重排）。
    tab_lines: Arc<BTreeMap<usize, String>>,
    /// 与主题无关的逐行词法高亮缓存（仅在 `reflow` 中按需离线构建）。
    syntax_cache: Option<(syntax::Lang, Arc<Vec<syntax::LineTokens>>)>,
    /// 回退纯文本行缓存（避免 `render()` 每帧拆分最高 16 MiB 文本）。
    fallback_lines_cache: FallbackLinesCache,
    /// 批注锚点定位用的新旧原始行缓存（按 `Arc<Comparison>` 指针身份复用，避免每帧克隆整文件）。
    anchor_sides_cache: AnchorSidesCache,
    /// 成对增删行的词级差异区间缓存（键：`(old_idx, new_idx)`，与布局列宽 `cols` 解耦）。
    inline_spans_cache: InlineSpansCache,
    origins: Vec<LineOrigin>,
    annotate: bool,
    pub(super) selected_line: Option<SelectedDiffLine>,
    /// 独立于文本复制选区的逐行暂存/取消暂存/丢弃勾选集合（存储 `Comparison.0` 下标）。
    pub(super) gutter_selected: BTreeSet<usize>,
    /// 上一次勾选的源码行下标（供 `Shift+Click` 连续勾选范围）。
    pub(super) gutter_last_line: Option<usize>,
    /// 当前差异文本选区。
    pub(super) selection: Option<DiffSelection>,
    /// 是否正在进行鼠标左键拖选。
    pub(super) dragging: bool,
    /// 当前拖选是否为行号列发起的整行拖选。
    pub(super) line_drag: bool,
    /// 回退纯文本模式（`diff.is_none()`）下的选区状态。
    pub(super) fallback_sel: PlainSelectionState,
    /// 图片差异变更前展示路径（macOS 上 SVG 已被栅格化为 PNG）。
    pub(super) image_before: Option<PathBuf>,
    /// 图片差异变更后展示路径（macOS 上 SVG 已被栅格化为 PNG）。
    pub(super) image_after: Option<PathBuf>,
    /// SVG 文件差异视图是否切换为文本源码差异模式（默认展示渲染图对比）。
    pub(super) show_svg_diff: bool,
}

impl Default for Patch {
    fn default() -> Self {
        Self {
            diff: None,
            evidence: None,
            can_hunk: false,
            can_unstage: false,
            ignore_ws: false,
            tab_width: 4,
            context_lines: 3,
            note: String::new(),
            conflict: ConflictView::default(),
            rows: Vec::new(),
            revealed: Vec::new(),
            layout: None,
            hunks: Vec::new(),
            cursor: 0,
            added: 0,
            removed: 0,
            widest: 0,
            raw: None,
            hunk_only: false,
            hunk_headers: Arc::default(),
            no_eof_newline: Arc::default(),
            tab_lines: Arc::default(),
            syntax_cache: None,
            fallback_lines_cache: std::cell::RefCell::new(None),
            anchor_sides_cache: std::cell::RefCell::new(None),
            inline_spans_cache: std::cell::RefCell::new(std::collections::HashMap::new()),
            origins: Vec::new(),
            annotate: false,
            selected_line: None,
            gutter_selected: BTreeSet::new(),
            gutter_last_line: None,
            selection: None,
            dragging: false,
            line_drag: false,
            fallback_sel: PlainSelectionState::default(),
            image_before: None,
            image_after: None,
            show_svg_diff: false,
        }
    }
}

/// 用等宽字体列数切分长行。双宽字符预留两列，字节区间仍指向原显示行。
pub(super) fn segments(
    lines: &[Line],
    index: Option<usize>,
    marks: &[Range<usize>],
    cols: usize,
) -> Vec<Cell> {
    let Some(index) = index else { return vec![] };
    let text = &lines[index].text;
    let marks_vec = marks.to_vec();
    let mut parts = vec![];
    let (mut begin, mut width) = (0, 0);
    if cols > 0 {
        for (pos, ch) in text.char_indices() {
            let n = if ch.is_ascii() { 1 } else { 2 };
            if width + n > cols {
                parts.push(Cell {
                    index,
                    text: begin..pos,
                    marks: marks_vec.clone(),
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
        marks: marks_vec,
    });
    parts
}

/// 将 `(start, end)` 半开区间合并进有序不重叠的已展开区间列表。
pub(super) fn merge_revealed(ranges: &mut Vec<(usize, usize)>, start: usize, end: usize) {
    if start >= end {
        return;
    }
    ranges.push((start, end));
    ranges.sort_unstable();
    let mut merged: Vec<(usize, usize)> = Vec::with_capacity(ranges.len());
    for (s, e) in ranges.drain(..) {
        if let Some(last) = merged.last_mut()
            && s <= last.1
        {
            last.1 = last.1.max(e);
        } else {
            merged.push((s, e));
        }
    }
    *ranges = merged;
}

/// 判断行下标是否落在已手动展开的任意区间中。
pub(super) fn is_revealed(ranges: &[(usize, usize)], idx: usize) -> bool {
    let pos = ranges.partition_point(|&(_, e)| e <= idx);
    ranges.get(pos).is_some_and(|&(s, e)| idx >= s && idx < e)
}

/// 根据变更块内的所有行生成标准 `@@ -old_start,old_count +new_start,new_count @@` 标题与增删计数。
pub(super) fn format_hunk_header(lines: &[Line], hunk_id: usize) -> (String, usize, usize) {
    let (mut old_min, mut old_cnt, mut new_min, mut new_cnt) = (None, 0usize, None, 0usize);
    let (mut added, mut removed) = (0usize, 0usize);
    let mut first_idx = None;
    for (idx, l) in lines.iter().enumerate() {
        if l.hunk != Some(hunk_id) {
            continue;
        }
        if first_idx.is_none() {
            first_idx = Some(idx);
        }
        if let Some(o) = l.old {
            old_min = Some(old_min.map_or(o, |m: usize| m.min(o)));
            old_cnt += 1;
        }
        if let Some(n) = l.new {
            new_min = Some(new_min.map_or(n, |m: usize| m.min(n)));
            new_cnt += 1;
        }
        match l.sign() {
            '+' => added += 1,
            '-' => removed += 1,
            _ => {}
        }
    }
    let os = if old_cnt == 0 {
        first_idx
            .and_then(|start| lines[..start].iter().rev().find_map(|l| l.old))
            .unwrap_or(0)
    } else {
        old_min.unwrap_or(0)
    };
    let ns = if new_cnt == 0 {
        first_idx
            .and_then(|start| lines[..start].iter().rev().find_map(|l| l.new))
            .unwrap_or(0)
    } else {
        new_min.unwrap_or(0)
    };
    (
        format!("@@ -{os},{old_cnt} +{ns},{new_cnt} @@"),
        added,
        removed,
    )
}

impl Patch {
    /// 是否处于未加载任何差异或说明提示的初始空态。
    pub(super) fn is_unloaded(&self) -> bool {
        self.diff.is_none() && self.note.is_empty() && self.rows.is_empty()
    }
    /// 转换为可跨文件切换复用的不可变缓存载荷。
    pub(super) fn to_cached(&self) -> CachedPatch {
        let diff_bytes = self
            .diff
            .as_ref()
            .map_or(0, |d| d.0.iter().map(|l| l.text.len() + 32).sum());
        let raw_bytes = self.raw.as_ref().map_or(0, |r| r.len());
        let hdr_bytes: usize = self.hunk_headers.values().map(|s| s.len() + 16).sum();
        let tab_bytes: usize = self.tab_lines.values().map(|s| s.len() + 24).sum();
        let eof_bytes = self.no_eof_newline.len() * 16;
        CachedPatch {
            diff: self.diff.clone(),
            note: self.note.clone(),
            raw: self.raw.clone(),
            hunk_only: self.hunk_only,
            hunk_headers: self.hunk_headers.clone(),
            no_eof_newline: self.no_eof_newline.clone(),
            tab_lines: self.tab_lines.clone(),
            tab_width: self.tab_width.clamp(2, 8),
            syntax_cache: self.syntax_cache.clone(),
            added: self.added,
            removed: self.removed,
            widest: self.widest,
            bytes: diff_bytes + raw_bytes + hdr_bytes + tab_bytes + eof_bytes + self.note.len(),
        }
    }

    /// 从有界缓存零拷贝还原不可变差异对象。
    pub(super) fn from_cached(cached: CachedPatch) -> Self {
        Self {
            diff: cached.diff,
            note: cached.note,
            raw: cached.raw,
            hunk_only: cached.hunk_only,
            hunk_headers: cached.hunk_headers,
            no_eof_newline: cached.no_eof_newline,
            tab_lines: cached.tab_lines,
            tab_width: cached.tab_width.clamp(2, 8),
            syntax_cache: cached.syntax_cache,
            added: cached.added,
            removed: cached.removed,
            widest: cached.widest,
            ..Default::default()
        }
    }

    /// 增量展开指定半开行区间 `[start, end)` 并标记需要重排。
    pub(super) fn reveal_range(&mut self, start: usize, end: usize) {
        let max_len = self.diff.as_ref().map_or(0, |d| d.0.len());
        let s = start.min(max_len);
        let e = end.min(max_len);
        if s < e {
            merge_revealed(&mut self.revealed, s, e);
            self.layout = None;
        }
    }

    /// 是否存在通过折叠条手动展开的上下文区间。
    pub(super) fn has_revealed(&self) -> bool {
        !self.revealed.is_empty()
    }

    /// 收起全部手动展开的未修改上下文行。
    pub(super) fn clear_revealed(&mut self) {
        if !self.revealed.is_empty() {
            self.revealed.clear();
            self.layout = None;
        }
    }

    /// 按新的制表宽度动态重排已加载的含 Tab 行（零 Git 重读）。
    pub(super) fn apply_tab_width(&mut self, tab_width: u8) {
        let tw = tab_width.clamp(2, 8);
        if self.tab_width == tw {
            return;
        }
        self.tab_width = tw;
        if self.tab_lines.is_empty() {
            return;
        }
        if let Some(diff_arc) = self.diff.as_mut() {
            let diff = Arc::make_mut(diff_arc);
            for (&idx, raw) in self.tab_lines.iter() {
                if let Some(line) = diff.0.get_mut(idx) {
                    line.text = expand_tabs(raw, tw as usize);
                }
            }
            self.widest = diff.0.iter().map(|l| l.text.len()).max().unwrap_or(0);
        }
        self.syntax_cache = None;
        self.inline_spans_cache.borrow_mut().clear();
        self.layout = None;
    }

    /// 按需构建并缓存与主题无关的逐行词法高亮结果。
    pub(super) fn ensure_syntax_cache(&mut self, lang: syntax::Lang) {
        if lang == syntax::Lang::Plain {
            return;
        }
        if self
            .syntax_cache
            .as_ref()
            .is_some_and(|(cached_lang, _)| *cached_lang == lang)
        {
            return;
        }
        if let Some(diff) = &self.diff {
            self.syntax_cache = Some((lang, Arc::new(syntax::lex_comparison(lang, diff))));
        }
    }

    /// 提取指定选择范围的增删行数与最多 6 行预览片段（供红色丢弃确认弹窗使用）。
    pub(super) fn selection_preview(
        &self,
        selection: &Selection,
    ) -> Option<(usize, usize, Vec<String>)> {
        let diff = self.diff.as_ref()?;
        let (mut added, mut removed) = (0usize, 0usize);
        let mut preview = Vec::new();
        for (idx, line) in diff.0.iter().enumerate() {
            let hit = match selection {
                Selection::File => line.hunk.is_some(),
                Selection::Hunk(id) => line.hunk == Some(*id),
                Selection::Lines(rows) => rows.contains(&idx),
            };
            if !hit {
                continue;
            }
            match line.sign() {
                '+' => added += 1,
                '-' => removed += 1,
                _ => continue,
            }
            if preview.len() < 6 {
                let raw = self
                    .tab_lines
                    .get(&idx)
                    .map_or(line.text.as_str(), String::as_str);
                preview.push(format!("{}{raw}", line.sign()));
            }
        }
        (added + removed > 0).then_some((added, removed, preview))
    }

    /// 采集某侧指定行号（1-based）的原始行文本及紧邻上下行文本（用于防漂移批注锚点）。
    pub(super) fn anchor_context_for_line(
        &self,
        left: bool,
        line_no: usize,
    ) -> Option<(String, Option<String>, Option<String>)> {
        let diff = self.diff.as_ref()?;
        let raw_at = |idx: usize| -> String {
            self.tab_lines
                .get(&idx)
                .cloned()
                .unwrap_or_else(|| diff.0[idx].text.clone())
        };
        let match_side = |line: &Line, target: usize| -> bool {
            if left {
                line.old == Some(target)
            } else {
                line.new == Some(target)
            }
        };
        let cur_idx = diff.0.iter().position(|l| match_side(l, line_no))?;
        let line_text = raw_at(cur_idx);
        let ctx_before = line_no
            .checked_sub(1)
            .filter(|&p| p >= 1)
            .and_then(|prev| diff.0.iter().position(|l| match_side(l, prev)))
            .map(raw_at);
        let ctx_after = diff
            .0
            .iter()
            .position(|l| match_side(l, line_no.saturating_add(1)))
            .map(raw_at);
        Some((line_text, ctx_before, ctx_after))
    }

    /// 按变更范围与状态安全读取图片变更前/后的展示路径（仅后台线程执行，失败静默降级为 `None`）。
    fn load_image_sides(
        reader: &LocalWorkspace,
        h: &History,
        change: &Change,
    ) -> (Option<PathBuf>, Option<PathBuf>) {
        let old_rel = change.previous.as_deref().unwrap_or(&change.path);
        if !crate::preview::image_support::is_preview_image_path(&change.path)
            && !crate::preview::image_support::is_preview_image_path(old_rel)
        {
            return (None, None);
        }
        let max = crate::preview::image_support::MAX_PREVIEW_IMAGE_BYTES as usize;
        let ext_of = |p: &Path| {
            p.extension()
                .and_then(|s| s.to_str())
                .unwrap_or("")
                .to_ascii_lowercase()
        };
        let git_img = |spec: String, p: &Path| -> Option<PathBuf> {
            let bytes = reader
                .read_repo_object_bytes(&h.checkout, &spec, max)
                .ok()?;
            let seed = format!("diff:{}:{spec}", h.checkout.git_dir.display());
            crate::preview::image_support::prepare_git_blob_image(&seed, &ext_of(p), &bytes)
        };
        let work_img = |p: &Path| -> Option<PathBuf> {
            let bytes = reader
                .read_repo_file_bytes(&h.checkout, None, p, max)
                .ok()?;
            let seed = format!("wt:{}:{}", h.checkout.git_dir.display(), p.display());
            crate::preview::image_support::prepare_git_blob_image(&seed, &ext_of(p), &bytes)
        };
        match &change.side {
            Side::New => (None, work_img(&change.path)),
            Side::Working => {
                let before = if change.code == 'A' {
                    None
                } else {
                    git_img(format!(":{}", old_rel.display()), old_rel)
                };
                let after = if change.code == 'D' {
                    None
                } else {
                    work_img(&change.path)
                };
                (before, after)
            }
            Side::Index => {
                let before = if change.code == 'A' {
                    None
                } else {
                    git_img(format!("HEAD:{}", old_rel.display()), old_rel)
                };
                let after = if change.code == 'D' {
                    None
                } else {
                    git_img(format!(":{}", change.path.display()), &change.path)
                };
                (before, after)
            }
            Side::Commit { parent, oid } => {
                let before = if change.code == 'A' {
                    None
                } else {
                    parent.as_ref().and_then(|p_oid| {
                        git_img(format!("{}:{}", p_oid.as_str(), old_rel.display()), old_rel)
                    })
                };
                let after = if change.code == 'D' {
                    None
                } else {
                    git_img(
                        format!("{}:{}", oid.as_str(), change.path.display()),
                        &change.path,
                    )
                };
                (before, after)
            }
            Side::TreeToWorking { base } => {
                let before = if change.code == 'A' {
                    None
                } else {
                    git_img(format!("{}:{}", base.as_str(), old_rel.display()), old_rel)
                };
                let after = if change.code == 'D' {
                    None
                } else {
                    work_img(&change.path)
                };
                (before, after)
            }
            Side::Conflict => (None, None),
        }
    }

    /// 普通版本和冲突侧共用同一套折叠、换行、词法缓存和行级高亮。
    pub(super) fn read_pair(
        reader: &LocalWorkspace,
        h: &History,
        change: &Change,
        conflict: ConflictView,
        ignore_ws: bool,
        tab_width: u8,
    ) -> Self {
        let tw = tab_width.clamp(2, 8);
        let sides = if change.side == Side::Conflict {
            reader.conflict_sides(h, change, conflict)
        } else {
            reader.checkout_sides(&h.checkout, h.oid.as_ref(), change)
        };
        let mut patch =
            Self::build_from_sides_result(reader, h, change, conflict, ignore_ws, tw, sides);
        let (img_before, img_after) = Self::load_image_sides(reader, h, change);
        patch.image_before = img_before;
        patch.image_after = img_after;
        patch
    }

    /// 直接基于已读取的两侧字节（如影子库检查点）构造差异视图，复用全部折叠/制表展开与行内高亮逻辑。
    pub(super) fn from_sides(
        sides: io::Result<gitspace_application::review::Sides>,
        _change: &Change,
        ignore_ws: bool,
        tab_width: u8,
    ) -> Self {
        let tw = tab_width.clamp(2, 8);
        let mut result = Self {
            conflict: ConflictView::default(),
            ignore_ws,
            tab_width: tw,
            ..Default::default()
        };
        let mut built_diff = None;
        match sides {
            Ok(sides) => {
                if sides.left != sides.right {
                    built_diff = if ignore_ws {
                        Comparison::text_ignore_whitespace(&sides.left, &sides.right)
                    } else {
                        Comparison::text(&sides.left, &sides.right)
                    };
                }
                if built_diff.is_none() {
                    result.note = sides.fallback;
                }
            }
            Err(e) => result.note = e.to_string(),
        }
        if let Some(mut diff) = built_diff {
            let mut no_eof = BTreeSet::new();
            let mut tab_lines = BTreeMap::new();
            for (idx, line) in diff.0.iter_mut().enumerate() {
                match line.sign() {
                    '+' => result.added += 1,
                    '-' => result.removed += 1,
                    _ => {}
                }
                let has_lf = line.text.ends_with('\n');
                let raw_no_eol = line.text.trim_end_matches('\n').trim_end_matches('\r');
                if raw_no_eol.contains('\t') {
                    tab_lines.insert(idx, raw_no_eol.to_owned());
                    line.text = expand_tabs(raw_no_eol, tw as usize);
                } else {
                    line.text = raw_no_eol.to_owned();
                }
                if !has_lf {
                    no_eof.insert(idx);
                }
                result.widest = result.widest.max(line.text.len());
            }
            result.no_eof_newline = Arc::new(no_eof);
            result.tab_lines = Arc::new(tab_lines);
            result.diff = Some(Arc::new(diff));
        }
        result
    }

    pub(super) fn build_from_sides_result(
        reader: &LocalWorkspace,
        h: &History,
        change: &Change,
        conflict: ConflictView,
        ignore_ws: bool,
        tw: u8,
        sides: io::Result<gitspace_application::review::Sides>,
    ) -> Self {
        let mut result = Self {
            conflict,
            ignore_ws,
            tab_width: tw,
            ..Default::default()
        };
        let mut built_diff = None;
        let mut side_sizes: Option<(usize, usize)> = None;
        let sides_err = sides.is_err();
        match sides {
            Ok(sides) => {
                side_sizes = Some((sides.left.len(), sides.right.len()));
                result.can_hunk =
                    !ignore_ws && gitspace_domain::review::can_stage_parts(change, sides.ordinary);
                result.can_unstage = !ignore_ws
                    && gitspace_domain::review::can_unstage_parts(change, sides.ordinary);
                if sides.left != sides.right {
                    built_diff = if ignore_ws {
                        Comparison::text_ignore_whitespace(&sides.left, &sides.right)
                    } else {
                        Comparison::text(&sides.left, &sides.right)
                    };
                }
                if matches!(change.side, Side::Working | Side::New | Side::Index) {
                    result.evidence = sides
                        .identity(
                            built_diff
                                .as_ref()
                                .filter(|_| result.can_hunk || result.can_unstage),
                        )
                        .ok();
                }
                if built_diff.is_none() || change.side == Side::Conflict {
                    result.note = sides.fallback;
                }
            }
            Err(e) => result.note = e.to_string(),
        }
        // `read_sides` 在二进制或无差异时已内联调用 `reader.diff`，仅在读取失败或超限大文件时回退。
        let need_fallback_diff =
            sides_err || result.note.contains("2 MiB") || result.note.contains("大文件");
        if built_diff.is_none()
            && change.side != Side::Conflict
            && need_fallback_diff
            && let Ok(bytes) = reader.diff(&h.checkout, change)
            && let Ok(raw) = String::from_utf8(bytes)
            && !raw.is_empty()
        {
            result.raw = Some(Arc::from(raw.as_str()));
            if let Some((parsed, headers)) = parse_unified_diff(&raw) {
                built_diff = Some(parsed);
                result.hunk_only = true;
                result.can_hunk = false;
                result.can_unstage = false;
                result.hunk_headers = Arc::new(headers);
                result.note = match side_sizes {
                    Some((old_len, new_len)) => format!(
                        "大文件（{} → {}）· 已基于 Git 补丁渲染变更块，不提供整文件展开与分块暂存",
                        format_byte_size(old_len),
                        format_byte_size(new_len)
                    ),
                    None => {
                        "大文件 · 已基于 Git 补丁渲染变更块，不提供整文件展开与分块暂存".to_owned()
                    }
                };
            } else if !result.note.is_empty() && raw.starts_with(&result.note) {
                result.note.clear();
            }
        }
        if let Some(mut diff) = built_diff {
            let mut no_eof = BTreeSet::new();
            let mut tab_lines = BTreeMap::new();
            for (idx, line) in diff.0.iter_mut().enumerate() {
                match line.sign() {
                    '+' => result.added += 1,
                    '-' => result.removed += 1,
                    _ => {}
                }
                // 仅修改投影的显示文本。真实暂存重新取原件，保留行尾、制表符及空行。
                let has_lf = line.text.ends_with('\n');
                let raw_no_eol = line.text.trim_end_matches('\n').trim_end_matches('\r');
                if raw_no_eol.contains('\t') {
                    tab_lines.insert(idx, raw_no_eol.to_owned());
                    line.text = expand_tabs(raw_no_eol, tw as usize);
                } else {
                    line.text = raw_no_eol.to_owned();
                }
                if !has_lf {
                    no_eof.insert(idx);
                }
                result.widest = result.widest.max(line.text.len());
            }
            result.no_eof_newline = Arc::new(no_eof);
            result.tab_lines = Arc::new(tab_lines);
            result.diff = Some(Arc::new(diff));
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

    /// 当前是否存在非空差异文本选区。
    pub(super) fn has_selection(&self) -> bool {
        self.selection.is_some_and(|s| !s.is_empty())
    }

    /// 当前非空选区覆盖的源码行数（按当前视图侧过滤）。
    pub(super) fn selected_line_count(&self) -> usize {
        let Some(sel) = self.selection.filter(|s| !s.is_empty()) else {
            return 0;
        };
        let Some(diff) = &self.diff else {
            return 0;
        };
        let (start, end) = sel.normalized();
        let hi = end.line_idx.min(diff.0.len().saturating_sub(1));
        if start.line_idx > hi {
            return 0;
        }
        (start.line_idx..=hi)
            .filter(|&i| {
                if i == end.line_idx && i > start.line_idx && end.byte_offset == 0 {
                    return false;
                }
                diff.0
                    .get(i)
                    .is_some_and(|l| line_visible_on_side(l, sel.side))
            })
            .count()
    }

    /// 计算某个显示分段在当前选区下的高亮字节区间（相对于 `cell.text` 切片），
    /// 同时返回空行是否处于跨行选区中。
    pub(super) fn selection_range_for_cell(
        &self,
        cell: &Cell,
        cell_side: DiffSelSide,
    ) -> (Option<Range<usize>>, bool) {
        let Some(sel) = self.selection.filter(|s| !s.is_empty()) else {
            return (None, false);
        };
        if sel.side != cell_side {
            return (None, false);
        }
        let Some(diff) = &self.diff else {
            return (None, false);
        };
        let Some(line) = diff.0.get(cell.index) else {
            return (None, false);
        };
        if !line_visible_on_side(line, sel.side) {
            return (None, false);
        }
        let (start, end) = sel.normalized();
        if cell.index < start.line_idx || cell.index > end.line_idx {
            return (None, false);
        }
        let line_len = line.text.len();
        let sel_s = if cell.index == start.line_idx {
            clamp_char_boundary(&line.text, start.byte_offset)
        } else {
            0
        };
        let sel_e = if cell.index == end.line_idx {
            clamp_char_boundary(&line.text, end.byte_offset)
        } else {
            line_len
        };
        let slice_len = cell.text.len();
        if slice_len == 0 {
            let empty_in_multi =
                start.line_idx < end.line_idx && (cell.index < end.line_idx || end.byte_offset > 0);
            return (None, empty_in_multi);
        }
        let rel_s = sel_s.max(cell.text.start).saturating_sub(cell.text.start);
        let rel_e = sel_e.min(cell.text.end).saturating_sub(cell.text.start);
        let slice = &line.text[cell.text.clone()];
        let rel_s = clamp_char_boundary(slice, rel_s);
        let rel_e = clamp_char_boundary(slice, rel_e);
        if rel_s < rel_e {
            (Some(rel_s..rel_e), false)
        } else {
            (None, false)
        }
    }

    /// 提取当前选区内的文本内容（软换行自动合并为完整源码行）。
    pub(super) fn selected_text(&self, with_signs: bool) -> Option<String> {
        let sel = self.selection.filter(|s| !s.is_empty())?;
        let diff = self.diff.as_ref()?;
        let (start, end) = sel.normalized();
        if diff.0.is_empty() || start.line_idx >= diff.0.len() {
            return None;
        }
        let hi = end.line_idx.min(diff.0.len() - 1);
        let mut out = Vec::new();
        for idx in start.line_idx..=hi {
            let Some(line) = diff.0.get(idx) else {
                continue;
            };
            if !line_visible_on_side(line, sel.side) {
                continue;
            }
            if idx == end.line_idx && idx > start.line_idx && end.byte_offset == 0 {
                continue;
            }
            let s = if idx == start.line_idx {
                clamp_char_boundary(&line.text, start.byte_offset)
            } else {
                0
            };
            let e = if idx == end.line_idx {
                clamp_char_boundary(&line.text, end.byte_offset)
            } else {
                line.text.len()
            };
            if s > e {
                continue;
            }
            let part = if let Some(raw) = self.tab_lines.get(&idx) {
                display_slice_to_raw(raw, s, e, self.tab_width.max(1) as usize)
            } else {
                line.text[s..e].to_owned()
            };
            if with_signs {
                out.push(format!("{}{part}", line.sign()));
            } else {
                out.push(part);
            }
        }
        if out.is_empty() {
            None
        } else {
            Some(out.join("\n"))
        }
    }

    /// 判断当前选区内是否包含 `+`/`-` 变更行。
    pub(super) fn selected_has_diff_signs(&self) -> bool {
        let Some(sel) = self.selection.filter(|s| !s.is_empty()) else {
            return false;
        };
        let Some(diff) = &self.diff else {
            return false;
        };
        let (start, end) = sel.normalized();
        let hi = end.line_idx.min(diff.0.len().saturating_sub(1));
        (start.line_idx..=hi).any(|idx| {
            if idx == end.line_idx && idx > start.line_idx && end.byte_offset == 0 {
                return false;
            }
            diff.0
                .get(idx)
                .is_some_and(|l| line_visible_on_side(l, sel.side) && l.sign() != ' ')
        })
    }

    /// 获取指定源码行保留原始 `\t` 的整行文本。
    pub(super) fn line_raw_text(&self, idx: usize) -> Option<String> {
        if let Some(raw) = self.tab_lines.get(&idx) {
            return Some(raw.clone());
        }
        self.diff.as_ref()?.0.get(idx).map(|l| l.text.clone())
    }

    /// 构造并按指针/长度缓存回退纯文本模式的行列表（保留原始 `\t`，避免每帧重复切分克隆）。
    pub(super) fn fallback_raw_lines_cached(&self) -> Arc<Vec<String>> {
        let raw_ptr = self.raw.as_ref().map(|r| r.as_ptr() as usize);
        let note_len = self.note.len();
        if let Some((cached_note_len, cached_raw_ptr, lines)) =
            self.fallback_lines_cache.borrow().as_ref()
            && *cached_note_len == note_len
            && *cached_raw_ptr == raw_ptr
        {
            return Arc::clone(lines);
        }
        let mut out = Vec::new();
        if !self.note.is_empty() {
            out.extend(self.note.lines().map(str::to_owned));
        }
        if let Some(raw) = self
            .raw
            .as_ref()
            .filter(|s| s.as_ref() != self.note.as_str())
        {
            out.extend(raw.lines().map(str::to_owned));
        }
        let arc = Arc::new(out);
        *self.fallback_lines_cache.borrow_mut() = Some((note_len, raw_ptr, Arc::clone(&arc)));
        arc
    }

    /// 缓存并返回批注锚点定位用的 `(旧侧原始行, 新侧原始行)`，避免有批注时每帧克隆整份新旧文件。
    pub(super) fn anchor_sides_cached(&self) -> (Arc<Vec<String>>, Arc<Vec<String>>) {
        let Some(diff) = &self.diff else {
            return (Arc::new(Vec::new()), Arc::new(Vec::new()));
        };
        let key = Arc::as_ptr(diff) as usize;
        if let Some((cached_key, old_arc, new_arc)) = self.anchor_sides_cache.borrow().as_ref()
            && *cached_key == key
        {
            return (Arc::clone(old_arc), Arc::clone(new_arc));
        }
        let mut old_lines: Vec<String> = Vec::new();
        let mut new_lines: Vec<String> = Vec::new();
        for (idx, line) in diff.0.iter().enumerate() {
            let raw = self
                .tab_lines
                .get(&idx)
                .map_or(line.text.as_str(), String::as_str);
            if let Some(o) = line.old {
                if old_lines.len() < o {
                    old_lines.resize(o, String::new());
                }
                old_lines[o - 1] = raw.to_owned();
            }
            if let Some(n) = line.new {
                if new_lines.len() < n {
                    new_lines.resize(n, String::new());
                }
                new_lines[n - 1] = raw.to_owned();
            }
        }
        let old_arc = Arc::new(old_lines);
        let new_arc = Arc::new(new_lines);
        *self.anchor_sides_cache.borrow_mut() =
            Some((key, Arc::clone(&old_arc), Arc::clone(&new_arc)));
        (old_arc, new_arc)
    }

    /// 零拷贝判断是否具备可复制的全文内容（替代 `full_copy_text().is_some()` 避免每帧克隆大文本）。
    pub(super) fn has_full_copy_text(&self) -> bool {
        if self.hunk_only {
            return self.raw.as_ref().is_some_and(|s| !s.is_empty());
        }
        if let Some(diff) = &self.diff {
            return diff.0.iter().any(|l| l.new.is_some() || l.old.is_some());
        }
        self.raw.as_ref().is_some_and(|s| !s.is_empty()) || !self.note.is_empty()
    }

    /// 在当前差异行中执行大小写不敏感查找（上限 10,000 条命中），返回 `(line_idx, display_byte_range)`。
    pub(super) fn find_matches(&self, needle: &str) -> Vec<(usize, Range<usize>)> {
        let Some(diff) = &self.diff else {
            return Vec::new();
        };
        let q = needle.to_lowercase();
        if q.is_empty() {
            return Vec::new();
        }
        let mut hits = Vec::new();
        for (idx, line) in diff.0.iter().enumerate() {
            let text = &line.text;
            let lower = text.to_lowercase();
            // 仅当大小写转换不改变字节长度时直接复用区间，避免 Unicode 长度偏移错位。
            let same_len = lower.len() == text.len();
            let mut from = 0usize;
            while let Some(pos) = lower[from..].find(&q) {
                let start = from + pos;
                let end = start + q.len();
                if same_len && text.is_char_boundary(start) && text.is_char_boundary(end) {
                    hits.push((idx, start..end));
                } else {
                    hits.push((idx, 0..text.len()));
                }
                if hits.len() >= 10_000 {
                    return hits;
                }
                from = start + q.len().max(1);
            }
        }
        hits
    }

    /// 若目标源码行位于折叠区间内则增量展开并重新投影，返回该行在 `self.rows` 中的下标。
    pub(super) fn reveal_and_row_for_line_idx(&mut self, line_idx: usize) -> Option<usize> {
        let total = self.diff.as_ref()?.0.len();
        if !self.rows.iter().any(|r| match r {
            Row::Code(l, r) => [l.as_ref(), r.as_ref()]
                .into_iter()
                .flatten()
                .any(|c| c.index == line_idx),
            Row::Fold(..) | Row::HunkHeader { .. } => false,
        }) {
            let ctx = self.context_lines.clamp(1, 20);
            self.reveal_range(
                line_idx.saturating_sub(ctx),
                (line_idx + ctx + 1).min(total),
            );
            if let Some((split, full, cols, _)) = self.layout.take() {
                self.project(split, full, cols);
            } else {
                self.project(false, false, 0);
            }
        }
        self.rows.iter().position(|r| match r {
            Row::Code(l, r) => [l.as_ref(), r.as_ref()]
                .into_iter()
                .flatten()
                .any(|c| c.index == line_idx),
            Row::Fold(..) | Row::HunkHeader { .. } => false,
        })
    }

    /// 按侧别与 1-based 行号查找目标行并自动展开所在折叠区间，返回在 `self.rows` 中的下标。
    pub(super) fn reveal_and_row_for_side_line(
        &mut self,
        left: bool,
        line_no: usize,
    ) -> Option<usize> {
        let line_idx = self.diff.as_ref()?.0.iter().position(|l| {
            if left {
                l.old == Some(line_no)
            } else {
                l.new == Some(line_no)
            }
        })?;
        self.reveal_and_row_for_line_idx(line_idx)
    }

    /// 全部复制当前文件纯净代码：优先复制新版本全文，全删文件自动回退旧版本全文；
    /// 大文件补丁模式直接复制原始统一补丁文本；无结构化差异时回退原始文本或说明。复制结果保留原始 `\t`。
    pub(super) fn full_copy_text(&self) -> Option<(String, &'static str)> {
        if self.hunk_only {
            return self
                .raw
                .as_ref()
                .filter(|s| !s.is_empty())
                .map(|s| (s.to_string(), "差异补丁"));
        }
        if let Some(diff) = &self.diff {
            let has_new = diff.0.iter().any(|l| l.new.is_some());
            if has_new {
                let text = diff
                    .0
                    .iter()
                    .enumerate()
                    .filter(|(_, l)| l.new.is_some())
                    .map(|(idx, l)| {
                        self.tab_lines
                            .get(&idx)
                            .map_or(l.text.as_str(), String::as_str)
                    })
                    .collect::<Vec<_>>()
                    .join("\n");
                return Some((text, "新版本全文"));
            }
            let has_old = diff.0.iter().any(|l| l.old.is_some());
            if has_old {
                let text = diff
                    .0
                    .iter()
                    .enumerate()
                    .filter(|(_, l)| l.old.is_some())
                    .map(|(idx, l)| {
                        self.tab_lines
                            .get(&idx)
                            .map_or(l.text.as_str(), String::as_str)
                    })
                    .collect::<Vec<_>>()
                    .join("\n");
                return Some((text, "旧版本全文"));
            }
            return None;
        }
        if let Some(raw) = &self.raw
            && !raw.is_empty()
        {
            return Some((raw.to_string(), "原始内容"));
        }
        if !self.note.is_empty() {
            return Some((self.note.clone(), "提示内容"));
        }
        None
    }

    /// 返回带 `+/-`/` ` 前缀的完整统一差异文本（保留原始 `\t`）；无结构化差异时回退原始补丁文本。
    pub(super) fn full_diff_text(&self) -> Option<String> {
        if let Some(diff) = &self.diff {
            let text = diff
                .0
                .iter()
                .enumerate()
                .map(|(idx, l)| {
                    let body = self
                        .tab_lines
                        .get(&idx)
                        .map_or(l.text.as_str(), String::as_str);
                    format!("{}{body}", l.sign())
                })
                .collect::<Vec<_>>()
                .join("\n");
            return Some(text);
        }
        self.raw
            .as_ref()
            .filter(|s| !s.is_empty())
            .map(|s| s.to_string())
    }

    /// 提取指定变更块的文本内容（保留原始 `\t`）。
    pub(super) fn hunk_text(&self, hunk_id: usize, with_signs: bool) -> Option<String> {
        let diff = self.diff.as_ref()?;
        let lines: Vec<String> = diff
            .0
            .iter()
            .enumerate()
            .filter(|(_, l)| l.hunk == Some(hunk_id))
            .map(|(idx, l)| {
                let body = self
                    .tab_lines
                    .get(&idx)
                    .map_or(l.text.as_str(), String::as_str);
                if with_signs {
                    format!("{}{body}", l.sign())
                } else {
                    body.to_owned()
                }
            })
            .collect();
        if lines.is_empty() {
            None
        } else {
            Some(lines.join("\n"))
        }
    }

    /// 按当前单栏或双栏视图全选可见侧全部代码。
    pub(super) fn select_all(&mut self, split: bool) -> bool {
        let Some(diff) = &self.diff else {
            let lines = self.fallback_raw_lines_cached();
            return self
                .fallback_sel
                .select_all(&lines, self.tab_width.max(1) as usize);
        };
        if diff.0.is_empty() {
            return false;
        }
        let side = if !split {
            DiffSelSide::Unified
        } else if let Some(existing) = self.selection {
            match existing.side {
                DiffSelSide::SplitLeft => DiffSelSide::SplitLeft,
                DiffSelSide::SplitRight | DiffSelSide::Unified => {
                    if diff.0.iter().any(|l| l.new.is_some()) {
                        DiffSelSide::SplitRight
                    } else {
                        DiffSelSide::SplitLeft
                    }
                }
            }
        } else if diff.0.iter().any(|l| l.new.is_some()) {
            DiffSelSide::SplitRight
        } else {
            DiffSelSide::SplitLeft
        };
        let Some(first) = diff.0.iter().position(|l| line_visible_on_side(l, side)) else {
            return false;
        };
        let Some(last) = diff.0.iter().rposition(|l| line_visible_on_side(l, side)) else {
            return false;
        };
        let end_len = diff.0[last].text.len();
        self.selection = Some(DiffSelection {
            side,
            anchor: DiffPoint {
                line_idx: first,
                byte_offset: 0,
            },
            focus: DiffPoint {
                line_idx: last,
                byte_offset: end_len,
            },
        });
        self.dragging = false;
        self.line_drag = false;
        true
    }

    /// 清空差异文本选区与拖拽状态，返回此前是否存在非空选区。
    pub(super) fn clear_selection(&mut self) -> bool {
        let had = self.has_selection();
        self.selection = None;
        self.dragging = false;
        self.line_drag = false;
        let had_fb = self.fallback_sel.clear();
        had || had_fb
    }

    /// 更新差异上下文行数（限 `1..=20`），若变更则清空布局缓存以触发下次重排。
    pub(in crate::preview) fn set_context_lines(&mut self, lines: u8) {
        let clamped = usize::from(lines.clamp(1, 20));
        if self.context_lines != clamped {
            self.context_lines = clamped;
            self.layout = None;
        }
    }

    /// 先折叠相同区间，再按连续增删行配对并计算多区间词/字符级高亮。保持原 Git 顺序和各侧绝对行号。
    pub(super) fn project(&mut self, split: bool, full: bool, cols: usize) {
        let ctx = self.context_lines.clamp(1, 20);
        if self.layout == Some((split, full, cols, ctx)) {
            return;
        }
        self.layout = Some((split, full, cols, ctx));
        self.rows.clear();
        self.hunks.clear();
        let Some(diff) = &self.diff else { return };
        let lines = &diff.0;
        let mut spans_cache = self.inline_spans_cache.borrow_mut();
        let mut get_pair_spans = |ai: usize, bi: usize| -> (Vec<Range<usize>>, Vec<Range<usize>>) {
            if let Some(hit) = spans_cache.get(&(ai, bi)) {
                return hit.clone();
            }
            let pair = gitspace_domain::review::inline_diff_spans(&lines[ai].text, &lines[bi].text);
            spans_cache.insert((ai, bi), pair.clone());
            pair
        };
        let mut emit_hunk_lines =
            |rows: &mut Vec<Row>, deleted: &[usize], added: &[usize], split: bool, cols: usize| {
                let paired_len = deleted.len().min(added.len());
                let paired_spans: Vec<_> = (0..paired_len)
                    .map(|n| get_pair_spans(deleted[n], added[n]))
                    .collect();
                if !split {
                    for (n, &index) in deleted.iter().enumerate() {
                        let marks = paired_spans.get(n).map_or(&[][..], |p| p.0.as_slice());
                        for c in segments(lines, Some(index), marks, cols) {
                            rows.push(Row::Code(Some(c), None));
                        }
                    }
                    for (n, &index) in added.iter().enumerate() {
                        let marks = paired_spans.get(n).map_or(&[][..], |p| p.1.as_slice());
                        for c in segments(lines, Some(index), marks, cols) {
                            rows.push(Row::Code(None, Some(c)));
                        }
                    }
                    return;
                }
                for n in 0..deleted.len().max(added.len()) {
                    let a = deleted.get(n).copied();
                    let b = added.get(n).copied();
                    let (old_marks, new_marks) = paired_spans
                        .get(n)
                        .map_or((&[][..], &[][..]), |p| (p.0.as_slice(), p.1.as_slice()));
                    let l = segments(lines, a, old_marks, cols);
                    let r = segments(lines, b, new_marks, cols);
                    for i in 0..l.len().max(r.len()) {
                        rows.push(Row::Code(l.get(i).cloned(), r.get(i).cloned()));
                    }
                }
            };
        if self.hunk_only {
            let mut at = 0;
            while at < lines.len() {
                if let Some(hdr) = self.hunk_headers.get(&at) {
                    self.rows.push(Row::HunkHeader {
                        hunk_id: None,
                        label: hdr.clone(),
                        added: 0,
                        removed: 0,
                    });
                }
                if let Some(h) = lines[at].hunk {
                    if self.hunks.last().is_none_or(|(id, _)| *id != h) {
                        self.hunks.push((h, self.rows.len()));
                    }
                    let start_at = at;
                    let mut deleted = vec![];
                    let mut added = vec![];
                    while at < lines.len()
                        && lines[at].hunk == Some(h)
                        && (at == start_at || !self.hunk_headers.contains_key(&at))
                    {
                        if lines[at].sign() == '-' {
                            deleted.push(at);
                        } else {
                            added.push(at);
                        }
                        at += 1;
                    }
                    emit_hunk_lines(&mut self.rows, &deleted, &added, split, cols);
                } else {
                    for cell in segments(lines, Some(at), &[], cols) {
                        self.rows.push(Row::Code(Some(cell.clone()), Some(cell)));
                    }
                    at += 1;
                }
            }
            self.cursor = self.cursor.min(self.hunks.len().saturating_sub(1));
            return;
        }
        let mut visible = diff.visible_with_context(full, ctx);
        if !full && !self.revealed.is_empty() {
            for &(s, e) in &self.revealed {
                visible.extend(s..e.min(lines.len()));
            }
            visible.sort_unstable();
            visible.dedup();
        }
        let mut vis_pos = 0usize;
        let mut at = 0usize;
        while at < lines.len() {
            let next_vis = visible.get(vis_pos).copied().unwrap_or(lines.len());
            if next_vis > at && !is_revealed(&self.revealed, at) {
                let mut gap_end = next_vis;
                for j in at..next_vis {
                    if is_revealed(&self.revealed, j) {
                        gap_end = j;
                        break;
                    }
                }
                if gap_end > at {
                    self.rows.push(Row::Fold(at, gap_end));
                    at = gap_end;
                    continue;
                }
            }
            while visible.get(vis_pos).copied() == Some(at) {
                vis_pos += 1;
            }
            if let Some(h) = lines[at].hunk {
                if self.hunks.last().is_none_or(|(id, _)| *id != h) {
                    let (label, h_add, h_rem) = format_hunk_header(lines, h);
                    self.hunks.push((h, self.rows.len()));
                    self.rows.push(Row::HunkHeader {
                        hunk_id: Some(h),
                        label,
                        added: h_add,
                        removed: h_rem,
                    });
                }
                let mut deleted = vec![];
                let mut added = vec![];
                while at < lines.len() && lines[at].hunk == Some(h) {
                    if lines[at].sign() == '-' {
                        deleted.push(at);
                    } else {
                        added.push(at);
                    }
                    while visible.get(vis_pos).copied() == Some(at) {
                        vis_pos += 1;
                    }
                    at += 1;
                }
                emit_hunk_lines(&mut self.rows, &deleted, &added, split, cols);
            } else {
                for cell in segments(lines, Some(at), &[], cols) {
                    self.rows.push(Row::Code(Some(cell.clone()), Some(cell)));
                }
                at += 1;
            }
        }
        self.cursor = self.cursor.min(self.hunks.len().saturating_sub(1));
    }

    /// 使用统一的复制语义还原制表符与软折行。反向拖动也锚定选段第一条实际源码行。
    pub(super) fn selected_annotation_target(&self) -> Option<SelectedDiffLine> {
        let sel = self.selection.filter(|s| !s.is_empty())?;
        let (start, end) = sel.normalized();
        let lines = &self.diff.as_ref()?.0;
        let index =
            (start.line_idx..=end.line_idx.min(lines.len().saturating_sub(1))).find(|&i| {
                lines.get(i).is_some_and(|line| {
                    line_visible_on_side(line, sel.side)
                        && !(i == end.line_idx && end.byte_offset == 0 && i != start.line_idx)
                })
            })?;
        let line = &lines[index];
        let left = sel.side == DiffSelSide::SplitLeft || line.new.is_none();
        let line_no = if left { line.old? } else { line.new? };
        Some(SelectedDiffLine {
            index,
            left,
            line_no,
            snippet: self.selected_text(false)?,
        })
    }

    /// 查找默认可批注行（优先已选中行，其次当前变更块首行，最后首个代码行）。
    pub(super) fn default_annotation_target(&self) -> Option<SelectedDiffLine> {
        if let Some(target) = self.selected_annotation_target() {
            return Some(target);
        }
        if let Some(sel) = &self.selected_line {
            return Some(sel.clone());
        }
        let diff = self.diff.as_ref()?;
        let row_idx = self.hunks.get(self.cursor).map(|(_, r)| *r).unwrap_or(0);
        let candidate_cell = self.rows.get(row_idx).and_then(|r| match r {
            Row::Code(l, r) => r.as_ref().or(l.as_ref()),
            Row::Fold(..) | Row::HunkHeader { .. } => None,
        });
        let index = candidate_cell.map(|c| c.index).or_else(|| {
            self.rows.iter().find_map(|r| match r {
                Row::Code(l, r) => r.as_ref().or(l.as_ref()).map(|c| c.index),
                Row::Fold(..) | Row::HunkHeader { .. } => None,
            })
        })?;
        let line = diff.0.get(index)?;
        let (left, line_no) = if let Some(n) = line.new {
            (false, n)
        } else {
            (true, line.old?)
        };
        let raw_snippet = self
            .tab_lines
            .get(&index)
            .cloned()
            .unwrap_or_else(|| line.text.clone());
        Some(SelectedDiffLine {
            index,
            left,
            line_no,
            snippet: raw_snippet,
        })
    }

    /// 左右侧的行号、底色、勾选框与右键菜单各自独立。统一视图显示两列行号，行来源支持单击定位对应提交。
    #[allow(clippy::too_many_arguments)]
    pub(super) fn cell(
        &self,
        row_idx: usize,
        cell: Option<&Cell>,
        right: bool,
        split: bool,
        lang: syntax::Lang,
        highlight_syntax: bool,
        show_gutter_check: bool,
        changes_mode: bool,
        marker: DiffMarkerStyle,
        prev_visible_oid: Option<&Oid>,
        has_prev_visible: bool,
        anno_map: &BTreeMap<(bool, usize), (bool, usize)>,
        file_path: &str,
        side_key_str: &str,
        search_matches: &[(usize, Range<usize>)],
        search_cursor: usize,
        owner: &WeakEntity<WorkspacePreview>,
        cx: &App,
    ) -> AnyElement {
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
            return area.bg(theme.muted.opacity(0.55)).into_any_element();
        };
        let sign = line.sign();
        let is_checked_line = self.gutter_selected.contains(&c.index);
        let color = match sign {
            '+' => theme.success,
            '-' => theme.danger,
            _ => theme.muted_foreground,
        };
        if is_checked_line {
            area = area.bg(theme
                .primary
                .opacity(if theme.is_dark() { 0.16 } else { 0.11 }));
        } else if sign != ' ' && marker.show_row_bg() {
            area = area.bg(color.opacity(if theme.is_dark() { 0.17 } else { 0.105 }));
        }
        let first = c.text.start == 0;
        let is_last_seg = c.text.end == line.text.len();
        let no_eof = is_last_seg && self.no_eof_newline.contains(&c.index);
        let cell_side = if !split {
            DiffSelSide::Unified
        } else if right {
            DiffSelSide::SplitRight
        } else {
            DiffSelSide::SplitLeft
        };
        let (sel_range, empty_sel_bg) = self.selection_range_for_cell(c, cell_side);
        let line_len = line.text.len();
        let line_idx = c.index;
        let line_hunk = line.hunk;
        let line_snippet = line.text.clone();
        let gutter_bg = if is_checked_line {
            theme
                .primary
                .opacity(if theme.is_dark() { 0.2 } else { 0.14 })
        } else if sign != ' ' && marker.show_row_bg() {
            color.opacity(if theme.is_dark() { 0.14 } else { 0.08 })
        } else {
            theme.muted.opacity(0.22)
        };
        let mut gutter = h_flex()
            .h_full()
            .flex_shrink_0()
            .items_center()
            .bg(gutter_bg)
            .border_r_1()
            .border_color(theme.border.opacity(0.5));
        if show_gutter_check {
            if first && sign != ' ' && (!split || !right || sign == '+') {
                let o_chk = owner.clone();
                let chk_id = (if right { "diff-chk-r" } else { "diff-chk-l" }, row_idx);
                gutter = gutter.child(
                    h_flex()
                        .id(chk_id)
                        .w(px(22.))
                        .pl_1()
                        .h_full()
                        .flex_shrink_0()
                        .justify_center()
                        .items_center()
                        .cursor_pointer()
                        .on_mouse_down(MouseButton::Left, move |ev: &MouseDownEvent, _, cx| {
                            cx.stop_propagation();
                            let shift = ev.modifiers.shift;
                            let _ = o_chk.update(cx, |v, cx| {
                                if let Some(p) = &mut v.git {
                                    let patch = &mut p.detail.patch;
                                    if shift
                                        && let Some(prev) = patch.gutter_last_line
                                        && let Some(diff) = &patch.diff
                                    {
                                        let (lo, hi) = if prev <= line_idx {
                                            (prev, line_idx)
                                        } else {
                                            (line_idx, prev)
                                        };
                                        for k in lo..=hi {
                                            if diff.0.get(k).is_some_and(|l| l.hunk.is_some()) {
                                                patch.gutter_selected.insert(k);
                                            }
                                        }
                                    } else if !patch.gutter_selected.remove(&line_idx) {
                                        patch.gutter_selected.insert(line_idx);
                                    }
                                    patch.gutter_last_line = Some(line_idx);
                                    cx.notify();
                                }
                            });
                        })
                        .child(
                            div()
                                .w(px(12.))
                                .h(px(12.))
                                .rounded(px(3.))
                                .border_1()
                                .flex()
                                .items_center()
                                .justify_center()
                                .border_color(if is_checked_line {
                                    theme.primary
                                } else {
                                    theme.muted_foreground.opacity(0.45)
                                })
                                .bg(if is_checked_line {
                                    theme.primary
                                } else {
                                    theme.background.opacity(0.88)
                                })
                                .when(is_checked_line, |box_el| {
                                    box_el.child(
                                        shell::icon("check")
                                            .size(px(9.))
                                            .text_color(theme.primary_foreground),
                                    )
                                }),
                        ),
                );
            } else {
                gutter = gutter.child(div().w(px(22.)).pl_1().flex_shrink_0());
            }
        }
        let line_target_for_row = if split {
            if right {
                line.new.map(|n| (false, n))
            } else {
                line.old.map(|o| (true, o))
            }
        } else {
            match line.new {
                Some(n) => Some((false, n)),
                None => line.old.map(|o| (true, o)),
            }
        };
        let num_cols: Vec<(bool, Option<usize>)> = [
            (!split || !right).then_some((true, line.old)),
            (!split || right).then_some((false, line.new)),
        ]
        .into_iter()
        .flatten()
        .collect();
        for (is_left_col, n) in num_cols {
            let anno_info = first
                .then_some(n)
                .flatten()
                .and_then(|ln| anno_map.get(&(is_left_col, ln)).copied());
            let o_ln_down = owner.clone();
            let o_ln_move = owner.clone();
            let lt_ln = line_target_for_row;
            let sn_ln = line_snippet.clone();
            let ln_elem_id = (
                if is_left_col {
                    "diff-ln-l"
                } else {
                    "diff-ln-r"
                },
                row_idx,
            );
            gutter = gutter.child(
                h_flex()
                    .id(ln_elem_id)
                    .flex_shrink_0()
                    .w(px(38.))
                    .h_full()
                    .pr_1p5()
                    .justify_end()
                    .items_center()
                    .gap(px(3.))
                    .cursor_pointer()
                    .text_size(crate::themes::type_scale(cx).caption)
                    .font_features(shell::tabular_figures())
                    .text_color(theme.muted_foreground)
                    .on_mouse_down(MouseButton::Left, move |ev: &MouseDownEvent, w, cx| {
                        cx.stop_propagation();
                        let sn = sn_ln.clone();
                        let _ = o_ln_down.update(cx, |v, cx| {
                            if let Some(p) = &mut v.git {
                                w.focus(&p.layout.detail_focus, cx);
                                let patch = &mut p.detail.patch;
                                if let Some(h) = line_hunk
                                    && let Some(pos) =
                                        patch.hunks.iter().position(|(id, _)| *id == h)
                                {
                                    patch.cursor = pos;
                                }
                                if let Some((left, line_no)) = lt_ln {
                                    patch.selected_line = Some(SelectedDiffLine {
                                        index: line_idx,
                                        left,
                                        line_no,
                                        snippet: sn,
                                    });
                                }
                                let start_pt = DiffPoint {
                                    line_idx,
                                    byte_offset: 0,
                                };
                                let end_pt = DiffPoint {
                                    line_idx,
                                    byte_offset: line_len,
                                };
                                let anchor = if ev.modifiers.shift
                                    && let Some(existing) = patch.selection
                                    && existing.side == cell_side
                                {
                                    if end_pt >= existing.anchor {
                                        DiffPoint {
                                            line_idx: existing.anchor.line_idx,
                                            byte_offset: 0,
                                        }
                                    } else {
                                        DiffPoint {
                                            line_idx: existing.anchor.line_idx,
                                            byte_offset: patch
                                                .diff
                                                .as_ref()
                                                .and_then(|d| d.0.get(existing.anchor.line_idx))
                                                .map_or(0, |l| l.text.len()),
                                        }
                                    }
                                } else {
                                    start_pt
                                };
                                let focus = if anchor.line_idx <= line_idx {
                                    end_pt
                                } else {
                                    start_pt
                                };
                                patch.selection = Some(DiffSelection {
                                    side: cell_side,
                                    anchor,
                                    focus,
                                });
                                patch.dragging = true;
                                patch.line_drag = true;
                                cx.notify();
                            }
                        });
                    })
                    .on_mouse_move(move |ev: &MouseMoveEvent, _, cx| {
                        let is_dragging = o_ln_move.upgrade().is_some_and(|v| {
                            v.read(cx)
                                .git
                                .as_ref()
                                .is_some_and(|p| p.detail.patch.dragging)
                        });
                        if !is_dragging {
                            return;
                        }
                        if ev.pressed_button != Some(MouseButton::Left) {
                            let _ = o_ln_move.update(cx, |v, cx| v.end_diff_drag(cx));
                            return;
                        }
                        let _ = o_ln_move.update(cx, |v, cx| {
                            if let Some(p) = &mut v.git {
                                let patch = &mut p.detail.patch;
                                let anchor_line = patch.selection.map(|s| s.anchor.line_idx);
                                let anchor_len = anchor_line
                                    .and_then(|al| patch.diff.as_ref()?.0.get(al))
                                    .map_or(0, |l| l.text.len());
                                if let Some(sel) = &mut patch.selection
                                    && sel.side == cell_side
                                {
                                    let (new_anchor_off, target) =
                                        if line_idx >= sel.anchor.line_idx {
                                            (
                                                0,
                                                DiffPoint {
                                                    line_idx,
                                                    byte_offset: line_len,
                                                },
                                            )
                                        } else {
                                            (
                                                anchor_len,
                                                DiffPoint {
                                                    line_idx,
                                                    byte_offset: 0,
                                                },
                                            )
                                        };
                                    if sel.anchor.byte_offset != new_anchor_off
                                        || sel.focus != target
                                    {
                                        sel.anchor.byte_offset = new_anchor_off;
                                        sel.focus = target;
                                        cx.notify();
                                    }
                                }
                            }
                        });
                    })
                    .when_some(anno_info, |el, (has_open, count)| {
                        el.child(
                            div()
                                .w(px(6.))
                                .h(px(6.))
                                .rounded_full()
                                .flex_shrink_0()
                                .bg(if has_open {
                                    theme.warning
                                } else {
                                    theme.success
                                })
                                .id((
                                    "anno-dot",
                                    row_idx.saturating_mul(2) + usize::from(!is_left_col),
                                ))
                                .tooltip(move |w, cx| {
                                    gpui_kit::component::tooltip::Tooltip::new(format!(
                                        "此行有 {count} 条代码批注"
                                    ))
                                    .build(w, cx)
                                }),
                        )
                    })
                    .child(if first {
                        n.map(|x| x.to_string()).unwrap_or_default()
                    } else if !is_left_col || (split && !right) {
                        "↪".to_owned()
                    } else {
                        String::new()
                    })
                    .when(!first && (!is_left_col || (split && !right)), |el| {
                        el.text_color(theme.muted_foreground.opacity(0.45))
                    }),
            );
        }
        area = area.child(gutter);
        if self.annotate && (right || !split) {
            let origin = line.new.and_then(|n| self.origins.get(n.checked_sub(1)?));
            let same_run = origin.is_some_and(|cur| prev_visible_oid == Some(&cur.oid));
            let id_prefix = if split && right {
                "origin-r"
            } else {
                "origin-l"
            };
            area = area.child(blame_gutter_cell(
                id_prefix,
                row_idx,
                origin,
                same_run,
                first,
                has_prev_visible,
                owner,
                cx,
            ));
        }
        let slice = &line.text[c.text.clone()];
        let diff_marks: Vec<(Range<usize>, Hsla)> = if marker.show_row_bg() {
            c.marks
                .iter()
                .filter_map(|r| {
                    let (start, end) = (r.start.max(c.text.start), r.end.min(c.text.end));
                    (start < end).then_some((
                        start - c.text.start..end - c.text.start,
                        color.opacity(0.28),
                    ))
                })
                .collect()
        } else {
            Vec::new()
        };
        let sel_mark = sel_range.map(|r| (r, theme.selection));
        let mut search_marks: Vec<(Range<usize>, Hsla)> = Vec::new();
        if !search_matches.is_empty() {
            let start_mi = search_matches.partition_point(|(m_line, _)| *m_line < c.index);
            for (offset, (m_line, m_range)) in search_matches[start_mi..].iter().enumerate() {
                if *m_line != c.index {
                    break;
                }
                let mi = start_mi + offset;
                let s = m_range.start.max(c.text.start);
                let e = m_range.end.min(c.text.end);
                if s < e {
                    let rs = clamp_char_boundary(slice, s - c.text.start);
                    let re = clamp_char_boundary(slice, e - c.text.start);
                    if rs < re {
                        let bg = if mi == search_cursor {
                            theme.warning.opacity(0.55)
                        } else {
                            theme.warning.opacity(0.24)
                        };
                        search_marks.push((rs..re, bg));
                    }
                }
            }
        }
        let syntax_hl = if highlight_syntax && lang != syntax::Lang::Plain {
            let syn_pal = crate::themes::syntax_palette_for(cx);
            match &self.syntax_cache {
                Some((cached_lang, all_toks)) if *cached_lang == lang => all_toks
                    .get(c.index)
                    .map(|toks| syntax::slice_tokens_with_palette(toks, c.text.clone(), syn_pal))
                    .unwrap_or_default(),
                _ => syntax::highlight_line_with_palette(lang, slice, syn_pal),
            }
        } else {
            vec![]
        };
        let merged =
            syntax::merge_highlights_with_search(syntax_hl, &diff_marks, &search_marks, sel_mark);
        let text = StyledText::new(slice.to_owned()).with_highlights(merged);
        let layout_down = text.layout().clone();
        let layout_move = text.layout().clone();
        let seg_start = c.text.start;
        let slice_len = slice.len();
        let slice_owned = slice.to_owned();
        let line_text_word = line.text.clone();
        let o_code_down = owner.clone();
        let o_code_move = owner.clone();
        let lt_code = line_target_for_row;
        let sn_code = line_snippet;
        let code_id = (if right { "diff-code-r" } else { "diff-code-l" }, row_idx);
        let area = if marker.show_sign() {
            area.child(
                div()
                    .w(px(16.))
                    .flex_shrink_0()
                    .text_center()
                    .text_color(color)
                    .when(!marker.show_row_bg() && sign != ' ', |e| {
                        e.font_weight(FontWeight::SEMIBOLD)
                    })
                    .child(if first {
                        sign.to_string()
                    } else {
                        String::new()
                    }),
            )
        } else {
            area.child(
                div()
                    .w(px(3.))
                    .h_full()
                    .flex_shrink_0()
                    .when(sign != ' ', |e| e.bg(color.opacity(0.75))),
            )
            .child(div().w(px(6.)).flex_shrink_0())
        };
        let area = area.child(
            h_flex()
                .id(code_id)
                .flex_1()
                .min_w_0()
                .h_full()
                .pl_1p5()
                .items_center()
                .cursor_text()
                .when(empty_sel_bg, |e| e.bg(theme.selection.opacity(0.65)))
                .on_mouse_down(MouseButton::Left, move |ev: &MouseDownEvent, w, cx| {
                    cx.stop_propagation();
                    let rel = if slice_len == 0 {
                        0
                    } else {
                        let raw_ix = match layout_down.index_for_position(ev.position) {
                            Ok(i) | Err(i) => i,
                        };
                        clamp_char_boundary(&slice_owned, raw_ix)
                    };
                    let offset = seg_start + rel;
                    let clicked = DiffPoint {
                        line_idx,
                        byte_offset: offset,
                    };
                    let sn = sn_code.clone();
                    let full_line = line_text_word.clone();
                    let _ = o_code_down.update(cx, |v, cx| {
                        if let Some(p) = &mut v.git {
                            w.focus(&p.layout.detail_focus, cx);
                            let patch = &mut p.detail.patch;
                            let prev_selected_idx = patch.selected_line.as_ref().map(|s| s.index);
                            if let Some(h) = line_hunk
                                && let Some(pos) = patch.hunks.iter().position(|(id, _)| *id == h)
                            {
                                patch.cursor = pos;
                            }
                            if let Some((left, line_no)) = lt_code {
                                patch.selected_line = Some(SelectedDiffLine {
                                    index: line_idx,
                                    left,
                                    line_no,
                                    snippet: sn,
                                });
                            }
                            if ev.click_count >= 3 {
                                patch.selection = Some(DiffSelection {
                                    side: cell_side,
                                    anchor: DiffPoint {
                                        line_idx,
                                        byte_offset: 0,
                                    },
                                    focus: DiffPoint {
                                        line_idx,
                                        byte_offset: line_len,
                                    },
                                });
                                patch.dragging = false;
                                patch.line_drag = false;
                            } else if ev.click_count == 2 {
                                let wr = word_range_at(&full_line, offset);
                                patch.selection = Some(DiffSelection {
                                    side: cell_side,
                                    anchor: DiffPoint {
                                        line_idx,
                                        byte_offset: wr.start,
                                    },
                                    focus: DiffPoint {
                                        line_idx,
                                        byte_offset: wr.end,
                                    },
                                });
                                patch.dragging = false;
                                patch.line_drag = false;
                            } else if ev.modifiers.shift {
                                let anchor = patch
                                    .selection
                                    .filter(|s| s.side == cell_side)
                                    .map(|s| s.anchor)
                                    .or_else(|| {
                                        prev_selected_idx.map(|idx| DiffPoint {
                                            line_idx: idx,
                                            byte_offset: 0,
                                        })
                                    })
                                    .unwrap_or(clicked);
                                patch.selection = Some(DiffSelection {
                                    side: cell_side,
                                    anchor,
                                    focus: clicked,
                                });
                                patch.dragging = true;
                                patch.line_drag = false;
                            } else {
                                patch.selection = Some(DiffSelection {
                                    side: cell_side,
                                    anchor: clicked,
                                    focus: clicked,
                                });
                                patch.dragging = true;
                                patch.line_drag = false;
                            }
                            cx.notify();
                        }
                    });
                })
                .on_mouse_move(move |ev: &MouseMoveEvent, _, cx| {
                    let drag_state = o_code_move.upgrade().and_then(|v| {
                        let p = v.read(cx).git.as_ref()?;
                        let patch = &p.detail.patch;
                        if !patch.dragging {
                            return None;
                        }
                        let sel = patch.selection?;
                        if sel.side != cell_side {
                            return None;
                        }
                        Some((patch.line_drag, sel.anchor.line_idx))
                    });
                    let Some((line_drag, anchor_line)) = drag_state else {
                        return;
                    };
                    if ev.pressed_button != Some(MouseButton::Left) {
                        let _ = o_code_move.update(cx, |v, cx| v.end_diff_drag(cx));
                        return;
                    }
                    let target = if line_drag {
                        if line_idx >= anchor_line {
                            DiffPoint {
                                line_idx,
                                byte_offset: line_len,
                            }
                        } else {
                            DiffPoint {
                                line_idx,
                                byte_offset: 0,
                            }
                        }
                    } else {
                        let rel = if slice_len == 0 {
                            0
                        } else {
                            let raw_ix = match layout_move.index_for_position(ev.position) {
                                Ok(i) | Err(i) => i,
                            };
                            raw_ix.min(slice_len)
                        };
                        DiffPoint {
                            line_idx,
                            byte_offset: seg_start + rel,
                        }
                    };
                    let _ = o_code_move.update(cx, |v, cx| {
                        if let Some(p) = &mut v.git {
                            let patch = &mut p.detail.patch;
                            let anchor_len = patch
                                .diff
                                .as_ref()
                                .and_then(|d| d.0.get(anchor_line))
                                .map_or(0, |l| l.text.len());
                            if let Some(sel) = &mut patch.selection
                                && sel.side == cell_side
                            {
                                if line_drag {
                                    let new_anchor_off = if line_idx >= sel.anchor.line_idx {
                                        0
                                    } else {
                                        anchor_len
                                    };
                                    if sel.anchor.byte_offset != new_anchor_off
                                        || sel.focus != target
                                    {
                                        sel.anchor.byte_offset = new_anchor_off;
                                        sel.focus = target;
                                        cx.notify();
                                    }
                                } else {
                                    let b = patch
                                        .diff
                                        .as_ref()
                                        .and_then(|d| d.0.get(target.line_idx))
                                        .map(|l| clamp_char_boundary(&l.text, target.byte_offset))
                                        .unwrap_or(0);
                                    let clamped = DiffPoint {
                                        line_idx: target.line_idx,
                                        byte_offset: b,
                                    };
                                    if sel.focus != clamped {
                                        sel.focus = clamped;
                                        cx.notify();
                                    }
                                }
                            }
                        }
                    });
                })
                .child(div().whitespace_nowrap().flex_shrink_0().child(text))
                .when(no_eof, |el| {
                    el.child(
                        div()
                            .ml_2()
                            .flex_shrink_0()
                            .text_size(crate::themes::type_scale(cx).caption)
                            .text_color(theme.muted_foreground.opacity(0.75))
                            .child("〔行尾无换行〕"),
                    )
                }),
        );
        // 双栏模式下右键菜单按格精准绑定（左格→旧版本，右格→新版本）；菜单项全部惰性调用复制命令。
        if let Some((left, ln)) = line_target_for_row {
            let owner_ctx = owner.clone();
            let fp_row = file_path.to_owned();
            let sk_row = side_key_str.to_owned();
            let sn_row = self.line_raw_text(line_idx).unwrap_or_default();
            let has_sel_cell = self.has_selection();
            let sel_unified_signs = self
                .selection
                .is_some_and(|s| s.side == DiffSelSide::Unified)
                && self.selected_has_diff_signs();
            let can_stage_menu = changes_mode && self.can_hunk;
            let can_unstage_menu = changes_mode && self.can_unstage;
            let checked_rows = if changes_mode && !self.gutter_selected.is_empty() {
                Some(self.gutter_selected.clone())
            } else {
                None
            };
            let ctx_id = (if right { "diff-cell-r" } else { "diff-cell-l" }, row_idx);
            area.id(ctx_id)
                .context_menu(move |mut menu, _, _| {
                    let o_note = owner_ctx.clone();
                    let o_copy_sel = owner_ctx.clone();
                    let o_copy_sel_diff = owner_ctx.clone();
                    let o_copy_line = owner_ctx.clone();
                    let o_copy_hunk = owner_ctx.clone();
                    let o_copy_all = owner_ctx.clone();
                    let o_copy_diff = owner_ctx.clone();
                    let o_sel_all = owner_ctx.clone();
                    let o_loc = owner_ctx.clone();
                    let fp_n = fp_row.clone();
                    let sk_n = sk_row.clone();
                    let sn_n = sn_row.clone();
                    let loc_copy = format!("{fp_row}:{ln}");
                    let line_copy = sn_row.clone();
                    if has_sel_cell {
                        let owner_selection = owner_ctx.clone();
                        let fp = fp_row.clone();
                        let sk = sk_row.clone();
                        menu = menu
                            .item(
                                PopupMenuItem::new("批注选中代码…")
                                    .icon(shell::menu_icon("file-pen-line"))
                                    .on_click(move |_, w, cx| {
                                        let _ = owner_selection.update(cx, |v, cx| {
                                            let Some(p) = &v.git else { return };
                                            let Some(file) =
                                                p.detail.row.and_then(|i| p.detail.files.get(i))
                                            else {
                                                return;
                                            };
                                            if file.path.to_string_lossy() != fp
                                                || side_key(&file.side) != sk
                                            {
                                                return;
                                            }
                                            if let Some(sel) =
                                                p.detail.patch.selected_annotation_target()
                                            {
                                                v.open_line_annotation_dialog(
                                                    fp.clone(),
                                                    sk.clone(),
                                                    sel.left,
                                                    sel.line_no,
                                                    sel.snippet,
                                                    None,
                                                    w,
                                                    cx,
                                                );
                                            }
                                        });
                                    }),
                            )
                            .separator();
                    }
                    if let Some(h) = line_hunk
                        && (can_stage_menu || can_unstage_menu)
                    {
                        if can_stage_menu {
                            let o_sh = owner_ctx.clone();
                            let o_dh = owner_ctx.clone();
                            menu = menu
                                .item(
                                    PopupMenuItem::new(format!("暂存当前块 (块 {h})"))
                                        .icon(shell::menu_icon("plus"))
                                        .on_click(move |_, w, cx| {
                                            let _ = o_sh.update(cx, |v, cx| {
                                                v.run_partial_index_op(
                                                    true,
                                                    Selection::Hunk(h),
                                                    w,
                                                    cx,
                                                );
                                            });
                                        }),
                                )
                                .item(
                                    PopupMenuItem::new(format!("丢弃当前块 (块 {h})"))
                                        .icon(shell::menu_icon("undo-2"))
                                        .on_click(move |_, w, cx| {
                                            let _ = o_dh.update(cx, |v, cx| {
                                                v.confirm_discard_selection(
                                                    Selection::Hunk(h),
                                                    w,
                                                    cx,
                                                );
                                            });
                                        }),
                                );
                        } else if can_unstage_menu {
                            let o_uh = owner_ctx.clone();
                            menu = menu.item(
                                PopupMenuItem::new(format!("取消暂存当前块 (块 {h})"))
                                    .icon(shell::menu_icon("minus"))
                                    .on_click(move |_, w, cx| {
                                        let _ = o_uh.update(cx, |v, cx| {
                                            v.run_partial_index_op(
                                                false,
                                                Selection::Hunk(h),
                                                w,
                                                cx,
                                            );
                                        });
                                    }),
                            );
                        }
                        menu = menu.separator();
                    }
                    if let Some(rows) = &checked_rows {
                        let cnt = rows.len();
                        if can_stage_menu {
                            let o_sl = owner_ctx.clone();
                            let o_dl = owner_ctx.clone();
                            let r1 = rows.clone();
                            let r2 = rows.clone();
                            menu = menu
                                .item(
                                    PopupMenuItem::new(format!("暂存已勾选 {cnt} 行"))
                                        .icon(shell::menu_icon("plus"))
                                        .on_click(move |_, w, cx| {
                                            let _ = o_sl.update(cx, |v, cx| {
                                                v.run_partial_index_op(
                                                    true,
                                                    Selection::Lines(r1.clone()),
                                                    w,
                                                    cx,
                                                );
                                            });
                                        }),
                                )
                                .item(
                                    PopupMenuItem::new(format!("丢弃已勾选 {cnt} 行"))
                                        .icon(shell::menu_icon("undo-2"))
                                        .on_click(move |_, w, cx| {
                                            let _ = o_dl.update(cx, |v, cx| {
                                                v.confirm_discard_selection(
                                                    Selection::Lines(r2.clone()),
                                                    w,
                                                    cx,
                                                );
                                            });
                                        }),
                                );
                        } else if can_unstage_menu {
                            let o_ul = owner_ctx.clone();
                            let r1 = rows.clone();
                            menu = menu.item(
                                PopupMenuItem::new(format!("取消暂存已勾选 {cnt} 行"))
                                    .icon(shell::menu_icon("minus"))
                                    .on_click(move |_, w, cx| {
                                        let _ = o_ul.update(cx, |v, cx| {
                                            v.run_partial_index_op(
                                                false,
                                                Selection::Lines(r1.clone()),
                                                w,
                                                cx,
                                            );
                                        });
                                    }),
                            );
                        }
                        menu = menu.separator();
                    }
                    if has_sel_cell {
                        menu = menu.item(
                            PopupMenuItem::new("复制选中内容   ⌘C")
                                .icon(shell::icon("copy"))
                                .on_click(move |_, _, cx| {
                                    let _ = o_copy_sel.update(cx, |v, cx| {
                                        v.copy_diff_selection(false, cx);
                                    });
                                }),
                        );
                        if sel_unified_signs {
                            menu = menu.item(
                                PopupMenuItem::new("复制选中差异（含 +/-）")
                                    .icon(shell::icon("file-diff"))
                                    .on_click(move |_, _, cx| {
                                        let _ = o_copy_sel_diff.update(cx, |v, cx| {
                                            v.copy_diff_selection(true, cx);
                                        });
                                    }),
                            );
                        }
                        menu = menu.separator();
                    }
                    menu = menu.item(
                        PopupMenuItem::new("复制当前行")
                            .icon(shell::icon("copy"))
                            .on_click(move |_, _, cx| {
                                let _ = o_copy_line.update(cx, |v, cx| {
                                    v.copy_with_receipt(
                                        line_copy.clone(),
                                        format!("已复制当前行 (L{ln})"),
                                        cx,
                                    );
                                });
                            }),
                    );
                    if let Some(h) = line_hunk {
                        menu = menu.item(
                            PopupMenuItem::new("复制当前变更块（含 +/-）")
                                .icon(shell::icon("file-diff"))
                                .on_click(move |_, _, cx| {
                                    let _ = o_copy_hunk.update(cx, |v, cx| {
                                        v.copy_diff_hunk(h, cx);
                                    });
                                }),
                        );
                    }
                    menu.item(
                        PopupMenuItem::new("全部复制")
                            .icon(shell::menu_icon("clipboard-copy"))
                            .on_click(move |_, _, cx| {
                                let _ = o_copy_all.update(cx, |v, cx| {
                                    v.copy_diff_all(cx);
                                });
                            }),
                    )
                    .item(
                        PopupMenuItem::new("复制全部差异（含 +/-）")
                            .icon(shell::menu_icon("file-diff"))
                            .on_click(move |_, _, cx| {
                                let _ = o_copy_diff.update(cx, |v, cx| {
                                    v.copy_diff_unified_all(cx);
                                });
                            }),
                    )
                    .item(
                        PopupMenuItem::new("全选   ⌘A")
                            .icon(shell::menu_icon("check"))
                            .on_click(move |_, _, cx| {
                                let _ = o_sel_all.update(cx, |v, cx| {
                                    if let Some(p) = &mut v.git {
                                        let sp = p.detail.patch.layout.is_some_and(|s| s.0);
                                        if p.detail.patch.select_all(sp) {
                                            cx.notify();
                                        }
                                    }
                                });
                            }),
                    )
                    .separator()
                    .item(
                        PopupMenuItem::new(format!(
                            "在此行写批注 ({}{ln})",
                            if left { "旧 L" } else { "L" }
                        ))
                        .icon(shell::menu_icon("file-pen-line"))
                        .on_click(move |_, w, cx| {
                            let _ = o_note.update(cx, |v, cx| {
                                v.open_line_annotation_dialog(
                                    fp_n.clone(),
                                    sk_n.clone(),
                                    left,
                                    ln,
                                    sn_n.clone(),
                                    None,
                                    w,
                                    cx,
                                );
                            });
                        }),
                    )
                    .item(
                        PopupMenuItem::new(format!("复制位置 ({loc_copy})"))
                            .icon(shell::menu_icon("copy"))
                            .on_click(move |_, _, cx| {
                                let _ = o_loc.update(cx, |v, cx| {
                                    v.copy_with_receipt(
                                        loc_copy.clone(),
                                        format!("已复制位置 · {loc_copy}"),
                                        cx,
                                    );
                                });
                            }),
                    )
                    .scrollable(true)
                    .max_h(px(420.))
                })
                .into_any_element()
        } else {
            area.into_any_element()
        }
    }
}

/// 标明每个状态实际比较的两端，未跟踪和根提交从空文件开始。
pub(super) fn captions(side: &Side) -> (String, String) {
    match side {
        Side::Commit { parent, oid } => (
            parent.as_ref().map_or("空树", Oid::short).into(),
            oid.short().into(),
        ),
        Side::Index => ("HEAD".into(), "暂存区".into()),
        Side::Working => ("暂存区".into(), "工作区".into()),
        Side::New => ("未跟踪".into(), "工作区".into()),
        Side::Conflict => ("未合并索引".into(), "工作区".into()),
        Side::TreeToWorking { base } => (format!("检查点 {}", base.short()), "工作树".into()),
    }
}

impl GitPage {
    /// 同步切换制表宽度偏好并使仓库文件预览的词法缓存失效。
    pub(in crate::preview) fn apply_tab_width(&mut self, tab_width: u8) {
        self.detail.patch.apply_tab_width(tab_width);
        self.repo_files.preview_syntax = None;
    }

    /// 拖动分隔条、切换批注侧栏或改变偏好时按可见栏宽重排显示行并维护词法缓存，不重读 Git。
    pub(in crate::preview) fn reflow(
        &mut self,
        show_sign: bool,
        syntax_on: bool,
        tab_width: u8,
        w: &Window,
        cx: &App,
    ) {
        let tw = tab_width.clamp(2, 8);
        if self.mode == GitMode::Files {
            if syntax_on && let Some(path) = &self.repo_files.selected {
                let lang = syntax::Lang::from_path(path);
                if lang != syntax::Lang::Plain
                    && self
                        .repo_files
                        .preview_syntax
                        .as_ref()
                        .is_none_or(|(l, cached_tw, _)| *l != lang || *cached_tw != tw)
                {
                    let expanded: Vec<String> = self
                        .repo_files
                        .preview_lines
                        .iter()
                        .map(|r| expand_tabs(r, tw as usize))
                        .collect();
                    self.repo_files.preview_syntax =
                        Some((lang, tw, Arc::new(syntax::lex_lines(lang, &expanded))));
                }
            }
            return;
        }
        self.detail.patch.apply_tab_width(tw);
        let width =
            self.layout
                .diff_width(self.mode == GitMode::Changes, self.annotations.open, w, cx);
        let split = self.layout.split.unwrap_or(width >= px(548.));
        let show_chk = self.mode == GitMode::Changes
            && (self.detail.patch.can_hunk || self.detail.patch.can_unstage);
        let gutter = if split { 52. } else { 94. }
            + if show_sign { 16. } else { 9. }
            + if show_chk { 18. } else { 0. }
            + if self.detail.patch.annotate {
                BLAME_GUTTER_WIDTH
            } else {
                0.
            };
        let code_px = f32::from(cx.theme().mono_font_size).clamp(10.0, 20.0);
        let usable = f32::from(width) / if split { 2. } else { 1. };
        let cols = if self.layout.wrap {
            ((usable - gutter) / (code_px * 0.62)).max(8.) as usize
        } else {
            0
        };
        self.detail.patch.project(split, self.layout.full, cols);
        if syntax_on && let Some(file) = self.detail.row.and_then(|i| self.detail.files.get(i)) {
            let lang = syntax::Lang::from_path(&file.path);
            self.detail.patch.ensure_syntax_cache(lang);
        }
    }
}

mod render;
#[cfg(test)]
mod tests;
