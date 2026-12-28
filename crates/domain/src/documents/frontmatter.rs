//! YAML 只做有界语义校验。写入沿用原始字节位置，不序列化整份文档。

use super::{
    BTreeSet, DocKey, Document, Kind, Layout, Path, Reference, Relation, WorkspaceKey, valid_id,
};
use serde::Deserialize;
use serde_json::{Map, Value};
use uuid::Uuid;

/// YAML 内的引用必须显式属于本区或省略工作区。
#[derive(Deserialize)]
struct Link {
    kind: Relation,
    id: String,
    workspace: Option<Uuid>,
}

/// YAML 双引号字符串兼容 JSON 转义。
pub(super) fn quoted(v: &str) -> Result<String, String> {
    serde_json::to_string(v).map_err(|_| "属性值无法表示".into())
}

/// 接受 UTF-8 BOM、LF 与 CRLF。只认独占一行的围栏。
pub(super) fn split(text: &str) -> Result<(&str, usize), String> {
    let clean = text.strip_prefix('\u{feff}').unwrap_or(text);
    let mut lines = clean.split_inclusive('\n');
    let first = lines.next().ok_or("文档为空")?;
    if first.trim_end_matches(['\r', '\n']) != "---" {
        return Err("缺少 YAML 起始标记".into());
    }
    let start = text.len() - clean.len() + first.len();
    let mut at = start;
    for line in lines {
        if at - start > 128 * 1024 {
            return Err("属性区超过 128 KiB，仅读取原文".into());
        }
        if line.trim_end_matches(['\r', '\n']) == "---" {
            return Ok((&text[start..at], at + line.len()));
        }
        at += line.len();
    }
    Err("缺少 YAML 结束标记".into())
}

/// 禁止展开别名。默认解析器遇到重复键报错，不回显用户正文。
pub(super) fn properties(yaml: &str) -> Result<Map<String, Value>, String> {
    let options = serde_saphyr::options! {
        alias_limits: serde_saphyr::alias_limits!{max_total_replayed_events:0,max_alias_expansions_per_anchor:0},
    };
    serde_saphyr::from_str_with_options(yaml, options)
        .map_err(|_| "属性格式异常、重复键或含不安全的别名，保留原文".into())
}

/// 只替换一个完整的顶层单行标量，保留前后空格、引号、行内注释和正文。
pub(super) fn replace(source: &str, key: &str, value: &str) -> Result<String, String> {
    let (yaml, body_start) = split(source)?;
    let mut expected = properties(yaml)?;
    if expected.get(key).and_then(Value::as_str).is_none() {
        return Err(format!("缺少可编辑属性 {key}"));
    }
    expected.insert(key.into(), Value::String(value.into()));
    let mut offset = source.len() - source.trim_start_matches('\u{feff}').len();
    offset += source[offset..].find('\n').ok_or("无起始行")? + 1;
    for line in yaml.split_inclusive('\n') {
        // 严格只匹配顶层无前导空白的键行，避免误撞嵌套对象中的同名键。
        if line.starts_with([' ', '\t']) {
            offset += line.len();
            continue;
        }
        let Some((name, raw)) = line.split_once(':') else {
            offset += line.len();
            continue;
        };
        if name.trim_end() != key {
            offset += line.len();
            continue;
        }
        let raw = raw.trim_start_matches([' ', '\t']);
        let start = offset + line.len() - raw.len();
        let end = match raw.as_bytes().first() {
            Some(b'"') | Some(b'\'') => {
                let quote = raw.as_bytes()[0];
                let mut i = 1;
                while i < raw.len() {
                    let b = raw.as_bytes()[i];
                    if b == quote {
                        if quote == b'\'' && raw.as_bytes().get(i + 1) == Some(&quote) {
                            i += 2;
                            continue;
                        }
                        break;
                    }
                    i += if b == b'\\' && quote == b'"' { 2 } else { 1 };
                }
                if i >= raw.len() {
                    return Err("多行标量请在外部编辑器修改".into());
                }
                i + 1
            }
            _ => {
                // 行内注释可用空格或制表符分隔，未分隔的井号仍属于标量。
                let line = raw.trim_end_matches(['\n', '\r']);
                let end = line
                    .match_indices('#')
                    .find(|(i, _)| line[..*i].ends_with([' ', '\t']))
                    .map_or(line.len(), |(i, _)| i);
                line[..end].trim_end().len()
            }
        };
        if end == 0
            || raw.starts_with(['>', '|', '!', '&', '*'])
            || raw[..end].contains(['\r', '\n'])
        {
            return Err("复杂属性请在外部编辑器修改".into());
        }
        let candidate = if raw.starts_with('\'') {
            format!("'{}'", value.replace('\'', "''"))
        } else if raw.starts_with('"') {
            quoted(value)?
        } else {
            value.to_owned()
        };
        for replacement in [candidate, quoted(value)?] {
            let mut out = source.to_owned();
            out.replace_range(start..start + end, &replacement);
            let (next, at) = split(&out)?;
            // 同名文本也可能位于多行标量内部。二次解析必须只改变目标键。
            if out[at..] == source[body_start..] && properties(next).is_ok_and(|m| m == expected) {
                return Ok(out);
            }
        }
        return Err(format!("不能无损更新 {key}，请核对属性位置"));
    }
    Err(format!("未找到独立的属性 {key}"))
}

