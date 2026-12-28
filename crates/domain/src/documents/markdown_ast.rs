//! 基于 GFM Markdown AST 的纯领域块级与行内编译模型（零 GPUI、零 I/O）。
//! 供桌面端渲染器、缓存层与大纲/分屏滚动同步复用，确保与 `structure.rs` 共享同一解析源。

use super::structure::{heading_plain_text, next_unique_slug};
use markdown::{
    ParseOptions,
    mdast::{AlignKind, Node},
};
use std::{
    collections::{BTreeMap, BTreeSet},
    ops::Range,
};

/// GFM 表格列对齐方式。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TableAlign {
    /// 左对齐。
    Left,
    /// 居中对齐。
    Center,
    /// 右对齐。
    Right,
}

/// Obsidian / GFM Callout 语义色阶。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CalloutTone {
    /// 说明、信息、重要提示。
    Primary,
    /// 技巧、成功建议。
    Success,
    /// 注意、风险提醒。
    Warning,
    /// 危险、故障警示。
    Danger,
}

/// 行内富文本链接目标。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum InlineLink {
    /// Obsidian 双链 `[[target#anchor|alias]]` 或 `![[target]]`。
    Wiki {
        /// 归一化前的原始目标标识。
        target: String,
        /// 可选标题锚点。
        anchor: Option<String>,
    },
    /// 标准 Markdown 链接 `[label](href)`。
    Href(String),
}

/// 行内组合样式（支持嵌套加粗、斜体、删除线、代码与链接叠加）。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct InlineStyle {
    /// 加粗。
    pub bold: bool,
    /// 斜体。
    pub italic: bool,
    /// 删除线。
    pub strike: bool,
    /// 行内代码。
    pub code: bool,
    /// 链接外观。
    pub link: bool,
}

impl InlineStyle {
    /// 判断样式是否全部为默认值。
    pub fn is_plain(self) -> bool {
        !self.bold && !self.italic && !self.strike && !self.code && !self.link
    }
}

/// 段落内嵌图片引用（保留原始路径与替代说明，供渲染层按需展示缩略图）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InlineImage {
    /// Markdown 或 Obsidian 原始图片路径。
    pub raw_path: String,
    /// 图片说明文本（可能为空）。
    pub alt: String,
}

/// 编译后的行内富文本：纯文本 + 严格不重叠的 UTF-8 样式区间与可点击链接区间。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct InlineText {
    /// 拼接后的纯显示文本。
    pub plain: String,
    /// 样式区间（严格按升序、互不重叠、UTF-8 边界对齐）。
    pub spans: Vec<(Range<usize>, InlineStyle)>,
    /// 可点击链接区间（严格按升序、互不重叠、UTF-8 边界对齐）。
    pub links: Vec<(Range<usize>, InlineLink)>,
    /// 段落内嵌图片引用（保持与正文顺序一致，供渲染层展示缩略图）。
    pub images: Vec<InlineImage>,
}

/// 单个列表项（支持任务复选框与嵌套块）。
#[derive(Clone, Debug, PartialEq)]
pub struct ListItemBlock {
    /// 任务列表勾选状态（普通列表项为 `None`）。
    pub checked: Option<bool>,
    /// 列表项内的子块（通常为段落与嵌套列表）。
    pub blocks: Vec<MarkdownBlock>,
}

