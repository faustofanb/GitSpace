//! 工作区级常驻 MCP 适配器与 stdio 服务端。
//! 复用既有 `LocalRegistry`、`LocalVault`、`LocalWorkspace`、`gitspace_git::trees` 与审计日志，
//! 不开放自动提交、推送、强推、合并或删分支。

use super::audit::record_workspace_event;
use crate::{
    LocalRegistry, LocalWorkspace, VaultStatus,
    registry::documents::LocalVault,
    repo_ops::{
        CommandOrigin, RepoCommand, apply_command_origins, assemble_repo_commands,
        normalize_repo_command_spec, run_repo_command_blocking, upsert_repo_command_policy,
    },
};
use gitspace_application::{
    Registry, WorkspaceRef,
    documents::{
        Library, Page, SaveError, create_document, create_file_document, save_document, save_raw,
        set_requirement_state, set_requirement_tags,
    },
    mcp::workspace::{WorkspaceHandler, WorkspaceSession},
    policy::{PolicyStore, Source},
    work::{Action as WorkAction, Proposal, TaskInput},
};
use gitspace_domain::{
    CheckoutIdentity, Head, WorkspaceKey,
    discovery::{Evidence, Layer, Override},
    documents::{
        Changes, DocFormat, DocKey, Draft, EXTRA_PREFIX, Kind, Layout, Workflow, is_extra_path,
        is_project_path, is_sensitive_doc_name, normalize_tags, parse_numeric_prefix,
        strip_project_prefix, valid_extension,
    },
    history::Side,
    policy::{Effective, Pack, Policy, branch_name},
    review::snapshot_allowed,
    trees::{SlugStyle, expand_template, resolve_slug, safe_relative, slug_policy, today_yyyymmdd},
};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    fs,
    io::{self, BufRead, BufReader, Read, Write},
    path::{Path, PathBuf},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use uuid::Uuid;

/// 单条输入 JSON-RPC 行上限（512 KiB）。
const MAX_INPUT_LINE: u64 = 512 * 1024;
/// 单条输出 JSON-RPC 帧上限（2 MiB）。
const MAX_OUTPUT_LINE: usize = 2 * 1024 * 1024;
/// 单篇文档返回正文上限（128 KiB）。
const MAX_DOC_READ_BYTES: usize = 128 * 1024;
/// `repo_status` 返回的最大变更条数。
const MAX_STATUS_CHANGES: usize = 200;
/// `ops_command_run` 返回的最大输出行数。
const MAX_OPS_OUTPUT_LINES: usize = 400;
/// `ops_command_run` 返回的最大输出字节数（64 KiB）。
const MAX_OPS_OUTPUT_BYTES: usize = 64 * 1024;
/// `ops_command_run` 默认超时秒数。
const DEFAULT_OPS_TIMEOUT_SECS: u64 = 180;

/// 基于 `LocalRegistry` 的工作区级工具分派实现。
struct WorkspaceMcpHandler<'a> {
    db: &'a LocalRegistry,
}

