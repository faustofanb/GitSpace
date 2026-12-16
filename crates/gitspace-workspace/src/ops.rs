//! Daily Git operations for Fork-parity workflows:
//! - File viewing (`read_file_at_ref`)
//! - Branch checkout (`checkout_branch`)
//! - Cherry-pick (`list_recent_commits`, `cherry_pick_commits`)
//! - Fetch / Pull / Push (single repo and workspace batch)
//! - Create linked worktree from any base branch (`create_worktree_from_branch`)
//! - Conditional worktree + branch cleanup preview & execution

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

use chrono::Utc;
use serde::{Deserialize, Serialize};

use crate::config::{ResolvedRepoConfig, WorkspaceConfig};
use crate::error::{Result, WorkspaceError};
use crate::git_cmd::{lock_repo, run_git, run_git_locked, run_git_status_ok, run_git_with_env};

pub mod review_pick;
use crate::hygiene::audit_workspace_hygiene_from_overview;
use crate::scanner::{WorktreeKind, scan_workspace};
use crate::settings::PullMode;

/// Lightweight commit entry for Cherry-pick and branch inspection.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CommitSummary {
    pub oid: String,
    pub short_oid: String,
    pub subject: String,
    pub author: String,
    pub date: String,
}

/// Outcome of a single-repo Git action (Fetch / Pull / Push / Checkout / Cherry-pick).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RepoOpOutcome {
    pub repo_id: String,
    pub op: String,
    pub ok: bool,
    pub message: String,
    pub conflicted_files: Vec<String>,
}

/// Request to create a new linked worktree from a chosen base branch.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CreateWorktreeRequest {
    pub repo_id: String,
    pub base_branch: String,
    pub new_branch: String,
    pub target_dir: PathBuf,
    pub copy_local_files: bool,
}

/// Result of creating a linked worktree.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CreateWorktreeOutcome {
    pub repo_id: String,
    pub branch: String,
    pub worktree_path: PathBuf,
    pub copied_local_files: Vec<String>,
}

/// Multi-condition filter criteria for previewing worktree & branch cleanup.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CleanupCriteria {
    /// Restrict to branches matching this prefix (e.g. `"praxis/"`); empty matches all non-protected.
    pub branch_prefix: String,
    /// Only match branches already merged into the repo upstream template.
    pub only_merged: bool,
    /// Only match worktrees that have zero uncommitted changes.
    pub only_clean_worktrees: bool,
    /// Optional minimum age in days since last commit on that branch.
    pub older_than_days: Option<u32>,
    /// Include empty `.worktrees/*` historical shell directories.
    pub include_empty_shells: bool,
    /// Include detached / prunable orphan worktrees.
    pub include_detached_orphans: bool,
}

impl Default for CleanupCriteria {
    fn default() -> Self {
        Self {
            branch_prefix: "praxis/".to_string(),
            only_merged: true,
            only_clean_worktrees: true,
            older_than_days: Some(14),
            include_empty_shells: true,
            include_detached_orphans: true,
        }
    }
}

/// Kind of item matched by conditional cleanup.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CleanupKind {
    WorktreeAndBranch,
    BranchOnly,
    DetachedWorktree,
    EmptyShellDir,
}

/// Previewable candidate item eligible for conditional cleanup.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CleanupCandidate {
    pub id: String,
    pub kind: CleanupKind,
    pub repo_id: String,
    pub repo_path: PathBuf,
    pub branch: Option<String>,
    pub worktree_path: Option<PathBuf>,
    pub age_days: Option<u32>,
    pub dirty_files: usize,
    pub merged: bool,
    pub reason: String,
}

/// Summary after executing selected conditional cleanup items.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ConditionalCleanupResult {
    pub removed_worktrees: usize,
    pub deleted_branches: usize,
    pub removed_empty_dirs: usize,
    pub errors: Vec<String>,
}

/// Read a file's text content either from working tree (`git_ref = None`) or from a Git revision.
pub fn read_file_at_ref(repo_dir: &Path, git_ref: Option<&str>, rel_path: &str) -> Result<String> {
    match git_ref {
        Some(rev) => {
            let spec = format!("{rev}:{rel_path}");
            run_git(repo_dir, &["show", &spec])
        }
        None => Ok(fs::read_to_string(repo_dir.join(rel_path))?),
    }
}

/// List recent commits on `branch_or_ref` (or HEAD if None) for cherry-pick / history inspection.
pub fn list_recent_commits(
    repo_dir: &Path,
    branch_or_ref: Option<&str>,
    limit: usize,
) -> Result<Vec<CommitSummary>> {
    let limit_str = limit.clamp(1, 200).to_string();
    let target = branch_or_ref.unwrap_or("HEAD");
    let raw = run_git(
        repo_dir,
        &[
            "log",
            "-n",
            &limit_str,
            "--no-merges",
            "--date=short",
            "--format=%H%x1f%h%x1f%s%x1f%an%x1f%ad",
            target,
        ],
    )?;
    let mut list = Vec::new();
    for line in raw.lines() {
        let cols: Vec<&str> = line.split('').collect();
        if cols.len() >= 5 {
            list.push(CommitSummary {
                oid: cols[0].to_string(),
                short_oid: cols[1].to_string(),
                subject: cols[2].to_string(),
                author: cols[3].to_string(),
                date: cols[4].to_string(),
            });
        }
    }
    Ok(list)
}

