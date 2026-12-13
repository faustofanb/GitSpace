//! Fork & IntelliJ IDEA parity Git management operations:
//! - Repository cloning, remote management, tag management
//! - Worktree lock/unlock, prune, safe removal, and setup command execution
//! - Rich branch listing & mutations (create, rename, delete, rebase, push + set-upstream)
//! - Multi-condition commit history filtering (branch, author, date range, path, grep, merges)
//!   and per-commit changed file inspection.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use chrono::Utc;
use serde::{Deserialize, Serialize};

use crate::config::{ResolvedRepoConfig, WorkspaceConfig};
use crate::error::{Result, WorkspaceError};
use crate::git_cmd::{run_git, run_git_locked, run_git_status_ok};
use crate::ops::{
    CrossRepoCommitHit, RepoOpOutcome, format_datetime_zh, format_relative_time_zh,
    run_custom_command,
};

/// Configured Git remote URLs.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RemoteInfo {
    pub name: String,
    pub fetch_url: String,
    pub push_url: String,
}

/// Repository Git tag metadata.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct TagInfo {
    pub name: String,
    pub oid: String,
    pub short_oid: String,
    pub date: String,
    pub relative_date: String,
    pub message: String,
    pub is_annotated: bool,
}

/// Fork/IDEA-grade enriched branch row with author, timestamp, merge state, upstream & worktree binding.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BranchRichInfo {
    pub name: String,
    pub is_remote: bool,
    pub is_head: bool,
    pub oid: String,
    pub short_oid: String,
    pub author: String,
    pub committer_unix: i64,
    pub relative_date: String,
    pub date: String,
    pub subject: String,
    pub upstream: Option<String>,
    pub ahead: usize,
    pub behind: usize,
    pub merged_into_template: bool,
    pub worktree_path: Option<PathBuf>,
    pub worktree_dirty: usize,
    pub worktree_locked: bool,
}

/// Multi-dimensional filter query for Git commit history (IDEA Log & Fork parity).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct CommitFilterQuery {
    /// Branch name, `--all`, `--branches`, or `None` (current HEAD / all).
    pub branch_or_scope: Option<String>,
    /// Case-insensitive author filter (e.g. current Git user name).
    pub author: Option<String>,
    /// Filter commits within last N days.
    pub since_days: Option<u32>,
    /// Explicit `--since` date string (e.g. `2026-12-01`).
    pub since: Option<String>,
    /// Explicit `--until` date string.
    pub until: Option<String>,
    /// Optional relative path / directory pathspec filter.
    pub pathspec: Option<String>,
    /// Optional commit message substring (`--grep`).
    pub message_grep: Option<String>,
    pub exclude_merges: bool,
    pub only_merges: bool,
    pub limit: usize,
}

/// Rich filtered commit row.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FilteredCommitEntry {
    pub oid: String,
    pub short_oid: String,
    pub subject: String,
    pub author: String,
    pub author_time_unix: i64,
    pub relative_time: String,
    pub date: String,
    pub refs: String,
    pub parents: Vec<String>,
}

/// Single file changed inside a commit (`git show --numstat --name-status`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CommitChangedFile {
    pub status: String,
    pub path: String,
    pub insertions: usize,
    pub deletions: usize,
}

/// Clone a Git repository into `<ws_root>/<target_rel_path>`.
pub fn clone_repo_into_workspace(
    ws_root: &Path,
    url: &str,
    target_rel_path: &str,
    branch_opt: Option<&str>,
) -> Result<PathBuf> {
    let url = url.trim();
    let rel = target_rel_path.trim().trim_start_matches('/');
    if url.is_empty() || rel.is_empty() {
        return Err(WorkspaceError::SafetyBlocked(
            "克隆地址与目标子目录名均不能为空".to_string(),
        ));
    }
    let dst = ws_root.join(rel);
    if dst.exists() {
        return Err(WorkspaceError::SafetyBlocked(format!(
            "目标目录已存在：{}",
            dst.display()
        )));
    }
    let dst_str = dst.to_string_lossy().to_string();
    let mut args = vec!["clone"];
    if let Some(br) = branch_opt.filter(|s| !s.trim().is_empty()) {
        args.push("-b");
        args.push(br.trim());
    }
    args.push(url);
    args.push(&dst_str);
    run_git_locked(ws_root, &args, &[], None)?;
    Ok(dst)
}