impl WorkspaceMcpHandler<'_> {
    fn resolve_workspace(
        &self,
        spec: Option<&str>,
    ) -> Result<(WorkspaceRef, Option<WorkspaceKey>), String> {
        let catalog = self
            .db
            .load()
            .map_err(|e| format!("读取工作区目录失败 · {e}"))?;
        if catalog.workspaces.is_empty() {
            return Err("当前尚未登记任何工作区，请先在 GitSpace 桌面端添加并登记工作区".into());
        }
        let active = catalog.active;
        let query = spec.map(str::trim).filter(|s| !s.is_empty());
        let Some(q) = query else {
            if let Some(key) = active
                && let Some(entry) = catalog.workspaces.iter().find(|w| w.key == key)
            {
                return Ok((entry.clone(), active));
            }
            if catalog.workspaces.len() == 1 {
                return Ok((catalog.workspaces[0].clone(), active));
            }
            return Err(
                "存在多个已登记工作区，请先调用 workspace_list 并传入 workspace 参数".into(),
            );
        };
        if let Ok(uuid) = Uuid::parse_str(q)
            && let Some(entry) = catalog.workspaces.iter().find(|w| w.key.0 == uuid)
        {
            return Ok((entry.clone(), active));
        }
        let q_path = Path::new(q);
        let q_canon = q_path.canonicalize().ok();
        if let Some(entry) = catalog.workspaces.iter().find(|w| {
            w.root.path == q_path
                || q_canon
                    .as_ref()
                    .is_some_and(|c| w.root.path.canonicalize().ok().as_ref() == Some(c))
        }) {
            return Ok((entry.clone(), active));
        }
        let exact: Vec<&WorkspaceRef> = catalog
            .workspaces
            .iter()
            .filter(|w| w.root.path.file_name().and_then(|s| s.to_str()) == Some(q))
            .collect();
        if exact.len() == 1 {
            return Ok((exact[0].clone(), active));
        }
        if exact.len() > 1 {
            return Err(format!(
                "工作区名 '{q}' 存在多个匹配，请改用 UUID 或完整路径"
            ));
        }
        let q_lower = q.to_lowercase();
        let ci: Vec<&WorkspaceRef> = catalog
            .workspaces
            .iter()
            .filter(|w| {
                w.root
                    .path
                    .file_name()
                    .and_then(|s| s.to_str())
                    .is_some_and(|n| n.to_lowercase() == q_lower)
            })
            .collect();
        if ci.len() == 1 {
            return Ok((ci[0].clone(), active));
        }
        if ci.len() > 1 {
            return Err(format!(
                "工作区名 '{q}' 存在多个匹配，请改用 UUID 或完整路径"
            ));
        }
        Err(format!("未找到已登记的工作区：{q}"))
    }

    fn load_effective_policy(
        &self,
        entry: &WorkspaceRef,
        repo_rel: &str,
    ) -> Result<(Policy, Effective), String> {
        let policy = match PolicyStore::inputs(self.db, entry.key, Source::Active) {
            Ok(inputs) if inputs.version.is_some() => inputs.active,
            _ => match self.db.read_policy_draft_text(entry.key) {
                Ok(raw) => LocalRegistry::parse_policy(&raw)
                    .map_err(|e| format!("解析策略草稿失败 · {e}"))?,
                Err(_) => Policy::default(),
            },
        };
        let effective = policy.resolve(repo_rel, &Evidence::default(), None, &[])?;
        Ok((policy, effective))
    }

    fn open_vault_and_library(
        &self,
        entry: &WorkspaceRef,
    ) -> Result<(LocalVault, Library), String> {
        let vault = match self
            .db
            .scoped(entry.clone())
            .inspect_vault(entry)
            .map_err(|e| format!("检查文档库失败 · {e}"))?
        {
            VaultStatus::Ready(v) => v,
            VaultStatus::Proposed(plan) => {
                return Err(format!(
                    "工作区文档库尚未初始化（建议路径：{}），请先在 GitSpace 桌面端确认文档根",
                    plan.path().display()
                ));
            }
        };
        let sources = vault
            .collect(None, None)
            .map_err(|e| format!("扫描文档库失败 · {e}"))?;
        let library = Library::assemble(entry.key, &sources);
        Ok((vault, library))
    }

    fn read_profile(
        &self,
        entry: &WorkspaceRef,
    ) -> Result<gitspace_application::Registration, String> {
        self.db
            .read(entry)
            .map_err(|e| format!("读取工作区登记信息失败 · {e}"))
    }

    fn tool_workspace_list(&self) -> Result<Value, String> {
        let catalog = self
            .db
            .load()
            .map_err(|e| format!("读取工作区目录失败 · {e}"))?;
        let active = catalog.active;
        let mut items = Vec::with_capacity(catalog.workspaces.len());
        for entry in &catalog.workspaces {
            let scoped = self.db.scoped(entry.clone());
            let repo_count = scoped
                .read(entry)
                .map(|p| p.repositories.len())
                .unwrap_or(0);
            let vault_ready = matches!(scoped.inspect_vault(entry), Ok(VaultStatus::Ready(_)));
            let name = entry
                .root
                .path
                .file_name()
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or_else(|| entry.root.path.display().to_string());
            items.push(json!({
                "id": entry.key.0.to_string(),
                "name": name,
                "root_path": entry.root.path.display().to_string(),
                "active": active == Some(entry.key),
                "repo_count": repo_count,
                "vault_ready": vault_ready,
            }));
        }
        Ok(json!({ "workspaces": items, "total": items.len() }))
    }

    fn tool_workspace_overview(&self, args: &Value) -> Result<Value, String> {
        let (entry, active) = self.resolve_workspace(opt_str(args, "workspace"))?;
        let profile = self.read_profile(&entry)?;
        let ws_name = entry
            .root
            .path
            .file_name()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_else(|| entry.root.path.display().to_string());
        let repos: Vec<Value> = profile
            .repositories
            .iter()
            .map(|co| {
                let rel = co.relative_path.display().to_string();
                let abs = entry.root.path.join(&co.relative_path);
                let display = if rel.is_empty() || rel == "." {
                    ws_name.clone()
                } else {
                    rel.clone()
                };
                json!({
                    "repo": rel,
                    "display_name": display,
                    "path": abs.display().to_string(),
                })
            })
            .collect();
        let (vault_ready, vault_root, req_counts, doc_counts) =
            match self.db.scoped(entry.clone()).inspect_vault(&entry) {
                Ok(VaultStatus::Ready(vault)) => {
                    let mut req_states: BTreeMap<String, usize> = BTreeMap::new();
                    let mut kinds: BTreeMap<&'static str, usize> = BTreeMap::new();
                    if let Ok(sources) = vault.collect(None, None) {
                        let lib = Library::assemble(entry.key, &sources);
                        for page in lib.pages.values() {
                            match page.document.kind {
                                Kind::Requirement => {
                                    *kinds.entry("requirement").or_default() += 1;
                                    let st =
                                        page.document.state.clone().unwrap_or_else(|| "new".into());
                                    *req_states.entry(st).or_default() += 1;
                                }
                                Kind::Knowledge => *kinds.entry("knowledge").or_default() += 1,
                                Kind::Project => *kinds.entry("project").or_default() += 1,
                            }
                        }
                    }
                    (
                        true,
                        Some(vault.root().display().to_string()),
                        json!(req_states),
                        json!(kinds),
                    )
                }
                _ => (false, None, json!({}), json!({})),
            };
        Ok(json!({
            "id": entry.key.0.to_string(),
            "name": ws_name,
            "root_path": entry.root.path.display().to_string(),
            "active": active == Some(entry.key),
            "repos": repos,
            "vault_ready": vault_ready,
            "vault_root": vault_root,
            "requirement_states": req_counts,
            "document_counts": doc_counts,
        }))
    }

    fn tool_requirement_list(&self, args: &Value) -> Result<Value, String> {
        let (entry, _) = self.resolve_workspace(opt_str(args, "workspace"))?;
        let (_, library) = self.open_vault_and_library(&entry)?;
        let state_filter = opt_str(args, "state")
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let tag_filter = opt_str(args, "tag")
            .map(|s| s.trim().trim_start_matches('#').to_lowercase())
            .filter(|s| !s.is_empty());
        let query = opt_str(args, "query")
            .map(|s| s.trim().to_lowercase())
            .filter(|s| !s.is_empty());
        let mut available_tags_map: BTreeMap<String, (String, usize)> = BTreeMap::new();
        let mut items = Vec::new();
        for page in library.pages.values() {
            let doc = &page.document;
            if doc.kind != Kind::Requirement {
                continue;
            }
            for tag in &doc.tags {
                let folded = tag.to_lowercase();
                available_tags_map
                    .entry(folded)
                    .and_modify(|(_, c)| *c += 1)
                    .or_insert_with(|| (tag.clone(), 1));
            }
            let st = doc.state.as_deref().unwrap_or("new");
            if let Some(want) = state_filter
                && st != want
            {
                continue;
            }
            if let Some(ref want_tag) = tag_filter
                && !doc.tags.iter().any(|t| t.to_lowercase() == *want_tag)
            {
                continue;
            }
            if let Some(ref q) = query
                && !doc.key.id.to_lowercase().contains(q)
                && !doc.title.to_lowercase().contains(q)
                && !doc.tags.iter().any(|t| t.to_lowercase().contains(q))
            {
                continue;
            }
            items.push(json!({
                "id": doc.key.id,
                "title": doc.title,
                "slug": doc.slug,
                "tags": doc.tags,
                "state": st,
                "round": doc.round.unwrap_or(1),
                "managed": doc.project.is_some(),
                "path": page.path.display().to_string(),
            }));
        }
        items.sort_by(|a, b| {
            let ai = a["id"].as_str().unwrap_or("");
            let bi = b["id"].as_str().unwrap_or("");
            bi.cmp(ai)
        });
        let available_tags: BTreeMap<String, usize> =
            available_tags_map.into_values().collect();
        Ok(json!({
            "workspace": entry.key.0.to_string(),
            "requirements": items,
            "available_tags": available_tags,
            "total": items.len(),
        }))
    }

    fn tool_requirement_get(&self, args: &Value) -> Result<Value, String> {
        let id = req_str(args, "id")?;
        let (entry, _) = self.resolve_workspace(opt_str(args, "workspace"))?;
        let (vault, library) = self.open_vault_and_library(&entry)?;
        let layout = gitspace_application::documents::DocumentStore::layout(&vault).clone();
        let page = library
            .find(&DocKey {
                workspace: entry.key,
                id: id.to_owned(),
            })
            .filter(|p| p.document.kind == Kind::Requirement)
            .ok_or_else(|| format!("未找到需求：{id}"))?;
        let linked_wts = self.find_req_worktrees(&entry, id);
        let body = truncate_utf8(page.body(), MAX_DOC_READ_BYTES);
        let req_dir = page.path.parent().map(|p| p.display().to_string());
        let next_seq = library.next_session_seq(id, &layout);
        let docs: Vec<Value> = library
            .requirement_docs(id)
            .into_iter()
            .map(|p| session_doc_json(&vault, &p, id))
            .collect();
        let my_tags: std::collections::BTreeSet<String> = page
            .document
            .tags
            .iter()
            .map(|t| t.to_lowercase())
            .collect();
        let mut related: Vec<(usize, Value)> = Vec::new();
        if !my_tags.is_empty() {
            for other in library.pages.values() {
                let od = &other.document;
                if od.kind != Kind::Requirement || od.key.id == page.document.key.id {
                    continue;
                }
                let shared: Vec<String> = od
                    .tags
                    .iter()
                    .filter(|t| my_tags.contains(&t.to_lowercase()))
                    .cloned()
                    .collect();
                if !shared.is_empty() {
                    related.push((
                        shared.len(),
                        json!({
                            "id": od.key.id,
                            "title": od.title,
                            "state": od.state.as_deref().unwrap_or("new"),
                            "shared_tags": shared,
                        }),
                    ));
                }
            }
            related.sort_by(|a, b| {
                b.0.cmp(&a.0).then_with(|| {
                    let ai = a.1["id"].as_str().unwrap_or("");
                    let bi = b.1["id"].as_str().unwrap_or("");
                    bi.cmp(ai)
                })
            });
            related.truncate(5);
        }
        let related_by_tags: Vec<Value> = related.into_iter().map(|(_, v)| v).collect();
        Ok(json!({
            "workspace": entry.key.0.to_string(),
            "id": page.document.key.id,
            "title": page.document.title,
            "slug": page.document.slug,
            "tags": page.document.tags,
            "related_by_tags": related_by_tags,
            "state": page.document.state.as_deref().unwrap_or("new"),
            "round": page.document.round.unwrap_or(1),
            "managed": page.document.project.is_some(),
            "path": page.path.display().to_string(),
            "disk_path": vault.disk_path(page).display().to_string(),
            "req_dir": req_dir,
            "next_seq": next_seq,
            "next_prefix": layout.session_docs.format_prefix(next_seq),
            "documents": docs,
            "worktrees": linked_wts,
            "body": body.0,
            "truncated": body.1,
        }))
    }

    fn tool_requirement_create(&self, client: Uuid, args: &Value) -> Result<Value, String> {
        let started = Instant::now();
        let title = req_str(args, "title")?;
        let raw_body = req_str(args, "body")?;
        let want_state = opt_str(args, "state")
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("new");
        if !matches!(want_state, "new" | "active" | "review" | "done") {
            return Err(format!("不支持的需求状态：{want_state}"));
        }
        let (entry, _) = self.resolve_workspace(opt_str(args, "workspace"))?;
        let res = (|| -> Result<Value, String> {
            let (vault, library) = self.open_vault_and_library(&entry)?;
            let layout = gitspace_application::documents::DocumentStore::layout(&vault).clone();
            let (_, effective) = self.load_effective_policy(&entry, ".")?;
            let (style, max_chars) = slug_policy(&effective)?;
            let explicit_slug = opt_str(args, "slug")
                .map(str::trim)
                .filter(|s| !s.is_empty());
            let draft_slug = if style != SlugStyle::DocSlug || explicit_slug.is_some() {
                Some(resolve_slug(
                    explicit_slug,
                    None,
                    Some(title),
                    style,
                    max_chars,
                )?)
            } else {
                None
            };
            let id = match opt_str(args, "id").map(str::trim).filter(|s| !s.is_empty()) {
                Some(custom) => custom.to_owned(),
                None => next_requirement_id(&library, &layout),
            };
            let tags = normalize_tags(
                args.get("tags")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str)
                    .map(str::to_owned),
            );
            let body = ensure_single_h1(title, raw_body);
            let draft = Draft {
                id: id.clone(),
                kind: Kind::Requirement,
                title: title.to_owned(),
                slug: draft_slug,
                tags,
                body,
            };
            let created = create_document(&vault, &draft).map_err(format_save_error)?;
            let final_page = if want_state != "new" {
                set_requirement_state(&vault, created, want_state).map_err(format_save_error)?
            } else {
                created
            };
            let mut created_docs = Vec::new();
            let mut next_seq = layout.session_docs.start_index;
            if layout.session_docs.enabled
                && let Some(req_dir) = final_page.path.parent()
            {
                for slot in &layout.session_docs.slots {
                    if !slot.auto_create {
                        continue;
                    }
                    let seq = slot.seq.unwrap_or(next_seq);
                    let ext = slot
                        .extension
                        .trim()
                        .trim_start_matches('.')
                        .to_ascii_lowercase();
                    if let Ok(filename) = layout.session_docs.format_filename(seq, &slot.name, &ext)
                    {
                        let rel = req_dir.join(&filename);
                        let content = if ext == "md" || ext == "markdown" {
                            ensure_single_h1(&slot.name, &slot.template)
                        } else {
                            slot.template.clone()
                        };
                        if let Ok(sub) = create_file_document(&vault, rel, content) {
                            created_docs.push(session_doc_json(
                                &vault,
                                &sub,
                                &final_page.document.key.id,
                            ));
                            next_seq = next_seq.max(seq.saturating_add(1));
                        }
                    }
                }
            }
            Ok(json!({
                "workspace": entry.key.0.to_string(),
                "id": final_page.document.key.id,
                "title": final_page.document.title,
                "slug": final_page.document.slug,
                "tags": final_page.document.tags,
                "state": final_page.document.state.as_deref().unwrap_or(want_state),
                "path": final_page.path.display().to_string(),
                "disk_path": vault.disk_path(&final_page).display().to_string(),
                "req_dir": final_page.path.parent().map(|p| p.display().to_string()),
                "next_seq": next_seq,
                "created_docs": created_docs,
            }))
        })();
        let _ = record_workspace_event(
            self.db,
            entry.key,
            client,
            "requirement_create",
            if res.is_ok() { "ok" } else { "error" },
            started.elapsed().as_millis(),
        );
        res
    }

    fn tool_requirement_set_state(&self, client: Uuid, args: &Value) -> Result<Value, String> {
        let started = Instant::now();
        let id = req_str(args, "id")?;
        let next_state = req_str(args, "state")?;
        let (entry, _) = self.resolve_workspace(opt_str(args, "workspace"))?;
        let res = (|| -> Result<Value, String> {
            let (vault, library) = self.open_vault_and_library(&entry)?;
            let page = library
                .find(&DocKey {
                    workspace: entry.key,
                    id: id.to_owned(),
                })
                .filter(|p| p.document.kind == Kind::Requirement)
                .cloned()
                .ok_or_else(|| format!("未找到需求：{id}"))?;
            let prev = page.document.state.clone().unwrap_or_else(|| "new".into());
            let updated =
                set_requirement_state(&vault, page, next_state).map_err(format_save_error)?;
            Ok(json!({
                "workspace": entry.key.0.to_string(),
                "id": updated.document.key.id,
                "previous_state": prev,
                "state": updated.document.state.as_deref().unwrap_or(next_state),
                "path": updated.path.display().to_string(),
            }))
        })();
        let _ = record_workspace_event(
            self.db,
            entry.key,
            client,
            "requirement_set_state",
            if res.is_ok() { "ok" } else { "error" },
            started.elapsed().as_millis(),
        );
        res
    }

    fn tool_requirement_set_tags(&self, client: Uuid, args: &Value) -> Result<Value, String> {
        let started = Instant::now();
        let id = req_str(args, "id")?;
        let raw_tags = args
            .get("tags")
            .and_then(Value::as_array)
            .ok_or_else(|| "参数 tags 必须是字符串数组（传空数组可清空全部标签）".to_owned())?;
        let tags = normalize_tags(
            raw_tags
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_owned),
        );
        let (entry, _) = self.resolve_workspace(opt_str(args, "workspace"))?;
        let res = (|| -> Result<Value, String> {
            let (vault, library) = self.open_vault_and_library(&entry)?;
            let page = library
                .find(&DocKey {
                    workspace: entry.key,
                    id: id.to_owned(),
                })
                .filter(|p| p.document.kind == Kind::Requirement)
                .cloned()
                .ok_or_else(|| format!("未找到需求：{id}"))?;
            let prev = page.document.tags.clone();
            let updated = set_requirement_tags(&vault, page, &tags).map_err(format_save_error)?;
            Ok(json!({
                "workspace": entry.key.0.to_string(),
                "id": updated.document.key.id,
                "previous_tags": prev,
                "tags": updated.document.tags,
                "path": updated.path.display().to_string(),
            }))
        })();
        let _ = record_workspace_event(
            self.db,
            entry.key,
            client,
            "requirement_set_tags",
            if res.is_ok() { "ok" } else { "error" },
            started.elapsed().as_millis(),
        );
        res
    }

    fn tool_doc_config_get(&self, args: &Value) -> Result<Value, String> {
        let (entry, _) = self.resolve_workspace(opt_str(args, "workspace"))?;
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

    /// 为已有未立项需求提交跨仓研发立项草案（仅写入 `work-drafts.json`，不自动签发审批回执）。
    fn tool_requirement_plan_draft(&self, client: Uuid, args: &Value) -> Result<Value, String> {
        let started = Instant::now();
        let req_id = req_str(args, "req_id")?;
        let raw_repos: Vec<String> = args
            .get("repos")
            .and_then(Value::as_array)
            .ok_or_else(|| "参数 repos 必须是字符串数组".to_owned())?
            .iter()
            .filter_map(Value::as_str)
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty())
            .collect();
        let workflow = match opt_str(args, "workflow")
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("development")
        {
            "development" => Workflow::Development,
            "investigation" => Workflow::Investigation,
            other => {
                return Err(format!(
                    "不支持的 workflow：{other}（仅允许 development / investigation）"
                ));
            }
        };
        let (entry, _) = self.resolve_workspace(opt_str(args, "workspace"))?;
        let res = (|| -> Result<Value, String> {
            let (vault, library) = self.open_vault_and_library(&entry)?;
            let profile = self.read_profile(&entry)?;
            let page = library
                .pages
                .get(req_id)
                .ok_or_else(|| format!("未找到需求：{req_id}"))?;
            let mut draft = Proposal::from_page(page).map_err(|e| e.to_string())?;
            if draft.action != WorkAction::Adopt {
                return Err(format!("需求 {req_id} 已立项或不可提交立项草案"));
            }
            draft.workflow = workflow;
            draft.tasks.clear();
            let mut repos_out = Vec::with_capacity(raw_repos.len());
            for raw in &raw_repos {
                let (repo_query, desc) = if let Some((l, r)) = raw.split_once(':') {
                    (l.trim(), r.trim())
                } else if let Some((l, r)) = raw.split_once('：') {
                    (l.trim(), r.trim())
                } else {
                    (raw.trim(), "")
                };
                if repo_query.is_empty() {
                    return Err(format!("无效的分工条目：{raw}"));
                }
                let co = pick_repo(&profile.repositories, Some(repo_query))?;
                let repo_rel = co.relative_path.display().to_string();
                if draft.tasks.contains_key(&repo_rel) {
                    return Err(format!("分工仓重复：{repo_rel}"));
                }
                let mut task =
                    TaskInput::for_checkout(co).map_err(|e| format!("构造仓库身份失败 · {e}"))?;
                task.item = if desc.is_empty() {
                    format!("{} · {repo_rel} 实现", page.document.title)
                } else {
                    desc.to_owned()
                };
                repos_out.push(json!({
                    "repo": repo_rel,
                    "item": task.item,
                }));
                draft.tasks.insert(repo_rel, task);
            }
            if workflow == Workflow::Development && draft.tasks.is_empty() {
                return Err("研发立项草案至少需指定一个已登记仓库".into());
            }
            let mut book = vault
                .notebook()
                .map_err(|e| format!("读取立项草稿本失败 · {e}"))?;
            let existing_token = book
                .drafts
                .values()
                .find(|d| d.action == WorkAction::Adopt && d.id == req_id)
                .map(|d| d.token);
            let action_label = if let Some(tok) = existing_token {
                draft.token = tok;
                "updated"
            } else {
                "created"
            };
            let draft_token = draft.token;
            book.drafts.insert(draft_token, draft);
            vault
                .save_notebook(book)
                .map_err(|e| format!("保存立项草案失败 · {e}"))?;
            Ok(json!({
                "workspace": entry.key.0.to_string(),
                "req_id": req_id,
                "draft_token": draft_token.to_string(),
                "action": action_label,
                "workflow": match workflow {
                    Workflow::Development => "development",
                    Workflow::Investigation => "investigation",
                },
                "repos": repos_out,
                "status": "draft_pending_human_confirmation",
                "next_step": "请在 GitSpace 桌面端「需求」页核对「审核立项草案」并点击确认立项，随后即可进入受管任务树流程。",
            }))
        })();
        let _ = record_workspace_event(
            self.db,
            entry.key,
            client,
            "requirement_plan_draft",
            if res.is_ok() { "ok" } else { "error" },
            started.elapsed().as_millis(),
        );
        res
    }

    fn tool_requirement_doc_list(&self, args: &Value) -> Result<Value, String> {
        let req_id = req_str(args, "req_id")?;
        let (entry, _) = self.resolve_workspace(opt_str(args, "workspace"))?;
        let (vault, library) = self.open_vault_and_library(&entry)?;
        let layout = gitspace_application::documents::DocumentStore::layout(&vault).clone();
        let req_page = library
            .find(&DocKey {
                workspace: entry.key,
                id: req_id.to_owned(),
            })
            .filter(|p| p.document.kind == Kind::Requirement)
            .ok_or_else(|| format!("未找到需求：{req_id}"))?;
        let req_dir = req_page
            .path
            .parent()
            .ok_or_else(|| format!("需求 {req_id} 缺少独立目录"))?;
        let next_seq = library.next_session_seq(req_id, &layout);
        let docs: Vec<Value> = library
            .requirement_docs(req_id)
            .into_iter()
            .map(|p| session_doc_json(&vault, &p, req_id))
            .collect();
        Ok(json!({
            "workspace": entry.key.0.to_string(),
            "req_id": req_id,
            "req_title": req_page.document.title,
            "req_dir": req_dir.display().to_string(),
            "disk_dir": vault.root().join(req_dir).display().to_string(),
            "next_seq": next_seq,
            "next_prefix": layout.session_docs.format_prefix(next_seq),
            "session_docs": layout.session_docs,
            "documents": docs,
            "total": docs.len(),
        }))
    }

    fn tool_requirement_doc_upsert(&self, client: Uuid, args: &Value) -> Result<Value, String> {
        let started = Instant::now();
        let req_id = req_str(args, "req_id")?;
        let name = req_str(args, "name")?;
        let content = req_str(args, "content")?;
        let ext_raw = opt_str(args, "extension")
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("md");
        let ext = ext_raw.trim_start_matches('.').to_ascii_lowercase();
        let explicit_seq = args.get("seq").and_then(Value::as_u64).map(|n| n as u16);
        let title_arg = opt_str(args, "title")
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let subdir = opt_str(args, "subdir")
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let link_from_primary = args
            .get("link_from_primary")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let (entry, _) = self.resolve_workspace(opt_str(args, "workspace"))?;
        let res = self.upsert_requirement_doc_inner(
            &entry,
            req_id,
            name,
            content,
            &ext,
            explicit_seq,
            title_arg,
            subdir,
            link_from_primary,
        );
        let _ = record_workspace_event(
            self.db,
            entry.key,
            client,
            "requirement_doc_upsert",
            if res.is_ok() { "ok" } else { "error" },
            started.elapsed().as_millis(),
        );
        res
    }

    #[allow(clippy::too_many_arguments)]
    fn upsert_requirement_doc_inner(
        &self,
        entry: &WorkspaceRef,
        req_id: &str,
        name: &str,
        content: &str,
        ext: &str,
        explicit_seq: Option<u16>,
        title_arg: Option<&str>,
        subdir: Option<&str>,
        link_from_primary: bool,
    ) -> Result<Value, String> {
        let (vault, library) = self.open_vault_and_library(entry)?;
        let layout = gitspace_application::documents::DocumentStore::layout(&vault).clone();
        if !valid_extension(ext) {
            return Err(format!("不支持的文件扩展名：{ext}"));
        }
        let is_md = matches!(ext, "md" | "markdown");
        if !is_md
            && (!layout.enable_script_docs
                || !layout
                    .effective_script_extensions()
                    .iter()
                    .any(|e| e == ext))
        {
            return Err(format!(
                "扩展名 .{ext} 未在文档库脚本支持列表中启用（可用 doc_config_get 查看）"
            ));
        }
        let req_page = library
            .find(&DocKey {
                workspace: entry.key,
                id: req_id.to_owned(),
            })
            .filter(|p| p.document.kind == Kind::Requirement)
            .cloned()
            .ok_or_else(|| format!("未找到需求：{req_id}"))?;
        let req_dir = req_page
            .path
            .parent()
            .ok_or_else(|| format!("需求 {req_id} 缺少独立目录"))?
            .to_path_buf();
        let mut target_dir = req_dir.clone();
        if let Some(sub) = subdir {
            if !safe_relative(sub) || sub.split('/').any(|s| s.starts_with('.')) {
                return Err(format!("子目录路径不合法：{sub}"));
            }
            target_dir = target_dir.join(sub);
        }
        let existing_docs = library.requirement_docs(req_id);
        let name_clean = name
            .trim()
            .strip_suffix(&format!(".{ext}"))
            .unwrap_or(name.trim());
        let name_no_prefix = strip_leading_seq(name_clean);
        let matched = existing_docs.iter().find(|p| {
            if p.document.key.id == req_id && p.document.kind == Kind::Requirement {
                return false;
            }
            if p.path.parent() != Some(target_dir.as_path()) {
                return false;
            }
            let Some(fname) = p.path.file_name().and_then(|s| s.to_str()) else {
                return false;
            };
            let f_ext = p
                .path
                .extension()
                .and_then(|s| s.to_str())
                .unwrap_or("")
                .to_ascii_lowercase();
            if f_ext != ext {
                return false;
            }
            let f_stem = p.path.file_stem().and_then(|s| s.to_str()).unwrap_or("");
            fname == name.trim()
                || f_stem == name_clean
                || (explicit_seq.is_none() && strip_leading_seq(f_stem) == name_no_prefix)
                || (explicit_seq.is_some()
                    && parse_numeric_prefix(fname).map(|n| n as u16) == explicit_seq
                    && strip_leading_seq(f_stem) == name_no_prefix)
        });
        let final_body = if is_md {
            if content.trim_start().starts_with("---\n")
                || content.trim_start().starts_with("---\r\n")
            {
                if content.ends_with('\n') {
                    content.to_owned()
                } else {
                    format!("{content}\n")
                }
            } else {
                let heading = title_arg.unwrap_or(name_no_prefix);
                ensure_single_h1(heading, content)
            }
        } else {
            content.to_owned()
        };
        let (action, saved_page) = if let Some(existing) = matched {
            let updated =
                save_raw(&vault, existing.clone(), final_body).map_err(format_save_error)?;
            ("updated", updated)
        } else {
            let seq = explicit_seq.unwrap_or_else(|| library.next_session_seq(req_id, &layout));
            let filename = layout.session_docs.format_filename(seq, name, ext)?;
            let rel_path = target_dir.join(&filename);
            if is_sensitive_doc_name(&rel_path) {
                return Err("敏感文件名禁止写入需求目录".into());
            }
            let created =
                create_file_document(&vault, rel_path, final_body).map_err(format_save_error)?;
            ("created", created)
        };
        let mut linked = false;
        if link_from_primary && req_page.document.state.as_deref() != Some("done") {
            let wiki = saved_page.wiki();
            let target_rel = saved_page.path.display().to_string();
            let already = req_page.raw.contains(&target_rel)
                || req_page
                    .path
                    .with_extension("")
                    .to_str()
                    .is_some_and(|no_ext| req_page.raw.contains(no_ext));
            if !already {
                let mut next_raw = req_page.raw.to_string();
                if !next_raw.ends_with('\n') {
                    next_raw.push('\n');
                }
                next_raw.push_str(&format!("\n- {wiki}\n"));
                if save_raw(&vault, req_page, next_raw).is_ok() {
                    linked = true;
                }
            }
        }
        let next_seq = {
            let sources = vault
                .collect(None, None)
                .map_err(|e| format!("回读文档库失败 · {e}"))?;
            Library::assemble(entry.key, &sources).next_session_seq(req_id, &layout)
        };
        Ok(json!({
            "action": action,
            "workspace": entry.key.0.to_string(),
            "req_id": req_id,
            "id": saved_page.document.key.id,
            "title": saved_page.document.title,
            "extension": ext,
            "format": format_name(&saved_page.document.format),
            "path": saved_page.path.display().to_string(),
            "disk_path": vault.disk_path(&saved_page).display().to_string(),
            "wiki_link": saved_page.wiki(),
            "linked_from_primary": linked,
            "next_seq": next_seq,
        }))
    }

    fn tool_doc_search(&self, args: &Value) -> Result<Value, String> {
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

    fn tool_doc_read(&self, args: &Value) -> Result<Value, String> {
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

    fn tool_doc_upsert(&self, client: Uuid, args: &Value) -> Result<Value, String> {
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

    fn tool_worktree_list(&self, args: &Value) -> Result<Value, String> {
        let (entry, _) = self.resolve_workspace(opt_str(args, "workspace"))?;
        let profile = self.read_profile(&entry)?;
        let repo_filter = opt_str(args, "repo")
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let scoped = self.db.scoped(entry.clone());
        let catalog = scoped
            .load()
            .map_err(|e| format!("读取工作区目录失败 · {e}"))?;
        let port = LocalWorkspace::new(scoped, catalog);
        let mut items = Vec::new();
        for co in &profile.repositories {
            let rel = co.relative_path.display().to_string();
            if let Some(want) = repo_filter
                && rel != want
            {
                continue;
            }
            let Ok(options) = port.repo_checkout_options(co) else {
                continue;
            };
            for opt in options {
                let req_id = if opt.is_primary {
                    None
                } else {
                    extract_req_id(&opt.branch, &opt.path)
                };
                items.push(json!({
                    "repo": rel,
                    "path": opt.path.display().to_string(),
                    "branch": opt.branch,
                    "is_primary": opt.is_primary,
                    "req_id": req_id,
                    "label": opt.label,
                }));
            }
        }
        Ok(json!({
            "workspace": entry.key.0.to_string(),
            "worktrees": items,
            "total": items.len(),
        }))
    }

    fn tool_worktree_create(&self, client: Uuid, args: &Value) -> Result<Value, String> {
        let started = Instant::now();
        let req_id = req_str(args, "req_id")?;
        let (entry, _) = self.resolve_workspace(opt_str(args, "workspace"))?;
        let res = (|| -> Result<Value, String> {
            let profile = self.read_profile(&entry)?;
            let primary = pick_repo(&profile.repositories, opt_str(args, "repo"))?;
            let repo_rel = primary.relative_path.display().to_string();
            let ws_root = entry
                .root
                .path
                .canonicalize()
                .map_err(|e| format!("解析工作区根目录失败 · {e}"))?;
            let primary_root = ws_root.join(&primary.relative_path);

            let (policy, effective) = self.load_effective_policy(&entry, &repo_rel)?;
            let (style, max_chars) = slug_policy(&effective)?;
            let (doc_slug, doc_title, round) = lookup_requirement_meta(self.db, &entry, req_id);
            let mut slug = resolve_slug(
                opt_str(args, "slug"),
                doc_slug.as_deref(),
                doc_title.as_deref(),
                style,
                max_chars,
            )?;
            if slug.is_empty() {
                slug = "task".into();
            }
            let folder_name = format!("{req_id}__{slug}");
            let repo_for_tpl = if repo_rel.is_empty() || repo_rel == "." {
                "root"
            } else {
                &repo_rel
            };
            let date = today_yyyymmdd();
            let rel_path = if has_explicit_field(&policy, &repo_rel, "task.path") {
                let raw = effective_scalar(&effective, "task.path")?;
                PathBuf::from(expand_template(
                    "task.path",
                    &raw,
                    repo_for_tpl,
                    req_id,
                    round,
                    &slug,
                    &date,
                )?)
            } else if repo_rel.is_empty() || repo_rel == "." {
                PathBuf::from(".worktrees").join(&folder_name)
            } else {
                PathBuf::from(".worktrees")
                    .join(&folder_name)
                    .join(&repo_rel)
            };
            let rel_str = rel_path.display().to_string();
            if !safe_relative(&rel_str) {
                return Err(format!("计算出的工作树路径不安全：{rel_str}"));
            }
            let branch = if has_explicit_field(&policy, &repo_rel, "task.branch") {
                let raw = effective_scalar(&effective, "task.branch")?;
                expand_template(
                    "task.branch",
                    &raw,
                    repo_for_tpl,
                    req_id,
                    round,
                    &slug,
                    &date,
                )?
            } else {
                format!("task/{folder_name}")
            };
            if !branch_name(&branch) {
                return Err(format!("计算出的分支名无效：{branch}"));
            }
            let target_path = ws_root.join(&rel_path);
            let scoped = self.db.scoped(entry.clone());
            let catalog = scoped
                .load()
                .map_err(|e| format!("读取工作区目录失败 · {e}"))?;
            let port = LocalWorkspace::new(scoped, catalog);
            let _lock = port
                .repo_lock(primary)
                .map_err(|e| format!("获取仓库锁失败 · {e}"))?;

            // 幂等检查与冲突拒绝
            let existing = port
                .repo_checkout_options(primary)
                .map_err(|e| format!("检查现有工作树失败 · {e}"))?;
            let target_canon = target_path.canonicalize().ok();
            for opt in &existing {
                let same_path = opt.path == target_path
                    || target_canon
                        .as_ref()
                        .is_some_and(|c| opt.path.canonicalize().ok().as_ref() == Some(c));
                if same_path && opt.branch == branch {
                    return Ok(json!({
                        "workspace": entry.key.0.to_string(),
                        "repo": repo_rel,
                        "req_id": req_id,
                        "slug": slug,
                        "branch": branch,
                        "path": opt.path.display().to_string(),
                        "reused": true,
                    }));
                }
                if same_path {
                    return Err(format!(
                        "目标目录已存在但绑定分支为 {}（期望 {branch}），拒绝覆盖",
                        opt.branch
                    ));
                }
                if opt.branch == branch {
                    return Err(format!(
                        "分支 {branch} 已挂载于其他目录：{}",
                        opt.path.display()
                    ));
                }
            }
            if target_path.symlink_metadata().is_ok() {
                return Err(format!(
                    "目标路径已存在且未登记为工作树：{}",
                    target_path.display()
                ));
            }

            let snap = gitspace_git::inspect(&primary_root)
                .map_err(|e| format!("读取主检出状态失败 · {e}"))?;
            let base_branch = opt_str(args, "base_branch")
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .or_else(|| match &snap.head {
                    Head::Branch(name) => Some(name.clone()),
                    Head::Detached(_) => None,
                })
                .unwrap_or_else(|| "main".into());
            let base_oid = gitspace_git::trees::resolve(&primary_root, &base_branch)
                .map_err(|e| format!("解析基准分支 {base_branch} 失败 · {e}"))?;

            // 创建父目录并核验未逃逸出工作区根
            if let Some(parent) = target_path.parent() {
                fs::create_dir_all(parent).map_err(|e| format!("创建工作树父目录失败 · {e}"))?;
                let parent_canon = parent
                    .canonicalize()
                    .map_err(|e| format!("核验工作树父目录失败 · {e}"))?;
                if !parent_canon.starts_with(&ws_root) {
                    return Err("工作树父目录越出工作区边界，拒绝创建".into());
                }
            }

            gitspace_git::trees::mount(&primary_root, &target_path, &branch, &base_oid, true)
                .map_err(|e| format!("创建隔离工作树失败 · {e}"))?;
            let _ = gitspace_git::trees::linked(&target_path, &branch)
                .map_err(|e| format!("回读核验新工作树失败 · {e}"))?;

            Ok(json!({
                "workspace": entry.key.0.to_string(),
                "repo": repo_rel,
                "req_id": req_id,
                "slug": slug,
                "branch": branch,
                "base_branch": base_branch,
                "base_oid": base_oid.as_str(),
                "path": target_path.display().to_string(),
                "reused": false,
            }))
        })();
        let _ = record_workspace_event(
            self.db,
            entry.key,
            client,
            "worktree_create",
            if res.is_ok() { "ok" } else { "error" },
            started.elapsed().as_millis(),
        );
        res
    }

    fn tool_repo_status(&self, args: &Value) -> Result<Value, String> {
        let (entry, _) = self.resolve_workspace(opt_str(args, "workspace"))?;
        let profile = self.read_profile(&entry)?;
        let ws_root = entry
            .root
            .path
            .canonicalize()
            .map_err(|e| format!("解析工作区根目录失败 · {e}"))?;
        let wt_arg = opt_str(args, "worktree_path")
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let (repo_rel, target_dir) = if let Some(wt) = wt_arg {
            let candidate = if Path::new(wt).is_absolute() {
                PathBuf::from(wt)
            } else {
                ws_root.join(wt)
            };
            let cand_canon = candidate
                .canonicalize()
                .map_err(|e| format!("工作树目录不可访问 · {e}"))?;
            if !cand_canon.starts_with(&ws_root) {
                return Err("目标路径不在当前工作区内，拒绝读取".into());
            }
            let scoped = self.db.scoped(entry.clone());
            let catalog = scoped
                .load()
                .map_err(|e| format!("读取工作区目录失败 · {e}"))?;
            let port = LocalWorkspace::new(scoped, catalog);
            let mut matched = None;
            for co in &profile.repositories {
                if let Ok(opts) = port.repo_checkout_options(co)
                    && opts
                        .iter()
                        .any(|o| o.path.canonicalize().ok().as_ref() == Some(&cand_canon))
                {
                    matched = Some((co.relative_path.display().to_string(), cand_canon));
                    break;
                }
            }
            matched.ok_or_else(|| "指定目录不是本区已登记仓库的有效检出".to_owned())?
        } else {
            let primary = pick_repo(&profile.repositories, opt_str(args, "repo"))?;
            let rel = primary.relative_path.display().to_string();
            (rel, ws_root.join(&primary.relative_path))
        };

        let snap =
            gitspace_git::inspect(&target_dir).map_err(|e| format!("读取仓库状态失败 · {e}"))?;
        let (_, git_dir) = gitspace_git::inspect_linked(&target_dir)
            .map_err(|e| format!("定位 Git 管理目录失败 · {e}"))?;
        let status = gitspace_git::history::read_status(&target_dir, &git_dir)
            .map_err(|e| format!("读取文件变更失败 · {e}"))?;
        let branch = match &snap.head {
            Head::Branch(name) => Some(name.clone()),
            Head::Detached(_) => None,
        };
        let (ahead, behind) = status.ahead_behind.unwrap_or((0, 0));
        let changes: Vec<Value> = status
            .changes
            .iter()
            .take(MAX_STATUS_CHANGES)
            .map(|c| {
                let side = match c.side {
                    Side::Index => "staged",
                    Side::Working => "working",
                    Side::New => "untracked",
                    Side::Conflict => "conflict",
                    Side::Commit { .. } => "commit",
                };
                json!({
                    "side": side,
                    "code": c.code.to_string(),
                    "path": c.path.display().to_string(),
                })
            })
            .collect();
        Ok(json!({
            "workspace": entry.key.0.to_string(),
            "repo": repo_rel,
            "path": target_dir.display().to_string(),
            "branch": branch,
            "oid": snap.oid,
            "upstream": status.upstream,
            "ahead": ahead,
            "behind": behind,
            "operation": status.operation,
            "change_count": status.changes.len(),
            "changes": changes,
            "truncated": status.changes.len() > MAX_STATUS_CHANGES,
        }))
    }

    fn load_ops_policy(&self, entry: &WorkspaceRef) -> Policy {
        self.db
            .read_policy_draft_text(entry.key)
            .ok()
            .and_then(|raw| LocalRegistry::parse_policy(&raw).ok())
            .unwrap_or_default()
    }

    fn resolve_ops_checkout(
        &self,
        entry: &WorkspaceRef,
        profile: &gitspace_application::Registration,
        repo_arg: Option<&str>,
        wt_arg: Option<&str>,
    ) -> Result<(String, PathBuf, bool), String> {
        let ws_root = entry
            .root
            .path
            .canonicalize()
            .map_err(|e| format!("解析工作区根目录失败 · {e}"))?;
        let wt_arg = wt_arg.map(str::trim).filter(|s| !s.is_empty());
        let repo_arg = repo_arg.map(str::trim).filter(|s| !s.is_empty());
        if let Some(wt) = wt_arg {
            let candidate = if Path::new(wt).is_absolute() {
                PathBuf::from(wt)
            } else {
                ws_root.join(wt)
            };
            let cand_canon = candidate
                .canonicalize()
                .map_err(|e| format!("工作树目录不可访问 · {e}"))?;
            if !cand_canon.starts_with(&ws_root) {
                return Err("目标路径不在当前工作区内，拒绝操作".into());
            }
            let scoped = self.db.scoped(entry.clone());
            let catalog = scoped
                .load()
                .map_err(|e| format!("读取工作区目录失败 · {e}"))?;
            let port = LocalWorkspace::new(scoped, catalog);
            let mut matched = None;
            for co in &profile.repositories {
                if let Ok(opts) = port.repo_checkout_options(co)
                    && let Some(opt) = opts
                        .iter()
                        .find(|o| o.path.canonicalize().ok().as_ref() == Some(&cand_canon))
                {
                    let rel = co.relative_path.display().to_string();
                    if let Some(want_repo) = repo_arg
                        && rel != want_repo
                    {
                        return Err(format!(
                            "worktree_path 属于仓库 {rel}，与传入的 repo={want_repo} 不一致"
                        ));
                    }
                    matched = Some((rel, cand_canon, opt.is_primary));
                    break;
                }
            }
            matched.ok_or_else(|| "指定目录不是本区已登记仓库的有效检出".to_owned())
        } else {
            let primary = pick_repo(&profile.repositories, repo_arg)?;
            let rel = primary.relative_path.display().to_string();
            let dir = ws_root.join(&primary.relative_path);
            let canon = dir.canonicalize().unwrap_or(dir);
            Ok((rel, canon, true))
        }
    }

    fn tool_ops_command_list(&self, args: &Value) -> Result<Value, String> {
        let (entry, _) = self.resolve_workspace(opt_str(args, "workspace"))?;
        let profile = self.read_profile(&entry)?;
        let policy = self.load_ops_policy(&entry);
        let manual_protected = self.db.manual(entry.key).unwrap_or(false);
        let scoped = self.db.scoped(entry.clone());
        let catalog = scoped
            .load()
            .map_err(|e| format!("读取工作区目录失败 · {e}"))?;
        let port = LocalWorkspace::new(scoped, catalog);
        let repo_filter = opt_str(args, "repo")
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let selected: Vec<&CheckoutIdentity> = if repo_filter.is_some() {
            vec![pick_repo(&profile.repositories, repo_filter)?]
        } else {
            profile.repositories.iter().collect()
        };
        let mut repos_out = Vec::with_capacity(selected.len());
        for co in selected {
            let rel = co.relative_path.display().to_string();
            let checkouts: Vec<Value> = port
                .repo_checkout_options(co)
                .unwrap_or_default()
                .into_iter()
                .map(|o| {
                    json!({
                        "label": o.label,
                        "branch": o.branch,
                        "path": o.path.display().to_string(),
                        "is_primary": o.is_primary,
                    })
                })
                .collect();
            let root = entry.root.path.join(&co.relative_path);
            let (mut commands, detected) = assemble_repo_commands(&root, &rel, &policy);
            let origins = self.db.load_command_origins(entry.key).unwrap_or_default();
            apply_command_origins(&mut commands, &rel, &origins);
            let cmds_json: Vec<Value> = commands.iter().map(repo_command_json).collect();
            repos_out.push(json!({
                "repo": rel,
                "detected": detected,
                "checkouts": checkouts,
                "commands": cmds_json,
            }));
        }
        Ok(json!({
            "workspace": entry.key.0.to_string(),
            "manual_protected": manual_protected,
            "repos": repos_out,
        }))
    }

    fn tool_ops_command_upsert(&self, client: Uuid, args: &Value) -> Result<Value, String> {
        let started = Instant::now();
        let name = req_str(args, "name")?;
        let kind = req_str(args, "kind")?;
        let scope = opt_str(args, "scope")
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("repo");
        if !matches!(scope, "repo" | "workspace") {
            return Err(format!(
                "不支持的 scope：{scope}（仅允许 repo / workspace）"
            ));
        }
        let cmd_args: Vec<String> = args
            .get("args")
            .and_then(Value::as_array)
            .ok_or_else(|| "参数 args 必须是字符串数组".to_owned())?
            .iter()
            .filter_map(Value::as_str)
            .map(str::to_owned)
            .collect();
        let (entry, _) = self.resolve_workspace(opt_str(args, "workspace"))?;
        let res = (|| -> Result<Value, String> {
            let (policy_key, values) = normalize_repo_command_spec(name, kind, &cmd_args)?;
            let is_repo_scope = scope == "repo";
            let repo_rel = if is_repo_scope {
                let profile = self.read_profile(&entry)?;
                pick_repo(&profile.repositories, opt_str(args, "repo"))?
                    .relative_path
                    .display()
                    .to_string()
            } else {
                String::new()
            };
            let existed = upsert_repo_command_policy(
                self.db,
                entry.key,
                &repo_rel,
                is_repo_scope,
                &policy_key,
                Some(Override::Set(values)),
            )
            .map_err(|e| format!("写入策略草稿失败 · {e}"))?;
            let scope_key = if is_repo_scope { &repo_rel } else { "" };
            let _ = self.db.set_command_origin(
                entry.key,
                scope_key,
                &policy_key,
                Some(CommandOrigin::Ai),
            );
            let command = if is_repo_scope {
                let policy = self.load_ops_policy(&entry);
                let root = entry.root.path.join(&repo_rel);
                let (mut commands, _) = assemble_repo_commands(&root, &repo_rel, &policy);
                let origins = self.db.load_command_origins(entry.key).unwrap_or_default();
                apply_command_origins(&mut commands, &repo_rel, &origins);
                commands
                    .iter()
                    .find(|c| c.key == policy_key)
                    .map(repo_command_json)
            } else {
                None
            };
            Ok(json!({
                "workspace": entry.key.0.to_string(),
                "scope": scope,
                "repo": is_repo_scope.then_some(repo_rel),
                "policy_key": policy_key,
                "action": if existed { "updated" } else { "created" },
                "command": command,
            }))
        })();
        let _ = record_workspace_event(
            self.db,
            entry.key,
            client,
            "ops_command_upsert",
            if res.is_ok() { "ok" } else { "error" },
            started.elapsed().as_millis(),
        );
        res
    }

    fn tool_ops_command_set_state(&self, client: Uuid, args: &Value) -> Result<Value, String> {
        let started = Instant::now();
        let raw_key = req_str(args, "key")?.trim();
        let action = req_str(args, "action")?.trim();
        if !matches!(action, "disable" | "reset") {
            return Err(format!(
                "不支持的 action：{action}（仅允许 disable / reset）"
            ));
        }
        let scope = opt_str(args, "scope")
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("repo");
        if !matches!(scope, "repo" | "workspace") {
            return Err(format!(
                "不支持的 scope：{scope}（仅允许 repo / workspace）"
            ));
        }
        let (entry, _) = self.resolve_workspace(opt_str(args, "workspace"))?;
        let res = (|| -> Result<Value, String> {
            let is_repo_scope = scope == "repo";
            let repo_rel = if is_repo_scope {
                let profile = self.read_profile(&entry)?;
                pick_repo(&profile.repositories, opt_str(args, "repo"))?
                    .relative_path
                    .display()
                    .to_string()
            } else {
                String::new()
            };
            let policy_key = if raw_key.contains('.') {
                if !(raw_key.starts_with("job.")
                    || raw_key.starts_with("service.")
                    || raw_key.starts_with("terminal."))
                {
                    return Err(format!(
                        "不支持的策略键前缀：{raw_key}（仅允许 job./service./terminal.）"
                    ));
                }
                raw_key.to_owned()
            } else if is_repo_scope {
                let policy = self.load_ops_policy(&entry);
                let root = entry.root.path.join(&repo_rel);
                let (commands, _) = assemble_repo_commands(&root, &repo_rel, &policy);
                let matches: Vec<&RepoCommand> =
                    commands.iter().filter(|c| c.name == raw_key).collect();
                if matches.len() == 1 {
                    matches[0].key.clone()
                } else if matches.len() > 1 {
                    return Err(format!(
                        "短名 '{raw_key}' 匹配多个命令，请传入完整策略键（如 job.{raw_key}）"
                    ));
                } else {
                    format!("job.{raw_key}")
                }
            } else {
                format!("job.{raw_key}")
            };
            let value = (action == "disable").then_some(Override::Disable);
            let existed = upsert_repo_command_policy(
                self.db,
                entry.key,
                &repo_rel,
                is_repo_scope,
                &policy_key,
                value,
            )
            .map_err(|e| format!("更新策略草稿失败 · {e}"))?;
            if action == "reset" {
                let scope_key = if is_repo_scope { &repo_rel } else { "" };
                let _ = self
                    .db
                    .set_command_origin(entry.key, scope_key, &policy_key, None);
            }
            let changed = if action == "reset" { existed } else { true };
            Ok(json!({
                "workspace": entry.key.0.to_string(),
                "scope": scope,
                "repo": is_repo_scope.then_some(repo_rel),
                "policy_key": policy_key,
                "action": action,
                "changed": changed,
            }))
        })();
        let _ = record_workspace_event(
            self.db,
            entry.key,
            client,
            "ops_command_set_state",
            if res.is_ok() { "ok" } else { "error" },
            started.elapsed().as_millis(),
        );
        res
    }

    fn tool_ops_command_run(&self, client: Uuid, args: &Value) -> Result<Value, String> {
        let started = Instant::now();
        let raw_key = req_str(args, "key")?.trim();
        let timeout_secs = args
            .get("timeout_secs")
            .and_then(Value::as_u64)
            .unwrap_or(DEFAULT_OPS_TIMEOUT_SECS)
            .clamp(1, 600);
        let (entry, _) = self.resolve_workspace(opt_str(args, "workspace"))?;
        let res = (|| -> Result<Value, String> {
            let profile = self.read_profile(&entry)?;
            let (repo_rel, target_dir, is_primary) = self.resolve_ops_checkout(
                &entry,
                &profile,
                opt_str(args, "repo"),
                opt_str(args, "worktree_path"),
            )?;
            let policy = self.load_ops_policy(&entry);
            let (mut commands, _) = assemble_repo_commands(&target_dir, &repo_rel, &policy);
            let origins = self.db.load_command_origins(entry.key).unwrap_or_default();
            apply_command_origins(&mut commands, &repo_rel, &origins);
            let cmd = if let Some(exact) = commands.iter().find(|c| c.key == raw_key) {
                exact
            } else {
                let by_name: Vec<&RepoCommand> =
                    commands.iter().filter(|c| c.name == raw_key).collect();
                match by_name.as_slice() {
                    [only] => *only,
                    [] => {
                        return Err(format!(
                            "仓库 {repo_rel} 未找到命令：{raw_key}（可先调用 ops_command_list 查看）"
                        ));
                    }
                    _ => {
                        return Err(format!(
                            "短名 '{raw_key}' 在仓库 {repo_rel} 存在多个匹配，请传入完整策略键"
                        ));
                    }
                }
            };
            if cmd.disabled || cmd.args.is_empty() {
                return Err(format!("命令 {} 已被禁用或清空，无法执行", cmd.key));
            }
            if cmd.is_long_running() {
                return Err(format!(
                    "命令 {} 属于 {} 类长驻/交互进程，不允许通过 MCP 阻塞执行",
                    cmd.key, cmd.kind_key
                ));
            }
            let manual_protected = self.db.manual(entry.key).unwrap_or(false);
            if manual_protected && !cmd.allowed_under_manual() {
                return Err(format!(
                    "当前工作区处于人工验收保护期，仅允许执行 compile 类命令，已拦截 {}（类别：{}）",
                    cmd.key, cmd.kind_key
                ));
            }
            let toolchain = self
                .db
                .load_cicd_config(entry.key)
                .map(|c| c.toolchain)
                .unwrap_or_default();
            let out = run_repo_command_blocking(
                &target_dir,
                &cmd.args,
                &toolchain,
                Some(Duration::from_secs(timeout_secs)),
                None,
            )
            .map_err(|e| format!("启动或执行命令失败 · {e}"))?;
            let line_truncated = out.lines.len() > MAX_OPS_OUTPUT_LINES;
            let tail_lines: Vec<String> = if line_truncated {
                out.lines[out.lines.len() - MAX_OPS_OUTPUT_LINES..].to_vec()
            } else {
                out.lines
            };
            let joined = tail_lines.join("\n");
            let (output_text, byte_truncated) = truncate_utf8(&joined, MAX_OPS_OUTPUT_BYTES);
            let diagnostics: Vec<Value> = out
                .diagnostics
                .iter()
                .map(|(rel, abs, line)| {
                    json!({
                        "file": rel,
                        "path": abs.display().to_string(),
                        "line": line,
                    })
                })
                .collect();
            let passed = !out.timed_out && !out.cancelled && out.exit_code == Some(0);
            Ok(json!({
                "workspace": entry.key.0.to_string(),
                "repo": repo_rel,
                "cwd": target_dir.display().to_string(),
                "is_primary": is_primary,
                "key": cmd.key,
                "kind": cmd.kind_key,
                "args": cmd.args,
                "passed": passed,
                "exit_code": out.exit_code,
                "timed_out": out.timed_out,
                "elapsed_ms": out.elapsed_ms,
                "lines": tail_lines,
                "output": output_text,
                "truncated": out.truncated || line_truncated || byte_truncated,
                "diagnostics": diagnostics,
            }))
        })();
        let _ = record_workspace_event(
            self.db,
            entry.key,
            client,
            "ops_command_run",
            if res.is_ok() { "ok" } else { "error" },
            started.elapsed().as_millis(),
        );
        res
    }

    fn find_req_worktrees(&self, entry: &WorkspaceRef, req_id: &str) -> Vec<Value> {
        let scoped = self.db.scoped(entry.clone());
        let (Ok(profile), Ok(catalog)) = (scoped.read(entry), scoped.load()) else {
            return vec![];
        };
        let port = LocalWorkspace::new(scoped, catalog);
        let mut out = Vec::new();
        for co in &profile.repositories {
            let rel = co.relative_path.display().to_string();
            let Ok(opts) = port.repo_checkout_options(co) else {
                continue;
            };
            for opt in opts {
                if opt.is_primary {
                    continue;
                }
                let path_s = opt.path.display().to_string();
                if opt.branch.contains(req_id) || path_s.contains(req_id) {
                    out.push(json!({
                        "repo": rel,
                        "branch": opt.branch,
                        "path": path_s,
                    }));
                }
            }
        }
        out
    }
}

impl WorkspaceHandler for WorkspaceMcpHandler<'_> {
    fn invoke(&self, client: Uuid, name: &str, args: &Value) -> Result<Value, String> {
        let result = match name {
            "workspace_list" => self.tool_workspace_list(),
            "workspace_overview" => self.tool_workspace_overview(args),
            "workspace_refresh" => self.tool_workspace_refresh(args),
            "requirement_list" => self.tool_requirement_list(args),
            "requirement_get" => self.tool_requirement_get(args),
            "requirement_create" => self.tool_requirement_create(client, args),
            "requirement_set_state" => self.tool_requirement_set_state(client, args),
            "requirement_set_tags" => self.tool_requirement_set_tags(client, args),
            "requirement_plan_draft" => self.tool_requirement_plan_draft(client, args),
            "doc_config_get" => self.tool_doc_config_get(args),
            "requirement_doc_list" => self.tool_requirement_doc_list(args),
            "requirement_doc_upsert" => self.tool_requirement_doc_upsert(client, args),
            "doc_search" => self.tool_doc_search(args),
            "doc_read" => self.tool_doc_read(args),
            "doc_upsert" => self.tool_doc_upsert(client, args),
            "worktree_list" => self.tool_worktree_list(args),
            "worktree_create" => self.tool_worktree_create(client, args),
            "repo_status" => self.tool_repo_status(args),
            "ops_command_list" => self.tool_ops_command_list(args),
            "ops_command_upsert" => self.tool_ops_command_upsert(client, args),
            "ops_command_set_state" => self.tool_ops_command_set_state(client, args),
            "ops_command_run" => self.tool_ops_command_run(client, args),
            "requirement_handoff_get" => self.tool_requirement_handoff_get(args),
            "requirement_handoff_compact" => self.tool_requirement_handoff_compact(client, args),
            "requirement_asset_attach" => self.tool_requirement_asset_attach(client, args),
            "git_sync_status" => self.tool_git_sync_status(args),
            "git_diff_summary" => self.tool_git_diff_summary(args),
            "git_log_recent" => self.tool_git_log_recent(args),
            "cicd_status" => self.tool_cicd_status(args),
            "cicd_run_logs" => self.tool_cicd_run_logs(args),
            _ => Err(format!("未知工具：{name}")),
        };
        if let Ok(ref val) = result {
            let scopes: Option<&[&str]> = match name {
                "worktree_create" | "ops_command_run" => Some(&["git", "ops"]),
                "ops_command_upsert" | "ops_command_set_state" => Some(&["ops", "git"]),
                "requirement_create"
                | "requirement_set_state"
                | "requirement_set_tags"
                | "requirement_plan_draft"
                | "requirement_doc_upsert"
                | "requirement_handoff_compact"
                | "requirement_asset_attach" => Some(&["work", "documents"]),
                "doc_upsert" => Some(&["documents"]),
                _ => None,
            };
            if let Some(scopes) = scopes
                && let Some(ws_str) = val["workspace"].as_str()
                && let Ok(uuid) = Uuid::parse_str(ws_str)
            {
                let repo_hint = opt_str(args, "repo")
                    .or_else(|| val["repo"].as_str())
                    .or_else(|| val["path"].as_str());
                let _ = self.db.emit_refresh_signal(
                    WorkspaceKey(uuid),
                    scopes,
                    repo_hint,
                    Some(name),
                );
            }
        }
        result
    }
}

impl WorkspaceMcpHandler<'_> {
    fn tool_workspace_refresh(&self, args: &Value) -> Result<Value, String> {
        let (entry, _) = self.resolve_workspace(opt_str(args, "workspace"))?;
        let mut scopes: Vec<&str> = Vec::new();
        if let Some(raw_arr) = args.get("scopes") {
            let arr = raw_arr
                .as_array()
                .ok_or_else(|| "参数 scopes 必须是字符串数组".to_owned())?;
            for item in arr {
                let s = item
                    .as_str()
                    .map(str::trim)
                    .ok_or_else(|| "参数 scopes 元素必须是字符串".to_owned())?;
                if !matches!(s, "git" | "work" | "documents" | "ops" | "all") {
                    return Err(format!(
                        "不支持的刷新范围 '{s}'，仅允许 git / work / documents / ops / all"
                    ));
                }
                if !scopes.contains(&s) {
                    scopes.push(s);
                }
            }
        }
        if scopes.is_empty() {
            scopes.push("git");
        }
        let repo = opt_str(args, "repo")
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let reason = opt_str(args, "reason")
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let sig = self
            .db
            .emit_refresh_signal(entry.key, &scopes, repo, reason)
            .map_err(|e| format!("写入刷新信号失败 · {e}"))?;
        Ok(json!({
            "workspace": entry.key.0.to_string(),
            "seq": sig.seq,
            "updated_at_ms": sig.updated_at_ms,
            "scopes": sig.scopes,
            "repo": sig.repo,
            "reason": sig.reason,
            "notified": true,
        }))
    }

    fn tool_requirement_handoff_get(&self, args: &Value) -> Result<Value, String> {
        let req_id = req_str(args, "req_id")?;
        let (entry, _) = self.resolve_workspace(opt_str(args, "workspace"))?;
        let (vault, _) = self.open_vault_and_library(&entry)?;
        let artifacts = vault
            .inspect_requirement_artifacts(req_id)
            .map_err(|e| format!("检查需求产物失败 · {e}"))?;
        let content = vault
            .read_requirement_handoff(req_id)
            .map_err(|e| format!("读取 handoff.md 失败 · {e}"))?;
        Ok(json!({
            "workspace": entry.key.0.to_string(),
            "req_id": req_id,
            "exists": content.is_some(),
            "handoff_lines": artifacts.handoff_lines,
            "content": content,
            "artifacts": {
                "has_original": artifacts.has_original,
                "has_handoff": artifacts.has_handoff,
                "assets": artifacts.assets,
                "extra_docs": artifacts.extra_docs,
            },
        }))
    }

    fn tool_requirement_handoff_compact(
        &self,
        client: Uuid,
        args: &Value,
    ) -> Result<Value, String> {
        let started = Instant::now();
        let req_id = req_str(args, "req_id")?;
        let goal = req_str(args, "goal")?;
        let (entry, _) = self.resolve_workspace(opt_str(args, "workspace"))?;
        let res = (|| -> Result<Value, String> {
            let (vault, _) = self.open_vault_and_library(&entry)?;
            let digest = crate::HandoffDigest {
                req_id: req_id.to_owned(),
                updated_at: String::new(),
                goal: goal.to_owned(),
                completed: opt_str_vec(args, "completed"),
                decisions: opt_str_vec(args, "decisions"),
                blockers_or_risks: opt_str_vec(args, "blockers_or_risks"),
                next_actions: opt_str_vec(args, "next_actions"),
                evidence_refs: opt_str_vec(args, "evidence_refs"),
            };
            let path = vault
                .compact_requirement_handoff(req_id, &digest)
                .map_err(|e| format!("写入 handoff.md 失败 · {e}"))?;
            let line_count = fs::read_to_string(&path)
                .map(|s| s.lines().count())
                .unwrap_or(0);
            Ok(json!({
                "workspace": entry.key.0.to_string(),
                "req_id": req_id,
                "path": path.display().to_string(),
                "handoff_lines": line_count,
                "max_lines": crate::registry::documents::MAX_HANDOFF_LINES,
            }))
        })();
        let _ = record_workspace_event(
            self.db,
            entry.key,
            client,
            "requirement_handoff_compact",
            if res.is_ok() { "ok" } else { "error" },
            started.elapsed().as_millis(),
        );
        res
    }

    fn tool_requirement_asset_attach(&self, client: Uuid, args: &Value) -> Result<Value, String> {
        let started = Instant::now();
        let req_id = req_str(args, "req_id")?;
        let text = opt_str(args, "text");
        let image_paths: Vec<PathBuf> = opt_str_vec(args, "image_paths")
            .into_iter()
            .map(PathBuf::from)
            .collect();
        let (entry, _) = self.resolve_workspace(opt_str(args, "workspace"))?;
        let res = (|| -> Result<Value, String> {
            let (vault, _) = self.open_vault_and_library(&entry)?;
            let (orig_path, saved_assets) = vault
                .append_original_requirement(req_id, text, &image_paths)
                .map_err(|e| format!("附加原始需求或图片失败 · {e}"))?;
            Ok(json!({
                "workspace": entry.key.0.to_string(),
                "req_id": req_id,
                "original_path": orig_path.display().to_string(),
                "saved_assets": saved_assets,
            }))
        })();
        let _ = record_workspace_event(
            self.db,
            entry.key,
            client,
            "requirement_asset_attach",
            if res.is_ok() { "ok" } else { "error" },
            started.elapsed().as_millis(),
        );
        res
    }

    fn tool_git_sync_status(&self, args: &Value) -> Result<Value, String> {
        let (entry, _) = self.resolve_workspace(opt_str(args, "workspace"))?;
        let profile = self.read_profile(&entry)?;
        let ws_root = entry
            .root
            .path
            .canonicalize()
            .map_err(|e| format!("解析工作区根目录失败 · {e}"))?;
        let scoped = self.db.scoped(entry.clone());
        let catalog = scoped
            .load()
            .map_err(|e| format!("读取工作区目录失败 · {e}"))?;
        let port = LocalWorkspace::new(scoped, catalog);
        let filter_repo = opt_str(args, "repo")
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let mut repos_out = Vec::new();
        for co in &profile.repositories {
            let rel = co.relative_path.display().to_string();
            if let Some(q) = filter_repo
                && rel != q
            {
                continue;
            }
            let target_dir = ws_root.join(&co.relative_path);
            let wt_count = port.repo_checkout_options(co).map(|v| v.len()).unwrap_or(1);
            match (
                gitspace_git::inspect(&target_dir),
                gitspace_git::inspect_linked(&target_dir),
            ) {
                (Ok(snap), Ok((_, git_dir))) => {
                    let status = gitspace_git::history::read_status(&target_dir, &git_dir).ok();
                    let branch = match &snap.head {
                        Head::Branch(name) => Some(name.clone()),
                        Head::Detached(_) => None,
                    };
                    let (ahead, behind) = status
                        .as_ref()
                        .and_then(|s| s.ahead_behind)
                        .unwrap_or((0, 0));
                    let dirty_count = status.as_ref().map(|s| s.changes.len()).unwrap_or(0);
                    repos_out.push(json!({
                        "repo": rel,
                        "branch": branch,
                        "dirty_count": dirty_count,
                        "ahead": ahead,
                        "behind": behind,
                        "worktree_count": wt_count,
                    }));
                }
                (Err(e), _) | (_, Err(e)) => {
                    repos_out.push(json!({
                        "repo": rel,
                        "error": format!("读取仓库状态失败 · {e}"),
                        "worktree_count": wt_count,
                    }));
                }
            }
        }
        if filter_repo.is_some() && repos_out.is_empty() {
            return Err(format!(
                "未找到已登记仓库：{}",
                filter_repo.unwrap_or_default()
            ));
        }
        Ok(json!({
            "workspace": entry.key.0.to_string(),
            "repos": repos_out,
            "total": repos_out.len(),
        }))
    }

    fn tool_git_diff_summary(&self, args: &Value) -> Result<Value, String> {
        let repo_arg = req_str(args, "repo")?;
        let staged = args.get("staged").and_then(Value::as_bool).unwrap_or(false);
        let limit = args
            .get("limit")
            .and_then(Value::as_u64)
            .unwrap_or(100)
            .clamp(1, 200) as usize;
        let (entry, _) = self.resolve_workspace(opt_str(args, "workspace"))?;
        let profile = self.read_profile(&entry)?;
        let ws_root = entry
            .root
            .path
            .canonicalize()
            .map_err(|e| format!("解析工作区根目录失败 · {e}"))?;
        let repo = pick_repo(&profile.repositories, Some(repo_arg))?;
        let rel = repo.relative_path.display().to_string();
        let target_dir = ws_root.join(&repo.relative_path);
        let mut cmd = std::process::Command::new("git");
        cmd.arg("-C").arg(&target_dir).args(["diff", "--numstat"]);
        if staged {
            cmd.arg("--cached");
        }
        cmd.arg("--");
        let output = cmd
            .output()
            .map_err(|e| format!("执行 git diff --numstat 失败 · {e}"))?;
        if !output.status.success() {
            return Err(format!(
                "读取差异统计失败 · {}",
                String::from_utf8_lossy(&output.stderr).trim()
            ));
        }
        let stdout = String::from_utf8_lossy(&output.stdout);
        let mut files = Vec::new();
        let mut total_files = 0usize;
        for line in stdout.lines() {
            let mut cols = line.splitn(3, '\t');
            let (Some(add_s), Some(del_s), Some(path)) = (cols.next(), cols.next(), cols.next())
            else {
                continue;
            };
            total_files += 1;
            if files.len() < limit {
                files.push(json!({
                    "path": path,
                    "added": add_s.parse::<u64>().ok(),
                    "deleted": del_s.parse::<u64>().ok(),
                    "binary": add_s == "-",
                }));
            }
        }
        Ok(json!({
            "workspace": entry.key.0.to_string(),
            "repo": rel,
            "staged": staged,
            "total_files": total_files,
            "truncated": total_files > files.len(),
            "files": files,
        }))
    }

    fn tool_git_log_recent(&self, args: &Value) -> Result<Value, String> {
        let repo_arg = req_str(args, "repo")?;
        let branch = opt_str(args, "branch")
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("HEAD");
        if branch.starts_with('-') {
            return Err("分支或修订参数不能以 '-' 开头".into());
        }
        let limit = args
            .get("limit")
            .and_then(Value::as_u64)
            .unwrap_or(20)
            .clamp(1, 50) as usize;
        let (entry, _) = self.resolve_workspace(opt_str(args, "workspace"))?;
        let profile = self.read_profile(&entry)?;
        let ws_root = entry
            .root
            .path
            .canonicalize()
            .map_err(|e| format!("解析工作区根目录失败 · {e}"))?;
        let repo = pick_repo(&profile.repositories, Some(repo_arg))?;
        let rel = repo.relative_path.display().to_string();
        let target_dir = ws_root.join(&repo.relative_path);
        let commits = gitspace_git::cicd::list_recent_commits(&target_dir, branch, limit)
            .map_err(|e| format!("读取最近提交失败 · {e}"))?;
        let items: Vec<Value> = commits
            .into_iter()
            .map(|c| {
                let short_oid = if c.oid.len() >= 8 {
                    c.oid[..8].to_owned()
                } else {
                    c.oid.clone()
                };
                json!({
                    "oid": c.oid,
                    "short_oid": short_oid,
                    "author": c.author,
                    "date": c.date_iso,
                    "subject": c.subject,
                })
            })
            .collect();
        Ok(json!({
            "workspace": entry.key.0.to_string(),
            "repo": rel,
            "branch": branch,
            "commits": items,
            "total": items.len(),
        }))
    }

    fn tool_cicd_status(&self, args: &Value) -> Result<Value, String> {
        let (entry, _) = self.resolve_workspace(opt_str(args, "workspace"))?;
        let cfg = self.db.load_cicd_config(entry.key).unwrap_or_default();
        let runs = self.db.load_cicd_runs(entry.key).unwrap_or_default();
        // 严格剥离任何凭据/密码字段，仅返回非敏感配置摘要。
        let envs: Vec<Value> = cfg
            .environments
            .iter()
            .map(|e| {
                let pv = crate::cicd::resolve_env_server_preview(e);
                let server = pv.as_ref().map(|p| {
                    json!({
                        "host": p.server.host,
                        "port": p.server.port,
                        "user": p.server.user,
                        "auth_mode": p.server.auth_mode.label(),
                        "use_sudo": p.server.use_sudo,
                        "remote_upload_dir": p.server.remote_upload_dir,
                        "remote_app_dir": p.server.remote_app_dir,
                        "remote_script": p.server.remote_script,
                        "conf_exists": p.conf_exists,
                        "conf_is_0600": p.conf_is_0600,
                        "has_ssh_password": p.has_ssh_password,
                        "has_sudo_password": p.has_sudo_password,
                        "from_conf_fallback": p.from_conf_fallback,
                    })
                });
                json!({
                    "id": e.id,
                    "name": e.name,
                    "production": e.production,
                    "require_0600": e.require_0600,
                    "has_local_script": e.deploy_script.as_deref().is_some_and(|s| !s.trim().is_empty()),
                    "server": server,
                })
            })
            .collect();
        let targets: Vec<Value> = cfg
            .targets
            .iter()
            .map(|t| {
                json!({
                    "id": t.id,
                    "label": t.label,
                    "repo_rel": t.repo_rel,
                    "enabled": t.enabled,
                    "artifact_path": t.artifact_path,
                    "pre_build_cmd": t.pre_build_cmd,
                    "pull_before_primary_build": t.pull_before_primary_build,
                    "dirty_branch_policy": t.dirty_branch_policy,
                })
            })
            .collect();
        let recent_runs: Vec<Value> = runs
            .iter()
            .take(10)
            .map(|r| {
                json!({
                    "run_id": r.run_id,
                    "env_name": r.env_name,
                    "mode": r.mode.label(),
                    "started_at": r.started_at,
                    "passed": r.passed,
                    "cancelled": r.cancelled,
                    "targets": r.targets.iter().map(|t| json!({
                        "id": t.id,
                        "label": t.label,
                        "stage": t.stage.label(),
                        "branch": t.branch,
                        "error": t.error,
                    })).collect::<Vec<_>>(),
                })
            })
            .collect();
        Ok(json!({
            "workspace": entry.key.0.to_string(),
            "pull_before_primary_build": cfg.pull_before_primary_build,
            "fail_fast": cfg.fail_fast,
            "dirty_branch_policy": cfg.dirty_branch_policy,
            "resources": {
                "build_jobs": cfg.resources.build_jobs,
                "upload_jobs": cfg.resources.upload_jobs,
                "node_heap_mb": cfg.resources.node_heap_mb,
                "jvm_heap_mb": cfg.resources.jvm_heap_mb,
            },
            "environments": envs,
            "targets": targets,
            "recent_runs": recent_runs,
        }))
    }

    fn tool_cicd_run_logs(&self, args: &Value) -> Result<Value, String> {
        let (entry, _) = self.resolve_workspace(opt_str(args, "workspace"))?;
        let cfg = self.db.load_cicd_config(entry.key).unwrap_or_default();
        let runs = self.db.load_cicd_runs(entry.key).unwrap_or_default();
        if runs.is_empty() {
            return Ok(json!({
                "workspace": entry.key.0.to_string(),
                "found": false,
                "lines": [],
            }));
        }
        let run_id_arg = opt_str(args, "run_id")
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let target_id_arg = opt_str(args, "target_id")
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let kind = opt_str(args, "kind")
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("summary");
        let tail = args
            .get("tail")
            .and_then(Value::as_u64)
            .unwrap_or(200)
            .clamp(1, 1000) as usize;
        let run = if let Some(rid) = run_id_arg {
            runs.iter()
                .find(|r| r.run_id == rid)
                .ok_or_else(|| format!("未找到运行记录：{rid}"))?
        } else {
            &runs[0]
        };

        // 收集当前工作区全部可读取的环境凭据用于日志脱敏。
        let mut secrets = Vec::new();
        for env in &cfg.environments {
            if let Some(conf_path) = env.config_path.as_deref().filter(|s| !s.trim().is_empty()) {
                let prefix = env
                    .server
                    .as_ref()
                    .map(|s| crate::cicd::normalize_conf_prefix(&s.conf_prefix, &env.id))
                    .unwrap_or_else(|| crate::cicd::normalize_conf_prefix("", &env.id));
                if let Ok((_, creds)) =
                    crate::cicd::load_env_from_conf(Path::new(conf_path), &prefix, false)
                {
                    if let Some(pw) = creds.ssh_password {
                        secrets.push(pw);
                    }
                    if let Some(pw) = creds.sudo_password {
                        secrets.push(pw);
                    }
                }
            }
        }
        let scrubber = crate::cicd::SecretScrubber::new(secrets);

        // 严格限定日志路径必须位于工作区数据目录或显式配置的 `log_dir` 下。
        let mut allowed_roots = Vec::new();
        if let Ok(canon) = self.db.cicd_log_root(entry.key).canonicalize() {
            allowed_roots.push(canon);
        }
        if let Some(custom_dir) = cfg.log_dir.as_deref().filter(|s| !s.trim().is_empty())
            && let Ok(canon) = Path::new(custom_dir).canonicalize()
        {
            allowed_roots.push(canon);
        }

        let log_path_opt: Option<&str> = match (kind, target_id_arg) {
            ("build", Some(tid)) => run
                .targets
                .iter()
                .find(|t| t.id == tid)
                .and_then(|t| t.build_log_path.as_deref()),
            ("upload", Some(tid)) => run
                .targets
                .iter()
                .find(|t| t.id == tid)
                .and_then(|t| t.upload_log_path.as_deref()),
            ("cd", Some(tid)) => run
                .targets
                .iter()
                .find(|t| t.id == tid)
                .and_then(|t| t.cd_log_path.as_deref()),
            ("summary", _) => run.run_log_path.as_deref(),
            (other, _) => return Err(format!("不支持的日志类型或缺少 target_id：{other}")),
        };

        let raw_lines: Vec<String> = if let Some(lp) = log_path_opt {
            let p = Path::new(lp);
            let canon = p
                .canonicalize()
                .map_err(|e| format!("日志文件不可访问 · {e}"))?;
            if !allowed_roots.iter().any(|root| canon.starts_with(root)) {
                return Err("日志文件路径超出工作区 CI/CD 日志根目录，已拒绝读取".into());
            }
            crate::cicd::read_log_tail_lines(&canon, tail)
                .map_err(|e| format!("读取日志文件失败 · {e}"))?
        } else {
            let start = run.log_tail.len().saturating_sub(tail);
            run.log_tail[start..].to_vec()
        };

        let lines: Vec<String> = raw_lines
            .into_iter()
            .map(|l| scrubber.scrub(&gitspace_domain::strip_ansi_and_control(&l)))
            .collect();
        Ok(json!({
            "workspace": entry.key.0.to_string(),
            "found": true,
            "run_id": run.run_id,
            "env_name": run.env_name,
            "passed": run.passed,
            "cancelled": run.cancelled,
            "kind": kind,
            "target_id": target_id_arg,
            "lines": lines,
            "line_count": lines.len(),
        }))
    }
}

