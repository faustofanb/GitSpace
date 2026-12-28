//! 基于 `gitspace-domain` GFM AST 的双阶段缓存 Markdown 渲染器。
//! 支持：
//! - 后台预编译与 `(文档, 指纹, 深浅主题)` 缓存（代码块语法高亮预计算）
//! - 嵌套行内样式（粗体/斜体/删除线/行内代码/双链/标准链接）
//! - Obsidian 悬停预览卡片（`Tooltip::element`）与断链波浪下划线提示
//! - 安全本地相对图片解析（缺失/越界时显示降级占位卡片）
//! - 可折叠 Callout（`[!type]-` 默认折叠）、GFM 表格（宽表横向滚动）、任务/嵌套列表
//! - 输出 `Vec<AnyElement>` 与 `heading_blocks` / `line_to_block` 映射，支持锚点跳转与分屏同步滚动

use crate::preview::git::syntax::{Lang, highlight_line};
use gitspace_domain::documents::{
    CalloutTone, InlineLink, InlineStyle, InlineText, MarkdownBlock, MarkdownDoc, TableAlign,
    parse_markdown_doc,
};
use gpui_kit::{
    component::{ActiveTheme, h_flex, tooltip::Tooltip, v_flex},
    prelude::FluentBuilder,
    *,
};
use std::{
    collections::{BTreeMap, BTreeSet},
    ops::Range,
    path::{Path, PathBuf},
    rc::Rc,
};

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
    /// 从领域层 `InlineLink` 转换。
    fn from_inline(link: &InlineLink) -> Self {
        match link {
            InlineLink::Wiki { target, anchor } => Self::Wiki {
                target: target.clone(),
                anchor: anchor.clone(),
            },
            InlineLink::Href(url) => Self::Href(url.clone()),
        }
    }

    /// 判断是否为外部 HTTP(S) 链接。
    fn is_external(&self) -> bool {
        matches!(
            self,
            Self::Href(url) if url.starts_with("http://") || url.starts_with("https://")
        )
    }

    /// 悬停提示默认文案。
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
            Self::Href(url) if self.is_external() => format!("在浏览器打开 · {url}"),
            Self::Href(url) => format!("跳转 · {url}"),
        }
    }
}

/// 悬停双链预览卡片所需元数据（由上层从当前 `Library` 快照解析）。
#[derive(Clone, Debug)]
pub(in crate::preview) struct LinkPreviewInfo {
    /// 目标文档标题或未命中目标名。
    pub title: String,
    /// 来源域短标签（如「知识库」「需求」「项目 · 只读」）。
    pub origin_label: String,
    /// 最多展示 3 个标签。
    pub tags: Vec<String>,
    /// 正文前 3 行摘要。
    pub excerpt: String,
    /// 是否成功解析到同区文档。
    pub resolved: bool,
}

/// 链接点击回调句柄。
pub(in crate::preview) type LinkHandler = Rc<dyn Fn(MarkdownLink, &mut Window, &mut App)>;

/// 双链悬停预览解析器（仅在悬停 Tooltip 回调中惰性执行）。
pub(in crate::preview) type LinkPreviewResolver =
    Rc<dyn Fn(&MarkdownLink) -> Option<LinkPreviewInfo>>;

/// 轻量链接可达性判定器（零正文读取与摘要分配，仅用于标记断链波浪下划线）。
pub(in crate::preview) type LinkResolvedChecker = Rc<dyn Fn(&MarkdownLink) -> bool>;

/// 安全本地图片绝对路径解析器。
pub(in crate::preview) type ImageResolver = Rc<dyn Fn(&str) -> Option<PathBuf>>;

/// Callout 折叠状态切换回调。
pub(in crate::preview) type CalloutToggleHandler = Rc<dyn Fn(String, &mut Window, &mut App)>;

/// 渲染钩子集合（全部可选，兼容需求详情等轻场景复用）。
#[derive(Default)]
pub(in crate::preview) struct MarkdownRenderHooks<'a> {
    pub on_link: Option<&'a LinkHandler>,
    pub link_preview: Option<&'a LinkPreviewResolver>,
    pub link_resolved: Option<&'a LinkResolvedChecker>,
    pub image_resolver: Option<&'a ImageResolver>,
    pub toggled_callouts: Option<&'a BTreeSet<String>>,
    pub on_toggle_callout: Option<&'a CalloutToggleHandler>,
    pub highlight_slug: Option<&'a str>,
}

/// 预编译语法高亮行序列 `(原文, 高亮区间)`。
type HighlightedLines = Vec<(String, Vec<(Range<usize>, HighlightStyle)>)>;

/// 预编译 Markdown 缓存对象：保存领域 AST 块序列及代码块语法高亮结果。
#[derive(Clone)]
pub(in crate::preview) struct CompiledMarkdown {
    pub doc: MarkdownDoc,
    /// 以代码块所在 `line` 为键缓存预计算高亮行。
    code_highlights: BTreeMap<usize, HighlightedLines>,
}