/// List all configured remotes (`fetch` + `push` URLs) for a repository.
pub fn list_repo_remotes(repo_dir: &Path) -> Result<Vec<RemoteInfo>> {
    let raw = run_git(repo_dir, &["remote", "-v"])?;
    let mut map: HashMap<String, RemoteInfo> = HashMap::new();
    for line in raw.lines() {
        let mut parts = line.split_whitespace();
        let Some(name) = parts.next() else { continue };
        let Some(url) = parts.next() else { continue };
        let kind = parts.next().unwrap_or("");
        let entry = map.entry(name.to_string()).or_insert_with(|| RemoteInfo {
            name: name.to_string(),
            fetch_url: String::new(),
            push_url: String::new(),
        });
        if kind.contains("push") {
            entry.push_url = url.to_string();
        } else {
            entry.fetch_url = url.to_string();
            if entry.push_url.is_empty() {
                entry.push_url = url.to_string();
            }
        }
    }
    let mut out: Vec<RemoteInfo> = map.into_values().collect();
    out.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(out)
}

/// Add a new remote or update an existing remote's URL.
pub fn set_repo_remote(repo_dir: &Path, name: &str, url: &str) -> Result<RepoOpOutcome> {
    let name = name.trim();
    let url = url.trim();
    if name.is_empty() || url.is_empty() {
        return Err(WorkspaceError::SafetyBlocked("远端名称与 URL 不能为空".to_string()));
    }
    let exists = list_repo_remotes(repo_dir)
        .map(|list| list.iter().any(|r| r.name == name))
        .unwrap_or(false);
    if exists {
        run_git_locked(repo_dir, &["remote", "set-url", name, url], &[], None)?;
    } else {
        run_git_locked(repo_dir, &["remote", "add", name, url], &[], None)?;
    }
    Ok(RepoOpOutcome {
        repo_id: repo_dir
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("repo")
            .to_string(),
        op: if exists { "remote set-url" } else { "remote add" }.to_string(),
        ok: true,
        message: format!("已保存远端 {name} → {url}"),
        conflicted_files: Vec::new(),
    })
}

/// Remove a configured remote.
pub fn remove_repo_remote(repo_dir: &Path, name: &str) -> Result<RepoOpOutcome> {
    let name = name.trim();
    if name.is_empty() {
        return Err(WorkspaceError::SafetyBlocked("远端名称不能为空".to_string()));
    }
    run_git_locked(repo_dir, &["remote", "remove", name], &[], None)?;
    Ok(RepoOpOutcome {
        repo_id: repo_dir
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("repo")
            .to_string(),
        op: "remote remove".to_string(),
        ok: true,
        message: format!("已移除远端 {name}"),
        conflicted_files: Vec::new(),
    })
}

/// List tags sorted newest-first with commit OID, date, and tag/commit message.
pub fn list_repo_tags(repo_dir: &Path, limit: usize) -> Result<Vec<TagInfo>> {
    let now_ts = Utc::now().timestamp();
    let raw = run_git(
        repo_dir,
        &[
            "for-each-ref",
            "--sort=-creatordate",
            "--format=%(refname:short)%1f%(objectname)%1f%(objecttype)%1f%(creatordate:unix)%1f%(contents:subject)",
            "refs/tags",
        ],
    )?;
    let mut out = Vec::new();
    for line in raw.lines().take(limit.clamp(1, 500)) {
        let cols: Vec<&str> = line.split('\x1f').collect();
        if cols.len() < 5 {
            continue;
        }
        let ts = cols[3].parse::<i64>().unwrap_or(0);
        out.push(TagInfo {
            name: cols[0].to_string(),
            oid: cols[1].to_string(),
            short_oid: cols[1].chars().take(8).collect(),
            date: format_datetime_zh(ts),
            relative_date: format_relative_time_zh(ts, now_ts),
            message: cols[4].to_string(),
            is_annotated: cols[2] == "tag",
        });
    }
    Ok(out)
}