/// 仅替换单行数字或 JSON 序列，保留行尾注释。复杂 YAML 保留原文并要求外部核对。
pub(super) fn update_value(source: &str, key: &str, value: Value) -> Result<String, String> {
    let (yaml, body) = split(source)?;
    let mut expected = properties(yaml)?;
    let before = expected
        .insert(key.into(), value.clone())
        .ok_or("缺少待更新属性")?;
    let mut offset = source.len() - source.trim_start_matches('\u{feff}').len();
    offset += source[offset..].find('\n').ok_or("缺少起始行")? + 1;
    for line in yaml.split_inclusive('\n') {
        if !line.starts_with([' ', '\t'])
            && let Some((k, raw)) = line.split_once(':')
            && k.trim_end() == key
        {
            let content = raw.trim_start_matches([' ', '\t']);
            let start = offset + line.len() - content.len();
            let mut stream = serde_json::Deserializer::from_str(content).into_iter::<Value>();
            if stream.next().and_then(Result::ok).as_ref() != Some(&before) {
                return Err("多行或非受管格式，请在文档页核对后再试".into());
            }
            let mut out = source.to_string();
            out.replace_range(start..start + stream.byte_offset(), &value.to_string());
            let (head, at) = split(&out)?;
            if out[at..] == source[body..] && properties(head)? == expected {
                return Ok(out);
            }
            return Err("属性更新会影响其他值，保留原文".into());
        }
        offset += line.len()
    }
    Err("没有独立的顶层属性".into())
}

/// 轻度 URL 百分号解码（仅处理合法 UTF-8 字节序列，无效则回退原串）。
fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(hi), Some(lo)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2]))
        {
            out.push((hi << 4) | lo);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8(out).unwrap_or_else(|_| input.to_owned())
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

/// 提取站内相对 Markdown 链接目标，过滤外部协议与纯锚点，并基于当前文档路径安全归一化。
pub(super) fn normalize_internal_href(from_path: &Path, raw_url: &str) -> Option<String> {
    let url = raw_url.trim();
    if url.is_empty() || url.starts_with('#') || url.chars().any(char::is_control) {
        return None;
    }
    let lower = url.to_ascii_lowercase();
    if lower.starts_with("http://")
        || lower.starts_with("https://")
        || lower.starts_with("mailto:")
        || lower.starts_with("tel:")
        || lower.starts_with("javascript:")
        || lower.starts_with("file:")
        || lower.starts_with("data:")
    {
        return None;
    }
    let without_frag = url.split(['#', '?']).next().unwrap_or_default().trim();
    if without_frag.is_empty() || without_frag.starts_with('/') {
        return None;
    }
    let decoded = percent_decode(without_frag).replace('\\', "/");
    // 识别虚拟根前缀（如 `@project/...` / `@extra/...`）与普通相对路径。
    let (prefix, base_segs): (Option<String>, Vec<String>) =
        if let Some(rel) = super::strip_project_prefix(from_path) {
            let segs = rel
                .parent()
                .map(|p| {
                    p.components()
                        .filter_map(|c| c.as_os_str().to_str().map(str::to_owned))
                        .collect()
                })
                .unwrap_or_default();
            (Some(super::PROJECT_PREFIX.into()), segs)
        } else if let Some((extra_id, rel)) = super::parse_extra_path(from_path) {
            let segs = rel
                .parent()
                .map(|p| {
                    p.components()
                        .filter_map(|c| c.as_os_str().to_str().map(str::to_owned))
                        .collect()
                })
                .unwrap_or_default();
            (Some(format!("{}/{extra_id}", super::EXTRA_PREFIX)), segs)
        } else {
            let segs = from_path
                .parent()
                .map(|p| {
                    p.components()
                        .filter_map(|c| c.as_os_str().to_str().map(str::to_owned))
                        .collect()
                })
                .unwrap_or_default();
            (None, segs)
        };
    let mut stack = base_segs;
    for part in decoded.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                if stack.is_empty() {
                    return None;
                }
                stack.pop();
            }
            seg if super::safe_name(seg) => stack.push(seg.to_owned()),
            _ => return None,
        }
    }
    if stack.is_empty() {
        return None;
    }
    let joined = stack.join("/");
    let combined = match prefix {
        Some(p) => format!("{p}/{joined}"),
        None => joined,
    };
    Some(combined.strip_suffix(".md").unwrap_or(&combined).to_owned())
}

