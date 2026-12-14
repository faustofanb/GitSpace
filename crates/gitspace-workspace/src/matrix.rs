//! Multi-release branch Merge / Cherry-pick / Revert status matrix.
//!
//! Tracks whether a requirement branch has been merged, cherry-picked (by patch-id),
//! or later reverted on each configured template and release branch.

use serde::{Deserialize, Serialize};

use crate::config::{ResolvedRepoConfig, WorkspaceConfig};
use crate::error::{Result, WorkspaceError};
use crate::git_cmd::{run_git, run_git_status_ok};

/// Delivery state of a task branch on one target release/template branch.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeliveryState {
    /// Ancestor merge detected via `git merge-base --is-ancestor`.
    Merged,
    /// Equivalent patch-ids applied via `git cherry` (cherry-pick workflow).
    CherryPicked,
    /// Some commits applied, some still pending on the target branch.
    PartiallyApplied,
    /// Commit subject matches a subsequent `Revert "..."` commit on the target branch.
    Reverted,
    /// Task branch has commits not yet on target branch.
    NotApplied,
    /// Task branch has zero unique commits relative to base (only uncommitted worktree edits).
    UncommittedOnly,
    /// Target or source branch does not exist in this repository.
    BranchMissing,
}

/// Cell in the release delivery matrix.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BranchDeliveryCell {
    pub target_branch: String,
    pub role: String,
    pub state: DeliveryState,
    pub applied_commits: usize,
    pub pending_commits: usize,
    pub revert_commits: Vec<String>,
}

/// Matrix row for one repository participating in a requirement.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RepoReleaseMatrix {
    pub repo_id: String,
    pub repo_name: String,
    pub task_branch: String,
    pub cells: Vec<BranchDeliveryCell>,
}

/// Full cross-repo release delivery matrix for one requirement.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReleaseMatrix {
    pub workspace_id: String,
    pub req_query: String,
    pub repos: Vec<RepoReleaseMatrix>,
}

/// Compute the release delivery matrix for a requirement across all repositories in `ws`
/// that contain a matching task branch (`<prefix><req_query>*`, `praxis/*`, `req/*`, `task/*`, etc.).
pub fn compute_release_matrix(ws: &WorkspaceConfig, req_query: &str) -> Result<ReleaseMatrix> {
    compute_release_matrix_with_prefix(ws, req_query, None)
}

/// Compute the release delivery matrix with an optional preferred task branch prefix.
pub fn compute_release_matrix_with_prefix(
    ws: &WorkspaceConfig,
    req_query: &str,
    preferred_prefix: Option<&str>,
) -> Result<ReleaseMatrix> {
    let mut repos = Vec::new();

    for repo in &ws.repositories {
        if !repo.abs_path.is_dir() {
            continue;
        }
        let Some(task_branch) = find_matching_task_branch(repo, req_query, preferred_prefix) else {
            continue;
        };

        let mut targets: Vec<(String, &str)> = Vec::new();
        if let Some(ref local) = repo.default_branch {
            targets.push((local.clone(), "local_template"));
        }
        for tpl in &repo.template_branches {
            if !targets.iter().any(|(b, _)| b == tpl) {
                targets.push((tpl.clone(), "upstream_template"));
            }
        }
        for rel in &repo.release_branches {
            if !targets.iter().any(|(b, _)| b == rel) {
                targets.push((rel.clone(), "release"));
            }
        }
        // Also include any local `release/*` branches.
        if let Ok(rel_list) = run_git(
            &repo.abs_path,
            &["branch", "--list", "release/*", "--format=%(refname:short)"],
        ) {
            for line in rel_list.lines() {
                let b = line.trim();
                if !b.is_empty() && !targets.iter().any(|(existing, _)| existing == b) {
                    targets.push((b.to_string(), "release"));
                }
            }
        }

        let base_ref = repo
            .default_branch
            .as_deref()
            .or_else(|| repo.template_branches.first().map(String::as_str));

        let mut cells = Vec::with_capacity(targets.len());
        for (target_branch, role) in targets {
            cells.push(evaluate_target_branch(
                repo,
                &task_branch,
                base_ref,
                &target_branch,
                role,
            ));
        }

        repos.push(RepoReleaseMatrix {
            repo_id: repo.id.clone(),
            repo_name: repo.name.clone(),
            task_branch,
            cells,
        });
    }

    if repos.is_empty() {
        return Err(WorkspaceError::NotFound(format!(
            "no matching task branch for '{req_query}' in workspace {}",
            ws.id
        )));
    }

    Ok(ReleaseMatrix {
        workspace_id: ws.id.clone(),
        req_query: req_query.to_string(),
        repos,
    })
}