/// Create a lightweight or annotated tag at `target_ref` (defaults to `HEAD`).
pub fn create_repo_tag(
    repo_dir: &Path,
    tag_name: &str,
    target_ref: Option<&str>,
    message: Option<&str>,
) -> Result<RepoOpOutcome> {
    let tag_name = tag_name.trim();
    if tag_name.is_empty() {
        return Err(WorkspaceError::SafetyBlocked("标签名不能为空".to_string()));
    }
    let mut args = vec!["tag"];
    if let Some(msg) = message.filter(|m| !m.trim().is_empty()) {
        args.push("-a");
        args.push(tag_name);
        args.push("-m");
        args.push(msg.trim());
    } else {
        args.push(tag_name);
    }
    if let Some(target) = target_ref.filter(|t| !t.trim().is_empty()) {
        args.push(target.trim());
    }
    run_git_locked(repo_dir, &args, &[], None)?;
    Ok(RepoOpOutcome {
        repo_id: repo_dir
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("repo")
            .to_string(),
        op: "tag create".to_string(),
        ok: true,
        message: format!("已创建标签 {tag_name}"),
        conflicted_files: Vec::new(),
    })
}

/// Delete a local tag (and optionally the remote tag on `origin`).
pub fn delete_repo_tag(repo_dir: &Path, tag_name: &str) -> Result<RepoOpOutcome> {
    let tag_name = tag_name.trim();
    run_git_locked(repo_dir, &["tag", "-d", tag_name], &[], None)?;
    Ok(RepoOpOutcome {
        repo_id: repo_dir
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("repo")
            .to_string(),
        op: "tag delete".to_string(),
        ok: true,
        message: format!("已删除本地标签 {tag_name}"),
        conflicted_files: Vec::new(),
    })
}

/// Push a single tag to `remote` (defaults to `origin`).
pub fn push_repo_tag(repo_dir: &Path, remote: &str, tag_name: &str) -> Result<RepoOpOutcome> {
    let remote = if remote.trim().is_empty() { "origin" } else { remote.trim() };
    let tag_ref = format!("refs/tags/{}", tag_name.trim());
    run_git_locked(repo_dir, &["push", remote, &tag_ref], &[], None)?;
    Ok(RepoOpOutcome {
        repo_id: repo_dir
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("repo")
            .to_string(),
        op: "tag push".to_string(),
        ok: true,
        message: format!("已推送标签 {tag_name} 到 {remote}"),
        conflicted_files: Vec::new(),
    })
}

/// Lock a linked worktree to protect it from pruning/accidental removal.
pub fn lock_worktree(repo_dir: &Path, wt_path: &Path, reason: Option<&str>) -> Result<RepoOpOutcome> {
    let wt_str = wt_path.to_string_lossy().to_string();
    let mut args = vec!["worktree", "lock"];
    if let Some(r) = reason.filter(|s| !s.trim().is_empty()) {
        args.push("--reason");
        args.push(r.trim());
    }
    args.push(&wt_str);
    run_git_locked(repo_dir, &args, &[], None)?;
    Ok(RepoOpOutcome {
        repo_id: repo_dir
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("repo")
            .to_string(),
        op: "worktree lock".to_string(),
        ok: true,
        message: format!("已锁定工作树：{}", wt_path.display()),
        conflicted_files: Vec::new(),
    })
}

/// Unlock a previously locked linked worktree.
pub fn unlock_worktree(repo_dir: &Path, wt_path: &Path) -> Result<RepoOpOutcome> {
    let wt_str = wt_path.to_string_lossy().to_string();
    run_git_locked(repo_dir, &["worktree", "unlock", &wt_str], &[], None)?;
    Ok(RepoOpOutcome {
        repo_id: repo_dir
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("repo")
            .to_string(),
        op: "worktree unlock".to_string(),
        ok: true,
        message: format!("已解锁工作树：{}", wt_path.display()),
        conflicted_files: Vec::new(),
    })
}

