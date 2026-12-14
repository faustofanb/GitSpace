//! Three-tier branch role taxonomy and multi-customer remote branch filtering.

use std::collections::HashSet;

use serde::{Deserialize, Serialize};

use crate::config::ResolvedRepoConfig;
use crate::error::Result;
use crate::git_cmd::run_git;

/// Semantic role assigned to a branch within a workspace repository.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BranchRole {
    /// Production / customer release branch (pinned top).
    Release,
    /// Upstream integration / template branch (pinned top).
    UpstreamTemplate,
    /// Local developer template branch holding local config (pinned top).
    LocalTemplate,
    /// Active `praxis/*` requirement branch (live worktree or unmerged).
    ActiveTask,
    /// Merged `praxis/*` requirement branch without an active worktree (safe cleanup candidate).
    ArchivableTask,
    /// Any other local branch.
    OtherLocal,
    /// Remote branch belonging to this customer/project.
    RelevantRemote,
    /// Remote branch belonging to another customer on a shared remote (collapsed by default).
    FilteredRemote,
}

/// Classified branch entry.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ClassifiedBranch {
    pub name: String,
    pub role: BranchRole,
    pub is_remote: bool,
    pub checked_out_in_worktree: bool,
    pub last_commit_date: Option<String>,
}

/// Complete categorized branch inventory for one repository.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BranchTaxonomy {
    pub release: Vec<ClassifiedBranch>,
    pub upstream_template: Vec<ClassifiedBranch>,
    pub local_template: Vec<ClassifiedBranch>,
    pub active_tasks: Vec<ClassifiedBranch>,
    pub archivable_tasks: Vec<ClassifiedBranch>,
    pub other_local: Vec<ClassifiedBranch>,
    pub relevant_remotes: Vec<ClassifiedBranch>,
    pub filtered_remotes: Vec<ClassifiedBranch>,
}

/// Build customer/project filter keywords from a repository config so shared multi-customer
/// remotes (e.g. 79 `app/<customer>/...` branches) only surface branches relevant to this project.
pub fn derive_remote_filter_tokens(repo: &ResolvedRepoConfig, workspace_id: &str) -> Vec<String> {
    let mut tokens: HashSet<String> = HashSet::new();
    tokens.insert(workspace_id.to_lowercase());

    for br in repo.template_branches.iter().chain(repo.release_branches.iter()) {
        tokens.insert(br.to_lowercase());
        let parts: Vec<&str> = br.split('/').collect();
        // For patterns like `app/奥图弹簧/station/mes` or `奥图弹簧/develop`, extract customer segment.
        if parts.len() >= 2 && parts[0] == "app" {
            let customer = parts[1];
            tokens.insert(customer.to_lowercase());
            // Also retain a 2-char Chinese root prefix (e.g. `奥图` matches both `奥图弹簧` and `奥图五金`).
            let prefix: String = customer.chars().take(2).collect();
            if prefix.chars().count() == 2 && !prefix.is_ascii() {
                tokens.insert(prefix);
            }
        } else if !parts.is_empty() {
            let first = parts[0];
            if first != "feat" && first != "fix" && first != "release" {
                tokens.insert(first.to_lowercase());
                let prefix: String = first.chars().take(2).collect();
                if prefix.chars().count() == 2 && !prefix.is_ascii() {
                    tokens.insert(prefix);
                }
            }
        }
    }

    // Always allow standard shared integration names if configured as templates.
    let mut list: Vec<String> = tokens.into_iter().filter(|t| !t.is_empty()).collect();
    list.sort();
    list
}

/// Standard task branch prefixes recognized across GitSpace and legacy Praxis workspaces.
pub const DEFAULT_TASK_BRANCH_PREFIXES: &[&str] = &["praxis/", "req/", "task/", "gitspace/"];

/// Classify all local and remote branches in `repo` into the three-tier governance taxonomy.
pub fn classify_repo_branches(
    repo: &ResolvedRepoConfig,
    workspace_id: &str,
    checked_out_branches: &HashSet<String>,
) -> Result<BranchTaxonomy> {
    classify_repo_branches_with_prefixes(repo, workspace_id, checked_out_branches, &[], &[])
}

/// Classify branches with optional extra remote whitelist keywords from user settings.
pub fn classify_repo_branches_with_whitelist(
    repo: &ResolvedRepoConfig,
    workspace_id: &str,
    checked_out_branches: &HashSet<String>,
    extra_remote_keywords: &[String],
) -> Result<BranchTaxonomy> {
    classify_repo_branches_with_prefixes(
        repo,
        workspace_id,
        checked_out_branches,
        extra_remote_keywords,
        &[],
    )
}