impl CompiledMarkdown {
    /// 在后台线程或按需预编译 Markdown 正文并缓存所有围栏代码块语法高亮。
    pub(in crate::preview) fn compile(body: &str, line_offset: usize, dark: bool) -> Self {
        let doc = parse_markdown_doc(body, line_offset);
        let mut code_highlights = BTreeMap::new();
        collect_code_highlights(&doc.blocks, dark, &mut code_highlights);
        Self {
            doc,
            code_highlights,
        }
    }

    /// 按源码行号二分查找最近的顶层渲染块索引（用于分屏滚动同步）。
    pub(in crate::preview) fn block_for_line(&self, line: usize) -> Option<usize> {
        if self.doc.line_to_block.is_empty() {
            return None;
        }
        let pos = self.doc.line_to_block.partition_point(|(l, _)| *l <= line);
        if pos == 0 {
            Some(self.doc.line_to_block[0].1)
        } else {
            Some(self.doc.line_to_block[pos - 1].1)
        }
    }

    /// 收集文档中所有本地/相对图片引用（去重保序，供后台异步解析路径）。
    pub(in crate::preview) fn image_refs(&self) -> Vec<String> {
        let mut seen = BTreeSet::new();
        let mut out = Vec::new();
        collect_image_refs(&self.doc.blocks, &mut seen, &mut out);
        out
    }
}

/// 递归收集 Markdown 块树中的全部图片引用路径。
fn collect_image_refs(
    blocks: &[MarkdownBlock],
    seen: &mut BTreeSet<String>,
    out: &mut Vec<String>,
) {
    for block in blocks {
        match block {
            MarkdownBlock::Image { raw_path, .. } => {
                if seen.insert(raw_path.clone()) {
                    out.push(raw_path.clone());
                }
            }
            MarkdownBlock::Paragraph { inline, .. } | MarkdownBlock::Heading { inline, .. } => {
                for img in &inline.images {
                    if seen.insert(img.raw_path.clone()) {
                        out.push(img.raw_path.clone());
                    }
                }
            }
            MarkdownBlock::Table { headers, rows, .. } => {
                for cell in headers.iter().chain(rows.iter().flatten()) {
                    for img in &cell.images {
                        if seen.insert(img.raw_path.clone()) {
                            out.push(img.raw_path.clone());
                        }
                    }
                }
            }
            MarkdownBlock::Callout { blocks: inner, .. }
            | MarkdownBlock::Quote { blocks: inner, .. } => {
                collect_image_refs(inner, seen, out);
            }
            MarkdownBlock::List { items, .. } => {
                for item in items {
                    collect_image_refs(&item.blocks, seen, out);
                }
            }
            _ => {}
        }
    }
}

/// 递归为所有代码块（含 Callout / 引用 / 列表内嵌代码块）预计算词法高亮。
fn collect_code_highlights(
    blocks: &[MarkdownBlock],
    dark: bool,
    out: &mut BTreeMap<usize, HighlightedLines>,
) {
    for block in blocks {
        match block {
            MarkdownBlock::Code { lang, line, code } => {
                let parsed_lang = if lang.is_empty() {
                    Lang::Plain
                } else {
                    Lang::from_path(Path::new(&format!("f.{lang}")))
                };
                let lines = code
                    .lines()
                    .map(|l| {
                        let hl = if parsed_lang != Lang::Plain {
                            highlight_line(parsed_lang, l, dark)
                        } else {
                            Vec::new()
                        };
                        (l.to_owned(), hl)
                    })
                    .collect();
                out.insert(*line, lines);
            }
            MarkdownBlock::Callout { blocks: inner, .. }
            | MarkdownBlock::Quote { blocks: inner, .. } => {
                collect_code_highlights(inner, dark, out);
            }
            MarkdownBlock::List { items, .. } => {
                for item in items {
                    collect_code_highlights(&item.blocks, dark, out);
                }
            }
            _ => {}
        }
    }
}

/// 单次渲染上下文（生成唯一元素 ID 与传递回调钩子）。
struct RenderCtx<'a> {
    id_prefix: &'a str,
    next_id: usize,
    hooks: &'a MarkdownRenderHooks<'a>,
    compiled: &'a CompiledMarkdown,
}

impl<'a> RenderCtx<'a> {
    fn next_elem_id(&mut self, tag: &str) -> SharedString {
        let idx = self.next_id;
        self.next_id += 1;
        SharedString::from(format!("{}-{tag}-{idx}", self.id_prefix))
    }
}

