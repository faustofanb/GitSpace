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
use crate::{LocalWorkspace, VaultStatus, registry::mcp::audit::record_workspace_event};
use gitspace_application::{
    Registry, WorkspaceRef,
    documents::{Library, Page},
    policy::Fingerprint,
    trees::{ResultState, TreePort, task_for},
    work::WorkStore,
};
use gitspace_domain::{
    CheckoutIdentity, Head,
    documents::{DocKey, Kind, Project, Workflow},
    history::Side,
    policy::{Operation, branch_name},
    trees::{
        Baseline, Layout, Task, expand_template, resolve_slug, safe_relative, slug_policy,
        today_yyyymmdd_from_unix_secs,
    },
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    fs,
    path::{Path, PathBuf},
    time::Instant,
};
use uuid::Uuid;

enum ManagedTargetLookup {
    ManagedDev(
        std::sync::Arc<Page>,
        Box<Project>,
        Box<gitspace_domain::documents::Assignment>,
    ),
    Blocked(String),
    Unmanaged,
}

/// 在创建工作树父目录前逐级检查已存在的祖先目录，拒绝符号链接与嵌套 Git 仓。
fn ensure_safe_parent_components(ws_root: &Path, target_path: &Path) -> Result<(), String> {
    let rel = target_path
        .strip_prefix(ws_root)
        .map_err(|_| "工作树路径越出工作区边界，拒绝创建".to_owned())?;
    let mut cur = ws_root.to_path_buf();
    let components: Vec<_> = rel.components().collect();
    for comp in components.iter().take(components.len().saturating_sub(1)) {
        cur.push(comp);
        match cur.symlink_metadata() {
            Ok(meta) => {
                if !meta.file_type().is_dir() {
                    return Err(format!(
                        "工作树祖先路径不是普通目录（禁止符号链接）：{}",
                        cur.display()
                    ));
                }
                if cur.join(".git").symlink_metadata().is_ok() {
                    return Err(format!(
                        "工作树祖先目录包含嵌套 Git 仓，拒绝创建：{}",
                        cur.display()
                    ));
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => break,
            Err(e) => return Err(format!("检查工作树祖先目录失败 · {e}")),
        }
    }
    Ok(())
}

impl WorkspaceMcpHandler<'_> {
    /// 统一校验工作区边界与已登记检出（供 `repo_status` 与 `git_diff_summary` 共用）。
    fn resolve_registered_checkout(
        &self,
        entry: &WorkspaceRef,
        profile: &gitspace_application::Registration,
        repo_arg: Option<&str>,
        wt_arg: Option<&str>,
    ) -> Result<(String, PathBuf), String> {
        let ws_root = entry
            .root
            .path
            .canonicalize()
            .map_err(|e| format!("解析工作区根目录失败 · {e}"))?;
        let wt_clean = wt_arg.map(str::trim).filter(|s| !s.is_empty());
        if let Some(wt) = wt_clean {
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
            let want_repo = repo_arg.map(str::trim).filter(|s| !s.is_empty());
            let mut matched = None;
            for co in &profile.repositories {
                let rel = co.relative_path.display().to_string();
                if let Some(want) = want_repo
                    && rel != want
                {
                    continue;
                }
                if let Ok(opts) = port.repo_checkout_options(co)
                    && opts
                        .iter()
                        .any(|o| o.path.canonicalize().ok().as_ref() == Some(&cand_canon))
                {
                    matched = Some((rel, cand_canon));
                    break;
                }
            }
            matched.ok_or_else(|| "指定目录不是本区已登记仓库的有效检出".to_owned())
        } else {
            let primary = pick_repo(&profile.repositories, repo_arg)?;
            let rel = primary.relative_path.display().to_string();
            Ok((rel, ws_root.join(&primary.relative_path)))
        }
    }

    /// 查找当前需求是否为已立项研发需求；若已立项但不可建树则返回 `Blocked` 阻止回退为观测树。
    fn lookup_managed_dev_target(
        &self,
        entry: &WorkspaceRef,
        req_id: &str,
        repo_rel: &str,
    ) -> ManagedTargetLookup {
        let scoped = self.db.scoped(entry.clone());
        let Ok(VaultStatus::Ready(vault)) = scoped.inspect_vault(entry) else {
            return ManagedTargetLookup::Unmanaged;
        };
        let Ok(sources) = vault.collect(None, None) else {
            return ManagedTargetLookup::Unmanaged;
        };
        let library = Library::assemble(entry.key, &sources);
        let Some(page) = library
            .find(&DocKey {
                workspace: entry.key,
                id: req_id.to_owned(),
            })
            .filter(|p| p.document.kind == Kind::Requirement)
        else {
            return ManagedTargetLookup::Unmanaged;
        };
        let Some(proj) = page.document.project.clone() else {
            return ManagedTargetLookup::Unmanaged;
        };
        if page.document.state.as_deref() == Some("done") {
            return ManagedTargetLookup::Blocked(
                "受管需求已完成，禁止直接新建工作树；请先在桌面端重开轮次".into(),
            );
        }
        if proj.workflow != Workflow::Development || proj.closure.is_some() {
            return ManagedTargetLookup::Blocked("只读调查或已结案需求禁止创建开发工作树".into());
        }
        match vault.approved(page) {
            Ok(true) => {}
            Ok(false) => {
                return ManagedTargetLookup::Blocked(
                    "需求立项收据核验不通过，已阻止创建工作树".into(),
                );
            }
            Err(e) => {
                return ManagedTargetLookup::Blocked(format!("核验需求立项收据失败 · {e}"));
            }
        }
        let Some(item) = proj
            .repositories
            .iter()
            .find(|r| r.repo == repo_rel)
            .cloned()
        else {
            return ManagedTargetLookup::Blocked(format!(
                "仓库 {repo_rel} 不在该需求已确认的分工范围内；请先调用 requirement_plan_draft 传入该仓追加分工（策略允许时自动生效），或在 GitSpace 桌面端「多仓工作树矩阵」点击「追加分工仓」后再建树"
            ));
        };
        ManagedTargetLookup::ManagedDev(page.clone(), Box::new(proj), Box::new(item))
    }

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
        let ws_canon = entry.root.path.canonicalize().ok();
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
            let journal = TreePort::journal(&port, co).unwrap_or_default();
            for opt in options {
                let req_id = if opt.is_primary {
                    None
                } else {
                    let opt_canon = opt.path.canonicalize().ok();
                    journal
                        .bindings
                        .iter()
                        .find(|b| {
                            ws_canon.as_ref().is_some_and(|wr| {
                                let bp = wr.join(&b.checkout.relative_path);
                                bp == opt.path
                                    || opt_canon
                                        .as_ref()
                                        .is_some_and(|c| bp.canonicalize().ok().as_ref() == Some(c))
                            }) || b.location.path == opt.path
                        })
                        .and_then(|b| b.owner.as_ref().map(|t| t.key.id.clone()))
                        .or_else(|| extract_req_id(&opt.branch, &opt.path))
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

            if self
                .db
                .manual(entry.key)
                .map_err(|e| format!("检查人工验收保护状态失败 · {e}"))?
            {
                return Err("本区处于人工验收保护期，已阻止通过 MCP 创建工作树".into());
            }

            // 若需求已立项且核准为研发交付，统一走受管 Layout + Journal；被拦截的受管状态禁止回退为观测树。
            match self.lookup_managed_dev_target(&entry, req_id, &repo_rel) {
                ManagedTargetLookup::ManagedDev(page, proj, item) => {
                    return self.create_managed_worktree_from_mcp(
                        &entry,
                        primary,
                        &repo_rel,
                        &ws_root,
                        &primary_root,
                        page,
                        &proj,
                        &item,
                        opt_str(args, "base_branch"),
                        opt_str(args, "slug"),
                    );
                }
                ManagedTargetLookup::Blocked(reason) => return Err(reason),
                ManagedTargetLookup::Unmanaged => {}
            }

            let (policy, effective) = self.resolve_effective_policy(
                &entry,
                &repo_rel,
                None,
                gitspace_domain::policy::DEFAULT_PROJECT_CEILING,
            )?;
            let perms_conflicted = effective
                .fields
                .get("permissions")
                .is_some_and(|f| f.conflict.is_some());
            if perms_conflicted
                || !effective.allowed.contains(&Operation::Mount)
                || !effective.allowed.contains(&Operation::McpEdit)
                || effective.conflicted()
            {
                return Err(
                    "当前项目或仓库策略不允许挂载工作树（permissions 须同时包含 mount 与 mcp_edit 且无冲突）"
                        .into(),
                );
            }
            let inputs = gitspace_application::policy::PolicyStore::inputs(
                self.db,
                entry.key,
                gitspace_application::policy::Source::Active,
            )
            .map_err(|e| format!("读取已激活策略失败 · {e}"))?;
            policy
                .allows_git_action_with_global(
                    Some(&inputs.global),
                    &repo_rel,
                    gitspace_domain::history::GitAction::WorktreeAdd,
                )
                .map_err(|e| format!("当前策略不允许新建分支/工作树 · {e}"))?;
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
            let now_secs = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_secs() as i64)
                .unwrap_or(0);
            let date = today_yyyymmdd_from_unix_secs(now_secs);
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
                        "binding_kind": "linked_observed",
                        "cleanup_hint": "该工作树为轻量观测树，未纳入受管 Journal；完成或无需修改时请预览安全清理（保留分支），立项后可在桌面端预览认领。",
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
            port.ensure_path_vacant(entry.key, &rel_path)
                .map_err(|e| format!("目标工作树路径不可用 · {e}"))?;
            ensure_safe_parent_components(&ws_root, &target_path)?;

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
                .or_else(|| {
                    effective
                        .template
                        .as_ref()
                        .and_then(|t| t.branch.as_ref().or(t.upstream.as_ref()))
                        .map(|b| b.name().to_owned())
                })
                .ok_or_else(|| {
                    "主检出处于游离 HEAD 且未配置默认基线分支，请显式传入 base_branch 参数"
                        .to_owned()
                })?;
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
            let auto_sync_seeds = effective.auto_sync_init_files().unwrap_or_else(|| {
                self.db
                    .load_app_prefs()
                    .map(|p| p.git.auto_sync_init_files)
                    .unwrap_or(true)
            });
            let seed_report = if !auto_sync_seeds {
                crate::registry::trees::SeedSyncReport::default()
            } else {
                match gitspace_domain::trees::seed_entries(&effective) {
                    Ok(entries) => crate::registry::trees::files::sync_seeds_between(
                        &primary_root,
                        &target_path,
                        &entries,
                    ),
                    Err(e) => crate::registry::trees::SeedSyncReport {
                        warnings: vec![format!("初始化白名单解析失败，已跳过同步：{e}")],
                        ..Default::default()
                    },
                }
            };

            let mut payload = json!({
                "workspace": entry.key.0.to_string(),
                "repo": repo_rel,
                "req_id": req_id,
                "slug": slug,
                "branch": branch,
                "base_branch": base_branch,
                "base_oid": base_oid.as_str(),
                "path": target_path.display().to_string(),
                "binding_kind": "linked_observed",
                "cleanup_hint": "该工作树为轻量观测树，未纳入受管 Journal；完成或无需修改时请预览安全清理（保留分支），立项后可在桌面端预览认领。",
                "reused": false,
            });
            if !seed_report.is_empty()
                && let Ok(val) = serde_json::to_value(&seed_report)
                && let Some(obj) = payload.as_object_mut()
            {
                obj.insert("init_files".into(), val);
            }
            Ok(payload)
        })();
        let audit_err = record_workspace_event(
            self.db,
            entry.key,
            client,
            "worktree_create",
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

    #[allow(clippy::too_many_arguments)]
    fn create_managed_worktree_from_mcp(
        &self,
        entry: &WorkspaceRef,
        primary: &CheckoutIdentity,
        repo_rel: &str,
        ws_root: &Path,
        primary_root: &Path,
        page: std::sync::Arc<Page>,
        proj: &Project,
        item: &gitspace_domain::documents::Assignment,
        base_branch_arg: Option<&str>,
        slug_arg: Option<&str>,
    ) -> Result<Value, String> {
        if self
            .db
            .manual(entry.key)
            .map_err(|e| format!("检查人工验收保护状态失败 · {e}"))?
        {
            return Err("本区处于人工验收保护期，已阻止通过 MCP 创建工作树".into());
        }
        let scoped = self.db.scoped(entry.clone());
        let catalog = scoped
            .load()
            .map_err(|e| format!("读取工作区目录失败 · {e}"))?;
        let port = LocalWorkspace::new(scoped, catalog.clone());
        let (task, proposed) = if catalog.active == Some(entry.key) {
            let (task, policy_plan) =
                task_for(&port, &page, repo_rel).map_err(|e| format!("核验受管任务失败 · {e}"))?;
            (task, policy_plan.repositories()[0].proposed.clone())
        } else {
            let actual_fp =
                Fingerprint::of(primary).map_err(|e| format!("计算仓库身份失败 · {e}"))?;
            if actual_fp.0 != item.checkout {
                return Err("仓库检出身份与立项记录不符，拒绝创建工作树".into());
            }
            let round = page
                .document
                .round
                .ok_or_else(|| "受管需求缺少轮次字段".to_owned())?;
            let (_, proposed) = self.resolve_effective_policy(
                entry,
                repo_rel,
                Some(&item.overrides),
                &[Operation::Mount],
            )?;
            (
                Task {
                    key: page.document.key.clone(),
                    opened: proj.opened_by,
                    round,
                    primary: primary.clone(),
                },
                proposed,
            )
        };
        if proposed.conflicted() {
            return Err("策略配置存在冲突，请先在桌面端核对配置".into());
        }
        if !proposed.allowed.contains(&Operation::Mount) {
            return Err("当前项目或仓库策略不允许挂载工作树（permissions 未包含 mount）".into());
        }
        let (style, max_chars) = slug_policy(&proposed)?;
        let validated_explicit = slug_arg
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|raw| {
                resolve_slug(
                    Some(raw),
                    page.document.slug.as_deref(),
                    Some(page.document.title.as_str()),
                    style,
                    max_chars,
                )
            })
            .transpose()?;
        let chosen_slug = validated_explicit
            .as_deref()
            .or(page.document.slug.as_deref());
        let now_secs = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs() as i64);
        let layout = Layout::resolve_with_slug_at(
            &task,
            chosen_slug,
            Some(page.document.title.as_str()),
            &proposed,
            now_secs,
        )?;
        let rel_str = layout.path.display().to_string();
        if !safe_relative(&rel_str) {
            return Err(format!("计算出的受管工作树路径不安全：{rel_str}"));
        }
        if !branch_name(&layout.branch) {
            return Err(format!("计算出的受管分支名无效：{}", layout.branch));
        }

        // 与 `apply_tree` 保持一致加锁顺序：workspace 锁 → repo 锁。
        let _reg_lock = self
            .db
            .lock_workspace(primary.repo.workspace)
            .map_err(|e| format!("获取工作区锁失败 · {e}"))?;
        let _repo_lock = port
            .repo_lock(primary)
            .map_err(|e| format!("获取仓库锁失败 · {e}"))?;
        let journal =
            TreePort::journal(&port, primary).map_err(|e| format!("读取受管绑定失败 · {e}"))?;
        let task_fp = Fingerprint::of(&task).map_err(|e| format!("计算任务摘要失败 · {e}"))?;
        if journal
            .steps
            .iter()
            .any(|s| s.task == task_fp && s.state == ResultState::Started)
        {
            return Err("上次建树步骤中断未核实，请先在桌面端核对现场".into());
        }
        if let Some(existing_b) = journal
            .task(&task)
            .map_err(|e| format!("检查任务绑定失败 · {e}"))?
        {
            let verified_path = port
                .bound_root(primary, &existing_b.checkout)
                .map_err(|e| {
                    format!(
                        "受管绑定记录存在但工作树目录已失效或不存在，请在桌面端核对或重开轮次 · {e}"
                    )
                })?;
            let (synced_state, transitioned, sync_warning) =
                port.try_sync_managed_start_locked(page.document.key.clone());
            let mut payload = json!({
                "workspace": entry.key.0.to_string(),
                "repo": repo_rel,
                "req_id": page.document.key.id,
                "slug": chosen_slug,
                "branch": existing_b.branch,
                "path": verified_path.display().to_string(),
                "binding_kind": "managed",
                "is_claimed": existing_b.claimed,
                "receipt": existing_b.receipt.to_string(),
                "reused": true,
                "requirement_state": synced_state.or_else(|| page.document.state.clone()),
                "lifecycle_transitioned": transitioned,
            });
            if let Some(warn) = sync_warning
                && let Some(obj) = payload.as_object_mut()
            {
                obj.insert("lifecycle_sync_warning".into(), json!(warn));
            }
            return Ok(payload);
        }

        port.ensure_path_vacant_locked(task.key.workspace, &layout.path)
            .map_err(|e| format!("受管目标路径不可用 · {e}"))?;
        let target_path = ws_root.join(&layout.path);
        if target_path.symlink_metadata().is_ok() {
            return Err(format!(
                "目标路径已存在且未登记为工作树：{}",
                target_path.display()
            ));
        }
        let snap =
            gitspace_git::inspect(primary_root).map_err(|e| format!("读取主检出状态失败 · {e}"))?;
        let history_for_base =
            gitspace_application::history::HistoryReader::history(&port, primary, None, 1).ok();
        let base_branch = base_branch_arg
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .or_else(|| {
                history_for_base
                    .as_ref()
                    .and_then(|h| Baseline::resolve(h, &proposed, false).ok().map(|b| b.name))
            })
            .or_else(|| match &snap.head {
                Head::Branch(name) => Some(name.clone()),
                Head::Detached(_) => None,
            })
            .or_else(|| {
                proposed
                    .template
                    .as_ref()
                    .and_then(|t| t.branch.as_ref().or(t.upstream.as_ref()))
                    .map(|b| b.name().to_owned())
            })
            .ok_or_else(|| {
                "主检出处于游离 HEAD 且未配置默认基线分支，请显式传入 base_branch 参数".to_owned()
            })?;
        let base_oid = gitspace_git::trees::resolve(primary_root, &base_branch)
            .map_err(|e| format!("解析基准分支 {base_branch} 失败 · {e}"))?;

        ensure_safe_parent_components(ws_root, &target_path)?;
        if let Some(parent) = target_path.parent() {
            fs::create_dir_all(parent).map_err(|e| format!("创建工作树父目录失败 · {e}"))?;
            let parent_canon = parent
                .canonicalize()
                .map_err(|e| format!("核验工作树父目录失败 · {e}"))?;
            if !parent_canon.starts_with(ws_root) {
                return Err("工作树父目录越出工作区边界，拒绝创建".into());
            }
        }
        let operation = Uuid::new_v4();
        let plan_digest = Fingerprint::of(&(
            "mcp_worktree_create",
            &task,
            &layout.path,
            &layout.branch,
            &base_oid,
        ))
        .map_err(|e| format!("计算计划摘要失败 · {e}"))?;
        // 写前落盘意图记录，确保中断时可核对现场，绝不无记录产生副作用。
        port.begin_mcp_managed_step(primary, &task, operation, &plan_digest)
            .map_err(|e| format!("写入建树意图记录失败 · {e}"))?;
        // 意图落盘后释放工作区锁，避免慢 Git 建树阻塞其他操作；物理仓锁 `_repo_lock` 仍独占。
        drop(_reg_lock);
        if let Err(e) =
            gitspace_git::trees::mount(primary_root, &target_path, &layout.branch, &base_oid, true)
        {
            if matches!(
                target_path.symlink_metadata(),
                Err(err) if err.kind() == std::io::ErrorKind::NotFound
            ) {
                let _ = port.abort_mcp_managed_step(primary, operation);
            }
            return Err(format!("创建受管工作树失败 · {e}"));
        }

        let binding = port
            .finish_mcp_managed_binding(
                primary,
                task,
                &layout.path,
                &layout.branch,
                &base_oid,
                operation,
                plan_digest,
            )
            .map_err(|e| format!("登记受管工作树凭据失败 · {e}"))?;
        let auto_sync_seeds = proposed.auto_sync_init_files().unwrap_or_else(|| {
            self.db
                .load_app_prefs()
                .map(|p| p.git.auto_sync_init_files)
                .unwrap_or(true)
        });
        // 同步 init.copy / init.link 白名单文件，但不写入 seed-* Verified 收据，
        // 以便允许用户后续按工作树自定义忽略文件而不阻断 review::open 与 delivery::inspect。
        let seed_report = if auto_sync_seeds {
            crate::registry::trees::files::sync_seeds_between(
                primary_root,
                &target_path,
                &layout.files,
            )
        } else {
            crate::registry::trees::SeedSyncReport::default()
        };
        // 严格遵守加锁顺序：先释放物理仓锁，再重获工作区锁推进需求生命周期状态。
        drop(_repo_lock);
        let _reg_lock = self
            .db
            .lock_workspace(primary.repo.workspace)
            .map_err(|e| format!("获取工作区锁失败 · {e}"))?;
        let (synced_state, transitioned, sync_warning) =
            port.try_sync_managed_start_locked(page.document.key.clone());
        let mut payload = json!({
            "workspace": entry.key.0.to_string(),
            "repo": repo_rel,
            "req_id": page.document.key.id,
            "slug": chosen_slug,
            "branch": binding.branch,
            "base_branch": base_branch,
            "base_oid": base_oid.as_str(),
            "path": target_path.display().to_string(),
            "binding_kind": "managed",
            "is_claimed": binding.claimed,
            "receipt": operation.to_string(),
            "reused": false,
            "requirement_state": synced_state.or_else(|| page.document.state.clone()),
            "lifecycle_transitioned": transitioned,
        });
        if !seed_report.is_empty()
            && let Ok(val) = serde_json::to_value(&seed_report)
            && let Some(obj) = payload.as_object_mut()
        {
            obj.insert("init_files".into(), val);
        }
        if let Some(warn) = sync_warning
            && let Some(obj) = payload.as_object_mut()
        {
            obj.insert("lifecycle_sync_warning".into(), json!(warn));
        }
        Ok(payload)
    }

    pub(super) fn tool_repo_status(&self, args: &Value) -> Result<Value, String> {
        let (entry, _) = self.resolve_workspace(opt_str(args, "workspace"))?;
        let profile = self.read_profile(&entry)?;
        let (repo_rel, target_dir) = self.resolve_registered_checkout(
            &entry,
            &profile,
            opt_str(args, "repo"),
            opt_str(args, "worktree_path"),
        )?;

        let snap = gitspace_git::inspect_checkout(&target_dir, false)
            .map_err(|e| format!("读取仓库状态失败 · {e}"))?;
        let (_, git_dir) = gitspace_git::inspect_linked(&target_dir)
            .map_err(|e| format!("定位 Git 管理目录失败 · {e}"))?;
        let mut status = gitspace_git::history::read_status(&target_dir, &git_dir)
            .map_err(|e| format!("读取文件变更失败 · {e}"))?;
        let scoped = self.db.scoped(entry.clone());
        let catalog = scoped
            .load()
            .map_err(|e| format!("读取工作区目录失败 · {e}"))?;
        let port = LocalWorkspace::new(scoped, catalog);
        let co_opt = profile
            .repositories
            .iter()
            .find(|r| r.relative_path.display().to_string() == repo_rel)
            .and_then(|primary| {
                let primary_dir = entry.root.path.join(&primary.relative_path);
                if primary_dir.canonicalize().ok() == target_dir.canonicalize().ok() {
                    Some(primary.clone())
                } else {
                    port.resolve_worktree(primary, &target_dir).ok()
                }
            });
        if let Some(co) = co_opt.as_ref() {
            port.annotate_operation_ownership(co, &mut status);
        }
        let conflict_count = status
            .changes
            .iter()
            .filter(|c| c.side == Side::Conflict)
            .count();
        let staged_count = status
            .changes
            .iter()
            .filter(|c| c.side == Side::Index)
            .count();
        let index_locked = status
            .operation_detail
            .as_ref()
            .is_some_and(|d| d.lock.is_some());
        let operation_phase = status.operation_phase();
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
                    Side::TreeToWorking { .. } => "checkpoint_to_worktree",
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
            "operation_kind": status.operation_kind,
            "operation_phase": operation_phase,
            "operation_external": status.operation_external,
            "index_locked": index_locked,
            "operation_detail": status.operation_detail,
            "conflict_count": conflict_count,
            "staged_count": staged_count,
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
                    let mut status = gitspace_git::history::read_status(&target_dir, &git_dir).ok();
                    if let Some(st) = status.as_mut() {
                        port.annotate_operation_ownership(co, st);
                    }
                    let branch = match &snap.head {
                        Head::Branch(name) => Some(name.clone()),
                        Head::Detached(_) => None,
                    };
                    let (ahead, behind) = status
                        .as_ref()
                        .and_then(|s| s.ahead_behind)
                        .unwrap_or((0, 0));
                    let dirty_count = status.as_ref().map(|s| s.changes.len()).unwrap_or(0);
                    let conflict_count = status
                        .as_ref()
                        .map(|s| {
                            s.changes
                                .iter()
                                .filter(|c| c.side == Side::Conflict)
                                .count()
                        })
                        .unwrap_or(0);
                    let operation = status.as_ref().and_then(|s| s.operation.clone());
                    let operation_kind = status.as_ref().and_then(|s| s.operation_kind);
                    let operation_phase = status.as_ref().map(|s| s.operation_phase());
                    repos_out.push(json!({
                        "repo": rel,
                        "branch": branch,
                        "dirty_count": dirty_count,
                        "conflict_count": conflict_count,
                        "ahead": ahead,
                        "behind": behind,
                        "operation": operation,
                        "operation_kind": operation_kind,
                        "operation_phase": operation_phase,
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
        let repo_arg = opt_str(args, "repo")
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let wt_arg = opt_str(args, "worktree_path")
            .map(str::trim)
            .filter(|s| !s.is_empty());
        if repo_arg.is_none() && wt_arg.is_none() {
            return Err("缺少必填参数：repo（或传入 worktree_path）".into());
        }
        let staged = args.get("staged").and_then(Value::as_bool).unwrap_or(false);
        let limit = args
            .get("limit")
            .and_then(Value::as_u64)
            .unwrap_or(100)
            .clamp(1, 200) as usize;
        let (entry, _) = self.resolve_workspace(opt_str(args, "workspace"))?;
        let profile = self.read_profile(&entry)?;
        let (rel, target_dir) =
            self.resolve_registered_checkout(&entry, &profile, repo_arg, wt_arg)?;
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
            "path": target_dir.display().to_string(),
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
