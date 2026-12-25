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
struct Cell {
    index: usize,
    text: Range<usize>,
    marks: Vec<Range<usize>>,
}

/// 双栏共用一个虚拟列表，删除与新增数量不等时补空侧。
enum Row {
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
fn format_byte_size(bytes: usize) -> String {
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

/// 解析统一差异补丁头 `@@ -old[,count] +new[,count] @@...` 的起始行号。
fn parse_hunk_header_starts(line: &str) -> Option<(usize, usize)> {
    let rest = line.trim_end_matches('\r').strip_prefix("@@ -")?;
    let (old_tok, after_old) = rest.split_once(' ')?;
    let new_tok = after_old.strip_prefix('+')?.split(' ').next()?;
    if !after_old.contains(" @@") {
        return None;
    }
    let old_start = old_tok.split(',').next()?.parse::<usize>().ok()?;
    let new_start = new_tok.split(',').next()?.parse::<usize>().ok()?;
    Some((old_start, new_start))
}

/// 有界解析 Git 统一差异文本，使超大文件的少量变更仍可享受行号、高亮与分块浏览。
fn parse_unified_diff(raw: &str) -> Option<(Comparison, BTreeMap<usize, String>)> {
    if raw.is_empty() || raw.len() > 4 * 1024 * 1024 {
        return None;
    }
    let mut lines: Vec<gitspace_domain::review::Line> = Vec::new();
    let mut hunk_headers: BTreeMap<usize, String> = BTreeMap::new();
    let mut in_hunk = false;
    let mut old_no = 0usize;
    let mut new_no = 0usize;
    let mut group = 0usize;
    let mut in_changed = false;

    for raw_line in raw.lines() {
        let line = raw_line.trim_end_matches('\r');
        if line.starts_with("@@ -") {
            let Some((o, n)) = parse_hunk_header_starts(line) else {
                continue;
            };
            hunk_headers.insert(lines.len(), line.to_owned());
            old_no = o;
            new_no = n;
            in_hunk = true;
            in_changed = false;
            continue;
        }
        if line.starts_with("diff --git ") {
            in_hunk = false;
            in_changed = false;
            continue;
        }
        if !in_hunk {
            continue;
        }
        if line.starts_with('\\') {
            if let Some(last) = lines.last_mut()
                && last.text.ends_with('\n')
            {
                last.text.pop();
            }
            continue;
        }
        if lines.len() >= 50_000 {
            return None;
        }
        let mut chars = line.chars();
        let Some(prefix) = chars.next() else {
            // 某些简化补丁输出可能省略空上下文行的前导空格。
            lines.push(gitspace_domain::review::Line {
                old: Some(old_no),
                new: Some(new_no),
                hunk: None,
                text: "\n".to_owned(),
            });
            old_no += 1;
            new_no += 1;
            in_changed = false;
            continue;
        };
        let body = &line[prefix.len_utf8()..];
        match prefix {
            ' ' => {
                lines.push(gitspace_domain::review::Line {
                    old: Some(old_no),
                    new: Some(new_no),
                    hunk: None,
                    text: format!("{body}\n"),
                });
                old_no += 1;
                new_no += 1;
                in_changed = false;
            }
            '-' => {
                if !in_changed {
                    group += 1;
                    in_changed = true;
                }
                lines.push(gitspace_domain::review::Line {
                    old: Some(old_no),
                    new: None,
                    hunk: Some(group),
                    text: format!("{body}\n"),
                });
                old_no += 1;
            }
            '+' => {
                if !in_changed {
                    group += 1;
                    in_changed = true;
                }
                lines.push(gitspace_domain::review::Line {
                    old: None,
                    new: Some(new_no),
                    hunk: Some(group),
                    text: format!("{body}\n"),
                });
                new_no += 1;
            }
            _ => {
                in_hunk = false;
                in_changed = false;
            }
        }
    }
    if lines.is_empty() || hunk_headers.is_empty() {
        return None;
    }
    Some((Comparison(lines), hunk_headers))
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

type FallbackLinesCache = std::cell::RefCell<Option<(usize, Option<usize>, Arc<Vec<String>>)>>;
type AnchorSidesCache = std::cell::RefCell<Option<(usize, Arc<Vec<String>>, Arc<Vec<String>>)>>;
type InlineSpansCache = std::cell::RefCell<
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
    pub(super) note: String,
    conflict: ConflictView,
    rows: Vec<Row>,
    /// 已通过增量展开按钮打开的半开源码行区间 `[start, end)`（有序不重叠）。
    revealed: Vec<(usize, usize)>,
    pub(super) layout: Option<(bool, bool, usize)>,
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
        }
    }
}

