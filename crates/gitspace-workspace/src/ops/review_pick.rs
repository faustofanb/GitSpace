//! Human-confirmed transfer from a task checkout to the repository's checked-out delivery branch.
use super::{RepoOpOutcome, cherry_pick_under_lock};
use crate::config::ResolvedRepoConfig;
use crate::error::{Result, WorkspaceError};
use crate::git_cmd::{lock_repo, resolve_common_dir, run_git};
use crate::scanner::TaskRepoWorktree;
use std::collections::HashSet;
use std::path::{Path, PathBuf};

/// Capture exact refs and locations so a stale preview can never target a different branch.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReviewPick {
    pub repo_id: String,
    pub source_branch: String,
    pub target_branch: String,
    pub target_path: PathBuf,
    pub tracking: Option<String>,
    pub pending: Vec<(String, String)>,
    pub applied: usize,
    pub blocked: Option<String>,
    source_path: PathBuf,
    source_head: String,
    target_head: String,
    base: String,
}

/// Report uncommitted changes and interrupted operations without touching the target.
fn blocked_reason(dir: &Path) -> Result<Option<String>> {
    let git_dir = PathBuf::from(run_git(dir, &["rev-parse", "--absolute-git-dir"])?.trim_end());
    for marker in [
        "CHERRY_PICK_HEAD",
        "MERGE_HEAD",
        "REVERT_HEAD",
        "rebase-apply",
        "rebase-merge",
        "sequencer",
        "BISECT_LOG",
        "index.lock",
    ] {
        if git_dir.join(marker).try_exists()? {
            return Ok(Some(format!(
                "目标仓库存在 {marker}，请先处理进行中的 Git 操作"
            )));
        }
    }
    if !run_git(
        dir,
        &[
            "status",
            "--porcelain=v1",
            "-z",
            "--untracked-files=normal",
            "--ignore-submodules=none",
        ],
    )?
    .is_empty()
    {
        return Ok(Some("目标工作树有未提交改动，请先处理".into()));
    }
    Ok(None)
}

/// A symbolic branch name is required. Detached HEAD is never a delivery destination.
fn branch(path: &Path) -> Result<String> {
    let name = run_git(path, &["symbolic-ref", "--quiet", "HEAD"])?;
    name.trim_end()
        .strip_prefix("refs/heads/")
        .map(str::to_owned)
        .ok_or_else(|| WorkspaceError::SafetyBlocked("请先检出本地分支".into()))
}

