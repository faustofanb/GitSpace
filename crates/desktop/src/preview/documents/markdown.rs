//! 轻量原生 Markdown 块级与行内渲染器。
//! 支持 GFM 管道表格、行内格式（代码/粗体/斜体/删除线/链接/双链）、Callout、引用合并、
//! 任务/有序/无序列表及语法高亮围栏代码块，供文档预览、编辑分屏与需求详情复用。

use crate::preview::git::syntax::{Lang, highlight_line};
use gpui_kit::{
    component::{ActiveTheme, h_flex, tooltip::Tooltip, v_flex},
    prelude::FluentBuilder,
    *,
};
use std::{ops::Range, path::Path, rc::Rc};

/// Markdown 正文解析出的可点击链接目标。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::preview) enum MarkdownLink {
    /// Obsidian 双链 `[[target#anchor|alias]]` 或 `![[target]]`。
    Wiki {
        target: String,
        anchor: Option<String>,
    },
    /// 标准 Markdown 链接 `[label](href)`。
    Href(String),
}

impl MarkdownLink {
    /// 悬停提示文本。
    fn hint(&self) -> String {
        match self {
            Self::Wiki {
                target,
                anchor: Some(sec),
            } => format!("跳转 · {target}#{sec}"),
            Self::Wiki {
                target,
                anchor: None,
            } => format!("跳转 · {target}"),
            Self::Href(url) => {
                if url.starts_with("http://") || url.starts_with("https://") {
                    format!("在浏览器打开 · {url}")
                } else {
                    format!("跳转 · {url}")
                }
            }
        }
    }
}

/// 链接点击回调句柄。
pub(in crate::preview) type LinkHandler = Rc<dyn Fn(MarkdownLink, &mut Window, &mut App)>;

/// 单次渲染上下文（保存唯一 ID 计数与可选链接点击回调）。
struct RenderCtx<'a> {
    id_prefix: &'a str,
    next_id: usize,
    on_link: Option<&'a LinkHandler>,
}

impl<'a> RenderCtx<'a> {
    fn next_elem_id(&mut self, tag: &str) -> SharedString {
        let idx = self.next_id;
        self.next_id += 1;
        SharedString::from(format!("{}-{tag}-{idx}", self.id_prefix))
    }
}

/// 表格列对齐方式。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Alignment {
    Left,
    Center,
    Right,
}

/// 解析后的 GFM 管道表格。
#[derive(Clone, Debug, PartialEq, Eq)]
struct MarkdownTable {
    headers: Vec<String>,
    alignments: Vec<Alignment>,
    rows: Vec<Vec<String>>,
}

/// 行内富文本片段类型。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum InlineKind {
    Code,
    Bold,
    Italic,
    BoldItalic,
    Strike,
    Link,
}

/// 按 `|` 拆分表格行单元格，忽略转义 `\|` 与行内反引号代码中的竖线。
fn split_table_row(line: &str) -> Vec<String> {
    let mut s = line.trim();
    if let Some(rest) = s.strip_prefix('|') {
        s = rest;
    }
    if s.ends_with('|') {
        let mut backslashes = 0usize;
        for b in s[..s.len() - 1].bytes().rev() {
            if b == b'\\' {
                backslashes += 1;
            } else {
                break;
            }
        }
        if backslashes.is_multiple_of(2) {
            s = &s[..s.len() - 1];
        }
    }
    let mut cells = Vec::new();
    let mut cur = String::new();
    let mut chars = s.chars().peekable();
    let mut tick_len: usize = 0;
    while let Some(ch) = chars.next() {
        // GFM 表格中 `\|` 在正文与行内代码内均转义为字面量 `|`。
        if ch == '\\' {
            if let Some(&next) = chars.peek()
                && next == '|'
            {
                cur.push('|');
                chars.next();
                continue;
            }
            cur.push(ch);
            continue;
        }
        if ch == '`' {
            let mut run = 1usize;
            while chars.peek() == Some(&'`') {
                chars.next();
                run += 1;
            }
            for _ in 0..run {
                cur.push('`');
            }
            if tick_len == 0 {
                tick_len = run;
            } else if tick_len == run {
                tick_len = 0;
            }
            continue;
        }
        if ch == '|' && tick_len == 0 {
            cells.push(cur.trim().to_owned());
            cur.clear();
            continue;
        }
        cur.push(ch);
    }
    cells.push(cur.trim().to_owned());
    cells
}

