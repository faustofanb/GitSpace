//! Managed Markdown notes share the normal knowledge writer and workflow artifact store.
use anyhow::{Context, Result, bail};
use gitspace_knowledge::{KnowledgeDocMeta, KnowledgeStore, MarkdownFence};
use gitspace_workflow::{
    RegisterArtifactInput, WorkflowRequirement, WorkflowStore, sanitize_short_name,
};
use gitspace_workspace::WorkspaceConfig;
use serde_json::Value;

use super::require_str;

/// Resolve stable names before writing. Do not silently redirect an existing artifact.
fn note_path(req: &WorkflowRequirement, kind: &str, args: &Value) -> Result<String> {
    let previous = req
        .artifacts
        .iter()
        .filter(|a| a.kind == kind)
        .collect::<Vec<_>>();
    let canonical = match kind {
        "business_rule" => {
            let domain = component(require_str(args, "domain")?)?;
            let topic = component(require_str(args, "topic")?)?;
            format!("knowledge/业务域/{domain}/{topic}.md")
        }
        "requirement" | "test_guide" => match previous.as_slice() {
            [one] => one.rel_path.clone(),
            [] => {
                let name = component(&req.short_name)?;
                if kind == "test_guide" {
                    format!("knowledge/测试/{name}/页面测试指南.md")
                } else {
                    let id = component(&req.req_id)?;
                    let year = req
                        .created_at
                        .get(..4)
                        .filter(|v| v.bytes().all(|b| b.is_ascii_digit()))
                        .context("需求创建日期缺少年份")?;
                    format!("knowledge/需求/{year}/{name}__{id}.md")
                }
            }
            _ => bail!("同一需求已关联多篇 {kind}，请核对原文件后按路径维护"),
        },
        _ => bail!("kind 仅支持 requirement、business_rule、test_guide"),
    };
    if !(canonical.starts_with("knowledge/") || canonical.starts_with("docs/"))
        || !canonical.ends_with(".md")
        || canonical.contains('\\')
        || canonical
            .split('/')
            .any(|s| s.is_empty() || s.starts_with('.'))
    {
        bail!("关联路径不属于可维护的 Markdown 文档");
    }
    if let Some(path) = args.get("rel_path") {
        if path.as_str() != Some(canonical.as_str()) {
            bail!("请沿用文档路径 {canonical}，历史文件可先用 workflow_register_artifact 关联");
        }
    }
    Ok(canonical)
}

/// Reject ambiguous path components, including Obsidian link delimiters.
fn component(raw: &str) -> Result<String> {
    let name = sanitize_short_name(raw);
    if name.is_empty()
        || name.starts_with('.')
        || name.contains(['#', '^', '[', ']'])
        || name.chars().any(char::is_control)
        || raw.contains(['/', '\\'])
    {
        bail!("文档命名包含非法路径或双链保留字符");
    }
    Ok(name)
}

/// Preserve custom Obsidian properties. Supply minimal properties for plain Markdown.
fn render_note(content: &str, kind: &str, req_id: &str) -> Result<String> {
    let text = content.trim_start();
    let mut lines = text.lines();
    let properties = text.lines().next() == Some("---");
    if properties {
        lines.next();
        let mut closed = false;
        for line in lines.by_ref() {
            if line == "---" {
                closed = true;
                break;
            }
            if kind != "business_rule" {
                if let Some(value) = line.strip_prefix("requirement:") {
                    if value.trim().trim_matches(['"', '\'']) != req_id {
                        bail!("文档属性中的需求编号与当前需求不符");
                    }
                }
            }
        }
        if !closed {
            bail!("文档属性区没有结束标记");
        }
    }
    let title = lines
        .find(|l| !l.trim().is_empty())
        .and_then(|l| l.strip_prefix("# "))
        .map(str::trim)
        .filter(|h| !h.is_empty())
        .context("正文需以一级标题开头")?;
    let mut section_empty = true;
    let mut fence = MarkdownFence::default();
    for line in lines.map(str::trim).filter(|l| !l.is_empty()) {
        if fence.consume(line) {
            continue;
        }
        if line.starts_with("# ") {
            bail!("正文只保留一个一级标题");
        }
        if line.starts_with("## ") || line.starts_with("### ") {
            if section_empty {
                bail!("标题下缺少结论或有效内容");
            }
            section_empty = true;
        } else if !matches!(line, "待补充" | "待调查。" | "暂无。" | "TODO") {
            section_empty = false;
        }
    }
    if section_empty || fence.is_open() {
        bail!("正文存在空章节或未闭合代码块");
    }
    if properties {
        return Ok(content.to_owned());
    }
    // Business rules can outlive many requirements. Their many-to-many links live in workflow.
    let req = if kind == "business_rule" {
        String::new()
    } else {
        format!("requirement: {}\n", serde_json::to_string(req_id)?)
    };
    Ok(format!(
        "---\ntitle: {}\n{req}tags: [{kind}]\n---\n\n{text}",
        serde_json::to_string(title)?
    ))
}

/// Save an explicitly scoped note and idempotently attach it to the requirement.
pub(super) fn save(
    knowledge: &mut KnowledgeStore,
    workflow: &WorkflowStore,
    ws: &WorkspaceConfig,
    args: &Value,
) -> Result<KnowledgeDocMeta> {
    let req_id = require_str(args, "req_id")?;
    let kind = require_str(args, "kind")?;
    let req = workflow
        .get_native_requirement(req_id)?
        .filter(|r| r.workspace_id == ws.id)
        .context("工作空间内无此 GitSpace 需求，旧版 Praxis 文档请沿用原路径")?;
    let path = note_path(&req, kind, args)?;
    let content = render_note(require_str(args, "content")?, kind, req_id)?;
    let digest = args
        .get("expected_sha256")
        .and_then(Value::as_str)
        .unwrap_or("");
    let meta = knowledge.save_doc(ws, &path, &content, Some(digest))?;
    workflow
        .register_artifact(RegisterArtifactInput {
            req_id: req_id.to_owned(),
            rel_path: meta.rel_path.clone(),
            kind: kind.to_owned(),
            summary: meta.title.clone(),
        })
        .with_context(|| format!("文档已保存至 {path}，关联失败。可用相同内容重试或补登记"))?;
    Ok(meta)
}