/// 根据 `InlineStyle` 和可选断链状态生成 GPUI `HighlightStyle`。
fn build_inline_style(style: InlineStyle, broken: bool, cx: &App) -> HighlightStyle {
    let t = cx.theme();
    let mut hl = HighlightStyle::default();
    if style.code {
        hl.color = Some(t.foreground);
        hl.background_color = Some(t.muted.opacity(0.85));
    }
    if style.bold {
        hl.font_weight = Some(FontWeight::SEMIBOLD);
    }
    if style.italic {
        hl.font_style = Some(FontStyle::Italic);
    }
    if style.strike {
        if !style.link {
            hl.color = Some(t.muted_foreground);
        }
        hl.strikethrough = Some(StrikethroughStyle {
            thickness: px(1.),
            color: Some(t.muted_foreground),
        });
    }
    if style.link {
        if broken {
            hl.color = Some(t.warning);
            hl.underline = Some(UnderlineStyle {
                thickness: px(1.),
                color: Some(t.warning.opacity(0.85)),
                wavy: true,
            });
        } else {
            hl.color = Some(t.link);
            hl.underline = Some(UnderlineStyle {
                thickness: px(1.),
                color: Some(t.link.opacity(0.65)),
                wavy: false,
            });
        }
    }
    hl
}

/// 将 `InlineText` 渲染为带组合样式、点击跳转、断链高亮与悬停预览卡片的元素。
fn render_inline(inline: &InlineText, rctx: &mut RenderCtx<'_>, cx: &App) -> AnyElement {
    if inline.plain.is_empty() {
        return div().into_any_element();
    }
    if inline.spans.is_empty() && inline.links.is_empty() {
        return inline.plain.clone().into_any_element();
    }

    let broken_ranges: Vec<&Range<usize>> = if let Some(checker) = rctx.hooks.link_resolved {
        inline
            .links
            .iter()
            .filter_map(|(r, l)| {
                let link = MarkdownLink::from_inline(l);
                (!checker(&link)).then_some(r)
            })
            .collect()
    } else {
        Vec::new()
    };

    let runs: Vec<(Range<usize>, HighlightStyle)> = inline
        .spans
        .iter()
        .map(|(range, style)| {
            let is_broken = style.link
                && broken_ranges
                    .iter()
                    .any(|br| br.start <= range.start && range.end <= br.end);
            (range.clone(), build_inline_style(*style, is_broken, cx))
        })
        .collect();

    let styled = StyledText::new(inline.plain.clone()).with_highlights(runs);
    if !inline.links.is_empty()
        && (rctx.hooks.on_link.is_some() || rctx.hooks.link_preview.is_some())
    {
        let elem_id = rctx.next_elem_id("md-link");
        let ranges: Vec<Range<usize>> = inline.links.iter().map(|(r, _)| r.clone()).collect();
        let targets: Vec<MarkdownLink> = inline
            .links
            .iter()
            .map(|(_, l)| MarkdownLink::from_inline(l))
            .collect();
        let tip_ranges = ranges.clone();
        let tip_targets = targets.clone();
        // 仅在真正悬停链接时惰性解析预览卡片与摘要，避免 render() 对整篇文档所有链接提取正文摘要。
        let tip_resolver = rctx.hooks.link_preview.map(Rc::clone);
        let click_handler = rctx.hooks.on_link.map(Rc::clone);
        let mut text_el = InteractiveText::new(elem_id, styled);
        if let Some(handler) = click_handler {
            text_el = text_el.on_click(ranges, move |idx, window, cx| {
                if let Some(link) = targets.get(idx) {
                    handler(link.clone(), window, cx);
                }
            });
        }
        text_el = text_el.tooltip(move |char_idx, window, cx| {
            let hit_idx = tip_ranges.iter().position(|r| r.contains(&char_idx))?;
            let link = tip_targets.get(hit_idx)?;
            if let Some(info) = tip_resolver.as_ref().and_then(|res| res(link)) {
                return Some(
                    Tooltip::element(move |_, cx| {
                        let t = cx.theme();
                        let mut card = v_flex().w(px(280.)).gap_1().p_0p5();
                        card = card.child(
                            h_flex()
                                .w_full()
                                .gap_1p5()
                                .items_center()
                                .justify_between()
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .truncate()
                                        .text_xs()
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(if info.resolved {
                                            t.foreground
                                        } else {
                                            t.warning
                                        })
                                        .child(info.title.clone()),
                                )
                                .child(
                                    div()
                                        .flex_shrink_0()
                                        .px_1()
                                        .rounded(px(3.))
                                        .bg(t.muted)
                                        .text_size(px(10.))
                                        .text_color(t.muted_foreground)
                                        .child(info.origin_label.clone()),
                                ),
                        );
                        if !info.tags.is_empty() {
                            card = card.child(h_flex().gap_1().flex_wrap().children(
                                info.tags.iter().take(3).map(|tag| {
                                    div()
                                        .px_1()
                                        .rounded(px(3.))
                                        .bg(t.primary.opacity(0.12))
                                        .text_size(px(10.))
                                        .text_color(t.primary)
                                        .child(tag.clone())
                                }),
                            ));
                        }
                        if !info.excerpt.is_empty() {
                            card = card.child(
                                div()
                                    .text_size(px(11.))
                                    .line_height(px(16.))
                                    .text_color(t.muted_foreground)
                                    .whitespace_normal()
                                    .child(info.excerpt.clone()),
                            );
                        }
                        card
                    })
                    .build(window, cx),
                );
            }
            Some(Tooltip::new(link.hint()).build(window, cx))
        });
        return text_el.into_any_element();
    }
    styled.into_any_element()
}

