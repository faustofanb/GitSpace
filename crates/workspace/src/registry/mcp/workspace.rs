//! 工作区级常驻 MCP 适配器与 stdio 服务端。
//! 复用既有 `LocalRegistry`、`LocalVault`、`LocalWorkspace`、`gitspace_git::trees` 与审计日志，
//! 不开放自动提交、推送、强推、合并或删分支。

mod checkpoints;
mod cicd;
mod documents;
mod git;
mod helpers;
mod ops;
mod requirements;
#[cfg(test)]
mod tests;

use crate::{LocalRegistry, VaultStatus, registry::documents::LocalVault};
use gitspace_application::{
    Registry, WorkspaceRef,
    documents::Library,
    mcp::workspace::{WorkspaceHandler, WorkspaceSession},
    policy::{PolicyStore, Source},
};
use gitspace_domain::{
    WorkspaceKey,
    discovery::Evidence,
    documents::Kind,
    policy::{Effective, Policy},
};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    io::{self, BufRead, BufReader, Read, Write},
    path::Path,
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
    pub(super) fn resolve_workspace(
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

    pub(super) fn load_effective_policy(
        &self,
        entry: &WorkspaceRef,
        repo_rel: &str,
    ) -> Result<(Policy, Effective), String> {
        self.resolve_effective_policy(entry, repo_rel, None, &[])
    }

    /// 统一按含全局默认层的四级策略求值（Fail-Closed：策略指针/草稿/全局层损坏一律阻断）。
    pub(super) fn resolve_effective_policy(
        &self,
        entry: &WorkspaceRef,
        repo_rel: &str,
        req_overrides: Option<&BTreeMap<String, gitspace_domain::discovery::Override>>,
        ceiling: &[gitspace_domain::policy::Operation],
    ) -> Result<(Policy, Effective), String> {
        let policy = match PolicyStore::inputs(self.db, entry.key, Source::Active) {
            Ok(inputs) if inputs.version.is_some() => inputs.active,
            Ok(_) => match self.db.read_policy_draft_text(entry.key) {
                Ok(raw) => LocalRegistry::parse_policy(&raw)
                    .map_err(|e| format!("解析策略草稿失败 · {e}"))?,
                Err(e) if e.kind() == io::ErrorKind::NotFound => Policy::default(),
                Err(e) => return Err(format!("读取策略草稿失败 · {e}")),
            },
            Err(e) => return Err(format!("读取生效策略失败 · {e}")),
        };
        let global = self
            .db
            .load_global_policy_layer()
            .map_err(|e| format!("读取全局策略层失败 · {e}"))?;
        let effective = policy.resolve_with_global(
            Some(&global),
            repo_rel,
            req_overrides,
            &Evidence::default(),
            ceiling,
        )?;
        Ok((policy, effective))
    }

    pub(super) fn open_vault_shelf(
        &self,
        entry: &WorkspaceRef,
    ) -> Result<(LocalVault, crate::Shelf), String> {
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
        let shelf = vault
            .refresh(None, false)
            .map_err(|e| format!("扫描文档库失败 · {e}"))?;
        Ok((vault, shelf))
    }

    pub(super) fn open_vault_and_library(
        &self,
        entry: &WorkspaceRef,
    ) -> Result<(LocalVault, std::sync::Arc<Library>), String> {
        let (vault, shelf) = self.open_vault_shelf(entry)?;
        Ok((vault, shelf.library))
    }

    pub(super) fn read_profile(
        &self,
        entry: &WorkspaceRef,
    ) -> Result<gitspace_application::Registration, String> {
        self.db
            .read(entry)
            .map_err(|e| format!("读取工作区登记信息失败 · {e}"))
    }

    pub(super) fn tool_workspace_list(&self) -> Result<Value, String> {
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

    pub(super) fn tool_workspace_overview(&self, args: &Value) -> Result<Value, String> {
        let (entry, active) = self.resolve_workspace(helpers::opt_str(args, "workspace"))?;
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
        let (require_manual_project_approval, approval_policy_source, approval_policy_error) =
            match self.db.effective_manual_project_approval(entry.key) {
                Ok((flag, src)) => (flag, src, None),
                Err(e) => (
                    true,
                    format!("策略异常（已保护）：{e}"),
                    Some(e.to_string()),
                ),
            };
        let (vault_ready, vault_root, req_counts, unified_counts, doc_counts) =
            match self.db.scoped(entry.clone()).inspect_vault(&entry) {
                Ok(VaultStatus::Ready(vault)) => {
                    let mut req_states: BTreeMap<String, usize> = BTreeMap::new();
                    let mut kinds: BTreeMap<&'static str, usize> = BTreeMap::new();
                    let mut unified = gitspace_domain::documents::RequirementCounts::default();
                    if let Ok(sources) = vault.collect(None, None) {
                        let lib = Library::assemble(entry.key, &sources);
                        let drafts = vault.notebook().map(|nb| nb.drafts).unwrap_or_default();
                        let all_wts = self.collect_all_worktrees_live(&entry);
                        let mut wt_counts: BTreeMap<String, usize> = BTreeMap::new();
                        let mut worktree_only_ids = std::collections::BTreeSet::new();
                        for page in lib.pages.values() {
                            match page.document.kind {
                                Kind::Requirement => {
                                    let id = &page.document.key.id;
                                    *kinds.entry("requirement").or_default() += 1;
                                    let st =
                                        page.document.state.clone().unwrap_or_else(|| "new".into());
                                    *req_states.entry(st).or_default() += 1;
                                    let cnt = all_wts
                                        .iter()
                                        .filter(|wt| {
                                            wt.owner_req_id.as_deref() == Some(id.as_str())
                                            || gitspace_domain::documents::matches_requirement_id(
                                                id,
                                                &wt.branch,
                                                Path::new(&wt.path),
                                            )
                                        })
                                        .count();
                                    if cnt > 0 {
                                        wt_counts.insert(id.clone(), cnt);
                                    }
                                }
                                Kind::Knowledge => *kinds.entry("knowledge").or_default() += 1,
                                Kind::Project => *kinds.entry("project").or_default() += 1,
                            }
                        }
                        for wt in &all_wts {
                            if let Some(id) = wt.owner_req_id.clone().or_else(|| {
                                helpers::extract_req_id(&wt.branch, Path::new(&wt.path))
                            }) && !lib.pages.contains_key(&id)
                            {
                                worktree_only_ids.insert(id);
                            }
                        }
                        unified = gitspace_application::work::count_requirements(
                            &lib.pages,
                            &drafts,
                            &wt_counts,
                            &worktree_only_ids,
                        );
                    }
                    (
                        true,
                        Some(vault.root().display().to_string()),
                        json!(req_states),
                        json!(unified),
                        json!(kinds),
                    )
                }
                _ => (false, None, json!({}), json!({}), json!({})),
            };
        let mut overview = json!({
            "id": entry.key.0.to_string(),
            "name": ws_name,
            "root_path": entry.root.path.display().to_string(),
            "active": active == Some(entry.key),
            "repos": repos,
            "vault_ready": vault_ready,
            "vault_root": vault_root,
            "require_manual_project_approval": require_manual_project_approval,
            "approval_policy_source": approval_policy_source,
            "requirement_states": req_counts,
            "requirement_counts": unified_counts,
            "document_counts": doc_counts,
        });
        if let Some(err) = approval_policy_error
            && let Some(obj) = overview.as_object_mut()
        {
            obj.insert("approval_policy_error".into(), json!(err));
        }
        Ok(overview)
    }
}

impl WorkspaceHandler for WorkspaceMcpHandler<'_> {
    fn invoke(&self, client: Uuid, name: &str, args: &Value) -> Result<Value, String> {
        let mut result = match name {
            "workspace_list" => self.tool_workspace_list(),
            "workspace_overview" => self.tool_workspace_overview(args),
            "workspace_refresh" => self.tool_workspace_refresh(args),
            "requirement_list" => self.tool_requirement_list(args),
            "requirement_get" => self.tool_requirement_get(args),
            "requirement_create" => self.tool_requirement_create(client, args),
            "requirement_set_state" => self.tool_requirement_set_state(client, args),
            "requirement_start" => self.tool_requirement_start(client, args),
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
            "requirement_version_history" => self.tool_requirement_version_history(args),
            "requirement_version_record" => self.tool_requirement_version_record(client, args),
            "checkpoint_create" => self.tool_checkpoint_create(client, args),
            "checkpoint_list" => self.tool_checkpoint_list(args),
            "checkpoint_diff" => self.tool_checkpoint_diff(args),
            "requirement_asset_attach" => self.tool_requirement_asset_attach(client, args),
            "git_sync_status" => self.tool_git_sync_status(args),
            "git_diff_summary" => self.tool_git_diff_summary(args),
            "git_log_recent" => self.tool_git_log_recent(args),
            "cicd_change_plan"
            | "cicd_change_apply"
            | "cicd_execution_plan"
            | "cicd_run_get"
            | "cicd_resume_plan" => self.tool_cicd_detail(client, name, args),
            "cicd_status" => self.tool_cicd_status(args),
            "cicd_run_logs" => self.tool_cicd_run_logs(args),
            _ => Err(format!("未知工具：{name}")),
        };
        if let Ok(ref val) = result {
            let scopes: Option<&[&str]> = match name {
                "worktree_create" => {
                    if val["lifecycle_transitioned"].as_bool() == Some(true) {
                        Some(&["work", "documents", "git", "ops"])
                    } else {
                        Some(&["work", "git", "ops"])
                    }
                }
                "requirement_start" => {
                    (val["transitioned"].as_bool() == Some(true)).then_some(&["work", "documents"])
                }
                "checkpoint_create" => Some(&["work", "git"]),
                "cicd_change_apply" => Some(&["ops"]),
                "ops_command_run" => Some(&["git", "ops"]),
                "ops_command_upsert" | "ops_command_set_state" => Some(&["ops", "git"]),
                "requirement_create"
                | "requirement_set_state"
                | "requirement_set_tags"
                | "requirement_plan_draft"
                | "requirement_doc_upsert"
                | "requirement_handoff_compact"
                | "requirement_version_record"
                | "requirement_asset_attach" => Some(&["work", "documents"]),
                // `doc_upsert` 已在处理器内部携变更路径发出刷新信号，避免二次递增覆盖 `paths`。
                _ => None,
            };
            if let Some(scopes) = scopes
                && let Some(ws_str) = val["workspace"].as_str()
                && let Ok(uuid) = Uuid::parse_str(ws_str)
            {
                let repo_hint = helpers::opt_str(args, "repo").or_else(|| val["repo"].as_str());
                let doc_paths: Vec<&str> = if scopes.contains(&"documents") {
                    ["path", "original_path", "requirement_path"]
                        .into_iter()
                        .filter_map(|k| val[k].as_str())
                        .filter(|s| !s.trim().is_empty())
                        .collect()
                } else {
                    Vec::new()
                };
                if let Err(err) = self.db.emit_refresh_signal_with_paths(
                    WorkspaceKey(uuid),
                    scopes,
                    repo_hint,
                    Some(name),
                    &doc_paths,
                ) && let Ok(Value::Object(ref mut map)) = result
                {
                    map.insert(
                        "refresh_warning".into(),
                        json!(format!(
                            "刷新信号写入失败，桌面端将在后续扫描时补偿 · {err}"
                        )),
                    );
                }
            }
        }
        result
    }
}

impl WorkspaceMcpHandler<'_> {
    fn tool_workspace_refresh(&self, args: &Value) -> Result<Value, String> {
        let (entry, _) = self.resolve_workspace(helpers::opt_str(args, "workspace"))?;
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
        let repo = helpers::opt_str(args, "repo")
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let reason = helpers::opt_str(args, "reason")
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
}

/// 启动工作区级 MCP JSON-RPC 服务循环（按行读写输入输出并隔离授权范围）。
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
