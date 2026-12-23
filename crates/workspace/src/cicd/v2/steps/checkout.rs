//! Git 检出与源码准备步骤：复用主检出 `ff-only` 拉取、脏策略检查、隔离工作树与挑提交发布分支能力。

use super::{CheckoutUpdate, StepExecCtx, StepOutcome};
use crate::cicd::{
    CicdRunMode, CicdSource, CombinedCancelGuard, DirtyBranchPolicy, ReleaseCheckoutStrategy,
    ensure_safe_reusable_dir, is_aborted, process::to_git_checkout_mode,
    v2::migrate::dirty_v2_to_v1,
};
use gitspace_domain::cicd::{DirtyPolicyV2, GitCheckoutStep};
use gitspace_git::cicd::{
    ReleaseBranchOutcome, add_detached_worktree_at_oid, assemble_selective_release_branch,
    discard_worktree_changes, fetch_remote_branch_with_cancel, inspect_primary_pull_target,
    list_recent_commits, pull_primary_checkout_with_options, resolve_commit_oid,
    sync_reusable_deploy_dir,
};
use std::{collections::BTreeSet, io, sync::Arc};

/// 执行 `GitCheckout` 步骤并返回更新后的工作目录与清理句柄。
pub(super) fn run_checkout(
    ctx: &mut StepExecCtx<'_>,
    spec: &GitCheckoutStep,
) -> io::Result<StepOutcome> {
    let Some(binding) = ctx.source_binding else {
        ctx.emit("无绑定的仓库源码，跳过 Git 检出");
        return Ok(StepOutcome::default());
    };
    let Some(repo_cfg) = ctx.job.repo_binding.as_ref() else {
        ctx.emit("节点未配置 repo_binding，跳过 Git 检出");
        return Ok(StepOutcome::default());
    };
    if is_aborted(ctx.cancel, ctx.fail_abort.map(Arc::as_ref)) {
        return Err(io::Error::new(io::ErrorKind::Interrupted, "已中止"));
    }

    let dirty_policy_v2: DirtyPolicyV2 = spec
        .dirty_policy
        .or(repo_cfg.dirty_policy)
        .unwrap_or(ctx.runner.dirty_branch_policy);
    let dirty_policy = dirty_v2_to_v1(dirty_policy_v2);
    let pull_primary = spec
        .pull_before_build
        .or(repo_cfg.pull_before_build)
        .unwrap_or(ctx.runner.pull_before_primary_build);

    let update = match &binding.source {
        CicdSource::CurrentCheckout { path, label } => {
            ctx.emit(format!("预检来源 · {label} ({})", path.display()));
            let is_primary = path.canonicalize().ok() == binding.repo_root.canonicalize().ok();
            let will_pull = is_primary && pull_primary && ctx.mode != CicdRunMode::DeployOnly;
            let (_, _, raw_pre_dirty) = gitspace_git::head_status(path)?;
            let mut pre_dirty = raw_pre_dirty;
            let needs_clean_preflight =
                dirty_policy != DirtyBranchPolicy::KeepAndBuild || will_pull;
            let only_gen_dirty =
                if needs_clean_preflight && pre_dirty && !ctx.generated_files.is_empty() {
                    crate::cicd::generated_only_dirty_paths(path, ctx.generated_files)
                        .filter(|v| !v.is_empty())
                } else {
                    None
                };
            if ctx.mode == CicdRunMode::DryRun {
                if let Some(ref matched) = only_gen_dirty {
                    pre_dirty = false;
                    ctx.emit(format!(
                        "预演：仅检测到 {} 个已配置构建生成文件变动（{}），正式执行将在拉取/构建前自动还原",
                        matched.len(),
                        matched.join(", ")
                    ));
                }
                if pre_dirty {
                    ctx.emit(format!(
                        "预演提示：检测到未提交变更（当前策略：{}）",
                        dirty_policy_v2.label()
                    ));
                }
                if will_pull {
                    let (br, rem, rem_br, _) =
                        inspect_primary_pull_target(path, &repo_cfg.remote_name)?;
                    ctx.emit(format!(
                        "预演：构建前将从 {rem}/{rem_br} 快进拉取至「{br}」"
                    ));
                }
            } else if ctx.mode != CicdRunMode::DeployOnly {
                if let Some(matched) = only_gen_dirty {
                    match gitspace_git::cicd::restore_tracked_paths(path, &matched) {
                        Ok(n) => {
                            pre_dirty = false;
                            ctx.emit(format!(
                                "构建前已自动还原 {n} 个构建生成文件（{}）并继续",
                                matched.join(", ")
                            ));
                        }
                        Err(e) => {
                            ctx.emit(format!("自动还原生成文件失败，回退原脏检查策略 · {e}"));
                        }
                    }
                }
                if pre_dirty {
                    match dirty_policy {
                        DirtyBranchPolicy::Fail => {
                            return Err(io::Error::other(
                                "构建分支存在未提交变更，按当前策略已拦截（请提交/储藏或在配置中心切换脏变更策略）",
                            ));
                        }
                        DirtyBranchPolicy::DiscardAndContinue => {
                            discard_worktree_changes(path)?;
                            ctx.emit("检测到未提交变更，按策略已丢弃工作区变更并继续");
                        }
                        DirtyBranchPolicy::KeepAndBuild => {
                            if will_pull {
                                return Err(io::Error::other(
                                    "存在未提交变更且开启了构建前拉取，无法安全执行 ff-only 拉取",
                                ));
                            }
                            ctx.emit("提示：保留当前磁盘未提交变更直接打包");
                        }
                    }
                }
                if will_pull {
                    ctx.emit("构建前拉取主检出远程最新代码…");
                    let guard = ctx.fail_abort.map(|fa| {
                        CombinedCancelGuard::spawn(Arc::clone(ctx.cancel), Arc::clone(fa))
                    });
                    let flag = guard.as_ref().map(CombinedCancelGuard::flag);
                    let pulled = pull_primary_checkout_with_options(
                        path,
                        &repo_cfg.remote_name,
                        dirty_policy == DirtyBranchPolicy::DiscardAndContinue,
                        flag,
                    )?;
                    drop(guard);
                    let after_s = &pulled.after_oid[..pulled.after_oid.len().min(8)];
                    if pulled.updated {
                        ctx.emit(format!(
                            "已快进拉取 {}/{} → {after_s}",
                            pulled.remote, pulled.remote_branch
                        ));
                    } else {
                        ctx.emit(format!(
                            "主检出分支「{}」已是最新 ({after_s})",
                            pulled.branch
                        ));
                    }
                }
            }
            let (br, oid, dirty) = gitspace_git::head_status(path)?;
            CheckoutUpdate {
                work_dir: path.clone(),
                branch: br,
                commit_oid: oid.unwrap_or_default(),
                dirty,
                cleanup_worktree: None,
                cleanup_branch: None,
                base_dev_oid: None,
                release_branch: None,
                included_commits: Vec::new(),
                dropped_commits: Vec::new(),
            }
        }
        CicdSource::LocalBranch { branch } => {
            if ctx.mode == CicdRunMode::DryRun {
                let oid = resolve_commit_oid(&binding.repo_root, branch)?;
                ctx.emit(format!(
                    "预演：本地分支「{branch}」-> {}（跳过创建临时工作树）",
                    &oid[..oid.len().min(8)]
                ));
                CheckoutUpdate {
                    work_dir: binding.repo_root.clone(),
                    branch: branch.clone(),
                    commit_oid: oid,
                    dirty: false,
                    cleanup_worktree: None,
                    cleanup_branch: None,
                    base_dev_oid: None,
                    release_branch: None,
                    included_commits: Vec::new(),
                    dropped_commits: Vec::new(),
                }
            } else {
                let tmp_dir = ctx.tmp_root.join(ctx.run_id).join(&ctx.job.id);
                ctx.emit(format!("为本地分支「{branch}」创建隔离工作树…"));
                let oid =
                    gitspace_git::add_detached_worktree(&binding.repo_root, &tmp_dir, branch)?;
                CheckoutUpdate {
                    work_dir: tmp_dir.clone(),
                    branch: branch.clone(),
                    commit_oid: oid,
                    dirty: false,
                    cleanup_worktree: Some((binding.repo_root.clone(), tmp_dir)),
                    cleanup_branch: None,
                    base_dev_oid: None,
                    release_branch: None,
                    included_commits: Vec::new(),
                    dropped_commits: Vec::new(),
                }
            }
        }
        CicdSource::DevBranchLatest {
            remote,
            branch,
            fetch_remote,
            checkout_strategy,
        } => {
            let target_repo = match checkout_strategy {
                ReleaseCheckoutStrategy::ReusableDeployDir { path, .. } => path.as_path(),
                _ => binding.repo_root.as_path(),
            };
            let dev_oid = if *fetch_remote {
                let guard = ctx
                    .fail_abort
                    .map(|fa| CombinedCancelGuard::spawn(Arc::clone(ctx.cancel), Arc::clone(fa)));
                let flag = guard.as_ref().map(CombinedCancelGuard::flag);
                fetch_remote_branch_with_cancel(target_repo, remote, branch, flag)?
            } else {
                resolve_commit_oid(target_repo, branch)?
            };
            if ctx.mode == CicdRunMode::DryRun {
                ctx.emit(format!(
                    "预演：开发分支 {branch} -> {}",
                    &dev_oid[..dev_oid.len().min(8)]
                ));
                CheckoutUpdate {
                    work_dir: target_repo.to_path_buf(),
                    branch: branch.clone(),
                    commit_oid: dev_oid.clone(),
                    dirty: false,
                    cleanup_worktree: None,
                    cleanup_branch: None,
                    base_dev_oid: Some(dev_oid),
                    release_branch: None,
                    included_commits: Vec::new(),
                    dropped_commits: Vec::new(),
                }
            } else {
                let (wdir, cleanup_wt) = match checkout_strategy {
                    ReleaseCheckoutStrategy::ReusableDeployDir {
                        path,
                        allow_clean_reset,
                    } => {
                        ensure_safe_reusable_dir(path, &binding.repo_root, *allow_clean_reset)?;
                        sync_reusable_deploy_dir(path, branch, &dev_oid, *allow_clean_reset)?;
                        (path.clone(), None)
                    }
                    ReleaseCheckoutStrategy::IsolatedWorktree { keep_worktree } => {
                        let tmp_dir = ctx.tmp_root.join(ctx.run_id).join(&ctx.job.id);
                        add_detached_worktree_at_oid(&binding.repo_root, &tmp_dir, &dev_oid)?;
                        let cu =
                            (!keep_worktree).then(|| (binding.repo_root.clone(), tmp_dir.clone()));
                        (tmp_dir, cu)
                    }
                    ReleaseCheckoutStrategy::InPlaceCheckout => {
                        if dirty_policy == DirtyBranchPolicy::DiscardAndContinue {
                            let (_, _, dirty) = gitspace_git::head_status(&binding.repo_root)?;
                            if dirty {
                                discard_worktree_changes(&binding.repo_root)?;
                            }
                        }
                        sync_reusable_deploy_dir(&binding.repo_root, branch, &dev_oid, false)?;
                        (binding.repo_root.clone(), None)
                    }
                };
                CheckoutUpdate {
                    work_dir: wdir,
                    branch: branch.clone(),
                    commit_oid: dev_oid.clone(),
                    dirty: false,
                    cleanup_worktree: cleanup_wt,
                    cleanup_branch: None,
                    base_dev_oid: Some(dev_oid),
                    release_branch: None,
                    included_commits: Vec::new(),
                    dropped_commits: Vec::new(),
                }
            }
        }
        CicdSource::SelectiveReleaseBranch {
            remote,
            dev_branch,
            fetch_remote,
            new_branch,
            dropped_oids,
            keep_branch,
            checkout_strategy,
        } => {
            let target_repo = match checkout_strategy {
                ReleaseCheckoutStrategy::ReusableDeployDir { path, .. } => path.as_path(),
                _ => binding.repo_root.as_path(),
            };
            let dev_oid = if *fetch_remote {
                let guard = ctx
                    .fail_abort
                    .map(|fa| CombinedCancelGuard::spawn(Arc::clone(ctx.cancel), Arc::clone(fa)));
                let flag = guard.as_ref().map(CombinedCancelGuard::flag);
                fetch_remote_branch_with_cancel(target_repo, remote, dev_branch, flag)?
            } else {
                resolve_commit_oid(target_repo, dev_branch)?
            };
            if ctx.mode == CicdRunMode::DryRun {
                ctx.emit(format!(
                    "预演：基于 {dev_branch} 创建发布分支 {new_branch}（剔除 {} 笔）",
                    dropped_oids.len()
                ));
                CheckoutUpdate {
                    work_dir: target_repo.to_path_buf(),
                    branch: new_branch.clone(),
                    commit_oid: dev_oid.clone(),
                    dirty: false,
                    cleanup_worktree: None,
                    cleanup_branch: None,
                    base_dev_oid: Some(dev_oid),
                    release_branch: Some(new_branch.clone()),
                    included_commits: Vec::new(),
                    dropped_commits: dropped_oids.clone(),
                }
            } else {
                let recent = list_recent_commits(target_repo, &dev_oid, 200)?;
                let tmp_dir = ctx.tmp_root.join(ctx.run_id).join(&ctx.job.id);
                let git_mode =
                    to_git_checkout_mode(checkout_strategy, &binding.repo_root, &tmp_dir)?;
                let drop_set: BTreeSet<String> = dropped_oids.iter().cloned().collect();
                match assemble_selective_release_branch(
                    &binding.repo_root,
                    &git_mode,
                    &dev_oid,
                    &recent,
                    &drop_set,
                    new_branch,
                    true,
                )? {
                    ReleaseBranchOutcome::Ready {
                        branch,
                        oid,
                        work_dir,
                        picked_oids,
                        dropped_oids,
                        ..
                    } => {
                        let cu = match checkout_strategy {
                            ReleaseCheckoutStrategy::IsolatedWorktree {
                                keep_worktree: false,
                            } => Some((binding.repo_root.clone(), work_dir.clone())),
                            _ => None,
                        };
                        let cb =
                            (!keep_branch).then(|| (binding.repo_root.clone(), branch.clone()));
                        CheckoutUpdate {
                            work_dir,
                            branch,
                            commit_oid: oid,
                            dirty: false,
                            cleanup_worktree: cu,
                            cleanup_branch: cb,
                            base_dev_oid: Some(dev_oid),
                            release_branch: Some(new_branch.clone()),
                            included_commits: picked_oids,
                            dropped_commits: dropped_oids,
                        }
                    }
                    ReleaseBranchOutcome::Conflict(c) => {
                        return Err(io::Error::other(format!(
                            "挑提交重放产生冲突：{}（{}）",
                            c.subject,
                            c.conflict_files.join(", ")
                        )));
                    }
                }
            }
        }
    };

    ctx.work_dir = update.work_dir.clone();
    ctx.expr_ctx.git.branch = update.branch.clone();
    ctx.expr_ctx.git.commit = update.commit_oid.clone();
    ctx.expr_ctx.git.worktree = update.work_dir.display().to_string();
    Ok(StepOutcome {
        checkout_update: Some(update),
        ..Default::default()
    })
}