/// 渲染单个表格单元格（支持权重列宽、对齐与行内富文本）。
fn table_cell(
    cell: &InlineText,
    weight: f32,
    align: TableAlign,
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
        TableAlign::Left => base.text_left(),
        TableAlign::Center => base.text_center(),
        TableAlign::Right => base.text_right(),
    };
    aligned.child(render_inline(cell, rctx, cx))
}

/// 渲染 GFM 管道表格；列数 `>= 5` 时启用横向滚动以免挤压文字。
fn render_table(
    headers: &[InlineText],
    alignments: &[TableAlign],
    rows: &[Vec<InlineText>],
    weights: &[f32],
    rctx: &mut RenderCtx<'_>,
    cx: &App,
) -> AnyElement {
    let cols = headers.len();
    let fallback_w = 1.0 / cols.max(1) as f32;
    let mut head_row = h_flex()
        .w_full()
        .items_stretch()
        .bg(cx.theme().muted.opacity(0.65))
        .border_b_1()
        .border_color(cx.theme().border);
    for (c, head) in headers.iter().enumerate() {
        let weight = weights.get(c).copied().unwrap_or(fallback_w);
        let align = alignments.get(c).copied().unwrap_or(TableAlign::Left);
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
    for (r_idx, row) in rows.iter().enumerate() {
        let last_row = r_idx + 1 == rows.len();
        let mut tr = h_flex()
            .w_full()
            .items_stretch()
            .when(r_idx % 2 == 1, |el| el.bg(cx.theme().muted.opacity(0.22)))
            .when(!last_row, |el| {
                el.border_b_1()
                    .border_color(cx.theme().border.opacity(0.65))
            });
        for (c, cell) in row.iter().enumerate() {
            let weight = weights.get(c).copied().unwrap_or(fallback_w);
            let align = alignments.get(c).copied().unwrap_or(TableAlign::Left);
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
            .id(rctx.next_elem_id("md-tbl"))
            .w_full()
            .overflow_x_scroll()
            .child(box_el.min_w(px(680.)))
            .into_any_element()
    } else {
        box_el.into_any_element()
    }
}

/// 渲染代码块（复用预计算语法高亮，附语言标签与复制按钮）。
fn render_code_block(
    lang: &str,
    line: usize,
    code: &str,
    rctx: &mut RenderCtx<'_>,
    cx: &App,
) -> AnyElement {
    let raw_code = SharedString::from(code.to_owned());
    let copy_id = rctx.next_elem_id("md-code-copy");
    let mut lines_el = v_flex()
        .w_full()
        .min_w_0()
        .font_family(cx.theme().mono_font_family.clone())
        .text_size(cx.theme().mono_font_size)
        .text_xs()
        .line_height(px(19.));
    if let Some(cached) = rctx.compiled.code_highlights.get(&line) {
        for (text, hl) in cached {
            if hl.is_empty() {
                lines_el = lines_el.child(
                    div()
                        .w_full()
                        .min_w_0()
                        .whitespace_nowrap()
                        .child(text.clone()),
                );
            } else {
                lines_el = lines_el.child(
                    div()
                        .w_full()
                        .min_w_0()
                        .whitespace_nowrap()
                        .child(StyledText::new(text.clone()).with_highlights(hl.clone())),
                );
            }
        }
    } else {
        for text in code.lines() {
            lines_el = lines_el.child(
                div()
                    .w_full()
                    .min_w_0()
                    .whitespace_nowrap()
                    .child(text.to_owned()),
            );
        }
    }
    v_flex()
        .w_full()
        .min_w_0()
        .overflow_hidden()
        .my_1()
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
                        .child(if lang.is_empty() {
                            "text".to_owned()
                        } else {
                            lang.to_owned()
                        }),
                )
                .child(
                    crate::shell::CopyButton::new(copy_id)
                        .value(raw_code)
                        .tooltip("复制代码"),
                ),
        )
        .child(
            div()
                .id(rctx.next_elem_id("md-code-scroll"))
                .w_full()
                .min_w_0()
                .overflow_x_scroll()
                .child(lines_el),
        )
        .into_any_element()
}

