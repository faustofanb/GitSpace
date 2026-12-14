//! Workspace scanner aggregating repositories, worktrees, and cross-repo REQ task groups.

use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::config::{ResolvedRepoConfig, WorkspaceConfig};
use crate::error::Result;
use crate::git_cmd::run_git;
use crate::praxis::{PraxisRequirement, PraxisWorkspaceSnapshot, read_praxis_snapshot};
use crate::settings::{TaskAggregationMode, TaskAggregationRule};
use crate::taxonomy::{BranchTaxonomy, classify_repo_branches};

/// Parsed entry from `git worktree list --porcelain`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorktreeEntry {
    pub path: PathBuf,
    pub head_oid: Option<String>,
    pub branch: Option<String>,
    pub detached: bool,
    pub prunable: bool,
    #[serde(default)]
    pub locked: bool,
    pub dirty_files: usize,
    pub staged_files: usize,
    pub ahead: usize,
    pub behind: usize,
    pub kind: WorktreeKind,
}

/// Structural role of a worktree within the workspace.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorktreeKind {
    /// Main repository checkout holding the upstream template branch.
    Main,
    /// Local template worktree under `.worktrees/.templates/<repo_id>`.
    LocalTemplate,
    /// Requirement task worktree under `.worktrees/<REQ-ID>__<slug>/...`.
    Task,
    /// Other linked worktree outside the standard layout.
    Other,
}

/// Runtime status summary for a single repository.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RepoStatus {
    pub repo_id: String,
    pub name: String,
    pub kind: String,
    pub abs_path: PathBuf,
    pub exists: bool,
    pub worktrees: Vec<WorktreeEntry>,
    pub taxonomy: Option<BranchTaxonomy>,
    pub total_dirty_files: usize,
    pub detached_worktrees: usize,
    pub error: Option<String>,
}

/// One sub-repository worktree participating in a cross-repo requirement task.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TaskRepoWorktree {
    pub repo_id: String,
    pub repo_name: String,
    pub repo_kind: String,
    pub main_repo_path: PathBuf,
    pub worktree_path: PathBuf,
    pub branch: Option<String>,
    pub local_template_branch: Option<String>,
    pub upstream_template_branch: Option<String>,
    /// Exact base commit SHA recorded by Praxis when this worktree was created (if any).
    #[serde(default)]
    pub base_revision: Option<String>,
    pub local_files: Vec<String>,
    /// Paths forbidden from modification by Praxis worktree binding constraints.
    #[serde(default)]
    pub forbidden_paths: Vec<String>,
    /// True if this worktree was explicitly linked via `.praxis/workspace.db`.
    #[serde(default)]
    pub bound_via_praxis: bool,
    pub dirty_files: usize,
    pub staged_files: usize,
    /// Commits on this worktree's HEAD ahead of its template/base branch.
    #[serde(default)]
    pub ahead_commits: usize,
    pub detached: bool,
}

/// Praxis requirement metadata attached to an aggregated task group.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PraxisTaskMeta {
    pub requirement_id: String,
    pub status: String,
    pub status_label_zh: String,
    #[serde(default)]
    pub domains: Vec<String>,
    #[serde(default)]
    pub original_request: String,
    #[serde(default)]
    pub manual_acceptance_status: Option<String>,
    #[serde(default)]
    pub acceptance_label_zh: Option<String>,
    #[serde(default)]
    pub plan_steps: Vec<String>,
    #[serde(default)]
    pub active_constraints: Vec<String>,
    #[serde(default)]
    pub artifact_count: usize,
    #[serde(default)]
    pub bound_via_praxis: bool,
}

impl PraxisTaskMeta {
    pub fn from_requirement(req: &PraxisRequirement, bound_via_praxis: bool) -> Self {
        Self {
            requirement_id: req.requirement_id.clone(),
            status: req.status.clone(),
            status_label_zh: req.status_label_zh().to_string(),
            domains: req.domains.clone(),
            original_request: req.original_request.clone(),
            manual_acceptance_status: req.manual_acceptance_status.clone(),
            acceptance_label_zh: req.acceptance_label_zh().map(str::to_string),
            plan_steps: req.plan_steps.clone(),
            active_constraints: req.active_constraints.clone(),
            artifact_count: req.artifact_count,
            bound_via_praxis,
        }
    }
}