/// Prune stale/missing linked worktree administrative files (`git worktree prune -v`).
pub fn prune_worktrees(repo_dir: &Path) -> Result<RepoOpOutcome> {
    let out = run_git_locked(repo_dir, &["worktree", "prune", "-v"], &[], None)?;
    Ok(RepoOpOutcome {
        repo_id: repo_dir
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("repo")
            .to_string(),
        op: "worktree prune".to_string(),
        ok: true,
        message: if out.trim().is_empty() {
            "无可清理的失效工作树引用".to_string()
        } else {
            out.trim().to_string()
        },
        conflicted_files: Vec::new(),
    })
}

/// Safely remove a linked worktree (and optionally its local branch).
/// Refuses to remove the main repository directory or a dirty worktree unless `force = true`.
pub fn remove_worktree_safe(
    repo_dir: &Path,
    wt_path: &Path,
    force: bool,
    delete_branch: Option<&str>,
) -> Result<RepoOpOutcome> {
    let repo_canon = std::fs::canonicalize(repo_dir).unwrap_or_else(|_| repo_dir.to_path_buf());
    let wt_canon = std::fs::canonicalize(wt_path).unwrap_or_else(|_| wt_path.to_path_buf());
    if repo_canon == wt_canon {
        return Err(WorkspaceError::SafetyBlocked(
            "禁止移除主工作树目录".to_string(),
        ));
    }
    if !force && wt_path.is_dir() {
        let dirty = run_git(wt_path, &["status", "--porcelain"]).unwrap_or_default();
        if !dirty.trim().is_empty() {
            return Err(WorkspaceError::SafetyBlocked(
                "工作树存在未提交改动，已阻止安全移除（如需强制移除请先暂存/提交或选择强制）"
                    .to_string(),
            ));
        }
    }
    let wt_str = wt_path.to_string_lossy().to_string();
    let args: Vec<&str> = if force {
        vec!["worktree", "remove", "--force", &wt_str]
    } else {
        vec!["worktree", "remove", &wt_str]
    };
    run_git_locked(repo_dir, &args, &[], None)?;
    let _ = run_git_locked(repo_dir, &["worktree", "prune"], &[], None);

    let mut msg = format!("已移除工作树：{}", wt_path.display());
    if let Some(br) = delete_branch.filter(|b| !b.trim().is_empty()) {
        let del_flag = if force { "-D" } else { "-d" };
        if run_git_locked(repo_dir, &["branch", del_flag, br.trim()], &[], None).is_ok() {
            msg.push_str(&format!("，并已删除分支 {br}"));
        }
    }
    Ok(RepoOpOutcome {
        repo_id: repo_dir
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("repo")
            .to_string(),
        op: "worktree remove".to_string(),
        ok: true,
        message: msg,
        conflicted_files: Vec::new(),
    })
}

/// Run configured `worktree_setup_commands` (e.g. `pnpm install --offline --frozen-lockfile`)
/// inside a newly created worktree.
pub fn run_worktree_setup_commands(
    repo: &ResolvedRepoConfig,
    worktree_dir: &Path,
) -> Vec<RepoOpOutcome> {
    let mut outcomes = Vec::new();
    for cmd in &repo.worktree_setup_commands {
        let res = run_custom_command(&repo.id, worktree_dir, cmd);
        let ok = res.ok;
        outcomes.push(res);
        if !ok {
            break;
        }
    }
    outcomes
}

