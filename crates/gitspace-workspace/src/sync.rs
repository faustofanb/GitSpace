//! Authorized Upstream Template -> Local Template synchronization.
//!
//! Fail-closed guarantees:
//! 1. Only operates on repositories and branches explicitly listed in `praxis.toml`.
//! 2. Refuses to sync if the local template worktree has any uncommitted changes.
//! 3. Aborts cleanly (`git merge --abort`) on merge conflicts so manual local configs stay intact.

use serde::{Deserialize, Serialize};

use crate::config::{ResolvedRepoConfig, WorkspaceConfig};
use crate::error::{Result, WorkspaceError};
use crate::git_cmd::{run_git, run_git_locked};

/// Outcome of syncing one repository local template worktree.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RepoSyncOutcome {
    pub repo_id: String,
    pub local_template_branch: String,
    pub upstream_branch: String,
    pub status: SyncStatus,
    pub message: String,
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

fn sync_single_repo(repo: &ResolvedRepoConfig, fetch_remote: bool) -> RepoSyncOutcome {
    let Some(local_branch) = repo.default_branch.clone() else {
        return RepoSyncOutcome {
            repo_id: repo.id.clone(),
            local_template_branch: String::new(),
            upstream_branch: String::new(),
            status: SyncStatus::SkippedMissingTemplate,
            message: "no default_branch configured in praxis.toml".to_string(),
        };
    };
    let Some(upstream_branch) = repo.template_branches.first().cloned() else {
        return RepoSyncOutcome {
            repo_id: repo.id.clone(),
            local_template_branch: local_branch,
            upstream_branch: String::new(),
            status: SyncStatus::SkippedMissingTemplate,
            message: "no template_branches configured in praxis.toml".to_string(),
        };
    };

    if local_branch == upstream_branch {
        return RepoSyncOutcome {
            repo_id: repo.id.clone(),
            local_template_branch: local_branch,
            upstream_branch,
            status: SyncStatus::AlreadyUpToDate,
            message: "local template equals upstream template; no merge needed".to_string(),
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
        };
    }

    let dirty = run_git(&repo.template_worktree_path, &["status", "--porcelain"])
        .map(|s| !s.trim().is_empty())
        .unwrap_or(true);
    if dirty {
        return RepoSyncOutcome {
            repo_id: repo.id.clone(),
            local_template_branch: local_branch,
            upstream_branch,
            status: SyncStatus::SkippedDirty,
            message: "template worktree has uncommitted changes; preserved without syncing".to_string(),
        };
    }

    let merge_ref = if fetch_remote {
        if let Err(e) = run_git_locked(
            &repo.abs_path,
            &["fetch", "origin", &upstream_branch],
            &[],
            None,
        ) {
            return RepoSyncOutcome {
                repo_id: repo.id.clone(),
                local_template_branch: local_branch,
                upstream_branch,
                status: SyncStatus::Failed,
                message: format!("fetch failed: {e}"),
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
            }
        }
    }
}