/// Aggregated cross-repo task group (e.g. `REQ-20261212-002__工序在制盘点审核超时与级联锁治理`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TaskGroup {
    /// Full requirement key (e.g. `REQ-20261212-002__工序在制盘点审核超时与级联锁治理`).
    pub task_key: String,
    /// Short requirement ID prefix (e.g. `REQ-20261212-002`).
    pub req_id: String,
    /// Human-readable short title.
    pub title: String,
    pub task_dir: PathBuf,
    pub repos: Vec<TaskRepoWorktree>,
    pub total_dirty_files: usize,
    /// Total commits across linked worktrees ahead of their template/base branches.
    #[serde(default)]
    pub total_ahead_commits: usize,
    pub has_detached: bool,
    /// Live Praxis requirement metadata when matched against `.praxis/workspace.db`.
    #[serde(default)]
    pub praxis: Option<PraxisTaskMeta>,
    /// Rule source that produced this task group (`praxis`, `worktree_dir`, `branch_pattern`).
    #[serde(default = "default_aggregation_source")]
    pub aggregation_source: String,
}

fn default_aggregation_source() -> String {
    "worktree_dir".to_string()
}

/// Complete workspace snapshot ready for GUI rendering and MCP responses.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorkspaceOverview {
    pub workspace_id: String,
    pub workspace_name: String,
    pub root_dir: PathBuf,
    pub repositories: Vec<RepoStatus>,
    pub active_tasks: Vec<TaskGroup>,
    pub total_dirty_files: usize,
    pub total_local_branches: usize,
    pub total_filtered_remotes: usize,
    #[serde(default)]
    pub praxis_db_detected: bool,
    #[serde(default)]
    pub praxis_requirement_count: usize,
}

/// Scan an entire workspace using the default aggregation rule (`PraxisFirst`).
pub fn scan_workspace(ws: &WorkspaceConfig) -> Result<WorkspaceOverview> {
    scan_workspace_with_rules(ws, &TaskAggregationRule::default())
}

