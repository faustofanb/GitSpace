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

/// 工作区级常驻 MCP 的访问作用域。默认 `ActiveOnly`，桌面端导出配置默认 `Pinned`。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum WorkspaceMcpScope {
    /// 仅允许访问当前活动工作区（若仅登记了单个工作区则回退该区）。
    #[default]
    ActiveOnly,
    /// 钉死单一工作区（支持 UUID、根路径或唯一目录名）。
    Pinned(String),
    /// 按客户端启动目录（cwd）自动隔离绑定到所属工作区。
    PinnedByCwd(String),
    /// 显式多工作区兼容模式（仅 `--allow-multi-workspace` 开启）。
    MultiWorkspace,
}

impl WorkspaceMcpScope {
    /// 返回面向工具返回体与诊断的稳定作用域名称。
    pub fn mode_name(&self) -> &'static str {
        match self {
            Self::ActiveOnly => "active_only",
            Self::Pinned(_) => "pinned",
            Self::PinnedByCwd(_) => "pinned_by_cwd",
            Self::MultiWorkspace => "multi_workspace",
        }
    }

    /// 若当前为单区钉死模式（显式或按 cwd 自动绑定），返回目标表达式。
    fn pinned_target(&self) -> Option<&str> {
        match self {
            Self::Pinned(target) | Self::PinnedByCwd(target) => Some(target.as_str()),
            Self::ActiveOnly | Self::MultiWorkspace => None,
        }
    }
}

/// 根据启动目录匹配所属已登记工作区（按规范化路径最长前缀匹配，兼容子目录与 `.worktrees/`）。
pub fn detect_workspace_from_cwd(db: &LocalRegistry, cwd: &Path) -> Option<String> {
    let catalog = db.load().ok()?;
    let cwd_canon = cwd.canonicalize().unwrap_or_else(|_| cwd.to_path_buf());
    catalog
        .workspaces
        .iter()
        .filter_map(|entry| {
            let root_canon = entry
                .root
                .path
                .canonicalize()
                .unwrap_or_else(|_| entry.root.path.clone());
            cwd_canon
                .starts_with(&root_canon)
                .then_some((root_canon.as_os_str().len(), entry.key.0.to_string()))
        })
        .max_by_key(|(len, _)| *len)
        .map(|(_, id)| id)
}

/// 解析 stdio 常驻 MCP 的生效作用域：仅在默认 `ActiveOnly` 且 `cwd` 命中已登记工作区时自动收窄为 `PinnedByCwd`。
pub fn resolve_stdio_scope(
    db: &LocalRegistry,
    requested: WorkspaceMcpScope,
    cwd: Option<&Path>,
) -> WorkspaceMcpScope {
    if requested == WorkspaceMcpScope::ActiveOnly
        && let Some(dir) = cwd
        && let Some(id) = detect_workspace_from_cwd(db, dir)
    {
        return WorkspaceMcpScope::PinnedByCwd(id);
    }
    requested
}

/// 基于 `LocalRegistry` 的工作区级工具分派实现。
struct WorkspaceMcpHandler<'a> {
    db: &'a LocalRegistry,
    scope: WorkspaceMcpScope,
}

