//! 基于 GFM Markdown AST 的文档结构提取与一键修复预览。纯文本逻辑，零 I/O。

use super::{
    HealthCode, HealthDiagnostic, HealthSeverity, Layout, QuickFixKind, Relation, frontmatter,
    safe_name,
};
use crate::WorkspaceKey;
use markdown::{ParseOptions, mdast::Node};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::path::Path;
use uuid::Uuid;

/// 常见本地图片扩展名（小写、无点）。
const IMAGE_EXTS: &[&str] = &["png", "jpg", "jpeg", "webp", "gif", "svg"];

/// 文档大纲中的单个标题锚点。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HeadingAnchor {
    /// 标题层级（1..=6）。
    pub depth: u8,
    /// 剥离行内格式后的纯文本标题。
    pub text: String,
    /// 文档内唯一的归一化锚点标识（重名追加 `-2`/`-3`）。
    pub slug: String,
    /// 标题所在正文行号（1-based，相对全文含 Frontmatter 时由上层偏移或按正文行计）。
    pub line: usize,
    /// 标题相对全文开头的 UTF-8 字节偏移。
    pub byte_offset: usize,
}

/// 按标题切分的段落切片，用于 FTS5 段落检索与 MCP 精准读取。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SectionChunk {
    /// 祖先标题面包屑路径（如 `"架构 > 索引模型"`，前言为空）。
    pub heading_path: String,
    /// 对应标题的归一化 slug 锚点（前言为空）。
    pub anchor: String,
    /// 当前章节标题层级（前言为 0）。
    pub depth: u8,
    /// 起始行号（1-based，相对全文）。
    pub start_line: usize,
    /// 结束行号（1-based，包含，相对全文）。
    pub end_line: usize,
    /// 该章节的纯文本内容。
    pub text: String,
}

/// 正文或脚本文本中提取出的富链接记录（携带行号、锚点与上下文摘录）。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RichLink {
    /// 链接类型（正文双链或标准链接均归为 `Relation::Wiki`）。
    pub kind: Relation,
    /// 原始书写目标（未剥离前缀）。
    pub raw_target: String,
    /// 归一化后用于同区解析的目标键。
    pub normalized_target: String,
    /// 可选标题锚点（`#section` 后半部分）。
    pub anchor: Option<String>,
    /// 可选显示别名（`|alias` 后半部分）。
    pub alias: Option<String>,
    /// 链接所在行号（1-based，相对全文）。
    pub line: usize,
    /// 链接所在行前后的可读上下文摘录（最多约 120 字符）。
    pub context: String,
}

/// 正文中引用的安全本地图片资源。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct EmbeddedImage {
    /// 原始相对路径（不含远程协议或 `..` 逃逸）。
    pub raw_path: String,
    /// 图片替代文本。
    pub alt: String,
    /// 是否来自 Obsidian `![[...]]` 嵌入语法。
    pub is_wiki_embed: bool,
    /// 图片引用所在行号（1-based，相对全文）。
    pub line: usize,
}

/// 单篇文档的 AST 结构提取结果。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ParsedStructure {
    /// 全部 H1–H6 标题锚点。
    pub outline: Vec<HeadingAnchor>,
    /// 按标题树切分的段落切片。
    pub sections: Vec<SectionChunk>,
    /// 正文中的所有有效出链（含行号与上下文摘录）。
    pub rich_links: Vec<RichLink>,
    /// 安全本地图片引用清单。
    pub images: Vec<EmbeddedImage>,
    /// 正文 H1 标题计数（忽略代码块内部）。
    pub h1_count: usize,
    /// 非阻断健康告警（畸形双链、缺/多 H1 等）。
    pub warnings: Vec<HealthDiagnostic>,
}

/// 将标题文本归一化为 URL/锚点安全的 slug。
pub fn normalize_heading_slug(raw: &str) -> String {
    let mut slug = String::new();
    let mut last_dash = false;
    for ch in raw.trim().chars() {
        if ch.is_alphanumeric() {
            for lower in ch.to_lowercase() {
                slug.push(lower);
            }
            last_dash = false;
        } else if ch == '_' {
            slug.push('_');
            last_dash = false;
        } else if !last_dash && !slug.is_empty() {
            slug.push('-');
            last_dash = true;
        }
    }
    let trimmed = slug.trim_matches('-').to_owned();
    if trimmed.is_empty() {
        "section".into()
    } else {
        trimmed
    }
}