fn find_matching_task_branch(
    repo: &ResolvedRepoConfig,
    req_query: &str,
    preferred_prefix: Option<&str>,
) -> Option<String> {
    let out = run_git(
        &repo.abs_path,
        &["branch", "--sort=-committerdate", "--format=%(refname:short)"],
    )
    .ok()?;
    let mut exact_candidates: Vec<String> = Vec::new();
    if let Some(pref) = preferred_prefix.map(str::trim).filter(|s| !s.is_empty()) {
        exact_candidates.push(format!("{pref}{req_query}"));
    }
    for pref in crate::taxonomy::DEFAULT_TASK_BRANCH_PREFIXES {
        let candidate = format!("{pref}{req_query}");
        if !exact_candidates.contains(&candidate) {
            exact_candidates.push(candidate);
        }
    }
    let mut substring_hit = None;
    for line in out.lines() {
        let name = line.trim();
        if name == req_query || exact_candidates.iter().any(|c| c == name) {
            return Some(name.to_string());
        }
        if substring_hit.is_none() && name.contains(req_query) {
            substring_hit = Some(name.to_string());
        }
    }
    substring_hit
}

fn evaluate_target_branch(
    repo: &ResolvedRepoConfig,
    task_branch: &str,
    base_ref: Option<&str>,
    target_branch: &str,
    role: &str,
) -> BranchDeliveryCell {
    let target_exists = run_git_status_ok(
        &repo.abs_path,
        &["rev-parse", "--verify", "--quiet", target_branch],
    );
    if !target_exists {
        return BranchDeliveryCell {
            target_branch: target_branch.to_string(),
            role: role.to_string(),
            state: DeliveryState::BranchMissing,
            applied_commits: 0,
            pending_commits: 0,
            revert_commits: Vec::new(),
        };
    }

    // Collect non-merge commit subjects unique to the task branch relative to local/upstream base.
    let task_subjects = collect_task_subjects(repo, task_branch, base_ref);
    let revert_commits = find_revert_commits(repo, target_branch, &task_subjects);

    // Check direct ancestry first.
    let is_ancestor = run_git_status_ok(
        &repo.abs_path,
        &["merge-base", "--is-ancestor", task_branch, target_branch],
    );
    if is_ancestor {
        if !revert_commits.is_empty() {
            return BranchDeliveryCell {
                target_branch: target_branch.to_string(),
                role: role.to_string(),
                state: DeliveryState::Reverted,
                applied_commits: task_subjects.len(),
                pending_commits: 0,
                revert_commits,
            };
        }
        let state = if task_subjects.is_empty() {
            DeliveryState::UncommittedOnly
        } else {
            DeliveryState::Merged
        };
        return BranchDeliveryCell {
            target_branch: target_branch.to_string(),
            role: role.to_string(),
            state,
            applied_commits: task_subjects.len(),
            pending_commits: 0,
            revert_commits: Vec::new(),
        };
    }

    // Fall back to patch-id comparison via `git cherry <target> <task_branch> [<base>]`.
    let cherry_args: Vec<&str> = match base_ref {
        Some(base) if run_git_status_ok(&repo.abs_path, &["rev-parse", "--verify", "--quiet", base]) => {
            vec!["cherry", target_branch, task_branch, base]
        }
        _ => vec!["cherry", target_branch, task_branch],
    };

    let mut applied = 0usize;
    let mut pending = 0usize;
    if let Ok(out) = run_git(&repo.abs_path, &cherry_args) {
        for line in out.lines() {
            if line.starts_with("- ") {
                applied += 1;
            } else if line.starts_with("+ ") {
                pending += 1;
            }
        }
    }

    let state = if !revert_commits.is_empty() {
        DeliveryState::Reverted
    } else if applied == 0 && pending == 0 {
        DeliveryState::UncommittedOnly
    } else if applied > 0 && pending == 0 {
        DeliveryState::CherryPicked
    } else if applied > 0 && pending > 0 {
        DeliveryState::PartiallyApplied
    } else {
        DeliveryState::NotApplied
    };

    BranchDeliveryCell {
        target_branch: target_branch.to_string(),
        role: role.to_string(),
        state,
        applied_commits: applied,
        pending_commits: pending,
        revert_commits,
    }
}

fn collect_task_subjects(
    repo: &ResolvedRepoConfig,
    task_branch: &str,
    base_ref: Option<&str>,
) -> Vec<String> {
    let range = match base_ref {
        Some(base) if run_git_status_ok(&repo.abs_path, &["rev-parse", "--verify", "--quiet", base]) => {
            format!("{base}..{task_branch}")
        }
        _ => format!("{task_branch}~10..{task_branch}"),
    };
    run_git(&repo.abs_path, &["log", "--no-merges", "--format=%s", &range])
        .map(|s| {
            s.lines()
                .map(str::trim)
                .filter(|l| !l.is_empty())
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default()
}

fn find_revert_commits(
    repo: &ResolvedRepoConfig,
    target_branch: &str,
    task_subjects: &[String],
) -> Vec<String> {
    if task_subjects.is_empty() {
        return Vec::new();
    }
    let Ok(log) = run_git(
        &repo.abs_path,
        &["log", "-n", "120", "--grep=^Revert ", "--format=%h %s", target_branch],
    ) else {
        return Vec::new();
    };

    let mut hits = Vec::new();
    for line in log.lines() {
        for subj in task_subjects {
            if line.contains(subj) {
                hits.push(line.to_string());
                break;
            }
        }
    }
    hits
}