/// 解析 GFM 表格分隔行（每列至少包含一个 `-`，允许首尾 `:` 对齐标记）。
fn parse_table_delimiter(line: &str) -> Option<Vec<Alignment>> {
    let trimmed = line.trim();
    if !trimmed.contains('|') && !trimmed.contains('-') {
        return None;
    }
    if !trimmed.contains('-') {
        return None;
    }
    let parts = split_table_row(trimmed);
    if parts.is_empty() {
        return None;
    }
    let mut aligns = Vec::with_capacity(parts.len());
    for raw in parts {
        let cell = raw.trim();
        if cell.is_empty() {
            return None;
        }
        let left = cell.starts_with(':');
        let right = cell.ends_with(':');
        let start = usize::from(left);
        let end = cell.len().saturating_sub(usize::from(right));
        if start >= end {
            return None;
        }
        let inner = &cell[start..end];
        if !inner.bytes().all(|b| b == b'-') {
            return None;
        }
        aligns.push(match (left, right) {
            (true, true) => Alignment::Center,
            (false, true) => Alignment::Right,
            _ => Alignment::Left,
        });
    }
    Some(aligns)
}

/// 将单元格数规整为表头列数（不足补空、超出合并至末列）。
fn normalize_row(mut row: Vec<String>, cols: usize) -> Vec<String> {
    if row.len() < cols {
        row.resize(cols, String::new());
    } else if row.len() > cols && cols > 0 {
        let tail = row.split_off(cols - 1).join(" | ");
        row.push(tail);
    }
    row
}

/// 尝试从 `lines[start]` 解析完整 GFM 表格，成功返回 `(table, next_index)`。
fn try_parse_table(lines: &[&str], start: usize) -> Option<(MarkdownTable, usize)> {
    let header_line = lines.get(start)?;
    let delim_line = lines.get(start + 1)?;
    if !header_line.contains('|') {
        return None;
    }
    let mut alignments = parse_table_delimiter(delim_line)?;
    let headers = split_table_row(header_line);
    if headers.is_empty() || headers.len() != alignments.len() {
        return None;
    }
    let cols = headers.len();
    alignments.resize(cols, Alignment::Left);
    let mut rows = Vec::new();
    let mut idx = start + 2;
    while let Some(line) = lines.get(idx) {
        let trimmed = line.trim();
        if trimmed.is_empty() || !trimmed.contains('|') {
            break;
        }
        if trimmed.starts_with("```") || trimmed.starts_with("~~~") {
            break;
        }
        rows.push(normalize_row(split_table_row(line), cols));
        idx += 1;
    }
    Some((
        MarkdownTable {
            headers,
            alignments,
            rows,
        },
        idx,
    ))
}

/// 估算可见显示宽度（CJK 宽字符计 1.8，ASCII 计 1.0）。
fn visual_width(text: &str) -> f32 {
    let (plain, _, _) = parse_inline_spans(text);
    plain
        .chars()
        .map(|c| if c.is_ascii() { 1.0 } else { 1.8 })
        .sum()
}

/// 按各列代表内容宽度（钳制在 `[5.0, 46.0]`）计算归一化列宽比例（总和 1.0）。
fn compute_column_weights(table: &MarkdownTable) -> Vec<f32> {
    let cols = table.headers.len();
    if cols == 0 {
        return Vec::new();
    }
    let mut widths = vec![5.0f32; cols];
    for (c, head) in table.headers.iter().enumerate() {
        widths[c] = widths[c].max(visual_width(head));
    }
    for row in &table.rows {
        for (c, cell) in row.iter().enumerate().take(cols) {
            widths[c] = widths[c].max(visual_width(cell));
        }
    }
    for w in &mut widths {
        *w = w.clamp(5.0, 46.0);
    }
    let sum: f32 = widths.iter().sum();
    if sum <= f32::EPSILON {
        vec![1.0 / cols as f32; cols]
    } else {
        widths.into_iter().map(|w| w / sum).collect()
    }
}

/// 在 `src[from..]` 中查找不越界且未转义的结束标记。
fn find_closing(src: &str, from: usize, needle: &str) -> Option<usize> {
    let bytes = src.as_bytes();
    let mut idx = from;
    while idx < src.len() {
        let rel = src[idx..].find(needle)?;
        let pos = idx + rel;
        let mut backslashes = 0usize;
        for b in bytes[..pos].iter().rev() {
            if *b == b'\\' {
                backslashes += 1;
            } else {
                break;
            }
        }
        if backslashes.is_multiple_of(2) {
            return Some(pos);
        }
        idx = pos + needle.len();
    }
    None
}