/// 将 AST 节点中的文本压平为显示文本（解析 `[[target#anchor|alias]]` 为显示标签），供 `structure` 与 `markdown_ast` 共享标题 slug 计算。
pub(super) fn heading_plain_text(children: &[Node]) -> String {
    fn walk(node: &Node, out: &mut String) {
        match node {
            Node::Text(t) => push_wiki_display_text(&t.value, out),
            Node::InlineCode(c) => out.push_str(&c.value),
            Node::Code(c) => out.push_str(&c.value),
            Node::Image(img) => out.push_str(&img.alt),
            Node::Html(h) => out.push_str(&h.value),
            _ => {
                if let Some(ch) = node.children() {
                    for c in ch {
                        walk(c, out);
                    }
                }
            }
        }
    }
    let mut out = String::new();
    for c in children {
        walk(c, &mut out);
    }
    out
}

/// 将含 `[[...]]` 的文本展开为显示标签（剔除 `![[` 嵌入前缀外均按 `alias` 或 `target` 输出）。
fn push_wiki_display_text(text: &str, out: &mut String) {
    let mut pos = 0usize;
    while let Some(rel) = text[pos..].find("[[") {
        let open = pos + rel;
        let is_embed = open > 0 && text.as_bytes().get(open - 1) == Some(&b'!');
        let after = open + 2;
        let Some(close_rel) = text[after..].find("]]") else {
            break;
        };
        let inner = &text[after..after + close_rel];
        if inner.contains('\n') || inner.contains("[[") || inner.len() > 240 {
            out.push_str(&text[pos..after]);
            pos = after;
            continue;
        }
        let end = after + close_rel + 2;
        if is_embed {
            out.push_str(&text[pos..open - 1]);
            let (_, alias) = inner
                .split_once('|')
                .map(|(d, a)| (d.trim_end_matches('\\').trim(), a.trim()))
                .unwrap_or((inner.trim(), ""));
            if !alias.is_empty() {
                out.push_str(alias);
            }
        } else {
            out.push_str(&text[pos..open]);
            let (dest, alias) = inner
                .split_once('|')
                .map(|(d, a)| (d.trim_end_matches('\\').trim(), Some(a.trim())))
                .unwrap_or((inner.trim(), None));
            let label = alias
                .filter(|a| !a.is_empty())
                .unwrap_or_else(|| dest.split('#').next().unwrap_or(dest).trim());
            out.push_str(label);
        }
        pos = end;
    }
    out.push_str(&text[pos..]);
}

/// 基于已占用集合分配唯一标题 slug，避免 `# Foo`、`# Foo`、`# Foo 2` 冲突覆盖。
pub(super) fn next_unique_slug(heading_text: &str, used: &mut BTreeSet<String>) -> String {
    let base = normalize_heading_slug(heading_text);
    if used.insert(base.clone()) {
        return base;
    }
    let mut n = 2usize;
    loop {
        let candidate = format!("{base}-{n}");
        if used.insert(candidate.clone()) {
            return candidate;
        }
        n += 1;
    }
}

/// 递归收集 AST 节点中的纯文本内容。
fn collect_plain_text(node: &Node, out: &mut String) {
    match node {
        Node::Text(t) => out.push_str(&t.value),
        Node::InlineCode(c) => out.push_str(&c.value),
        Node::Code(c) => out.push_str(&c.value),
        Node::Image(img) => out.push_str(&img.alt),
        _ => {
            if let Some(children) = node.children() {
                for child in children {
                    collect_plain_text(child, out);
                }
            }
        }
    }
}

/// 判断目标字符串是否指向受支持的本地图片文件名。
fn is_image_target(target: &str) -> bool {
    let clean = target.split(['#', '?', '|']).next().unwrap_or("").trim();
    Path::new(clean)
        .extension()
        .and_then(|s| s.to_str())
        .is_some_and(|ext| IMAGE_EXTS.contains(&ext.to_ascii_lowercase().as_str()))
}

/// 判断 URL/路径是否为安全的本地相对图片路径（排除外链、绝对路径与 `..` 逃逸）。
fn is_safe_local_image(raw: &str) -> bool {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.chars().any(char::is_control) || trimmed.starts_with('/') {
        return false;
    }
    let lower = trimmed.to_ascii_lowercase();
    if lower.starts_with("http://")
        || lower.starts_with("https://")
        || lower.starts_with("data:")
        || lower.starts_with("file:")
        || lower.starts_with("javascript:")
        || lower.starts_with("mailto:")
    {
        return false;
    }
    let clean = trimmed.split(['#', '?']).next().unwrap_or("").trim();
    if clean.is_empty() || clean.contains('\\') {
        return false;
    }
    let parts: Vec<&str> = clean.split('/').collect();
    !parts.contains(&"..")
}