/// 从 YAML Frontmatter 读取业务标签字段（优先使用 `layout.field("tags")`，默认字段名时兼容单数 `tag:`）。
fn parse_tags(props: &Map<String, Value>, layout: &Layout) -> Vec<String> {
    let key = layout.field("tags");
    let val = props
        .get(key)
        .or_else(|| (key == "tags").then(|| props.get("tag")).flatten());
    let Some(val) = val else {
        return Vec::new();
    };
    let mut raw = Vec::new();
    match val {
        Value::Array(items) => {
            for item in items {
                if let Some(s) = item.as_str() {
                    raw.push(s.to_owned());
                }
            }
        }
        Value::String(s) => raw.push(s.clone()),
        _ => {}
    }
    super::normalize_tags(raw)
}

/// 在 YAML Frontmatter 中写入、替换或移除字符串数组属性（兼容行内 `[]` 与多行 `- item` 格式）。
pub(super) fn upsert_string_list(
    source: &str,
    key: &str,
    values: &[String],
) -> Result<String, String> {
    let rendered = if values.is_empty() {
        None
    } else {
        let items = values
            .iter()
            .map(|v| quoted(v))
            .collect::<Result<Vec<_>, _>>()?;
        Some(format!("[{}]", items.join(", ")))
    };
    let Ok((yaml, body_start)) = split(source) else {
        let stripped = source.trim_start_matches('\u{feff}');
        if stripped
            .lines()
            .next()
            .is_some_and(|l| l.trim_end_matches('\r') == "---")
        {
            return Err("文档 Frontmatter 未正确闭合，拒绝写入标签".into());
        }
        let Some(arr) = rendered else {
            return Ok(source.to_owned());
        };
        let eol = if source.contains("\r\n") {
            "\r\n"
        } else {
            "\n"
        };
        let bom_len = source.len() - stripped.len();
        let (bom, rest) = source.split_at(bom_len);
        return Ok(format!("{bom}---{eol}{key}: {arr}{eol}---{eol}{rest}"));
    };
    let mut expected = properties(yaml)?;
    if values.is_empty() {
        expected.remove(key);
    } else {
        expected.insert(
            key.to_owned(),
            Value::Array(values.iter().cloned().map(Value::String).collect()),
        );
    }
    let eol = if yaml.contains("\r\n") || (yaml.is_empty() && source.contains("\r\n")) {
        "\r\n"
    } else {
        "\n"
    };
    let mut base_off = source.len() - source.trim_start_matches('\u{feff}').len();
    base_off += source[base_off..].find('\n').ok_or("无起始行")? + 1;
    let lines: Vec<&str> = yaml.split_inclusive('\n').collect();
    let mut match_span: Option<(usize, usize)> = None;
    let mut off = base_off;
    let mut idx = 0;
    while idx < lines.len() {
        let line = lines[idx];
        let trimmed_start = line.trim_start_matches([' ', '\t']);
        let is_top_level = trimmed_start.len() == line.len();
        if is_top_level
            && let Some((name, _)) = line.split_once(':')
            && name.trim_end() == key
        {
            let start = off;
            let mut end = off + line.len();
            let mut j = idx + 1;
            while j < lines.len() {
                let next = lines[j];
                let only_ws = next.trim().is_empty();
                let indented = next.starts_with(' ') || next.starts_with('\t');
                let dash_item = next.trim_start().starts_with("- ");
                if only_ws || indented || dash_item {
                    end += next.len();
                    j += 1;
                } else {
                    break;
                }
            }
            match_span = Some((start, end));
            break;
        }
        off += line.len();
        idx += 1;
    }
    let next = match (match_span, rendered) {
        (Some((start, end)), Some(arr)) => {
            format!("{}{key}: {arr}{eol}{}", &source[..start], &source[end..])
        }
        (Some((start, end)), None) => {
            format!("{}{}", &source[..start], &source[end..])
        }
        (None, Some(arr)) => {
            let insert_at = base_off + yaml.len();
            format!(
                "{}{key}: {arr}{eol}{}",
                &source[..insert_at],
                &source[insert_at..]
            )
        }
        (None, None) => return Ok(source.to_owned()),
    };
    let (new_yaml, new_body_start) = split(&next)?;
    if properties(new_yaml)? != expected {
        return Err("更新标签不得改变其他属性".into());
    }
    if next[new_body_start..] != source[body_start..] {
        return Err("更新标签不得改变正文内容".into());
    }
    Ok(next)
}