/// 渲染安全本地图片（未找到或越界时显示降级占位卡片）。
fn render_image_block(raw_path: &str, alt: &str, rctx: &mut RenderCtx<'_>, cx: &App) -> AnyElement {
    let t = cx.theme();
    let caption = if alt.trim().is_empty() {
        raw_path.to_owned()
    } else {
        alt.trim().to_owned()
    };
    if let Some(resolver) = rctx.hooks.image_resolver
        && let Some(abs_path) = resolver(raw_path)
    {
        return v_flex()
            .w_full()
            .my_1p5()
            .gap_1()
            .items_start()
            .child(
                div()
                    .max_w_full()
                    .p_1p5()
                    .rounded(px(8.))
                    .border_1()
                    .border_color(t.border)
                    .overflow_hidden()
                    .bg(t.background)
                    .child(
                        img(abs_path)
                            .max_w_full()
                            .max_h(px(520.))
                            .object_fit(ObjectFit::Contain),
                    ),
            )
            .child(
                div()
                    .text_size(px(11.))
                    .text_color(t.muted_foreground)
                    .child(caption),
            )
            .into_any_element();
    }
    h_flex()
        .w_full()
        .my_1()
        .px_3()
        .py_2()
        .gap_2()
        .items_center()
        .rounded(px(6.))
        .border_1()
        .border_color(t.border)
        .bg(t.muted.opacity(0.22))
        .child(
            div()
                .text_xs()
                .text_color(t.muted_foreground)
                .child(format!("图片未就绪或超出安全边界 · {caption}")),
        )
        .into_any_element()
}

/// 递归渲染单个 `MarkdownBlock`。
fn render_block(block: &MarkdownBlock, rctx: &mut RenderCtx<'_>, cx: &App) -> AnyElement {
    let t = cx.theme();
    match block {
        MarkdownBlock::Heading {
            depth,
            slug,
            inline,
            ..
        } => {
            let sz = match depth {
                1 => 22.,
                2 => 17.5,
                3 => 15.,
                _ => 13.5,
            };
            let highlighted = rctx.hooks.highlight_slug == Some(slug.as_str());
            div()
                .w_full()
                .mt_2p5()
                .mb_0p5()
                .when(*depth <= 2, |el| {
                    el.pb_1().border_b_1().border_color(t.border.opacity(0.6))
                })
                .when(highlighted, |el| {
                    el.pl_2()
                        .py_0p5()
                        .rounded_r(px(4.))
                        .border_l_2()
                        .border_color(t.primary)
                        .bg(t.primary.opacity(0.08))
                })
                .text_size(px(sz))
                .font_weight(FontWeight::SEMIBOLD)
                .line_height(px(sz + 8.))
                .child(render_inline(inline, rctx, cx))
                .into_any_element()
        }
        MarkdownBlock::Paragraph { inline, .. } => {
            let text_el = div()
                .w_full()
                .text_sm()
                .line_height(px(23.))
                .whitespace_normal()
                .child(render_inline(inline, rctx, cx));
            if inline.images.is_empty() {
                text_el.my_0p5().into_any_element()
            } else {
                let mut col = v_flex().w_full().my_0p5().gap_1p5().child(text_el);
                for img in &inline.images {
                    col = col.child(render_image_block(&img.raw_path, &img.alt, rctx, cx));
                }
                col.into_any_element()
            }
        }
        MarkdownBlock::Code { lang, line, code } => render_code_block(lang, *line, code, rctx, cx),
        MarkdownBlock::Table {
            headers,
            alignments,
            rows,
            weights,
            ..
        } => render_table(headers, alignments, rows, weights, rctx, cx),
        MarkdownBlock::Callout {
            id_key,
            tone,
            title,
            default_collapsed,
            blocks,
            ..
        } => {
            let accent = match tone {
                CalloutTone::Primary => t.link,
                CalloutTone::Success => t.success,
                CalloutTone::Warning => t.warning,
                CalloutTone::Danger => t.danger,
            };
            let scoped_key = format!("{}::{id_key}", rctx.id_prefix);
            let toggled = rctx
                .hooks
                .toggled_callouts
                .is_some_and(|set| set.contains(&scoped_key));
            let collapsed = if rctx.hooks.on_toggle_callout.is_none() {
                false
            } else if toggled {
                !*default_collapsed
            } else {
                *default_collapsed
            };
            let chevron = if collapsed { "▸" } else { "▾" };
            let head_id = rctx.next_elem_id("md-callout");
            let mut header = h_flex()
                .id(head_id)
                .w_full()
                .gap_1p5()
                .items_center()
                .child(div().text_xs().text_color(accent).child(chevron))
                .child(
                    div()
                        .text_xs()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(accent)
                        .child(title.clone()),
                );
            if let Some(toggle_cb) = rctx.hooks.on_toggle_callout {
                let cb = Rc::clone(toggle_cb);
                let key = scoped_key;
                header = header.cursor_pointer().on_click(move |_, w, cx| {
                    cb(key.clone(), w, cx);
                });
            }
            let mut box_el = v_flex()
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
                .child(header);
            if !collapsed {
                for inner in blocks {
                    box_el = box_el.child(render_block(inner, rctx, cx));
                }
            }
            box_el.into_any_element()
        }
        MarkdownBlock::Quote { blocks, .. } => {
            let mut quote = v_flex()
                .w_full()
                .my_1()
                .pl_3()
                .pr_2()
                .py_1p5()
                .gap_1()
                .border_l_2()
                .border_color(t.primary.opacity(0.55))
                .bg(t.muted.opacity(0.28))
                .text_color(t.muted_foreground);
            for inner in blocks {
                quote = quote.child(render_block(inner, rctx, cx));
            }
            quote.into_any_element()
        }
        MarkdownBlock::List {
            ordered,
            start,
            items,
            ..
        } => {
            let mut list_el = v_flex().w_full().my_0p5().gap_1();
            for (idx, item) in items.iter().enumerate() {
                let marker = match item.checked {
                    Some(true) => div().text_color(t.success).child("☑"),
                    Some(false) => div().text_color(t.muted_foreground).child("☐"),
                    None if *ordered => div()
                        .text_color(t.muted_foreground)
                        .child(format!("{}.", start.saturating_add(idx as u32))),
                    None => div().text_color(t.muted_foreground).child("•"),
                };
                let mut item_body = v_flex().flex_1().min_w_0().gap_0p5();
                if item.checked == Some(true) {
                    item_body = item_body.text_color(t.muted_foreground);
                }
                for child in &item.blocks {
                    item_body = item_body.child(render_block(child, rctx, cx));
                }
                list_el = list_el.child(
                    h_flex()
                        .w_full()
                        .pl_2()
                        .gap_2()
                        .items_start()
                        .text_sm()
                        .child(marker.flex_shrink_0().mt(px(2.)))
                        .child(item_body),
                );
            }
            list_el.into_any_element()
        }
        MarkdownBlock::Image { raw_path, alt, .. } => render_image_block(raw_path, alt, rctx, cx),
        MarkdownBlock::ThematicBreak { .. } => div()
            .w_full()
            .h(px(1.))
            .my_2()
            .bg(t.border)
            .into_any_element(),
    }
}