/// 安全裁剪上下文行到最多约 120 字符（UTF-8 边界安全）。
fn snippet_from_line(line: &str) -> String {
    let trimmed = line.trim();
    let max_chars = 120usize;
    if trimmed.chars().count() <= max_chars {
        return trimmed.to_owned();
    }
    let mut out = String::new();
    for ch in trimmed.chars().take(max_chars) {
        out.push(ch);
    }
    out.push('…');
    out
}

/// 提取 `[label](url#anchor)` 中可选的锚点片段。
fn extract_href_anchor(raw_url: &str) -> Option<String> {
    let (_, rest) = raw_url.split_once('#')?;
    let anchor = rest.split('?').next().unwrap_or("").trim();
    (!anchor.is_empty()).then(|| anchor.to_owned())
}

/// 从文本节点提取 `[[...]]` 与 `![[...]]` 引用（含行号与上下文）。
#[allow(clippy::too_many_arguments)]
fn extract_wiki_from_text(
    text: &str,
    base_line: usize,
    all_lines: &[&str],
    workspace: WorkspaceKey,
    self_id: Option<&str>,
    rich_links: &mut Vec<RichLink>,
    images: &mut Vec<EmbeddedImage>,
    warnings: &mut Vec<HealthDiagnostic>,
) -> Result<(), String> {
    let mut search_from = 0usize;
    while let Some(rel) = text[search_from..].find("[[") {
        let open_pos = search_from + rel;
        let is_embed = open_pos > 0 && text.as_bytes().get(open_pos - 1) == Some(&b'!');
        let after_open = open_pos + 2;
        let Some(close_rel) = text[after_open..].find("]]") else {
            break;
        };
        let inner = &text[after_open..after_open + close_rel];
        let line_offset = text[..open_pos].bytes().filter(|&b| b == b'\n').count();
        let line_no = base_line + line_offset;
        // 若 `inner` 内含嵌套 `[[` 或跨行换行，说明前方 `[[` 未闭合，只推进至后续起点以免吞并合法双链。
        if let Some(nested) = inner.find("[[") {
            search_from = after_open + nested;
            continue;
        }
        if inner.contains('\n') || inner.len() > 240 {
            search_from = after_open;
            warnings.push(HealthDiagnostic {
                severity: HealthSeverity::Warning,
                code: HealthCode::BrokenLink,
                message: "双链语法跨行或超长，已跳过索引".into(),
                line: Some(line_no),
                target: Some(snippet_from_line(inner)),
                fixes: Vec::new(),
            });
            continue;
        }
        search_from = after_open + close_rel + 2;
        let (dest_part, alias_part) = inner
            .split_once('|')
            .map(|(d, a)| (d.trim_end_matches('\\').trim(), Some(a.trim())))
            .unwrap_or((inner.trim(), None));
        let (raw_target, anchor) = dest_part
            .split_once('#')
            .map(|(t, a)| {
                (
                    t.trim(),
                    (!a.trim().is_empty()).then(|| a.trim().to_owned()),
                )
            })
            .unwrap_or((dest_part, None));
        if raw_target.is_empty() {
            continue;
        }
        if is_embed && is_image_target(raw_target) {
            if is_safe_local_image(raw_target) {
                images.push(EmbeddedImage {
                    raw_path: raw_target.to_owned(),
                    alt: alias_part.unwrap_or("").to_owned(),
                    is_wiki_embed: true,
                    line: line_no,
                });
            } else {
                warnings.push(HealthDiagnostic {
                    severity: HealthSeverity::Warning,
                    code: HealthCode::BrokenLink,
                    message: format!("图片引用越界或协议不受支持：{raw_target}"),
                    line: Some(line_no),
                    target: Some(raw_target.to_owned()),
                    fixes: Vec::new(),
                });
            }
            continue;
        }
        let scoped = if let Some((scope, id)) = raw_target.split_once("::") {
            if Uuid::parse_str(scope).ok() != Some(workspace.0) {
                return Err("禁止跨工作区双链".into());
            }
            id
        } else {
            raw_target
        };
        if scoped.split('/').any(|part| !safe_name(part)) {
            warnings.push(HealthDiagnostic {
                severity: HealthSeverity::Warning,
                code: HealthCode::BrokenLink,
                message: format!("双链超出本区或含非法路径：{raw_target}"),
                line: Some(line_no),
                target: Some(raw_target.to_owned()),
                fixes: Vec::new(),
            });
            continue;
        }
        let normalized = scoped.trim_end_matches(".md").to_owned();
        if anchor.is_none() && self_id.is_some_and(|sid| sid == normalized) {
            warnings.push(HealthDiagnostic {
                severity: HealthSeverity::Warning,
                code: HealthCode::BrokenLink,
                message: format!("正文双链指向自身：{raw_target}"),
                line: Some(line_no),
                target: Some(raw_target.to_owned()),
                fixes: Vec::new(),
            });
            continue;
        }
        let context = all_lines
            .get(line_no.saturating_sub(1))
            .map(|l| snippet_from_line(l))
            .unwrap_or_default();
        rich_links.push(RichLink {
            kind: Relation::Wiki,
            raw_target: raw_target.to_owned(),
            normalized_target: normalized,
            anchor,
            alias: alias_part.filter(|s| !s.is_empty()).map(str::to_owned),
            line: line_no,
            context,
        });
    }
    Ok(())
}