/// Markdown 顶层或嵌套块级元素。
#[derive(Clone, Debug, PartialEq)]
pub enum MarkdownBlock {
    /// 标题 H1–H6（附文档内唯一锚点 slug 与行号）。
    Heading {
        /// 标题层级 `1..=6`。
        depth: u8,
        /// 文档内唯一归一化锚点标识。
        slug: String,
        /// 起始行号（1-based）。
        line: usize,
        /// 行内富文本内容。
        inline: InlineText,
    },
    /// 普通段落（GFM 多行软换行合并后的单段）。
    Paragraph {
        /// 起始行号（1-based）。
        line: usize,
        /// 行内富文本内容。
        inline: InlineText,
    },
    /// 围栏或缩进代码块。
    Code {
        /// 语言标记（小写去空白，未标注时为空）。
        lang: String,
        /// 起始行号（1-based）。
        line: usize,
        /// 代码原文。
        code: String,
    },
    /// GFM 管道表格。
    Table {
        /// 起始行号（1-based）。
        line: usize,
        /// 表头单元格。
        headers: Vec<InlineText>,
        /// 各列对齐方式。
        alignments: Vec<TableAlign>,
        /// 数据行单元格。
        rows: Vec<Vec<InlineText>>,
        /// 按代表显示宽度归一化后的列宽比例（总和 1.0）。
        weights: Vec<f32>,
    },
    /// GitHub / Obsidian Callout（支持 `[!type]-` 默认折叠）。
    Callout {
        /// 折叠状态键（文档内稳定唯一）。
        id_key: String,
        /// 语义色阶。
        tone: CalloutTone,
        /// 展示标题。
        title: String,
        /// 是否默认折叠。
        default_collapsed: bool,
        /// 起始行号（1-based）。
        line: usize,
        /// 内部块元素。
        blocks: Vec<MarkdownBlock>,
    },
    /// 普通引用块。
    Quote {
        /// 起始行号（1-based）。
        line: usize,
        /// 引用内子块。
        blocks: Vec<MarkdownBlock>,
    },
    /// 有序或无序/任务列表。
    List {
        /// 是否为有序列表。
        ordered: bool,
        /// 有序列表起始序号。
        start: u32,
        /// 起始行号（1-based）。
        line: usize,
        /// 列表项集合。
        items: Vec<ListItemBlock>,
    },
    /// 独立成行的本地/远程图片引用。
    Image {
        /// 原始图片路径或 URL。
        raw_path: String,
        /// 图片替代文本。
        alt: String,
        /// 起始行号（1-based）。
        line: usize,
    },
    /// 水平分隔线。
    ThematicBreak {
        /// 起始行号（1-based）。
        line: usize,
    },
}

/// 完整编译后的 Markdown 文档模型（含锚点索引与源码行号映射）。
#[derive(Clone, Debug, Default, PartialEq)]
pub struct MarkdownDoc {
    /// 顶层块序列。
    pub blocks: Vec<MarkdownBlock>,
    /// 标题 `slug -> 顶层 blocks 索引`。
    pub heading_blocks: BTreeMap<String, usize>,
    /// `(起始行号 1-based, 顶层 blocks 索引)` 升序表，用于分屏滚动同步。
    pub line_to_block: Vec<(usize, usize)>,
}

/// 行内构建器：维护纯文本缓冲、当前样式栈以及不重叠区间合并。
#[derive(Default)]
struct InlineBuilder {
    plain: String,
    spans: Vec<(Range<usize>, InlineStyle)>,
    links: Vec<(Range<usize>, InlineLink)>,
    images: Vec<InlineImage>,
}

impl InlineBuilder {
    /// 追加带样式的文本片段，并与相邻同样式区间合并。
    fn push_text(&mut self, text: &str, style: InlineStyle) {
        if text.is_empty() {
            return;
        }
        let start = self.plain.len();
        self.plain.push_str(text);
        let end = self.plain.len();
        if style.is_plain() {
            return;
        }
        if !style.link
            && let Some((prev_range, prev_style)) = self.spans.last_mut()
            && prev_range.end == start
            && *prev_style == style
        {
            prev_range.end = end;
        } else {
            self.spans.push((start..end, style));
        }
    }

    /// 追加可点击链接文本，保证链接区间与样式区间严格对齐且不重叠。
    fn push_link(&mut self, label: &str, link: InlineLink, mut style: InlineStyle) {
        if label.is_empty() {
            return;
        }
        style.link = true;
        let start = self.plain.len();
        self.push_text(label, style);
        let end = self.plain.len();
        if end > start {
            self.links.push((start..end, link));
        }
    }

    fn finish(self) -> InlineText {
        InlineText {
            plain: self.plain,
            spans: self.spans,
            links: self.links,
            images: self.images,
        }
    }
}

