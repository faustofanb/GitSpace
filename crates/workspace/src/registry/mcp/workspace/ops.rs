//! 工作区级 MCP 运维命令装配、配置维护与受控执行工具。

use super::{
    DEFAULT_OPS_TIMEOUT_SECS, MAX_OPS_OUTPUT_BYTES, MAX_OPS_OUTPUT_LINES, WorkspaceMcpHandler,
    helpers::{opt_str, pick_repo, repo_command_json, req_str, truncate_utf8},
};
use crate::{
    LocalWorkspace,
    registry::mcp::audit::record_workspace_event,
    repo_ops::{
        CommandOrigin, RepoCommand, RepoCommandMetaPatch, SaveRepoCommandRequest,
        assemble_repo_commands, assemble_repo_commands_full,
        normalize_repo_command_spec_with_policy, read_ops_policy, save_repo_command,
    },
};
use gitspace_application::{Registry, WorkspaceRef};
use gitspace_domain::{
    CheckoutIdentity,
    policy::{Operation, Policy},
};
use serde_json::{Value, json};
use std::{
    path::{Path, PathBuf},
    time::{Duration, Instant},
};
use uuid::Uuid;

impl WorkspaceMcpHandler<'_> {
    /// 从已激活策略提取额外的 `ops.allowed_executables` 白名单（未激活草稿绝不参与放行）。
    fn active_extra_executables(effective: &gitspace_domain::policy::Effective) -> Vec<String> {
        effective
            .fields
            .get("ops.allowed_executables")
            .filter(|r| !r.disabled && r.conflict.is_none())
            .map(|r| r.values.clone())
            .unwrap_or_default()
    }

    /// 映射命令类别到策略权限 `Operation`。
    fn command_kind_operation(kind: &str) -> Option<Operation> {
        match kind.trim() {
            "compile" => Some(Operation::Compile),
            "check" => Some(Operation::Check),
            "test" => Some(Operation::Test),
            "package" => Some(Operation::Package),
            "service" => Some(Operation::Service),
            "terminal" => Some(Operation::Terminal),
            _ => None,
        }
    }

    /// 清单与草稿编辑使用命令草稿；**执行与权限校验**必须走 `load_active_ops_policy`。
    fn load_ops_policy(&self, entry: &WorkspaceRef) -> Result<Policy, String> {
        read_ops_policy(self.db, entry.key).map_err(|e| e.to_string())
    }

    /// 严格读取已激活策略（绝不回退至未激活 `policy.json` 草稿）。
    fn load_active_ops_policy(&self, entry: &WorkspaceRef) -> Result<Policy, String> {
        self.db
            .load_active_policy_checked(entry.key)
            .map_err(|e| format!("读取已激活策略失败 · {e}"))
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

    pub(super) fn tool_ops_command_list(&self, args: &Value) -> Result<Value, String> {
        let (entry, _) = self.resolve_workspace(opt_str(args, "workspace"))?;
        let profile = self.read_profile(&entry)?;
        let policy = self.load_ops_policy(&entry)?;
        let manual_protected = self
            .db
            .manual(entry.key)
            .map_err(|e| format!("读取人工验收保护状态失败 · {e}"))?;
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
            let (commands, detected) =
                assemble_repo_commands_full(self.db, entry.key, &root, &rel, &policy);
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

    pub(super) fn tool_ops_command_upsert(
        &self,
        client: Uuid,
        args: &Value,
    ) -> Result<Value, String> {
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
            let manual_protected = self
                .db
                .manual(entry.key)
                .map_err(|e| format!("读取人工验收保护状态失败 · {e}"))?;
            if manual_protected {
                return Err("当前工作区处于人工验收保护期，禁止通过 MCP 新增或修改仓库命令".into());
            }
            let is_repo_scope = scope == "repo";
            let profile = if is_repo_scope {
                Some(self.read_profile(&entry)?)
            } else {
                None
            };
            let repo_rel = if let Some(ref p) = profile {
                pick_repo(&p.repositories, opt_str(args, "repo"))?
                    .relative_path
                    .display()
                    .to_string()
            } else {
                String::new()
            };
            let active_eff = if is_repo_scope {
                let (_, eff) = self.resolve_effective_policy(
                    &entry,
                    &repo_rel,
                    None,
                    gitspace_domain::policy::DEFAULT_PROJECT_CEILING,
                )?;
                let perms_conflicted = eff
                    .fields
                    .get("permissions")
                    .is_some_and(|f| f.conflict.is_some());
                if perms_conflicted || !eff.allowed.contains(&Operation::McpEdit) {
                    return Err(
                        "当前已激活策略不允许通过 MCP 修改仓库命令（需 mcp_edit 权限）".into(),
                    );
                }
                eff
            } else {
                let p = self.read_profile(&entry)?;
                for r in &p.repositories {
                    let rel = r.relative_path.display().to_string();
                    self.ensure_mcp_edit_allowed(&entry, &rel)?;
                }
                let (_, eff) = self.resolve_effective_policy(
                    &entry,
                    ".",
                    None,
                    gitspace_domain::policy::DEFAULT_PROJECT_CEILING,
                )?;
                let perms_conflicted = eff
                    .fields
                    .get("permissions")
                    .is_some_and(|f| f.conflict.is_some());
                if perms_conflicted || !eff.allowed.contains(&Operation::McpEdit) {
                    return Err(
                        "当前已激活策略不允许通过 MCP 修改工作区命令（需 mcp_edit 权限）".into(),
                    );
                }
                eff
            };
            let cmd_policy = active_eff.command_policy();
            let extra_allowed = Self::active_extra_executables(&active_eff);
            let (policy_key, _) = normalize_repo_command_spec_with_policy(
                name,
                kind,
                &cmd_args,
                cmd_policy,
                &extra_allowed,
            )?;
            let (require_activation, _) = self
                .db
                .effective_ops_require_command_activation(entry.key)
                .map_err(|e| format!("读取命令激活策略失败 · {e}"))?;
            // 未声明用途的旧客户端只把全新命令视为临时，编辑现有命令不改变其归属。
            let policy = self.load_ops_policy(&entry)?;
            let layer = if is_repo_scope {
                policy.repositories.get(&repo_rel)
            } else {
                Some(&policy.workspace)
            };
            let existed = layer.is_some_and(|l| l.contains_key(&policy_key));
            let inherited = is_repo_scope
                && !existed
                && assemble_repo_commands(&entry.root.path.join(&repo_rel), &repo_rel, &policy)
                    .0
                    .iter()
                    .any(|c| c.key == policy_key);
            let temporary = match args.get("temporary") {
                None | Some(Value::Null) => (!existed).then_some(!inherited),
                Some(Value::Bool(b)) => Some(*b),
                Some(_) => return Err("temporary 必须为布尔值 true 或 false".into()),
            };
            let meta_patch = RepoCommandMetaPatch {
                temporary,
                requirement_id: opt_str(args, "requirement_id").map(|v| Some(v.to_owned())),
                notes: opt_str(args, "purpose").map(|v| Some(v.to_owned())),
                ..Default::default()
            };
            let saved = save_repo_command(
                self.db,
                entry.key,
                SaveRepoCommandRequest {
                    repo_rel: repo_rel.clone(),
                    repo_scope: is_repo_scope,
                    old_target: None,
                    name: name.to_owned(),
                    kind: kind.to_owned(),
                    args: cmd_args,
                    origin: (!existed).then_some(CommandOrigin::Ai),
                    allow_overwrite: existed,
                    meta_patch,
                },
            )?;
            let scope_key = if is_repo_scope { repo_rel.as_str() } else { "" };
            let origins = self
                .db
                .load_command_origins(entry.key)
                .map_err(|e| e.to_string())?;
            let origin = origins
                .get(scope_key)
                .and_then(|l| l.get(&policy_key))
                .copied()
                .unwrap_or(if is_repo_scope {
                    CommandOrigin::Repo
                } else {
                    CommandOrigin::Workspace
                });
            let metas = self
                .db
                .load_command_metas(entry.key)
                .map_err(|e| e.to_string())?;
            let saved_meta = metas.get(scope_key).and_then(|l| l.get(&policy_key));
            let temporary = saved_meta.is_some_and(|m| m.temporary);
            let requirement_id = saved_meta.and_then(|m| m.requirement_id.clone());
            let purpose = saved_meta.and_then(|m| m.notes.clone());
            let command = if is_repo_scope {
                let policy = self.load_ops_policy(&entry)?;
                let root = entry.root.path.join(&repo_rel);
                let (commands, _) =
                    assemble_repo_commands_full(self.db, entry.key, &root, &repo_rel, &policy);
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
                "action": if saved.updated { "updated" } else { "created" },
                "origin": origin,
                "temporary": temporary,
                "requirement_id": requirement_id,
                "purpose": purpose,
                "requires_policy_activation": require_activation,
                "command": command,
            }))
        })();
        let audit_err = record_workspace_event(
            self.db,
            entry.key,
            client,
            "ops_command_upsert",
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

    pub(super) fn tool_ops_command_set_state(
        &self,
        client: Uuid,
        args: &Value,
    ) -> Result<Value, String> {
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
            if self
                .db
                .manual(entry.key)
                .map_err(|e| format!("读取人工验收保护状态失败 · {e}"))?
            {
                return Err("当前工作区处于人工验收保护期，禁止通过 MCP 修改仓库命令状态".into());
            }
            if is_repo_scope {
                let (_, active_eff) = self.resolve_effective_policy(
                    &entry,
                    &repo_rel,
                    None,
                    gitspace_domain::policy::DEFAULT_PROJECT_CEILING,
                )?;
                let perms_conflicted = active_eff
                    .fields
                    .get("permissions")
                    .is_some_and(|f| f.conflict.is_some());
                if perms_conflicted || !active_eff.allowed.contains(&Operation::McpEdit) {
                    return Err(
                        "当前已激活策略不允许通过 MCP 修改仓库命令状态（需 mcp_edit 权限）".into(),
                    );
                }
            } else {
                let p = self.read_profile(&entry)?;
                for r in &p.repositories {
                    let rel = r.relative_path.display().to_string();
                    self.ensure_mcp_edit_allowed(&entry, &rel)?;
                }
            }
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
                let policy = self.load_ops_policy(&entry)?;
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
            let changed = if action == "reset" {
                let policy = self.load_ops_policy(&entry)?;
                let has = if is_repo_scope {
                    policy.repositories.get(&repo_rel)
                } else {
                    Some(&policy.workspace)
                }
                .is_some_and(|l| l.contains_key(&policy_key));
                if has {
                    let root = entry.root.path.join(&repo_rel);
                    crate::repo_ops::delete_repo_command(
                        self.db,
                        entry.key,
                        &repo_rel,
                        is_repo_scope,
                        &policy_key,
                        is_repo_scope.then_some(root.as_path()),
                    )?;
                }
                has
            } else {
                crate::repo_ops::set_repo_command_state(
                    self.db,
                    entry.key,
                    &repo_rel,
                    is_repo_scope,
                    &policy_key,
                    crate::repo_ops::CommandStateAction::Disable,
                )?;
                true
            };
            Ok(json!({
                "workspace": entry.key.0.to_string(),
                "scope": scope,
                "repo": is_repo_scope.then_some(repo_rel),
                "policy_key": policy_key,
                "action": action,
                "changed": changed,
            }))
        })();
        let audit_err = record_workspace_event(
            self.db,
            entry.key,
            client,
            "ops_command_set_state",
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

    pub(super) fn tool_ops_command_run(&self, client: Uuid, args: &Value) -> Result<Value, String> {
        let started = Instant::now();
        let raw_key = req_str(args, "key")?.trim();
        let default_timeout = self
            .db
            .load_app_prefs()
            .ok()
            .map(|p| p.ops.default_timeout_secs)
            .unwrap_or(DEFAULT_OPS_TIMEOUT_SECS);
        let (entry, _) = self.resolve_workspace(opt_str(args, "workspace"))?;
        let res = (|| -> Result<Value, String> {
            let profile = self.read_profile(&entry)?;
            let (repo_rel, target_dir, is_primary) = self.resolve_ops_checkout(
                &entry,
                &profile,
                opt_str(args, "repo"),
                opt_str(args, "worktree_path"),
            )?;
            let (require_activation, _) = self
                .db
                .effective_ops_require_command_activation(entry.key)
                .map_err(|e| format!("读取命令激活策略失败 · {e}"))?;
            let manual_protected = self
                .db
                .manual(entry.key)
                .map_err(|e| format!("读取人工验收保护状态失败 · {e}"))?;
            // 人工验收保护期或开启激活门禁时，严格仅读取已激活策略（绝不允许草稿绕过）。
            let policy = if require_activation || manual_protected {
                self.load_active_ops_policy(&entry)?
            } else {
                self.load_ops_policy(&entry)?
            };
            let (commands, _) =
                assemble_repo_commands_full(self.db, entry.key, &target_dir, &repo_rel, &policy);
            let cmd = if let Some(exact) = commands.iter().find(|c| c.key == raw_key) {
                exact
            } else {
                let by_name: Vec<&RepoCommand> =
                    commands.iter().filter(|c| c.name == raw_key).collect();
                match by_name.as_slice() {
                    [only] => *only,
                    [] => {
                        return Err(if require_activation || manual_protected {
                            format!(
                                "仓库 {repo_rel} 的已激活策略中未找到命令：{raw_key}（可在「设置 → 运维与 CI/CD」关闭“MCP 新增命令须先激活策略”，或在桌面端预览并激活策略）"
                            )
                        } else {
                            format!("仓库 {repo_rel} 中未找到命令：{raw_key}")
                        });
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
            let required_op = Self::command_kind_operation(&cmd.kind_key).ok_or_else(|| {
                format!(
                    "命令 {} 类别 '{}' 不受支持，已拒绝执行",
                    cmd.key, cmd.kind_key
                )
            })?;
            let (_, active_eff) = self.resolve_effective_policy(
                &entry,
                &repo_rel,
                None,
                gitspace_domain::policy::DEFAULT_PROJECT_CEILING,
            )?;
            let perms_conflicted = active_eff
                .fields
                .get("permissions")
                .is_some_and(|f| f.conflict.is_some());
            if perms_conflicted || !active_eff.allowed.contains(&required_op) {
                return Err(format!(
                    "当前已激活策略不允许执行 {}（需 {} 权限）",
                    cmd.key,
                    required_op.key()
                ));
            }
            if (require_activation || manual_protected)
                && active_eff
                    .fields
                    .get(&cmd.key)
                    .is_some_and(|f| f.conflict.is_some())
            {
                let reason = active_eff.fields[&cmd.key]
                    .conflict
                    .as_deref()
                    .unwrap_or("策略存在冲突");
                return Err(format!("命令 {} 当前存在冲突，无法执行：{reason}", cmd.key));
            }
            let cmd_policy = active_eff.command_policy();
            let extra_allowed = Self::active_extra_executables(&active_eff);
            gitspace_domain::jobs::validate_command_with_policy(
                &cmd.args,
                cmd_policy,
                &extra_allowed,
            )
            .map_err(|reason| format!("命令 {} 校验未通过 · {reason}", cmd.key))?;
            if manual_protected {
                if !cmd.allowed_under_manual() {
                    return Err(format!(
                        "当前工作区处于人工验收保护期，仅允许执行 compile 类命令，已拦截 {}（类别：{}）",
                        cmd.key, cmd.kind_key
                    ));
                }
                if gitspace_domain::jobs::is_hard_forbidden_shell_or_system(&cmd.args[0]) {
                    return Err(format!(
                        "当前工作区处于人工验收保护期，禁止执行壳或系统包装程序：{}",
                        cmd.args[0]
                    ));
                }
            }
            let run_cwd = if let Some(rel_cwd) = cmd.cwd.as_deref().filter(|s| !s.trim().is_empty())
            {
                let rel_path = std::path::Path::new(rel_cwd);
                if rel_path.is_absolute()
                    || rel_path.components().any(|c| {
                        matches!(
                            c,
                            std::path::Component::ParentDir
                                | std::path::Component::RootDir
                                | std::path::Component::Prefix(_)
                        )
                    })
                {
                    return Err(format!("命令 {} 的工作目录配置越界：{rel_cwd}", cmd.key));
                }
                let joined = target_dir.join(rel_path);
                let target_canon = target_dir
                    .canonicalize()
                    .map_err(|e| format!("无法核验仓库目录 · {e}"))?;
                let joined_canon = joined
                    .canonicalize()
                    .map_err(|e| format!("命令工作目录不可用 · {e}"))?;
                if !joined_canon.starts_with(&target_canon) || !joined_canon.is_dir() {
                    return Err(format!(
                        "命令 {} 的工作目录越出检出边界：{rel_cwd}",
                        cmd.key
                    ));
                }
                joined_canon
            } else {
                target_dir.clone()
            };
            let effective_timeout_secs = args
                .get("timeout_secs")
                .and_then(Value::as_u64)
                .or(cmd.timeout_secs)
                .unwrap_or(default_timeout)
                .clamp(10, 3600);
            let max_log_lines = self
                .db
                .load_app_prefs()
                .map(|p| p.ops.max_log_lines)
                .unwrap_or_else(|_| crate::OpsPrefs::default().max_log_lines);
            let toolchain = self
                .db
                .load_cicd_config(entry.key)
                .map(|c| c.toolchain)
                .unwrap_or_default();
            let out = crate::repo_ops::run_repo_command_full(
                &run_cwd,
                &cmd.args,
                &toolchain,
                (!cmd.env.is_empty()).then_some(&cmd.env),
                Some(Duration::from_secs(effective_timeout_secs)),
                None,
                None,
                None,
                cmd_policy,
                &extra_allowed,
                max_log_lines,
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
        let audit_err = record_workspace_event(
            self.db,
            entry.key,
            client,
            "ops_command_run",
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

#[cfg(test)]
mod batch1_tests {
    use super::*;
    use crate::{LocalRegistry, identity};
    use gitspace_application::Registration;
    use gitspace_domain::{CheckoutIdentity, RepoKey, WorkspaceKey};
    use std::{fs, path::PathBuf, process::Command};

    #[test]
    fn ops_command_list_fails_closed_when_manual_file_corrupted() -> std::io::Result<()> {
        let temp = tempfile::tempdir()?;
        let data_dir = temp.path().join("data");
        let ws_dir = temp.path().join("ws");
        fs::create_dir_all(&ws_dir)?;
        let ws_canon = ws_dir.canonicalize()?;
        let st = Command::new("git")
            .args(["init", "-b", "main"])
            .current_dir(&ws_canon)
            .output()?;
        assert!(st.status.success());

        let db = LocalRegistry::at(data_dir);
        let key = WorkspaceKey::fresh();
        let co = CheckoutIdentity {
            repo: RepoKey {
                workspace: key,
                common: identity(&ws_canon.join(".git"))?,
            },
            git_dir: ws_canon.join(".git"),
            relative_path: PathBuf::from("."),
        };
        let entry = WorkspaceRef {
            key,
            root: identity(&ws_canon)?,
            version: Uuid::new_v4(),
        };
        let before = db.load()?;
        let mut next = before.clone();
        next.active = Some(key);
        next.workspaces.push(entry.clone());
        db.publish(
            &before,
            &next,
            Some(&Registration {
                workspace: entry.clone(),
                repositories: vec![co],
            }),
        )?;

        fs::write(db.folder(key).join("manual.json"), "{broken json")?;
        let handler = WorkspaceMcpHandler::new(&db, crate::mcp::WorkspaceMcpScope::ActiveOnly);
        let Err(err) = handler.tool_ops_command_list(&json!({"workspace": key.0.to_string()}))
        else {
            panic!("corrupted manual.json must fail closed");
        };
        assert!(err.contains("人工验收保护"), "unexpected err: {err}");
        Ok(())
    }
}