/// 递归遍历 AST 节点以保持文档阅读顺序提取大纲、链接与图片。
#[allow(clippy::too_many_arguments)]
fn walk_node(
    node: &Node,
    body_start: usize,
    body_line_offset: usize,
    all_lines: &[&str],
    path: &Path,
    workspace: WorkspaceKey,
    self_id: Option<&str>,
    used_slugs: &mut BTreeSet<String>,
    outline: &mut Vec<HeadingAnchor>,
    rich_links: &mut Vec<RichLink>,
    images: &mut Vec<EmbeddedImage>,
    warnings: &mut Vec<HealthDiagnostic>,
    h1_count: &mut usize,
) -> Result<(), String> {
    let node_line = |n: &Node| -> usize {
        n.position()
            .map(|p| body_line_offset + p.start.line)
            .unwrap_or(body_line_offset + 1)
    };
    let node_offset = |n: &Node| -> usize {
        n.position()
            .map(|p| body_start + p.start.offset)
            .unwrap_or(body_start)
    };
    match node {
        Node::Heading(h) => {
            if h.depth == 1 {
                *h1_count += 1;
            }
            let clean = heading_plain_text(&h.children).trim().to_owned();
            let slug = next_unique_slug(&clean, used_slugs);
            outline.push(HeadingAnchor {
                depth: h.depth,
                text: clean,
                slug,
                line: node_line(node),
                byte_offset: node_offset(node),
            });
            for child in &h.children {
                walk_node(
                    child,
                    body_start,
                    body_line_offset,
                    all_lines,
                    path,
                    workspace,
                    self_id,
                    used_slugs,
                    outline,
                    rich_links,
                    images,
                    warnings,
                    h1_count,
                )?;
            }
        }
        Node::Text(t) => {
            extract_wiki_from_text(
                &t.value,
                node_line(node),
                all_lines,
                workspace,
                self_id,
                rich_links,
                images,
                warnings,
            )?;
        }
        Node::Link(link) => {
            if let Some(normalized) = frontmatter::normalize_internal_href(path, &link.url) {
                let line = node_line(node);
                let mut alias = String::new();
                for child in &link.children {
                    collect_plain_text(child, &mut alias);
                }
                let context = all_lines
                    .get(line.saturating_sub(1))
                    .map(|l| snippet_from_line(l))
                    .unwrap_or_default();
                rich_links.push(RichLink {
                    kind: Relation::Wiki,
                    raw_target: link.url.clone(),
                    normalized_target: normalized,
                    anchor: extract_href_anchor(&link.url),
                    alias: (!alias.trim().is_empty()).then(|| alias.trim().to_owned()),
                    line,
                    context,
                });
            }
        }
        Node::Image(img) => {
            if is_safe_local_image(&img.url) {
                images.push(EmbeddedImage {
                    raw_path: img.url.clone(),
                    alt: img.alt.clone(),
                    is_wiki_embed: false,
                    line: node_line(node),
                });
            }
        }
        Node::Code(_) | Node::InlineCode(_) => {}
        _ => {
            if let Some(children) = node.children() {
                for child in children {
                    walk_node(
                        child,
                        body_start,
                        body_line_offset,
                        all_lines,
                        path,
                        workspace,
                        self_id,
                        used_slugs,
                        outline,
                        rich_links,
                        images,
                        warnings,
                        h1_count,
                    )?;
                }
            }
        }
    }
    Ok(())
}

