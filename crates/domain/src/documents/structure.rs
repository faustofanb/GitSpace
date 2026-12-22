//! 基于 GFM Markdown AST 的文档结构提取与一键修复预览。纯文本逻辑，零 I/O。

use super::{
    HealthCode, HealthDiagnostic, HealthSeverity, Layout, QuickFixKind, Relation, frontmatter,
    safe_name,
};
use crate::WorkspaceKey;
use markdown::{ParseOptions, mdast::Node};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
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
        search_from = after_open + close_rel + 2;
        if inner.contains('\n') || inner.len() > 240 {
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
        if self_id.is_some_and(|sid| sid == normalized) {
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
    slug_counts: &mut BTreeMap<String, usize>,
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
            let mut text = String::new();
            for child in &h.children {
                collect_plain_text(child, &mut text);
            }
            let clean = text.trim().to_owned();
            let base_slug = normalize_heading_slug(&clean);
            let count = slug_counts.entry(base_slug.clone()).or_insert(0);
            *count += 1;
            let slug = if *count == 1 {
                base_slug
            } else {
                format!("{base_slug}-{count}")
            };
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
                    slug_counts,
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
                        slug_counts,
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
    let mut slug_counts = BTreeMap::new();
    walk_node(
        &tree,
        body_start,
        body_line_offset,
        &all_lines,
        path,
        workspace,
        self_id,
        &mut slug_counts,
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
    result.sections = build_sections(&all_lines, body_line_offset, &result.outline);
    Ok(result)
}

/// 逐行扫描脚本文本（最多 256 KiB）中的 `[[...]]` 双链引用，保留准确行号与上下文摘录。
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
    let mut warnings = Vec::new();
    let mut dummy_images = Vec::new();
    for (idx, line) in all_lines.iter().enumerate() {
        extract_wiki_from_text(
            line,
            idx + 1,
            &all_lines,
            workspace,
            self_id,
            &mut rich_links,
            &mut dummy_images,
            &mut warnings,
        )?;
    }
    Ok((rich_links, warnings))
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
            let mut in_fence = false;
            let mut out = String::with_capacity(source.len() + 16);
            out.push_str(head);
            for line in body.split_inclusive('\n') {
                let raw_no_eol = line.trim_end_matches(['\r', '\n']);
                let line_eol = &line[raw_no_eol.len()..];
                let trimmed = raw_no_eol.trim_start();
                if trimmed.starts_with("```") || trimmed.starts_with("~~~") {
                    in_fence = !in_fence;
                    out.push_str(line);
                    continue;
                }
                if !in_fence && raw_no_eol.starts_with("# ") {
                    if !seen_h1 {
                        seen_h1 = true;
                        out.push_str(line);
                    } else {
                        out.push('#');
                        out.push_str(raw_no_eol);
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
            let mut in_fence = false;
            for line in body.split_inclusive('\n') {
                let trimmed = line.trim_start();
                if trimmed.starts_with("```") || trimmed.starts_with("~~~") {
                    in_fence = !in_fence;
                    out.push_str(line);
                    continue;
                }
                if in_fence {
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

/// 仅替换单行内不在反引号代码片段中的 `[[from...]]` 目标，保留 `#anchor` 与 `|alias`。
fn replace_wiki_outside_code(line: &str, from: &str, to: &str) -> String {
    let mut out = String::with_capacity(line.len());
    let mut pos = 0usize;
    let bytes = line.as_bytes();
    while pos < line.len() {
        if bytes[pos] == b'`' {
            let ticks = bytes[pos..].iter().take_while(|&&b| b == b'`').count();
            let delim = &line[pos..pos + ticks];
            if let Some(rel) = line[pos + ticks..].find(delim) {
                let end = pos + ticks + rel + ticks;
                out.push_str(&line[pos..end]);
                pos = end;
                continue;
            }
        }
        if line[pos..].starts_with("[[")
            && let Some(close_rel) = line[pos + 2..].find("]]")
        {
            let inner = &line[pos + 2..pos + 2 + close_rel];
            let (dest_part, rest_alias) = match inner.split_once('|') {
                Some((d, a)) => (d, Some(a)),
                None => (inner, None),
            };
            let (target, rest_anchor) = match dest_part.split_once('#') {
                Some((t, a)) => (t, Some(a)),
                None => (dest_part, None),
            };
            let target_trimmed = target.trim();
            if target_trimmed == from || target_trimmed.strip_suffix(".md") == Some(from) {
                out.push_str("[[");
                out.push_str(to);
                if let Some(a) = rest_anchor {
                    out.push('#');
                    out.push_str(a);
                }
                if let Some(al) = rest_alias {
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