/// 在 YAML Frontmatter 中无损新增、替换或删除顶层标量属性（`None` 表示移除）。
/// 每次更新后均二次解析校验仅目标键变动且正文逐字节不变。
pub(super) fn upsert_scalar_or_remove(
    source: &str,
    key: &str,
    value: Option<Value>,
) -> Result<String, String> {
    let format_val = |v: &Value| -> Result<String, String> {
        match v {
            Value::String(s) => quoted(s),
            Value::Bool(b) => Ok(b.to_string()),
            Value::Number(n) => Ok(n.to_string()),
            Value::Null => Ok("null".into()),
            _ => serde_json::to_string(v).map_err(|_| "属性值无法表示".into()),
        }
    };
    let Ok((yaml, body_start)) = split(source) else {
        let stripped = source.trim_start_matches('\u{feff}');
        if stripped
            .lines()
            .next()
            .is_some_and(|l| l.trim_end_matches('\r') == "---")
        {
            return Err("文档 Frontmatter 未正确闭合，拒绝写入属性".into());
        }
        let Some(val) = value else {
            return Ok(source.to_owned());
        };
        let rendered = format_val(&val)?;
        let eol = if source.contains("\r\n") {
            "\r\n"
        } else {
            "\n"
        };
        let bom_len = source.len() - stripped.len();
        let (bom, rest) = source.split_at(bom_len);
        return Ok(format!("{bom}---{eol}{key}: {rendered}{eol}---{eol}{rest}"));
    };
    let mut expected = properties(yaml)?;
    match &value {
        Some(v) => {
            expected.insert(key.to_owned(), v.clone());
        }
        None => {
            expected.remove(key);
        }
    }
    // 更新现有单行字符串值时优先复用 `replace` 以保留原有单引号风格与行尾 `# 注释`。
    if let Some(Value::String(ref s)) = value
        && !s.contains(['\r', '\n'])
        && matches!(expected.get(key), Some(Value::String(_)))
        && let Ok(replaced) = replace(source, key, s)
        && let Ok((new_yaml, new_body_start)) = split(&replaced)
        && replaced[new_body_start..] == source[body_start..]
        && properties(new_yaml).is_ok_and(|m| m == expected)
    {
        return Ok(replaced);
    }
    let eol = if yaml.contains("\r\n") || (yaml.is_empty() && source.contains("\r\n")) {
        "\r\n"
    } else {
        "\n"
    };
    let mut base_off = source.len() - source.trim_start_matches('\u{feff}').len();
    base_off += source[base_off..].find('\n').ok_or("无起始行")? + 1;
    let lines: Vec<&str> = yaml.split_inclusive('\n').collect();
    let mut match_span: Option<(usize, usize)> = None;
    let mut off = base_off;
    let mut idx = 0;
    while idx < lines.len() {
        let line = lines[idx];
        let is_top_level = !line.starts_with([' ', '\t']);
        if is_top_level
            && let Some((name, val_rest)) = line.split_once(':')
            && name.trim_end() == key
        {
            let start = off;
            let mut end = off + line.len();
            let val_trimmed = val_rest.trim();
            let is_block_scalar = val_trimmed.starts_with('|') || val_trimmed.starts_with('>');
            let mut j = idx + 1;
            while j < lines.len() {
                let next = lines[j];
                let indented = next.starts_with(' ') || next.starts_with('\t');
                let zero_dash = next.starts_with("- ") || next.trim_end() == "-";
                let blank_inside_block = next.trim().is_empty()
                    && (is_block_scalar
                        || lines
                            .get(j + 1)
                            .is_some_and(|n| n.starts_with(' ') || n.starts_with('\t')));
                if indented || zero_dash || blank_inside_block {
                    end += next.len();
                    j += 1;
                } else {
                    break;
                }
            }
            match_span = Some((start, end));
            break;
        }
        off += line.len();
        idx += 1;
    }
    let next = match (match_span, value) {
        (Some((start, end)), Some(v)) => {
            let rendered = format_val(&v)?;
            format!(
                "{}{key}: {rendered}{eol}{}",
                &source[..start],
                &source[end..]
            )
        }
        (Some((start, end)), None) => {
            format!("{}{}", &source[..start], &source[end..])
        }
        (None, Some(v)) => {
            let rendered = format_val(&v)?;
            let insert_at = base_off + yaml.len();
            format!(
                "{}{key}: {rendered}{eol}{}",
                &source[..insert_at],
                &source[insert_at..]
            )
        }
        (None, None) => return Ok(source.to_owned()),
    };
    let (new_yaml, new_body_start) = split(&next)?;
    if properties(new_yaml)? != expected {
        return Err("更新属性不得改变其他字段".into());
    }
    if next[new_body_start..] != source[body_start..] {
        return Err("更新属性不得改变正文内容".into());
    }
    Ok(next)
}

/// 从 YAML Frontmatter 读取 `aliases` 字段（支持数组或逗号分隔字符串）。
fn parse_aliases(props: &Map<String, Value>) -> Vec<String> {
    let Some(val) = props.get("aliases").or_else(|| props.get("alias")) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    match val {
        Value::Array(items) => {
            for item in items {
                if let Some(s) = item.as_str().map(str::trim).filter(|s| !s.is_empty()) {
                    out.push(s.to_owned());
                }
            }
        }
        Value::String(s) => {
            for part in s.split([',', '，']) {
                let p = part.trim();
                if !p.is_empty() {
                    out.push(p.to_owned());
                }
            }
        }
        _ => {}
    }
    out.truncate(32);
    out
}