/// 行内解析结果：纯显示文本、样式区间与可点击链接区间。
type ParsedInline = (
    String,
    Vec<(Range<usize>, InlineKind)>,
    Vec<(Range<usize>, MarkdownLink)>,
);

/// 将 Markdown 行内文本解析为纯显示文本、样式区间与可点击链接区间（严格 UTF-8 边界、不重叠）。
fn parse_inline_spans(input: &str) -> ParsedInline {
    let mut plain = String::with_capacity(input.len());
    let mut spans = Vec::new();
    let mut links = Vec::new();
    let mut pos = 0usize;
    let len = input.len();
    while pos < len {
        let rest = &input[pos..];
        // 反斜杠转义常见 Markdown 标点
        if rest.starts_with('\\')
            && let Some(next_ch) = rest[1..].chars().next()
            && "\\`*_{}[]()#+-.!|~".contains(next_ch)
        {
            plain.push(next_ch);
            pos += 1 + next_ch.len_utf8();
            continue;
        }
        // 行内代码（支持多反引号定界）
        if rest.starts_with('`') {
            let ticks = rest.bytes().take_while(|&b| b == b'`').count();
            let delim = &rest[..ticks];
            let content_start = pos + ticks;
            if let Some(rel) = input[content_start..].find(delim) {
                let end = content_start + rel;
                let code = &input[content_start..end];
                let out_start = plain.len();
                plain.push_str(code);
                let out_end = plain.len();
                if out_end > out_start {
                    spans.push((out_start..out_end, InlineKind::Code));
                }
                pos = end + ticks;
                continue;
            }
        }
        // Obsidian 双链 `[[target#sec|alias]]` 或嵌入 `![[target]]`
        let wiki_prefix_len = if rest.starts_with("![[") {
            Some(3usize)
        } else if rest.starts_with("[[") {
            Some(2usize)
        } else {
            None
        };
        if let Some(pfx) = wiki_prefix_len
            && let Some(rel) = rest[pfx..].find("]]")
        {
            let inner = &rest[pfx..pfx + rel];
            let (dest_part, alias_part) = inner
                .split_once('|')
                .map(|(d, a)| (d.trim(), Some(a.trim())))
                .unwrap_or((inner.trim(), None));
            let (target_raw, anchor) = dest_part
                .split_once('#')
                .map(|(t, a)| {
                    (
                        t.trim(),
                        (!a.trim().is_empty()).then(|| a.trim().to_owned()),
                    )
                })
                .unwrap_or((dest_part, None));
            let label = alias_part
                .filter(|s| !s.is_empty())
                .unwrap_or(if !target_raw.is_empty() {
                    target_raw
                } else {
                    anchor.as_deref().unwrap_or("")
                });
            if !label.is_empty() && !target_raw.is_empty() {
                let out_start = plain.len();
                plain.push_str(label);
                let out_end = plain.len();
                spans.push((out_start..out_end, InlineKind::Link));
                links.push((
                    out_start..out_end,
                    MarkdownLink::Wiki {
                        target: target_raw.to_owned(),
                        anchor,
                    },
                ));
                pos += pfx + rel + 2;
                continue;
            }
        }
        // 标准 Markdown 链接 `[label](url)`
        if rest.starts_with('[')
            && let Some(close_bracket) = find_closing(input, pos + 1, "]")
            && input[close_bracket + 1..].starts_with('(')
            && let Some(close_paren) = find_closing(input, close_bracket + 2, ")")
        {
            let label = &input[pos + 1..close_bracket];
            let url = input[close_bracket + 2..close_paren].trim();
            let out_start = plain.len();
            plain.push_str(label);
            let out_end = plain.len();
            if out_end > out_start {
                spans.push((out_start..out_end, InlineKind::Link));
                if !url.is_empty() {
                    links.push((out_start..out_end, MarkdownLink::Href(url.to_owned())));
                }
            }
            pos = close_paren + 1;
            continue;
        }
        // 粗斜体 `***text***`
        if rest.starts_with("***")
            && !rest[3..].starts_with(' ')
            && let Some(end) = find_closing(input, pos + 3, "***")
            && end > pos + 3
        {
            let inner = &input[pos + 3..end];
            let out_start = plain.len();
            plain.push_str(inner);
            let out_end = plain.len();
            spans.push((out_start..out_end, InlineKind::BoldItalic));
            pos = end + 3;
            continue;
        }
        // 粗体 `**text**`
        if rest.starts_with("**")
            && !rest[2..].starts_with(' ')
            && let Some(end) = find_closing(input, pos + 2, "**")
            && end > pos + 2
        {
            let inner = &input[pos + 2..end];
            let out_start = plain.len();
            plain.push_str(inner);
            let out_end = plain.len();
            spans.push((out_start..out_end, InlineKind::Bold));
            pos = end + 2;
            continue;
        }
        // 删除线 `~~text~~`
        if rest.starts_with("~~")
            && !rest[2..].starts_with(' ')
            && let Some(end) = find_closing(input, pos + 2, "~~")
            && end > pos + 2
        {
            let inner = &input[pos + 2..end];
            let out_start = plain.len();
            plain.push_str(inner);
            let out_end = plain.len();
            spans.push((out_start..out_end, InlineKind::Strike));
            pos = end + 2;
            continue;
        }
        // 斜体 `*text*`
        if rest.starts_with('*')
            && !rest[1..].starts_with([' ', '*'])
            && let Some(end) = find_closing(input, pos + 1, "*")
            && end > pos + 1
        {
            let inner = &input[pos + 1..end];
            let out_start = plain.len();
            plain.push_str(inner);
            let out_end = plain.len();
            spans.push((out_start..out_end, InlineKind::Italic));
            pos = end + 1;
            continue;
        }
        if let Some(ch) = rest.chars().next() {
            plain.push(ch);
            pos += ch.len_utf8();
        } else {
            break;
        }
    }
    (plain, spans, links)
}