fn repo_command_json(cmd: &RepoCommand) -> Value {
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

fn opt_str<'a>(args: &'a Value, key: &str) -> Option<&'a str> {
    args.get(key).and_then(Value::as_str)
}

fn opt_str_vec(args: &Value, key: &str) -> Vec<String> {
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

fn req_str<'a>(args: &'a Value, key: &str) -> Result<&'a str, String> {
    args.get(key)
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| format!("缺少必填参数：{key}"))
}

fn kind_name(kind: Kind) -> &'static str {
    match kind {
        Kind::Requirement => "requirement",
        Kind::Knowledge => "knowledge",
        Kind::Project => "project",
    }
}

fn format_save_error(err: SaveError) -> String {
    match err {
        SaveError::Conflict(_) => "目标文档在外部已变更，请刷新核对后再写入".into(),
        SaveError::Refused(e) => format!("文档写入被拒绝 · {e}"),
    }
}

fn format_name(format: &DocFormat) -> &'static str {
    match format {
        DocFormat::Markdown => "markdown",
        DocFormat::Script(_) => "script",
    }
}

fn strip_leading_seq(stem: &str) -> &str {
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

fn session_doc_json(vault: &LocalVault, page: &Page, req_id: &str) -> Value {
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

fn find_doc_page<'a>(library: &'a Library, ws: WorkspaceKey, target: &str) -> Option<&'a Page> {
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

fn pick_repo<'a>(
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

fn has_explicit_field(policy: &Policy, repo_rel: &str, key: &str) -> bool {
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

fn effective_scalar(effective: &Effective, key: &str) -> Result<String, String> {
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

fn lookup_requirement_meta(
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

fn extract_req_id(branch: &str, path: &Path) -> Option<String> {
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

fn has_h1_outside_fences(body: &str) -> bool {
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

fn ensure_single_h1(title: &str, body: &str) -> String {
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

fn next_requirement_id(library: &Library, layout: &Layout) -> String {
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
fn today_compact_utc8() -> String {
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

fn truncate_utf8(text: &str, max_bytes: usize) -> (String, bool) {
    if text.len() <= max_bytes {
        return (text.to_owned(), false);
    }
    let mut end = max_bytes;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    (text[..end].to_owned(), true)
}

fn build_snippet(body: &str, query: &str) -> String {
    let q_lower = query.to_lowercase();
    for line in body.lines() {
        let trimmed = line.trim();
        if !trimmed.is_empty() && trimmed.to_lowercase().contains(&q_lower) {
            return truncate_utf8(trimmed, 160).0;
        }
    }
    truncate_utf8(body.trim(), 160).0
}

/// 在给定输入/输出流上运行常驻工作区级 MCP JSON-RPC 服务循环。
pub fn serve_workspace(
    db: &LocalRegistry,
    mut input: impl BufRead,
    mut out: impl Write,
) -> io::Result<()> {
    let mut session = WorkspaceSession::new();
    let handler = WorkspaceMcpHandler { db };
    let mut buf = Vec::new();
    loop {
        buf.clear();
        let read = (&mut input)
            .take(MAX_INPUT_LINE)
            .read_until(b'\n', &mut buf)?;
        if read == 0 {
            break;
        }
        if !buf.ends_with(b"\n") {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "MCP 输入行超过上限或缺少换行符",
            ));
        }
        let trimmed = buf.trim_ascii();
        if trimmed.is_empty() {
            continue;
        }
        let reply = match serde_json::from_slice::<Value>(trimmed) {
            Ok(msg) => session.handle(&msg, &handler),
            Err(_) => Some(json!({
                "jsonrpc": "2.0",
                "id": null,
                "error": { "code": -32700, "message": "Parse error" },
            })),
        };
        if let Some(resp) = reply {
            let mut bytes = serde_json::to_vec(&resp)?;
            if bytes.len() > MAX_OUTPUT_LINE {
                bytes = serde_json::to_vec(&json!({
                    "jsonrpc": "2.0",
                    "id": resp["id"],
                    "error": { "code": -32000, "message": "Response exceeds size limit" },
                }))?;
            }
            bytes.push(b'\n');
            out.write_all(&bytes)?;
            out.flush()?;
        }
    }
    Ok(())
}

/// 无窗口常驻工作区级 MCP 标准输入输出入口（`--mcp-workspace`）。
pub fn workspace_stdio() -> io::Result<()> {
    let db = LocalRegistry::for_user()?;
    let stdin = io::stdin();
    let stdout = io::stdout();
    serve_workspace(&db, BufReader::new(stdin.lock()), stdout.lock())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::identity;
    use gitspace_application::Registration;
    use gitspace_domain::{DirectoryIdentity, RepoKey};
    use std::process::Command;

    fn run_git(dir: &Path, args: &[&str]) -> io::Result<()> {
        let out = Command::new("git")
            .args(args)
            .current_dir(dir)
            .env("GIT_AUTHOR_NAME", "tester")
            .env("GIT_AUTHOR_EMAIL", "tester@example.com")
            .env("GIT_COMMITTER_NAME", "tester")
            .env("GIT_COMMITTER_EMAIL", "tester@example.com")
            .output()?;
        if !out.status.success() {
            return Err(io::Error::other(format!(
                "git {:?} failed: {}",
                args,
                String::from_utf8_lossy(&out.stderr)
            )));
        }
        Ok(())
    }

    fn send(db: &LocalRegistry, reqs: &[Value]) -> io::Result<Vec<Value>> {
        let mut input = String::new();
        for r in reqs {
            input.push_str(&serde_json::to_string(r)?);
            input.push('\n');
        }
        let mut output = Vec::new();
        serve_workspace(db, io::Cursor::new(input.as_bytes()), &mut output)?;
        let text = String::from_utf8(output).map_err(io::Error::other)?;
        text.lines()
            .filter(|l| !l.trim().is_empty())
            .map(|l| serde_json::from_str::<Value>(l).map_err(io::Error::other))
            .collect()
    }

    fn call_payload(resp: &Value) -> Result<Value, String> {
        if resp["result"]["isError"].as_bool() == Some(true) {
            return Err(resp["result"]["content"][0]["text"]
                .as_str()
                .unwrap_or("unknown error")
                .to_owned());
        }
        let txt = resp["result"]["content"][0]["text"]
            .as_str()
            .ok_or_else(|| "missing content text".to_owned())?;
        serde_json::from_str(txt).map_err(|e| e.to_string())
    }

    #[test]
    fn full_workspace_mcp_lifecycle_on_temp_git_repo() -> io::Result<()> {
        let temp = tempfile::tempdir()?;
        let data_dir = temp.path().join("data");
        let ws_dir = temp.path().join("DemoWS");
        fs::create_dir_all(&ws_dir)?;
        let ws_canon = ws_dir.canonicalize()?;

        run_git(&ws_canon, &["init", "-b", "main"])?;
        fs::write(ws_canon.join("README.md"), "# DemoWS\n\n架构说明文档\n")?;
        run_git(&ws_canon, &["add", "README.md"])?;
        run_git(&ws_canon, &["commit", "-m", "init"])?;

        let db = LocalRegistry::at(data_dir);
        let ws_key = WorkspaceKey(Uuid::new_v4());
        let common: DirectoryIdentity = identity(&ws_canon.join(".git"))?;
        let co = CheckoutIdentity {
            repo: RepoKey {
                workspace: ws_key,
                common: common.clone(),
            },
            git_dir: ws_canon.join(".git"),
            relative_path: PathBuf::from("."),
        };
        let entry = WorkspaceRef {
            key: ws_key,
            root: identity(&ws_canon)?,
            version: Uuid::new_v4(),
        };
        let profile = Registration {
            workspace: entry.clone(),
            repositories: vec![co],
        };
        let before = db.load()?;
        let mut next = before.clone();
        next.active = Some(ws_key);
        next.workspaces.push(entry.clone());
        db.publish(&before, &next, Some(&profile))?;

        let VaultStatus::Proposed(plan) = db.inspect_vault(&entry)? else {
            return Err(io::Error::other("expected proposed vault"));
        };
        let _vault = db.enable_vault(plan)?;

        let replies = send(
            &db,
            &[
                json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"test","version":"1"}}}),
                json!({"jsonrpc":"2.0","method":"notifications/initialized"}),
                json!({"jsonrpc":"2.0","id":2,"method":"tools/list"}),
                json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"workspace_list","arguments":{}}}),
                json!({"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"workspace_overview","arguments":{}}}),
                json!({"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"requirement_create","arguments":{"id":"REQ-20261220-101","title":"MCP自测需求","body":"验证创建需求文档","state":"active"}}}),
                json!({"jsonrpc":"2.0","id":6,"method":"tools/call","params":{"name":"requirement_list","arguments":{"state":"active"}}}),
                json!({"jsonrpc":"2.0","id":7,"method":"tools/call","params":{"name":"requirement_get","arguments":{"id":"REQ-20261220-101"}}}),
                json!({"jsonrpc":"2.0","id":8,"method":"tools/call","params":{"name":"requirement_set_state","arguments":{"id":"REQ-20261220-101","state":"review"}}}),
                json!({"jsonrpc":"2.0","id":9,"method":"tools/call","params":{"name":"doc_upsert","arguments":{"id":"KNOW-001","title":"协议笔记","body":"常驻 MCP 说明"}}}),
                json!({"jsonrpc":"2.0","id":10,"method":"tools/call","params":{"name":"doc_upsert","arguments":{"id":"KNOW-001","title":"协议笔记","body":"常驻 MCP 已更新说明"}}}),
                json!({"jsonrpc":"2.0","id":11,"method":"tools/call","params":{"name":"doc_search","arguments":{"query":"MCP"}}}),
                json!({"jsonrpc":"2.0","id":12,"method":"tools/call","params":{"name":"doc_read","arguments":{"id_or_path":"KNOW-001"}}}),
                json!({"jsonrpc":"2.0","id":13,"method":"tools/call","params":{"name":"worktree_create","arguments":{"req_id":"REQ-20261220-101","slug":"mcp_smoke"}}}),
                json!({"jsonrpc":"2.0","id":14,"method":"tools/call","params":{"name":"worktree_create","arguments":{"req_id":"REQ-20261220-101","slug":"mcp_smoke"}}}),
                json!({"jsonrpc":"2.0","id":15,"method":"tools/call","params":{"name":"worktree_list","arguments":{}}}),
                json!({"jsonrpc":"2.0","id":16,"method":"tools/call","params":{"name":"repo_status","arguments":{"repo":"."}}}),
                json!({"jsonrpc":"2.0","id":17,"method":"tools/call","params":{"name":"workspace_overview","arguments":{"workspace":"not-registered"}}}),
                json!({"jsonrpc":"2.0","id":18,"method":"tools/call","params":{"name":"doc_upsert","arguments":{"id":"@project/README.md","title":"hack","body":"nope"}}}),
            ],
        )?;

        assert_eq!(replies.len(), 18);
        assert_eq!(
            replies[1]["result"]["tools"].as_array().map(Vec::len),
            Some(30)
        );

        let ws_list = call_payload(&replies[2]).map_err(io::Error::other)?;
        assert_eq!(ws_list["total"], 1);

        let created = call_payload(&replies[4]).map_err(io::Error::other)?;
        assert_eq!(created["id"], "REQ-20261220-101");
        assert_eq!(created["state"], "active");

        let req_list = call_payload(&replies[5]).map_err(io::Error::other)?;
        assert_eq!(req_list["total"], 1);

        let req_get = call_payload(&replies[6]).map_err(io::Error::other)?;
        assert_eq!(req_get["state"], "active");

        let set_st = call_payload(&replies[7]).map_err(io::Error::other)?;
        assert_eq!(set_st["state"], "review");

        let doc_create = call_payload(&replies[8]).map_err(io::Error::other)?;
        assert_eq!(doc_create["action"], "created");
        let doc_update = call_payload(&replies[9]).map_err(io::Error::other)?;
        assert_eq!(doc_update["action"], "updated");

        let search = call_payload(&replies[10]).map_err(io::Error::other)?;
        assert!(search["total"].as_u64().unwrap_or(0) >= 1);

        let read = call_payload(&replies[11]).map_err(io::Error::other)?;
        assert!(read["body"].as_str().unwrap_or("").contains("已更新"));

        let wt1 = call_payload(&replies[12]).map_err(io::Error::other)?;
        assert_eq!(wt1["reused"], false);
        assert_eq!(wt1["branch"], "task/REQ-20261220-101__mcp_smoke");

        let wt2 = call_payload(&replies[13]).map_err(io::Error::other)?;
        assert_eq!(wt2["reused"], true);

        let wt_list = call_payload(&replies[14]).map_err(io::Error::other)?;
        assert_eq!(wt_list["total"], 2);

        let status = call_payload(&replies[15]).map_err(io::Error::other)?;
        assert_eq!(status["branch"], "main");

        // 未登记工作区与 @project 写入均须被拒绝
        assert!(call_payload(&replies[16]).is_err());
        assert!(call_payload(&replies[17]).is_err());

        // 验证写入审计已落盘
        let audit = db.mcp_history(ws_key)?;
        assert!(
            audit
                .iter()
                .any(|e| e.command == "requirement_create" && e.state == "ok")
        );
        assert!(
            audit
                .iter()
                .any(|e| e.command == "requirement_set_state" && e.state == "ok")
        );
        assert!(
            audit
                .iter()
                .any(|e| e.command == "doc_upsert" && e.state == "ok")
        );
        assert!(
            audit
                .iter()
                .any(|e| e.command == "worktree_create" && e.state == "ok")
        );

        Ok(())
    }

    #[test]
    fn mcp_enforces_zh_short_slug_and_allows_non_active_workspace() -> io::Result<()> {
        let temp = tempfile::tempdir()?;
        let data_dir = temp.path().join("data");
        let ws_a_dir = temp.path().join("AlphaWS");
        let ws_b_dir = temp.path().join("BetaWS");
        fs::create_dir_all(&ws_a_dir)?;
        fs::create_dir_all(&ws_b_dir)?;
        let ws_a = ws_a_dir.canonicalize()?;
        let ws_b = ws_b_dir.canonicalize()?;
        run_git(&ws_a, &["init", "-b", "main"])?;
        fs::write(ws_a.join("README.md"), "# AlphaWS\n")?;
        run_git(&ws_a, &["add", "README.md"])?;
        run_git(&ws_a, &["commit", "-m", "init"])?;
        run_git(&ws_b, &["init", "-b", "main"])?;
        fs::write(ws_b.join("README.md"), "# BetaWS\n")?;
        run_git(&ws_b, &["add", "README.md"])?;
        run_git(&ws_b, &["commit", "-m", "init"])?;

        let db = LocalRegistry::at(data_dir);
        let key_a = WorkspaceKey(Uuid::new_v4());
        let key_b = WorkspaceKey(Uuid::new_v4());
        let entry_a = WorkspaceRef {
            key: key_a,
            root: identity(&ws_a)?,
            version: Uuid::new_v4(),
        };
        let entry_b = WorkspaceRef {
            key: key_b,
            root: identity(&ws_b)?,
            version: Uuid::new_v4(),
        };
        let co_a = CheckoutIdentity {
            repo: RepoKey {
                workspace: key_a,
                common: identity(&ws_a.join(".git"))?,
            },
            git_dir: ws_a.join(".git"),
            relative_path: PathBuf::from("."),
        };
        let co_b = CheckoutIdentity {
            repo: RepoKey {
                workspace: key_b,
                common: identity(&ws_b.join(".git"))?,
            },
            git_dir: ws_b.join(".git"),
            relative_path: PathBuf::from("."),
        };
        let before = db.load()?;
        let mut next_a = before.clone();
        next_a.active = Some(key_a);
        next_a.workspaces.push(entry_a.clone());
        db.publish(
            &before,
            &next_a,
            Some(&Registration {
                workspace: entry_a.clone(),
                repositories: vec![co_a],
            }),
        )?;
        let before2 = db.load()?;
        let mut next_b = before2.clone();
        next_b.active = Some(key_b);
        next_b.workspaces.push(entry_b.clone());
        db.publish(
            &before2,
            &next_b,
            Some(&Registration {
                workspace: entry_b.clone(),
                repositories: vec![co_b],
            }),
        )?;
        let VaultStatus::Proposed(plan) = db.scoped(entry_a.clone()).inspect_vault(&entry_a)?
        else {
            return Err(io::Error::other("expected proposed vault"));
        };
        let _vault = db.scoped(entry_a.clone()).enable_vault(plan)?;

        // 配置 AlphaWS 策略草稿为强制简短中文（上限 10 字）与 feature/{id}__{slug}
        let mut pol = Policy::default();
        pol.workspace.insert(
            "task.slug_style".into(),
            Override::Set(vec!["zh_short".into()]),
        );
        pol.workspace.insert(
            "task.slug_max_chars".into(),
            Override::Set(vec!["10".into()]),
        );
        pol.workspace.insert(
            "task.branch".into(),
            Override::Set(vec!["feature/{id}__{slug}".into()]),
        );
        pol.workspace.insert(
            "task.path".into(),
            Override::Set(vec![".worktrees/{id}__{slug}".into()]),
        );
        db.save_policy_draft_text(key_a, &LocalRegistry::format_policy(&pol))?;

        let replies = send(
            &db,
            &[
                json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"test","version":"1"}}}),
                json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"requirement_create","arguments":{"workspace":"AlphaWS","id":"REQ-20261220-201","title":"工作树简述强校验，支持配置","slug":"cicd-upgrade","body":"验证"}}}),
                json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"requirement_create","arguments":{"workspace":"AlphaWS","id":"REQ-20261220-201","title":"工作树简述强校验，支持配置","body":"验证"}}}),
                json!({"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"worktree_create","arguments":{"workspace":"AlphaWS","req_id":"REQ-20261220-201","slug":"cicd-upgrade"}}}),
                json!({"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"worktree_create","arguments":{"workspace":"AlphaWS","req_id":"REQ-20261220-201","slug":"超过十个字上限的中文需求简称"}}}),
                json!({"jsonrpc":"2.0","id":6,"method":"tools/call","params":{"name":"worktree_create","arguments":{"workspace":"AlphaWS","req_id":"REQ-20261220-201"}}}),
                json!({"jsonrpc":"2.0","id":7,"method":"tools/call","params":{"name":"worktree_list","arguments":{"workspace":"AlphaWS"}}}),
                json!({"jsonrpc":"2.0","id":8,"method":"tools/call","params":{"name":"repo_status","arguments":{"workspace":"AlphaWS","repo":"."}}}),
            ],
        )?;

        assert_eq!(replies[1]["result"]["isError"], true);
        assert!(
            replies[1]["result"]["content"][0]["text"]
                .as_str()
                .unwrap_or("")
                .contains("不含中文")
        );
        let created = call_payload(&replies[2]).map_err(io::Error::other)?;
        assert_eq!(created["slug"], "工作树简述强校验");
        assert_eq!(replies[3]["result"]["isError"], true);
        assert!(
            replies[3]["result"]["content"][0]["text"]
                .as_str()
                .unwrap_or("")
                .contains("重新生成")
        );
        assert_eq!(replies[4]["result"]["isError"], true);
        assert!(
            replies[4]["result"]["content"][0]["text"]
                .as_str()
                .unwrap_or("")
                .contains("不超过 10 字")
        );
        let wt = call_payload(&replies[5]).map_err(io::Error::other)?;
        assert_eq!(wt["slug"], "工作树简述强校验");
        assert_eq!(wt["branch"], "feature/REQ-20261220-201__工作树简述强校验");
        assert_eq!(wt["reused"], false);
        let wt_list = call_payload(&replies[6]).map_err(io::Error::other)?;
        assert_eq!(wt_list["total"], 2);
        let status = call_payload(&replies[7]).map_err(io::Error::other)?;
        assert_eq!(status["branch"], "main");
        Ok(())
    }

    #[test]
    fn mcp_ops_command_list_upsert_run_and_guards() -> io::Result<()> {
        let temp = tempfile::tempdir()?;
        let data_dir = temp.path().join("data");
        let ws_dir = temp.path().join("OpsWS");
        fs::create_dir_all(&ws_dir)?;
        let ws_canon = ws_dir.canonicalize()?;

        run_git(&ws_canon, &["init", "-b", "main"])?;
        fs::write(ws_canon.join("README.md"), "# OpsWS\n")?;
        run_git(&ws_canon, &["add", "README.md"])?;
        run_git(&ws_canon, &["commit", "-m", "init"])?;

        // 创建一条独立工作树，验证在非主检出目录执行命令
        let wt_dir = ws_canon.join(".worktrees").join("REQ-20261221-901__smoke");
        fs::create_dir_all(wt_dir.parent().unwrap_or(&ws_canon))?;
        run_git(
            &ws_canon,
            &[
                "worktree",
                "add",
                "-b",
                "task/REQ-20261221-901__smoke",
                &wt_dir.display().to_string(),
                "main",
            ],
        )?;

        let db = LocalRegistry::at(data_dir);
        let ws_key = WorkspaceKey(Uuid::new_v4());
        let common = identity(&ws_canon.join(".git"))?;
        let co = CheckoutIdentity {
            repo: RepoKey {
                workspace: ws_key,
                common,
            },
            git_dir: ws_canon.join(".git"),
            relative_path: PathBuf::from("."),
        };
        let entry = WorkspaceRef {
            key: ws_key,
            root: identity(&ws_canon)?,
            version: Uuid::new_v4(),
        };
        let before = db.load()?;
        let mut next = before.clone();
        next.active = Some(ws_key);
        next.workspaces.push(entry.clone());
        db.publish(
            &before,
            &next,
            Some(&Registration {
                workspace: entry,
                repositories: vec![co],
            }),
        )?;

        let outside_dir = temp.path().join("outside");
        fs::create_dir_all(&outside_dir)?;

        let replies = send(
            &db,
            &[
                json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"test","version":"1"}}}),
                // 2. 新增 compile 命令
                json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"ops_command_upsert","arguments":{"name":"smoke_build","kind":"compile","args":["printf","ok-v1"]}}}),
                // 3. 编辑同一命令
                json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"ops_command_upsert","arguments":{"name":"smoke_build","kind":"compile","args":["printf","ok-v2"]}}}),
                // 4. 新增 check 命令（用于测试人工验收保护拦截）
                json!({"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"ops_command_upsert","arguments":{"name":"smoke_check","kind":"check","args":["printf","chk"]}}}),
                // 5. 新增 service 命令（用于测试长驻进程拦截）
                json!({"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"ops_command_upsert","arguments":{"name":"dev_srv","kind":"service","args":["printf","srv"]}}}),
                // 6. 拒绝禁用 shell 包装器
                json!({"jsonrpc":"2.0","id":6,"method":"tools/call","params":{"name":"ops_command_upsert","arguments":{"name":"bad_sh","kind":"check","args":["bash","-c","echo hi"]}}}),
                // 7. 列出命令
                json!({"jsonrpc":"2.0","id":7,"method":"tools/call","params":{"name":"ops_command_list","arguments":{}}}),
                // 8. 主检出执行
                json!({"jsonrpc":"2.0","id":8,"method":"tools/call","params":{"name":"ops_command_run","arguments":{"key":"job.smoke_build"}}}),
                // 9. 工作树内执行
                json!({"jsonrpc":"2.0","id":9,"method":"tools/call","params":{"name":"ops_command_run","arguments":{"key":"smoke_build","worktree_path":wt_dir.display().to_string()}}}),
                // 10. 拒绝工作区外路径
                json!({"jsonrpc":"2.0","id":10,"method":"tools/call","params":{"name":"ops_command_run","arguments":{"key":"job.smoke_build","worktree_path":outside_dir.display().to_string()}}}),
                // 11. 拒绝 service 长驻命令
                json!({"jsonrpc":"2.0","id":11,"method":"tools/call","params":{"name":"ops_command_run","arguments":{"key":"service.dev_srv"}}}),
            ],
        )?;

        let created = call_payload(&replies[1]).map_err(io::Error::other)?;
        assert_eq!(created["action"], "created");
        assert_eq!(created["policy_key"], "job.smoke_build");
        let updated = call_payload(&replies[2]).map_err(io::Error::other)?;
        assert_eq!(updated["action"], "updated");
        assert!(call_payload(&replies[3]).is_ok());
        assert!(call_payload(&replies[4]).is_ok());
        // 禁止 bash
        assert!(call_payload(&replies[5]).is_err());

        let listed = call_payload(&replies[6]).map_err(io::Error::other)?;
        assert_eq!(
            listed["repos"][0]["commands"].as_array().map(Vec::len),
            Some(3)
        );

        let run_primary = call_payload(&replies[7]).map_err(io::Error::other)?;
        assert_eq!(run_primary["passed"], true);
        assert_eq!(run_primary["is_primary"], true);
        assert_eq!(run_primary["output"], "ok-v2");

        let run_wt = call_payload(&replies[8]).map_err(io::Error::other)?;
        assert_eq!(run_wt["passed"], true);
        assert_eq!(run_wt["is_primary"], false);
        assert_eq!(run_wt["output"], "ok-v2");

        // 拒绝工作区外路径与 service 命令
        assert!(call_payload(&replies[9]).is_err());
        assert!(call_payload(&replies[10]).is_err());

        // 开启人工验收保护：允许 compile，拦截 check
        db.protect_acceptance(ws_key, false)?;
        let guard_replies = send(
            &db,
            &[
                json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"test","version":"1"}}}),
                json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"ops_command_run","arguments":{"key":"job.smoke_build"}}}),
                json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"ops_command_run","arguments":{"key":"job.smoke_check"}}}),
                json!({"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"ops_command_set_state","arguments":{"key":"smoke_build","action":"disable"}}}),
                json!({"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"ops_command_run","arguments":{"key":"job.smoke_build"}}}),
                json!({"jsonrpc":"2.0","id":6,"method":"tools/call","params":{"name":"ops_command_set_state","arguments":{"key":"job.smoke_build","action":"reset"}}}),
            ],
        )?;
        assert_eq!(
            call_payload(&guard_replies[1]).map_err(io::Error::other)?["passed"],
            true
        );
        assert!(call_payload(&guard_replies[2]).is_err());
        assert_eq!(
            call_payload(&guard_replies[3]).map_err(io::Error::other)?["action"],
            "disable"
        );
        assert!(call_payload(&guard_replies[4]).is_err());
        let reset = call_payload(&guard_replies[5]).map_err(io::Error::other)?;
        assert_eq!(reset["action"], "reset");
        assert_eq!(reset["changed"], true);

        // 验证三项写工具均记录审计
        let audit = db.mcp_history(ws_key)?;
        assert!(
            audit
                .iter()
                .any(|e| e.command == "ops_command_upsert" && e.state == "ok")
        );
        assert!(
            audit
                .iter()
                .any(|e| e.command == "ops_command_set_state" && e.state == "ok")
        );
        assert!(
            audit
                .iter()
                .any(|e| e.command == "ops_command_run" && e.state == "ok")
        );
        Ok(())
    }

    #[test]
    fn mcp_session_docs_numbering_scripts_and_extra_dirs() -> io::Result<()> {
        let temp = tempfile::tempdir()?;
        let data_dir = temp.path().join("data");
        let ws_dir = temp.path().join("DocsWS");
        fs::create_dir_all(&ws_dir)?;
        let ws_canon = ws_dir.canonicalize()?;

        run_git(&ws_canon, &["init", "-b", "main"])?;
        fs::write(ws_canon.join("README.md"), "# DocsWS\n")?;
        run_git(&ws_canon, &["add", "README.md"])?;
        run_git(&ws_canon, &["commit", "-m", "init"])?;

        // 创建工作区内额外脚本目录
        let extra_sql = ws_canon.join("sql-scripts");
        fs::create_dir_all(&extra_sql)?;
        fs::write(extra_sql.join("00-seed.sql"), "SELECT 'seed';\n")?;

        let db = LocalRegistry::at(data_dir);
        let ws_key = WorkspaceKey(Uuid::new_v4());
        let co = CheckoutIdentity {
            repo: RepoKey {
                workspace: ws_key,
                common: identity(&ws_canon.join(".git"))?,
            },
            git_dir: ws_canon.join(".git"),
            relative_path: PathBuf::from("."),
        };
        let entry = WorkspaceRef {
            key: ws_key,
            root: identity(&ws_canon)?,
            version: Uuid::new_v4(),
        };
        let before = db.load()?;
        let mut next = before.clone();
        next.active = Some(ws_key);
        next.workspaces.push(entry.clone());
        db.publish(
            &before,
            &next,
            Some(&Registration {
                workspace: entry.clone(),
                repositories: vec![co],
            }),
        )?;
        let VaultStatus::Proposed(plan) = db.inspect_vault(&entry)? else {
            return Err(io::Error::other("expected proposed vault"));
        };
        let _vault = db.enable_vault(plan)?;

        // 配置 extra_dirs（只读）与自定义编号
        db.mutate_document_layout(ws_key, |layout| {
            layout
                .extra_dirs
                .push(gitspace_domain::documents::ExtraDocDir {
                    id: "sql_repo".into(),
                    label: "SQL脚本".into(),
                    path: "sql-scripts".into(),
                    writable: false,
                    visible: true,
                    extensions: vec!["sql".into()],
                });
            Ok(())
        })?;

        let replies = send(
            &db,
            &[
                json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"test","version":"1"}}}),
                json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"doc_config_get","arguments":{}}}),
                json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"requirement_create","arguments":{"id":"REQ-20261221-010","title":"会话目录化验证","body":"测试会话目录"}}}),
                json!({"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"requirement_doc_upsert","arguments":{"req_id":"REQ-20261221-010","name":"调研分析","content":"第一篇调研","link_from_primary":true}}}),
                json!({"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"requirement_doc_upsert","arguments":{"req_id":"REQ-20261221-010","name":"存量清理","extension":"sql","content":"-- 关联 [[REQ-20261221-010]]\nSELECT 1;\n","link_from_primary":true}}}),
                json!({"jsonrpc":"2.0","id":6,"method":"tools/call","params":{"name":"requirement_doc_upsert","arguments":{"req_id":"REQ-20261221-010","name":"存量清理","extension":"sql","content":"-- 关联 [[REQ-20261221-010]]\nSELECT 2;\n"}}}),
                json!({"jsonrpc":"2.0","id":7,"method":"tools/call","params":{"name":"requirement_doc_list","arguments":{"req_id":"REQ-20261221-010"}}}),
                json!({"jsonrpc":"2.0","id":8,"method":"tools/call","params":{"name":"doc_search","arguments":{"query":"SELECT 2","format":"script","req_id":"REQ-20261221-010"}}}),
                json!({"jsonrpc":"2.0","id":9,"method":"tools/call","params":{"name":"doc_upsert","arguments":{"id":"try_ro","title":"ro","extension":"sql","dir":"@extra/sql_repo","body":"SELECT 3;"}}}),
                json!({"jsonrpc":"2.0","id":10,"method":"tools/call","params":{"name":"doc_read","arguments":{"id_or_path":"@extra/sql_repo/00-seed.sql"}}}),
            ],
        )?;

        let cfg = call_payload(&replies[1]).map_err(io::Error::other)?;
        assert_eq!(cfg["layout"]["session_docs"]["number_width"], 2);
        assert_eq!(
            cfg["layout"]["extra_dirs"].as_array().map(Vec::len),
            Some(1)
        );

        assert!(call_payload(&replies[2]).is_ok());

        let doc1 = call_payload(&replies[3]).map_err(io::Error::other)?;
        assert_eq!(doc1["action"], "created");
        assert!(
            doc1["path"]
                .as_str()
                .unwrap_or("")
                .ends_with("01-调研分析.md")
        );
        assert_eq!(doc1["linked_from_primary"], true);

        let sql1 = call_payload(&replies[4]).map_err(io::Error::other)?;
        assert_eq!(sql1["action"], "created");
        assert_eq!(sql1["format"], "script");
        assert!(
            sql1["path"]
                .as_str()
                .unwrap_or("")
                .ends_with("02-存量清理.sql")
        );

        let sql2 = call_payload(&replies[5]).map_err(io::Error::other)?;
        assert_eq!(sql2["action"], "updated");

        let list = call_payload(&replies[6]).map_err(io::Error::other)?;
        assert_eq!(list["total"], 3);
        assert_eq!(list["next_seq"], 3);

        let search = call_payload(&replies[7]).map_err(io::Error::other)?;
        assert_eq!(search["total"], 1);
        assert_eq!(search["results"][0]["format"], "script");

        // 只读 extra_dirs 必须拒绝写入，但允许读取
        assert!(call_payload(&replies[8]).is_err());
        let ro_seed = call_payload(&replies[9]).map_err(io::Error::other)?;
        assert_eq!(ro_seed["readonly"], true);
        assert!(ro_seed["body"].as_str().unwrap_or("").contains("seed"));

        // 验证脚本文件内容原样保存，无 YAML 或 H1 污染
        let sql_disk = PathBuf::from(sql2["disk_path"].as_str().unwrap_or(""));
        let sql_raw = fs::read_to_string(&sql_disk)?;
        assert!(sql_raw.starts_with("-- 关联"));
        assert!(!sql_raw.contains("schema_version"));
        Ok(())
    }

    /// 验证 `requirement_plan_draft` 仅写入待人工确认草案、支持幂等更新且绝不自批 `vault.approved`。
    #[test]
    fn mcp_requirement_plan_draft_persists_without_self_approval() -> io::Result<()> {
        let tmp = tempfile::tempdir()?;
        let root = tmp.path().canonicalize()?;
        let db = LocalRegistry::at(root.join("registry"));
        let ws = root.join("ws");
        let backend = ws.join("backend");
        let web = ws.join("web");
        fs::create_dir_all(&backend)?;
        fs::create_dir_all(&web)?;
        for repo in [&backend, &web] {
            let status = std::process::Command::new("git")
                .args(["init", "-b", "main"])
                .current_dir(repo)
                .status()?;
            assert!(status.success());
        }
        let ws_key = WorkspaceKey(Uuid::new_v4());
        let entry = WorkspaceRef {
            key: ws_key,
            root: crate::identity(&ws)?,
            version: Uuid::new_v4(),
        };
        let profile = gitspace_application::Registration {
            workspace: entry.clone(),
            repositories: vec![
                CheckoutIdentity {
                    repo: gitspace_domain::RepoKey {
                        workspace: ws_key,
                        common: crate::identity(&backend.join(".git"))?,
                    },
                    git_dir: backend.join(".git"),
                    relative_path: "backend".into(),
                },
                CheckoutIdentity {
                    repo: gitspace_domain::RepoKey {
                        workspace: ws_key,
                        common: crate::identity(&web.join(".git"))?,
                    },
                    git_dir: web.join(".git"),
                    relative_path: "web".into(),
                },
            ],
        };
        let catalog = gitspace_application::Catalog {
            active: Some(ws_key),
            workspaces: vec![entry.clone()],
        };
        db.publish(
            &gitspace_application::Catalog::default(),
            &catalog,
            Some(&profile),
        )?;
        let plan = match db.inspect_vault(&entry)? {
            VaultStatus::Proposed(p) => p,
            VaultStatus::Ready(_) => return Err(io::Error::other("预期尚未初始化文档库")),
        };
        let vault = db.enable_vault(plan)?;

        let init_msg = json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"t","version":"1"}}});
        let create_req = json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"requirement_create","arguments":{"title":"跨仓立项测试","slug":"立项测试","state":"active","body":"跨仓诉求"}}});
        let first_lines = send(&db, &[init_msg.clone(), create_req])?;
        let created = call_payload(&first_lines[1]).map_err(io::Error::other)?;
        let req_id = created["id"].as_str().unwrap_or("").to_owned();
        assert!(!req_id.is_empty());

        let d1_msg = json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"requirement_plan_draft","arguments":{"req_id":req_id,"repos":["backend: 新增接口","web: 对接页面"]}}});
        let d2_msg = json!({"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"requirement_plan_draft","arguments":{"req_id":req_id,"repos":["backend: 补充单测"]}}});
        let d_bad = json!({"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"requirement_plan_draft","arguments":{"req_id":req_id,"repos":["nonexistent: bad"]}}});
        let lines2 = send(&db, &[init_msg, d1_msg, d2_msg, d_bad])?;
        let r1 = call_payload(&lines2[1]).map_err(io::Error::other)?;
        assert_eq!(r1["action"], "created");
        assert_eq!(r1["status"], "draft_pending_human_confirmation");
        assert_eq!(r1["repos"].as_array().map(Vec::len), Some(2));
        let r2 = call_payload(&lines2[2]).map_err(io::Error::other)?;
        assert_eq!(r2["action"], "updated");
        assert_eq!(r2["draft_token"], r1["draft_token"]);
        assert_eq!(r2["repos"].as_array().map(Vec::len), Some(1));
        assert!(call_payload(&lines2[3]).is_err());

        // 绝不签发审批收据或篡改原文为已立项
        let book = vault.notebook()?;
        assert_eq!(book.drafts.len(), 1);
        let shelf = vault.refresh(None, false)?;
        let page = &shelf.library.pages[&req_id];
        assert!(page.document.project.is_none());
        assert!(!gitspace_application::work::WorkStore::approved(
            &vault, page
        )?);
        Ok(())
    }

    #[test]
    fn mcp_handoff_assets_git_and_cicd_tools() -> io::Result<()> {
        let temp = tempfile::tempdir()?;
        let ws = temp.path().join("ws");
        fs::create_dir_all(&ws)?;
        let ws = ws.canonicalize()?;
        let repo = ws.join("app");
        fs::create_dir_all(&repo)?;
        run_git(&repo, &["init", "-b", "main"])?;
        run_git(&repo, &["config", "user.email", "t@example.com"])?;
        run_git(&repo, &["config", "user.name", "Tester"])?;
        fs::write(repo.join("README.md"), "# Demo\n")?;
        run_git(&repo, &["add", "."])?;
        run_git(&repo, &["commit", "-m", "feat: initial"])?;
        fs::write(repo.join("README.md"), "# Demo\nupdated\n")?;

        let db = LocalRegistry::at(temp.path().join("data"));
        let ws_key = WorkspaceKey(Uuid::new_v4());
        let entry = WorkspaceRef {
            key: ws_key,
            root: crate::identity(&ws)?,
            version: Uuid::new_v4(),
        };
        let profile = gitspace_application::Registration {
            workspace: entry.clone(),
            repositories: vec![CheckoutIdentity {
                repo: gitspace_domain::RepoKey {
                    workspace: ws_key,
                    common: crate::identity(&repo.join(".git"))?,
                },
                git_dir: repo.join(".git"),
                relative_path: "app".into(),
            }],
        };
        let catalog = gitspace_application::Catalog {
            active: Some(ws_key),
            workspaces: vec![entry.clone()],
        };
        db.publish(
            &gitspace_application::Catalog::default(),
            &catalog,
            Some(&profile),
        )?;
        let plan = match db.inspect_vault(&entry)? {
            VaultStatus::Proposed(p) => p,
            VaultStatus::Ready(_) => return Err(io::Error::other("预期尚未初始化文档库")),
        };
        let _vault = db.enable_vault(plan)?;

        // 构造含敏感密码的 `.conf` 与 ANSI 日志，验证 `cicd_status` 不泄露密码且 `cicd_run_logs` 脱敏去 ANSI。
        let secret_pw = "SUPER_SECRET_PW_987";
        let conf_path = temp.path().join("deploy.conf");
        fs::write(
            &conf_path,
            format!(
                "TEST_SERVER_HOST=127.0.0.1\nTEST_SERVER_USER=deploy\nTEST_SERVER_PASSWORD={secret_pw}\n"
            ),
        )?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&conf_path, fs::Permissions::from_mode(0o600))?;
        }
        let log_dir = db.cicd_log_root(ws_key);
        fs::create_dir_all(&log_dir)?;
        let log_file = log_dir.join("run-1.log");
        fs::write(&log_file, format!("\x1b[32mOK\x1b[0m pw={secret_pw}\n"))?;
        let mut cfg = crate::cicd::CicdWorkspaceConfig::default();
        cfg.environments[0].config_path = Some(conf_path.display().to_string());
        db.save_cicd_config(ws_key, &cfg)?;
        let rec = crate::cicd::CicdRunRecord {
            run_id: "run-1".into(),
            env_id: "test".into(),
            env_name: "测试环境".into(),
            mode: crate::cicd::CicdRunMode::BuildOnly,
            started_at: "2026-12-21 21:00:00".into(),
            passed: false,
            cancelled: false,
            targets: vec![],
            log_tail: vec![],
            run_log_path: Some(log_file.display().to_string()),
            log_dir: Some(log_dir.display().to_string()),
            artifact_dir: None,
        };
        db.append_cicd_run(ws_key, rec)?;

        let img = temp.path().join("shot.png");
        fs::write(&img, b"\x89PNG\r\n\x1a\nimg")?;

        let init_msg = json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"t","version":"1"}}});
        let create_req = json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"requirement_create","arguments":{"title":"新工具测试","slug":"新工具","state":"active","body":"测试"}}});
        let r_init = send(&db, &[init_msg.clone(), create_req])?;
        let created = call_payload(&r_init[1]).map_err(io::Error::other)?;
        let req_id = created["id"].as_str().unwrap_or("").to_owned();

        let calls = vec![
            init_msg,
            json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"requirement_handoff_compact","arguments":{"req_id":req_id,"goal":"完成 8 个 MCP 工具","completed":["handoff"],"decisions":[],"next_actions":["验证"]}}}),
            json!({"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"requirement_handoff_get","arguments":{"req_id":req_id}}}),
            json!({"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"requirement_asset_attach","arguments":{"req_id":req_id,"text":"原始说明","image_paths":[img.display().to_string()]}}}),
            json!({"jsonrpc":"2.0","id":6,"method":"tools/call","params":{"name":"git_sync_status","arguments":{}}}),
            json!({"jsonrpc":"2.0","id":7,"method":"tools/call","params":{"name":"git_diff_summary","arguments":{"repo":"app","staged":false}}}),
            json!({"jsonrpc":"2.0","id":8,"method":"tools/call","params":{"name":"git_log_recent","arguments":{"repo":"app","limit":5}}}),
            json!({"jsonrpc":"2.0","id":9,"method":"tools/call","params":{"name":"cicd_status","arguments":{}}}),
            json!({"jsonrpc":"2.0","id":10,"method":"tools/call","params":{"name":"cicd_run_logs","arguments":{"run_id":"run-1","kind":"summary","tail":50}}}),
        ];
        let replies = send(&db, &calls)?;
        let h_compact = call_payload(&replies[1]).map_err(io::Error::other)?;
        assert!(h_compact["handoff_lines"].as_u64().unwrap_or(999) <= 120);
        let h_get = call_payload(&replies[2]).map_err(io::Error::other)?;
        assert_eq!(h_get["exists"], true);
        let attached = call_payload(&replies[3]).map_err(io::Error::other)?;
        assert_eq!(attached["saved_assets"].as_array().map(Vec::len), Some(1));
        let sync = call_payload(&replies[4]).map_err(io::Error::other)?;
        assert_eq!(sync["repos"][0]["dirty_count"], 1);
        let diff = call_payload(&replies[5]).map_err(io::Error::other)?;
        assert_eq!(diff["total_files"], 1);
        let log = call_payload(&replies[6]).map_err(io::Error::other)?;
        assert_eq!(log["commits"].as_array().map(Vec::len), Some(1));
        let cicd_st = call_payload(&replies[7]).map_err(io::Error::other)?;
        assert!(!cicd_st.to_string().contains(secret_pw));
        let cicd_logs = call_payload(&replies[8]).map_err(io::Error::other)?;
        let log_str = cicd_logs["lines"].to_string();
        assert!(!log_str.contains(secret_pw), "secret leaked: {log_str}");
        assert!(!log_str.contains("\\u001b"), "ANSI leaked: {log_str}");
        assert!(log_str.contains("OK"));
        Ok(())
    }

    #[test]
    fn mcp_requirement_business_tags_create_filter_relate_and_update() -> io::Result<()> {
        let temp = tempfile::tempdir()?;
        let root = temp.path().join("ws");
        fs::create_dir_all(&root)?;
        let root = root.canonicalize()?;
        let app = root.join("app");
        fs::create_dir_all(&app)?;
        run_git(&app, &["init", "-b", "main"])?;
        run_git(&app, &["config", "user.email", "t@example.com"])?;
        run_git(&app, &["config", "user.name", "Tester"])?;
        fs::write(app.join("README.md"), "hello\n")?;
        run_git(&app, &["add", "."])?;
        run_git(&app, &["commit", "-m", "init"])?;

        let db = LocalRegistry::at(temp.path().join("native"));
        let ws_key = WorkspaceKey(Uuid::new_v4());
        let entry = WorkspaceRef {
            key: ws_key,
            root: crate::identity(&root)?,
            version: Uuid::new_v4(),
        };
        let profile = gitspace_application::Registration {
            workspace: entry.clone(),
            repositories: vec![CheckoutIdentity {
                repo: gitspace_domain::RepoKey {
                    workspace: ws_key,
                    common: crate::identity(&app.join(".git"))?,
                },
                git_dir: app.join(".git"),
                relative_path: "app".into(),
            }],
        };
        let catalog = gitspace_application::Catalog {
            active: Some(ws_key),
            workspaces: vec![entry.clone()],
        };
        db.publish(
            &gitspace_application::Catalog::default(),
            &catalog,
            Some(&profile),
        )?;
        let plan = match db.inspect_vault(&entry)? {
            VaultStatus::Proposed(p) => p,
            VaultStatus::Ready(_) => return Err(io::Error::other("预期尚未初始化文档库")),
        };
        let _vault = db.enable_vault(plan)?;
        let init_msg = json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"t","version":"1"}}});
        let replies = send(
            &db,
            &[
                init_msg,
                json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"requirement_create","arguments":{"title":"质检报工防重","slug":"质检防重","tags":["质检","报工"],"body":"内容一"}}}),
                json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"requirement_create","arguments":{"title":"质检看板筛选","slug":"质检看板","tags":["质检"],"body":"内容二"}}}),
                json!({"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"requirement_list","arguments":{"tag":"质检"}}}),
            ],
        )?;
        let c1 = call_payload(&replies[1]).map_err(io::Error::other)?;
        let c2 = call_payload(&replies[2]).map_err(io::Error::other)?;
        let r1_id = c1["id"].as_str().unwrap_or("").to_owned();
        let r2_id = c2["id"].as_str().unwrap_or("").to_owned();
        assert_eq!(c1["tags"], json!(["质检", "报工"]));
        let list = call_payload(&replies[3]).map_err(io::Error::other)?;
        assert_eq!(list["total"], 2);
        assert_eq!(list["available_tags"]["质检"], 2);
        assert_eq!(list["available_tags"]["报工"], 1);

        let init2 = json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"t","version":"1"}}});
        let replies2 = send(
            &db,
            &[
                init2,
                json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"requirement_get","arguments":{"id":r1_id}}}),
                json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"requirement_set_tags","arguments":{"id":r2_id,"tags":["库存","盘点"]}}}),
                json!({"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"requirement_list","arguments":{"tag":"库存"}}}),
            ],
        )?;
        let detail = call_payload(&replies2[1]).map_err(io::Error::other)?;
        assert_eq!(detail["related_by_tags"][0]["id"], r2_id);
        let upd = call_payload(&replies2[2]).map_err(io::Error::other)?;
        assert_eq!(upd["tags"], json!(["库存", "盘点"]));
        let inv = call_payload(&replies2[3]).map_err(io::Error::other)?;
        assert_eq!(inv["total"], 1);
        assert_eq!(inv["requirements"][0]["id"], r2_id);

        // 省略 tags 或传 null 必须被拒绝，不能误清空既有标签；空数组可显式清空。
        let init3 = json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"t","version":"1"}}});
        let replies3 = send(
            &db,
            &[
                init3,
                json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"requirement_set_tags","arguments":{"id":r2_id}}}),
                json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"requirement_set_tags","arguments":{"id":r2_id,"tags":null}}}),
                json!({"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"requirement_set_tags","arguments":{"id":r2_id,"tags":[]}}}),
            ],
        )?;
        assert_eq!(replies3[1]["result"]["isError"], true);
        assert_eq!(replies3[2]["result"]["isError"], true);
        let cleared = call_payload(&replies3[3]).map_err(io::Error::other)?;
        assert_eq!(cleared["tags"], json!([]));

        // 写工具应自动递增刷新信号；workspace_refresh 支持显式指定范围并拒绝非法范围。
        let before_write = db.load_refresh_signal(entry.key)?;
        assert!(before_write.as_ref().is_some_and(|s| s.seq >= 1));
        let prev_seq = before_write.map_or(0, |s| s.seq);

        let init4 = json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"t","version":"1"}}});
        let replies4 = send(
            &db,
            &[
                init4,
                json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"workspace_refresh","arguments":{"scopes":["git"],"repo":"app","reason":"code updated"}}}),
                json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"workspace_refresh","arguments":{"scopes":["invalid_scope"]}}}),
            ],
        )?;
        let refreshed = call_payload(&replies4[1]).map_err(io::Error::other)?;
        assert_eq!(refreshed["notified"], true);
        assert_eq!(refreshed["seq"], prev_seq + 1);
        assert_eq!(refreshed["scopes"], json!(["git"]));
        assert_eq!(refreshed["repo"], "app");
        assert_eq!(replies4[2]["result"]["isError"], true);
        Ok(())
    }
}