/// 用等宽字体列数切分长行。双宽字符预留两列，字节区间仍指向原显示行。
fn segments(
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
fn merge_revealed(ranges: &mut Vec<(usize, usize)>, start: usize, end: usize) {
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
fn is_revealed(ranges: &[(usize, usize)], idx: usize) -> bool {
    let pos = ranges.partition_point(|&(_, e)| e <= idx);
    ranges.get(pos).is_some_and(|&(s, e)| idx >= s && idx < e)
}

/// 根据变更块内的所有行生成标准 `@@ -old_start,old_count +new_start,new_count @@` 标题与增删计数。
fn format_hunk_header(lines: &[Line], hunk_id: usize) -> (String, usize, usize) {
    let (mut old_min, mut old_cnt, mut new_min, mut new_cnt) = (None, 0usize, None, 0usize);
    let (mut added, mut removed) = (0usize, 0usize);
    for l in lines.iter().filter(|l| l.hunk == Some(hunk_id)) {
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
    let os = old_min.unwrap_or(0);
    let ns = new_min.unwrap_or(0);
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
        Self::build_from_sides_result(reader, h, change, conflict, ignore_ws, tw, sides)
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

    fn build_from_sides_result(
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
    fn selection_range_for_cell(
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
    fn fallback_raw_lines_cached(&self) -> Arc<Vec<String>> {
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
    fn anchor_sides_cached(&self) -> (Arc<Vec<String>>, Arc<Vec<String>>) {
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
            self.reveal_range(line_idx.saturating_sub(3), (line_idx + 4).min(total));
            if let Some((split, full, cols)) = self.layout.take() {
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

    /// 先折叠相同区间，再按连续增删行配对并计算多区间词/字符级高亮。保持原 Git 顺序和各侧绝对行号。
    fn project(&mut self, split: bool, full: bool, cols: usize) {
        if self.layout == Some((split, full, cols)) {
            return;
        }
        self.layout = Some((split, full, cols));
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
        let mut visible = diff.visible(full);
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
    fn selected_annotation_target(&self) -> Option<SelectedDiffLine> {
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
    fn default_annotation_target(&self) -> Option<SelectedDiffLine> {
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
    fn cell(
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
        if show_gutter_check {
            if first && sign != ' ' && (!split || !right || sign == '+') {
                let o_chk = owner.clone();
                let chk_id = (if right { "diff-chk-r" } else { "diff-chk-l" }, row_idx);
                area = area.child(
                    h_flex()
                        .id(chk_id)
                        .w(px(18.))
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
                                    theme.border
                                })
                                .bg(if is_checked_line {
                                    theme.primary
                                } else {
                                    theme.background.opacity(0.6)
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
                area = area.child(div().w(px(18.)).flex_shrink_0());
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
            area = area.child(
                h_flex()
                    .id(ln_elem_id)
                    .flex_shrink_0()
                    .w(px(44.))
                    .h_full()
                    .pr_1()
                    .justify_end()
                    .items_center()
                    .gap(px(3.))
                    .cursor_pointer()
                    .text_size(crate::themes::type_scale(cx).caption)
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
                    .child(
                        n.filter(|_| first)
                            .map(|x| x.to_string())
                            .unwrap_or_default(),
                    ),
            );
        }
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

impl WorkspacePreview {
    /// 由用户显式请求一次行来源（支持已提交、工作区、冲突与暂存区；仅缓存已提交版本）。
    fn toggle_origins(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let Some(p) = &mut self.git else { return };
        if p.checkpoints.active_diff.is_some() {
            return;
        }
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
                let items =
                    LocalWorkspace::with_cancel(db, catalog, cancel).line_origins(&h, &file)?;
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

    /// 结束当前差异文本拖选。
    pub(super) fn end_diff_drag(&mut self, cx: &mut Context<Self>) {
        if let Some(p) = &mut self.git
            && (p.detail.patch.dragging
                || p.detail.patch.line_drag
                || p.detail.patch.fallback_sel.end_drag())
        {
            p.detail.patch.dragging = false;
            p.detail.patch.line_drag = false;
            cx.notify();
        }
    }

    /// 惰性复制指定变更块内容（含 `+/-` 前缀），避免渲染热路径预拷贝。
    pub(super) fn copy_diff_hunk(&mut self, hunk_id: usize, cx: &mut Context<Self>) {
        let extracted = self
            .git
            .as_ref()
            .and_then(|p| p.detail.patch.hunk_text(hunk_id, true));
        let Some(text) = extracted else {
            return;
        };
        let lines = text.lines().count();
        self.copy_with_receipt(text, format!("已复制当前变更块 · {lines} 行"), cx);
    }

    /// 惰性复制完整统一差异文本（含 `+/-` 前缀），避免渲染热路径预拷贝。
    pub(super) fn copy_diff_unified_all(&mut self, cx: &mut Context<Self>) {
        let extracted = self
            .git
            .as_ref()
            .and_then(|p| p.detail.patch.full_diff_text());
        let Some(text) = extracted else {
            return;
        };
        let lines = text.lines().count();
        self.copy_with_receipt(text, format!("已复制全部差异 · {lines} 行"), cx);
    }

    /// 清空差异文本选区（供 `Esc` 调用），返回此前是否存在非空选区。
    pub(in crate::preview) fn clear_diff_selection(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(p) = &mut self.git else {
            return false;
        };
        if p.detail.patch.clear_selection() {
            cx.notify();
            true
        } else {
            false
        }
    }

    /// 复制差异视图中当前选中的文本（或指定模式携带 `+/-` 前缀）。
    pub(super) fn copy_diff_selection(&mut self, with_signs: bool, cx: &mut Context<Self>) -> bool {
        let extracted = self.git.as_ref().and_then(|p| {
            let patch = &p.detail.patch;
            if patch.has_selection() {
                let text = patch.selected_text(with_signs)?;
                let lines = patch.selected_line_count();
                Some((text, lines))
            } else if patch.diff.is_none() && patch.fallback_sel.has_selection() {
                let raw = patch.fallback_raw_lines_cached();
                let text = patch
                    .fallback_sel
                    .selected_text(&raw, patch.tab_width.max(1) as usize)?;
                let lines = patch.fallback_sel.selected_line_count(raw.len());
                Some((text, lines))
            } else {
                None
            }
        });
        let Some((text, lines)) = extracted else {
            return false;
        };
        let chars = text.chars().count();
        let label = if with_signs {
            format!("已复制选中差异 · {lines} 行（{chars} 字符）")
        } else {
            format!("已复制选中内容 · {lines} 行（{chars} 字符）")
        };
        self.copy_with_receipt(text, label, cx);
        true
    }

    /// 全部复制当前差异文件代码（优先新版本全文，全删文件回退旧版本全文，无 diff 时回退 raw/note）。
    pub(super) fn copy_diff_all(&mut self, cx: &mut Context<Self>) {
        let extracted = self
            .git
            .as_ref()
            .and_then(|p| p.detail.patch.full_copy_text());
        let Some((text, kind_label)) = extracted else {
            self.error = Some("当前差异暂无可复制的文本内容".into());
            cx.notify();
            return;
        };
        let lines = text.lines().count();
        let chars = text.chars().count();
        self.copy_with_receipt(
            text,
            format!("已复制{kind_label} · {lines} 行（{chars} 字符）"),
            cx,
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
        let mut panel = self.diff_content(p, cx);
        if p.detail.patch.diff.is_none() || p.detail.row.is_none() {
            panel = self.with_file_annotations(p, panel, cx);
        }
        let Some((row, change)) = p
            .detail
            .row
            .and_then(|i| p.detail.files.get(i).map(|c| (i, c)))
        else {
            return panel;
        };
        if p.mode != GitMode::Changes
            || !matches!(change.side, Side::Working | Side::New | Side::Index)
        {
            return panel;
        }
        let expected = change.clone();
        let checkout = p.query.checkout.clone();
        let staged = change.side == Side::Index;
        // 固定在滚动区下方，不挡住最后一行。点击时核验原检出、行和对比侧。
        panel.child(
            h_flex()
                .w_full()
                .px_2()
                .py_1()
                .flex_shrink_0()
                .gap_2()
                .border_t_1()
                .border_color(cx.theme().border)
                .bg(cx.theme().sidebar)
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child(change.path.display().to_string()),
                )
                .child(
                    Button::new("diff-stage-file")
                        .small()
                        .primary()
                        .disabled(self.git_busy())
                        .icon(shell::icon(if staged { "minus" } else { "plus" }))
                        .label(if staged {
                            "取消暂存此文件"
                        } else {
                            "暂存此文件"
                        })
                        .tooltip("作用于当前整个文件，包含未选中的变更块")
                        .on_click(cx.listener(move |v, _, w, cx| {
                            if v.git.as_ref().is_some_and(|p| {
                                p.query.checkout == checkout
                                    && p.detail.row == Some(row)
                                    && p.detail.files.get(row) == Some(&expected)
                            }) {
                                v.stage_file_row(row, w, cx);
                            }
                        })),
                ),
        )
    }

    /// 差异正文与导航区。暂存动作由外层按当前检出统一装配。
    fn diff_content(&self, p: &GitPage, cx: &Context<Self>) -> Div {
        let mut panel = v_flex()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .overflow_hidden()
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|v, _, _, cx| v.end_diff_drag(cx)),
            )
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(|v, _, _, cx| v.end_diff_drag(cx)),
            );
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
        let ed_rel_path = file.path.clone();
        let reveal_rel_path = file.path.clone();
        let is_deleted = file.code == 'D';
        let count = patch.hunks.len();
        let loading_diff = self.is_loading(Lane::GitDiff);
        let loading_blame = self.is_loading(Lane::GitBlame);
        let bar = shell::toolbar(cx)
            .gap_1()
            .px_2()
            .flex_shrink_0()
            .child(shell::file_type_icon(&file.path, is_deleted, cx))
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
                    .on_click(cx.listener(move |v, _, _, cx| {
                        v.copy_with_receipt(path.clone(), format!("已复制相对路径 · {path}"), cx);
                    })),
            )
            .when(!is_deleted, |bar| {
                bar.child(
                    Button::new("diff-open-editor")
                        .xsmall()
                        .ghost()
                        .icon(shell::icon("code"))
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
            })
            .child(
                Button::new("diff-reveal")
                    .xsmall()
                    .ghost()
                    .icon(shell::icon("folder-open"))
                    .tooltip(if is_deleted {
                        "在访达中显示所在目录"
                    } else {
                        "在访达中显示"
                    })
                    .on_click(cx.listener(move |v, _, _, cx| {
                        if let Some(abs) = v.resolve_checkout_path(&reveal_rel_path) {
                            v.reveal_path_in_finder(abs, cx);
                        }
                    })),
            )
            .when(patch.diff.is_none() && patch.has_full_copy_text(), |bar| {
                bar.child(
                    Button::new("diff-fallback-copy-all")
                        .xsmall()
                        .ghost()
                        .icon(shell::icon("clipboard-copy"))
                        .label("全部复制")
                        .tooltip("复制当前全部文本内容")
                        .on_click(cx.listener(|v, _, _, cx| v.copy_diff_all(cx))),
                )
            })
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
                            .disabled(self.git_busy())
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
            let fb_lines = patch.fallback_raw_lines_cached();
            let fb_count = fb_lines.len();
            let code_size = cx.theme().mono_font_size;
            let code_px = f32::from(code_size).clamp(10.0, 20.0);
            let row_h = px((code_px * 1.65).round().max(18.0));
            let owner_fb = cx.weak_entity();
            return panel
                .when(patch.fallback_sel.has_selection(), |pl| {
                    let cnt = patch.fallback_sel.selected_line_count(fb_count);
                    pl.child(
                        h_flex()
                            .h(px(28.))
                            .px_2()
                            .gap_1()
                            .bg(cx.theme().muted.opacity(0.6))
                            .child(
                                Button::new("fb-copy-sel")
                                    .xsmall()
                                    .primary()
                                    .icon(shell::icon("copy").size(px(12.)))
                                    .label(if cnt > 1 {
                                        format!("复制选中 ({cnt} 行)")
                                    } else {
                                        "复制选中".to_owned()
                                    })
                                    .on_click(cx.listener(|v, _, _, cx| {
                                        v.copy_diff_selection(false, cx);
                                    })),
                            ),
                    )
                })
                .child(
                    uniform_list(
                        "diff-fallback",
                        fb_count,
                        cx.processor(move |v, range: std::ops::Range<usize>, _, cx| {
                            let Some(p) = &v.git else { return vec![] };
                            let sel = &p.detail.patch.fallback_sel;
                            let theme = cx.theme();
                            range
                                .filter_map(|i| {
                                    let raw = fb_lines.get(i)?;
                                    let disp = expand_tabs(
                                        raw,
                                        v.ui_state.git_tab_width.clamp(2, 8) as usize,
                                    );
                                    let (hl_range, empty_bg) =
                                        sel.selection_range_for_line(i, &disp);
                                    let hl = hl_range
                                        .map(|r| {
                                            vec![(
                                                r,
                                                HighlightStyle {
                                                    background_color: Some(theme.selection),
                                                    ..Default::default()
                                                },
                                            )]
                                        })
                                        .unwrap_or_default();
                                    let styled = StyledText::new(disp.clone()).with_highlights(hl);
                                    let layout_down = styled.layout().clone();
                                    let layout_move = styled.layout().clone();
                                    let disp_len = disp.len();
                                    let disp_owned = disp.clone();
                                    let fb_add = disp.starts_with('+') && !disp.starts_with("+++");
                                    let fb_del = disp.starts_with('-') && !disp.starts_with("---");
                                    let fb_hdr = disp.starts_with("@@");
                                    let fb_fg = if fb_add {
                                        Some(theme.success)
                                    } else if fb_del {
                                        Some(theme.danger)
                                    } else if fb_hdr {
                                        Some(theme.muted_foreground)
                                    } else {
                                        None
                                    };
                                    let fb_bg = if empty_bg {
                                        Some(theme.selection.opacity(0.65))
                                    } else if fb_add {
                                        Some(theme.success.opacity(if theme.is_dark() {
                                            0.12
                                        } else {
                                            0.09
                                        }))
                                    } else if fb_del {
                                        Some(theme.danger.opacity(if theme.is_dark() {
                                            0.12
                                        } else {
                                            0.09
                                        }))
                                    } else if fb_hdr {
                                        Some(theme.muted.opacity(0.55))
                                    } else {
                                        None
                                    };
                                    let o_d = owner_fb.clone();
                                    let o_m = owner_fb.clone();
                                    Some(
                                        h_flex()
                                            .id(("fb-row", i))
                                            .h(row_h)
                                            .px_2()
                                            .items_center()
                                            .cursor_text()
                                            .font_family(theme.mono_font_family.clone())
                                            .text_size(code_size)
                                            .line_height(row_h)
                                            .when_some(fb_bg, |e, c| e.bg(c))
                                            .when_some(fb_fg, |e, c| e.text_color(c))
                                            .on_mouse_down(
                                                MouseButton::Left,
                                                move |ev: &MouseDownEvent, w, cx| {
                                                    cx.stop_propagation();
                                                    let rel = if disp_len == 0 {
                                                        0
                                                    } else {
                                                        let raw_ix = match layout_down
                                                            .index_for_position(ev.position)
                                                        {
                                                            Ok(k) | Err(k) => k,
                                                        };
                                                        clamp_char_boundary(&disp_owned, raw_ix)
                                                    };
                                                    let pt = DiffPoint {
                                                        line_idx: i,
                                                        byte_offset: rel,
                                                    };
                                                    let _ = o_d.update(cx, |v, cx| {
                                                        if let Some(p) = &mut v.git {
                                                            w.focus(&p.layout.detail_focus, cx);
                                                            let fs =
                                                                &mut p.detail.patch.fallback_sel;
                                                            fs.selected_line = Some(i);
                                                            if ev.click_count >= 3 {
                                                                fs.selection = Some((
                                                                    DiffPoint {
                                                                        line_idx: i,
                                                                        byte_offset: 0,
                                                                    },
                                                                    DiffPoint {
                                                                        line_idx: i,
                                                                        byte_offset: disp_len,
                                                                    },
                                                                ));
                                                                fs.dragging = false;
                                                            } else if ev.click_count == 2 {
                                                                let wr =
                                                                    word_range_at(&disp_owned, rel);
                                                                fs.selection = Some((
                                                                    DiffPoint {
                                                                        line_idx: i,
                                                                        byte_offset: wr.start,
                                                                    },
                                                                    DiffPoint {
                                                                        line_idx: i,
                                                                        byte_offset: wr.end,
                                                                    },
                                                                ));
                                                                fs.dragging = false;
                                                            } else if ev.modifiers.shift {
                                                                let anchor = fs
                                                                    .selection
                                                                    .map(|(a, _)| a)
                                                                    .unwrap_or(pt);
                                                                fs.selection = Some((anchor, pt));
                                                                fs.dragging = true;
                                                            } else {
                                                                fs.selection = Some((pt, pt));
                                                                fs.dragging = true;
                                                            }
                                                            cx.notify();
                                                        }
                                                    });
                                                },
                                            )
                                            .on_mouse_move(move |ev: &MouseMoveEvent, _, cx| {
                                                let dragging = o_m.upgrade().is_some_and(|v| {
                                                    v.read(cx).git.as_ref().is_some_and(|p| {
                                                        p.detail.patch.fallback_sel.dragging
                                                    })
                                                });
                                                if !dragging {
                                                    return;
                                                }
                                                if ev.pressed_button != Some(MouseButton::Left) {
                                                    let _ =
                                                        o_m.update(cx, |v, cx| v.end_diff_drag(cx));
                                                    return;
                                                }
                                                let rel = if disp_len == 0 {
                                                    0
                                                } else {
                                                    let raw_ix = match layout_move
                                                        .index_for_position(ev.position)
                                                    {
                                                        Ok(k) | Err(k) => k,
                                                    };
                                                    raw_ix.min(disp_len)
                                                };
                                                let pt = DiffPoint {
                                                    line_idx: i,
                                                    byte_offset: rel,
                                                };
                                                let _ = o_m.update(cx, |v, cx| {
                                                    if let Some(p) = &mut v.git {
                                                        let fs = &mut p.detail.patch.fallback_sel;
                                                        if let Some((_, focus)) = &mut fs.selection
                                                            && *focus != pt
                                                        {
                                                            *focus = pt;
                                                            cx.notify();
                                                        }
                                                    }
                                                });
                                            })
                                            .child(div().whitespace_nowrap().child(styled)),
                                    )
                                })
                                .collect()
                        }),
                    )
                    .flex_1()
                    .min_h_0(),
                );
        }
        let versions = if file.side == Side::Conflict {
            patch.note.clone()
        } else {
            let (l, r) = captions(&file.side);
            format!("{l}  →  {r}")
        };
        let marker = DiffMarkerStyle::from_key(&self.ui_state.git_diff_marker_style);
        let owner_marker = cx.weak_entity();
        let co_rel = p.query.checkout.relative_path.display().to_string();
        let cur_file_path = file.path.display().to_string();
        let cur_side_key = side_key(&file.side);
        let checkout_notes: Vec<gitspace_workspace::GitLineAnnotation> = p
            .annotations
            .items
            .iter()
            .filter(|n| n.checkout_rel == co_rel)
            .cloned()
            .collect();
        // 严格按 side_key 隔离，避免工作区批注串到暂存区或历史提交差异视图。
        let file_notes: Vec<gitspace_workspace::GitLineAnnotation> = checkout_notes
            .iter()
            .filter(|n| n.file_path == cur_file_path && n.side_key == cur_side_key)
            .cloned()
            .collect();
        let (old_side_raw, new_side_raw) = if !file_notes.is_empty() && !patch.hunk_only {
            patch.anchor_sides_cached()
        } else {
            (Arc::new(Vec::new()), Arc::new(Vec::new()))
        };
        let old_refs: Vec<&str> = old_side_raw.iter().map(String::as_str).collect();
        let new_refs: Vec<&str> = new_side_raw.iter().map(String::as_str).collect();
        let compute_anchor = |note: &gitspace_workspace::GitLineAnnotation| -> AnchorStatus {
            let side_lines = if note.left { &old_refs } else { &new_refs };
            if side_lines.is_empty() {
                return AnchorStatus::Exact(note.line_no);
            }
            if !note.line_text.is_empty() {
                relocate_anchor(
                    note.line_no,
                    &note.line_text,
                    note.context_before.as_deref(),
                    note.context_after.as_deref(),
                    side_lines,
                )
            } else {
                // 兼容 v1 批注（无 line_text）：按 snippet 去首尾空白进行保守唯一匹配。
                let sn = note.snippet.trim();
                if sn.is_empty() {
                    return AnchorStatus::Exact(note.line_no);
                }
                if note.line_no >= 1
                    && note.line_no <= side_lines.len()
                    && side_lines[note.line_no - 1].trim() == sn
                {
                    return AnchorStatus::Exact(note.line_no);
                }
                let mut hits = side_lines
                    .iter()
                    .enumerate()
                    .filter_map(|(i, l)| (l.trim() == sn).then_some(i + 1));
                match (hits.next(), hits.next()) {
                    (Some(at), None) => AnchorStatus::Shifted(at),
                    _ => AnchorStatus::Orphaned,
                }
            }
        };
        let file_note_statuses: Vec<(gitspace_workspace::GitLineAnnotation, AnchorStatus)> =
            file_notes
                .iter()
                .map(|n| (n.clone(), compute_anchor(n)))
                .collect();
        let open_note_count = file_notes.iter().filter(|n| !n.resolved).count();
        let mut anno_map_raw: BTreeMap<(bool, usize), (bool, usize)> = BTreeMap::new();
        for (n, status) in &file_note_statuses {
            let Some(ln) = (match status {
                AnchorStatus::Exact(at) | AnchorStatus::Shifted(at) => Some(*at),
                AnchorStatus::Orphaned => None,
            }) else {
                continue;
            };
            let entry = anno_map_raw.entry((n.left, ln)).or_insert((false, 0));
            entry.0 |= !n.resolved;
            entry.1 += 1;
        }
        let anno_map = Arc::new(anno_map_raw);
        let quick_anno_target = patch.default_annotation_target();
        let quick_anno_label = match &patch.selected_line {
            _ if patch.has_selection() => "批注选中代码".to_owned(),
            Some(sel) => format!("写批注 L{}", sel.line_no),
            None => "写批注".to_owned(),
        };
        let quick_fp = cur_file_path.clone();
        let quick_sk = cur_side_key.clone();
        let has_sel = patch.has_selection();
        let sel_line_count = if has_sel {
            patch.selected_line_count()
        } else {
            0
        };
        let copy_sel_label = if sel_line_count > 1 {
            format!("复制选中 ({sel_line_count} 行)")
        } else {
            "复制选中".to_owned()
        };

        let show_gutter_check = p.mode == GitMode::Changes && (patch.can_hunk || patch.can_unstage);
        let checked_count = patch.gutter_selected.len();
        let changes_mode_flag = p.mode == GitMode::Changes;
        let current_row_for_reload = p.detail.row;
        let owner_more = cx.weak_entity();
        panel = panel.child(
            h_flex()
                .px_2()
                .h(px(30.))
                .flex_shrink_0()
                .gap_1()
                .overflow_hidden()
                .bg(cx.theme().muted.opacity(0.6))
                .text_xs()
                .text_color(cx.theme().muted_foreground)
                .child(
                    div()
                        .id("diff-from")
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .child(versions),
                )
                .when(patch.hunk_only, |bar| {
                    let note_tip = patch.note.clone();
                    bar.child(
                        div()
                            .id("diff-hunk-only-badge")
                            .flex_shrink_0()
                            .tooltip(move |w, cx| {
                                gpui_kit::component::tooltip::Tooltip::new(note_tip.clone())
                                    .build(w, cx)
                            })
                            .child(shell::badge("大文件", shell::Tone::Neutral, cx)),
                    )
                })
                .when(has_sel, |bar| {
                    bar.child(
                        Button::new("diff-copy-sel")
                            .xsmall()
                            .primary()
                            .icon(shell::icon("copy").size(px(12.)))
                            .label(copy_sel_label.clone())
                            .tooltip("复制当前选中内容   ⌘C")
                            .on_click(cx.listener(|v, _, _, cx| {
                                v.copy_diff_selection(false, cx);
                            })),
                    )
                })
                .child(
                    shell::tool("diff-find-toggle", "search", "差异内查找   ⌘F")
                        .xsmall()
                        .when(p.diff_find.open, Button::primary)
                        .on_click(cx.listener(|v, _, w, cx| {
                            if v.git.as_ref().is_some_and(|p| p.diff_find.open) {
                                v.close_diff_find(w, cx);
                            } else {
                                v.open_diff_find(w, cx);
                            }
                        })),
                )
                .when_some(quick_anno_target, |bar, tgt| {
                    bar.child(
                        Button::new("diff-add-note")
                            .xsmall()
                            .ghost()
                            .icon(shell::icon("file-pen-line").size(px(12.)))
                            .tooltip(quick_anno_label.clone())
                            .on_click(cx.listener(move |v, _, w, cx| {
                                v.open_line_annotation_dialog(
                                    quick_fp.clone(),
                                    quick_sk.clone(),
                                    tgt.left,
                                    tgt.line_no,
                                    tgt.snippet.clone(),
                                    None,
                                    w,
                                    cx,
                                );
                            })),
                    )
                })
                .child(
                    Button::new("diff-toggle-notes")
                        .xsmall()
                        .when(p.annotations.open, Button::primary)
                        .when(!p.annotations.open, Button::ghost)
                        .icon(shell::icon("list-checks").size(px(12.)))
                        .label(if open_note_count > 0 {
                            format!("批注 {open_note_count}")
                        } else {
                            "批注".to_owned()
                        })
                        .tooltip("展开或收起代码批注侧栏")
                        .on_click(cx.listener(|v, _, _, cx| {
                            if let Some(p) = &mut v.git {
                                p.annotations.open = !p.annotations.open;
                                p.detail.patch.layout = None;
                                cx.notify();
                            }
                        })),
                )
                .when(
                    file.side != Side::New
                        && file.code != 'D'
                        && patch
                            .diff
                            .as_ref()
                            .is_some_and(|c| c.0.iter().any(|l| l.new.is_some())),
                    |bar| {
                        let cp_active = p.checkpoints.active_diff.is_some();
                        bar.child(
                            Button::new("annotate")
                                .xsmall()
                                .when(patch.annotate && !cp_active, Button::primary)
                                .when(!patch.annotate || cp_active, Button::ghost)
                                .icon(shell::icon("user-round-search"))
                                .label("Blame")
                                .tooltip(if cp_active {
                                    "检查点对比暂不支持逐行 Blame"
                                } else {
                                    "显示或隐藏逐行提交信息（Blame），悬停看详情、点击跳提交"
                                })
                                .disabled(self.git_busy() || cp_active)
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
                            .tooltip("查看此文件的完整提交历史（追踪重命名）")
                            .disabled(self.git_busy())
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
                                .disabled(self.git_busy())
                                .on_click(cx.listener(move |v, _, w, cx| {
                                    v.resolve_conflict_side(p_ours.clone(), "ours", w, cx);
                                })),
                        )
                        .child(
                            Button::new("conflict-theirs")
                                .xsmall()
                                .outline()
                                .label("采用对方侧")
                                .disabled(self.git_busy())
                                .on_click(cx.listener(move |v, _, w, cx| {
                                    v.resolve_conflict_side(p_theirs.clone(), "theirs", w, cx);
                                })),
                        )
                        .child(
                            Button::new("conflict-edit")
                                .xsmall()
                                .primary()
                                .label("手工编辑冲突")
                                .disabled(self.git_busy())
                                .on_click(cx.listener(move |v, _, w, cx| {
                                    v.open_conflict_editor(p_edit.clone(), w, cx);
                                })),
                        )
                    },
                )
                .child(
                    Button::new("diff-ignore-ws")
                        .xsmall()
                        .when(p.layout.ignore_ws, Button::primary)
                        .when(!p.layout.ignore_ws, Button::ghost)
                        .label("-w")
                        .tooltip("忽略空白字符差异 (-w)；开启后暂停分块/行级暂存与丢弃")
                        .on_click(cx.listener(move |v, _, w, cx| {
                            if let Some(p) = &mut v.git {
                                p.layout.ignore_ws = !p.layout.ignore_ws;
                                p.detail.patch.gutter_selected.clear();
                                p.detail.patch.gutter_last_line = None;
                            }
                            let cur_conflict = v
                                .git
                                .as_ref()
                                .map_or_else(ConflictView::default, |p| p.detail.patch.conflict);
                            if let Some(row) = current_row_for_reload {
                                v.load_patch(row, cur_conflict, w, cx);
                            } else {
                                cx.notify();
                            }
                        })),
                )
                .when(
                    !p.layout.full && !patch.hunk_only && patch.has_revealed(),
                    |bar| {
                        bar.child(
                            shell::tool(
                                "collapse-revealed",
                                "fold-vertical",
                                "收起已手动展开的上下文",
                            )
                            .xsmall()
                            .on_click(cx.listener(|v, _, _, cx| {
                                if let Some(p) = &mut v.git {
                                    p.detail.patch.clear_revealed();
                                    cx.notify();
                                }
                            })),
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
                            p.detail.patch.clear_selection();
                            v.persist_ui_state(cx);
                            cx.notify();
                        }
                    })),
                )
                .when(!patch.hunk_only, |bar| {
                    bar.child(
                        shell::tool(
                            "full-diff",
                            if p.layout.full {
                                "fold-vertical"
                            } else {
                                "unfold-vertical"
                            },
                            "折叠或展开全部未修改行",
                        )
                        .xsmall()
                        .on_click(cx.listener(|v, _, _, cx| {
                            if let Some(p) = &mut v.git {
                                p.layout.full = !p.layout.full;
                                p.detail.patch.clear_revealed();
                                p.detail.patch.layout = None;
                                v.persist_ui_state(cx);
                                cx.notify();
                            }
                        })),
                    )
                })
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
                )
                .child(
                    Button::new("diff-more-opts")
                        .xsmall()
                        .ghost()
                        .icon(shell::icon("sliders-horizontal").size(px(12.)))
                        .tooltip("更多差异选项（复制与增删标记样式）")
                        .dropdown_menu(move |mut menu, _, _| {
                            let o_all = owner_more.clone();
                            let o_diff = owner_more.clone();
                            menu = menu
                                .item(
                                    PopupMenuItem::new("复制全部代码")
                                        .icon(shell::menu_icon("clipboard-copy"))
                                        .on_click(move |_, _, cx| {
                                            let _ = o_all.update(cx, |v, cx| {
                                                v.copy_diff_all(cx);
                                            });
                                        }),
                                )
                                .item(
                                    PopupMenuItem::new("复制全部差异（含 +/-）")
                                        .icon(shell::menu_icon("file-diff"))
                                        .on_click(move |_, _, cx| {
                                            let _ = o_diff.update(cx, |v, cx| {
                                                v.copy_diff_unified_all(cx);
                                            });
                                        }),
                                )
                                .separator();
                            for opt in [
                                DiffMarkerStyle::Both,
                                DiffMarkerStyle::ColorOnly,
                                DiffMarkerStyle::SignOnly,
                            ] {
                                let owner = owner_marker.clone();
                                menu = menu.item(
                                    PopupMenuItem::new(opt.label())
                                        .checked(marker == opt)
                                        .on_click(move |_, _, cx| {
                                            let _ = owner.update(cx, |v, cx| {
                                                v.ui_state.git_diff_marker_style =
                                                    opt.as_key().into();
                                                v.persist_ui_state(cx);
                                                cx.notify();
                                            });
                                        }),
                                );
                            }
                            menu
                        }),
                ),
        );
        if show_gutter_check && checked_count > 0 {
            let checked_snapshot = patch.gutter_selected.clone();
            let r_stage = checked_snapshot.clone();
            let r_discard = checked_snapshot;
            panel = panel.child(
                h_flex()
                    .h(px(30.))
                    .px_2()
                    .gap_1p5()
                    .flex_shrink_0()
                    .items_center()
                    .bg(cx.theme().primary.opacity(0.08))
                    .border_b_1()
                    .border_color(cx.theme().primary.opacity(0.28))
                    .child(
                        div()
                            .text_xs()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(cx.theme().primary)
                            .child(format!("已勾选 {checked_count} 行")),
                    )
                    .when(patch.can_hunk, |bar| {
                        let rs = r_stage.clone();
                        let rd = r_discard.clone();
                        bar.child(
                            Button::new("gutter-stage-lines")
                                .xsmall()
                                .primary()
                                .icon(shell::icon("plus").size(px(11.)))
                                .label("暂存已选行")
                                .disabled(self.git_busy())
                                .on_click(cx.listener(move |v, _, w, cx| {
                                    v.run_partial_index_op(
                                        true,
                                        Selection::Lines(rs.clone()),
                                        w,
                                        cx,
                                    );
                                })),
                        )
                        .child(
                            Button::new("gutter-discard-lines")
                                .xsmall()
                                .danger()
                                .icon(shell::icon("undo-2").size(px(11.)))
                                .label("丢弃已选行")
                                .disabled(self.git_busy())
                                .on_click(cx.listener(move |v, _, w, cx| {
                                    v.confirm_discard_selection(
                                        Selection::Lines(rd.clone()),
                                        w,
                                        cx,
                                    );
                                })),
                        )
                    })
                    .when(patch.can_unstage, |bar| {
                        let ru = r_stage.clone();
                        bar.child(
                            Button::new("gutter-unstage-lines")
                                .xsmall()
                                .primary()
                                .icon(shell::icon("minus").size(px(11.)))
                                .label("取消暂存已选行")
                                .disabled(self.git_busy())
                                .on_click(cx.listener(move |v, _, w, cx| {
                                    v.run_partial_index_op(
                                        false,
                                        Selection::Lines(ru.clone()),
                                        w,
                                        cx,
                                    );
                                })),
                        )
                    })
                    .child(div().flex_1())
                    .child(
                        Button::new("gutter-clear-lines")
                            .xsmall()
                            .ghost()
                            .label("清空勾选")
                            .on_click(cx.listener(|v, _, _, cx| {
                                if let Some(p) = &mut v.git {
                                    p.detail.patch.gutter_selected.clear();
                                    p.detail.patch.gutter_last_line = None;
                                    cx.notify();
                                }
                            })),
                    ),
            );
        }
        if p.diff_find.open {
            let match_count = p.diff_find.matches.len();
            let count_label = if match_count == 0 {
                "0 / 0".to_owned()
            } else {
                format!("{} / {match_count}", p.diff_find.cursor + 1)
            };
            panel = panel.child(
                h_flex()
                    .h(px(32.))
                    .px_2()
                    .gap_1p5()
                    .flex_shrink_0()
                    .items_center()
                    .bg(shell::pane_bg(cx))
                    .border_b_1()
                    .border_color(cx.theme().border.opacity(0.6))
                    .child(
                        shell::icon("search")
                            .size(px(13.))
                            .text_color(cx.theme().muted_foreground),
                    )
                    .child(
                        div()
                            .w(px(220.))
                            .child(Input::new(&p.diff_find.input).xsmall()),
                    )
                    .child(
                        div()
                            .min_w(px(46.))
                            .text_center()
                            .font_family(cx.theme().mono_font_family.clone())
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child(count_label),
                    )
                    .child(
                        Button::new("diff-find-prev")
                            .xsmall()
                            .ghost()
                            .disabled(match_count == 0)
                            .icon(shell::icon("chevron-up").size(px(12.)))
                            .tooltip("上一处匹配   Shift+Enter")
                            .on_click(cx.listener(|v, _, _, cx| v.step_diff_find(false, cx))),
                    )
                    .child(
                        Button::new("diff-find-next")
                            .xsmall()
                            .ghost()
                            .disabled(match_count == 0)
                            .icon(shell::icon("chevron-down").size(px(12.)))
                            .tooltip("下一处匹配   Enter")
                            .on_click(cx.listener(|v, _, _, cx| v.step_diff_find(true, cx))),
                    )
                    .child(div().flex_1())
                    .child(
                        shell::tool("diff-find-close", "x", "关闭查找   Esc")
                            .xsmall()
                            .on_click(cx.listener(|v, _, w, cx| {
                                v.close_diff_find(w, cx);
                            })),
                    ),
            );
        }
        let wide = !p.layout.wrap;
        let lang = syntax::Lang::from_path(&file.path);
        let syntax_on = self.ui_state.git_syntax_highlight;
        let code_size = cx.theme().mono_font_size;
        let code_px = f32::from(code_size).clamp(10.0, 20.0);
        let row_h = px((code_px * 1.65).round().max(18.0));
        let blame_w = if patch.annotate {
            BLAME_GUTTER_WIDTH
        } else {
            0.
        };
        let chk_w = if show_gutter_check { 18. } else { 0. };
        let width = px(
            ((patch.widest as f32 * (code_px * 0.64) + 220. + blame_w + chk_w)
                * if split { 2. } else { 1. })
            .min(1_000_000.),
        );
        let total_diff_lines = patch.diff.as_ref().map_or(0, |d| d.0.len());
        let anno_map_list = anno_map.clone();
        let fp_list = cur_file_path.clone();
        let sk_list = cur_side_key.clone();
        let busy_now = self.git_busy();
        let list = uniform_list(
            "git-patch",
            patch.rows.len(),
            cx.processor(move |v, range: std::ops::Range<usize>, _, cx| {
                let Some(p) = &v.git else { return vec![] };
                let patch = &p.detail.patch;
                let search_matches = p.diff_find.matches.as_slice();
                let search_cursor = p.diff_find.cursor;
                range
                    .filter_map(|i| {
                        let (prev_visible_oid, has_prev_visible) = match i
                            .checked_sub(1)
                            .and_then(|k| patch.rows.get(k))
                        {
                            Some(Row::Code(pl, pr)) => {
                                let prev_cell = if split {
                                    pr.as_ref()
                                } else {
                                    pl.as_ref().or(pr.as_ref())
                                };
                                let oid = prev_cell
                                    .and_then(|c| patch.diff.as_ref()?.0.get(c.index))
                                    .and_then(|l| l.new)
                                    .and_then(|n| patch.origins.get(n.checked_sub(1)?))
                                    .map(|o| &o.oid);
                                (oid, true)
                            }
                            Some(Row::Fold(..) | Row::HunkHeader { .. }) | None => (None, false),
                        };
                        let mut row = h_flex()
                            .h(row_h)
                            .w_full()
                            .when(wide, |e| e.min_w(width))
                            .font_family(cx.theme().mono_font_family.clone())
                            .text_size(code_size)
                            .line_height(row_h);
                        let mut line_target: Option<SelectedDiffLine> = None;
                        match patch.rows.get(i)? {
                            Row::HunkHeader {
                                hunk_id,
                                label,
                                added: h_add,
                                removed: h_rem,
                            } => {
                                let hid = *hunk_id;
                                row = row.child(
                                    h_flex()
                                        .w_full()
                                        .h_full()
                                        .pl_3()
                                        .pr_2()
                                        .gap_1p5()
                                        .items_center()
                                        .bg(cx.theme().muted.opacity(0.6))
                                        .border_y_1()
                                        .border_color(cx.theme().border.opacity(0.55))
                                        .font_family(cx.theme().mono_font_family.clone())
                                        .text_xs()
                                        .text_color(cx.theme().muted_foreground)
                                        .child(shell::icon("code").size(px(12.)).flex_shrink_0())
                                        .child(
                                            div()
                                                .min_w_0()
                                                .flex_1()
                                                .truncate()
                                                .child(label.clone()),
                                        )
                                        .when(*h_add > 0 || *h_rem > 0, |hdr| {
                                            hdr.child(
                                                div()
                                                    .flex_shrink_0()
                                                    .text_color(cx.theme().success)
                                                    .child(format!("+{h_add}")),
                                            )
                                            .child(
                                                div()
                                                    .flex_shrink_0()
                                                    .text_color(cx.theme().danger)
                                                    .child(format!("−{h_rem}")),
                                            )
                                        })
                                        .when_some(hid, |hdr, h| {
                                            hdr.when(changes_mode_flag && patch.can_hunk, |hdr| {
                                                hdr.child(
                                                    Button::new(("hk-stage", i))
                                                        .xsmall()
                                                        .outline()
                                                        .label("暂存块")
                                                        .disabled(busy_now)
                                                        .on_click(cx.listener(
                                                            move |v, _, w, cx| {
                                                                v.run_partial_index_op(
                                                                    true,
                                                                    Selection::Hunk(h),
                                                                    w,
                                                                    cx,
                                                                );
                                                            },
                                                        )),
                                                )
                                                .child(
                                                    Button::new(("hk-discard", i))
                                                        .xsmall()
                                                        .ghost()
                                                        .label("丢弃块")
                                                        .disabled(busy_now)
                                                        .on_click(cx.listener(
                                                            move |v, _, w, cx| {
                                                                v.confirm_discard_selection(
                                                                    Selection::Hunk(h),
                                                                    w,
                                                                    cx,
                                                                );
                                                            },
                                                        )),
                                                )
                                            })
                                            .when(changes_mode_flag && patch.can_unstage, |hdr| {
                                                hdr.child(
                                                    Button::new(("hk-unstage", i))
                                                        .xsmall()
                                                        .outline()
                                                        .label("取消暂存块")
                                                        .disabled(busy_now)
                                                        .on_click(cx.listener(
                                                            move |v, _, w, cx| {
                                                                v.run_partial_index_op(
                                                                    false,
                                                                    Selection::Hunk(h),
                                                                    w,
                                                                    cx,
                                                                );
                                                            },
                                                        )),
                                                )
                                            })
                                            .child(
                                                Button::new(("hk-copy", i))
                                                    .xsmall()
                                                    .ghost()
                                                    .icon(shell::icon("copy").size(px(11.)))
                                                    .tooltip("复制此变更块（含 +/-）")
                                                    .on_click(cx.listener(move |v, _, _, cx| {
                                                        v.copy_diff_hunk(h, cx);
                                                    })),
                                            )
                                        }),
                                );
                            }
                            Row::Fold(start, end) => {
                                let start = *start;
                                let end = *end;
                                let fold_cnt = end.saturating_sub(start);
                                if fold_cnt <= 25 {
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
                                            .child(format!("展开 {fold_cnt} 行未更改代码"))
                                            .on_click(cx.listener(move |v, _, _, cx| {
                                                if let Some(p) = &mut v.git {
                                                    p.detail.patch.reveal_range(start, end);
                                                    cx.notify();
                                                }
                                            })),
                                    );
                                } else {
                                    row = row.child(
                                        h_flex()
                                            .id(("fold-bar", i))
                                            .size_full()
                                            .px_3()
                                            .gap_2()
                                            .items_center()
                                            .bg(cx.theme().muted.opacity(0.7))
                                            .border_y_1()
                                            .border_color(cx.theme().border.opacity(0.6))
                                            .text_color(cx.theme().muted_foreground)
                                            .text_xs()
                                            .when(start > 0, |bar| {
                                                bar.child(
                                                    Button::new(("fold-down", i))
                                                        .xsmall()
                                                        .ghost()
                                                        .label("↓ 展开上 20 行")
                                                        .on_click(cx.listener(
                                                            move |v, _, _, cx| {
                                                                if let Some(p) = &mut v.git {
                                                                    p.detail.patch.reveal_range(
                                                                        start,
                                                                        (start + 20).min(end),
                                                                    );
                                                                    cx.notify();
                                                                }
                                                            },
                                                        )),
                                                )
                                            })
                                            .child(
                                                Button::new(("fold-all", i))
                                                    .xsmall()
                                                    .ghost()
                                                    .icon(
                                                        shell::icon("unfold-vertical")
                                                            .size(px(12.)),
                                                    )
                                                    .label(format!("展开全部 ({fold_cnt} 行)"))
                                                    .on_click(cx.listener(move |v, _, _, cx| {
                                                        if let Some(p) = &mut v.git {
                                                            p.detail.patch.reveal_range(start, end);
                                                            cx.notify();
                                                        }
                                                    })),
                                            )
                                            .when(end < total_diff_lines, |bar| {
                                                bar.child(
                                                    Button::new(("fold-up", i))
                                                        .xsmall()
                                                        .ghost()
                                                        .label("↑ 展开下 20 行")
                                                        .on_click(cx.listener(
                                                            move |v, _, _, cx| {
                                                                if let Some(p) = &mut v.git {
                                                                    p.detail.patch.reveal_range(
                                                                        end.saturating_sub(20)
                                                                            .max(start),
                                                                        end,
                                                                    );
                                                                    cx.notify();
                                                                }
                                                            },
                                                        )),
                                                )
                                            }),
                                    );
                                }
                            }
                            Row::Code(l, r) if split => {
                                let owner = cx.weak_entity();
                                line_target = r.as_ref().or(l.as_ref()).and_then(|c| {
                                    let line = patch.diff.as_ref()?.0.get(c.index)?;
                                    let (left, line_no) = match line.new {
                                        Some(n) => (false, n),
                                        None => (true, line.old?),
                                    };
                                    Some(SelectedDiffLine {
                                        index: c.index,
                                        left,
                                        line_no,
                                        snippet: line.text.clone(),
                                    })
                                });
                                row = row
                                    .child(patch.cell(
                                        i,
                                        l.as_ref(),
                                        false,
                                        true,
                                        lang,
                                        syntax_on,
                                        show_gutter_check,
                                        changes_mode_flag,
                                        marker,
                                        prev_visible_oid,
                                        has_prev_visible,
                                        &anno_map_list,
                                        &fp_list,
                                        &sk_list,
                                        search_matches,
                                        search_cursor,
                                        &owner,
                                        cx,
                                    ))
                                    .child(patch.cell(
                                        i,
                                        r.as_ref(),
                                        true,
                                        true,
                                        lang,
                                        syntax_on,
                                        show_gutter_check,
                                        changes_mode_flag,
                                        marker,
                                        prev_visible_oid,
                                        has_prev_visible,
                                        &anno_map_list,
                                        &fp_list,
                                        &sk_list,
                                        search_matches,
                                        search_cursor,
                                        &owner,
                                        cx,
                                    ));
                            }
                            Row::Code(l, r) => {
                                let owner = cx.weak_entity();
                                let c_opt = l.as_ref().or(r.as_ref());
                                line_target = c_opt.and_then(|c| {
                                    let line = patch.diff.as_ref()?.0.get(c.index)?;
                                    let (left, line_no) = match line.new {
                                        Some(n) => (false, n),
                                        None => (true, line.old?),
                                    };
                                    Some(SelectedDiffLine {
                                        index: c.index,
                                        left,
                                        line_no,
                                        snippet: line.text.clone(),
                                    })
                                });
                                row = row.child(patch.cell(
                                    i,
                                    c_opt,
                                    false,
                                    false,
                                    lang,
                                    syntax_on,
                                    show_gutter_check,
                                    changes_mode_flag,
                                    marker,
                                    prev_visible_oid,
                                    has_prev_visible,
                                    &anno_map_list,
                                    &fp_list,
                                    &sk_list,
                                    search_matches,
                                    search_cursor,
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
                            Row::Fold(..) | Row::HunkHeader { .. } => None,
                        };
                        let is_selected_line = line_target.as_ref().is_some_and(|t| {
                            patch
                                .selected_line
                                .as_ref()
                                .is_some_and(|sel| sel.index == t.index && sel.left == t.left)
                        });
                        let lt_click = line_target.clone();
                        let row = row
                            .id(("diff-row", i))
                            .when(is_selected_line, |r| r.bg(cx.theme().primary.opacity(0.08)))
                            .when_some(selected, |row, h| {
                                let active = patch
                                    .hunks
                                    .get(patch.cursor)
                                    .is_some_and(|(id, _)| *id == h);
                                row.border_l_2().border_color(if active {
                                    cx.theme().primary
                                } else {
                                    cx.theme().border
                                })
                            })
                            .when(line_target.is_some(), |row| {
                                row.cursor_pointer()
                                    .on_click(cx.listener(move |v, _, _, cx| {
                                        if let Some(p) = &mut v.git {
                                            if let Some(h) = selected
                                                && let Some(pos) = p
                                                    .detail
                                                    .patch
                                                    .hunks
                                                    .iter()
                                                    .position(|(id, _)| *id == h)
                                            {
                                                p.detail.patch.cursor = pos;
                                            }
                                            p.detail.patch.selected_line = lt_click.clone();
                                            cx.notify();
                                        }
                                    }))
                            });
                        Some(row.into_any_element())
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
        if !p.annotations.open {
            return panel.child(list);
        }
        let scope_all = p.annotations.scope_all;
        let visible_notes: Vec<(gitspace_workspace::GitLineAnnotation, Option<AnchorStatus>)> =
            if scope_all {
                checkout_notes
                    .into_iter()
                    .map(|n| {
                        let st = (n.file_path == cur_file_path && n.side_key == cur_side_key)
                            .then(|| compute_anchor(&n));
                        (n, st)
                    })
                    .collect()
            } else {
                file_note_statuses
                    .into_iter()
                    .map(|(n, st)| (n, Some(st)))
                    .collect()
            };
        let sidebar = self.annotation_sidebar(p, visible_notes, cx);
        panel.child(
            h_flex()
                .flex_1()
                .min_h_0()
                .w_full()
                .child(list)
                .child(sidebar),
        )
    }

    /// 预览模式与无差异时仍能查本检出的历史批注，不能用别的文件差异计算锚点。
    pub(super) fn with_file_annotations(&self, p: &GitPage, panel: Div, cx: &Context<Self>) -> Div {
        let current = if p.mode == GitMode::Files {
            p.repo_files.selected.as_deref()
        } else {
            p.detail
                .row
                .and_then(|i| p.detail.files.get(i))
                .map(|ch| ch.path.as_path())
        };
        let checkout = p.query.checkout.relative_path.to_string_lossy();
        let mut outer = v_flex().flex_1().min_w_0().min_h_0();
        let toggle = Button::new("file-notes-toggle")
            .xsmall()
            .ghost()
            .icon(shell::icon("file-pen-line"))
            .label(if p.annotations.open {
                "收起批注"
            } else {
                "代码批注"
            })
            .on_click(cx.listener(|v, _, _, cx| {
                if let Some(p) = &mut v.git {
                    p.annotations.open = !p.annotations.open;
                    if p.mode != GitMode::Files && p.detail.row.is_none() {
                        p.annotations.scope_all = true;
                    }
                    cx.notify();
                }
            }));
        outer = outer.child(h_flex().px_2().py_1().justify_end().child(toggle));
        if !p.annotations.open {
            return outer.child(panel);
        }
        let notes = p
            .annotations
            .items
            .iter()
            .filter(|n| {
                n.checkout_rel == checkout
                    && (p.annotations.scope_all
                        || current.is_some_and(|path| path == Path::new(&n.file_path)))
            })
            .cloned()
            .map(|n| (n, None))
            .collect();
        outer.child(
            h_flex()
                .w_full()
                .flex_1()
                .min_h_0()
                .child(panel)
                .child(self.annotation_sidebar(p, notes, cx)),
        )
    }

    /// 差异与文件预览共用批注栏。文件筛选不改变行级锚点和受管审阅记录。
    fn annotation_sidebar(
        &self,
        p: &GitPage,
        mut visible_notes: Vec<(gitspace_workspace::GitLineAnnotation, Option<AnchorStatus>)>,
        cx: &Context<Self>,
    ) -> Div {
        let patch = &p.detail.patch;
        let scope_all = p.annotations.scope_all;
        let linked_req_badge = p
            .annotations
            .managed_req_id
            .as_ref()
            .map(|id| (id.clone(), true))
            .or_else(|| {
                self.find_linked_requirement(&p.snapshot.checkout, &p.snapshot.head)
                    .map(|(id, _, _, _)| (id, false))
            });
        let query = p.annotations.filter.read(cx).value().trim().to_lowercase();
        let status = p.annotations.status;
        visible_notes.retain(|(n, _)| {
            (status == 0 || (status == 1 && !n.resolved) || (status == 2 && n.resolved))
                && (query.is_empty()
                    || [&n.file_path, &n.snippet, &n.body]
                        .iter()
                        .any(|s| s.to_lowercase().contains(&query)))
        });
        let side_label_for = |sk: &str| -> String {
            match sk {
                key if key.starts_with("file:") => "仓库文件".into(),
                "working" => "工作区".into(),
                "index" => "暂存区".into(),
                "new" => "未跟踪".into(),
                "conflict" => "冲突".into(),
                other => other
                    .strip_prefix("commit:")
                    .map(|s| format!("提交 {s}"))
                    .unwrap_or_else(|| other.to_owned()),
            }
        };
        let cur_sel_anchor = patch.selected_line.as_ref().and_then(|sel| {
            patch
                .anchor_context_for_line(sel.left, sel.line_no)
                .map(|(lt, cb, ca)| (sel.left, sel.line_no, lt, cb, ca))
        });
        let note_count = visible_notes.len();
        let mut notes_list = v_flex()
            .id("diff-anno-list")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .p_2()
            .gap_2();
        if visible_notes.is_empty() {
            notes_list = notes_list.child(shell::empty(
                "file-pen-line",
                if !query.is_empty() || status != 0 {
                    "没有匹配的批注"
                } else {
                    "暂无代码批注"
                },
                "可选中代码后右键添加批注，或清空筛选条件查看全部。",
                cx,
            ));
        } else {
            for (ni, (note, anchor_status)) in visible_notes.into_iter().enumerate() {
                let target_line_no = match anchor_status {
                    Some(AnchorStatus::Exact(at) | AnchorStatus::Shifted(at)) => at,
                    _ => note.line_no,
                };
                let n_jump = note.clone();
                let n_edit = note.clone();
                let id_toggle = note.id;
                let id_del = note.id;
                let id_reanchor = note.id;
                let resolved = note.resolved;
                let side_lbl = if note.left { "旧" } else { "新" };
                let file_short = Path::new(&note.file_path)
                    .file_name()
                    .map(|s| s.to_string_lossy().into_owned())
                    .unwrap_or_else(|| note.file_path.clone());
                let shift_update = match anchor_status {
                    Some(AnchorStatus::Shifted(new_ln)) => patch
                        .anchor_context_for_line(note.left, new_ln)
                        .map(|(lt, cb, ca)| (note.left, new_ln, lt, cb, ca)),
                    _ => None,
                };
                let orphan_reanchor = matches!(anchor_status, Some(AnchorStatus::Orphaned))
                    .then(|| cur_sel_anchor.clone())
                    .flatten();
                notes_list = notes_list.child(
                    v_flex()
                        .id(("diff-anno-card", ni))
                        .p_2()
                        .gap_1p5()
                        .rounded(px(6.))
                        .border_1()
                        .border_color(if resolved {
                            cx.theme().border.opacity(0.6)
                        } else if matches!(anchor_status, Some(AnchorStatus::Orphaned)) {
                            cx.theme().danger.opacity(0.55)
                        } else {
                            cx.theme().warning.opacity(0.45)
                        })
                        .bg(shell::pane_bg(cx))
                        .child(
                            h_flex()
                                .gap_1()
                                .items_center()
                                .child(
                                    div()
                                        .id(("diff-anno-jump", ni))
                                        .flex_1()
                                        .min_w_0()
                                        .truncate()
                                        .cursor_pointer()
                                        .font_family(cx.theme().mono_font_family.clone())
                                        .text_size(crate::themes::type_scale(cx).caption)
                                        .text_color(cx.theme().primary)
                                        .child(format!(
                                            "{file_short}:L{} ({side_lbl})",
                                            note.line_no
                                        ))
                                        .on_click(cx.listener(move |v, _, w, cx| {
                                            v.jump_to_annotation(
                                                n_jump.clone(),
                                                target_line_no,
                                                w,
                                                cx,
                                            );
                                        })),
                                )
                                .child(shell::badge(
                                    if resolved { "已解决" } else { "待处理" },
                                    if resolved {
                                        shell::Tone::Success
                                    } else {
                                        shell::Tone::Warning
                                    },
                                    cx,
                                )),
                        )
                        .when(
                            scope_all
                                || note.linked_note_id.is_some()
                                || note.sync_state
                                    != gitspace_workspace::AnnotationSyncState::LocalOnly
                                || matches!(
                                    anchor_status,
                                    Some(AnchorStatus::Shifted(_) | AnchorStatus::Orphaned)
                                ),
                            |card| {
                                let sync_state = note.sync_state;
                                let sync_err_tip = note.sync_error.clone();
                                let id_retry = note.id;
                                card.child(
                                    h_flex()
                                        .gap_1()
                                        .flex_wrap()
                                        .items_center()
                                        .when(scope_all, |row| {
                                            row.child(shell::badge(
                                                side_label_for(&note.side_key),
                                                shell::Tone::Neutral,
                                                cx,
                                            ))
                                        })
                                        .when(
                                            note.linked_note_id.is_some()
                                                && sync_state
                                                    == gitspace_workspace::AnnotationSyncState::Synced,
                                            |row| {
                                                row.child(shell::badge(
                                                    "已同步需求审阅",
                                                    shell::Tone::Primary,
                                                    cx,
                                                ))
                                            },
                                        )
                                        .when(
                                            sync_state
                                                == gitspace_workspace::AnnotationSyncState::Pending,
                                            |row| {
                                                row.child(shell::badge(
                                                    "同步中",
                                                    shell::Tone::Warning,
                                                    cx,
                                                ))
                                                .child(
                                                    Button::new(("anno-retry-p", ni))
                                                        .xsmall()
                                                        .ghost()
                                                        .label("重试同步")
                                                        .on_click(cx.listener(move |v, _, w, cx| {
                                                            v.retry_annotation_sync(id_retry, w, cx);
                                                        })),
                                                )
                                            },
                                        )
                                        .when(
                                            sync_state
                                                == gitspace_workspace::AnnotationSyncState::Failed,
                                            |row| {
                                                let tip = sync_err_tip
                                                    .clone()
                                                    .unwrap_or_else(|| "同步失败".into());
                                                row.child(shell::badge(
                                                    "同步失败",
                                                    shell::Tone::Danger,
                                                    cx,
                                                ))
                                                .child(
                                                    Button::new(("anno-retry-f", ni))
                                                        .xsmall()
                                                        .ghost()
                                                        .label("重试同步")
                                                        .tooltip(tip)
                                                        .on_click(cx.listener(move |v, _, w, cx| {
                                                            v.retry_annotation_sync(id_retry, w, cx);
                                                        })),
                                                )
                                            },
                                        )
                                        .when(
                                            sync_state
                                                == gitspace_workspace::AnnotationSyncState::Diverged,
                                            |row| {
                                                let tip = sync_err_tip
                                                    .clone()
                                                    .unwrap_or_else(|| "本地与官方审阅文档分歧".into());
                                                row.child(shell::badge(
                                                    "已分歧",
                                                    shell::Tone::Danger,
                                                    cx,
                                                ))
                                                .child(
                                                    Button::new(("anno-recover", ni))
                                                        .xsmall()
                                                        .ghost()
                                                        .label("备份并重置审阅文档")
                                                        .tooltip(tip)
                                                        .on_click(cx.listener(move |v, _, w, cx| {
                                                            v.recover_review_notes(w, cx);
                                                        })),
                                                )
                                            },
                                        )
                                        .when_some(anchor_status, |row, st| match st {
                                            AnchorStatus::Exact(_) => row,
                                            AnchorStatus::Shifted(new_ln) => {
                                                let upd = shift_update.clone();
                                                row.child(shell::badge(
                                                    format!("已偏移 → L{new_ln}"),
                                                    shell::Tone::Warning,
                                                    cx,
                                                ))
                                                .when_some(upd, |r, (lf, ln, lt, cb, ca)| {
                                                    r.child(
                                                        Button::new(("anno-reanchor-s", ni))
                                                            .xsmall()
                                                            .ghost()
                                                            .label("更新锚点")
                                                            .on_click(cx.listener(
                                                                move |v, _, _, cx| {
                                                                    v.reanchor_annotation(
                                                                        id_reanchor,
                                                                        lf,
                                                                        ln,
                                                                        lt.clone(),
                                                                        cb.clone(),
                                                                        ca.clone(),
                                                                        cx,
                                                                    );
                                                                },
                                                            )),
                                                    )
                                                })
                                            }
                                            AnchorStatus::Orphaned => {
                                                let upd = orphan_reanchor.clone();
                                                row.child(shell::badge(
                                                    "位置已失效",
                                                    shell::Tone::Danger,
                                                    cx,
                                                ))
                                                .when_some(upd, |r, (lf, ln, lt, cb, ca)| {
                                                    r.child(
                                                        Button::new(("anno-reanchor-o", ni))
                                                            .xsmall()
                                                            .ghost()
                                                            .label("重锚到选中行")
                                                            .on_click(cx.listener(
                                                                move |v, _, _, cx| {
                                                                    v.reanchor_annotation(
                                                                        id_reanchor,
                                                                        lf,
                                                                        ln,
                                                                        lt.clone(),
                                                                        cb.clone(),
                                                                        ca.clone(),
                                                                        cx,
                                                                    );
                                                                },
                                                            )),
                                                    )
                                                })
                                            }
                                        }),
                                )
                            },
                        )
                        .when(!note.snippet.is_empty(), |card| {
                            card.child(
                                div()
                                    .px_1p5()
                                    .py_1()
                                    .rounded(px(4.))
                                    .bg(cx.theme().muted.opacity(0.5))
                                    .font_family(cx.theme().mono_font_family.clone())
                                    .text_size(crate::themes::type_scale(cx).caption)
                                    .text_color(cx.theme().muted_foreground)
                                    .truncate()
                                    .child(note.snippet.clone()),
                            )
                        })
                        .child(
                            div()
                                .text_xs()
                                .whitespace_normal()
                                .text_color(cx.theme().foreground)
                                .child(note.body.clone()),
                        )
                        .child(
                            h_flex()
                                .gap_1()
                                .items_center()
                                .child(
                                    div()
                                        .flex_1()
                                        .text_size(crate::themes::type_scale(cx).micro)
                                        .text_color(cx.theme().muted_foreground)
                                        .child(note.created_at.clone()),
                                )
                                .child(
                                    Button::new(("anno-edit", ni))
                                        .xsmall()
                                        .ghost()
                                        .label("编辑")
                                        .on_click(cx.listener(move |v, _, w, cx| {
                                            v.open_line_annotation_dialog(
                                                n_edit.file_path.clone(),
                                                n_edit.side_key.clone(),
                                                n_edit.left,
                                                n_edit.line_no,
                                                n_edit.snippet.clone(),
                                                Some(n_edit.clone()),
                                                w,
                                                cx,
                                            );
                                        })),
                                )
                                .child(
                                    Button::new(("anno-resolve", ni))
                                        .xsmall()
                                        .ghost()
                                        .label(if resolved { "重开" } else { "解决" })
                                        .on_click(cx.listener(move |v, _, w, cx| {
                                            v.toggle_annotation_resolved(id_toggle, w, cx);
                                        })),
                                )
                                .child(
                                    Button::new(("anno-del", ni))
                                        .xsmall()
                                        .ghost()
                                        .icon(shell::icon("trash").size(px(11.)))
                                        .tooltip("删除批注")
                                        .on_click(cx.listener(move |v, _, _, cx| {
                                            v.delete_annotation(id_del, cx);
                                        })),
                                ),
                        ),
                );
            }
        }
        v_flex()
            .w(px(290.))
            .flex_shrink_0()
            .h_full()
            .min_h_0()
            .border_l_1()
            .border_color(cx.theme().border)
            .bg(cx.theme().sidebar.opacity(0.5))
            .child(
                h_flex()
                    .h(px(34.))
                    .px_2()
                    .gap_1()
                    .flex_shrink_0()
                    .items_center()
                    .border_b_1()
                    .border_color(cx.theme().border.opacity(0.6))
                    .child(shell::title("代码批注"))
                    .child(div().flex_1())
                    .child(
                        Button::new("anno-copy-md")
                            .xsmall()
                            .ghost()
                            .icon(shell::icon("copy").size(px(12.)))
                            .tooltip("复制未解决批注为 Markdown")
                            .on_click(cx.listener(|v, _, _, cx| {
                                v.copy_open_annotations_markdown(cx);
                            })),
                    )
                    .child(
                        shell::tool("anno-close", "x", "收起批注栏")
                            .xsmall()
                            .on_click(cx.listener(|v, _, _, cx| {
                                if let Some(p) = &mut v.git {
                                    p.annotations.open = false;
                                    p.detail.patch.layout = None;
                                    cx.notify();
                                }
                            })),
                    ),
            )
            .when_some(linked_req_badge, |side, (req_id, managed)| {
                side.child(
                    div()
                        .px_2()
                        .py_1()
                        .flex_shrink_0()
                        .border_b_1()
                        .border_color(cx.theme().border.opacity(0.4))
                        .child(shell::badge(
                            if managed {
                                format!("同步需求 {req_id} · review-notes.md")
                            } else {
                                format!("关联需求 {req_id} · 本地批注")
                            },
                            if managed {
                                shell::Tone::Primary
                            } else {
                                shell::Tone::Neutral
                            },
                            cx,
                        )),
                )
            })
            .child(
                h_flex()
                    .px_2()
                    .py_1p5()
                    .gap_1()
                    .flex_shrink_0()
                    .border_b_1()
                    .border_color(cx.theme().border.opacity(0.5))
                    .child({
                        let owner = cx.weak_entity();
                        shell::segmented_bar(
                            "anno-scope-seg",
                            &["当前文件", "全仓批注", "仓库文件"],
                            if p.annotations.browse_paths {
                                2
                            } else {
                                usize::from(scope_all)
                            },
                            move |ix, w, cx| {
                                let all = ix != 0;
                                let _ = owner.update(cx, |v, cx| {
                                    if let Some(p) = &mut v.git {
                                        p.annotations.scope_all = all;
                                        p.annotations.browse_paths = ix == 2;
                                        if ix == 2 {
                                            v.request_repo_files(w, cx);
                                        }
                                        cx.notify();
                                    }
                                });
                            },
                        )
                    }),
            )
            .child(
                div().px_2().py_1().child(
                    Input::new(&p.annotations.filter)
                        .small()
                        .cleanable(true)
                        .prefix(shell::icon("search")),
                ),
            )
            .child(
                h_flex()
                    .px_2()
                    .py_1()
                    .gap_1()
                    .child({
                        let owner = cx.weak_entity();
                        shell::segmented_bar(
                            "annotation-status",
                            &["全部", "未解决", "已解决"],
                            status,
                            move |i, _, cx| {
                                let _ = owner.update(cx, |v, cx| {
                                    if let Some(p) = &mut v.git {
                                        p.annotations.status = i;
                                        cx.notify();
                                    }
                                });
                            },
                        )
                    })
                    .child(shell::count_badge(note_count, cx)),
            )
            .when(p.annotations.browse_paths, |col| {
                col.child(self.annotation_files(p, &query, cx))
            })
            .child(notes_list)
    }

    /// 按需读取既有版本树，附上本地新增路径。只渲染窗口内的文件行。
    fn annotation_files(&self, p: &GitPage, query: &str, cx: &Context<Self>) -> Div {
        let co = p.query.checkout.relative_path.to_string_lossy();
        let mut counts = BTreeMap::<PathBuf, usize>::new();
        for n in &p.annotations.items {
            if n.checkout_rel == co
                && match p.annotations.status {
                    1 => !n.resolved,
                    2 => n.resolved,
                    _ => true,
                }
            {
                *counts.entry(PathBuf::from(&n.file_path)).or_default() += 1;
            }
        }
        let files = p.repo_files.all.clone();
        let mut extra = BTreeMap::new();
        if p.mode == GitMode::Changes {
            for (row, c) in p.detail.files.iter().enumerate() {
                extra.entry(c.path.clone()).or_insert(row);
            }
        }
        let matches = |path: &Path| {
            (query.is_empty() || path.to_string_lossy().to_lowercase().contains(query))
                && (p.annotations.status == 0 || counts.contains_key(path))
        };
        let indices: Vec<_> = files
            .iter()
            .enumerate()
            .filter_map(|(i, path)| {
                if matches(path) && !extra.contains_key(path) {
                    Some(i)
                } else {
                    None
                }
            })
            .collect();
        let changes: Vec<_> = extra
            .into_iter()
            .filter(|(path, _)| matches(path))
            .collect();
        let total = indices.len() + changes.len();
        let checkout = p.query.checkout.clone();
        let title = if p.repo_files.loaded {
            format!("文件 {total} · 点按预览")
        } else {
            "正在读取仓库文件…".to_owned()
        };
        v_flex()
            .h(px(160.))
            .min_h_0()
            .border_b_1()
            .border_color(cx.theme().border)
            .child(
                div()
                    .px_2()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child(title),
            )
            .child(
                uniform_list(
                    "annotation-files",
                    total,
                    cx.processor(move |_, range: Range<usize>, _, cx| {
                        range
                            .filter_map(|i| {
                                let (path, change) = if let Some((path, row)) = changes.get(i) {
                                    (path.clone(), Some(*row))
                                } else {
                                    (
                                        files
                                            .get(*indices.get(i.checked_sub(changes.len())?)?)?
                                            .clone(),
                                        None,
                                    )
                                };
                                let count = counts.get(&path).copied().unwrap_or(0);
                                let co = checkout.clone();
                                Some(
                                    h_flex()
                                        .id(("note-file", i))
                                        .px_2()
                                        .gap_1()
                                        .h(px(25.))
                                        .cursor_pointer()
                                        .hover(|s| s.bg(cx.theme().list_hover))
                                        .child(
                                            div()
                                                .min_w_0()
                                                .flex_1()
                                                .truncate()
                                                .text_xs()
                                                .child(path.display().to_string()),
                                        )
                                        .when(count > 0, |r| r.child(shell::count_badge(count, cx)))
                                        .on_click(cx.listener(move |v, _, w, cx| {
                                            let Some(p) = &mut v.git else { return };
                                            if p.query.checkout != co {
                                                return;
                                            }
                                            p.annotations.browse_paths = false;
                                            p.annotations.scope_all = false;
                                            if let Some(row) = change {
                                                if p.detail
                                                    .files
                                                    .get(row)
                                                    .is_some_and(|f| f.path == path)
                                                {
                                                    v.git_patch(row, w, cx);
                                                }
                                            } else {
                                                v.open_in_repo_files(path.clone(), w, cx);
                                            }
                                            cx.notify();
                                        }))
                                        .into_any_element(),
                                )
                            })
                            .collect()
                    }),
                )
                .flex_1()
                .min_h_0(),
            )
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
                Row::Fold(..) | Row::HunkHeader { .. } => None,
            })
            .collect::<Vec<_>>();
        assert!(ids.windows(2).all(|p| p[0] < p[1]));
    }

    /// 增量展开与收起、动态 Tab 宽度重排与多区间词级高亮正确传递。
    #[::core::prelude::v1::test]
    fn reveal_range_and_dynamic_tab_width_and_anchor_context() {
        let mut old = String::new();
        let mut new = String::new();
        for i in 0..40 {
            old.push_str(&format!("\tline {i}\n"));
            if i == 0 {
                new.push_str("\tLINE alpha beta\n");
            } else if i == 39 {
                new.push_str("\tlast_new\n");
            } else {
                new.push_str(&format!("\tline {i}\n"));
            }
        }
        let mut patch = Patch {
            diff: Comparison::text(old.as_bytes(), new.as_bytes()).map(Arc::new),
            can_hunk: true,
            tab_width: 4,
            ..Default::default()
        };
        let mut tabs = BTreeMap::new();
        if let Some(diff) = patch.diff.as_mut().and_then(Arc::get_mut) {
            for (idx, line) in diff.0.iter_mut().enumerate() {
                let raw = line.text.trim_end_matches('\n');
                tabs.insert(idx, raw.to_owned());
                line.text = expand_tabs(raw, 4);
            }
        }
        patch.tab_lines = Arc::new(tabs);
        patch.project(true, false, 0);
        assert!(patch.rows.iter().any(|r| matches!(r, Row::Fold(..))));
        assert!(patch.rows.iter().any(|r| matches!(
            r,
            Row::HunkHeader {
                hunk_id: Some(1),
                ..
            }
        )));
        let row_mid = patch.reveal_and_row_for_side_line(false, 20);
        assert!(row_mid.is_some());
        assert!(patch.has_revealed());
        let ctx = patch.anchor_context_for_line(false, 20);
        assert_eq!(
            ctx,
            Some((
                "\tline 19".to_owned(),
                Some("\tline 18".to_owned()),
                Some("\tline 20".to_owned()),
            ))
        );
        patch.clear_revealed();
        assert!(!patch.has_revealed());

        patch.apply_tab_width(2);
        assert_eq!(patch.tab_width, 2);
        assert!(
            patch
                .diff
                .as_ref()
                .is_some_and(|d| d.0[0].text.starts_with("  line"))
        );
    }

    /// 差异标记样式配置键解析与显示开关保持一致，未知值回退到 Both。
    #[::core::prelude::v1::test]
    fn diff_marker_style_round_trip() {
        for (key, style, bg, sign) in [
            ("both", DiffMarkerStyle::Both, true, true),
            ("color", DiffMarkerStyle::ColorOnly, true, false),
            ("sign", DiffMarkerStyle::SignOnly, false, true),
        ] {
            let parsed = DiffMarkerStyle::from_key(key);
            assert_eq!(parsed, style);
            assert_eq!(parsed.as_key(), key);
            assert_eq!(parsed.show_row_bg(), bg);
            assert_eq!(parsed.show_sign(), sign);
        }
        assert_eq!(DiffMarkerStyle::from_key("unknown"), DiffMarkerStyle::Both);
    }

    /// 单行部分选区、多行选区、中文 UTF-8 边界与软换行合并还原单行。
    #[::core::prelude::v1::test]
    fn selection_copy_single_line_multiline_wrapped_and_unicode() {
        let old = "你好世界\nabcdefghij\n第三行\n".as_bytes();
        let new = "你好中文\nabcdefghij\n第三行\n".as_bytes();
        let mut patch = Patch {
            diff: Comparison::text(old, new).map(Arc::new),
            can_hunk: true,
            ..Default::default()
        };
        if let Some(diff) = patch.diff.as_mut().and_then(Arc::get_mut) {
            for line in &mut diff.0 {
                line.text = line.text.trim_end_matches('\n').to_owned();
            }
        }
        // 在统一视图中以极窄列宽投影（产生软换行），验证复制仍还原为完整单行
        patch.project(false, true, 4);
        let idx_new = patch
            .diff
            .as_ref()
            .and_then(|d| d.0.iter().position(|l| l.sign() == '+'));
        assert!(idx_new.is_some());
        if let Some(i) = idx_new {
            // "你好中文" 中截取 "好中"
            let start = "你".len();
            let end = "你好中".len();
            patch.selection = Some(DiffSelection {
                side: DiffSelSide::Unified,
                anchor: DiffPoint {
                    line_idx: i,
                    byte_offset: start,
                },
                focus: DiffPoint {
                    line_idx: i,
                    byte_offset: end,
                },
            });
            assert_eq!(patch.selected_text(false).as_deref(), Some("好中"));
            assert_eq!(patch.selected_line_count(), 1);
            // 跨多行选中（含反向拖拽 anchor > focus）
            patch.selection = Some(DiffSelection {
                side: DiffSelSide::Unified,
                anchor: DiffPoint {
                    line_idx: i + 1,
                    byte_offset: 3,
                },
                focus: DiffPoint {
                    line_idx: i,
                    byte_offset: start,
                },
            });
            assert_eq!(patch.selected_text(false).as_deref(), Some("好中文\nabc"));
            let anchor = patch.selected_annotation_target();
            assert_eq!(anchor.as_ref().map(|a| a.index), Some(i));
            assert_eq!(
                anchor.as_ref().map(|a| a.snippet.as_str()),
                Some("好中文\nabc")
            );
            assert_eq!(patch.selected_line_count(), 2);
            // 全行跨软换行复制
            patch.selection = Some(DiffSelection {
                side: DiffSelSide::Unified,
                anchor: DiffPoint {
                    line_idx: i + 1,
                    byte_offset: 0,
                },
                focus: DiffPoint {
                    line_idx: i + 1,
                    byte_offset: 10,
                },
            });
            assert_eq!(patch.selected_text(false).as_deref(), Some("abcdefghij"));
        }
    }

    /// 双栏模式下左栏选区仅复制旧侧行，右栏选区仅复制新侧行，绝不串行。
    #[::core::prelude::v1::test]
    fn selection_copy_split_sides_isolated() {
        let mut patch = Patch {
            diff: Comparison::text(b"old1\nkeep\nold2\n", b"new1\nkeep\nnew2\n").map(Arc::new),
            can_hunk: true,
            ..Default::default()
        };
        if let Some(diff) = patch.diff.as_mut().and_then(Arc::get_mut) {
            for line in &mut diff.0 {
                line.text = line.text.trim_end_matches('\n').to_owned();
            }
        }
        assert!(patch.select_all(true));
        // select_all 双栏默认选右栏（新版本）
        assert_eq!(
            patch.selected_text(false).as_deref(),
            Some("new1\nkeep\nnew2")
        );
        assert!(
            patch
                .selected_annotation_target()
                .is_some_and(|n| !n.left && n.line_no == 1 && n.snippet == "new1\nkeep\nnew2")
        );
        // 显式切到左栏全选（旧版本）
        patch.selection = Some(DiffSelection {
            side: DiffSelSide::SplitLeft,
            anchor: DiffPoint {
                line_idx: 0,
                byte_offset: 0,
            },
            focus: DiffPoint {
                line_idx: 0,
                byte_offset: 0,
            },
        });
        assert!(patch.select_all(true));
        assert_eq!(
            patch.selected_text(false).as_deref(),
            Some("old1\nkeep\nold2")
        );
        assert!(
            patch
                .selected_annotation_target()
                .is_some_and(|n| n.left && n.line_no == 1 && n.snippet == "old1\nkeep\nold2")
        );
    }

    /// 全部复制优先新版本纯净代码（不含 `+` 与无换行提示）；全删文件回退旧版本；diff 文本保留 `+/-`。
    #[::core::prelude::v1::test]
    fn full_copy_prefers_new_side_and_falls_back_to_old_on_delete() {
        let mut patch = Patch {
            diff: Comparison::text(b"a\nb\n", b"a\nc").map(Arc::new),
            can_hunk: true,
            ..Default::default()
        };
        let mut no_eof = BTreeSet::new();
        if let Some(diff) = patch.diff.as_mut().and_then(Arc::get_mut) {
            for (idx, line) in diff.0.iter_mut().enumerate() {
                if !line.text.ends_with('\n') {
                    no_eof.insert(idx);
                }
                line.text = line.text.trim_end_matches('\n').to_owned();
            }
        }
        patch.no_eof_newline = Arc::new(no_eof);
        let full = patch.full_copy_text();
        assert_eq!(
            full.as_ref().map(|(s, l)| (s.as_str(), *l)),
            Some(("a\nc", "新版本全文"))
        );
        assert!(
            full.as_ref()
                .is_some_and(|(s, _)| !s.contains("行尾无换行"))
        );
        assert_eq!(patch.full_diff_text().as_deref(), Some(" a\n-b\n+c"));

        // 全删文件：无 new 行，回退旧版本全文
        let mut deleted = Patch {
            diff: Comparison::text(b"gone1\ngone2\n", b"").map(Arc::new),
            can_hunk: true,
            ..Default::default()
        };
        if let Some(diff) = deleted.diff.as_mut().and_then(Arc::get_mut) {
            for line in &mut diff.0 {
                line.text = line.text.trim_end_matches('\n').to_owned();
            }
        }
        assert_eq!(
            deleted
                .full_copy_text()
                .as_ref()
                .map(|(s, l)| (s.as_str(), *l)),
            Some(("gone1\ngone2", "旧版本全文"))
        );
    }

    /// 双击选词边界支持 ASCII 标识符、空白与中文连续段。
    #[::core::prelude::v1::test]
    fn word_range_at_handles_ascii_and_unicode() {
        let s = "let foo_bar = 123;";
        assert_eq!(&s[word_range_at(s, 5)], "foo_bar");
        assert_eq!(&s[word_range_at(s, 14)], "123");
        assert_eq!(&s[word_range_at(s, 3)], " ");
        let zh = "前缀 中文 测试";
        assert_eq!(&zh[word_range_at(zh, "前缀 ".len())], "中文");
    }

    /// 含 Tab 的行在 `selected_text`、`full_copy_text`、`full_diff_text` 与 `hunk_text` 中均保留真实 `\t`。
    #[::core::prelude::v1::test]
    fn diff_copy_preserves_original_tabs() {
        let mut patch = Patch {
            diff: Comparison::text(b"\told\n", b"\tnew\n").map(Arc::new),
            can_hunk: true,
            ..Default::default()
        };
        let mut tabs = BTreeMap::new();
        if let Some(diff) = patch.diff.as_mut().and_then(Arc::get_mut) {
            for (idx, line) in diff.0.iter_mut().enumerate() {
                let raw = line.text.trim_end_matches('\n');
                if raw.contains('\t') {
                    tabs.insert(idx, raw.to_owned());
                    line.text = raw.replace('\t', "    ");
                }
            }
        }
        patch.tab_lines = Arc::new(tabs);
        assert!(patch.select_all(true));
        assert_eq!(patch.selected_text(false).as_deref(), Some("\tnew"));
        assert_eq!(
            patch.full_copy_text().as_ref().map(|(s, _)| s.as_str()),
            Some("\tnew")
        );
        assert_eq!(patch.full_diff_text().as_deref(), Some("-\told\n+\tnew"));
        assert_eq!(patch.hunk_text(1, true).as_deref(), Some("-\told\n+\tnew"));
    }

    /// 差异页内搜索支持大小写不敏感匹配并定位正确显示字节区间。
    #[::core::prelude::v1::test]
    fn diff_find_matches_case_insensitive() {
        let mut patch = Patch {
            diff: Comparison::text(b"Alpha\nhello WORLD\n", b"Alpha\nhello world\n").map(Arc::new),
            ..Default::default()
        };
        if let Some(diff) = patch.diff.as_mut().and_then(Arc::get_mut) {
            for line in &mut diff.0 {
                line.text = line.text.trim_end_matches('\n').to_owned();
            }
        }
        let hits = patch.find_matches("WoRlD");
        assert_eq!(hits.len(), 2);
        assert_eq!(hits[0].1, 6..11);
        assert_eq!(hits[1].1, 6..11);
    }

    /// 大文件补丁解析保留 `@@` 块头、两侧行号、无换行标记及双栏/统一模式投影。
    #[::core::prelude::v1::test]
    fn parse_unified_diff_preserves_hunks_headers_and_no_eof() {
        let raw = concat!(
            "diff --git a/big.d.ts b/big.d.ts\n",
            "index 1111111..2222222 100644\n",
            "--- a/big.d.ts\n",
            "+++ b/big.d.ts\n",
            "@@ -10,3 +10,4 @@ export interface Foo {\n",
            "   a: string;\n",
            "-  b: number;\n",
            "+  b: bigint;\n",
            "+  c?: boolean;\n",
            "@@ -200,1 +201,1 @@ export interface Bar {\n",
            "-  old: true\n",
            "+  new: false\n",
            "\\ No newline at end of file\n",
        );
        let parsed_opt = parse_unified_diff(raw);
        assert!(parsed_opt.is_some());
        let Some((parsed, headers)) = parsed_opt else {
            return;
        };
        assert_eq!(headers.len(), 2);
        assert_eq!(parsed.0.len(), 6);
        assert_eq!(parsed.0[0].old, Some(10));
        assert_eq!(parsed.0[0].new, Some(10));
        assert_eq!(parsed.0[1].sign(), '-');
        assert_eq!(parsed.0[2].sign(), '+');
        assert!(!parsed.0[5].text.ends_with('\n'));

        let mut patch = Patch {
            diff: Some(Arc::new(parsed)),
            raw: Some(Arc::from(raw)),
            hunk_only: true,
            can_hunk: false,
            hunk_headers: Arc::new(headers),
            ..Default::default()
        };
        patch.project(false, false, 0);
        assert_eq!(patch.hunks.len(), 2);
        assert_eq!(
            patch
                .rows
                .iter()
                .filter(|r| matches!(r, Row::HunkHeader { .. }))
                .count(),
            2
        );
        assert!(!patch.rows.iter().any(|r| matches!(r, Row::Fold(..))));
        assert_eq!(
            patch.full_copy_text().map(|(_, label)| label),
            Some("差异补丁")
        );

        patch.project(true, false, 0);
        assert_eq!(
            patch
                .rows
                .iter()
                .filter(|r| matches!(r, Row::HunkHeader { .. }))
                .count(),
            2
        );
        assert_eq!(patch.current_hunk(), None);
    }

    /// 无 hunk 头的二进制或空补丁返回 `None`，交给回退视图安全呈现。
    #[::core::prelude::v1::test]
    fn parse_unified_diff_rejects_empty_and_binary() {
        assert!(parse_unified_diff("").is_none());
        assert!(parse_unified_diff("Binary files a/img.png and b/img.png differ\n").is_none());
    }

    /// 字节大小格式化覆盖 B / KB / MB 三档。
    #[::core::prelude::v1::test]
    fn format_byte_size_units() {
        assert_eq!(format_byte_size(512), "512 B");
        assert_eq!(format_byte_size(2048), "2.0 KB");
        assert_eq!(format_byte_size(1_427_661), "1.36 MB");
    }

    /// `is_unloaded` 区分空占位差异与已载入内容。
    #[::core::prelude::v1::test]
    fn patch_is_unloaded_distinguishes_default_and_loaded() {
        assert!(Patch::default().is_unloaded());
        let loaded = Patch {
            diff: Comparison::text(b"a\n", b"b\n").map(Arc::new),
            ..Default::default()
        };
        assert!(!loaded.is_unloaded());
    }

    /// 压力测试：4,000 行 Rust 源码（400 处改动）验证差异构造、词法高亮缓存与行内词级缓存复用耗时。
    #[::core::prelude::v1::test]
    fn large_diff_comparison_syntax_and_inline_cache_stress() {
        let mut old_buf = String::with_capacity(180_000);
        let mut new_buf = String::with_capacity(180_000);
        for i in 0..4_000usize {
            let old_line = format!("pub fn compute_{i}(value: usize) -> usize {{ value + {i} }}\n");
            let new_line = if i % 10 == 0 {
                format!(
                    "pub fn compute_{i}(value: usize) -> usize {{ value.saturating_mul({i} + 2) }}\n"
                )
            } else {
                old_line.clone()
            };
            old_buf.push_str(&old_line);
            new_buf.push_str(&new_line);
        }
        let t_cmp = std::time::Instant::now();
        let Some(diff) = Comparison::text(old_buf.as_bytes(), new_buf.as_bytes()) else {
            return;
        };
        let cmp_ms = t_cmp.elapsed();

        let mut patch = Patch {
            diff: Some(Arc::new(diff)),
            ..Default::default()
        };
        let t_lex = std::time::Instant::now();
        patch.ensure_syntax_cache(syntax::Lang::Rust);
        let lex_ms = t_lex.elapsed();
        assert!(patch.syntax_cache.is_some());

        let t_lex_hit = std::time::Instant::now();
        patch.ensure_syntax_cache(syntax::Lang::Rust);
        let lex_hit_us = t_lex_hit.elapsed();

        let t_proj = std::time::Instant::now();
        patch.project(true, true, 0);
        let proj_cold = t_proj.elapsed();
        let cached_pairs = patch.inline_spans_cache.borrow().len();

        let t_proj_warm = std::time::Instant::now();
        patch.project(false, true, 120);
        let proj_warm = t_proj_warm.elapsed();
        assert_eq!(patch.inline_spans_cache.borrow().len(), cached_pairs);

        eprintln!(
            "[STRESS][desktop::diff] 4000 lines/400 edits: cmp={cmp_ms:?}, lex_cold={lex_ms:?}, lex_hit={lex_hit_us:?}, proj_split={proj_cold:?}, proj_unified_cols120={proj_warm:?}, inline_pairs={cached_pairs}"
        );
    }
}