/// Checkout an existing local branch, or create a local tracking branch from `origin/<branch>`.
pub fn checkout_branch(repo_dir: &Path, branch: &str) -> Result<String> {
    let trimmed = branch.trim();
    if trimmed.is_empty() {
        return Err(WorkspaceError::SafetyBlocked("branch name cannot be empty".to_string()));
    }
    // If user passed `origin/foo`, check out local `foo` tracking `origin/foo`.
    if let Some(short) = trimmed.strip_prefix("origin/") {
        let local_exists = run_git_status_ok(
            repo_dir,
            &["show-ref", "--verify", "--quiet", &format!("refs/heads/{short}")],
        );
        if local_exists {
            return run_git_locked(repo_dir, &["checkout", short], &[], None);
        }
        return run_git_locked(repo_dir, &["checkout", "-b", short, "--track", trimmed], &[], None);
    }
    run_git_locked(repo_dir, &["checkout", trimmed], &[], None)
}

/// Cherry-pick one or more commit OIDs onto the current branch of `target_worktree_dir`.
/// On conflict, preserves conflict markers and reports conflicted files so GitComet's
/// built-in 3-way conflict resolver can resolve them cleanly.
pub fn cherry_pick_commits(
    repo_id: &str,
    target_worktree_dir: &Path,
    commits: &[String],
) -> RepoOpOutcome {
    let mutex = lock_repo(target_worktree_dir);
    let _guard = mutex.lock().unwrap_or_else(|e| e.into_inner());
    cherry_pick_under_lock(repo_id, target_worktree_dir, commits)
}

/// Caller owns the common Git directory lock through validation and dispatch.
fn cherry_pick_under_lock(repo_id: &str, target_worktree_dir: &Path, commits: &[String]) -> RepoOpOutcome {
    if commits.is_empty() {
        return RepoOpOutcome {
            repo_id: repo_id.to_string(),
            op: "cherry-pick".to_string(),
            ok: false,
            message: "未选择任何提交".to_string(),
            conflicted_files: Vec::new(),
        };
    }
    let mut args: Vec<&str> = vec!["cherry-pick"];
    for c in commits {
        args.push(c.as_str());
    }
    match run_git_with_env(target_worktree_dir, &args, &[], None) {
        Ok(out) => RepoOpOutcome {
            repo_id: repo_id.to_string(),
            op: "cherry-pick".to_string(),
            ok: true,
            message: format!(
                "已优选 {} 个提交：{}",
                commits.len(),
                out.lines().next().unwrap_or("ok")
            ),
            conflicted_files: Vec::new(),
        },
        Err(e) => {
            let conflicts = run_git(target_worktree_dir, &["diff", "--name-only", "--diff-filter=U"])
                .map(|s| s.lines().map(str::trim).filter(|l| !l.is_empty()).map(str::to_string).collect())
                .unwrap_or_default();
            RepoOpOutcome {
                repo_id: repo_id.to_string(),
                op: "cherry-pick".to_string(),
                ok: false,
                message: format!("优选遇冲突或失败（请在冲突解决器处理）：{e}"),
                conflicted_files: conflicts,
            }
        }
    }
}

/// Fetch all remotes with `--prune` for one repository.
pub fn fetch_repo(repo_id: &str, repo_dir: &Path) -> RepoOpOutcome {
    match run_git_locked(repo_dir, &["fetch", "--all", "--prune"], &[], None) {
        Ok(_) => RepoOpOutcome {
            repo_id: repo_id.to_string(),
            op: "fetch".to_string(),
            ok: true,
            message: "已更新远端引用".to_string(),
            conflicted_files: Vec::new(),
        },
        Err(e) => RepoOpOutcome {
            repo_id: repo_id.to_string(),
            op: "fetch".to_string(),
            ok: false,
            message: e.to_string(),
            conflicted_files: Vec::new(),
        },
    }
}

/// Pull the current branch of `repo_dir` honoring `PullMode`.
pub fn pull_repo(repo_id: &str, repo_dir: &Path, mode: PullMode) -> RepoOpOutcome {
    let args: &[&str] = match mode {
        PullMode::FfOnly => &["pull", "--ff-only"],
        PullMode::Rebase => &["pull", "--rebase", "--autostash"],
        PullMode::Merge => &["pull", "--no-edit"],
    };
    match run_git_locked(repo_dir, args, &[], None) {
        Ok(out) => RepoOpOutcome {
            repo_id: repo_id.to_string(),
            op: "pull".to_string(),
            ok: true,
            message: out.lines().next().unwrap_or("已拉取最新代码").to_string(),
            conflicted_files: Vec::new(),
        },
        Err(e) => RepoOpOutcome {
            repo_id: repo_id.to_string(),
            op: "pull".to_string(),
            ok: false,
            message: e.to_string(),
            conflicted_files: Vec::new(),
        },
    }
}

/// Push the current branch of `repo_dir` to `origin` (with `-u` when `set_upstream` is true).
pub fn push_repo(repo_id: &str, repo_dir: &Path, set_upstream: bool) -> RepoOpOutcome {
    let branch = match run_git(repo_dir, &["symbolic-ref", "--short", "HEAD"]) {
        Ok(b) if !b.trim().is_empty() => b.trim().to_string(),
        _ => {
            return RepoOpOutcome {
                repo_id: repo_id.to_string(),
                op: "push".to_string(),
                ok: false,
                message: "当前处于 detached HEAD，拒绝推送".to_string(),
                conflicted_files: Vec::new(),
            };
        }
    };
    let res = if set_upstream {
        run_git_locked(repo_dir, &["push", "-u", "origin", &branch], &[], None)
    } else {
        run_git_locked(repo_dir, &["push"], &[], None)
    };
    match res {
        Ok(out) => RepoOpOutcome {
            repo_id: repo_id.to_string(),
            op: "push".to_string(),
            ok: true,
            message: if out.trim().is_empty() { format!("已推送分支 {branch}") } else { out.trim().to_string() },
            conflicted_files: Vec::new(),
        },
        Err(e) => RepoOpOutcome {
            repo_id: repo_id.to_string(),
            op: "push".to_string(),
            ok: false,
            message: e.to_string(),
            conflicted_files: Vec::new(),
        },
    }
}