/// 将行内解析结果渲染为 GPUI `StyledText` 或带点击/悬停提示的 `InteractiveText`。
fn render_inline(text: &str, rctx: &mut RenderCtx<'_>, cx: &App) -> AnyElement {
    let (plain, spans, links) = parse_inline_spans(text);
    if spans.is_empty() {
        return plain.into_any_element();
    }
    let t = cx.theme();
    let runs = spans.into_iter().map(|(range, kind)| {
        let style = match kind {
            InlineKind::Code => HighlightStyle {
                color: Some(t.foreground),
                background_color: Some(t.muted.opacity(0.85)),
                ..Default::default()
            },
            InlineKind::Bold => HighlightStyle {
                font_weight: Some(FontWeight::SEMIBOLD),
                ..Default::default()
            },
            InlineKind::Italic => HighlightStyle {
                font_style: Some(FontStyle::Italic),
                ..Default::default()
            },
            InlineKind::BoldItalic => HighlightStyle {
                font_weight: Some(FontWeight::SEMIBOLD),
                font_style: Some(FontStyle::Italic),
                ..Default::default()
            },
            InlineKind::Strike => HighlightStyle {
                color: Some(t.muted_foreground),
                strikethrough: Some(StrikethroughStyle {
                    thickness: px(1.),
                    color: Some(t.muted_foreground),
                }),
                ..Default::default()
            },
            InlineKind::Link => HighlightStyle {
                color: Some(t.link),
                underline: Some(UnderlineStyle {
                    thickness: px(1.),
                    color: Some(t.link.opacity(0.65)),
                    wavy: false,
                }),
                ..Default::default()
            },
        };
        (range, style)
    });
    let styled = StyledText::new(plain).with_highlights(runs);
    if let Some(handler) = rctx.on_link
        && !links.is_empty()
    {
        let elem_id = rctx.next_elem_id("md-link");
        let ranges: Vec<Range<usize>> = links.iter().map(|(r, _)| r.clone()).collect();
        let targets: Vec<MarkdownLink> = links.iter().map(|(_, l)| l.clone()).collect();
        let click_targets = targets.clone();
        let tip_ranges = ranges.clone();
        let tip_targets = targets;
        let handler = Rc::clone(handler);
        return InteractiveText::new(elem_id, styled)
            .on_click(ranges, move |idx, window, cx| {
                if let Some(link) = click_targets.get(idx) {
                    handler(link.clone(), window, cx);
                }
            })
            .tooltip(move |char_idx, window, cx| {
                let hit = tip_ranges
                    .iter()
                    .position(|r| r.contains(&char_idx))
                    .and_then(|i| tip_targets.get(i))?;
                Some(Tooltip::new(hit.hint()).build(window, cx))
            })
            .into_any_element();
    }
    styled.into_any_element()
}