/// 判断目标字符串是否为常见本地图片文件名。
fn is_image_ext(target: &str) -> bool {
    let clean = target.split(['#', '?', '|']).next().unwrap_or("").trim();
    let Some((_, ext)) = clean.rsplit_once('.') else {
        return false;
    };
    matches!(
        ext.to_ascii_lowercase().as_str(),
        "png" | "jpg" | "jpeg" | "webp" | "gif" | "bmp" | "ico" | "svg"
    )
}

/// 从普通文本段解析 Obsidian `[[target#anchor|alias]]` 及 `![[target|alias]]`（支持转义 `\|`）。
fn push_text_with_wiki(builder: &mut InlineBuilder, text: &str, style: InlineStyle) {
    let mut pos = 0usize;
    while pos < text.len() {
        let rest = &text[pos..];
        let Some(rel) = rest.find("[[") else {
            builder.push_text(rest, style);
            break;
        };
        let open_pos = pos + rel;
        let is_embed = open_pos > 0 && text.as_bytes().get(open_pos - 1) == Some(&b'!');
        let prefix_start = if is_embed { open_pos - 1 } else { open_pos };
        if prefix_start > pos {
            builder.push_text(&text[pos..prefix_start], style);
        }
        let after_open = open_pos + 2;
        let Some(close_rel) = text[after_open..].find("]]") else {
            builder.push_text(&text[prefix_start..], style);
            break;
        };
        let inner = &text[after_open..after_open + close_rel];
        if let Some(nested) = inner.find("[[") {
            builder.push_text(&text[prefix_start..after_open + nested], style);
            pos = after_open + nested;
            continue;
        }
        let (dest_part, alias_part) = inner
            .split_once('|')
            .map(|(d, a)| (d.trim_end_matches('\\').trim(), Some(a.trim())))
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
            .map(str::to_owned)
            .unwrap_or_else(|| {
                if !target_raw.is_empty() {
                    target_raw.to_owned()
                } else {
                    anchor.clone().unwrap_or_default()
                }
            });
        if is_embed && is_image_ext(target_raw) {
            let shown = if label.is_empty() {
                format!("[图片: {target_raw}]")
            } else {
                format!("[图片: {label}]")
            };
            builder.images.push(InlineImage {
                raw_path: target_raw.to_owned(),
                alt: if alias_part.is_some() {
                    label
                } else {
                    String::new()
                },
            });
            builder.push_text(
                &shown,
                InlineStyle {
                    italic: true,
                    ..style
                },
            );
            pos = after_open + close_rel + 2;
            continue;
        }
        if !label.is_empty() && !target_raw.is_empty() {
            builder.push_link(
                &label,
                InlineLink::Wiki {
                    target: target_raw.to_owned(),
                    anchor,
                },
                style,
            );
            pos = after_open + close_rel + 2;
            continue;
        }
        builder.push_text(&text[prefix_start..after_open + close_rel + 2], style);
        pos = after_open + close_rel + 2;
    }
}