/// Batch fetch all existing repositories in a workspace.
pub fn batch_fetch_workspace(ws: &WorkspaceConfig) -> Vec<RepoOpOutcome> {
    ws.repositories
        .iter()
        .filter(|r| r.abs_path.is_dir() && r.abs_path.join(".git").exists())
        .map(|r| fetch_repo(&r.id, &r.abs_path))
        .collect()
}

/// Batch pull all existing repositories in a workspace.
pub fn batch_pull_workspace(ws: &WorkspaceConfig, mode: PullMode) -> Vec<RepoOpOutcome> {
    ws.repositories
        .iter()
        .filter(|r| r.abs_path.is_dir() && r.abs_path.join(".git").exists())
        .map(|r| pull_repo(&r.id, &r.abs_path, mode))
        .collect()
}

/// Create a linked worktree from `req.base_branch` on a new branch `req.new_branch`,
/// optionally copying `local_files` from the repository's local template worktree.
pub fn create_worktree_from_branch(
    ws: &WorkspaceConfig,
    req: &CreateWorktreeRequest,
) -> Result<CreateWorktreeOutcome> {
    let repo = ws
        .find_repo(&req.repo_id)
        .ok_or_else(|| WorkspaceError::NotFound(format!("repo {} in {}", req.repo_id, ws.id)))?;
    let new_br = req.new_branch.trim();
    let base_br = req.base_branch.trim();
    if new_br.is_empty() || base_br.is_empty() {
        return Err(WorkspaceError::SafetyBlocked("新分支名与基准分支均不能为空".to_string()));
    }
    if req.target_dir.exists() {
        return Err(WorkspaceError::SafetyBlocked(format!(
            "目标目录已存在：{}",
            req.target_dir.display()
        )));
    }
    if let Some(parent) = req.target_dir.parent() {
        fs::create_dir_all(parent)?;
    }

    let target_str = req.target_dir.to_string_lossy().to_string();
    let branch_exists = run_git_status_ok(
        &repo.abs_path,
        &["show-ref", "--verify", "--quiet", &format!("refs/heads/{new_br}")],
    );
    if branch_exists {
        run_git_locked(&repo.abs_path, &["worktree", "add", &target_str, new_br], &[], None)?;
    } else {
        run_git_locked(
            &repo.abs_path,
            &["worktree", "add", "-b", new_br, &target_str, base_br],
            &[],
            None,
        )?;
    }

    let mut copied = Vec::new();
    if req.copy_local_files {
        let source_root = if repo.template_worktree_path.is_dir() {
            &repo.template_worktree_path
        } else {
            &repo.abs_path
        };
        for rel in &repo.local_files {
            let src = source_root.join(rel);
            let dst = req.target_dir.join(rel);
            if src.is_file() {
                if let Some(parent) = dst.parent() {
                    let _ = fs::create_dir_all(parent);
                }
                if fs::copy(&src, &dst).is_ok() {
                    copied.push(rel.clone());
                }
            }
        }
    }

    Ok(CreateWorktreeOutcome {
        repo_id: repo.id.clone(),
        branch: new_br.to_string(),
        worktree_path: req.target_dir.clone(),
        copied_local_files: copied,
    })
}