/// 将单个表格单元格按列宽权重、对齐方式与行内样式渲染。
fn table_cell(
    cell: &str,
    weight: f32,
    align: Alignment,
    header: bool,
    last_col: bool,
    rctx: &mut RenderCtx<'_>,
    cx: &App,
) -> Div {
    let base = div()
        .w(relative(weight))
        .min_w_0()
        .px_2p5()
        .py_1p5()
        .text_xs()
        .line_height(px(19.))
        .whitespace_normal()
        .when(!last_col, |el| {
            el.border_r_1()
                .border_color(cx.theme().border.opacity(0.65))
        })
        .when(header, |el| {
            el.font_weight(FontWeight::SEMIBOLD)
                .text_color(cx.theme().foreground)
        });
    let aligned = match align {
        Alignment::Left => base.text_left(),
        Alignment::Center => base.text_center(),
        Alignment::Right => base.text_right(),
    };
    aligned.child(render_inline(cell, rctx, cx))
}

/// 渲染完整 GFM 管道表格；列数 `>= 5` 时启用平滑横向滚动以免过度挤压。
fn render_table(
    table_idx: usize,
    table: &MarkdownTable,
    rctx: &mut RenderCtx<'_>,
    cx: &App,
) -> AnyElement {
    let weights = compute_column_weights(table);
    let cols = table.headers.len();
    let mut head_row = h_flex()
        .w_full()
        .items_stretch()
        .bg(cx.theme().muted.opacity(0.65))
        .border_b_1()
        .border_color(cx.theme().border);
    for (c, head) in table.headers.iter().enumerate() {
        let weight = weights.get(c).copied().unwrap_or(1.0 / cols.max(1) as f32);
        let align = table.alignments.get(c).copied().unwrap_or(Alignment::Left);
        head_row = head_row.child(table_cell(
            head,
            weight,
            align,
            true,
            c + 1 == cols,
            rctx,
            cx,
        ));
    }
    let mut body = v_flex().w_full().child(head_row);
    for (r_idx, row) in table.rows.iter().enumerate() {
        let last_row = r_idx + 1 == table.rows.len();
        let mut tr = h_flex()
            .w_full()
            .items_stretch()
            .when(r_idx % 2 == 1, |el| el.bg(cx.theme().muted.opacity(0.22)))
            .when(!last_row, |el| {
                el.border_b_1()
                    .border_color(cx.theme().border.opacity(0.65))
            });
        for (c, cell) in row.iter().enumerate() {
            let weight = weights.get(c).copied().unwrap_or(1.0 / cols.max(1) as f32);
            let align = table.alignments.get(c).copied().unwrap_or(Alignment::Left);
            tr = tr.child(table_cell(
                cell,
                weight,
                align,
                false,
                c + 1 == cols,
                rctx,
                cx,
            ));
        }
        body = body.child(tr);
    }
    let box_el = div()
        .w_full()
        .my_1()
        .rounded(px(6.))
        .border_1()
        .border_color(cx.theme().border)
        .overflow_hidden()
        .child(body);
    if cols >= 5 {
        div()
            .id(rctx.next_elem_id(&format!("md-tbl-{table_idx}")))
            .w_full()
            .overflow_x_scroll()
            .child(box_el.min_w(px(680.)))
            .into_any_element()
    } else {
        box_el.into_any_element()
    }
}

/// 识别有序列表前缀（如 `1. ` 或 `12. `），返回 `(序号标签, 正文)`。
fn parse_ordered_item(trimmed: &str) -> Option<(&str, &str)> {
    let digits = trimmed.bytes().take_while(|b| b.is_ascii_digit()).count();
    if digits == 0 || digits > 6 {
        return None;
    }
    let rest = trimmed.get(digits..)?;
    let content = rest.strip_prefix(". ")?;
    Some((&trimmed[..digits + 1], content))
}

/// 解析 GitHub/Obsidian Callout 标题行（如 `[!note] 说明`）。
fn parse_callout_head(first_line: &str) -> Option<(&'static str, String, CalloutTone)> {
    let rest = first_line.trim().strip_prefix("[!")?;
    let (tag, after) = rest.split_once(']')?;
    let kind = match tag.trim().to_ascii_lowercase().as_str() {
        "note" | "info" => ("说明", CalloutTone::Primary),
        "tip" | "hint" | "success" => ("提示", CalloutTone::Success),
        "important" => ("重要", CalloutTone::Primary),
        "warning" | "warn" => ("注意", CalloutTone::Warning),
        "caution" | "danger" | "bug" => ("警示", CalloutTone::Danger),
        _ => return None,
    };
    let custom = after.trim();
    let title = if custom.is_empty() {
        kind.0.to_owned()
    } else {
        custom.to_owned()
    };
    Some((kind.0, title, kind.1))
}

