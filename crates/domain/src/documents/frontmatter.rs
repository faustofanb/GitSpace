//! YAML 只做有界语义校验。写入沿用原始字节位置，不序列化整份文档。

use super::{
    BTreeSet, DocKey, Document, Kind, Layout, Path, Reference, Relation, WorkspaceKey, valid_id,
};
use markdown::{ParseOptions, mdast::Node};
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
        if let Some((k, raw)) = line.split_once(':')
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

/// 仅采集正文文本节点。围栏、行内代码与示例中的双链不参与业务关系。
fn wiki_links(
    body: &str,
    workspace: WorkspaceKey,
    refs: &mut BTreeSet<Reference>,
) -> Result<(), String> {
    let tree =
        markdown::to_mdast(body, &ParseOptions::default()).map_err(|_| "Markdown 结构错误")?;
    let mut nodes = vec![&tree];
    let mut titles = 0;
    while let Some(node) = nodes.pop() {
        if let Some(children) = node.children() {
            nodes.extend(children);
        }
        match node {
            Node::Heading(h) if h.depth == 1 => titles += 1,
            Node::Text(text) => {
                for tail in text.value.split("[[").skip(1) {
                    let Some((link, _)) = tail.split_once("]]") else {
                        continue;
                    };
                    let dest = link.split(['|', '#']).next().unwrap_or_default().trim();
                    if dest.is_empty() {
                        continue;
                    }
                    let dest = if let Some((scope, id)) = dest.split_once("::") {
                        if Uuid::parse_str(scope).ok() != Some(workspace.0) {
                            return Err("禁止跨工作区双链".into());
                        }
                        id
                    } else {
                        dest
                    };
                    if dest.split('/').any(|part| !super::safe_name(part)) {
                        return Err("双链超出本区或含非法路径".into());
                    }
                    refs.insert(Reference {
                        kind: Relation::Wiki,
                        target: dest.trim_end_matches(".md").to_owned(),
                    });
                }
            }
            _ => {}
        }
    }
    if titles != 1 {
        return Err("正文须有且仅有一个一级标题".into());
    }
    Ok(())
}

impl Document {
    /// 只读诊断允许查看较新版本，但仍需能唯一核对归属，不能凭文件名猜测。
    pub fn belongs_to(workspace: WorkspaceKey, layout: &Layout, source: &str) -> bool {
        split(source)
            .and_then(|(yaml, _)| properties(yaml))
            .is_ok_and(|props| {
                props
                    .get(layout.field("workspace"))
                    .and_then(Value::as_str)
                    .and_then(|key| Uuid::parse_str(key).ok())
                    == Some(workspace.0)
            })
    }

    /// 精确校验 schema、工作区、ID、轮次和关系。未知自定义属性不进入业务模型。
    pub fn parse(
        workspace: WorkspaceKey,
        layout: &Layout,
        path: &Path,
        source: &str,
    ) -> Result<Self, String> {
        layout.validate()?;
        let kind = layout.kind(path).ok_or("文档路径不符合本区布局")?;
        let (yaml, body_start) = split(source)?;
        let props = properties(yaml)?;
        let field = |key: &str| props.get(layout.field(key));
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
        let (state, round) = if kind == Kind::Requirement {
            let folder = path
                .parent()
                .and_then(Path::file_name)
                .and_then(|s| s.to_str())
                .ok_or("缺少需求目录")?;
            if folder != format!("{id}__{}", string("slug")?) {
                return Err("需求目录与 ID 或固定简称不符".into());
            }
            let round = field("round")
                .and_then(Value::as_u64)
                .filter(|r| *r > 0)
                .ok_or("需求轮次无效")?;
            (Some(string("state")?.to_owned()), Some(round))
        } else {
            (None, None)
        };
        let mut references = BTreeSet::new();
        if let Some(value) = field("relations") {
            let links: Vec<Link> =
                serde_json::from_value(value.clone()).map_err(|_| "关系需要 kind 和 id")?;
            for link in links {
                if link.workspace.is_some_and(|k| k != workspace.0) || !valid_id(&link.id) {
                    return Err("跨区或无效的需求关系".into());
                }
                references.insert(Reference {
                    kind: link.kind,
                    target: link.id,
                });
            }
        }
        wiki_links(&source[body_start..], workspace, &mut references)?;
        if references.iter().any(|r| r.target == id) {
            return Err("文档不能关联自身".into());
        }
        Ok(Self {
            project: super::Project::parse(&props, layout, kind)?,
            key: DocKey {
                workspace,
                id: id.into(),
            },
            kind,
            title,
            state,
            acceptance: field("acceptance")
                .and_then(Value::as_str)
                .map(str::to_owned),
            round,
            references,
            body_start,
        })
    }
}