/// 递归拍平 AST 行内节点，完整保留嵌套加粗、斜体、删除线、代码与链接语义。
fn collect_inline_node(
    node: &Node,
    style: InlineStyle,
    in_link: Option<&InlineLink>,
    builder: &mut InlineBuilder,
) {
    match node {
        Node::Text(t) => {
            if let Some(link) = in_link {
                builder.push_link(&t.value, link.clone(), style);
            } else {
                push_text_with_wiki(builder, &t.value, style);
            }
        }
        Node::InlineCode(c) => {
            let next = InlineStyle {
                code: true,
                ..style
            };
            if let Some(link) = in_link {
                builder.push_link(&c.value, link.clone(), next);
            } else {
                builder.push_text(&c.value, next);
            }
        }
        Node::Strong(s) => {
            let next = InlineStyle {
                bold: true,
                ..style
            };
            for child in &s.children {
                collect_inline_node(child, next, in_link, builder);
            }
        }
        Node::Emphasis(e) => {
            let next = InlineStyle {
                italic: true,
                ..style
            };
            for child in &e.children {
                collect_inline_node(child, next, in_link, builder);
            }
        }
        Node::Delete(d) => {
            let next = InlineStyle {
                strike: true,
                ..style
            };
            for child in &d.children {
                collect_inline_node(child, next, in_link, builder);
            }
        }
        Node::Link(link) => {
            let target = InlineLink::Href(link.url.clone());
            let next = InlineStyle {
                link: true,
                ..style
            };
            if link.children.is_empty() {
                builder.push_link(&link.url, target, next);
            } else {
                for child in &link.children {
                    collect_inline_node(child, next, Some(&target), builder);
                }
            }
        }
        Node::Image(img) => {
            let alt_trimmed = img.alt.trim();
            let shown = if alt_trimmed.is_empty() {
                format!("[图片: {}]", img.url)
            } else {
                format!("[图片: {alt_trimmed}]")
            };
            builder.images.push(InlineImage {
                raw_path: img.url.clone(),
                alt: alt_trimmed.to_owned(),
            });
            let next = InlineStyle {
                italic: true,
                ..style
            };
            if let Some(link) = in_link {
                builder.push_link(&shown, link.clone(), next);
            } else {
                builder.push_text(&shown, next);
            }
        }
        Node::Break(_) => {
            builder.push_text("\n", style);
        }
        Node::Html(h) => {
            let cleaned = strip_html_comments(&h.value);
            if !cleaned.trim().is_empty() {
                builder.push_text(&cleaned, style);
            }
        }
        _ => {
            if let Some(children) = node.children() {
                for child in children {
                    collect_inline_node(child, style, in_link, builder);
                }
            }
        }
    }
}

/// 将一组 AST 行内子节点编译为 `InlineText`。
fn compile_inline(children: &[Node]) -> InlineText {
    let mut builder = InlineBuilder::default();
    for child in children {
        collect_inline_node(child, InlineStyle::default(), None, &mut builder);
    }
    builder.finish()
}

/// 提取节点起始行号（1-based，加行偏移）。
fn node_line(node: &Node, line_offset: usize) -> usize {
    node.position()
        .map(|p| line_offset + p.start.line)
        .unwrap_or(line_offset + 1)
}

/// 计算单单元格显示宽度（CJK 计 1.8，ASCII 计 1.0）。
fn visual_width(inline: &InlineText) -> f32 {
    inline
        .plain
        .chars()
        .map(|c| if c.is_ascii() { 1.0 } else { 1.8 })
        .sum()
}

