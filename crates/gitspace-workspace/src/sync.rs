//! Authorized Upstream Template -> Local Template synchronization.
//!
//! Fail-closed guarantees:
//! 1. Only operates on repositories and branches explicitly listed in the workspace manifest (`gitspace.toml` / `praxis.toml`).
//! 2. Refuses to sync if the local template worktree has any uncommitted changes (reporting dirty paths and whether all of them are deterministic rebuildable lockfiles).
//! 3. Aborts cleanly (`git merge --abort`) on merge conflicts so manual local configs stay intact.

use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::config::{ResolvedRepoConfig, WorkspaceConfig};
use crate::error::{Result, WorkspaceError};
use crate::git_cmd::{run_git, run_git_locked, run_git_status_ok};

/// Outcome of syncing one repository local template worktree.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RepoSyncOutcome {
    pub repo_id: String,
    pub local_template_branch: String,
    pub upstream_branch: String,
    pub status: SyncStatus,
    pub message: String,
    /// Uncommitted paths detected in the template worktree when `status == SkippedDirty`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub dirty_files: Vec<String>,
    /// True when `status == SkippedDirty` and every dirty file is a rebuildable lockfile
    /// (e.g. `pnpm-lock.yaml`, `package-lock.json`, `yarn.lock`, `bun.lock`, `Cargo.lock`).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub only_rebuildable_lockfiles: bool,
}

/// Status codes for local template synchronization.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SyncStatus {
    Updated,
    AlreadyUpToDate,
    SkippedDirty,
    SkippedMissingTemplate,
    ConflictAborted,
    Failed,
}

/// Sync one repository or all repositories in a workspace from `origin/<template_branch>`
/// into `.worktrees/.templates/<repo_id>` (`default_branch`).
pub fn sync_local_templates(
    ws: &WorkspaceConfig,
    repo_filter: Option<&str>,
    fetch_remote: bool,
) -> Result<Vec<RepoSyncOutcome>> {
    let targets: Vec<&ResolvedRepoConfig> = match repo_filter {
        Some(id) => {
            let repo = ws
                .find_repo(id)
                .ok_or_else(|| WorkspaceError::NotFound(format!("repo {id} in {}", ws.id)))?;
            vec![repo]
        }
        None => ws.repositories.iter().collect(),
    };

    let mut outcomes = Vec::with_capacity(targets.len());
    for repo in targets {
        outcomes.push(sync_single_repo(repo, fetch_remote));
    }
    Ok(outcomes)
}

fn is_rebuildable_lockfile(path: &str) -> bool {
    let base = Path::new(path)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or(path);
    matches!(
        base,
        "pnpm-lock.yaml" | "package-lock.json" | "yarn.lock" | "bun.lock" | "bun.lockb" | "Cargo.lock"
    )
}

fn parse_porcelain_paths(raw: &str) -> Vec<String> {
    raw.lines()
        .filter_map(|line| {
            let trimmed_end = line.trim_end();
            if trimmed_end.len() < 4 {
                return None;
            }
            let path = trimmed_end[3..].trim();
            // Handle rename lines `old -> new`
            let path = path
                .rsplit_once(" -> ")
                .map(|(_, new)| new)
                .unwrap_or(path)
                .trim_matches('"');
            if path.is_empty() {
                None
            } else {
                Some(path.to_string())
            }
        })
        .collect()
}