/// Callout 语义色键。
#[derive(Clone, Copy)]
enum CalloutTone {
    Primary,
    Success,
    Warning,
    Danger,
}

/// 渲染围栏代码块（附语言标签、复制按钮与词法高亮）。
fn flush_code(
    lang_tag: &str,
    lang: Lang,
    buf: &mut Vec<String>,
    dark: bool,
    rctx: &mut RenderCtx<'_>,
    cx: &App,
) -> Div {
    let raw_code = SharedString::from(buf.join("\n"));
    let copy_id = rctx.next_elem_id("md-code-copy");
    let blk = v_flex()
        .w_full()
        .p_2p5()
        .gap_1()
        .rounded(px(6.))
        .border_1()
        .border_color(cx.theme().border)
        .bg(cx.theme().muted.opacity(0.45))
        .child(
            h_flex()
                .w_full()
                .items_center()
                .justify_between()
                .child(
                    div()
                        .text_size(crate::themes::type_scale(cx).micro)
                        .text_color(cx.theme().muted_foreground)
                        .child(if lang_tag.is_empty() {
                            "text".to_owned()
                        } else {
                            lang_tag.to_owned()
                        }),
                )
                .child(crate::shell::CopyButton::new(copy_id).value(raw_code).tooltip("复制代码")),
        );
    let mut code_lines = v_flex()
        .w_full()
        .font_family(cx.theme().mono_font_family.clone())
        .text_size(cx.theme().mono_font_size)
        .text_xs()
        .line_height(px(19.));
    for line in buf.drain(..) {
        if lang != Lang::Plain {
            let hl = highlight_line(lang, &line, dark);
            code_lines = code_lines.child(
                div()
                    .whitespace_normal()
                    .child(StyledText::new(line).with_highlights(hl)),
            );
        } else {
            code_lines = code_lines.child(div().whitespace_normal().child(line));
        }
    }
    blk.child(code_lines)
}

/// 静态只读 Markdown 块级渲染（用于编辑分屏实时预览）。
pub(in crate::preview) fn render_markdown_preview(text: &str, cx: &App) -> Div {
    render_markdown_inner("md-preview", text, None, cx)
}

/// 支持正文双链、相对链接与外部 URL 点击跳转的 Markdown 块级渲染。
pub(in crate::preview) fn render_markdown_interactive(
    id_prefix: &str,
    text: &str,
    on_link: LinkHandler,
    cx: &App,
) -> Div {
    render_markdown_inner(id_prefix, text, Some(&on_link), cx)
}

