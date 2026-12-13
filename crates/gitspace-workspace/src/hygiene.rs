//! Worktree and stale branch hygiene audit plus safe cleanup.
//!
//! Specifically targets real multi-repo pain points:
//! - Empty historical `.worktrees/<REQ-*>` shell directories left after worktree removal.
//! - Detached or prunable orphan worktrees.
//! - `praxis/*` branches already merged into the upstream template branch.

use std::collections::HashSet;
use std::fs;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::config::WorkspaceConfig;
use crate::error::Result;
use crate::git_cmd::run_git_locked;
use crate::scanner::scan_workspace;

/// One detached or prunable worktree needing attention.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OrphanWorktree {
    pub repo_id: String,
    pub path: PathBuf,
    pub detached: bool,
    pub prunable: bool,
    pub dirty_files: usize,
}

/// One merged `praxis/*` branch eligible for safe `-d` deletion.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MergedBranchCandidate {
    pub repo_id: String,
    pub repo_path: PathBuf,
    pub branch: String,
}

/// Complete workspace hygiene audit result.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HygieneReport {
    pub workspace_id: String,
    pub empty_worktree_dirs: Vec<PathBuf>,
    pub orphan_worktrees: Vec<OrphanWorktree>,
    pub merged_task_branches: Vec<MergedBranchCandidate>,
}

/// Outcome of running a safe hygiene cleanup.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HygieneCleanupResult {
    pub removed_empty_dirs: usize,
    pub pruned_repos: usize,
    pub deleted_merged_branches: usize,
    pub errors: Vec<String>,
}

/// Inspect a workspace for empty `.worktrees` shells, orphan worktrees, and merged `praxis/*` branches.
pub fn audit_workspace_hygiene(ws: &WorkspaceConfig) -> Result<HygieneReport> {
    let overview = scan_workspace(ws)?;
    Ok(audit_workspace_hygiene_from_overview(ws, &overview))
}

/// Compute a `HygieneReport` directly from an already-scanned `WorkspaceOverview` with ZERO extra git spawns.
pub fn audit_workspace_hygiene_from_overview(
    ws: &WorkspaceConfig,
    overview: &crate::scanner::WorkspaceOverview,
) -> HygieneReport {
    let mut active_task_dirs: HashSet<PathBuf> = HashSet::new();
    for task in &overview.active_tasks {
        active_task_dirs.insert(task.task_dir.clone());
    }

    // 1. Detect empty shell directories inside `.worktrees/`.
    let mut empty_worktree_dirs = Vec::new();
    if ws.worktree_root.is_dir() {
        if let Ok(entries) = fs::read_dir(&ws.worktree_root) {
            for entry in entries.flatten() {
                let path = entry.path();
                let name = entry.file_name();
                let name_str = name.to_string_lossy();
                if !path.is_dir() || name_str.starts_with('.') || active_task_dirs.contains(&path) {
                    continue;
                }
                // Treat as empty shell if it contains no non-hidden entries (ignoring `.DS_Store`).
                let has_content = fs::read_dir(&path)
                    .ok()
                    .map(|mut it| {
                        it.any(|child| {
                            child
                                .ok()
                                .map(|c| c.file_name() != ".DS_Store")
                                .unwrap_or(false)
                        })
                    })
                    .unwrap_or(true);
                if !has_content {
                    empty_worktree_dirs.push(path);
                }
            }
        }
    }
    empty_worktree_dirs.sort();

    // 2. Collect detached/prunable worktrees and merged `praxis/*` branches.
    let mut orphan_worktrees = Vec::new();
    let mut merged_task_branches = Vec::new();

    for repo in &overview.repositories {
        for wt in &repo.worktrees {
            if wt.detached || wt.prunable {
                orphan_worktrees.push(OrphanWorktree {
                    repo_id: repo.repo_id.clone(),
                    path: wt.path.clone(),
                    detached: wt.detached,
                    prunable: wt.prunable,
                    dirty_files: wt.dirty_files,
                });
            }
        }
        if let Some(ref tax) = repo.taxonomy {
            for br in &tax.archivable_tasks {
                merged_task_branches.push(MergedBranchCandidate {
                    repo_id: repo.repo_id.clone(),
                    repo_path: repo.abs_path.clone(),
                    branch: br.name.clone(),
                });
            }
        }
    }

    HygieneReport {
        workspace_id: ws.id.clone(),
        empty_worktree_dirs,
        orphan_worktrees,
        merged_task_branches,
    }
}

/// Execute safe cleanup: removes empty shell dirs, runs `git worktree prune`, and optionally
/// deletes merged `praxis/*` branches with safe `-d` (never `-D`).
pub fn run_safe_hygiene_cleanup(
    ws: &WorkspaceConfig,
    remove_empty_dirs: bool,
    delete_merged_branches: bool,
) -> Result<HygieneCleanupResult> {
    let report = audit_workspace_hygiene(ws)?;
    let mut result = HygieneCleanupResult {
        removed_empty_dirs: 0,
        pruned_repos: 0,
        deleted_merged_branches: 0,
        errors: Vec::new(),
    };

    if remove_empty_dirs {
        for dir in &report.empty_worktree_dirs {
            // Remove `.DS_Store` if present so `remove_dir` succeeds safely without recursive nuke.
            let ds_store = dir.join(".DS_Store");
            if ds_store.is_file() {
                let _ = fs::remove_file(&ds_store);
            }
            match fs::remove_dir(dir) {
                Ok(()) => result.removed_empty_dirs += 1,
                Err(e) => result.errors.push(format!("remove_dir {}: {e}", dir.display())),
            }
        }
    }

    for repo in &ws.repositories {
        if repo.abs_path.is_dir() {
            match run_git_locked(&repo.abs_path, &["worktree", "prune"], &[], None) {
                Ok(_) => result.pruned_repos += 1,
                Err(e) => result.errors.push(format!("prune {}: {e}", repo.id)),
            }
        }
    }

    if delete_merged_branches {
        for cand in &report.merged_task_branches {
            // Strictly `-d` (merged-only safe delete), NEVER `-D`.
            match run_git_locked(&cand.repo_path, &["branch", "-d", &cand.branch], &[], None) {
                Ok(_) => result.deleted_merged_branches += 1,
                Err(e) => result.errors.push(format!("branch -d {} ({}): {e}", cand.branch, cand.repo_id)),
            }
        }
    }

    Ok(result)
}