/// Classify branches with optional extra remote whitelist keywords and custom task branch prefixes.
pub fn classify_repo_branches_with_prefixes(
    repo: &ResolvedRepoConfig,
    workspace_id: &str,
    checked_out_branches: &HashSet<String>,
    extra_remote_keywords: &[String],
    extra_task_prefixes: &[String],
) -> Result<BranchTaxonomy> {
    let release_set: HashSet<&str> = repo.release_branches.iter().map(String::as_str).collect();
    let template_set: HashSet<&str> = repo.template_branches.iter().map(String::as_str).collect();
    let local_tpl = repo.default_branch.as_deref();
    let is_task_branch = |name: &str| -> bool {
        DEFAULT_TASK_BRANCH_PREFIXES
            .iter()
            .any(|p| name.starts_with(p))
            || extra_task_prefixes
                .iter()
                .filter(|p| !p.trim().is_empty())
                .any(|p| name.starts_with(p.trim()))
    };

    // Collect branches already merged into the primary upstream template branch (if present).
    let mut merged_into_upstream: HashSet<String> = HashSet::new();
    if let Some(primary_upstream) = repo.template_branches.first() {
        if let Ok(out) = run_git(
            &repo.abs_path,
            &["branch", "--merged", primary_upstream, "--format=%(refname:short)"],
        ) {
            for line in out.lines() {
                let name = line.trim();
                if !name.is_empty() {
                    merged_into_upstream.insert(name.to_string());
                }
            }
        }
    }

    let mut taxonomy = BranchTaxonomy {
        release: Vec::new(),
        upstream_template: Vec::new(),
        local_template: Vec::new(),
        active_tasks: Vec::new(),
        archivable_tasks: Vec::new(),
        other_local: Vec::new(),
        relevant_remotes: Vec::new(),
        filtered_remotes: Vec::new(),
    };

    // Local branches sorted by latest committer date.
    let local_raw = run_git(
        &repo.abs_path,
        &[
            "branch",
            "--sort=-committerdate",
            "--format=%(refname:short)\t%(committerdate:short)",
        ],
    )?;

    for line in local_raw.lines() {
        let mut parts = line.splitn(2, '\t');
        let name = parts.next().unwrap_or("").trim();
        if name.is_empty() {
            continue;
        }
        let date = parts.next().map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
        let checked_out = checked_out_branches.contains(name);

        let role = if release_set.contains(name) || name.starts_with("release/") {
            BranchRole::Release
        } else if template_set.contains(name) {
            BranchRole::UpstreamTemplate
        } else if local_tpl == Some(name) {
            BranchRole::LocalTemplate
        } else if is_task_branch(name) {
            if !checked_out && merged_into_upstream.contains(name) {
                BranchRole::ArchivableTask
            } else {
                BranchRole::ActiveTask
            }
        } else {
            BranchRole::OtherLocal
        };

        let item = ClassifiedBranch {
            name: name.to_string(),
            role,
            is_remote: false,
            checked_out_in_worktree: checked_out,
            last_commit_date: date,
        };

        match role {
            BranchRole::Release => taxonomy.release.push(item),
            BranchRole::UpstreamTemplate => taxonomy.upstream_template.push(item),
            BranchRole::LocalTemplate => taxonomy.local_template.push(item),
            BranchRole::ActiveTask => taxonomy.active_tasks.push(item),
            BranchRole::ArchivableTask => taxonomy.archivable_tasks.push(item),
            _ => taxonomy.other_local.push(item),
        }
    }

    // Remote branches with multi-customer filtering + user whitelist keywords.
    let mut filter_tokens = derive_remote_filter_tokens(repo, workspace_id);
    for kw in extra_remote_keywords {
        let trimmed = kw.trim().to_lowercase();
        if !trimmed.is_empty() && !filter_tokens.contains(&trimmed) {
            filter_tokens.push(trimmed);
        }
    }
    if let Ok(remote_raw) = run_git(
        &repo.abs_path,
        &[
            "branch",
            "-r",
            "--sort=-committerdate",
            "--format=%(refname:short)\t%(committerdate:short)",
        ],
    ) {
        for line in remote_raw.lines() {
            let mut parts = line.splitn(2, '\t');
            let name = parts.next().unwrap_or("").trim();
            if name.is_empty() || name.ends_with("/HEAD") || name == "origin" {
                continue;
            }
            let date = parts.next().map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
            let stripped = name.strip_prefix("origin/").unwrap_or(name);
            let lowered = stripped.to_lowercase();

            let is_relevant = template_set.contains(stripped)
                || release_set.contains(stripped)
                || filter_tokens.iter().any(|tok| lowered.contains(tok));

            let role = if is_relevant {
                BranchRole::RelevantRemote
            } else {
                BranchRole::FilteredRemote
            };

            let item = ClassifiedBranch {
                name: name.to_string(),
                role,
                is_remote: true,
                checked_out_in_worktree: false,
                last_commit_date: date,
            };
            if is_relevant {
                taxonomy.relevant_remotes.push(item);
            } else {
                taxonomy.filtered_remotes.push(item);
            }
        }
    }

    Ok(taxonomy)
}
