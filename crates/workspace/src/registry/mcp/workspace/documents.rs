//! 工作区级 MCP 文档配置、FTS5 加权检索、章节切片读取与 CAS 条件写入工具。

use super::{
    MAX_DOC_READ_BYTES, WorkspaceMcpHandler,
    helpers::{
        ensure_single_h1, find_doc_page, format_name, format_save_error, kind_name, opt_str,
        opt_str_vec, parse_args, req_str, truncate_utf8,
    },
};
use crate::registry::mcp::audit::record_workspace_event;
use gitspace_application::documents::{
    DocumentStore, SearchQuery, create_document, create_file_document, save_raw,
};
use gitspace_domain::{
    documents::{
        Changes, DocKey, Document, Draft, EXTRA_PREFIX, FrontmatterPatch, Kind, is_extra_path,
        is_project_path, is_sensitive_doc_name, normalize_heading_slug, normalize_tags,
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

#[derive(Default, Deserialize)]
struct DocConfigGetArgs {
    #[serde(default)]
    workspace: Option<String>,
}

impl WorkspaceMcpHandler<'_> {
    /// 返回生效文档布局、健康诊断汇总与本地 SQLite 索引状态。
    pub(super) fn tool_doc_config_get(&self, args: &Value) -> Result<Value, String> {
        let params: DocConfigGetArgs = parse_args(args)?;
        let (entry, _) = self.resolve_workspace(params.workspace.as_deref())?;
        let (vault, shelf) = self.open_vault_shelf(&entry)?;
        let layout = gitspace_application::documents::DocumentStore::layout(&vault).clone();
        let exts = layout.effective_script_extensions();
        let report = shelf.library.health_report();
        let stats = vault.index_stats();
        Ok(json!({
            "workspace": entry.key.0.to_string(),
            "vault_root": vault.root().display().to_string(),
            "layout": layout,
            "effective_script_extensions": exts,
            "health_summary": {
                "broken_links": report.broken_links.values().map(Vec::len).sum::<usize>(),
                "orphans": report.orphans.len(),
                "warnings": report.warnings.values().map(Vec::len).sum::<usize>(),
                "parse_issues": report.parse_issues.len(),
                "parse_issue_items": report
                    .parse_issues
                    .iter()
                    .take(20)
                    .map(|(p, e)| json!({ "path": p.display().to_string(), "error": e }))
                    .collect::<Vec<_>>(),
                "total": report.total_issues(),
            },
            "index_status": {
                "schema_version": stats.schema_version,
                "doc_count": stats.doc_count,
                "section_count": stats.section_count,
                "edge_count": stats.edge_count,
                "db_size_bytes": stats.bytes,
                "fallback": shelf.warning.is_some(),
                "warning": shelf.warning,
            },
        }))
    }

    /// 按 SQLite FTS5 BM25 加权检索文档或标题段落切片，附带来源域与写权限标注。
    pub(super) fn tool_doc_search(&self, args: &Value) -> Result<Value, String> {
        let query = req_str(args, "query")?;
        let origin_filter = opt_str(args, "origin")
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        let kind_filter = match opt_str(args, "kind")
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            Some("requirement") => Some(Kind::Requirement),
            Some("knowledge") => Some(Kind::Knowledge),
            Some("project") => Some(Kind::Project),
            Some(other) => return Err(format!("不支持的 kind 过滤值：{other}")),
            None => None,
        };
        let format_filter = opt_str(args, "format")
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        let tag_filter = opt_str(args, "tag")
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        let req_filter = opt_str(args, "req_id")
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        let writable_only = args
            .get("writable_only")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let mode = opt_str(args, "mode").unwrap_or("doc").trim();
        let section_mode = match mode {
            "doc" | "" => false,
            "section" => true,
            other => {
                return Err(format!(
                    "不支持的 mode 参数：{other}（仅支持 doc / section）"
                ));
            }
        };
        let limit = args
            .get("limit")
            .and_then(Value::as_u64)
            .map(|n| n as usize)
            .unwrap_or(20)
            .clamp(1, 50);
        let (entry, _) = self.resolve_workspace(opt_str(args, "workspace"))?;
        let (vault, shelf) = self.open_vault_shelf(&entry)?;
        let req = SearchQuery {
            text: query.to_owned(),
            origin: origin_filter,
            kind: kind_filter,
            format: format_filter,
            tag: tag_filter,
            req_id: req_filter,
            writable_only,
            section_mode,
            limit: (limit * 2).min(100),
        };
        let (hits, fallback) = vault
            .search_ranked(&shelf, &req)
            .map_err(|e| format!("文档检索失败 · {e}"))?;
        let mut results = Vec::with_capacity(limit.min(hits.len()));
        let mut filtered_count = 0usize;
        for hit in hits {
            if results.len() >= limit {
                break;
            }
            let Some(page) = shelf.library.pages.get(&hit.doc_id) else {
                continue;
            };
            if page.document.kind == Kind::Project
                || is_extra_path(&page.path)
                || !page.document.format.is_markdown()
            {
                let check_path = strip_project_prefix(&page.path).unwrap_or(&page.path);
                if !snapshot_allowed(check_path, page.raw.as_bytes(), 1024 * 1024) {
                    filtered_count += 1;
                    continue;
                }
            }
            let ext = page
                .path
                .extension()
                .and_then(|s| s.to_str())
                .unwrap_or("md")
                .to_ascii_lowercase();
            results.push(json!({
                "id": page.document.key.id,
                "kind": kind_name(page.document.kind),
                "origin": page.document.origin.key(),
                "format": format_name(&page.document.format),
                "extension": ext,
                "owner_requirement": page.document.owner_requirement,
                "title": page.document.title,
                "path": page.path.display().to_string(),
                "readonly": !page.document.write_policy.is_writable(),
                "write_policy": page.document.write_policy,
                "score": hit.score,
                "heading_path": hit.heading_path,
                "anchor": hit.anchor,
                "line": hit.line,
                "snippet": hit.snippet,
            }));
        }
        Ok(json!({
            "workspace": entry.key.0.to_string(),
            "query": query,
            "mode": if section_mode { "section" } else { "doc" },
            "fallback": fallback,
            "results": results,
            "total": results.len(),
            "filtered_count": filtered_count,
        }))
    }

    /// 读取单篇文档元数据、大纲、上下文反链，并支持按章节或行号区间精准切片返回。
    pub(super) fn tool_doc_read(&self, args: &Value) -> Result<Value, String> {
        let target = req_str(args, "id_or_path")?;
        let section_arg = opt_str(args, "section")
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let line_start = args
            .get("line_start")
            .and_then(Value::as_u64)
            .map(|n| n as usize);
        let line_end = args
            .get("line_end")
            .and_then(Value::as_u64)
            .map(|n| n as usize);
        let (entry, _) = self.resolve_workspace(opt_str(args, "workspace"))?;
        let (vault, library) = self.open_vault_and_library(&entry)?;
        let page = find_doc_page(&library, entry.key, target)
            .ok_or_else(|| format!("未找到文档：{target}"))?;
        if page.document.format.is_image() {
            let ext = page
                .path
                .extension()
                .and_then(|s| s.to_str())
                .unwrap_or("")
                .to_ascii_lowercase();
            return Ok(json!({
                "workspace": entry.key.0.to_string(),
                "id": page.document.key.id,
                "kind": kind_name(page.document.kind),
                "origin": page.document.origin.key(),
                "format": format_name(&page.document.format),
                "extension": ext,
                "owner_requirement": page.document.owner_requirement,
                "title": page.document.title,
                "version": page.version.0,
                "path": page.path.display().to_string(),
                "disk_path": vault.disk_path(page).display().to_string(),
                "wiki_link": page.wiki(),
                "readonly": true,
                "write_policy": page.document.write_policy,
                "note": "图片文件仅提供元信息与路径，不包含文本正文",
            }));
        }
        if page.document.kind == Kind::Project
            || is_extra_path(&page.path)
            || !page.document.format.is_markdown()
        {
            let check_path = strip_project_prefix(&page.path).unwrap_or(&page.path);
            // 先对包含 Frontmatter 的完整原文做敏感信息检查（与 `snapshot_allowed` 1 MiB 硬上限一致）。
            if !snapshot_allowed(check_path, page.raw.as_bytes(), 1024 * 1024) {
                return Err("目标文档包含受限敏感内容或超过大小上限，拒绝返回原文".into());
            }
        }
        let selected_text = if let Some(sec_want) = section_arg {
            let want_slug = normalize_heading_slug(sec_want);
            let want_l = sec_want.to_lowercase();
            let has_word_char = sec_want.chars().any(|c| c.is_alphanumeric() || c == '_');
            let found = page.document.sections.iter().find(|s| {
                let hp_l = s.heading_path.to_lowercase();
                hp_l == want_l
                    || hp_l.rsplit(" > ").next().is_some_and(|last| last == want_l)
                    || (has_word_char && s.anchor == want_slug)
            });
            let Some(chunk) = found else {
                return Err(format!("未找到指定章节：{sec_want}"));
            };
            chunk.text.clone()
        } else if line_start.is_some() || line_end.is_some() {
            let lines: Vec<&str> = page.raw.lines().collect();
            let start = line_start.unwrap_or(1).max(1);
            let end = line_end.unwrap_or(lines.len()).min(lines.len());
            if start > lines.len() || start > end {
                String::new()
            } else {
                lines[start - 1..end].join("\n")
            }
        } else {
            page.body().to_owned()
        };
        if page.document.format.is_image() {
            let ext = page
                .path
                .extension()
                .and_then(|s| s.to_str())
                .unwrap_or("")
                .to_ascii_lowercase();
            return Ok(json!({
                "workspace": entry.key.0.to_string(),
                "id": page.document.key.id,
                "kind": kind_name(page.document.kind),
                "origin": page.document.origin.key(),
                "format": format_name(&page.document.format),
                "extension": ext,
                "owner_requirement": page.document.owner_requirement,
                "title": page.document.title,
                "version": page.version.0,
                "path": page.path.display().to_string(),
                "disk_path": vault.disk_path(page).display().to_string(),
                "wiki_link": page.wiki(),
                "readonly": true,
                "write_policy": page.document.write_policy,
                "note": "图片文件仅提供元信息与路径，不包含文本正文",
            }));
        }
        if page.document.kind == Kind::Project
            || is_extra_path(&page.path)
            || !page.document.format.is_markdown()
        {
            let check_path = strip_project_prefix(&page.path).unwrap_or(&page.path);
            if !snapshot_allowed(check_path, selected_text.as_bytes(), 4 * 1024 * 1024) {
                return Err("切片内容包含受限敏感信息，拒绝返回".into());
            }
        }
        let (body, truncated) = truncate_utf8(&selected_text, MAX_DOC_READ_BYTES);
        let ext = page
            .path
            .extension()
            .and_then(|s| s.to_str())
            .unwrap_or("md")
            .to_ascii_lowercase();
        let outlinks: Vec<Value> = library
            .links(&page.document.key, false)
            .into_iter()
            .filter_map(|lid| {
                let tp = library.pages.get(&lid)?;
                Some(json!({
                    "id": tp.document.key.id,
                    "title": tp.document.title,
                    "path": tp.path.display().to_string(),
                }))
            })
            .collect();
        let backlinks: Vec<Value> = library
            .backlink_mentions(&page.document.key)
            .iter()
            .filter_map(|m| {
                let tp = library.pages.get(&m.from)?;
                Some(json!({
                    "id": tp.document.key.id,
                    "title": tp.document.title,
                    "path": tp.path.display().to_string(),
                    "line": m.line,
                    "anchor": m.anchor,
                    "context": m.context,
                }))
            })
            .collect();
        Ok(json!({
            "workspace": entry.key.0.to_string(),
            "id": page.document.key.id,
            "kind": kind_name(page.document.kind),
            "origin": page.document.origin.key(),
            "format": format_name(&page.document.format),
            "extension": ext,
            "owner_requirement": page.document.owner_requirement,
            "title": page.document.title,
            "tags": page.document.tags,
            "aliases": page.document.aliases,
            "state": page.document.state,
            "version": page.version.0,
            "path": page.path.display().to_string(),
            "disk_path": vault.disk_path(page).display().to_string(),
            "wiki_link": page.wiki(),
            "readonly": !page.document.write_policy.is_writable(),
            "write_policy": page.document.write_policy,
            "outline": page.document.outline,
            "health_warnings": page.document.health_warnings,
            "links": outlinks,
            "backlinks": backlinks,
            "unresolved_links": library.unresolved_links(&page.document.key),
            "body": body,
            "truncated": truncated,
        }))
    }

    /// 创建或条件更新文档：严格执行 `WritePolicy` 写边界、可选 `expected_version` CAS、
    /// 可选 `tags`/`aliases` 补丁，并广播携带变更相对路径的刷新信号。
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
        let expected_version = opt_str(args, "expected_version")
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let has_tags = args.get("tags").is_some_and(Value::is_array);
        let tags_arg = normalize_tags(opt_str_vec(args, "tags"));
        let has_aliases = args.get("aliases").is_some_and(Value::is_array);
        let aliases_arg: Vec<String> = opt_str_vec(args, "aliases")
            .into_iter()
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty())
            .collect();
        let (entry, _) = self.resolve_workspace(opt_str(args, "workspace"))?;
        let res = (|| -> Result<Value, String> {
            if let Some(req_id) = req_id_arg {
                let ext = ext_arg.as_deref().unwrap_or("md");
                let out = self.upsert_requirement_doc_inner(
                    &entry,
                    req_id,
                    id,
                    raw_body,
                    ext,
                    None,
                    Some(title),
                    dir_arg,
                    false,
                    expected_version,
                    has_tags.then_some(tags_arg.as_slice()),
                    has_aliases.then_some(aliases_arg.as_slice()),
                )?;
                if let Some(p) = out["path"].as_str() {
                    let _ = self.db.emit_refresh_signal_with_paths(
                        entry.key,
                        &["work", "documents"],
                        None,
                        Some("mcp:doc_upsert"),
                        &[p],
                    );
                }
                return Ok(out);
            }
            if kind_arg == Some("project") || is_project_path(Path::new(id)) {
                return Err("项目文档为只读自动识别，禁止通过 MCP 创建或覆盖".into());
            }
            let (vault, library) = self.open_vault_and_library(&entry)?;
            let layout = gitspace_application::documents::DocumentStore::layout(&vault).clone();
            let mut extra_cfg_exts: Option<Vec<String>> = None;
            if let Some(d) = dir_arg {
                let d_norm = d.trim_end_matches('/');
                if is_project_path(Path::new(d_norm))
                    || d_norm == gitspace_domain::documents::PROJECT_PREFIX
                {
                    return Err("目标目录为只读项目文档源，禁止通过 MCP 写入".into());
                }
                if d_norm == EXTRA_PREFIX {
                    return Err("必须指定具体的 @extra/<id> 目录".into());
                }
                if let Some(rest) = d_norm.strip_prefix(&format!("{EXTRA_PREFIX}/")) {
                    let extra_id = rest.split('/').next().unwrap_or("");
                    let Some(cfg) = layout.extra_dir(extra_id) else {
                        return Err(format!("未配置的额外挂载目录：{extra_id}"));
                    };
                    if !cfg.writable {
                        return Err("目标额外目录为只读配置，禁止通过 MCP 写入".into());
                    }
                    if rest
                        .split('/')
                        .skip(1)
                        .any(|s| s.is_empty() || s == "." || s == ".." || s.starts_with('.'))
                    {
                        return Err(format!("目标子目录不合法：{d}"));
                    }
                    extra_cfg_exts = Some(cfg.extensions.clone());
                } else if !safe_relative(d_norm) || d_norm.split('/').any(|s| s.starts_with('.')) {
                    return Err(format!("目标目录不合法：{d}"));
                }
            }
            let ext = ext_arg.as_deref().unwrap_or("md");
            let is_script = !matches!(ext, "md" | "markdown");
            if is_script {
                let allowed_in_extra = extra_cfg_exts
                    .as_ref()
                    .is_some_and(|list| list.iter().any(|e| e.eq_ignore_ascii_case(ext)));
                if !valid_extension(ext)
                    || (!allowed_in_extra
                        && (!layout.enable_script_docs
                            || !layout
                                .effective_script_extensions()
                                .iter()
                                .any(|e| e == ext)))
                {
                    return Err(format!("扩展名 .{ext} 未在文档库脚本支持列表中启用"));
                }
                let base_dir = match dir_arg {
                    Some(d) => PathBuf::from(d.trim_end_matches('/')),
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
                    .find(|p| {
                        if dir_arg.is_some() {
                            p.path == rel_path
                        } else {
                            p.path == rel_path
                                || (p.document.format.is_script() && p.document.key.id == id)
                        }
                    })
                    .cloned()
                {
                    if !existing.document.write_policy.is_writable() {
                        return Err(existing.document.write_policy.reason_text().into());
                    }
                    if let Some(want_ver) = expected_version
                        && existing.version.0 != want_ver
                    {
                        return Err("expected_version 与当前磁盘版本不一致，已拒绝覆盖".into());
                    }
                    let updated = save_raw(&vault, existing, raw_body.to_owned())
                        .map_err(format_save_error)?;
                    let path_str = updated.path.display().to_string();
                    let _ = self.db.emit_refresh_signal_with_paths(
                        entry.key,
                        &["documents"],
                        None,
                        Some("mcp:doc_upsert"),
                        &[path_str.as_str()],
                    );
                    return Ok(json!({
                        "action": "updated",
                        "workspace": entry.key.0.to_string(),
                        "id": updated.document.key.id,
                        "kind": kind_name(updated.document.kind),
                        "origin": updated.document.origin.key(),
                        "format": format_name(&updated.document.format),
                        "extension": ext,
                        "title": updated.document.title,
                        "version": updated.version.0,
                        "path": path_str,
                    }));
                }
                if expected_version.is_some() {
                    return Err("目标脚本不存在，传入 expected_version 时拒绝静默新建".into());
                }
                let created = create_file_document(&vault, rel_path, raw_body.to_owned())
                    .map_err(format_save_error)?;
                let path_str = created.path.display().to_string();
                let _ = self.db.emit_refresh_signal_with_paths(
                    entry.key,
                    &["documents"],
                    None,
                    Some("mcp:doc_upsert"),
                    &[path_str.as_str()],
                );
                return Ok(json!({
                    "action": "created",
                    "workspace": entry.key.0.to_string(),
                    "id": created.document.key.id,
                    "kind": kind_name(created.document.kind),
                    "origin": created.document.origin.key(),
                    "format": format_name(&created.document.format),
                    "extension": ext,
                    "title": created.document.title,
                    "version": created.version.0,
                    "path": path_str,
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
                if !existing.document.write_policy.is_writable() {
                    return Err(existing.document.write_policy.reason_text().into());
                }
                if let Some(d) = dir_arg {
                    let expected_dir = PathBuf::from(d.trim_end_matches('/'));
                    if existing.path.parent() != Some(expected_dir.as_path()) {
                        return Err(format!(
                            "文档 {id} 已位于 {}，与指定目录 {d} 不一致，已拒绝静默忽略 dir 参数",
                            existing.path.display()
                        ));
                    }
                }
                if let Some(want_ver) = expected_version
                    && existing.version.0 != want_ver
                {
                    return Err("expected_version 与当前磁盘版本不一致，已拒绝覆盖".into());
                }
                // 在内存中一次性合并正文、标题与 Frontmatter 补丁后单次原子落盘，避免两步提交半成功。
                let mut next_raw = match Document::edit_for(
                    &existing.path,
                    &existing.raw,
                    &layout,
                    &Changes {
                        title: Some(title.to_owned()),
                        body: Some(body.clone()),
                    },
                ) {
                    Ok(edited) => edited,
                    Err(_)
                        if !existing
                            .raw
                            .trim_start_matches('\u{feff}')
                            .lines()
                            .next()
                            .is_some_and(|l| l.trim_end_matches('\r') == "---") =>
                    {
                        let patch = FrontmatterPatch {
                            title: Some(title.to_owned()),
                            tags: has_tags.then_some(tags_arg.clone()),
                            aliases: has_aliases.then_some(aliases_arg.clone()),
                            ..FrontmatterPatch::default()
                        };
                        Document::patch_frontmatter(&body, &layout, &patch)?
                    }
                    Err(e) => return Err(e),
                };
                if has_tags || has_aliases {
                    let patch = FrontmatterPatch {
                        tags: has_tags.then_some(tags_arg),
                        aliases: has_aliases.then_some(aliases_arg),
                        ..FrontmatterPatch::default()
                    };
                    next_raw = Document::patch_frontmatter(&next_raw, &layout, &patch)?;
                }
                let updated = save_raw(&vault, existing, next_raw).map_err(format_save_error)?;
                let path_str = updated.path.display().to_string();
                let scopes: &[&str] = if updated.document.kind == Kind::Requirement {
                    &["work", "documents"]
                } else {
                    &["documents"]
                };
                let _ = self.db.emit_refresh_signal_with_paths(
                    entry.key,
                    scopes,
                    None,
                    Some("mcp:doc_upsert"),
                    &[path_str.as_str()],
                );
                return Ok(json!({
                    "action": "updated",
                    "workspace": entry.key.0.to_string(),
                    "id": updated.document.key.id,
                    "kind": kind_name(updated.document.kind),
                    "origin": updated.document.origin.key(),
                    "format": format_name(&updated.document.format),
                    "title": updated.document.title,
                    "tags": updated.document.tags,
                    "aliases": updated.document.aliases,
                    "version": updated.version.0,
                    "path": path_str,
                }));
            }
            if expected_version.is_some() {
                return Err("目标文档不存在，传入 expected_version 时拒绝静默新建".into());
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
                tags: if has_tags { tags_arg } else { Vec::new() },
                body,
            };
            let created = if let Some(d) = dir_arg {
                if kind == Kind::Requirement {
                    return Err("新建需求文档由工作区目录布局统一管理，不支持自定义 dir".into());
                }
                let d_norm = d.trim_end_matches('/');
                let (_, rendered) = draft.render_at(
                    entry.key,
                    &layout,
                    DocumentStore::year(&vault),
                    Some(DocumentStore::month(&vault)),
                )?;
                let raw_with_aliases = if has_aliases && !aliases_arg.is_empty() {
                    let patch = FrontmatterPatch {
                        aliases: Some(aliases_arg),
                        ..FrontmatterPatch::default()
                    };
                    Document::patch_frontmatter(&rendered, &layout, &patch)?
                } else {
                    rendered
                };
                let fname = if id.ends_with(".md") || id.ends_with(".markdown") {
                    id.to_owned()
                } else {
                    format!("{id}.{ext}")
                };
                let rel_path = PathBuf::from(d_norm).join(fname);
                create_file_document(&vault, rel_path, raw_with_aliases)
                    .map_err(format_save_error)?
            } else if has_aliases && !aliases_arg.is_empty() {
                let (rel_path, rendered) = draft.render_at(
                    entry.key,
                    &layout,
                    DocumentStore::year(&vault),
                    Some(DocumentStore::month(&vault)),
                )?;
                let patch = FrontmatterPatch {
                    aliases: Some(aliases_arg),
                    ..FrontmatterPatch::default()
                };
                let raw_with_aliases = Document::patch_frontmatter(&rendered, &layout, &patch)?;
                create_file_document(&vault, rel_path, raw_with_aliases)
                    .map_err(format_save_error)?
            } else {
                create_document(&vault, &draft).map_err(format_save_error)?
            };
            let path_str = created.path.display().to_string();
            let scopes: &[&str] = if created.document.kind == Kind::Requirement {
                &["work", "documents"]
            } else {
                &["documents"]
            };
            let _ = self.db.emit_refresh_signal_with_paths(
                entry.key,
                scopes,
                None,
                Some("mcp:doc_upsert"),
                &[path_str.as_str()],
            );
            Ok(json!({
                "action": "created",
                "workspace": entry.key.0.to_string(),
                "id": created.document.key.id,
                "kind": kind_name(created.document.kind),
                "origin": created.document.origin.key(),
                "format": format_name(&created.document.format),
                "title": created.document.title,
                "tags": created.document.tags,
                "aliases": created.document.aliases,
                "version": created.version.0,
                "path": path_str,
            }))
        })();
        let audit_err = record_workspace_event(
            self.db,
            entry.key,
            client,
            "doc_upsert",
            if res.is_ok() { "ok" } else { "error" },
            started.elapsed().as_millis(),
        )
        .err();
        if res.is_ok()
            && let Some(e) = audit_err
        {
            return Err(format!("审计日志写入失败：{e}"));
        }
        res
    }
}