/// 从脚本文档完整相对路径（含扩展名）生成稳定、唯一且满足 `valid_id` 的文档 ID。
fn derive_script_id(path: &Path) -> String {
    let raw = path.to_string_lossy().replace('\\', "/");
    let prefix = if super::is_project_path(path) {
        "proj-"
    } else if super::is_extra_path(path) {
        "extra-"
    } else {
        "scr-"
    };
    let body = super::strip_project_prefix(path)
        .or_else(|| path.strip_prefix(super::EXTRA_PREFIX).ok())
        .unwrap_or(path)
        .to_string_lossy()
        .replace('\\', "/");
    let sanitized: String = body
        .chars()
        .map(|c| {
            if c == '/' || c == '.' {
                '-'
            } else if c.is_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect();
    let digest = fnv1a_hex8(&raw);
    let mut head = String::new();
    let max_head = 80usize.saturating_sub(prefix.len() + 1 + digest.len());
    for ch in sanitized.chars() {
        if head.len() + ch.len_utf8() > max_head {
            break;
        }
        head.push(ch);
    }
    let head = head.trim_end_matches(['-', '_']);
    if head.is_empty() {
        format!("{prefix}{digest}")
    } else {
        format!("{prefix}{head}-{digest}")
    }
}

/// 从额外目录文档相对路径生成带 `extra-` 前缀且严格满足 `valid_id` 的确定性 ID。
fn derive_extra_id(path: &Path) -> String {
    let raw = path.to_string_lossy().replace('\\', "/");
    let rel = path.strip_prefix(super::EXTRA_PREFIX).unwrap_or(path);
    let no_ext = rel.with_extension("").to_string_lossy().replace('\\', "/");
    let sanitized: String = no_ext
        .chars()
        .map(|c| {
            if c == '/' {
                '-'
            } else if c.is_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect();
    let candidate = format!("extra-{sanitized}");
    if candidate.len() <= 80 && valid_id(&candidate) {
        return candidate;
    }
    let digest = fnv1a_hex8(&raw);
    let mut head = String::new();
    for ch in sanitized.chars() {
        if head.len() + ch.len_utf8() > 60 {
            break;
        }
        head.push(ch);
    }
    let head = head.trim_end_matches(['-', '_']);
    if head.is_empty() {
        format!("extra-{digest}")
    } else {
        format!("extra-{head}-{digest}")
    }
}

/// 对稳定字符串计算 32 位 FNV-1a 短哈希，用于超长/重名路径的确定性去重。
fn fnv1a_hex8(input: &str) -> String {
    let mut hash: u32 = 0x811c_9dc5;
    for b in input.as_bytes() {
        hash ^= u32::from(*b);
        hash = hash.wrapping_mul(0x0100_0193);
    }
    format!("{hash:08x}")
}

/// 从相对路径生成稳定、唯一且满足 `valid_id` 的文档 ID。
fn derive_path_id(path: &Path) -> String {
    let raw = path.with_extension("").to_string_lossy().replace('\\', "/");
    let sanitized: String = raw
        .chars()
        .map(|c| {
            if c == '/' {
                '-'
            } else if c.is_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect();
    if sanitized.chars().count() <= 64 && valid_id(&sanitized) {
        sanitized
    } else {
        let prefix: String = sanitized.chars().take(52).collect();
        let trimmed = prefix.trim_end_matches(['-', '_']);
        let head = if trimmed.is_empty() { "doc" } else { trimmed };
        let digest = fnv1a_hex8(&raw);
        let candidate = format!("{head}-{digest}");
        if valid_id(&candidate) {
            candidate
        } else {
            format!("doc-{digest}")
        }
    }
}

/// 从项目文档相对路径生成带 `proj-` 前缀且严格满足 `valid_id`（字节数 `<= 80`）的确定性 ID。
fn derive_project_id(path: &Path) -> String {
    let rel = super::strip_project_prefix(path).unwrap_or(path);
    let raw = rel.with_extension("").to_string_lossy().replace('\\', "/");
    let sanitized: String = raw
        .chars()
        .map(|c| {
            if c == '/' {
                '-'
            } else if c.is_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect();
    let candidate = format!("proj-{sanitized}");
    if candidate.len() <= 80 && valid_id(&candidate) {
        return candidate;
    }
    let digest = fnv1a_hex8(&raw);
    let mut prefix = String::new();
    for ch in sanitized.chars() {
        if prefix.len() + ch.len_utf8() > 60 {
            break;
        }
        prefix.push(ch);
    }
    let head = prefix.trim_end_matches(['-', '_']);
    if head.is_empty() {
        format!("proj-{digest}")
    } else {
        let shortened = format!("proj-{head}-{digest}");
        if shortened.len() <= 80 && valid_id(&shortened) {
            shortened
        } else {
            format!("proj-{digest}")
        }
    }
}

/// 从 `a__b` 形态的文件名或目录名提取 `(疑似 ID, 疑似标题)`。
pub(super) fn split_double_underscore(name: &str) -> Option<(String, String)> {
    let (left, right) = name.split_once("__")?;
    let is_req_id = |s: &str| valid_id(s) && s.is_ascii() && s.bytes().any(|b| b.is_ascii_digit());
    if is_req_id(right) {
        Some((right.to_owned(), left.to_owned()))
    } else if is_req_id(left) {
        Some((left.to_owned(), right.to_owned()))
    } else {
        None
    }
}

/// 从 Markdown 正文前 40 行提取首个 `# ` 一级标题。
fn first_heading(body: &str) -> Option<String> {
    let mut in_fence = false;
    for line in body.lines().take(40) {
        let trimmed = line.trim();
        if trimmed.starts_with("```") || trimmed.starts_with("~~~") {
            in_fence = !in_fence;
            continue;
        }
        if in_fence {
            continue;
        }
        if let Some(rest) = trimmed.strip_prefix("# ") {
            let t = rest.trim();
            if !t.is_empty() && !t.chars().any(char::is_control) {
                return Some(t.to_owned());
            }
        }
    }
    None
}

/// 将 Obsidian/常见中英文需求状态映射为统一内部状态键。
fn map_requirement_state(raw: Option<&str>) -> String {
    let Some(s) = raw.map(str::trim) else {
        return "new".into();
    };
    match s.to_lowercase().as_str() {
        "done" | "completed" | "closed" | "archived" | "cancelled" | "canceled" | "delivered"
        | "已完成" | "完成" | "已交付" | "已结案" | "已归档" | "已关闭" | "已取消" | "已废弃" => {
            "done".into()
        }
        "review"
        | "verifying"
        | "testing"
        | "verified"
        | "implemented"
        | "awaiting_review"
        | "awaiting_acceptance"
        | "验收中"
        | "待验收"
        | "待确认"
        | "验证中"
        | "测试中"
        | "已实施"
        | "评审中" => "review".into(),
        "active" | "in_progress" | "in-progress" | "investigating" | "analyzing" | "analyzed"
        | "planned" | "ready" | "doing" | "进行中" | "实施中" | "开发中" | "调查中" | "分析中"
        | "已分析" | "规划中" | "已规划" | "可执行" => "active".into(),
        _ => "new".into(),
    }
}

impl Document {
    /// 只读诊断允许查看较新版本：声明了 workspace 时必须严格匹配；普通无 workspace 文档归属当前已绑定根。
    pub fn belongs_to(workspace: WorkspaceKey, layout: &Layout, source: &str) -> bool {
        let Ok((yaml, _)) = split(source) else {
            return true;
        };
        let Ok(props) = properties(yaml) else {
            return false;
        };
        match props.get(layout.field("workspace")).and_then(Value::as_str) {
            Some(key) => Uuid::parse_str(key).ok() == Some(workspace.0),
            None => true,
        }
    }

    /// 精确校验 GitSpace 原生主记录；对普通 Obsidian/Markdown 文档与脚本文档执行无损兼容解析。
    pub fn parse(
        workspace: WorkspaceKey,
        layout: &Layout,
        path: &Path,
        source: &str,
    ) -> Result<Self, String> {
        layout.validate()?;
        let kind = layout.kind(path).ok_or("文档路径不符合本区布局")?;
        let format = layout.doc_format(path).ok_or("不支持的文档格式")?;
        let owner_requirement = layout.owner_requirement_id(path);
        // 纯图片文件：零正文解析，仅生成稳定标识、展示标题与只读权限策略。
        if let super::DocFormat::Image(_) = format {
            let id = derive_script_id(path);
            let title = path
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("image")
                .to_owned();
            let origin = layout
                .origin(path, &title)
                .unwrap_or(super::DocOrigin::VaultKnowledge);
            let write_policy = layout.write_policy(path, None, None);
            return Ok(Self {
                project: None,
                key: DocKey { workspace, id },
                kind,
                title,
                slug: None,
                state: None,
                acceptance: None,
                round: None,
                references: BTreeSet::new(),
                body_start: 0,
                format,
                owner_requirement,
                aliases: Vec::new(),
                tags: Vec::new(),
                origin,
                write_policy,
                outline: Vec::new(),
                sections: Vec::new(),
                rich_links: Vec::new(),
                images: Vec::new(),
                health_warnings: Vec::new(),
            });
        }
        // 脚本文档（如 .sql/.sh/.json）：不解析 YAML、不要求 H1，仅逐行扫描注释中的双链。
        if let super::DocFormat::Script(_) = format {
            let id = derive_script_id(path);
            let title = path
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("script")
                .to_owned();
            let (rich_links, health_warnings) =
                super::structure::extract_script_links(source, workspace, Some(&id))?;
            let mut references = BTreeSet::new();
            for rl in &rich_links {
                if rl.normalized_target != id {
                    references.insert(Reference {
                        kind: rl.kind,
                        target: rl.normalized_target.clone(),
                    });
                }
            }
            let origin = layout
                .origin(path, &title)
                .unwrap_or(super::DocOrigin::VaultKnowledge);
            let write_policy = layout.write_policy(path, None, None);
            return Ok(Self {
                project: None,
                key: DocKey { workspace, id },
                kind,
                title,
                slug: None,
                state: None,
                acceptance: None,
                round: None,
                references,
                body_start: 0,
                format,
                owner_requirement,
                aliases: Vec::new(),
                tags: Vec::new(),
                origin,
                write_policy,
                outline: Vec::new(),
                sections: Vec::new(),
                rich_links,
                images: Vec::new(),
                health_warnings,
            });
        }
        let is_extra = super::is_extra_path(path);
        let parsed_fm = if kind != Kind::Project {
            match split(source) {
                Ok((yaml, body_start)) => Ok((properties(yaml)?, body_start)),
                Err(e) => Err(e),
            }
        } else {
            split(source)
                .and_then(|(yaml, body_start)| properties(yaml).map(|props| (props, body_start)))
        };

        if kind != Kind::Project
            && !is_extra
            && let Ok((ref props, body_start)) = parsed_fm
        {
            let field = |key: &str| props.get(layout.field(key));
            let is_native = field("schema_version").is_some()
                && field("workspace").is_some()
                && field("id").is_some();
            if is_native {
                let string = |key: &str| {
                    field(key)
                        .and_then(Value::as_str)
                        .filter(|s| !s.trim().is_empty() && !s.chars().any(char::is_control))
                        .ok_or_else(|| format!("属性缺失或无效 · {key}"))
                };
                if field("schema_version").and_then(Value::as_u64) != Some(1) {
                    return Err("不支持此文档版本".into());
                }
                if Uuid::parse_str(string("workspace")?).ok() != Some(workspace.0) {
                    return Err("文档工作区不匹配，拒绝登记".into());
                }
                let id = string("id")?;
                if !valid_id(id) {
                    return Err("文档 ID 格式无效".into());
                }
                let title = string("title")?.to_owned();
                let mut health_warnings = Vec::new();
                let (req_slug, state, round) = if kind == Kind::Requirement {
                    let folder = path
                        .parent()
                        .and_then(Path::file_name)
                        .and_then(|s| s.to_str())
                        .ok_or("缺少需求目录")?;
                    let slug = string("slug")?.to_owned();
                    if folder != format!("{id}__{slug}") {
                        return Err("需求目录与 ID 或固定简称不符".into());
                    }
                    let round = field("round")
                        .and_then(Value::as_u64)
                        .filter(|r| *r > 0)
                        .ok_or("需求轮次无效")?;
                    (Some(slug), Some(string("state")?.to_owned()), Some(round))
                } else {
                    (None, None, None)
                };
                let mut references = BTreeSet::new();
                if let Some(value) = field("relations") {
                    let links: Vec<Link> =
                        serde_json::from_value(value.clone()).map_err(|_| "关系需要 kind 和 id")?;
                    for link in links {
                        if link.workspace.is_some_and(|k| k != workspace.0) || !valid_id(&link.id) {
                            return Err("跨区或无效的需求关系".into());
                        }
                        if link.id == id {
                            return Err("文档不能关联自身".into());
                        }
                        references.insert(Reference {
                            kind: link.kind,
                            target: link.id,
                        });
                    }
                }
                let parsed_struct = super::structure::extract_structure(
                    source,
                    body_start,
                    path,
                    workspace,
                    Some(id),
                    true,
                )?;
                for rl in &parsed_struct.rich_links {
                    references.insert(Reference {
                        kind: rl.kind,
                        target: rl.normalized_target.clone(),
                    });
                }
                health_warnings.extend(parsed_struct.warnings);
                let project = super::Project::parse(props, layout, kind)?;
                let origin = layout
                    .origin(path, &title)
                    .unwrap_or(if kind == Kind::Requirement {
                        super::DocOrigin::VaultRequirement
                    } else {
                        super::DocOrigin::VaultKnowledge
                    });
                let write_policy = layout.write_policy(path, project.as_ref(), state.as_deref());
                return Ok(Self {
                    project,
                    key: DocKey {
                        workspace,
                        id: id.into(),
                    },
                    kind,
                    title,
                    slug: req_slug,
                    state,
                    acceptance: field("acceptance")
                        .and_then(Value::as_str)
                        .map(str::to_owned),
                    round,
                    references,
                    body_start,
                    format,
                    owner_requirement,
                    aliases: parse_aliases(props),
                    tags: parse_tags(props, layout),
                    origin,
                    write_policy,
                    outline: parsed_struct.outline,
                    sections: parsed_struct.sections,
                    rich_links: parsed_struct.rich_links,
                    images: parsed_struct.images,
                    health_warnings,
                });
            }
        }

        // 兼容分支：普通 Obsidian / Markdown 文档（保留跨区 UUID 校验）。
        let (props, body_start) = match parsed_fm {
            Ok((p, start)) => (Some(p), start),
            Err(_) => (
                None,
                if source.starts_with('\u{feff}') {
                    '\u{feff}'.len_utf8()
                } else {
                    0
                },
            ),
        };
        if let Some(p) = &props {
            if kind != Kind::Project
                && let Some(ver) = p
                    .get(layout.field("schema_version"))
                    .or_else(|| p.get("schema_version"))
                && ver.as_u64() != Some(1)
            {
                return Err("不支持此文档版本".into());
            }
            if let Some(ws) = p.get(layout.field("workspace")).and_then(Value::as_str)
                && Uuid::parse_str(ws).ok() != Some(workspace.0)
            {
                return Err("文档工作区不匹配，拒绝登记".into());
            }
        }
        let str_prop = |keys: &[&str]| -> Option<String> {
            let p = props.as_ref()?;
            for k in keys {
                if let Some(v) = p
                    .get(*k)
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty() && !s.chars().any(char::is_control))
                {
                    return Some(v.to_owned());
                }
            }
            None
        };
        let stem = path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("doc")
            .to_owned();
        let parent_name = path
            .parent()
            .and_then(Path::file_name)
            .and_then(|s| s.to_str())
            .map(str::to_owned);
        let pair_from_file = if kind == Kind::Requirement {
            split_double_underscore(&stem)
        } else {
            None
        };
        let pair_from_parent = if kind == Kind::Requirement {
            parent_name.as_deref().and_then(split_double_underscore)
        } else {
            None
        };
        let pair = pair_from_file.or(pair_from_parent);

        let id = if kind == Kind::Project && !is_extra {
            derive_project_id(path)
        } else if is_extra {
            derive_extra_id(path)
        } else {
            // 仅需求主文档可从 `"需求编号"` 提取自身 ID；子文档/知识文档引用 `"需求编号"` 仅作关联语义，不得撞车。
            let id_keys: &[&str] = if kind == Kind::Requirement {
                &[layout.field("id"), "id", "需求编号"]
            } else {
                &[layout.field("id"), "id"]
            };
            str_prop(id_keys)
                .filter(|s| valid_id(s))
                .or_else(|| pair.as_ref().map(|(i, _)| i.clone()))
                .unwrap_or_else(|| derive_path_id(path))
        };

        let title = str_prop(&[layout.field("title"), "title", "需求简称", "标题"])
            .or_else(|| first_heading(&source[body_start..]))
            .or_else(|| {
                pair.as_ref()
                    .map(|(_, t)| t.clone())
                    .filter(|t| !t.is_empty())
            })
            .unwrap_or_else(|| match (kind, parent_name.as_deref()) {
                (Kind::Project, Some(p))
                    if !p.is_empty()
                        && p != super::PROJECT_PREFIX
                        && (stem.eq_ignore_ascii_case("README")
                            || stem.eq_ignore_ascii_case("index")) =>
                {
                    format!("{p} · {stem}")
                }
                (Kind::Knowledge, Some(p)) if !p.is_empty() => format!("{p} · {stem}"),
                _ => stem.clone(),
            });

        let (req_slug, state, round) = if kind == Kind::Requirement {
            let st = map_requirement_state(
                str_prop(&[layout.field("state"), "state", "需求状态", "status"]).as_deref(),
            );
            let slug = str_prop(&[layout.field("slug"), "slug", "需求简称"]).or_else(|| {
                pair.as_ref()
                    .map(|(_, t)| t.clone())
                    .filter(|t| !t.is_empty())
            });
            (slug, Some(st), Some(1))
        } else {
            (None, None, None)
        };

        let mut references = BTreeSet::new();
        let parsed_struct = match super::structure::extract_structure(
            source,
            body_start,
            path,
            workspace,
            Some(&id),
            false,
        ) {
            Ok(s) => s,
            Err(err) if err.contains("跨工作区") => return Err(err),
            Err(_) => super::structure::ParsedStructure::default(),
        };
        for rl in &parsed_struct.rich_links {
            if rl.normalized_target != id {
                references.insert(Reference {
                    kind: rl.kind,
                    target: rl.normalized_target.clone(),
                });
            }
        }
        let origin = layout
            .origin(path, &title)
            .unwrap_or(super::DocOrigin::VaultKnowledge);
        let write_policy = layout.write_policy(path, None, state.as_deref());

        Ok(Self {
            project: None,
            key: DocKey { workspace, id },
            kind,
            title,
            slug: req_slug,
            state,
            acceptance: str_prop(&[layout.field("acceptance"), "acceptance"]),
            round,
            references,
            body_start,
            format,
            owner_requirement,
            aliases: props.as_ref().map(parse_aliases).unwrap_or_default(),
            tags: props
                .as_ref()
                .map(|p| parse_tags(p, layout))
                .unwrap_or_default(),
            origin,
            write_policy,
            outline: parsed_struct.outline,
            sections: parsed_struct.sections,
            rich_links: parsed_struct.rich_links,
            images: parsed_struct.images,
            health_warnings: parsed_struct.warnings,
        })
    }
}