fn sync_single_repo(repo: &ResolvedRepoConfig, fetch_remote: bool) -> RepoSyncOutcome {
    let Some(local_branch) = repo.default_branch.clone() else {
        return RepoSyncOutcome {
            repo_id: repo.id.clone(),
            local_template_branch: String::new(),
            upstream_branch: String::new(),
            status: SyncStatus::SkippedMissingTemplate,
            message: "manifest 未配置 default_branch".to_string(),
            dirty_files: Vec::new(),
            only_rebuildable_lockfiles: false,
        };
    };
    let Some(upstream_branch) = repo.template_branches.first().cloned() else {
        return RepoSyncOutcome {
            repo_id: repo.id.clone(),
            local_template_branch: local_branch,
            upstream_branch: String::new(),
            status: SyncStatus::SkippedMissingTemplate,
            message: "manifest 未配置 template_branches".to_string(),
            dirty_files: Vec::new(),
            only_rebuildable_lockfiles: false,
        };
    };

    if local_branch == upstream_branch {
        return RepoSyncOutcome {
            repo_id: repo.id.clone(),
            local_template_branch: local_branch,
            upstream_branch,
            status: SyncStatus::AlreadyUpToDate,
            message: "local template equals upstream template; no merge needed".to_string(),
            dirty_files: Vec::new(),
            only_rebuildable_lockfiles: false,
        };
    }

    if !repo.template_worktree_path.is_dir() {
        return RepoSyncOutcome {
            repo_id: repo.id.clone(),
            local_template_branch: local_branch,
            upstream_branch,
            status: SyncStatus::SkippedMissingTemplate,
            message: format!(
                "template worktree not found at {}",
                repo.template_worktree_path.display()
            ),
            dirty_files: Vec::new(),
            only_rebuildable_lockfiles: false,
        };
    }

    // Fail-closed: verify branch identity and clean status before touching anything.
    let current_branch = run_git(
        &repo.template_worktree_path,
        &["symbolic-ref", "--short", "HEAD"],
    )
    .map(|s| s.trim().to_string())
    .unwrap_or_default();
    if current_branch != local_branch {
        return RepoSyncOutcome {
            repo_id: repo.id.clone(),
            local_template_branch: local_branch.clone(),
            upstream_branch,
            status: SyncStatus::Failed,
            message: format!(
                "template worktree checked out on '{current_branch}' instead of expected '{local_branch}'"
            ),
            dirty_files: Vec::new(),
            only_rebuildable_lockfiles: false,
        };
    }

    let status_raw = run_git(&repo.template_worktree_path, &["status", "--porcelain"]);
    match status_raw {
        Ok(raw) if !raw.trim().is_empty() => {
            let dirty_files = parse_porcelain_paths(&raw);
            let only_lockfiles = !dirty_files.is_empty()
                && dirty_files.iter().all(|p| is_rebuildable_lockfile(p));
            let preview: Vec<&str> = dirty_files.iter().take(5).map(String::as_str).collect();
            let message = if only_lockfiles {
                format!(
                    "模板工作树存在未提交的锁文件改动（{}），已阻断同步；若确认仅为包管理器产物，可恢复至模板 HEAD 后重试",
                    preview.join(", ")
                )
            } else {
                format!(
                    "模板工作树存在未提交改动（{}），已保留并阻断同步",
                    preview.join(", ")
                )
            };
            return RepoSyncOutcome {
                repo_id: repo.id.clone(),
                local_template_branch: local_branch,
                upstream_branch,
                status: SyncStatus::SkippedDirty,
                message,
                dirty_files,
                only_rebuildable_lockfiles: only_lockfiles,
            };
        }
        Err(e) => {
            return RepoSyncOutcome {
                repo_id: repo.id.clone(),
                local_template_branch: local_branch,
                upstream_branch,
                status: SyncStatus::Failed,
                message: format!("failed to inspect template worktree status: {e}"),
                dirty_files: Vec::new(),
                only_rebuildable_lockfiles: false,
            };
        }
        _ => {}
    }

    let has_origin = run_git_status_ok(&repo.abs_path, &["remote", "get-url", "origin"]);
    let merge_ref = if fetch_remote && has_origin {
        if let Err(e) = run_git_locked(
            &repo.abs_path,
            &["fetch", "origin", &upstream_branch],
            &[],
            None,
        ) {
            let message = format!("fetch origin/{upstream_branch} failed: {e}");
            return RepoSyncOutcome {
                repo_id: repo.id.clone(),
                local_template_branch: local_branch,
                upstream_branch,
                status: SyncStatus::Failed,
                message,
                dirty_files: Vec::new(),
                only_rebuildable_lockfiles: false,
            };
        }
        format!("origin/{upstream_branch}")
    } else {
        upstream_branch.clone()
    };

    match run_git_locked(
        &repo.template_worktree_path,
        &["merge", "--no-edit", &merge_ref],
        &[],
        None,
    ) {
        Ok(stdout) => {
            let status = if stdout.contains("Already up to date") {
                SyncStatus::AlreadyUpToDate
            } else {
                SyncStatus::Updated
            };
            RepoSyncOutcome {
                repo_id: repo.id.clone(),
                local_template_branch: local_branch,
                upstream_branch,
                status,
                message: stdout.lines().next().unwrap_or("merged").to_string(),
                dirty_files: Vec::new(),
                only_rebuildable_lockfiles: false,
            }
        }
        Err(e) => {
            // Abort cleanly so local template never sits in half-merged state.
            let _ = run_git_locked(&repo.template_worktree_path, &["merge", "--abort"], &[], None);
            RepoSyncOutcome {
                repo_id: repo.id.clone(),
                local_template_branch: local_branch,
                upstream_branch,
                status: SyncStatus::ConflictAborted,
                message: format!("merge conflict aborted cleanly: {e}"),
                dirty_files: Vec::new(),
                only_rebuildable_lockfiles: false,
            }
        }
    }
}