/// Scan an entire workspace in bounded parallel chunks (4 repos at a time) and aggregate
/// repositories and cross-repo requirement tasks according to `rule`.
pub fn scan_workspace_with_rules(
    ws: &WorkspaceConfig,
    rule: &TaskAggregationRule,
) -> Result<WorkspaceOverview> {
    let mut scanned: Vec<RepoStatus> = Vec::with_capacity(ws.repositories.len());
    for chunk in ws.repositories.chunks(4) {
        let chunk_results: Vec<RepoStatus> = std::thread::scope(|s| {
            let handles: Vec<_> = chunk
                .iter()
                .map(|repo| s.spawn(move || scan_repo(ws, repo)))
                .collect();
            handles
                .into_iter()
                .map(|h| h.join().expect("repo scan thread panicked"))
                .collect()
        });
        scanned.extend(chunk_results);
    }

    let use_praxis = matches!(
        rule.mode,
        TaskAggregationMode::PraxisFirst | TaskAggregationMode::PraxisOnly
    );
    let praxis_snap = if use_praxis {
        read_praxis_snapshot(&ws.root_dir, &rule.praxis_db_rel_path)
    } else {
        PraxisWorkspaceSnapshot::default()
    };

    let mut repo_statuses = Vec::with_capacity(ws.repositories.len());
    let mut task_map: BTreeMap<String, TaskGroup> = BTreeMap::new();
    let mut total_dirty_files = 0usize;
    let mut total_local_branches = 0usize;
    let mut total_filtered_remotes = 0usize;

    for (repo, status) in ws.repositories.iter().zip(scanned.into_iter()) {
        total_dirty_files += status.total_dirty_files;
        if let Some(ref tax) = status.taxonomy {
            total_local_branches += tax.release.len()
                + tax.upstream_template.len()
                + tax.local_template.len()
                + tax.active_tasks.len()
                + tax.archivable_tasks.len()
                + tax.other_local.len();
            total_filtered_remotes += tax.filtered_remotes.len();
        }

        for wt in &status.worktrees {
            if matches!(wt.kind, WorktreeKind::Main | WorktreeKind::LocalTemplate) {
                continue;
            }

            let resolved = resolve_worktree_task(
                ws,
                repo,
                wt,
                rule,
                if praxis_snap.available {
                    Some(&praxis_snap)
                } else {
                    None
                },
            );
            let Some(m) = resolved else {
                continue;
            };

            let entry = task_map.entry(m.task_key.clone()).or_insert_with(|| TaskGroup {
                task_key: m.task_key.clone(),
                req_id: m.req_id.clone(),
                title: m.title.clone(),
                task_dir: m.task_dir.clone(),
                repos: Vec::new(),
                total_dirty_files: 0,
                total_ahead_commits: 0,
                has_detached: false,
                praxis: m.praxis.clone(),
                aggregation_source: m.source.clone(),
            });
            if entry.praxis.is_none() && m.praxis.is_some() {
                entry.praxis = m.praxis;
                entry.aggregation_source = m.source;
            }
            let upstream_tpl = m
                .base_branch
                .or_else(|| repo.template_branches.first().cloned());
            let ahead_commits = count_commits_ahead_of_base(
                &wt.path,
                repo.default_branch.as_deref(),
                upstream_tpl.as_deref(),
                m.base_revision.as_deref(),
            );
            entry.total_dirty_files += wt.dirty_files;
            entry.total_ahead_commits += ahead_commits;
            entry.has_detached |= wt.detached;

            let mut local_files = repo.local_files.clone();
            for lf in m.extra_local_files {
                if !local_files.iter().any(|x| x == &lf) {
                    local_files.push(lf);
                }
            }

            entry.repos.push(TaskRepoWorktree {
                repo_id: repo.id.clone(),
                repo_name: repo.name.clone(),
                repo_kind: repo.kind.clone(),
                main_repo_path: repo.abs_path.clone(),
                worktree_path: wt.path.clone(),
                branch: wt.branch.clone(),
                local_template_branch: repo.default_branch.clone(),
                upstream_template_branch: upstream_tpl,
                base_revision: m.base_revision,
                local_files,
                forbidden_paths: m.forbidden_paths,
                bound_via_praxis: m.bound_via_praxis,
                dirty_files: wt.dirty_files,
                staged_files: wt.staged_files,
                ahead_commits,
                detached: wt.detached,
            });
        }

        repo_statuses.push(status);
    }

    // Sort active tasks: dirty first, then active Praxis status priority, then newest REQ ID descending.
    let mut active_tasks: Vec<TaskGroup> = task_map
        .into_values()
        .filter(|t| rule.include_clean_worktrees || t.total_dirty_files > 0)
        .collect();
    active_tasks.sort_by(|a, b| {
        (b.total_dirty_files > 0)
            .cmp(&(a.total_dirty_files > 0))
            .then_with(|| praxis_priority(b.praxis.as_ref()).cmp(&praxis_priority(a.praxis.as_ref())))
            .then_with(|| b.req_id.cmp(&a.req_id))
            .then_with(|| b.task_key.cmp(&a.task_key))
    });

    Ok(WorkspaceOverview {
        workspace_id: ws.id.clone(),
        workspace_name: ws.name.clone(),
        root_dir: ws.root_dir.clone(),
        repositories: repo_statuses,
        active_tasks,
        total_dirty_files,
        total_local_branches,
        total_filtered_remotes,
        praxis_db_detected: praxis_snap.available,
        praxis_requirement_count: praxis_snap.requirements.len(),
    })
}

fn praxis_priority(meta: Option<&PraxisTaskMeta>) -> u8 {
    match meta.map(|m| m.status.as_str()) {
        Some("in_progress") => 5,
        Some("verifying") => 4,
        Some("implemented") => 3,
        Some("investigating") | Some("ready") | Some("planned") | Some("analyzed") => 2,
        Some("captured") | Some("completed") => 1,
        _ => 0,
    }
}

