//! 工作区级 MCP 通用辅助函数与类型化参数解码工具。

use crate::{LocalRegistry, VaultStatus, registry::documents::LocalVault, repo_ops::RepoCommand};
use gitspace_application::{
    WorkspaceRef,
    documents::{Library, Page, SaveError},
};
use gitspace_domain::{
    CheckoutIdentity, WorkspaceKey,
    discovery::{Layer, Override},
    documents::{DocFormat, DocKey, Kind, Layout, is_extra_path, parse_numeric_prefix},
    policy::{Effective, Pack, Policy},
};
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use std::{
    path::Path,
    time::{SystemTime, UNIX_EPOCH},
};

/// 将 JSON-RPC 工具入参反序列化为强类型请求 DTO（允许空对象或 `null`）。
pub(super) fn parse_args<T: DeserializeOwned>(args: &Value) -> Result<T, String> {
    let payload = if args.is_null() {
        json!({})
    } else {
        args.clone()
    };
    serde_json::from_value(payload).map_err(|e| format!("参数格式无效：{e}"))
}

/// 校验必填字符串参数并返回去除首尾空白后的值。
pub(super) fn require_arg(value: Option<String>, name: &str) -> Result<String, String> {
    value
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .ok_or_else(|| format!("缺少必需参数 {name}"))
}

pub(super) fn repo_command_json(cmd: &RepoCommand) -> Value {
    json!({
        "key": cmd.key,
        "name": cmd.name,
        "kind": cmd.kind_key,
        "args": cmd.args,
        "source": cmd.source,
        "origin": cmd.origin,
        "disabled": cmd.disabled,
        "repo_override": cmd.repo_override,
        "ws_override": cmd.ws_override,
        "allowed_under_manual": cmd.allowed_under_manual(),
        "long_running": cmd.is_long_running(),
    })
}

pub(super) fn opt_str<'a>(args: &'a Value, key: &str) -> Option<&'a str> {
    args.get(key).and_then(Value::as_str)
}

pub(super) fn opt_str_vec(args: &Value, key: &str) -> Vec<String> {
    args.get(key)
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default()
}

pub(super) fn req_str<'a>(args: &'a Value, key: &str) -> Result<&'a str, String> {
    args.get(key)
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| format!("缺少必填参数：{key}"))
}

pub(super) fn kind_name(kind: Kind) -> &'static str {
    match kind {
        Kind::Requirement => "requirement",
        Kind::Knowledge => "knowledge",
        Kind::Project => "project",
    }
}

pub(super) fn format_save_error(err: SaveError) -> String {
    match err {
        SaveError::Conflict(_) => "目标文档在外部已变更，请刷新核对后再写入".into(),
        SaveError::Refused(e) => format!("文档写入被拒绝 · {e}"),
    }
}

pub(super) fn format_name(format: &DocFormat) -> &'static str {
    match format {
        DocFormat::Markdown => "markdown",
        DocFormat::Script(_) => "script",
    }
}

pub(super) fn strip_leading_seq(stem: &str) -> &str {
    let bytes = stem.as_bytes();
    let digits = bytes.iter().take_while(|b| b.is_ascii_digit()).count();
    if digits > 0
        && digits <= 6
        && let Some(&sep) = bytes.get(digits)
        && matches!(sep, b'-' | b'_' | b'.' | b' ')
    {
        return stem[digits + 1..].trim();
    }
    stem.trim()
}

pub(super) fn session_doc_json(vault: &LocalVault, page: &Page, req_id: &str) -> Value {
    let filename = page
        .path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or_default();
    let ext = page
        .path
        .extension()
        .and_then(|s| s.to_str())
        .unwrap_or("md")
        .to_ascii_lowercase();
    json!({
        "id": page.document.key.id,
        "title": page.document.title,
        "filename": filename,
        "seq": parse_numeric_prefix(filename),
        "extension": ext,
        "format": format_name(&page.document.format),
        "is_primary": page.document.key.id == req_id && page.document.kind == Kind::Requirement,
        "path": page.path.display().to_string(),
        "disk_path": vault.disk_path(page).display().to_string(),
        "wiki_link": page.wiki(),
        "readonly": page.document.kind == Kind::Project && !is_extra_path(&page.path),
    })
}

pub(super) fn find_doc_page<'a>(library: &'a Library, ws: WorkspaceKey, target: &str) -> Option<&'a Page> {
    if let Some(page) = library.find(&DocKey {
        workspace: ws,
        id: target.to_owned(),
    }) {
        return Some(page.as_ref());
    }
    if let Some(id) = library.resolve_link(None, target)
        && let Some(page) = library.pages.get(&id)
    {
        return Some(page.as_ref());
    }
    let clean = target.trim().trim_start_matches("./");
    library.pages.values().find_map(|p| {
        let rel = p.path.display().to_string();
        if rel == clean || rel.ends_with(&format!("/{clean}")) {
            Some(p.as_ref())
        } else {
            None
        }
    })
}