/// 根据全文、正文起始行偏移与标题大纲切分章节切片（携带祖先面包屑路径与起止行号）。
fn build_sections(
    full_lines: &[&str],
    body_line_offset: usize,
    outline: &[HeadingAnchor],
) -> Vec<SectionChunk> {
    if full_lines.is_empty() {
        return Vec::new();
    }
    let total_lines = full_lines.len();
    let body_first_line = (body_line_offset + 1).min(total_lines + 1);
    let mut sections = Vec::new();
    let first_heading_line = outline.first().map(|h| h.line).unwrap_or(total_lines + 1);
    if first_heading_line > body_first_line {
        let start = body_first_line;
        let end = (first_heading_line - 1).min(total_lines);
        let text = full_lines[start - 1..end].join("\n").trim().to_owned();
        if !text.is_empty() {
            sections.push(SectionChunk {
                heading_path: String::new(),
                anchor: String::new(),
                depth: 0,
                start_line: start,
                end_line: end,
                text,
            });
        }
    }
    let mut stack: Vec<(u8, String)> = Vec::new();
    for (idx, h) in outline.iter().enumerate() {
        while stack.last().is_some_and(|(d, _)| *d >= h.depth) {
            stack.pop();
        }
        stack.push((h.depth, h.text.clone()));
        let heading_path = stack
            .iter()
            .map(|(_, t)| t.as_str())
            .collect::<Vec<_>>()
            .join(" > ");
        let start = h.line.clamp(1, total_lines);
        let end = outline
            .get(idx + 1)
            .map(|next| next.line.saturating_sub(1))
            .unwrap_or(total_lines)
            .clamp(start, total_lines);
        let text = full_lines[start - 1..end].join("\n").trim().to_owned();
        sections.push(SectionChunk {
            heading_path,
            anchor: h.slug.clone(),
            depth: h.depth,
            start_line: start,
            end_line: end,
            text,
        });
    }
    sections
}

/// 基于 GFM AST 提取 Markdown 文档的大纲、章节切片、富链接与安全本地图片。
/// 跨工作区 UUID 双链返回 `Err` 强拦截；其余单条语法/H1 异常降级记入 `warnings`。
pub fn extract_structure(
    source: &str,
    body_start: usize,
    path: &Path,
    workspace: WorkspaceKey,
    self_id: Option<&str>,
    emit_h1_warning: bool,
) -> Result<ParsedStructure, String> {
    let body = source.get(body_start..).unwrap_or(source);
    let body_line_offset = source
        .get(..body_start)
        .map(|head| head.bytes().filter(|&b| b == b'\n').count())
        .unwrap_or(0);
    let all_lines: Vec<&str> = source.lines().collect();
    let tree = markdown::to_mdast(body, &ParseOptions::gfm())
        .map_err(|_| "Markdown AST 解析失败".to_owned())?;
    let mut result = ParsedStructure::default();
    let mut used_slugs = BTreeSet::new();
    walk_node(
        &tree,
        body_start,
        body_line_offset,
        &all_lines,
        path,
        workspace,
        self_id,
        &mut used_slugs,
        &mut result.outline,
        &mut result.rich_links,
        &mut result.images,
        &mut result.warnings,
        &mut result.h1_count,
    )?;
    if emit_h1_warning {
        if result.h1_count == 0 {
            result.warnings.push(HealthDiagnostic {
                severity: HealthSeverity::Warning,
                code: HealthCode::MissingH1,
                message: "正文缺少一级标题（# 标题）".into(),
                line: Some(body_line_offset + 1),
                target: None,
                fixes: vec![QuickFixKind::InsertH1],
            });
        } else if result.h1_count > 1 {
            let extra_line = result
                .outline
                .iter()
                .filter(|h| h.depth == 1)
                .nth(1)
                .map(|h| h.line);
            result.warnings.push(HealthDiagnostic {
                severity: HealthSeverity::Warning,
                code: HealthCode::MultipleH1,
                message: format!("正文包含 {} 个一级标题，建议仅保留一个", result.h1_count),
                line: extra_line,
                target: None,
                fixes: vec![QuickFixKind::DemoteExtraH1],
            });
        }
    }
    if !body.trim().is_empty() {
        result.sections = build_sections(&all_lines, body_line_offset, &result.outline);
    }
    Ok(result)
}