struct ResolvedWorktreeMatch {
    task_key: String,
    req_id: String,
    title: String,
    task_dir: PathBuf,
    praxis: Option<PraxisTaskMeta>,
    base_branch: Option<String>,
    base_revision: Option<String>,
    extra_local_files: Vec<String>,
    forbidden_paths: Vec<String>,
    bound_via_praxis: bool,
    source: String,
}

fn status_allowed_by_rule(status: &str, rule: &TaskAggregationRule) -> bool {
    if rule.praxis_include_statuses.is_empty() {
        status != "cancelled"
    } else {
        rule.praxis_include_statuses
            .iter()
            .any(|allowed| allowed.eq_ignore_ascii_case(status))
    }
}

fn resolve_worktree_task(
    ws: &WorkspaceConfig,
    repo: &ResolvedRepoConfig,
    wt: &WorktreeEntry,
    rule: &TaskAggregationRule,
    praxis_snap: Option<&PraxisWorkspaceSnapshot>,
) -> Option<ResolvedWorktreeMatch> {
    let delim = if rule.id_delimiter.is_empty() {
        "__"
    } else {
        rule.id_delimiter.as_str()
    };

    match rule.mode {
        TaskAggregationMode::PraxisFirst | TaskAggregationMode::PraxisOnly => {
            if let Some(snap) = praxis_snap {
                // 1. Direct binding match (exact path / canonical path / (repo_id, branch)).
                if let Some(binding) = snap.find_binding(&repo.id, &wt.path, wt.branch.as_deref()) {
                    if let Some(req) = snap.requirements.get(&binding.requirement_id) {
                        if !status_allowed_by_rule(&req.status, rule) {
                            return None;
                        }
                        let title = if !req.short_name.trim().is_empty() {
                            req.short_name.clone()
                        } else {
                            binding
                                .short_name_snapshot
                                .clone()
                                .unwrap_or_else(|| req.requirement_id.clone())
                        };
                        let task_key = if title == req.requirement_id {
                            req.requirement_id.clone()
                        } else {
                            format!("{}{}{}", req.requirement_id, delim, title)
                        };
                        return Some(ResolvedWorktreeMatch {
                            task_key,
                            req_id: req.requirement_id.clone(),
                            title,
                            task_dir: binding.task_dir.clone(),
                            praxis: Some(PraxisTaskMeta::from_requirement(req, true)),
                            base_branch: binding.base_branch.clone(),
                            base_revision: binding.base_revision.clone(),
                            extra_local_files: binding.local_files.clone(),
                            forbidden_paths: binding.forbidden_paths.clone(),
                            bound_via_praxis: true,
                            source: "praxis".to_string(),
                        });
                    }
                }

                // 2. Soft REQ-ID match against Praxis requirements table.
                if let Some((_key, req_id, _title, task_dir)) = extract_task_identity_with_rule(
                    &ws.worktree_root,
                    &wt.path,
                    wt.branch.as_deref(),
                    rule,
                ) {
                    if let Some(req) = snap.requirements.get(&req_id) {
                        if !status_allowed_by_rule(&req.status, rule) {
                            return None;
                        }
                        let title = if !req.short_name.trim().is_empty() {
                            req.short_name.clone()
                        } else {
                            req.requirement_id.clone()
                        };
                        let task_key = if title == req.requirement_id {
                            req.requirement_id.clone()
                        } else {
                            format!("{}{}{}", req.requirement_id, delim, title)
                        };
                        return Some(ResolvedWorktreeMatch {
                            task_key,
                            req_id: req.requirement_id.clone(),
                            title,
                            task_dir,
                            praxis: Some(PraxisTaskMeta::from_requirement(req, false)),
                            base_branch: None,
                            base_revision: None,
                            extra_local_files: Vec::new(),
                            forbidden_paths: Vec::new(),
                            bound_via_praxis: false,
                            source: "praxis".to_string(),
                        });
                    }
                }
            }

            if rule.mode == TaskAggregationMode::PraxisOnly || !rule.include_unbound_worktrees {
                return None;
            }
            if wt.kind != WorktreeKind::Task {
                return None;
            }
            let (task_key, req_id, title, task_dir) = extract_task_identity_with_rule(
                &ws.worktree_root,
                &wt.path,
                wt.branch.as_deref(),
                rule,
            )?;
            Some(ResolvedWorktreeMatch {
                task_key,
                req_id,
                title,
                task_dir,
                praxis: None,
                base_branch: None,
                base_revision: None,
                extra_local_files: Vec::new(),
                forbidden_paths: Vec::new(),
                bound_via_praxis: false,
                source: "worktree_dir".to_string(),
            })
        }
        TaskAggregationMode::WorktreeDir => {
            if wt.kind != WorktreeKind::Task {
                return None;
            }
            let (task_key, req_id, title, task_dir) =
                extract_task_identity_from_dir(&ws.worktree_root, &wt.path, rule)?;
            if !rule.req_id_prefix.is_empty() && !req_id.starts_with(&rule.req_id_prefix) {
                return None;
            }
            Some(ResolvedWorktreeMatch {
                task_key,
                req_id,
                title,
                task_dir,
                praxis: None,
                base_branch: None,
                base_revision: None,
                extra_local_files: Vec::new(),
                forbidden_paths: Vec::new(),
                bound_via_praxis: false,
                source: "worktree_dir".to_string(),
            })
        }
        TaskAggregationMode::BranchPattern => {
            let branch = wt.branch.as_deref()?;
            let stripped = if rule.branch_prefix.is_empty() {
                branch
            } else {
                branch.strip_prefix(&rule.branch_prefix)?
            };
            let (req_id, title) = split_id_and_title(stripped, &rule.id_delimiter);
            if !rule.req_id_prefix.is_empty() && !req_id.starts_with(&rule.req_id_prefix) {
                return None;
            }
            let task_dir = wt
                .path
                .parent()
                .map(Path::to_path_buf)
                .unwrap_or_else(|| wt.path.clone());
            Some(ResolvedWorktreeMatch {
                task_key: stripped.to_string(),
                req_id,
                title,
                task_dir,
                praxis: None,
                base_branch: None,
                base_revision: None,
                extra_local_files: Vec::new(),
                forbidden_paths: Vec::new(),
                bound_via_praxis: false,
                source: "branch_pattern".to_string(),
            })
        }
    }
}