pub(super) fn pick_repo<'a>(
    repos: &'a [CheckoutIdentity],
    repo_arg: Option<&str>,
) -> Result<&'a CheckoutIdentity, String> {
    if repos.is_empty() {
        return Err("当前工作区尚未登记任何仓库".into());
    }
    let Some(want) = repo_arg.map(str::trim).filter(|s| !s.is_empty()) else {
        if repos.len() == 1 {
            return Ok(&repos[0]);
        }
        return Err("当前工作区有多个已登记仓库，请传入 repo 参数".into());
    };
    repos
        .iter()
        .find(|co| co.relative_path.display().to_string() == want)
        .ok_or_else(|| format!("未找到已登记仓库：{want}"))
}

pub(super) fn has_explicit_field(policy: &Policy, repo_rel: &str, key: &str) -> bool {
    let explicitly_set = |layer: &Layer| {
        layer
            .get(key)
            .is_some_and(|ov| !matches!(ov, Override::Inherit))
    };
    policy
        .repositories
        .get(repo_rel)
        .is_some_and(explicitly_set)
        || explicitly_set(&policy.workspace)
        || explicitly_set(&policy.preset)
        || (key == "task.branch" && policy.pack != Pack::General)
}

pub(super) fn effective_scalar(effective: &Effective, key: &str) -> Result<String, String> {
    match effective.fields.get(key) {
        Some(f) if f.conflict.is_some() => Err(format!("{key} 配置冲突，请先核对来源")),
        Some(f) if !f.disabled => f
            .values
            .first()
            .cloned()
            .ok_or_else(|| format!("{key} 已清空")),
        _ => Err(format!("{key} 已禁用或缺失")),
    }
}

pub(super) fn lookup_requirement_meta(
    db: &LocalRegistry,
    entry: &WorkspaceRef,
    req_id: &str,
) -> (Option<String>, Option<String>, u64) {
    let scoped = db.scoped(entry.clone());
    if let Ok(VaultStatus::Ready(vault)) = scoped.inspect_vault(entry)
        && let Ok(sources) = vault.collect(None, None)
    {
        let lib = Library::assemble(entry.key, &sources);
        if let Some(page) = lib.find(&DocKey {
            workspace: entry.key,
            id: req_id.to_owned(),
        }) {
            return (
                page.document.slug.clone(),
                Some(page.document.title.clone()),
                page.document.round.unwrap_or(1),
            );
        }
    }
    (None, None, 1)
}

pub(super) fn extract_req_id(branch: &str, path: &Path) -> Option<String> {
    let parse = |seg: &str| -> Option<String> {
        let tail = seg
            .strip_prefix("task/")
            .or_else(|| seg.strip_prefix("feature/"))
            .or_else(|| seg.strip_prefix("feat/"))
            .or_else(|| seg.strip_prefix("fix/"))
            .or_else(|| seg.strip_prefix("hotfix/"))
            .unwrap_or(seg);
        let (id, _) = tail.split_once("__")?;
        if id.len() >= 4
            && id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        {
            Some(id.to_owned())
        } else {
            None
        }
    };
    if let Some(id) = parse(branch) {
        return Some(id);
    }
    for comp in path.components().rev().take(2) {
        if let Some(name) = comp.as_os_str().to_str()
            && let Some(id) = parse(name)
        {
            return Some(id);
        }
    }
    None
}

pub(super) fn has_h1_outside_fences(body: &str) -> bool {
    let mut in_fence = false;
    for line in body.lines() {
        let trimmed = line.trim_start();
        if trimmed.starts_with("```") || trimmed.starts_with("~~~") {
            in_fence = !in_fence;
            continue;
        }
        if !in_fence && trimmed.starts_with("# ") {
            return true;
        }
    }
    false
}

pub(super) fn ensure_single_h1(title: &str, body: &str) -> String {
    if has_h1_outside_fences(body) {
        if body.ends_with('\n') {
            body.to_owned()
        } else {
            format!("{body}\n")
        }
    } else {
        format!("# {}\n\n{}\n", title.trim(), body.trim_end())
    }
}

pub(super) fn next_requirement_id(library: &Library, layout: &Layout) -> String {
    let prefix = if layout.id_prefix.trim().is_empty() {
        "REQ"
    } else {
        layout.id_prefix.trim()
    };
    let day = today_compact_utc8();
    let head = format!("{prefix}-{day}-");
    let max_seq = library
        .pages
        .keys()
        .filter_map(|id| id.strip_prefix(&head))
        .filter_map(|tail| tail.parse::<u32>().ok())
        .max()
        .unwrap_or(0);
    format!("{head}{:03}", max_seq + 1)
}

/// 纯算术计算 UTC+8 的 `YYYYMMDD` 日期（零外部依赖）。
pub(super) fn today_compact_utc8() -> String {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs()) as i64
        + 8 * 3600;
    let z = secs.div_euclid(86_400) + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = y + i64::from(m <= 2);
    format!("{year:04}{m:02}{d:02}")
}

pub(super) fn truncate_utf8(text: &str, max_bytes: usize) -> (String, bool) {
    if text.len() <= max_bytes {
        return (text.to_owned(), false);
    }
    let mut end = max_bytes;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    (text[..end].to_owned(), true)
}

pub(super) fn build_snippet(body: &str, query: &str) -> String {
    let q_lower = query.to_lowercase();
    for line in body.lines() {
        let trimmed = line.trim();
        if !trimmed.is_empty() && trimmed.to_lowercase().contains(&q_lower) {
            return truncate_utf8(trimmed, 160).0;
        }
    }
    truncate_utf8(body.trim(), 160).0
}