/// Read configured Git user name (`git config user.name`) for "仅我提交" branch/history filters.
pub fn get_git_user_name(repo_dir: &Path) -> Option<String> {
    run_git(repo_dir, &["config", "user.name"])
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

/// Build Fork/IDEA-grade enriched branch list (both local & remote) with author, timestamp,
/// merge status against template/default branch, upstream ahead/behind, and worktree binding.
pub fn list_branch_rich_entries(repo: &ResolvedRepoConfig) -> Result<Vec<BranchRichInfo>> {
    if !repo.abs_path.is_dir() || !repo.abs_path.join(".git").exists() {
        return Ok(Vec::new());
    }
    let now_ts = Utc::now().timestamp();
    let wt_by_branch = collect_worktree_map(&repo.abs_path);

    // Collect branches merged into the primary template/default reference.
    let mut merged_set: HashSet<String> = HashSet::new();
    let base_candidates: Vec<&str> = repo
        .template_branches
        .iter()
        .map(String::as_str)
        .chain(repo.default_branch.as_deref())
        .collect();
    for base in base_candidates {
        if let Ok(raw) = run_git(&repo.abs_path, &["branch", "--format=%(refname:short)", "--merged", base]) {
            for line in raw.lines() {
                let t = line.trim();
                if !t.is_empty() {
                    merged_set.insert(t.to_string());
                }
            }
        }
    }

    let raw = run_git(
        &repo.abs_path,
        &[
            "for-each-ref",
            "--sort=-committerdate",
            "--format=%(refname)%1f%(refname:short)%1f%(HEAD)%1f%(objectname)%1f%(authorname)%1f%(committerdate:unix)%1f%(subject)%1f%(upstream:short)%1f%(upstream:track)",
            "refs/heads",
            "refs/remotes",
        ],
    )?;

    let mut out = Vec::new();
    for line in raw.lines() {
        let cols: Vec<&str> = line.split('\x1f').collect();
        if cols.len() < 9 {
            continue;
        }
        let full_ref = cols[0];
        let short_name = cols[1];
        if short_name.ends_with("/HEAD") || full_ref.ends_with("/HEAD") {
            continue;
        }
        let is_remote = full_ref.starts_with("refs/remotes/");
        let is_head = cols[2].trim() == "*";
        let oid = cols[3].to_string();
        let short_oid: String = oid.chars().take(8).collect();
        let author = cols[4].to_string();
        let ts = cols[5].parse::<i64>().unwrap_or(0);
        let subject = cols[6].to_string();
        let upstream = (!cols[7].is_empty()).then(|| cols[7].to_string());
        let (ahead, behind) = parse_upstream_track(cols[8]);
        let wt_info = if is_remote {
            None
        } else {
            wt_by_branch.get(short_name).cloned()
        };

        out.push(BranchRichInfo {
            name: short_name.to_string(),
            is_remote,
            is_head,
            oid,
            short_oid,
            author,
            committer_unix: ts,
            relative_date: format_relative_time_zh(ts, now_ts),
            date: format_datetime_zh(ts),
            subject,
            upstream,
            ahead,
            behind,
            merged_into_template: !is_remote && merged_set.contains(short_name),
            worktree_path: wt_info.as_ref().map(|w| w.0.clone()),
            worktree_dirty: wt_info.as_ref().map(|w| w.1).unwrap_or(0),
            worktree_locked: wt_info.as_ref().map(|w| w.2).unwrap_or(false),
        });
    }
    Ok(out)
}

fn collect_worktree_map(repo_dir: &Path) -> HashMap<String, (PathBuf, usize, bool)> {
    let mut map = HashMap::new();
    let Ok(raw) = run_git(repo_dir, &["worktree", "list", "--porcelain"]) else {
        return map;
    };
    let mut cur_path: Option<PathBuf> = None;
    let mut cur_branch: Option<String> = None;
    let mut cur_locked = false;
    let flush = |path: Option<PathBuf>,
                 branch: Option<String>,
                 locked: bool,
                 out: &mut HashMap<String, (PathBuf, usize, bool)>| {
        if let (Some(p), Some(b)) = (path, branch) {
            let dirty = if p.is_dir() {
                run_git(&p, &["status", "--porcelain"])
                    .map(|s| s.lines().filter(|l| !l.trim().is_empty()).count())
                    .unwrap_or(0)
            } else {
                0
            };
            out.insert(b, (p, dirty, locked));
        }
    };
    for line in raw.lines() {
        let t = line.trim();
        if t.is_empty() {
            flush(cur_path.take(), cur_branch.take(), cur_locked, &mut map);
            cur_locked = false;
        } else if let Some(p) = t.strip_prefix("worktree ") {
            cur_path = Some(PathBuf::from(p.trim()));
        } else if let Some(b) = t.strip_prefix("branch refs/heads/") {
            cur_branch = Some(b.trim().to_string());
        } else if t.starts_with("locked") {
            cur_locked = true;
        }
    }
    flush(cur_path, cur_branch, cur_locked, &mut map);
    map
}

fn parse_upstream_track(track: &str) -> (usize, usize) {
    let mut ahead = 0usize;
    let mut behind = 0usize;
    let cleaned = track.trim().trim_matches(|c| c == '[' || c == ']');
    for part in cleaned.split(',') {
        let p = part.trim();
        if let Some(n) = p.strip_prefix("ahead ") {
            ahead = n.trim().parse().unwrap_or(0);
        } else if let Some(n) = p.strip_prefix("behind ") {
            behind = n.trim().parse().unwrap_or(0);
        }
    }
    (ahead, behind)
}

/// Create a new local branch from `start_point` (optionally checking it out immediately).
pub fn create_branch(
    repo_dir: &Path,
    new_branch: &str,
    start_point: Option<&str>,
    checkout: bool,
) -> Result<RepoOpOutcome> {
    let new_br = new_branch.trim();
    if new_br.is_empty() {
        return Err(WorkspaceError::SafetyBlocked("新分支名不能为空".to_string()));
    }
    let mut args = if checkout {
        vec!["checkout", "-b", new_br]
    } else {
        vec!["branch", new_br]
    };
    if let Some(sp) = start_point.filter(|s| !s.trim().is_empty()) {
        args.push(sp.trim());
    }
    run_git_locked(repo_dir, &args, &[], None)?;
    Ok(RepoOpOutcome {
        repo_id: repo_dir
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("repo")
            .to_string(),
        op: if checkout { "checkout -b" } else { "branch create" }.to_string(),
        ok: true,
        message: if checkout {
            format!("已创建并检出分支 {new_br}")
        } else {
            format!("已创建分支 {new_br}")
        },
        conflicted_files: Vec::new(),
    })
}

/// Rename a local branch (`git branch -m <old> <new>`).
pub fn rename_branch(repo_dir: &Path, old_name: &str, new_name: &str) -> Result<RepoOpOutcome> {
    let old_n = old_name.trim();
    let new_n = new_name.trim();
    if old_n.is_empty() || new_n.is_empty() {
        return Err(WorkspaceError::SafetyBlocked("原分支名与新分支名均不能为空".to_string()));
    }
    run_git_locked(repo_dir, &["branch", "-m", old_n, new_n], &[], None)?;
    Ok(RepoOpOutcome {
        repo_id: repo_dir
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("repo")
            .to_string(),
        op: "branch rename".to_string(),
        ok: true,
        message: format!("已将分支 {old_n} 重命名为 {new_n}"),
        conflicted_files: Vec::new(),
    })
}

/// Safely delete a local branch (refusing protected branches like main/master/develop/template/release).
pub fn delete_branch_safe(
    repo: &ResolvedRepoConfig,
    branch_name: &str,
    force: bool,
    extra_protected: &[String],
) -> Result<RepoOpOutcome> {
    let br = branch_name.trim();
    if br.is_empty() {
        return Err(WorkspaceError::SafetyBlocked("分支名不能为空".to_string()));
    }
    let mut protected: HashSet<&str> = ["main", "master", "develop", "local"].into_iter().collect();
    if let Some(ref d) = repo.default_branch {
        protected.insert(d.as_str());
    }
    for b in &repo.template_branches {
        protected.insert(b.as_str());
    }
    for b in &repo.release_branches {
        protected.insert(b.as_str());
    }
    for b in extra_protected {
        protected.insert(b.as_str());
    }
    if protected.contains(br) {
        return Err(WorkspaceError::SafetyBlocked(format!(
            "分支 '{br}' 属于受保护的核心/模板/发布分支，已禁止删除"
        )));
    }
    let flag = if force { "-D" } else { "-d" };
    run_git_locked(&repo.abs_path, &["branch", flag, br], &[], None)?;
    Ok(RepoOpOutcome {
        repo_id: repo.id.clone(),
        op: format!("branch {flag}"),
        ok: true,
        message: format!("已删除本地分支 {br}"),
        conflicted_files: Vec::new(),
    })
}

/// Rebase current branch onto `onto_branch` (fail-closed: aborts cleanly if conflicts occur).
pub fn rebase_onto_branch(repo_dir: &Path, onto_branch: &str) -> Result<RepoOpOutcome> {
    let onto = onto_branch.trim();
    if onto.is_empty() {
        return Err(WorkspaceError::SafetyBlocked("目标变基分支不能为空".to_string()));
    }
    let dirty = run_git(repo_dir, &["status", "--porcelain"]).unwrap_or_default();
    if !dirty.trim().is_empty() {
        return Err(WorkspaceError::SafetyBlocked(
            "当前工作树存在未提交改动，请先暂存或提交后再执行变基".to_string(),
        ));
    }
    match run_git_locked(repo_dir, &["rebase", onto], &[], None) {
        Ok(out) => Ok(RepoOpOutcome {
            repo_id: repo_dir
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("repo")
                .to_string(),
            op: format!("rebase {onto}"),
            ok: true,
            message: if out.trim().is_empty() {
                format!("已成功变基到 {onto}")
            } else {
                out.trim().to_string()
            },
            conflicted_files: Vec::new(),
        }),
        Err(e) => {
            let conflicted: Vec<String> = run_git(repo_dir, &["diff", "--name-only", "--diff-filter=U"])
                .unwrap_or_default()
                .lines()
                .map(str::to_string)
                .collect();
            let _ = run_git_locked(repo_dir, &["rebase", "--abort"], &[], None);
            Ok(RepoOpOutcome {
                repo_id: repo_dir
                    .file_name()
                    .and_then(|s| s.to_str())
                    .unwrap_or("repo")
                    .to_string(),
                op: format!("rebase {onto}"),
                ok: false,
                message: format!("变基发生冲突已自动中止回滚：{e}"),
                conflicted_files: conflicted,
            })
        }
    }
}

/// Push a local branch and set upstream tracking (`git push -u <remote> <branch>`).
pub fn push_branch_set_upstream(
    repo_dir: &Path,
    remote: &str,
    branch: &str,
) -> Result<RepoOpOutcome> {
    let remote = if remote.trim().is_empty() { "origin" } else { remote.trim() };
    let branch = branch.trim();
    run_git_locked(repo_dir, &["push", "-u", remote, branch], &[], None)?;
    Ok(RepoOpOutcome {
        repo_id: repo_dir
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("repo")
            .to_string(),
        op: format!("push -u {remote} {branch}"),
        ok: true,
        message: format!("已推送 {branch} 并绑定上游 {remote}/{branch}"),
        conflicted_files: Vec::new(),
    })
}

/// Run a multi-dimensional filtered `git log` query (branch, author, date, path, grep, merge mode).
pub fn query_filtered_commits(
    repo_dir: &Path,
    query: &CommitFilterQuery,
) -> Result<Vec<FilteredCommitEntry>> {
    let now_ts = Utc::now().timestamp();
    let lim = if query.limit == 0 { 80 } else { query.limit.clamp(1, 500) };
    let lim_str = lim.to_string();

    let mut owned_args: Vec<String> = vec!["log".to_string()];
    if let Some(ref scope) = query.branch_or_scope {
        let s = scope.trim();
        if !s.is_empty() {
            owned_args.push(s.to_string());
        }
    } else {
        owned_args.push("--all".to_string());
    }
    owned_args.push("-n".to_string());
    owned_args.push(lim_str);
    owned_args.push("--regexp-ignore-case".to_string());
    owned_args.push("--fixed-strings".to_string());

    if let Some(ref author) = query.author.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        owned_args.push(format!("--author={author}"));
    }
    if let Some(days) = query.since_days {
        owned_args.push(format!("--since={days} days ago"));
    } else if let Some(ref since) = query.since.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        owned_args.push(format!("--since={since}"));
    }
    if let Some(ref until) = query.until.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        owned_args.push(format!("--until={until}"));
    }
    if let Some(ref grep) = query.message_grep.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        owned_args.push(format!("--grep={grep}"));
    }
    if query.exclude_merges {
        owned_args.push("--no-merges".to_string());
    } else if query.only_merges {
        owned_args.push("--merges".to_string());
    }

    owned_args.push("--format=%H%x1f%h%x1f%s%x1f%an%x1f%at%x1f%D%x1f%P".to_string());

    if let Some(ref pathspec) = query.pathspec.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        owned_args.push("--".to_string());
        owned_args.push(pathspec.to_string());
    }

    let arg_refs: Vec<&str> = owned_args.iter().map(String::as_str).collect();
    let raw = run_git(repo_dir, &arg_refs)?;
    let mut out = Vec::new();
    for line in raw.lines() {
        let cols: Vec<&str> = line.split('\x1f').collect();
        if cols.len() < 7 {
            continue;
        }
        let ts = cols[4].parse::<i64>().unwrap_or(0);
        let parents: Vec<String> = cols[6]
            .split_whitespace()
            .map(str::to_string)
            .collect();
        out.push(FilteredCommitEntry {
            oid: cols[0].to_string(),
            short_oid: cols[1].to_string(),
            subject: cols[2].to_string(),
            author: cols[3].to_string(),
            author_time_unix: ts,
            relative_time: format_relative_time_zh(ts, now_ts),
            date: format_datetime_zh(ts),
            refs: cols[5].to_string(),
            parents,
        });
    }
    Ok(out)
}