/// Gather only task commits since the recorded base or the local template fork.
/// Compare patch IDs as well as ancestry to catch previously cherry-picked commits.
pub fn preview(task: &TaskRepoWorktree, repo: &ResolvedRepoConfig) -> Result<ReviewPick> {
    let source = &task.worktree_path;
    let target = &repo.abs_path;
    let source_common = resolve_common_dir(source);
    if task.repo_id != repo.id
        || task.main_repo_path != *target
        || source_common.is_none()
        || source_common != resolve_common_dir(target)
    {
        return Err(WorkspaceError::SafetyBlocked(
            "任务与目标不属于同一 Git 仓库".into(),
        ));
    }
    let source_branch = branch(source)?;
    let target_branch = branch(target)?;
    if task.branch.as_ref() != Some(&source_branch) || source_branch == target_branch {
        return Err(WorkspaceError::SafetyBlocked(
            "任务分支已变化，请刷新工作区".into(),
        ));
    }
    let tracking = run_git(
        target,
        &[
            "for-each-ref",
            "--format=%(upstream:short)",
            &format!("refs/heads/{target_branch}"),
        ],
    )?;
    let tracking = (!tracking.trim().is_empty()).then(|| tracking.trim().to_owned());
    let configured = repo.template_branches.iter().chain(&repo.release_branches);
    let target_ok = if repo.template_branches.is_empty() && repo.release_branches.is_empty() {
        tracking.is_some()
    } else {
        configured.clone().any(|b| b == &target_branch)
    };
    if !target_ok || repo.default_branch.as_ref() == Some(&target_branch) {
        let expected = configured.cloned().collect::<Vec<_>>().join(" / ");
        return Err(WorkspaceError::SafetyBlocked(format!(
            "主仓当前为 {target_branch}，请先检出推送分支 {expected}。不会自动切换或写入本地模板"
        )));
    }
    let source_head = run_git(source, &["rev-parse", "HEAD"])?.trim().to_owned();
    let target_head = run_git(target, &["rev-parse", "HEAD"])?.trim().to_owned();
    let template = task
        .local_template_branch
        .as_ref()
        .or(repo.default_branch.as_ref());
    let base_ref = match task
        .base_revision
        .as_deref()
        .filter(|s| !s.trim().is_empty())
    {
        Some(oid)
            if (7..=64).contains(&oid.len()) && oid.bytes().all(|c| c.is_ascii_hexdigit()) =>
        {
            oid.to_owned()
        }
        Some(_) => return Err(WorkspaceError::SafetyBlocked("无法确认任务基线版本".into())),
        None => format!(
            "refs/heads/{}",
            template.map(String::as_str).unwrap_or(&target_branch)
        ),
    };
    let base = run_git(source, &["merge-base", &base_ref, &source_head])?
        .trim()
        .to_owned();
    if task
        .base_revision
        .as_ref()
        .is_some_and(|r| !r.is_empty() && !base.starts_with(r))
    {
        return Err(WorkspaceError::SafetyBlocked(
            "工作树已变基，请核对任务起点".into(),
        ));
    }
    let range = format!("{base}..{source_head}");
    if !run_git(source, &["rev-list", "--merges", "-1", &range])?.is_empty() {
        return Err(WorkspaceError::SafetyBlocked(
            "任务含合并提交，请在分支管理中逐条核对".into(),
        ));
    }
    let raw = run_git(source, &["cherry", &target_head, &source_head, &base])?;
    let plus: HashSet<_> = raw
        .lines()
        .filter_map(|line| line.strip_prefix("+ "))
        .collect();
    let history = run_git(
        source,
        &[
            "log",
            "--reverse",
            "--topo-order",
            "--format=%H%x00%s",
            &range,
            "--",
        ],
    )?;
    let mut pending = Vec::new();
    let mut applied = 0;
    for line in history.lines() {
        let Some((oid, subject)) = line.split_once('\0') else {
            continue;
        };
        if plus.contains(oid) {
            pending.push((oid.to_owned(), subject.to_owned()));
        } else {
            applied += 1;
        }
    }
    Ok(ReviewPick {
        repo_id: repo.id.clone(),
        source_branch,
        target_branch,
        tracking,
        target_path: target.clone(),
        source_path: source.clone(),
        source_head,
        target_head,
        base,
        pending,
        applied,
        blocked: blocked_reason(target)?,
    })
}

/// Revalidate under the same mutex as commits. Use the preview's chronological
/// order even when the user selects rows in another order. No checkout or push.
pub fn apply(
    task: &TaskRepoWorktree,
    repo: &ResolvedRepoConfig,
    plan: &ReviewPick,
    chosen: &[String],
) -> Result<RepoOpOutcome> {
    let mutex = lock_repo(&repo.abs_path);
    let _guard = mutex.lock().unwrap_or_else(|e| e.into_inner());
    let current = preview(task, repo)?;
    if &current != plan {
        return Err(WorkspaceError::SafetyBlocked(
            "分支、提交或工作树状态已变化，请重新预览".into(),
        ));
    }
    if let Some(reason) = current.blocked {
        return Err(WorkspaceError::SafetyBlocked(reason));
    }
    let commits: Vec<_> = current
        .pending
        .iter()
        .filter(|(oid, _)| chosen.contains(oid))
        .map(|(oid, _)| oid.clone())
        .collect();
    if commits.is_empty() || commits.len() != chosen.len() {
        return Err(WorkspaceError::SafetyBlocked(
            "请选择预览中的待优选提交".into(),
        ));
    }
    Ok(cherry_pick_under_lock(&repo.id, &repo.abs_path, &commits))
}