/// Preview all worktrees, branches, and shell directories matching `criteria`.
/// Protected branches (`release_branches`, `template_branches`, `default_branch`, and
/// `extra_protected`) are NEVER returned as deletion candidates.
pub fn preview_conditional_cleanup(
    ws: &WorkspaceConfig,
    criteria: &CleanupCriteria,
    extra_protected: &[String],
) -> Result<Vec<CleanupCandidate>> {
    let overview = scan_workspace(ws)?;
    let hygiene = audit_workspace_hygiene_from_overview(ws, &overview);
    let now_ts = Utc::now().timestamp();
    let mut candidates = Vec::new();

    // 1. Empty `.worktrees/*` shell dirs.
    if criteria.include_empty_shells {
        for dir in hygiene.empty_worktree_dirs {
            candidates.push(CleanupCandidate {
                id: format!("shell:{}", dir.display()),
                kind: CleanupKind::EmptyShellDir,
                repo_id: "workspace".to_string(),
                repo_path: ws.root_dir.clone(),
                branch: None,
                worktree_path: Some(dir),
                age_days: None,
                dirty_files: 0,
                merged: true,
                reason: "历史空壳 .worktrees 目录（无活跃工作树）".to_string(),
            });
        }
    }

    for (repo_cfg, repo_st) in ws.repositories.iter().zip(overview.repositories.iter()) {
        if !repo_st.exists {
            continue;
        }
        let protected = build_protected_set(repo_cfg, extra_protected);
        let merged_set = collect_merged_branches(repo_cfg);
        let branch_ages = collect_branch_ages_days(&repo_cfg.abs_path, now_ts);
        let mut seen_wt_branches: HashSet<String> = HashSet::new();

        // 2. Task & detached worktrees.
        for wt in &repo_st.worktrees {
            if matches!(wt.kind, WorktreeKind::Main | WorktreeKind::LocalTemplate) {
                continue;
            }
            if wt.detached || wt.prunable {
                if criteria.include_detached_orphans && (!criteria.only_clean_worktrees || wt.dirty_files == 0) {
                    candidates.push(CleanupCandidate {
                        id: format!("orphan:{}:{}", repo_cfg.id, wt.path.display()),
                        kind: CleanupKind::DetachedWorktree,
                        repo_id: repo_cfg.id.clone(),
                        repo_path: repo_cfg.abs_path.clone(),
                        branch: None,
                        worktree_path: Some(wt.path.clone()),
                        age_days: None,
                        dirty_files: wt.dirty_files,
                        merged: false,
                        reason: "游离 detached / prunable 异常工作树".to_string(),
                    });
                }
                continue;
            }

            let Some(ref br) = wt.branch else { continue };
            seen_wt_branches.insert(br.clone());
            if protected.contains(br) {
                continue;
            }
            if !criteria.branch_prefix.is_empty() && !br.starts_with(&criteria.branch_prefix) {
                continue;
            }
            let is_merged = merged_set.contains(br);
            let age = branch_ages.get(br).copied();
            if criteria.only_merged && !is_merged {
                continue;
            }
            if criteria.only_clean_worktrees && wt.dirty_files > 0 {
                continue;
            }
            if let Some(min_days) = criteria.older_than_days {
                if age.unwrap_or(0) < min_days {
                    continue;
                }
            }
            candidates.push(CleanupCandidate {
                id: format!("wt:{}:{br}", repo_cfg.id),
                kind: CleanupKind::WorktreeAndBranch,
                repo_id: repo_cfg.id.clone(),
                repo_path: repo_cfg.abs_path.clone(),
                branch: Some(br.clone()),
                worktree_path: Some(wt.path.clone()),
                age_days: age,
                dirty_files: wt.dirty_files,
                merged: is_merged,
                reason: format!(
                    "工作树+分支（已合={} · 距今 {} 天 · 脏文件 {}）",
                    is_merged,
                    age.unwrap_or(0),
                    wt.dirty_files
                ),
            });
        }

        // 3. Branch-only candidates (no live worktree).
        for (br, age) in &branch_ages {
            if seen_wt_branches.contains(br) || protected.contains(br) {
                continue;
            }
            if !criteria.branch_prefix.is_empty() && !br.starts_with(&criteria.branch_prefix) {
                continue;
            }
            let is_merged = merged_set.contains(br);
            if criteria.only_merged && !is_merged {
                continue;
            }
            if let Some(min_days) = criteria.older_than_days {
                if *age < min_days {
                    continue;
                }
            }
            candidates.push(CleanupCandidate {
                id: format!("br:{}:{br}", repo_cfg.id),
                kind: CleanupKind::BranchOnly,
                repo_id: repo_cfg.id.clone(),
                repo_path: repo_cfg.abs_path.clone(),
                branch: Some(br.clone()),
                worktree_path: None,
                age_days: Some(*age),
                dirty_files: 0,
                merged: is_merged,
                reason: format!("仅残留分支（已合={} · 距今 {age} 天）", is_merged),
            });
        }
    }

    Ok(candidates)
}

/// Execute cleanup for a caller-approved list of `CleanupCandidate` items.
pub fn execute_conditional_cleanup(
    candidates: &[CleanupCandidate],
    allow_unmerged_branch_delete: bool,
) -> ConditionalCleanupResult {
    let mut res = ConditionalCleanupResult {
        removed_worktrees: 0,
        deleted_branches: 0,
        removed_empty_dirs: 0,
        errors: Vec::new(),
    };

    for item in candidates {
        match item.kind {
            CleanupKind::EmptyShellDir => {
                if let Some(ref dir) = item.worktree_path {
                    let ds = dir.join(".DS_Store");
                    if ds.is_file() {
                        let _ = fs::remove_file(&ds);
                    }
                    match fs::remove_dir(dir) {
                        Ok(()) => res.removed_empty_dirs += 1,
                        Err(e) => res.errors.push(format!("remove_dir {}: {e}", dir.display())),
                    }
                }
            }
            CleanupKind::DetachedWorktree => {
                if let Some(ref wt) = item.worktree_path {
                    let wt_str = wt.to_string_lossy().to_string();
                    match run_git_locked(&item.repo_path, &["worktree", "remove", &wt_str], &[], None) {
                        Ok(_) => res.removed_worktrees += 1,
                        Err(e) => res.errors.push(format!("worktree remove {}: {e}", wt.display())),
                    }
                }
            }
            CleanupKind::WorktreeAndBranch => {
                let mut wt_ok = true;
                if let Some(ref wt) = item.worktree_path {
                    let wt_str = wt.to_string_lossy().to_string();
                    match run_git_locked(&item.repo_path, &["worktree", "remove", &wt_str], &[], None) {
                        Ok(_) => res.removed_worktrees += 1,
                        Err(e) => {
                            wt_ok = false;
                            res.errors.push(format!("worktree remove {}: {e}", wt.display()));
                        }
                    }
                }
                if wt_ok {
                    if let Some(ref br) = item.branch {
                        let flag = if allow_unmerged_branch_delete { "-D" } else { "-d" };
                        match run_git_locked(&item.repo_path, &["branch", flag, br], &[], None) {
                            Ok(_) => res.deleted_branches += 1,
                            Err(e) => res.errors.push(format!("branch {flag} {br}: {e}")),
                        }
                    }
                }
            }
            CleanupKind::BranchOnly => {
                if let Some(ref br) = item.branch {
                    let flag = if allow_unmerged_branch_delete { "-D" } else { "-d" };
                    match run_git_locked(&item.repo_path, &["branch", flag, br], &[], None) {
                        Ok(_) => res.deleted_branches += 1,
                        Err(e) => res.errors.push(format!("branch {flag} {br}: {e}")),
                    }
                }
            }
        }
    }

    res
}