/// Scan one repository: worktrees, dirty counts, ahead/behind, and branch taxonomy.
pub fn scan_repo(ws: &WorkspaceConfig, repo: &ResolvedRepoConfig) -> RepoStatus {
    if !repo.abs_path.exists() {
        return RepoStatus {
            repo_id: repo.id.clone(),
            name: repo.name.clone(),
            kind: repo.kind.clone(),
            abs_path: repo.abs_path.clone(),
            exists: false,
            worktrees: Vec::new(),
            taxonomy: None,
            total_dirty_files: 0,
            detached_worktrees: 0,
            error: Some("repository directory does not exist".to_string()),
        };
    }

    let worktrees = match parse_worktrees(ws, repo) {
        Ok(list) => list,
        Err(e) => {
            return RepoStatus {
                repo_id: repo.id.clone(),
                name: repo.name.clone(),
                kind: repo.kind.clone(),
                abs_path: repo.abs_path.clone(),
                exists: true,
                worktrees: Vec::new(),
                taxonomy: None,
                total_dirty_files: 0,
                detached_worktrees: 0,
                error: Some(e.to_string()),
            };
        }
    };

    let checked_out: HashSet<String> = worktrees
        .iter()
        .filter_map(|w| w.branch.clone())
        .collect();
    let total_dirty_files = worktrees.iter().map(|w| w.dirty_files).sum();
    let detached_worktrees = worktrees.iter().filter(|w| w.detached).count();
    let taxonomy = classify_repo_branches(repo, &ws.id, &checked_out).ok();

    RepoStatus {
        repo_id: repo.id.clone(),
        name: repo.name.clone(),
        kind: repo.kind.clone(),
        abs_path: repo.abs_path.clone(),
        exists: true,
        worktrees,
        taxonomy,
        total_dirty_files,
        detached_worktrees,
        error: None,
    }
}