/// 计算表格各列归一化宽度权重（钳制 `[5.0, 46.0]`）。
fn table_weights(headers: &[InlineText], rows: &[Vec<InlineText>]) -> Vec<f32> {
    let cols = headers.len();
    if cols == 0 {
        return Vec::new();
    }
    let mut widths = vec![5.0f32; cols];
    for (c, head) in headers.iter().enumerate() {
        widths[c] = widths[c].max(visual_width(head));
    }
    for row in rows {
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

/// 解析 GitHub / Obsidian Callout 标记（支持 `[!note]`、`[!note]+`、`[!note]-` 及自定义标题）。
fn parse_callout_marker(first_line: &str) -> Option<(CalloutTone, String, bool)> {
    let trimmed = first_line.trim();
    let rest = trimmed.strip_prefix("[!")?;
    let (tag, after_bracket) = rest.split_once(']')?;
    let (default_label, tone) = match tag.trim().to_ascii_lowercase().as_str() {
        "note" | "info" | "abstract" | "summary" => ("说明", CalloutTone::Primary),
        "tip" | "hint" | "success" | "check" => ("提示", CalloutTone::Success),
        "important" | "example" => ("重要", CalloutTone::Primary),
        "warning" | "warn" | "question" | "faq" => ("注意", CalloutTone::Warning),
        "caution" | "danger" | "bug" | "failure" => ("警示", CalloutTone::Danger),
        _ => return None,
    };
    let (default_collapsed, after_fold) = if let Some(s) = after_bracket.strip_prefix('-') {
        (true, s)
    } else if let Some(s) = after_bracket.strip_prefix('+') {
        (false, s)
    } else {
        (false, after_bracket)
    };
    let custom = after_fold.trim();
    let title = if custom.is_empty() {
        default_label.to_owned()
    } else {
        custom.to_owned()
    };
    Some((tone, title, default_collapsed))
}

/// 判断段落是否只包含单个 `![[img|alt]]` Obsidian 嵌入图片。
fn parse_standalone_wiki_image(children: &[Node], line: usize) -> Option<MarkdownBlock> {
    if children.len() != 1 {
        return None;
    }
    let Node::Text(t) = &children[0] else {
        return None;
    };
    let trimmed = t.value.trim();
    let inner = trimmed.strip_prefix("![[")?.strip_suffix("]]")?;
    if inner.contains("]]") || inner.contains("[[") || inner.contains('\n') {
        return None;
    }
    let (dest, alias) = inner
        .split_once('|')
        .map(|(d, a)| (d.trim(), a.trim()))
        .unwrap_or((inner.trim(), ""));
    if !is_image_ext(dest) {
        return None;
    }
    Some(MarkdownBlock::Image {
        raw_path: dest.to_owned(),
        alt: alias.to_owned(),
        line,
    })
}

/// 从段落首行内联 AST 节点切分出 Callout 标题行与剩余内联节点（保留加粗、代码、超链与双链）。
fn split_callout_first_paragraph(children: &[Node]) -> Option<(String, Vec<Node>)> {
    let mut marker = String::new();
    let mut rest = Vec::new();
    let mut found_nl = false;
    for child in children {
        if found_nl {
            rest.push(child.clone());
            continue;
        }
        match child {
            Node::Text(t) => {
                if let Some((before, after)) = t.value.split_once('\n') {
                    marker.push_str(before);
                    found_nl = true;
                    if !after.is_empty() {
                        let mut cloned = t.clone();
                        cloned.value = after.to_owned();
                        rest.push(Node::Text(cloned));
                    }
                } else {
                    marker.push_str(&t.value);
                }
            }
            Node::Break(_) => {
                found_nl = true;
            }
            other => {
                marker.push_str(&heading_plain_text(std::slice::from_ref(other)));
            }
        }
    }
    Some((marker, rest))
}

/// 尝试将 `Blockquote` 的首段首行识别为 Obsidian Callout，并返回剩余内部块。
fn try_parse_callout(
    children: &[Node],
    line: usize,
    line_offset: usize,
    callout_seq: &mut usize,
    used_slugs: &mut BTreeSet<String>,
) -> Option<MarkdownBlock> {
    let first = children.first()?;
    let Node::Paragraph(p) = first else {
        return None;
    };
    let (first_line, rest_inlines) = split_callout_first_paragraph(&p.children)?;
    let (tone, title, default_collapsed) = parse_callout_marker(&first_line)?;
    let mut body_blocks = Vec::new();
    if !rest_inlines.is_empty() {
        let inline = compile_inline(&rest_inlines);
        if !inline.plain.trim().is_empty() {
            body_blocks.push(MarkdownBlock::Paragraph {
                line: line + 1,
                inline,
            });
        }
    }
    for child in children.iter().skip(1) {
        if let Some(b) = compile_block(child, line_offset, callout_seq, used_slugs) {
            body_blocks.push(b);
        }
    }
    let id_key = format!("callout-{line}-{callout_seq}");
    *callout_seq += 1;
    Some(MarkdownBlock::Callout {
        id_key,
        tone,
        title,
        default_collapsed,
        line,
        blocks: body_blocks,
    })
}

/// 收集块及其子块中出现的全部标题锚点 slug，并统一映射至外层顶层块索引。
fn collect_block_heading_slugs(
    block: &MarkdownBlock,
    top_idx: usize,
    out: &mut BTreeMap<String, usize>,
) {
    match block {
        MarkdownBlock::Heading { slug, .. } => {
            out.entry(slug.clone()).or_insert(top_idx);
        }
        MarkdownBlock::Callout { blocks, .. } | MarkdownBlock::Quote { blocks, .. } => {
            for b in blocks {
                collect_block_heading_slugs(b, top_idx, out);
            }
        }
        MarkdownBlock::List { items, .. } => {
            for item in items {
                for b in &item.blocks {
                    collect_block_heading_slugs(b, top_idx, out);
                }
            }
        }
        _ => {}
    }
}

/// 将单个 mdast 块节点编译为 `MarkdownBlock`。
fn compile_block(
    node: &Node,
    line_offset: usize,
    callout_seq: &mut usize,
    used_slugs: &mut BTreeSet<String>,
) -> Option<MarkdownBlock> {
    let line = node_line(node, line_offset);
    match node {
        Node::Heading(h) => {
            let inline = compile_inline(&h.children);
            let slug = next_unique_slug(&heading_plain_text(&h.children), used_slugs);
            Some(MarkdownBlock::Heading {
                depth: h.depth,
                slug,
                line,
                inline,
            })
        }
        Node::Paragraph(p) => {
            if p.children.len() == 1
                && let Node::Image(img) = &p.children[0]
            {
                return Some(MarkdownBlock::Image {
                    raw_path: img.url.clone(),
                    alt: img.alt.clone(),
                    line,
                });
            }
            if let Some(img_block) = parse_standalone_wiki_image(&p.children, line) {
                return Some(img_block);
            }
            Some(MarkdownBlock::Paragraph {
                line,
                inline: compile_inline(&p.children),
            })
        }
        Node::Code(c) => Some(MarkdownBlock::Code {
            lang: c
                .lang
                .as_deref()
                .unwrap_or("")
                .split_whitespace()
                .next()
                .unwrap_or("")
                .to_ascii_lowercase(),
            line,
            code: c.value.clone(),
        }),
        Node::ThematicBreak(_) => Some(MarkdownBlock::ThematicBreak { line }),
        Node::Table(tbl) => {
            let alignments: Vec<TableAlign> = tbl
                .align
                .iter()
                .map(|a| match a {
                    AlignKind::Center => TableAlign::Center,
                    AlignKind::Right => TableAlign::Right,
                    AlignKind::Left | AlignKind::None => TableAlign::Left,
                })
                .collect();
            let mut row_iter = tbl.children.iter();
            let headers = match row_iter.next() {
                Some(Node::TableRow(r)) => r
                    .children
                    .iter()
                    .map(|cell| match cell {
                        Node::TableCell(tc) => compile_inline(&tc.children),
                        _ => InlineText::default(),
                    })
                    .collect::<Vec<_>>(),
                _ => Vec::new(),
            };
            let cols = headers.len().max(alignments.len());
            let mut rows = Vec::new();
            for row_node in row_iter {
                if let Node::TableRow(r) = row_node {
                    let mut cells: Vec<InlineText> = r
                        .children
                        .iter()
                        .map(|cell| match cell {
                            Node::TableCell(tc) => compile_inline(&tc.children),
                            _ => InlineText::default(),
                        })
                        .collect();
                    if cells.len() < cols {
                        cells.resize(cols, InlineText::default());
                    } else if cells.len() > cols {
                        cells.truncate(cols);
                    }
                    rows.push(cells);
                }
            }
            let weights = table_weights(&headers, &rows);
            Some(MarkdownBlock::Table {
                line,
                headers,
                alignments,
                rows,
                weights,
            })
        }
        Node::Blockquote(bq) => {
            if let Some(callout) =
                try_parse_callout(&bq.children, line, line_offset, callout_seq, used_slugs)
            {
                return Some(callout);
            }
            let blocks = bq
                .children
                .iter()
                .filter_map(|child| compile_block(child, line_offset, callout_seq, used_slugs))
                .collect();
            Some(MarkdownBlock::Quote { line, blocks })
        }
        Node::List(list) => {
            let items = list
                .children
                .iter()
                .filter_map(|child| match child {
                    Node::ListItem(item) => {
                        let blocks = item
                            .children
                            .iter()
                            .filter_map(|b| compile_block(b, line_offset, callout_seq, used_slugs))
                            .collect();
                        Some(ListItemBlock {
                            checked: item.checked,
                            blocks,
                        })
                    }
                    _ => None,
                })
                .collect();
            Some(MarkdownBlock::List {
                ordered: list.ordered,
                start: list.start.unwrap_or(1),
                line,
                items,
            })
        }
        Node::Html(h) => {
            let cleaned = strip_html_comments(&h.value);
            if cleaned.trim().is_empty() {
                None
            } else {
                let mut builder = InlineBuilder::default();
                builder.push_text(&cleaned, InlineStyle::default());
                Some(MarkdownBlock::Paragraph {
                    line,
                    inline: builder.finish(),
                })
            }
        }
        _ => None,
    }
}

/// 循环剥离 HTML 注释片段 `<!-- ... -->`，避免机器托管锚点渲染为正文可见文本。
fn strip_html_comments(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut rest = raw;
    while let Some(start) = rest.find("<!--") {
        out.push_str(&rest[..start]);
        let after_open = &rest[start + 4..];
        if let Some(end) = after_open.find("-->") {
            rest = &after_open[end + 3..];
        } else {
            return out;
        }
    }
    out.push_str(rest);
    out
}

/// 将 Markdown 正文按 GFM AST 编译为结构化渲染块、锚点映射与源码行号索引。
/// `line_offset` 为正文起始行前的行数（用于与含 Frontmatter 的原文行号对齐）。
pub fn parse_markdown_doc(body: &str, line_offset: usize) -> MarkdownDoc {
    let Ok(tree) = markdown::to_mdast(body, &ParseOptions::gfm()) else {
        let mut builder = InlineBuilder::default();
        builder.push_text(body, InlineStyle::default());
        return MarkdownDoc {
            blocks: vec![MarkdownBlock::Paragraph {
                line: line_offset + 1,
                inline: builder.finish(),
            }],
            heading_blocks: BTreeMap::new(),
            line_to_block: vec![(line_offset + 1, 0)],
        };
    };
    let mut blocks = Vec::new();
    let mut heading_blocks = BTreeMap::new();
    let mut line_to_block = Vec::new();
    let mut callout_seq = 0usize;
    let mut used_slugs = BTreeSet::new();
    if let Some(children) = tree.children() {
        for child in children {
            if let Some(block) =
                compile_block(child, line_offset, &mut callout_seq, &mut used_slugs)
            {
                let idx = blocks.len();
                collect_block_heading_slugs(&block, idx, &mut heading_blocks);
                let line = match &block {
                    MarkdownBlock::Heading { line, .. }
                    | MarkdownBlock::Paragraph { line, .. }
                    | MarkdownBlock::Code { line, .. }
                    | MarkdownBlock::Table { line, .. }
                    | MarkdownBlock::Callout { line, .. }
                    | MarkdownBlock::Quote { line, .. }
                    | MarkdownBlock::List { line, .. }
                    | MarkdownBlock::Image { line, .. }
                    | MarkdownBlock::ThematicBreak { line } => *line,
                };
                line_to_block.push((line, idx));
                blocks.push(block);
            }
        }
    }
    MarkdownDoc {
        blocks,
        heading_blocks,
        line_to_block,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 验证多行软换行合并、嵌套行内样式、GFM 表格权重、Callout 默认折叠与行号锚点索引。
    #[test]
    fn parses_gfm_ast_blocks_nested_inlines_callouts_and_maps() {
        let src = "# 总览\n\n第一行\n第二行\n\n包含 **加粗含 `代码` 与 [[DOC-2#节|文档二]]** 及 ~~删除~~。\n\n> [!warning]- 注意事项\n> 折叠正文\n\n| 名称 | 说明 |\n| :--- | ---: |\n| [[DOC-3\\|三号]] | 内容 |\n\n```rust\nfn main() {}\n```\n";
        let doc = parse_markdown_doc(src, 0);
        assert_eq!(doc.heading_blocks.get("总览"), Some(&0));
        assert!(doc.line_to_block.len() >= 5);

        // 多行段落应合并为单个 Paragraph 块。
        let Some(MarkdownBlock::Paragraph { inline: p1, .. }) = doc.blocks.get(1) else {
            panic!("expected paragraph block at index 1");
        };
        assert!(p1.plain.contains("第一行") && p1.plain.contains("第二行"));

        // 嵌套粗体 + 行内代码 + 双链应保持不重叠合法 UTF-8 区间。
        let Some(MarkdownBlock::Paragraph { inline: p2, .. }) = doc.blocks.get(2) else {
            panic!("expected nested inline paragraph at index 2");
        };
        assert_eq!(p2.links.len(), 1);
        assert_eq!(
            p2.links[0].1,
            InlineLink::Wiki {
                target: "DOC-2".into(),
                anchor: Some("节".into()),
            }
        );
        let mut last = 0usize;
        for (r, st) in &p2.spans {
            assert!(r.start >= last && r.end <= p2.plain.len());
            assert!(p2.plain.is_char_boundary(r.start) && p2.plain.is_char_boundary(r.end));
            assert!(!st.is_plain());
            last = r.end;
        }
        assert!(p2.spans.iter().any(|(_, s)| s.bold && s.code));
        assert!(p2.spans.iter().any(|(_, s)| s.bold && s.link));
        assert!(p2.spans.iter().any(|(_, s)| s.strike));

        // Callout 默认折叠标记应解析为 default_collapsed = true。
        let Some(MarkdownBlock::Callout {
            tone,
            title,
            default_collapsed,
            blocks,
            ..
        }) = doc.blocks.get(3)
        else {
            panic!("expected callout block at index 3");
        };
        assert_eq!(*tone, CalloutTone::Warning);
        assert_eq!(title, "注意事项");
        assert!(*default_collapsed);
        assert_eq!(blocks.len(), 1);

        // GFM 表格与转义 `\|` 双链应准确解析并计算权重。
        let Some(MarkdownBlock::Table {
            headers,
            alignments,
            rows,
            weights,
            ..
        }) = doc.blocks.get(4)
        else {
            panic!("expected table block at index 4");
        };
        assert_eq!(headers.len(), 2);
        assert_eq!(*alignments, vec![TableAlign::Left, TableAlign::Right]);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0][0].links.len(), 1);
        let sum: f32 = weights.iter().sum();
        assert!((sum - 1.0).abs() < 0.001);
    }

    #[test]
    fn html_comments_are_stripped_inline_and_block() {
        let src = "\
前文 <!-- 行内隐藏注释 --> 后文

<!--
多行管理标记
MANAGED:START
-->

保留段落
";
        let doc = parse_markdown_doc(src, 0);
        let rendered: String = doc
            .blocks
            .iter()
            .filter_map(|b| match b {
                MarkdownBlock::Paragraph { inline, .. } => Some(inline.plain.as_str()),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("\n");
        assert!(rendered.contains("前文"));
        assert!(rendered.contains("后文"));
        assert!(rendered.contains("保留段落"));
        assert!(!rendered.contains("行内隐藏注释"));
        assert!(!rendered.contains("MANAGED:START"));
    }

    #[test]
    fn inline_images_are_preserved_in_paragraph_metadata() {
        let src = "前文 ![说明图](assets/a.png) 中间 ![[b.png|图B]] 后文\n";
        let doc = parse_markdown_doc(src, 0);
        let Some(MarkdownBlock::Paragraph { inline, .. }) = doc.blocks.first() else {
            panic!("expected paragraph block");
        };
        assert_eq!(inline.images.len(), 2);
        assert_eq!(
            inline.images[0],
            InlineImage {
                raw_path: "assets/a.png".into(),
                alt: "说明图".into(),
            }
        );
        assert_eq!(
            inline.images[1],
            InlineImage {
                raw_path: "b.png".into(),
                alt: "图B".into(),
            }
        );
        assert!(inline.plain.contains("[图片: 说明图]"));
        assert!(inline.plain.contains("[图片: 图B]"));
    }
}