fn build_protected_set(repo: &ResolvedRepoConfig, extra: &[String]) -> HashSet<String> {
    let mut set = HashSet::new();
    for builtin in ["main", "master", "develop", "local"] {
        set.insert(builtin.to_string());
    }
    if let Some(ref d) = repo.default_branch {
        set.insert(d.clone());
    }
    for b in &repo.template_branches {
        set.insert(b.clone());
    }
    for b in &repo.release_branches {
        set.insert(b.clone());
    }
    for b in extra {
        set.insert(b.clone());
    }
    set
}

fn collect_merged_branches(repo: &ResolvedRepoConfig) -> HashSet<String> {
    let mut set = HashSet::new();
    if let Some(primary) = repo.template_branches.first() {
        if let Ok(out) = run_git(
            &repo.abs_path,
            &["branch", "--merged", primary, "--format=%(refname:short)"],
        ) {
            for line in out.lines() {
                let b = line.trim();
                if !b.is_empty() {
                    set.insert(b.to_string());
                }
            }
        }
    }
    set
}

fn collect_branch_ages_days(repo_dir: &Path, now_ts: i64) -> HashMap<String, u32> {
    let Ok(out) = run_git(
        repo_dir,
        &["branch", "--format=%(refname:short)\t%(committerdate:unix)"],
    ) else {
        return HashMap::new();
    };
    let mut map = HashMap::new();
    for line in out.lines() {
        let mut parts = line.splitn(2, '\t');
        let name = parts.next().unwrap_or("").trim();
        let ts: i64 = parts.next().and_then(|s| s.trim().parse().ok()).unwrap_or(now_ts);
        if !name.is_empty() {
            let days = ((now_ts - ts).max(0) / 86_400) as u32;
            map.insert(name.to_string(), days);
        }
    }
    map
}

/// Entry in `git stash list`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StashEntry {
    pub repo_id: String,
    pub repo_path: PathBuf,
    pub reference: String,
    pub summary: String,
    pub date: String,
}

/// Entry in `git reflog` for restoring lost commits.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReflogEntry {
    pub oid: String,
    pub short_oid: String,
    pub selector: String,
    pub action: String,
    pub date: String,
}

/// Single-file commit history entry (`git log --follow`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FileHistoryEntry {
    pub oid: String,
    pub short_oid: String,
    pub subject: String,
    pub author: String,
    pub date: String,
}

/// Cross-repo commit search result across all repositories in a workspace.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CrossRepoCommitHit {
    pub repo_id: String,
    pub repo_name: String,
    pub repo_path: PathBuf,
    pub oid: String,
    pub short_oid: String,
    pub subject: String,
    pub author: String,
    pub date: String,
    pub refs: String,
}

/// Commit currently staged changes in `worktree_dir` (human GUI action only; never exposed to MCP).
pub fn commit_staged(
    repo_id: &str,
    worktree_dir: &Path,
    message: &str,
    amend: bool,
) -> RepoOpOutcome {
    let trimmed = message.trim();
    if trimmed.is_empty() {
        return RepoOpOutcome {
            repo_id: repo_id.to_string(),
            op: "commit".to_string(),
            ok: false,
            message: "提交说明不能为空".to_string(),
            conflicted_files: Vec::new(),
        };
    }
    let args: Vec<&str> = if amend {
        vec!["commit", "--amend", "-m", trimmed]
    } else {
        vec!["commit", "-m", trimmed]
    };
    match run_git_locked(worktree_dir, &args, &[], None) {
        Ok(out) => RepoOpOutcome {
            repo_id: repo_id.to_string(),
            op: if amend { "commit --amend" } else { "commit" }.to_string(),
            ok: true,
            message: out.lines().next().unwrap_or("已提交").to_string(),
            conflicted_files: Vec::new(),
        },
        Err(e) => RepoOpOutcome {
            repo_id: repo_id.to_string(),
            op: "commit".to_string(),
            ok: false,
            // Git reports hooks on stderr. Never repeat an entire private draft in a toast.
            message: match e {
                WorkspaceError::GitCommand { stderr, .. } if !stderr.is_empty() => {
                    format!("提交失败 · {stderr}")
                }
                WorkspaceError::GitCommand { .. } => "提交失败，请核对暂存区和提交钩子".into(),
                other => other.to_string(),
            },
            conflicted_files: Vec::new(),
        },
    }
}

/// Load complete non-merge messages for quick-fill, keeping blank lines inside each body.
pub fn list_recent_commit_messages(repo_dir: &Path, limit: usize) -> Vec<String> {
    let lim = limit.clamp(1, 30).to_string();
    run_git(repo_dir, &["log", "-n", &lim, "--no-merges", "-z", "--format=%B"])
        .map(|s| {
            let mut out = Vec::new();
            for message in s.split('\0').map(str::trim).filter(|m| !m.is_empty()) {
                if !out.iter().any(|existing: &String| existing == message) {
                    out.push(message.to_string());
                }
            }
            out
        })
        .unwrap_or_default()
}

/// Equal subjects may have different bodies; only identical messages are duplicates.
#[test]
fn recent_commit_messages_preserve_multiline_bodies() {
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path();
    run_git(repo, &["init"]).unwrap();
    let first = "fix: 标题\n\n正文第一行\n  第二行";
    let second = "fix: 标题\n\n另一段正文";
    for message in [first, second, second] {
        run_git(repo, &[
            "-c", "user.name=Reviewer", "-c", "user.email=review@example.invalid",
            "commit", "--no-gpg-sign", "--allow-empty", "-m", message,
        ]).unwrap();
    }
    assert_eq!(list_recent_commit_messages(repo, 3), [second, first]);
    assert_eq!(list_recent_commit_messages(repo, 1), [second]);
}