/// 仅在脚本文本的显式注释行（`--` / `#` / `//` / `/*` / `*`）内提取 `[[...]]` 双链引用，
/// 跳过代码/JSON 数组字面量且不产生健康告警，避免误报大量伪断链。
pub fn extract_script_links(
    source: &str,
    workspace: WorkspaceKey,
    self_id: Option<&str>,
) -> Result<(Vec<RichLink>, Vec<HealthDiagnostic>), String> {
    let slice = if source.len() > 256 * 1024 {
        let mut end = 256 * 1024;
        while end > 0 && !source.is_char_boundary(end) {
            end -= 1;
        }
        &source[..end]
    } else {
        source
    };
    let all_lines: Vec<&str> = slice.lines().collect();
    let mut rich_links = Vec::new();
    let mut dummy_warnings = Vec::new();
    let mut dummy_images = Vec::new();
    for (idx, line) in all_lines.iter().enumerate() {
        let trimmed = line.trim_start();
        let is_comment = trimmed.starts_with("--")
            || trimmed.starts_with('#')
            || trimmed.starts_with("//")
            || trimmed.starts_with("/*")
            || trimmed.starts_with('*');
        if !is_comment {
            continue;
        }
        extract_wiki_from_text(
            line,
            idx + 1,
            &all_lines,
            workspace,
            self_id,
            &mut rich_links,
            &mut dummy_images,
            &mut dummy_warnings,
        )?;
    }
    Ok((rich_links, Vec::new()))
}

/// 生成一键修复后的候选原文预览（绝不直接写盘，须经用户确认与 CAS 保存）。
pub fn preview_quick_fix(
    source: &str,
    _layout: &Layout,
    title: &str,
    fix: &QuickFixKind,
) -> Result<String, String> {
    let eol = if source.contains("\r\n") {
        "\r\n"
    } else {
        "\n"
    };
    let body_start = frontmatter::split(source)
        .map(|(_, s)| s)
        .unwrap_or_else(|_| {
            if source.starts_with('\u{feff}') {
                '\u{feff}'.len_utf8()
            } else {
                0
            }
        });
    let (head, body) = source.split_at(body_start);
    match fix {
        QuickFixKind::InsertH1 => {
            let h = title.trim();
            if h.is_empty() {
                return Err("文档标题为空，无法自动插入一级标题".into());
            }
            let sep = if body.starts_with('\n') || body.starts_with("\r\n") || body.is_empty() {
                eol.to_owned()
            } else {
                format!("{eol}{eol}")
            };
            Ok(format!("{head}# {h}{sep}{body}"))
        }
        QuickFixKind::DemoteExtraH1 => {
            let mut seen_h1 = false;
            let mut fence: Option<(u8, usize)> = None;
            let mut out = String::with_capacity(source.len() + 16);
            out.push_str(head);
            for line in body.split_inclusive('\n') {
                let raw_no_eol = line.trim_end_matches(['\r', '\n']);
                let line_eol = &line[raw_no_eol.len()..];
                let lead_spaces = raw_no_eol.bytes().take_while(|&b| b == b' ').count();
                let trimmed = raw_no_eol.trim_start();
                if update_fence_state(trimmed, &mut fence) {
                    out.push_str(line);
                    continue;
                }
                let is_atx_h1 = fence.is_none()
                    && lead_spaces <= 3
                    && (trimmed.starts_with("# ") || trimmed.starts_with("#\t") || trimmed == "#");
                if is_atx_h1 {
                    if !seen_h1 {
                        seen_h1 = true;
                        out.push_str(line);
                    } else {
                        out.push_str(&raw_no_eol[..lead_spaces]);
                        out.push('#');
                        out.push_str(&raw_no_eol[lead_spaces..]);
                        out.push_str(line_eol);
                    }
                } else {
                    out.push_str(line);
                }
            }
            Ok(out)
        }
        QuickFixKind::ReplaceWikiTarget { from, to } => {
            if from.trim().is_empty() || to.trim().is_empty() {
                return Err("替换目标不能为空".into());
            }
            let mut out = String::with_capacity(source.len());
            out.push_str(head);
            let mut fence: Option<(u8, usize)> = None;
            for line in body.split_inclusive('\n') {
                let trimmed = line.trim_end_matches(['\r', '\n']).trim_start();
                if update_fence_state(trimmed, &mut fence) {
                    out.push_str(line);
                    continue;
                }
                if fence.is_some() {
                    out.push_str(line);
                    continue;
                }
                out.push_str(&replace_wiki_outside_code(line, from.trim(), to.trim()));
            }
            Ok(out)
        }
        QuickFixKind::CreateMissingDoc { target } => {
            let clean = target
                .trim()
                .trim_end_matches(".md")
                .rsplit('/')
                .next()
                .unwrap_or(target.trim());
            let heading = if clean.is_empty() { "新文档" } else { clean };
            Ok(format!("# {heading}{eol}{eol}"))
        }
    }
}