/// Execute multi-dimensional filtered commit search across all (or one) workspace repositories.
pub fn query_workspace_filtered_commits(
    ws: &WorkspaceConfig,
    repo_filter: Option<&str>,
    query: &CommitFilterQuery,
) -> Vec<CrossRepoCommitHit> {
    let mut hits: Vec<(i64, CrossRepoCommitHit)> = Vec::new();
    for repo in &ws.repositories {
        if repo_filter.is_some_and(|rf| rf != repo.id) {
            continue;
        }
        if !repo.abs_path.is_dir() || !repo.abs_path.join(".git").exists() {
            continue;
        }
        if let Ok(entries) = query_filtered_commits(&repo.abs_path, query) {
            for e in entries {
                hits.push((
                    e.author_time_unix,
                    CrossRepoCommitHit {
                        repo_id: repo.id.clone(),
                        repo_name: repo.name.clone(),
                        repo_path: repo.abs_path.clone(),
                        oid: e.oid,
                        short_oid: e.short_oid,
                        subject: e.subject,
                        author: e.author,
                        date: e.date,
                        refs: e.refs,
                    },
                ));
            }
        }
    }
    hits.sort_by(|a, b| b.0.cmp(&a.0));
    hits.into_iter().map(|(_, h)| h).collect()
}