/// Stage all changes in `worktree_dir`.
pub fn stage_all(worktree_dir: &Path) -> Result<String> {
    run_git_locked(worktree_dir, &["add", "-A"], &[], None)
}

/// Unstage all staged changes in `worktree_dir`.
pub fn unstage_all(worktree_dir: &Path) -> Result<String> {
    run_git_locked(worktree_dir, &["reset", "HEAD"], &[], None)
}

/// Discard unstaged changes for one file (checkout tracked file, or remove untracked file).
pub fn discard_file_changes(worktree_dir: &Path, rel_path: &str, is_untracked: bool) -> Result<()> {
    if is_untracked {
        let abs = worktree_dir.join(rel_path);
        if abs.is_file() {
            fs::remove_file(abs)?;
        }
    } else {
        run_git_locked(worktree_dir, &["checkout", "--", rel_path], &[], None)?;
    }
    Ok(())
}

/// Revert one or more commits on `target_dir` with `--no-edit`, preserving conflict markers on clash.
pub fn revert_commits(repo_id: &str, target_dir: &Path, commits: &[String]) -> RepoOpOutcome {
    if commits.is_empty() {
        return RepoOpOutcome {
            repo_id: repo_id.to_string(),
            op: "revert".to_string(),
            ok: false,
            message: "未选择任何提交".to_string(),
            conflicted_files: Vec::new(),
        };
    }
    let mut args = vec!["revert", "--no-edit"];
    for c in commits {
        args.push(c.as_str());
    }
    match run_git_locked(target_dir, &args, &[], None) {
        Ok(out) => RepoOpOutcome {
            repo_id: repo_id.to_string(),
            op: "revert".to_string(),
            ok: true,
            message: format!("已回滚 {} 个提交：{}", commits.len(), out.lines().next().unwrap_or("ok")),
            conflicted_files: Vec::new(),
        },
        Err(e) => {
            let conflicts = run_git(target_dir, &["diff", "--name-only", "--diff-filter=U"])
                .map(|s| s.lines().map(str::trim).filter(|l| !l.is_empty()).map(str::to_string).collect())
                .unwrap_or_default();
            RepoOpOutcome {
                repo_id: repo_id.to_string(),
                op: "revert".to_string(),
                ok: false,
                message: format!("Revert 遇冲突或失败：{e}"),
                conflicted_files: conflicts,
            }
        }
    }
}

/// Merge `source_branch` into the currently checked-out branch of `target_dir`.
pub fn merge_branch(repo_id: &str, target_dir: &Path, source_branch: &str, no_ff: bool) -> RepoOpOutcome {
    let mut args = vec!["merge", "--no-edit"];
    if no_ff {
        args.push("--no-ff");
    }
    args.push(source_branch);
    match run_git_locked(target_dir, &args, &[], None) {
        Ok(out) => RepoOpOutcome {
            repo_id: repo_id.to_string(),
            op: "merge".to_string(),
            ok: true,
            message: out.lines().next().unwrap_or("已合并").to_string(),
            conflicted_files: Vec::new(),
        },
        Err(e) => {
            let conflicts = run_git(target_dir, &["diff", "--name-only", "--diff-filter=U"])
                .map(|s| s.lines().map(str::trim).filter(|l| !l.is_empty()).map(str::to_string).collect())
                .unwrap_or_default();
            RepoOpOutcome {
                repo_id: repo_id.to_string(),
                op: "merge".to_string(),
                ok: false,
                message: format!("合并遇冲突或失败（可用内置三方冲突器处理）：{e}"),
                conflicted_files: conflicts,
            }
        }
    }
}

/// List all stashes across every existing repository in a workspace.
pub fn list_workspace_stashes(ws: &WorkspaceConfig) -> Vec<StashEntry> {
    let mut all = Vec::new();
    for repo in &ws.repositories {
        if !repo.abs_path.is_dir() || !repo.abs_path.join(".git").exists() {
            continue;
        }
        if let Ok(raw) = run_git(&repo.abs_path, &["stash", "list", "--date=short", "--format=%gd%x1f%gs%x1f%ad"]) {
            for line in raw.lines() {
                let cols: Vec<&str> = line.split('\x1f').collect();
                if cols.len() >= 3 {
                    all.push(StashEntry {
                        repo_id: repo.id.clone(),
                        repo_path: repo.abs_path.clone(),
                        reference: cols[0].to_string(),
                        summary: cols[1].to_string(),
                        date: cols[2].to_string(),
                    });
                }
            }
        }
    }
    all
}

/// Save current working tree edits (including untracked files) to stash.
pub fn save_stash(repo_id: &str, repo_dir: &Path, message: &str) -> RepoOpOutcome {
    let msg = if message.trim().is_empty() { "gitspace quick stash" } else { message.trim() };
    match run_git_locked(repo_dir, &["stash", "push", "-u", "-m", msg], &[], None) {
        Ok(out) => RepoOpOutcome {
            repo_id: repo_id.to_string(),
            op: "stash push".to_string(),
            ok: true,
            message: out.lines().next().unwrap_or("已储藏").to_string(),
            conflicted_files: Vec::new(),
        },
        Err(e) => RepoOpOutcome {
            repo_id: repo_id.to_string(),
            op: "stash push".to_string(),
            ok: false,
            message: e.to_string(),
            conflicted_files: Vec::new(),
        },
    }
}