impl WorkspaceMcpHandler<'_> {
    /// 判断 `entry` 是否匹配当前 `Pinned` 目标表达式。
    fn matches_scope_target(entry: &WorkspaceRef, target: &str) -> bool {
        let q = target.trim();
        if q.is_empty() {
            return false;
        }
        if let Ok(uuid) = Uuid::parse_str(q)
            && entry.key.0 == uuid
        {
            return true;
        }
        let q_path = Path::new(q);
        if entry.root.path == q_path {
            return true;
        }
        if let (Ok(qc), Ok(ec)) = (q_path.canonicalize(), entry.root.path.canonicalize())
            && qc == ec
        {
            return true;
        }
        entry
            .root
            .path
            .file_name()
            .and_then(|s| s.to_str())
            .is_some_and(|n| n.eq_ignore_ascii_case(q))
    }

    /// 校验解析出的工作区符合当前 MCP 作用域隔离边界。
    fn ensure_in_scope(
        &self,
        entry: &WorkspaceRef,
        active: Option<WorkspaceKey>,
        total_workspaces: usize,
    ) -> Result<(), String> {
        match &self.scope {
            WorkspaceMcpScope::MultiWorkspace => Ok(()),
            WorkspaceMcpScope::Pinned(target) => {
                if Self::matches_scope_target(entry, target) {
                    Ok(())
                } else {
                    Err("超出当前 MCP 会话钉死的工作区范围，跨客户访问已拒绝".into())
                }
            }
            WorkspaceMcpScope::PinnedByCwd(target) => {
                if Self::matches_scope_target(entry, target) {
                    Ok(())
                } else {
                    Err("当前 MCP 会话已按客户端工作目录自动隔离绑定到所属工作区，跨工作区访问已拒绝（如需跨区请在目标工作区启动或使用 --allow-multi-workspace）".into())
                }
            }
            WorkspaceMcpScope::ActiveOnly => {
                if active == Some(entry.key) || (active.is_none() && total_workspaces == 1) {
                    Ok(())
                } else {
                    Err("当前 MCP 会话处于单活动工作区隔离模式（进程工作目录未命中已登记工作区，已跟随桌面端当前活动工作区；在目标工作区目录内启动客户端可自动隔离绑定，或使用 --workspace-key / --allow-multi-workspace）".into())
                }
            }
        }
    }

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
        let total = catalog.workspaces.len();
        let query = spec.map(str::trim).filter(|s| !s.is_empty());
        let Some(q) = query else {
            if let Some(target) = self.scope.pinned_target() {
                let matched: Vec<&WorkspaceRef> = catalog
                    .workspaces
                    .iter()
                    .filter(|w| Self::matches_scope_target(w, target))
                    .collect();
                return match matched.as_slice() {
                    [only] => Ok(((*only).clone(), active)),
                    [] => Err(format!("钉死的工作区未登记：{target}")),
                    _ => Err(format!("钉死的工作区 '{target}' 存在多个匹配，请改用 UUID")),
                };
            }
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
            self.ensure_in_scope(entry, active, total)?;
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
            self.ensure_in_scope(entry, active, total)?;
            return Ok((entry.clone(), active));
        }
        let exact: Vec<&WorkspaceRef> = catalog
            .workspaces
            .iter()
            .filter(|w| w.root.path.file_name().and_then(|s| s.to_str()) == Some(q))
            .collect();
        if exact.len() == 1 {
            self.ensure_in_scope(exact[0], active, total)?;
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
            self.ensure_in_scope(ci[0], active, total)?;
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

    /// 统一按含全局默认层的四级已激活策略求值（Fail-Closed：绝不回退至未审批草稿）。
    pub(super) fn resolve_effective_policy(
        &self,
        entry: &WorkspaceRef,
        repo_rel: &str,
        req_overrides: Option<&BTreeMap<String, gitspace_domain::discovery::Override>>,
        ceiling: &[gitspace_domain::policy::Operation],
    ) -> Result<(Policy, Effective), String> {
        let policy = PolicyStore::inputs(self.db, entry.key, Source::Active)
            .map_err(|e| format!("读取已激活策略失败 · {e}"))?
            .active;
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

    pub(super) fn open_vault_only(&self, entry: &WorkspaceRef) -> Result<LocalVault, String> {
        match self
            .db
            .scoped(entry.clone())
            .inspect_vault(entry)
            .map_err(|e| format!("检查文档库失败 · {e}"))?
        {
            VaultStatus::Ready(v) => Ok(v),
            VaultStatus::Proposed(plan) => Err(format!(
                "工作区文档库尚未初始化（建议路径：{}），请先在 GitSpace 桌面端确认文档根",
                plan.path().display()
            )),
        }
    }

    /// 进程内 `Shelf` 与 `FileStamp`/目录时间戳快速缓存，命中时免除 `vault-index.lock` 与写事务。
    pub(super) fn open_vault_shelf(
        &self,
        entry: &WorkspaceRef,
    ) -> Result<(LocalVault, crate::Shelf), String> {
        let vault = self.open_vault_only(entry)?;
        let cache_key = (vault.data().to_path_buf(), entry.key);
        let now = std::time::Instant::now();
        if let Ok(guard) = mcp_shelf_cache().lock()
            && let Some((cached_at, shelf, dir_stamps)) = guard.get(&cache_key)
            && now.duration_since(*cached_at) < std::time::Duration::from_secs(2)
            && dir_stamps_unchanged(dir_stamps)
            && shelf_stamps_unchanged(shelf)
        {
            return Ok((vault, shelf.clone()));
        }
        let dir_stamps = collect_vault_dir_stamps(vault.root());
        let shelf = vault
            .refresh(None, false)
            .map_err(|e| format!("扫描文档库失败 · {e}"))?;
        if let Some(stamps) = dir_stamps
            && let Ok(mut guard) = mcp_shelf_cache().lock()
        {
            if guard.len() >= 16 {
                guard.retain(|_, (t, _, _)| {
                    now.duration_since(*t) < std::time::Duration::from_secs(10)
                });
            }
            guard.insert(cache_key, (now, shelf.clone(), stamps));
        }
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
        let total = catalog.workspaces.len();
        let mut items = Vec::with_capacity(catalog.workspaces.len());
        for entry in &catalog.workspaces {
            if self.ensure_in_scope(entry, active, total).is_err() {
                continue;
            }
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
        Ok(json!({
            "workspaces": items,
            "total": items.len(),
            "scope_mode": self.scope.mode_name(),
        }))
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
        let (workflow_mode, workflow_mode_source, workflow_mode_error) =
            match self.db.effective_workflow_mode(entry.key) {
                Ok((mode, src)) => (mode, src, None),
                Err(e) => (
                    gitspace_domain::policy::WorkflowMode::Lite,
                    format!("策略异常：{e}"),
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
            "workflow_mode": workflow_mode.key(),
            "workflow_mode_source": workflow_mode_source,
            "requirement_states": req_counts,
            "requirement_counts": unified_counts,
            "document_counts": doc_counts,
        });
        let workspace_prompt = self
            .resolve_effective_policy(&entry, ".", None, &[])
            .ok()
            .and_then(|(_, eff)| eff.mcp_prompt());
        if let Some(prompt) = workspace_prompt
            && let Some(obj) = overview.as_object_mut()
        {
            obj.insert("workspace_prompt".into(), json!(prompt));
        }
        if let Some(err) = approval_policy_error
            && let Some(obj) = overview.as_object_mut()
        {
            obj.insert("approval_policy_error".into(), json!(err));
        }
        if let Some(err) = workflow_mode_error
            && let Some(obj) = overview.as_object_mut()
        {
            obj.insert("workflow_mode_error".into(), json!(err));
        }
        Ok(overview)
    }
}

impl WorkspaceHandler for WorkspaceMcpHandler<'_> {
    fn invoke(&self, client: Uuid, name: &str, args: &Value) -> Result<Value, String> {
        if !is_readonly_tool_name(name)
            && name != "workspace_refresh"
            && let Ok((entry, _)) = self.resolve_workspace(helpers::opt_str(args, "workspace"))
        {
            super::audit::check_workspace_audit_writable(self.db, entry.key)
                .map_err(|e| e.to_string())?;
        }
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
        if !is_readonly_tool_name(name) {
            invalidate_mcp_shelf_cache();
        }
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
        invalidate_mcp_shelf_cache();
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

type McpShelfCacheKey = (std::path::PathBuf, WorkspaceKey);
type McpShelfCacheEntry = (
    std::time::Instant,
    crate::Shelf,
    Vec<(std::path::PathBuf, i128)>,
);
type McpShelfCacheMap = BTreeMap<McpShelfCacheKey, McpShelfCacheEntry>;

fn mcp_shelf_cache() -> &'static std::sync::Mutex<McpShelfCacheMap> {
    static SHELF_CACHE: std::sync::OnceLock<std::sync::Mutex<McpShelfCacheMap>> =
        std::sync::OnceLock::new();
    SHELF_CACHE.get_or_init(|| std::sync::Mutex::new(BTreeMap::new()))
}

/// 主动清空 MCP 进程内文档库 `Shelf` 缓存（写操作或显式刷新后调用）。
pub(super) fn invalidate_mcp_shelf_cache() {
    if let Ok(mut guard) = mcp_shelf_cache().lock() {
        guard.clear();
    }
}

/// 递归采集文档库目录的 `mtime_ns` 快照（跳过 `.git`/`node_modules`/`target`，最多 256 个目录）。
/// 用于探测缓存期间外部新增或删除文档文件。
fn collect_vault_dir_stamps(root: &Path) -> Option<Vec<(std::path::PathBuf, i128)>> {
    let mut out = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        if out.len() >= 256 {
            return None;
        }
        let meta = dir.symlink_metadata().ok()?;
        if !meta.is_dir() {
            continue;
        }
        let mtime_ns = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map_or(0, |d| d.as_nanos() as i128);
        out.push((dir.clone(), mtime_ns));
        let Ok(entries) = std::fs::read_dir(&dir) else {
            return None;
        };
        for ent in entries.flatten() {
            let name = ent.file_name();
            if matches!(
                name.to_str(),
                Some(".git" | "node_modules" | "target" | ".worktree" | ".worktrees")
            ) {
                continue;
            }
            if ent.file_type().is_ok_and(|ft| ft.is_dir()) {
                stack.push(ent.path());
            }
        }
    }
    Some(out)
}

fn dir_stamps_unchanged(stamps: &[(std::path::PathBuf, i128)]) -> bool {
    for (path, expected_ns) in stamps {
        let Ok(meta) = path.symlink_metadata() else {
            return false;
        };
        if !meta.is_dir() {
            return false;
        }
        let mtime_ns = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map_or(0, |d| d.as_nanos() as i128);
        if mtime_ns != *expected_ns {
            return false;
        }
    }
    true
}

/// 判断工具名是否严格只读（可用于 `serve_workspace` 并发派发与写后缓存失效判断）。
fn is_readonly_tool_name(name: &str) -> bool {
    matches!(
        name,
        "workspace_list"
            | "workspace_overview"
            | "doc_config_get"
            | "doc_read"
            | "doc_search"
            | "requirement_list"
            | "requirement_get"
            | "requirement_doc_list"
            | "requirement_handoff_get"
            | "requirement_version_history"
            | "repo_status"
            | "git_sync_status"
            | "git_diff_summary"
            | "git_log_recent"
            | "worktree_list"
            | "checkpoint_list"
            | "checkpoint_diff"
            | "ops_command_list"
            | "cicd_status"
            | "cicd_run_get"
            | "cicd_run_logs"
            | "workflow_guide_get"
    )
}

/// 判断 JSON-RPC 请求是否可安全与其他只读请求并发执行。
fn is_readonly_mcp_request(msg: &Value) -> bool {
    match msg.get("method").and_then(Value::as_str) {
        Some("tools/list") | Some("resources/list") => true,
        Some("tools/call") => msg
            .get("params")
            .and_then(|p| p.get("name"))
            .and_then(Value::as_str)
            .is_some_and(is_readonly_tool_name),
        _ => false,
    }
}

/// 有序响应写出缓冲区（并发只读请求按 `seq` 顺序立即刷新连续完成的响应）。
struct OrderedMcpOut<W: Write> {
    next_seq: u64,
    pending: BTreeMap<u64, Option<Value>>,
    out: W,
}

impl<W: Write> OrderedMcpOut<W> {
    fn complete(&mut self, seq: u64, resp: Option<Value>) -> io::Result<()> {
        self.pending.insert(seq, resp);
        while let Some(item) = self.pending.remove(&self.next_seq) {
            self.next_seq += 1;
            if let Some(val) = item {
                write_mcp_reply_unlocked(&mut self.out, &val)?;
            }
        }
        Ok(())
    }
}

/// 写出单条 JSON-RPC 响应并立即 flush（调用方须已持有输出互斥锁）。
fn write_mcp_reply_unlocked(out: &mut impl Write, resp: &Value) -> io::Result<()> {
    let mut bytes = serde_json::to_vec(resp)?;
    if bytes.len() > MAX_OUTPUT_LINE {
        bytes = serde_json::to_vec(&json!({
            "jsonrpc": "2.0",
            "id": resp["id"],
            "error": { "code": -32000, "message": "Response exceeds size limit" },
        }))?;
    }
    bytes.push(b'\n');
    out.write_all(&bytes)?;
    out.flush()
}

/// 核验已缓存 `Shelf` 中全部文件的 `(size, mtime_ns)` 与磁盘一致（零正文读取）。
fn shelf_stamps_unchanged(shelf: &crate::Shelf) -> bool {
    for (path, stamp) in &shelf.stamps {
        let Ok(meta) = path.symlink_metadata() else {
            return false;
        };
        if !meta.is_file() || meta.len() != stamp.size {
            return false;
        }
        let mtime_ns = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map_or(0, |d| d.as_nanos() as i128);
        if mtime_ns != stamp.modified_ns {
            return false;
        }
    }
    true
}

/// 启动工作区级 MCP JSON-RPC 服务循环（默认 `ActiveOnly` 隔离；只读并发 ≤4、写与控制请求因果屏障）。
pub fn serve_workspace(
    db: &LocalRegistry,
    input: impl BufRead,
    out: impl Write + Send,
) -> io::Result<()> {
    serve_workspace_with_scope(db, WorkspaceMcpScope::ActiveOnly, input, out)
}

/// 以显式多工作区兼容模式启动 MCP 服务循环。
pub fn serve_workspace_multi(
    db: &LocalRegistry,
    input: impl BufRead,
    out: impl Write + Send,
) -> io::Result<()> {
    serve_workspace_with_scope(db, WorkspaceMcpScope::MultiWorkspace, input, out)
}

/// 按指定工作区作用域启动工作区级 MCP JSON-RPC 服务循环。
pub fn serve_workspace_with_scope(
    db: &LocalRegistry,
    scope: WorkspaceMcpScope,
    mut input: impl BufRead,
    out: impl Write + Send,
) -> io::Result<()> {
    const MAX_IN_FLIGHT: usize = 4;
    let mut session = WorkspaceSession::new();
    let handler = WorkspaceMcpHandler { db, scope };
    let out_state = std::sync::Mutex::new(OrderedMcpOut {
        next_seq: 0,
        pending: BTreeMap::new(),
        out,
    });
    let slots = (std::sync::Mutex::new(0usize), std::sync::Condvar::new());
    let mut buf = Vec::new();
    let mut seq = 0u64;
    let mut first_err: Option<io::Error> = None;
    let err_slot = std::sync::Mutex::new(None::<io::Error>);
    std::thread::scope(|scope| {
        loop {
            buf.clear();
            let read = match (&mut input)
                .take(MAX_INPUT_LINE)
                .read_until(b'\n', &mut buf)
            {
                Ok(n) => n,
                Err(e) => {
                    first_err = Some(e);
                    break;
                }
            };
            if read == 0 {
                break;
            }
            if !buf.ends_with(b"\n") {
                first_err = Some(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "MCP 输入行超过上限或缺少换行符",
                ));
                break;
            }
            let trimmed = buf.trim_ascii();
            if trimmed.is_empty() {
                continue;
            }
            let my_seq = seq;
            seq += 1;
            let msg = match serde_json::from_slice::<Value>(trimmed) {
                Ok(msg) => msg,
                Err(_) => {
                    let err_resp = json!({
                        "jsonrpc": "2.0",
                        "id": null,
                        "error": { "code": -32700, "message": "Parse error" },
                    });
                    let mut st = out_state.lock().unwrap_or_else(|e| e.into_inner());
                    if let Err(e) = st.complete(my_seq, Some(err_resp)) {
                        first_err = Some(e);
                        break;
                    }
                    continue;
                }
            };
            if !is_readonly_mcp_request(&msg) {
                // 因果屏障：等待此前全部在途只读请求完成后，再串行执行控制/写入请求并清空文档缓存。
                let mut active = slots.0.lock().unwrap_or_else(|e| e.into_inner());
                while *active > 0 {
                    active = slots.1.wait(active).unwrap_or_else(|e| e.into_inner());
                }
                drop(active);
                let resp = session.handle(&msg, &handler);
                invalidate_mcp_shelf_cache();
                let mut st = out_state.lock().unwrap_or_else(|e| e.into_inner());
                if let Err(e) = st.complete(my_seq, resp) {
                    first_err = Some(e);
                    break;
                }
                continue;
            }
            // 只读请求有界并发派发（≤4），消除慢只读查询队头阻塞，响应按原始 `seq` 有序写出。
            {
                let mut active = slots.0.lock().unwrap_or_else(|e| e.into_inner());
                while *active >= MAX_IN_FLIGHT {
                    active = slots.1.wait(active).unwrap_or_else(|e| e.into_inner());
                }
                *active += 1;
            }
            let mut session_copy = session.clone();
            let handler_ref = &handler;
            let out_ref = &out_state;
            let slots_ref = &slots;
            let err_ref = &err_slot;
            scope.spawn(move || {
                let resp = session_copy.handle(&msg, handler_ref);
                {
                    let mut st = out_ref.lock().unwrap_or_else(|e| e.into_inner());
                    if let Err(e) = st.complete(my_seq, resp)
                        && let Ok(mut slot) = err_ref.lock()
                        && slot.is_none()
                    {
                        *slot = Some(e);
                    }
                }
                let mut active = slots_ref.0.lock().unwrap_or_else(|e| e.into_inner());
                *active = active.saturating_sub(1);
                slots_ref.1.notify_all();
            });
        }
    });
    if let Some(e) = first_err {
        return Err(e);
    }
    if let Ok(mut slot) = err_slot.lock()
        && let Some(e) = slot.take()
    {
        return Err(e);
    }
    Ok(())
}

/// 无窗口常驻工作区级 MCP 标准输入输出入口（`--mcp-workspace`，默认 `ActiveOnly`）。
pub fn workspace_stdio() -> io::Result<()> {
    workspace_stdio_with_scope(WorkspaceMcpScope::ActiveOnly)
}

/// 按指定作用域启动无窗口工作区级 MCP 标准输入输出入口（默认 `ActiveOnly` 时自动按进程 `cwd` 隔离绑定）。
pub fn workspace_stdio_with_scope(scope: WorkspaceMcpScope) -> io::Result<()> {
    let db = LocalRegistry::for_user()?;
    let cwd = std::env::current_dir().ok();
    let effective_scope = resolve_stdio_scope(&db, scope, cwd.as_deref());
    let stdin = io::stdin();
    let stdout = io::stdout();
    serve_workspace_with_scope(&db, effective_scope, BufReader::new(stdin.lock()), stdout)
}