/// List changed files and line deltas for a single commit (`git show --numstat` + `--name-status`).
pub fn list_commit_changed_files(repo_dir: &Path, oid: &str) -> Result<Vec<CommitChangedFile>> {
    let status_raw = run_git(
        repo_dir,
        &["show", "--pretty=format:", "--name-status", oid],
    )?;
    let numstat_raw = run_git(
        repo_dir,
        &["show", "--pretty=format:", "--numstat", oid],
    )?;
    let mut stats: HashMap<String, (usize, usize)> = HashMap::new();
    for line in numstat_raw.lines() {
        let cols: Vec<&str> = line.split('\t').collect();
        if cols.len() >= 3 {
            let ins = cols[0].parse().unwrap_or(0);
            let del = cols[1].parse().unwrap_or(0);
            stats.insert(cols[2].to_string(), (ins, del));
        }
    }
    let mut out = Vec::new();
    for line in status_raw.lines() {
        let cols: Vec<&str> = line.split('\t').collect();
        if cols.len() >= 2 {
            let status = cols[0].trim().to_string();
            let path = cols.last().copied().unwrap_or("").to_string();
            if path.is_empty() {
                continue;
            }
            let (insertions, deletions) = stats.get(&path).copied().unwrap_or((0, 0));
            out.push(CommitChangedFile {
                status,
                path,
                insertions,
                deletions,
            });
        }
    }
    // Check if initial commit fallback needed
    if out.is_empty() && run_git_status_ok(repo_dir, &["cat-file", "-e", oid]) {
        // Empty commit is valid
    }
    Ok(out)
}