/// Apply, pop, or drop a stash entry by selector (e.g. `stash@{0}`).
pub fn stash_action(repo_id: &str, repo_dir: &Path, action: &str, reference: &str) -> RepoOpOutcome {
    match run_git_locked(repo_dir, &["stash", action, reference], &[], None) {
        Ok(out) => RepoOpOutcome {
            repo_id: repo_id.to_string(),
            op: format!("stash {action}"),
            ok: true,
            message: out.lines().next().unwrap_or("ok").to_string(),
            conflicted_files: Vec::new(),
        },
        Err(e) => RepoOpOutcome {
            repo_id: repo_id.to_string(),
            op: format!("stash {action}"),
            ok: false,
            message: e.to_string(),
            conflicted_files: Vec::new(),
        },
    }
}

/// List recent reflog entries for safe lost-commit recovery (Fork Reflog workflow).
pub fn list_reflog(repo_dir: &Path, limit: usize) -> Result<Vec<ReflogEntry>> {
    let lim = limit.clamp(1, 100).to_string();
    let raw = run_git(
        repo_dir,
        &["reflog", "-n", &lim, "--date=short", "--format=%H%x1f%h%x1f%gd%x1f%gs%x1f%ad"],
    )?;
    let mut out = Vec::new();
    for line in raw.lines() {
        let cols: Vec<&str> = line.split('\x1f').collect();
        if cols.len() >= 5 {
            out.push(ReflogEntry {
                oid: cols[0].to_string(),
                short_oid: cols[1].to_string(),
                selector: cols[2].to_string(),
                action: cols[3].to_string(),
                date: cols[4].to_string(),
            });
        }
    }
    Ok(out)
}

/// Create a non-destructive recovery branch at a reflog OID.
pub fn create_recovery_branch_from_reflog(repo_dir: &Path, branch_name: &str, oid: &str) -> Result<String> {
    run_git_locked(repo_dir, &["branch", branch_name, oid], &[], None)
}

/// List commit history for a single file (follows renames via `--follow`).
pub fn list_file_history(repo_dir: &Path, rel_path: &str, limit: usize) -> Result<Vec<FileHistoryEntry>> {
    let lim = limit.clamp(1, 100).to_string();
    let raw = run_git(
        repo_dir,
        &[
            "log",
            "--follow",
            "-n",
            &lim,
            "--date=short",
            "--format=%H%x1f%h%x1f%s%x1f%an%x1f%ad",
            "--",
            rel_path,
        ],
    )?;
    let mut out = Vec::new();
    for line in raw.lines() {
        let cols: Vec<&str> = line.split('\x1f').collect();
        if cols.len() >= 5 {
            out.push(FileHistoryEntry {
                oid: cols[0].to_string(),
                short_oid: cols[1].to_string(),
                subject: cols[2].to_string(),
                author: cols[3].to_string(),
                date: cols[4].to_string(),
            });
        }
    }
    Ok(out)
}

/// Search commits across EVERY repository in the workspace simultaneously.
pub fn search_workspace_commits(
    ws: &WorkspaceConfig,
    query: &str,
    limit_per_repo: usize,
) -> Vec<CrossRepoCommitHit> {
    let q = query.trim();
    if q.is_empty() {
        return Vec::new();
    }
    let lim = limit_per_repo.clamp(1, 50).to_string();
    let grep_arg = format!("--grep={q}");
    let mut hits = Vec::new();
    for repo in &ws.repositories {
        if !repo.abs_path.is_dir() || !repo.abs_path.join(".git").exists() {
            continue;
        }
        if let Ok(raw) = run_git(
            &repo.abs_path,
            &[
                "log",
                "--all",
                "--regexp-ignore-case",
                "--fixed-strings",
                &grep_arg,
                "-n",
                &lim,
                "--date=short",
                "--format=%H%x1f%h%x1f%s%x1f%an%x1f%ad%x1f%D",
            ],
        ) {
            for line in raw.lines() {
                let cols: Vec<&str> = line.split('\x1f').collect();
                if cols.len() >= 6 {
                    hits.push(CrossRepoCommitHit {
                        repo_id: repo.id.clone(),
                        repo_name: repo.name.clone(),
                        repo_path: repo.abs_path.clone(),
                        oid: cols[0].to_string(),
                        short_oid: cols[1].to_string(),
                        subject: cols[2].to_string(),
                        author: cols[3].to_string(),
                        date: cols[4].to_string(),
                        refs: cols[5].to_string(),
                    });
                }
            }
        }
    }
    hits.sort_by(|a, b| b.date.cmp(&a.date));
    hits
}

/// Execute a configured shell verification command (e.g. `typecheck_commands` from `praxis.toml`).
pub fn run_custom_command(repo_id: &str, worktree_dir: &Path, command: &str) -> RepoOpOutcome {
    let shell = crate::git_cmd::user_login_shell();
    let output = std::process::Command::new(&shell)
        .arg("-l")
        .arg("-c")
        .arg(command)
        .env("PATH", crate::git_cmd::login_shell_path())
        .current_dir(worktree_dir)
        .output();
    match output {
        Ok(out) => {
            let ok = out.status.success();
            let combined = if ok {
                String::from_utf8_lossy(&out.stdout).trim().to_string()
            } else {
                format!(
                    "{}\n{}",
                    String::from_utf8_lossy(&out.stdout).trim(),
                    String::from_utf8_lossy(&out.stderr).trim()
                )
            };
            let tail: String = combined.lines().rev().take(6).collect::<Vec<_>>().into_iter().rev().collect::<Vec<_>>().join(" | ");
            RepoOpOutcome {
                repo_id: repo_id.to_string(),
                op: command.to_string(),
                ok,
                message: if tail.is_empty() { if ok { "执行成功 (exit 0)".to_string() } else { "执行失败".to_string() } } else { tail },
                conflicted_files: Vec::new(),
            }
        }
        Err(e) => RepoOpOutcome {
            repo_id: repo_id.to_string(),
            op: command.to_string(),
            ok: false,
            message: e.to_string(),
            conflicted_files: Vec::new(),
        },
    }
}