fn parse_worktrees(ws: &WorkspaceConfig, repo: &ResolvedRepoConfig) -> Result<Vec<WorktreeEntry>> {
    let raw = run_git(&repo.abs_path, &["worktree", "list", "--porcelain"])?;
    let main_canon = std::fs::canonicalize(&repo.abs_path).unwrap_or_else(|_| repo.abs_path.clone());
    let tpl_dir = ws.worktree_root.join(".templates");

    let mut entries = Vec::new();
    let mut cur_path: Option<PathBuf> = None;
    let mut cur_head: Option<String> = None;
    let mut cur_branch: Option<String> = None;
    let mut cur_detached = false;
    let mut cur_prunable = false;
    let mut cur_locked = false;

    let flush = |entries: &mut Vec<WorktreeEntry>,
                 cur_path: &mut Option<PathBuf>,
                 cur_head: &mut Option<String>,
                 cur_branch: &mut Option<String>,
                 cur_detached: &mut bool,
                 cur_prunable: &mut bool,
                 cur_locked: &mut bool| {
        if let Some(path) = cur_path.take() {
            let canon = std::fs::canonicalize(&path).unwrap_or_else(|_| path.clone());
            let kind = if canon == main_canon {
                WorktreeKind::Main
            } else if path.starts_with(&tpl_dir) {
                WorktreeKind::LocalTemplate
            } else if path.starts_with(&ws.worktree_root) {
                WorktreeKind::Task
            } else {
                WorktreeKind::Other
            };

            let (dirty_files, staged_files) = if path.is_dir() && !*cur_prunable {
                count_dirty_and_staged(&path)
            } else {
                (0, 0)
            };
            let (ahead, behind) = if path.is_dir() && !*cur_prunable {
                count_ahead_behind(&path)
            } else {
                (0, 0)
            };

            entries.push(WorktreeEntry {
                path,
                head_oid: cur_head.take(),
                branch: cur_branch.take(),
                detached: *cur_detached,
                prunable: *cur_prunable,
                locked: *cur_locked,
                dirty_files,
                staged_files,
                ahead,
                behind,
                kind,
            });
            *cur_detached = false;
            *cur_prunable = false;
            *cur_locked = false;
        }
    };

    for line in raw.lines() {
        if line.trim().is_empty() {
            flush(
                &mut entries,
                &mut cur_path,
                &mut cur_head,
                &mut cur_branch,
                &mut cur_detached,
                &mut cur_prunable,
                &mut cur_locked,
            );
            continue;
        }
        if let Some(rest) = line.strip_prefix("worktree ") {
            cur_path = Some(PathBuf::from(rest.trim()));
        } else if let Some(rest) = line.strip_prefix("HEAD ") {
            cur_head = Some(rest.trim().to_string());
        } else if let Some(rest) = line.strip_prefix("branch ") {
            let short = rest.trim().strip_prefix("refs/heads/").unwrap_or(rest.trim());
            cur_branch = Some(short.to_string());
        } else if line == "detached" {
            cur_detached = true;
        } else if line.starts_with("prunable") {
            cur_prunable = true;
        } else if line.starts_with("locked") {
            cur_locked = true;
        }
    }
    flush(
        &mut entries,
        &mut cur_path,
        &mut cur_head,
        &mut cur_branch,
        &mut cur_detached,
        &mut cur_prunable,
        &mut cur_locked,
    );

    Ok(entries)
}

fn count_dirty_and_staged(dir: &Path) -> (usize, usize) {
    let Ok(out) = run_git(dir, &["status", "--porcelain"]) else {
        return (0, 0);
    };
    let mut dirty = 0usize;
    let mut staged = 0usize;
    for line in out.lines() {
        if line.len() < 2 {
            continue;
        }
        dirty += 1;
        let first = line.as_bytes()[0];
        if first != b' ' && first != b'?' {
            staged += 1;
        }
    }
    (dirty, staged)
}