/// 按需渲染预编译文档的单个顶层块（供 >80 块超长文档虚拟化列表懒渲染使用，滚动往返零丢失）。
pub(in crate::preview) fn render_compiled_block_at(
    id_prefix: &str,
    compiled: &CompiledMarkdown,
    index: usize,
    hooks: &MarkdownRenderHooks<'_>,
    cx: &App,
) -> AnyElement {
    let Some(block) = compiled.doc.blocks.get(index) else {
        return div().into_any_element();
    };
    let block_prefix = format!("{id_prefix}-b{index}");
    let mut rctx = RenderCtx {
        id_prefix: &block_prefix,
        next_id: 0,
        hooks,
        compiled,
    };
    render_block(block, &mut rctx, cx)
}

/// 将预编译缓存渲染为顶层块元素数组（索引与 `heading_blocks` / `line_to_block` 严格一致）。
pub(in crate::preview) fn render_compiled_blocks(
    id_prefix: &str,
    compiled: &CompiledMarkdown,
    hooks: &MarkdownRenderHooks<'_>,
    cx: &App,
) -> Vec<AnyElement> {
    let mut rctx = RenderCtx {
        id_prefix,
        next_id: 0,
        hooks,
        compiled,
    };
    compiled
        .doc
        .blocks
        .iter()
        .map(|block| render_block(block, &mut rctx, cx))
        .collect()
}