/// Per-line commit attribution parsed from `git blame --porcelain`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct LineBlameInfo {
    pub commit_id: String,
    pub short_oid: String,
    pub author: String,
    pub author_mail: String,
    pub author_time_unix: i64,
    pub date: String,
    pub relative_time: String,
    pub summary: String,
    pub uncommitted: bool,
}

/// Format a Unix timestamp into concise Chinese relative time (or YYYY-MM-DD for older commits).
pub fn format_relative_time_zh(ts: i64, now: i64) -> String {
    if ts <= 0 {
        return String::new();
    }
    let diff = now.saturating_sub(ts);
    if diff < 60 {
        "刚刚".to_string()
    } else if diff < 3600 {
        format!("{} 分钟前", diff / 60)
    } else if diff < 86_400 {
        format!("{} 小时前", diff / 3600)
    } else if diff < 86_400 * 30 {
        format!("{} 天前", diff / 86_400)
    } else if diff < 86_400 * 365 {
        format!("{} 个月前", diff / (86_400 * 30))
    } else {
        chrono::DateTime::<Utc>::from_timestamp(ts, 0)
            .map(|dt| dt.format("%Y-%m-%d").to_string())
            .unwrap_or_default()
    }
}

/// Format a Unix timestamp as `YYYY-MM-DD HH:MM` (local/UTC fallback).
pub fn format_datetime_zh(ts: i64) -> String {
    if ts <= 0 {
        return String::new();
    }
    chrono::DateTime::<Utc>::from_timestamp(ts, 0)
        .map(|dt| {
            dt.with_timezone(&chrono::Local)
                .format("%Y-%m-%d %H:%M")
                .to_string()
        })
        .unwrap_or_default()
}

/// Run `git blame --porcelain` on a file in a worktree (at working tree or specific `rev`),
/// returning 0-indexed entries where `vec[line_num - 1]` corresponds to 1-based line `line_num`.
pub fn blame_file_lines(
    worktree_dir: &Path,
    rel_path: &str,
    rev: Option<&str>,
) -> Result<Vec<LineBlameInfo>> {
    let mut args: Vec<&str> = vec!["blame", "--porcelain"];
    if let Some(r) = rev.filter(|s| !s.trim().is_empty()) {
        args.push(r);
    }
    args.push("--");
    args.push(rel_path);
    let raw = run_git(worktree_dir, &args)?;
    Ok(parse_porcelain_blame(&raw, Utc::now().timestamp()))
}

fn parse_porcelain_blame(raw: &str, now_ts: i64) -> Vec<LineBlameInfo> {
    #[derive(Default, Clone)]
    struct CommitMeta {
        author: String,
        author_mail: String,
        author_time: i64,
        summary: String,
    }

    let mut meta_cache: HashMap<String, CommitMeta> = HashMap::new();
    let mut result: Vec<LineBlameInfo> = Vec::new();
    let mut cur_sha: Option<String> = None;

    for line in raw.lines() {
        if line.starts_with('\t') {
            if let Some(sha) = cur_sha.take() {
                let uncommitted = sha.bytes().all(|b| b == b'0');
                let meta = meta_cache.get(&sha).cloned().unwrap_or_default();
                let short_oid = if uncommitted {
                    "未提交".to_string()
                } else {
                    sha.chars().take(8).collect()
                };
                result.push(LineBlameInfo {
                    commit_id: sha,
                    short_oid,
                    author: if uncommitted {
                        "未提交改动".to_string()
                    } else if meta.author.is_empty() {
                        "未知作者".to_string()
                    } else {
                        meta.author
                    },
                    author_mail: meta.author_mail,
                    author_time_unix: meta.author_time,
                    date: if uncommitted {
                        "当前工作树".to_string()
                    } else {
                        format_datetime_zh(meta.author_time)
                    },
                    relative_time: if uncommitted {
                        "未提交".to_string()
                    } else {
                        format_relative_time_zh(meta.author_time, now_ts)
                    },
                    summary: if uncommitted {
                        "本地尚未提交的修改".to_string()
                    } else {
                        meta.summary
                    },
                    uncommitted,
                });
            }
            continue;
        }

        if cur_sha.is_none() {
            let mut parts = line.split_whitespace();
            if let Some(sha) = parts.next() {
                if sha.len() >= 40 && sha.bytes().all(|b| b.is_ascii_hexdigit()) {
                    cur_sha = Some(sha.to_string());
                    meta_cache.entry(sha.to_string()).or_default();
                    continue;
                }
            }
        }

        if let Some(ref sha) = cur_sha {
            if let Some(entry) = meta_cache.get_mut(sha) {
                if let Some(val) = line.strip_prefix("author ") {
                    entry.author = val.trim().to_string();
                } else if let Some(val) = line.strip_prefix("author-mail ") {
                    entry.author_mail = val.trim().trim_matches(|c| c == '<' || c == '>').to_string();
                } else if let Some(val) = line.strip_prefix("author-time ") {
                    if let Ok(ts) = val.trim().parse::<i64>() {
                        entry.author_time = ts;
                    }
                } else if let Some(val) = line.strip_prefix("summary ") {
                    entry.summary = val.trim().to_string();
                }
            }
        }
    }

    result
}