/// 跟踪 Markdown 围栏代码块状态（匹配围栏字符与开围栏长度，闭围栏后仅允许空白）。
fn update_fence_state(trimmed: &str, fence: &mut Option<(u8, usize)>) -> bool {
    let Some(ch @ (b'`' | b'~')) = trimmed.as_bytes().first().copied() else {
        return false;
    };
    let len = trimmed.bytes().take_while(|&b| b == ch).count();
    if len < 3 {
        return false;
    }
    match *fence {
        None => {
            *fence = Some((ch, len));
            true
        }
        Some((open_ch, open_len))
            if ch == open_ch && len >= open_len && trimmed[len..].trim().is_empty() =>
        {
            *fence = None;
            true
        }
        _ => false,
    }
}

/// 仅替换单行内不在反引号代码片段中的 `[[from...]]` 目标，保留 `#anchor`、`\|` 转义与 `|alias`。
fn replace_wiki_outside_code(line: &str, from: &str, to: &str) -> String {
    let mut out = String::with_capacity(line.len());
    let mut pos = 0usize;
    let bytes = line.as_bytes();
    while pos < line.len() {
        if bytes[pos] == b'`' {
            let ticks = bytes[pos..].iter().take_while(|&&b| b == b'`').count();
            let mut scan = pos + ticks;
            let mut found_end = None;
            while scan < bytes.len() {
                if bytes[scan] == b'`' {
                    let run = bytes[scan..].iter().take_while(|&&b| b == b'`').count();
                    if run == ticks {
                        found_end = Some(scan + run);
                        break;
                    }
                    scan += run;
                } else {
                    scan += 1;
                }
            }
            if let Some(end) = found_end {
                out.push_str(&line[pos..end]);
                pos = end;
                continue;
            }
            out.push_str(&line[pos..pos + ticks]);
            pos += ticks;
            continue;
        }
        if line[pos..].starts_with("[[")
            && let Some(close_rel) = line[pos + 2..].find("]]")
        {
            let inner = &line[pos + 2..pos + 2 + close_rel];
            if let Some(nested) = inner.find("[[") {
                out.push_str(&line[pos..pos + 2 + nested]);
                pos = pos + 2 + nested;
                continue;
            }
            let (dest_part, rest_alias, escaped_pipe) = match inner.split_once('|') {
                Some((d, a)) => {
                    let esc = d.ends_with('\\');
                    (if esc { &d[..d.len() - 1] } else { d }, Some(a), esc)
                }
                None => (inner, None, false),
            };
            let (target, rest_anchor) = match dest_part.split_once('#') {
                Some((t, a)) => (t, Some(a)),
                None => (dest_part, None),
            };
            let target_trimmed = target.trim();
            let from_clean = from.trim_end_matches(".md");
            if target_trimmed == from
                || target_trimmed.strip_suffix(".md") == Some(from_clean)
                || target_trimmed == from_clean
            {
                out.push_str("[[");
                out.push_str(to);
                if let Some(a) = rest_anchor {
                    out.push('#');
                    out.push_str(a);
                }
                if let Some(al) = rest_alias {
                    if escaped_pipe {
                        out.push('\\');
                    }
                    out.push('|');
                    out.push_str(al);
                }
                out.push_str("]]");
            } else {
                out.push_str(&line[pos..pos + 2 + close_rel + 2]);
            }
            pos += 2 + close_rel + 2;
            continue;
        }
        if let Some(ch) = line[pos..].chars().next() {
            out.push(ch);
            pos += ch.len_utf8();
        } else {
            break;
        }
    }
    out
}