/// 紧凑递归渲染单个 `MarkdownBlock`（供右侧检视器 Handoff 摘要等窄栏卡片使用）。
fn render_compact_block(block: &MarkdownBlock, rctx: &mut RenderCtx<'_>, cx: &App) -> AnyElement {
    let t = cx.theme();
    match block {
        MarkdownBlock::Heading { inline, .. } => div()
            .w_full()
            .min_w_0()
            .text_xs()
            .font_weight(FontWeight::SEMIBOLD)
            .line_height(px(18.))
            .text_color(t.foreground)
            .whitespace_normal()
            .child(render_inline(inline, rctx, cx))
            .into_any_element(),
        MarkdownBlock::Paragraph { inline, .. } => div()
            .w_full()
            .min_w_0()
            .text_xs()
            .line_height(px(18.))
            .text_color(t.muted_foreground)
            .whitespace_normal()
            .child(render_inline(inline, rctx, cx))
            .into_any_element(),
        MarkdownBlock::Quote { blocks, .. } => {
            let mut quote = v_flex()
                .w_full()
                .min_w_0()
                .pl_2()
                .pr_1()
                .py_1()
                .gap_0p5()
                .rounded_r(px(4.))
                .border_l_2()
                .border_color(t.primary.opacity(0.55))
                .bg(t.muted.opacity(0.28))
                .text_color(t.muted_foreground);
            for inner in blocks {
                quote = quote.child(render_compact_block(inner, rctx, cx));
            }
            quote.into_any_element()
        }
        MarkdownBlock::Callout { title, blocks, .. } => {
            let mut box_el = v_flex()
                .w_full()
                .min_w_0()
                .pl_2()
                .pr_1()
                .py_1()
                .gap_0p5()
                .rounded_r(px(4.))
                .border_l_2()
                .border_color(t.link)
                .bg(t.link.opacity(0.08))
                .child(
                    div()
                        .w_full()
                        .min_w_0()
                        .text_xs()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(t.link)
                        .whitespace_normal()
                        .child(title.clone()),
                );
            for inner in blocks.iter().take(2) {
                box_el = box_el.child(render_compact_block(inner, rctx, cx));
            }
            box_el.into_any_element()
        }
        MarkdownBlock::List {
            ordered,
            start,
            items,
            ..
        } => {
            const MAX_ITEMS: usize = 3;
            let mut list_el = v_flex().w_full().min_w_0().gap_0p5();
            for (idx, item) in items.iter().take(MAX_ITEMS).enumerate() {
                let marker = match item.checked {
                    Some(true) => div().text_color(t.success).child("☑"),
                    Some(false) => div().text_color(t.muted_foreground).child("☐"),
                    None if *ordered => div()
                        .text_color(t.muted_foreground)
                        .child(format!("{}.", start.saturating_add(idx as u32))),
                    None => div().text_color(t.muted_foreground).child("•"),
                };
                let mut item_body = v_flex().flex_1().min_w_0().gap_0p5();
                for child in &item.blocks {
                    item_body = item_body.child(render_compact_block(child, rctx, cx));
                }
                list_el = list_el.child(
                    h_flex()
                        .w_full()
                        .min_w_0()
                        .gap_1p5()
                        .items_start()
                        .text_xs()
                        .line_height(px(18.))
                        .child(marker.flex_shrink_0())
                        .child(item_body),
                );
            }
            if items.len() > MAX_ITEMS {
                list_el = list_el.child(
                    div()
                        .w_full()
                        .min_w_0()
                        .text_xs()
                        .text_color(t.muted_foreground.opacity(0.8))
                        .child("…"),
                );
            }
            list_el.into_any_element()
        }
        MarkdownBlock::Code { code, .. } => div()
            .w_full()
            .min_w_0()
            .px_2()
            .py_1()
            .rounded(px(4.))
            .bg(t.muted.opacity(0.45))
            .overflow_hidden()
            .font_family(t.mono_font_family.clone())
            .text_xs()
            .line_height(px(17.))
            .text_color(t.muted_foreground)
            .whitespace_normal()
            .child(code.lines().take(3).collect::<Vec<_>>().join("\n"))
            .into_any_element(),
        MarkdownBlock::Table { headers, rows, .. } => {
            let head = headers
                .iter()
                .map(|c| c.plain.trim())
                .filter(|s| !s.is_empty())
                .collect::<Vec<_>>()
                .join(" · ");
            div()
                .w_full()
                .min_w_0()
                .overflow_hidden()
                .px_2()
                .py_1()
                .rounded(px(4.))
                .bg(t.muted.opacity(0.32))
                .text_xs()
                .text_color(t.muted_foreground)
                .whitespace_normal()
                .child(format!("[表格 {} 行] {head}", rows.len()))
                .into_any_element()
        }
        MarkdownBlock::Image { .. } => div().into_any_element(),
        MarkdownBlock::ThematicBreak { .. } => div()
            .w_full()
            .h(px(1.))
            .my_0p5()
            .bg(t.border.opacity(0.6))
            .into_any_element(),
    }
}

/// 过滤摘要中无正文价值的块（一/二级标题、图片与分隔线）并限制最大块数。
fn compact_excerpt_blocks(blocks: &[MarkdownBlock], max_blocks: usize) -> Vec<&MarkdownBlock> {
    blocks
        .iter()
        .filter(|b| {
            !matches!(
                b,
                MarkdownBlock::Heading { depth, .. } if *depth <= 2
            ) && !matches!(
                b,
                MarkdownBlock::Image { .. } | MarkdownBlock::ThematicBreak { .. }
            )
        })
        .take(max_blocks)
        .collect()
}

/// 渲染紧凑 Markdown 摘录（无实质正文块时返回 `None`，供调用方回退到空态文案）。
pub(in crate::preview) fn render_compact_markdown_excerpt(
    id_prefix: &str,
    compiled: &CompiledMarkdown,
    max_blocks: usize,
    cx: &App,
) -> Option<Div> {
    let selected = compact_excerpt_blocks(&compiled.doc.blocks, max_blocks);
    if selected.is_empty() {
        return None;
    }
    let hooks = MarkdownRenderHooks::default();
    let mut rctx = RenderCtx {
        id_prefix,
        next_id: 0,
        hooks: &hooks,
        compiled,
    };
    let blocks: Vec<AnyElement> = selected
        .into_iter()
        .map(|b| render_compact_block(b, &mut rctx, cx))
        .collect();
    Some(v_flex().w_full().min_w_0().gap_1().pr_1().children(blocks))
}

