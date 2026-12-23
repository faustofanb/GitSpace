//! 工作区级 MCP 工作树管理与只读 Git 状态/差异/提交查询工具。

#[derive(Default, Deserialize)]
struct WorktreeListArgs {
    #[serde(default)]
    workspace: Option<String>,
}

use super::{
    MAX_STATUS_CHANGES, WorkspaceMcpHandler,
    helpers::{
        effective_scalar, extract_req_id, has_explicit_field, lookup_requirement_meta, opt_str,
        parse_args, pick_repo, req_str,
    },
};
use crate::{LocalWorkspace, registry::mcp::audit::record_workspace_event};
use gitspace_application::{
    Registry,
    trees::{ResultState, TreePort},
};
use gitspace_domain::{
    Head,
    discovery::Evidence,
    history::Side,
    policy::{Operation, branch_name},
    trees::{expand_template, resolve_slug, safe_relative, slug_policy, today_yyyymmdd},
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    fs,
    path::{Path, PathBuf},
    time::Instant,
};
use uuid::Uuid;

impl WorkspaceMcpHandler<'_> {
    pub(super) fn tool_worktree_list(&self, args: &Value) -> Result<Value, String> {
        let params: WorktreeListArgs = parse_args(args)?;
        let (entry, _) = self.resolve_workspace(params.workspace.as_deref())?;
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

    pub(super) fn tool_worktree_create(&self, client: Uuid, args: &Value) -> Result<Value, String> {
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
            if self
                .db
                .manual(entry.key)
                .map_err(|e| format!("检查人工验收保护状态失败 · {e}"))?
            {
                return Err("本区处于人工验收保护期，已阻止通过 MCP 创建工作树".into());
            }
            let mount_eff = policy.resolve(&repo_rel, &Evidence::default(), None, &[Operation::Mount])?;
            if !mount_eff.allowed.contains(&Operation::Mount) || mount_eff.conflicted() {
                return Err("当前项目或仓库策略不允许挂载工作树（permissions 未包含 mount）".into());
            }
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
            let journal = port
                .journal(primary)
                .map_err(|e| format!("读取受管工作树操作日志失败 · {e}"))?;
            if journal
                .steps
                .iter()
                .any(|s| s.state == ResultState::Started)
            {
                return Err("目标仓库存在进行中的受管工作树步骤，请稍后核对后再创建".into());
            }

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

    pub(super) fn tool_repo_status(&self, args: &Value) -> Result<Value, String> {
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

        let snap = gitspace_git::inspect_checkout(&target_dir, false)
            .map_err(|e| format!("读取仓库状态失败 · {e}"))?;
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


    pub(super) fn tool_git_sync_status(&self, args: &Value) -> Result<Value, String> {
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

    pub(super) fn tool_git_diff_summary(&self, args: &Value) -> Result<Value, String> {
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
        let entries = gitspace_git::history::diff_numstat(&target_dir, staged, None)
            .map_err(|e| format!("读取差异统计失败 · {e}"))?;
        let total_files = entries.len();
        let files: Vec<Value> = entries
            .into_iter()
            .take(limit)
            .map(|entry| {
                json!({
                    "path": entry.path.display().to_string(),
                    "added": entry.added,
                    "deleted": entry.deleted,
                    "binary": entry.binary,
                })
            })
            .collect();
        Ok(json!({
            "workspace": entry.key.0.to_string(),
            "repo": rel,
            "staged": staged,
            "total_files": total_files,
            "truncated": total_files > files.len(),
            "files": files,
        }))
    }

    pub(super) fn tool_git_log_recent(&self, args: &Value) -> Result<Value, String> {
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

}