fn count_ahead_behind(dir: &Path) -> (usize, usize) {
    let Ok(out) = run_git(dir, &["rev-list", "--left-right", "--count", "HEAD...@{u}"]) else {
        return (0, 0);
    };
    let mut parts = out.split_whitespace();
    let ahead = parts.next().and_then(|s| s.parse().ok()).unwrap_or(0);
    let behind = parts.next().and_then(|s| s.parse().ok()).unwrap_or(0);
    (ahead, behind)
}

/// Count commits on `worktree_path`'s `HEAD` that are ahead of its base/template branch.
///
/// Checks `local_template`, `origin/<upstream_template>`, `<upstream_template>`, and
/// `base_revision` in priority order and returns the first valid `rev-list --count <base>..HEAD`.
pub fn count_commits_ahead_of_base(
    worktree_path: &Path,
    local_template: Option<&str>,
    upstream_template: Option<&str>,
    base_revision: Option<&str>,
) -> usize {
    if !worktree_path.is_dir() {
        return 0;
    }
    let mut candidates: Vec<String> = Vec::with_capacity(4);
    let mut push_unique = |cand: String| {
        let t = cand.trim();
        if !t.is_empty() && !candidates.iter().any(|c| c == t) {
            candidates.push(t.to_string());
        }
    };

    if let Some(lt) = local_template {
        push_unique(lt.to_string());
    }
    if let Some(ut) = upstream_template {
        let trimmed = ut.trim();
        if !trimmed.is_empty() {
            if !trimmed.starts_with("origin/") {
                push_unique(format!("origin/{trimmed}"));
            }
            push_unique(trimmed.to_string());
        }
    }
    if let Some(rev) = base_revision {
        push_unique(rev.to_string());
    }

    for base in candidates {
        let range = format!("{base}..HEAD");
        if let Ok(out) = run_git(worktree_path, &["rev-list", "--count", &range]) {
            if let Ok(n) = out.trim().parse::<usize>() {
                return n;
            }
        }
    }
    0
}

/// Extract `(task_key, req_id, title, task_dir)` from a task worktree path under `.worktrees/`.
pub fn extract_task_identity(
    worktree_root: &Path,
    wt_path: &Path,
    branch: Option<&str>,
) -> Option<(String, String, String, PathBuf)> {
    extract_task_identity_with_rule(
        worktree_root,
        wt_path,
        branch,
        &TaskAggregationRule::default(),
    )
}

/// Extract `(task_key, req_id, title, task_dir)` using configurable branch prefix and delimiter rules.
pub fn extract_task_identity_with_rule(
    worktree_root: &Path,
    wt_path: &Path,
    branch: Option<&str>,
    rule: &TaskAggregationRule,
) -> Option<(String, String, String, PathBuf)> {
    let rel = wt_path.strip_prefix(worktree_root).ok()?;
    let first_comp = rel.components().next()?.as_os_str().to_str()?.to_string();
    if first_comp.starts_with('.') {
        return None;
    }
    let task_dir = worktree_root.join(&first_comp);
    let key = branch
        .and_then(|b| {
            if rule.branch_prefix.is_empty() {
                None
            } else {
                b.strip_prefix(&rule.branch_prefix)
            }
        })
        .map(str::to_string)
        .unwrap_or_else(|| first_comp.clone());

    let (req_id, title) = split_id_and_title(&key, &rule.id_delimiter);
    Some((key, req_id, title, task_dir))
}

fn extract_task_identity_from_dir(
    worktree_root: &Path,
    wt_path: &Path,
    rule: &TaskAggregationRule,
) -> Option<(String, String, String, PathBuf)> {
    let rel = wt_path.strip_prefix(worktree_root).ok()?;
    let first_comp = rel.components().next()?.as_os_str().to_str()?.to_string();
    if first_comp.starts_with('.') {
        return None;
    }
    let task_dir = worktree_root.join(&first_comp);
    let (req_id, title) = split_id_and_title(&first_comp, &rule.id_delimiter);
    Some((first_comp, req_id, title, task_dir))
}

fn split_id_and_title(key: &str, delimiter: &str) -> (String, String) {
    if !delimiter.is_empty() {
        if let Some((id, title)) = key.split_once(delimiter) {
            return (id.to_string(), title.to_string());
        }
    }
    (key.to_string(), key.to_string())
}