/// 轻量原生 Markdown 块级渲染：标题、表格、Callout、引用、列表、分隔线与语法高亮代码块。
fn render_markdown_inner(
    id_prefix: &str,
    text: &str,
    on_link: Option<&LinkHandler>,
    cx: &App,
) -> Div {
    let dark = cx.theme().is_dark();
    let lines: Vec<&str> = text.lines().collect();
    let mut out = v_flex().w_full().gap_1p5();
    let mut rctx = RenderCtx {
        id_prefix,
        next_id: 0,
        on_link,
    };
    let mut i = 0usize;
    let mut table_idx = 0usize;
    while i < lines.len() {
        let line = lines[i];
        let trimmed = line.trim_start();
        let indent = line.len().saturating_sub(trimmed.len()).min(12) / 2;

        // 围栏代码块（支持 ``` 与 ~~~）
        let fence = if let Some(rest) = trimmed.strip_prefix("```") {
            Some(("```", rest))
        } else {
            trimmed.strip_prefix("~~~").map(|rest| ("~~~", rest))
        };
        if let Some((marker, rest)) = fence {
            let tag = rest.split_whitespace().next().unwrap_or("");
            let lang = if tag.is_empty() {
                Lang::Plain
            } else {
                Lang::from_path(Path::new(&format!("f.{tag}")))
            };
            let mut buf = Vec::new();
            i += 1;
            while i < lines.len() {
                if lines[i].trim_start().starts_with(marker) {
                    i += 1;
                    break;
                }
                buf.push(lines[i].to_owned());
                i += 1;
            }
            out = out.child(flush_code(tag, lang, &mut buf, dark, &mut rctx, cx));
            continue;
        }

        // GFM 管道表格
        if let Some((table, next_i)) = try_parse_table(&lines, i) {
            out = out.child(render_table(table_idx, &table, &mut rctx, cx));
            table_idx += 1;
            i = next_i;
            continue;
        }

        if trimmed.is_empty() {
            out = out.child(div().h(px(6.)));
            i += 1;
            continue;
        }

        if matches!(trimmed, "---" | "***" | "___") {
            out = out.child(div().w_full().h(px(1.)).my_1().bg(cx.theme().border));
            i += 1;
            continue;
        }

        // 标题 #..######
        let hashes = trimmed.bytes().take_while(|&b| b == b'#').count();
        if (1..=6).contains(&hashes) && trimmed.as_bytes().get(hashes) == Some(&b' ') {
            let content = &trimmed[hashes + 1..];
            let sz = match hashes {
                1 => 20.,
                2 => 17.,
                3 => 15.,
                _ => 14.,
            };
            out = out.child(
                div()
                    .w_full()
                    .mt_2()
                    .when(hashes <= 2, |el| {
                        el.pb_1()
                            .border_b_1()
                            .border_color(cx.theme().border.opacity(0.6))
                    })
                    .text_size(px(sz))
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(render_inline(content, &mut rctx, cx)),
            );
            i += 1;
            continue;
        }

        // 连续引用块 / GitHub & Obsidian Callout
        if trimmed.starts_with('>') {
            let mut quote_lines = Vec::new();
            while i < lines.len() {
                let t = lines[i].trim_start();
                if let Some(rest) = t.strip_prefix("> ") {
                    quote_lines.push(rest);
                } else if let Some(rest) = t.strip_prefix('>') {
                    quote_lines.push(rest);
                } else {
                    break;
                }
                i += 1;
            }
            if let Some(first) = quote_lines.first()
                && let Some((_, title, tone)) = parse_callout_head(first)
            {
                let accent = match tone {
                    CalloutTone::Primary => cx.theme().link,
                    CalloutTone::Success => cx.theme().success,
                    CalloutTone::Warning => cx.theme().warning,
                    CalloutTone::Danger => cx.theme().danger,
                };
                let mut callout = v_flex()
                    .w_full()
                    .my_1()
                    .pl_3()
                    .pr_3()
                    .py_2()
                    .gap_1()
                    .rounded_r(px(6.))
                    .border_l_2()
                    .border_color(accent)
                    .bg(accent.opacity(0.08))
                    .child(
                        div()
                            .text_xs()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(accent)
                            .child(title),
                    );
                for ql in quote_lines.iter().skip(1) {
                    if ql.trim().is_empty() {
                        continue;
                    }
                    callout = callout.child(
                        div()
                            .text_sm()
                            .line_height(px(21.))
                            .whitespace_normal()
                            .child(render_inline(ql, &mut rctx, cx)),
                    );
                }
                out = out.child(callout);
            } else {
                let mut quote = v_flex()
                    .w_full()
                    .pl_3()
                    .pr_2()
                    .py_1p5()
                    .gap_1()
                    .border_l_2()
                    .border_color(cx.theme().primary.opacity(0.6))
                    .bg(cx.theme().muted.opacity(0.28));
                for ql in quote_lines {
                    quote = quote.child(
                        div()
                            .text_sm()
                            .line_height(px(21.))
                            .text_color(cx.theme().muted_foreground)
                            .whitespace_normal()
                            .child(render_inline(ql, &mut rctx, cx)),
                    );
                }
                out = out.child(quote);
            }
            continue;
        }

        // 任务列表 / 无序列表
        if let Some(item) = trimmed
            .strip_prefix("- ")
            .or_else(|| trimmed.strip_prefix("* "))
        {
            let pad = px(8. + indent as f32 * 16.);
            if let Some(task) = item.strip_prefix("[ ] ") {
                out = out.child(
                    h_flex()
                        .gap_2()
                        .items_start()
                        .pl(pad)
                        .text_sm()
                        .line_height(px(21.))
                        .child(div().text_color(cx.theme().muted_foreground).child("☐"))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .whitespace_normal()
                                .child(render_inline(task, &mut rctx, cx)),
                        ),
                );
            } else if let Some(task) = item
                .strip_prefix("[x] ")
                .or_else(|| item.strip_prefix("[X] "))
            {
                out = out.child(
                    h_flex()
                        .gap_2()
                        .items_start()
                        .pl(pad)
                        .text_sm()
                        .line_height(px(21.))
                        .child(div().text_color(cx.theme().success).child("☑"))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .text_color(cx.theme().muted_foreground)
                                .whitespace_normal()
                                .child(render_inline(task, &mut rctx, cx)),
                        ),
                );
            } else {
                out = out.child(
                    h_flex()
                        .gap_2()
                        .items_start()
                        .pl(pad)
                        .text_sm()
                        .line_height(px(21.))
                        .child(div().text_color(cx.theme().muted_foreground).child("•"))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .whitespace_normal()
                                .child(render_inline(item, &mut rctx, cx)),
                        ),
                );
            }
            i += 1;
            continue;
        }

        // 有序列表
        if let Some((num, item)) = parse_ordered_item(trimmed) {
            let pad = px(8. + indent as f32 * 16.);
            out = out.child(
                h_flex()
                    .gap_2()
                    .items_start()
                    .pl(pad)
                    .text_sm()
                    .line_height(px(21.))
                    .child(
                        div()
                            .flex_shrink_0()
                            .text_color(cx.theme().muted_foreground)
                            .child(num.to_owned()),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .whitespace_normal()
                            .child(render_inline(item, &mut rctx, cx)),
                    ),
            );
            i += 1;
            continue;
        }

        // 普通段落
        out = out.child(
            div()
                .text_sm()
                .line_height(px(22.))
                .whitespace_normal()
                .child(render_inline(line, &mut rctx, cx)),
        );
        i += 1;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// GFM 表格解析应兼容对齐、转义竖线与行内代码中的管道符。
    #[::core::prelude::v1::test]
    fn parses_gfm_tables_with_escaped_pipes_and_code() {
        let lines = vec![
            "| Crate | 路径 | 说明 |",
            "| :--- | :---: | ---: |",
            "| `a \\| b` | `crates/a` | 含 `x | y` 示例 |",
            "| `b` | `crates/b` |",
        ];
        let Some((table, next)) = try_parse_table(&lines, 0) else {
            panic!("table should parse");
        };
        assert_eq!(next, 4);
        assert_eq!(
            table.alignments,
            vec![Alignment::Left, Alignment::Center, Alignment::Right]
        );
        assert_eq!(table.headers, vec!["Crate", "路径", "说明"]);
        assert_eq!(table.rows.len(), 2);
        assert_eq!(table.rows[0][0], "`a | b`");
        assert_eq!(table.rows[0][2], "含 `x | y` 示例");
        assert_eq!(table.rows[1], vec!["`b`", "`crates/b`", ""]);

        let weights = compute_column_weights(&table);
        assert_eq!(weights.len(), 3);
        let sum: f32 = weights.iter().sum();
        assert!((sum - 1.0).abs() < 0.001);
    }

    /// 普通文本与不合法分隔行不应被误识别为表格。
    #[::core::prelude::v1::test]
    fn rejects_non_table_pipe_lines() {
        let lines = vec!["a | b", "not a delimiter"];
        assert!(try_parse_table(&lines, 0).is_none());
        let mismatched = vec!["| a | b |", "| --- |", "| 1 | 2 |"];
        assert!(try_parse_table(&mismatched, 0).is_none());
    }

    /// 行内样式解析应生成严格有效 UTF-8 边界且不重叠的区间，并准确提取双链与标准链接目标。
    #[::core::prelude::v1::test]
    fn parses_inline_styles_and_wiki_links() {
        let input = "使用 `gitspace-domain`、**粗体**、*斜体*、~~废弃~~、[[docs/02-架构与交互设计#节|架构]]、[入口](README.md)";
        let (plain, spans, links) = parse_inline_spans(input);
        assert_eq!(plain, "使用 gitspace-domain、粗体、斜体、废弃、架构、入口");
        let mut last_end = 0usize;
        for (range, kind) in spans {
            assert!(range.start >= last_end);
            assert!(range.end <= plain.len());
            assert!(plain.is_char_boundary(range.start));
            assert!(plain.is_char_boundary(range.end));
            last_end = range.end;
            assert!(matches!(
                kind,
                InlineKind::Code
                    | InlineKind::Bold
                    | InlineKind::Italic
                    | InlineKind::Strike
                    | InlineKind::Link
            ));
        }
        assert_eq!(links.len(), 2);
        assert_eq!(
            links[0].1,
            MarkdownLink::Wiki {
                target: "docs/02-架构与交互设计".into(),
                anchor: Some("节".into()),
            }
        );
        assert_eq!(links[1].1, MarkdownLink::Href("README.md".into()));
    }
}
