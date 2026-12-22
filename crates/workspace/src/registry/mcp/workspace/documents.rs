//! 工作区级 MCP 文档配置、检索、读取与写入工具。

#[derive(Default, Deserialize)]
struct DocConfigGetArgs {
    #[serde(default)]
    workspace: Option<String>,
}

use super::{
    MAX_DOC_READ_BYTES, WorkspaceMcpHandler,
    helpers::{
        build_snippet, ensure_single_h1, find_doc_page, format_name, format_save_error, kind_name,
        opt_str, parse_args, req_str, truncate_utf8,
    },
};
use crate::registry::mcp::audit::record_workspace_event;
use gitspace_application::documents::{create_document, create_file_document, save_document, save_raw};
use gitspace_domain::{
    documents::{
        Changes, DocKey, Draft, EXTRA_PREFIX, Kind, is_project_path, is_sensitive_doc_name,
        strip_project_prefix, valid_extension,
    },
    review::snapshot_allowed,
    trees::safe_relative,
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    path::{Path, PathBuf},
    time::Instant,
};
use uuid::Uuid;

impl WorkspaceMcpHandler<'_> {
    pub(super) fn tool_doc_config_get(&self, args: &Value) -> Result<Value, String> {
        let params: DocConfigGetArgs = parse_args(args)?;
        let (entry, _) = self.resolve_workspace(params.workspace.as_deref())?;
        let (vault, _) = self.open_vault_and_library(&entry)?;
        let layout = gitspace_application::documents::DocumentStore::layout(&vault).clone();
        let exts = layout.effective_script_extensions();
        Ok(json!({
            "workspace": entry.key.0.to_string(),
            "vault_root": vault.root().display().to_string(),
            "layout": layout,
            "effective_script_extensions": exts,
        }))
    }

    /// 按关键词、文档类别与所属需求检索文档库正文与标题。
    pub(super) fn tool_doc_search(&self, args: &Value) -> Result<Value, String> {
        let query = req_str(args, "query")?;
        let kind_filter = opt_str(args, "kind")
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let format_filter = opt_str(args, "format")
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let req_filter = opt_str(args, "req_id")
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let limit = args
            .get("limit")
            .and_then(Value::as_u64)
            .map(|n| n as usize)
            .unwrap_or(20)
            .clamp(1, 50);
        let (entry, _) = self.resolve_workspace(opt_str(args, "workspace"))?;
        let (_, library) = self.open_vault_and_library(&entry)?;
        let hits = library.search_raw(query);
        let mut results = Vec::new();
        for id in hits {
            let Some(page) = library.pages.get(&id) else {
                continue;
            };
            let kind_str = kind_name(page.document.kind);
            if let Some(want) = kind_filter
                && kind_str != want
            {
                continue;
            }
            let fmt_str = format_name(&page.document.format);
            if let Some(want_fmt) = format_filter
                && fmt_str != want_fmt
            {
                continue;
            }
            if let Some(want_req) = req_filter
                && page.document.key.id != want_req
                && page.document.owner_requirement.as_deref() != Some(want_req)
            {
                continue;
            }
            let snippet = build_snippet(page.body(), query);
            let ext = page
                .path
                .extension()
                .and_then(|s| s.to_str())
                .unwrap_or("md")
                .to_ascii_lowercase();
            results.push(json!({
                "id": page.document.key.id,
                "kind": kind_str,
                "format": fmt_str,
                "extension": ext,
                "owner_requirement": page.document.owner_requirement,
                "title": page.document.title,
                "path": page.path.display().to_string(),
                "readonly": page.document.kind == Kind::Project,
                "snippet": snippet,
            }));
            if results.len() >= limit {
                break;
            }
        }
        Ok(json!({
            "workspace": entry.key.0.to_string(),
            "query": query,
            "results": results,
            "total": results.len(),
        }))
    }

    pub(super) fn tool_doc_read(&self, args: &Value) -> Result<Value, String> {
        let target = req_str(args, "id_or_path")?;
        let (entry, _) = self.resolve_workspace(opt_str(args, "workspace"))?;
        let (vault, library) = self.open_vault_and_library(&entry)?;
        let page = find_doc_page(&library, entry.key, target)
            .ok_or_else(|| format!("未找到文档：{target}"))?;
        let body_bytes = page.body().as_bytes();
        if page.document.kind == Kind::Project || !page.document.format.is_markdown() {
            let check_path = strip_project_prefix(&page.path).unwrap_or(&page.path);
            if !snapshot_allowed(check_path, body_bytes, MAX_DOC_READ_BYTES) {
                return Err("目标文档包含受限敏感内容或超过大小上限，拒绝返回原文".into());
            }
        }
        let (body, truncated) = truncate_utf8(page.body(), MAX_DOC_READ_BYTES);
        let ext = page
            .path
            .extension()
            .and_then(|s| s.to_str())
            .unwrap_or("md")
            .to_ascii_lowercase();
        let map_links = |back: bool| -> Vec<Value> {
            library
                .links(&page.document.key, back)
                .into_iter()
                .filter_map(|lid| {
                    let tp = library.pages.get(&lid)?;
                    Some(json!({
                        "id": tp.document.key.id,
                        "title": tp.document.title,
                        "path": tp.path.display().to_string(),
                    }))
                })
                .collect()
        };
        Ok(json!({
            "workspace": entry.key.0.to_string(),
            "id": page.document.key.id,
            "kind": kind_name(page.document.kind),
            "format": format_name(&page.document.format),
            "extension": ext,
            "owner_requirement": page.document.owner_requirement,
            "title": page.document.title,
            "state": page.document.state,
            "path": page.path.display().to_string(),
            "disk_path": vault.disk_path(page).display().to_string(),
            "wiki_link": page.wiki(),
            "readonly": page.document.kind == Kind::Project,
            "links": map_links(false),
            "backlinks": map_links(true),
            "unresolved_links": library.unresolved_links(&page.document.key),
            "body": body,
            "truncated": truncated,
        }))
    }

    pub(super) fn tool_doc_upsert(&self, client: Uuid, args: &Value) -> Result<Value, String> {
        let started = Instant::now();
        let id = req_str(args, "id")?;
        let title = req_str(args, "title")?;
        let raw_body = req_str(args, "body")?;
        let kind_arg = opt_str(args, "kind")
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let ext_arg = opt_str(args, "extension")
            .map(|s| s.trim().trim_start_matches('.').to_ascii_lowercase())
            .filter(|s| !s.is_empty());
        let dir_arg = opt_str(args, "dir")
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let req_id_arg = opt_str(args, "req_id")
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let (entry, _) = self.resolve_workspace(opt_str(args, "workspace"))?;
        let res = (|| -> Result<Value, String> {
            if let Some(req_id) = req_id_arg {
                let ext = ext_arg.as_deref().unwrap_or("md");
                return self.upsert_requirement_doc_inner(
                    &entry,
                    req_id,
                    id,
                    raw_body,
                    ext,
                    None,
                    Some(title),
                    dir_arg,
                    false,
                );
            }
            if kind_arg == Some("project") || is_project_path(Path::new(id)) {
                return Err("项目文档为只读自动识别，禁止通过 MCP 创建或覆盖".into());
            }
            let (vault, library) = self.open_vault_and_library(&entry)?;
            let layout = gitspace_application::documents::DocumentStore::layout(&vault).clone();
            let ext = ext_arg.as_deref().unwrap_or("md");
            let is_script = !matches!(ext, "md" | "markdown");
            if is_script {
                if !valid_extension(ext)
                    || !layout.enable_script_docs
                    || !layout
                        .effective_script_extensions()
                        .iter()
                        .any(|e| e == ext)
                {
                    return Err(format!("扩展名 .{ext} 未在文档库脚本支持列表中启用"));
                }
                let base_dir = match dir_arg {
                    Some(d) if d.starts_with(&format!("{EXTRA_PREFIX}/")) => PathBuf::from(d),
                    Some(d) => {
                        if !safe_relative(d) || d.split('/').any(|s| s.starts_with('.')) {
                            return Err(format!("目标目录不合法：{d}"));
                        }
                        PathBuf::from(d)
                    }
                    None => PathBuf::from(&layout.knowledge),
                };
                let fname = if id.ends_with(&format!(".{ext}")) {
                    id.to_owned()
                } else {
                    format!("{id}.{ext}")
                };
                let rel_path = base_dir.join(fname);
                if is_sensitive_doc_name(&rel_path) {
                    return Err("敏感文件名禁止写入文档库".into());
                }
                if let Some(existing) = library
                    .pages
                    .values()
                    .find(|p| p.path == rel_path || p.document.key.id == id)
                    .cloned()
                {
                    let updated = save_raw(&vault, existing, raw_body.to_owned())
                        .map_err(format_save_error)?;
                    return Ok(json!({
                        "action": "updated",
                        "workspace": entry.key.0.to_string(),
                        "id": updated.document.key.id,
                        "kind": kind_name(updated.document.kind),
                        "format": format_name(&updated.document.format),
                        "extension": ext,
                        "title": updated.document.title,
                        "path": updated.path.display().to_string(),
                    }));
                }
                let created = create_file_document(&vault, rel_path, raw_body.to_owned())
                    .map_err(format_save_error)?;
                return Ok(json!({
                    "action": "created",
                    "workspace": entry.key.0.to_string(),
                    "id": created.document.key.id,
                    "kind": kind_name(created.document.kind),
                    "format": format_name(&created.document.format),
                    "extension": ext,
                    "title": created.document.title,
                    "path": created.path.display().to_string(),
                }));
            }
            let body = ensure_single_h1(title, raw_body);
            if let Some(existing) = library
                .find(&DocKey {
                    workspace: entry.key,
                    id: id.to_owned(),
                })
                .cloned()
            {
                if existing.document.kind == Kind::Project {
                    return Err("项目文档为只读自动识别，禁止通过 MCP 覆盖".into());
                }
                let updated = save_document(
                    &vault,
                    existing,
                    &Changes {
                        title: Some(title.to_owned()),
                        body: Some(body),
                    },
                )
                .map_err(format_save_error)?;
                return Ok(json!({
                    "action": "updated",
                    "workspace": entry.key.0.to_string(),
                    "id": updated.document.key.id,
                    "kind": kind_name(updated.document.kind),
                    "format": format_name(&updated.document.format),
                    "title": updated.document.title,
                    "path": updated.path.display().to_string(),
                }));
            }
            let kind = match kind_arg {
                None | Some("knowledge") => Kind::Knowledge,
                Some("requirement") => Kind::Requirement,
                Some(other) => return Err(format!("不支持的文档类型：{other}")),
            };
            let draft = Draft {
                id: id.to_owned(),
                kind,
                title: title.to_owned(),
                slug: None,
                tags: Vec::new(),
                body,
            };
            let created = create_document(&vault, &draft).map_err(format_save_error)?;
            Ok(json!({
                "action": "created",
                "workspace": entry.key.0.to_string(),
                "id": created.document.key.id,
                "kind": kind_name(created.document.kind),
                "format": format_name(&created.document.format),
                "title": created.document.title,
                "path": created.path.display().to_string(),
            }))
        })();
        let _ = record_workspace_event(
            self.db,
            entry.key,
            client,
            "doc_upsert",
            if res.is_ok() { "ok" } else { "error" },
            started.elapsed().as_millis(),
        );
        res
    }

}