/// 带可选安全本地图片解析器的交互式 Markdown 渲染入口（供需求详情正文与交接摘要复用）。
pub(in crate::preview) fn render_compiled_markdown_with_images(
    id_prefix: &str,
    compiled: &CompiledMarkdown,
    on_link: LinkHandler,
    image_resolver: Option<&ImageResolver>,
    cx: &App,
) -> Div {
    let hooks = MarkdownRenderHooks {
        on_link: Some(&on_link),
        image_resolver,
        ..MarkdownRenderHooks::default()
    };
    v_flex()
        .w_full()
        .gap_1p5()
        .children(render_compiled_blocks(id_prefix, compiled, &hooks, cx))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 验证预编译缓存同时生成标题索引、行号同步表及代码块高亮缓存。
    #[::core::prelude::v1::test]
    fn compiles_markdown_with_block_map_and_code_highlights() {
        let md = "# 标题一\n\n段落内容\n\n```rust\nlet x = 1;\n```\n\n## 标题二\n";
        let compiled = CompiledMarkdown::compile(md, 4, true);
        assert_eq!(compiled.doc.heading_blocks.get("标题一"), Some(&0));
        assert_eq!(compiled.doc.heading_blocks.get("标题二"), Some(&3));
        assert_eq!(compiled.block_for_line(5), Some(0));
        assert_eq!(compiled.block_for_line(9), Some(2));
        assert_eq!(compiled.block_for_line(13), Some(3));
        assert_eq!(compiled.code_highlights.len(), 1);
    }

    /// 验证 `MarkdownLink` 外部链接判定与悬停提示文本。
    #[::core::prelude::v1::test]
    fn markdown_link_hints_and_external_detection() {
        let wiki = MarkdownLink::Wiki {
            target: "DOC-1".into(),
            anchor: Some("概要".into()),
        };
        assert!(!wiki.is_external());
        assert_eq!(wiki.hint(), "跳转 · DOC-1#概要");
        let web = MarkdownLink::Href("https://example.com".into());
        assert!(web.is_external());
        assert!(web.hint().contains("在浏览器打开"));
    }

    /// 压力测试：编译 ~650 KiB 大型 Markdown 文档（GFM 表格 / Callout / 代码块 / 双链）并验证惰性断链检查。
    #[::core::prelude::v1::test]
    fn large_650kb_markdown_compile_and_link_checker_stress() {
        let mut md = String::with_capacity(700_000);
        for i in 0..200usize {
            md.push_str(&format!(
                "## 章节 {i}：架构与性能说明\n\n\
                 > [!NOTE] 提示块 {i}\n> 正文引述 [[DOC-{:03}]] 与外部 [文档](https://example.invalid/{i})。\n\n\
                 | 模块 | 耗时 | 备注 |\n| --- | --- | --- |\n| 渲染-{i} | 1.2ms | 中文表格单元格压力测试 |\n\n\
                 ```rust\npub fn sample_{i}(x: usize) -> usize {{ x.saturating_add({i}) }}\n```\n\n",
                i % 50
            ));
        }
        while md.len() < 650 * 1024 {
            md.push_str("补充长文本段落用于压测块级 AST 编译器与行号映射表性能。\n\n");
        }
        let t0 = std::time::Instant::now();
        let compiled = CompiledMarkdown::compile(&md, 1, false);
        let compile_ms = t0.elapsed();
        assert!(compiled.doc.heading_blocks.len() >= 200);
        assert!(compiled.code_highlights.len() >= 200);
        assert!(compiled.block_for_line(10).is_some());

        let checker: LinkResolvedChecker = Rc::new(|link| match link {
            MarkdownLink::Wiki { target, .. } => target.ends_with("001"),
            _ => true,
        });
        assert!(checker(&MarkdownLink::Wiki {
            target: "DOC-001".into(),
            anchor: None,
        }));
        assert!(!checker(&MarkdownLink::Wiki {
            target: "DOC-404".into(),
            anchor: None,
        }));
        eprintln!(
            "[STRESS][desktop::markdown] bytes={} headings={} code_blocks={} compile={compile_ms:?}",
            md.len(),
            compiled.doc.heading_blocks.len(),
            compiled.code_highlights.len()
        );
    }

    /// 验证 `compact_excerpt_blocks` 对纯标题/图片返回空，并在混合文档中按上限截取实质块。
    #[::core::prelude::v1::test]
    fn compact_excerpt_blocks_filters_headings_images_and_caps() {
        let only_noise = CompiledMarkdown::compile(
            "# 标题\n\n## 子标题\n\n---\n\n![图](assets/a.png)\n",
            1,
            false,
        );
        assert!(compact_excerpt_blocks(&only_noise.doc.blocks, 3).is_empty());

        let mixed = CompiledMarkdown::compile(
            "# 标题\n\n![图](assets/a.png)\n\n> 引用摘要\n\n---\n\n段落一\n\n段落二\n\n段落三\n",
            1,
            false,
        );
        let picked = compact_excerpt_blocks(&mixed.doc.blocks, 3);
        assert_eq!(picked.len(), 3);
        assert!(matches!(picked[0], MarkdownBlock::Quote { .. }));
        assert!(matches!(picked[1], MarkdownBlock::Paragraph { .. }));
        assert!(matches!(picked[2], MarkdownBlock::Paragraph { .. }));
    }
}
