//! Cross-repository AI code review engine (`gitspace-review`).
//!
//! Aggregates diffs across all sub-repository worktrees of a requirement, strips local-only
//! config noise (`local_files`), classifies files by architectural risk, tracks Reviewed
//! checkmarks with content fingerprints, and supports hunk-level staging.

pub mod audit;
pub mod classifier;
pub mod store;

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::Path;

use gitspace_workspace::git_cmd::{run_git, run_git_locked, run_git_status_ok};
use gitspace_workspace::scanner::{PraxisTaskMeta, TaskGroup, TaskRepoWorktree};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

pub use audit::{
    CommitMessageDraft, CommitReadinessReport, RepoReadinessSummary, RiskAuditReport, RiskFinding,
    RiskLevel, build_ai_review_brief, evaluate_commit_readiness,
    format_commit_message_with_template, generate_commit_message_draft,
    generate_commit_message_with_template, read_annotation_context, run_static_risk_audit,
};
pub use classifier::{
    ChangedSymbol, ReviewBucket, classify_file_risk, classify_file_risk_with_keywords,
    extract_changed_symbols,
};
pub use store::{
    AnnotationSeverity, AnnotationStatus, FileReviewStatus, FileReviews, NewAnnotation, Result,
    ReviewAnnotation, ReviewError, ReviewStore,
};

/// Diff comparison mode for cross-repo task review.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReviewScope {
    /// Uncommitted changes (staged + unstaged + untracked) relative to each worktree HEAD.
    WorkingTree,
    /// Only staged changes currently in the index (`git diff --cached`).
    StagedOnly,
    /// Net diff from `merge-base(local_template, HEAD)` to current working tree.
    NetAgainstTemplate,
}

/// One changed file in a cross-repo requirement review.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReviewFileItem {
    pub repo_id: String,
    pub repo_name: String,
    pub worktree_path: String,
    pub rel_path: String,
    pub status_code: String,
    pub staged: bool,
    pub unstaged: bool,
    pub insertions: usize,
    pub deletions: usize,
    pub bucket: ReviewBucket,
    pub risk_reasons: Vec<String>,
    pub symbols: Vec<ChangedSymbol>,
    pub diff_fingerprint: String,
    pub reviewed: bool,
    pub open_annotations: usize,
    pub unified_diff: String,
}

/// Grouped review bucket ready for UI rendering.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReviewGroup {
    pub bucket: ReviewBucket,
    pub label: String,
    pub default_collapsed: bool,
    pub files: Vec<ReviewFileItem>,
}

/// Complete aggregated review package for one cross-repo requirement task.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TaskReviewBundle {
    pub workspace_id: String,
    pub req_id: String,
    pub title: String,
    pub scope: ReviewScope,
    pub filtered_local_files: usize,
    pub total_files: usize,
    pub reviewed_files: usize,
    /// Local decisions used for status badges; do not include other scopes' fingerprints in exports.
    #[serde(skip)]
    pub file_reviews: FileReviews,
    pub total_insertions: usize,
    pub total_deletions: usize,
    pub groups: Vec<ReviewGroup>,
    #[serde(default)]
    pub praxis: Option<PraxisTaskMeta>,
    /// Changed `(repo_id, rel_path)` pairs matching a worktree's Praxis `forbidden_paths`.
    #[serde(default)]
    pub forbidden_hits: Vec<(String, String)>,
}

/// Aggregate and classify all changes across all repositories of a `TaskGroup`.
pub fn aggregate_task_review(
    workspace_id: &str,
    task: &TaskGroup,
    scope: ReviewScope,
    exclude_local_files: bool,
    store: Option<&ReviewStore>,
) -> Result<TaskReviewBundle> {
    aggregate_task_review_with_keywords(workspace_id, task, scope, exclude_local_files, &[], store)
}

/// Aggregate and classify all changes across a `TaskGroup` honoring custom risk keywords.
pub fn aggregate_task_review_with_keywords(
    workspace_id: &str,
    task: &TaskGroup,
    scope: ReviewScope,
    exclude_local_files: bool,
    extra_risk_keywords: &[String],
    store: Option<&ReviewStore>,
) -> Result<TaskReviewBundle> {
    let file_reviews = store.map(|s| s.load_file_reviews(workspace_id, &task.req_id))
        .transpose()?.unwrap_or_default();
    let mut ann_counts: HashMap<(String, String), usize> = HashMap::new();
    if let Some(s) = store {
        for ann in s.list_annotations(workspace_id, &task.req_id, Some(AnnotationStatus::Open))? {
            *ann_counts.entry((ann.repo_id, ann.file_path)).or_insert(0) += 1;
        }
    }

    let mut grouped: BTreeMap<ReviewBucket, Vec<ReviewFileItem>> = BTreeMap::new();
    let mut forbidden_hits: Vec<(String, String)> = Vec::new();
    let mut filtered_local_files = 0usize;
    let mut total_files = 0usize;
    let mut reviewed_files = 0usize;
    let mut total_insertions = 0usize;
    let mut total_deletions = 0usize;

    for repo in &task.repos {
        let local_set: HashSet<&str> = repo.local_files.iter().map(String::as_str).collect();
        let status_flags = collect_porcelain_flags(&repo.worktree_path);
        let mut items = collect_repo_changes(repo, scope)?;
        if scope == ReviewScope::WorkingTree {
            include_cancelled_deltas(&repo.worktree_path, &status_flags, &mut items)?;
        }

        for (rel_path, status_code, diff_text, ins, del) in items {
            if exclude_local_files && local_set.contains(rel_path.as_str()) {
                filtered_local_files += 1;
                continue;
            }
            if repo.forbidden_paths.iter().any(|fp| {
                let fp = fp.trim().trim_end_matches('/');
                !fp.is_empty() && (rel_path == fp || rel_path.starts_with(&format!("{fp}/")))
            }) {
                forbidden_hits.push((repo.repo_id.clone(), rel_path.clone()));
            }

            let (bucket, risk_reasons) =
                classify_file_risk_with_keywords(&rel_path, &diff_text, extra_risk_keywords);
            let (staged, unstaged) = status_flags
                .get(&rel_path)
                .copied()
                .unwrap_or((scope == ReviewScope::StagedOnly, scope == ReviewScope::WorkingTree));
            let symbols = extract_changed_symbols(&diff_text);
            let fp = if scope != ReviewScope::StagedOnly && matches!(status_code.as_str(), "?" | "A") {
                // Synthetic previews omit Git's index header and truncate large files. Hash the
                // actual new file so staging it cannot invalidate a decision or hide later edits.
                new_file_fingerprint(&repo.worktree_path.join(&rel_path))
                    .unwrap_or_else(|| fingerprint_diff(&diff_text))
            } else {
                fingerprint_diff(&diff_text)
            };
            let key = (repo.repo_id.clone(), rel_path.clone());
            let is_reviewed = file_reviews.status(&key, &fp).is_complete();
            let open_annotations = *ann_counts.get(&key).unwrap_or(&0);

            total_files += 1;
            if is_reviewed {
                reviewed_files += 1;
            }
            total_insertions += ins;
            total_deletions += del;

            grouped.entry(bucket).or_default().push(ReviewFileItem {
                repo_id: repo.repo_id.clone(),
                repo_name: repo.repo_name.clone(),
                worktree_path: repo.worktree_path.to_string_lossy().into_owned(),
                rel_path,
                status_code,
                staged,
                unstaged,
                insertions: ins,
                deletions: del,
                bucket,
                risk_reasons,
                symbols,
                diff_fingerprint: fp,
                reviewed: is_reviewed,
                open_annotations,
                unified_diff: diff_text,
            });
        }
    }

    let groups = grouped
        .into_iter()
        .map(|(bucket, files)| ReviewGroup {
            bucket,
            label: bucket.label_zh().to_string(),
            default_collapsed: bucket.default_collapsed(),
            files,
        })
        .collect();

    Ok(TaskReviewBundle {
        workspace_id: workspace_id.to_string(),
        req_id: task.req_id.clone(),
        title: task.title.clone(),
        scope,
        filtered_local_files,
        total_files,
        reviewed_files,
        file_reviews,
        total_insertions,
        total_deletions,
        groups,
        praxis: task.praxis.clone(),
        forbidden_hits,
    })
}

fn collect_repo_changes(
    repo: &TaskRepoWorktree,
    scope: ReviewScope,
) -> Result<Vec<(String, String, String, usize, usize)>> {
    if !repo.worktree_path.is_dir() {
        return Ok(Vec::new());
    }

    if scope == ReviewScope::StagedOnly {
        let mut results = Vec::new();
        let full_diff = run_git(&repo.worktree_path, &["diff", "--cached", "--unified=3"]).unwrap_or_default();
        let diff_map = split_unified_diff_by_file(&full_diff);
        if let Ok(name_status) = run_git(&repo.worktree_path, &["diff", "--cached", "--name-status"]) {
            for line in name_status.lines() {
                let mut cols = line.split('\t');
                let status = cols.next().unwrap_or("").trim();
                let path = cols.next_back().unwrap_or("");
                if path.is_empty() {
                    continue;
                }
                let diff = diff_map.get(path).cloned().unwrap_or_default();
                let (ins, del) = count_diff_lines(&diff);
                results.push((path.to_string(), status.to_string(), diff, ins, del));
            }
        }
        return Ok(results);
    }

    let base_ref = match scope {
        ReviewScope::WorkingTree | ReviewScope::StagedOnly => "HEAD".to_string(),
        ReviewScope::NetAgainstTemplate => {
            if let Some(ref base_rev) = repo.base_revision {
                if !base_rev.trim().is_empty()
                    && run_git_status_ok(&repo.worktree_path, &["rev-parse", "--verify", "--quiet", base_rev])
                {
                    base_rev.trim().to_string()
                } else {
                    resolve_template_merge_base(repo)
                }
            } else {
                resolve_template_merge_base(repo)
            }
        }
    };

    let mut results = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();

    // 1. Tracked changes vs base_ref: ONE single batch `git diff` per repo split in memory (~50x faster!).
    let full_diff = run_git(&repo.worktree_path, &["diff", "--unified=3", &base_ref]).unwrap_or_default();
    let diff_map = split_unified_diff_by_file(&full_diff);
    if let Ok(name_status) = run_git(&repo.worktree_path, &["diff", "--name-status", &base_ref]) {
        for line in name_status.lines() {
            let mut cols = line.split('\t');
            let status = cols.next().unwrap_or("").trim();
            let path = cols.next_back().unwrap_or("");
            if path.is_empty() || !seen.insert(path.to_string()) {
                continue;
            }
            let diff = diff_map.get(path).cloned().unwrap_or_default();
            let (ins, del) = count_diff_lines(&diff);
            results.push((path.to_string(), status.to_string(), diff, ins, del));
        }
    }

    // 2. Untracked new files.
    if let Ok(untracked) = run_git(
        &repo.worktree_path,
        &["ls-files", "--others", "--exclude-standard", "-z"],
    ) {
        for rel in untracked.split('\0').filter(|s| !s.is_empty()) {
            if !seen.insert(rel.to_string()) {
                continue;
            }
            let abs = repo.worktree_path.join(rel);
            let synthetic_diff = build_untracked_diff(rel, &abs);
            let (ins, del) = count_diff_lines(&synthetic_diff);
            results.push((rel.to_string(), "?".to_string(), synthetic_diff, ins, del));
        }
    }

    Ok(results)
}

/// A staged edit can be undone in the worktree, making diff HEAD empty even
/// though both panes must show the file. Read the index once only in that case.
fn include_cancelled_deltas(
    worktree: &Path,
    flags: &HashMap<String, (bool, bool)>,
    items: &mut Vec<(String, String, String, usize, usize)>,
) -> Result<()> {
    let mut missing: std::collections::BTreeSet<&str> = flags.iter()
        .filter_map(|(name, &(index, work))| (index && work).then_some(name.as_str()))
        .collect();
    if missing.is_empty() {
        return Ok(());
    }
    for (path, ..) in items.iter() {
        missing.remove(path.as_str());
    }
    if !missing.is_empty() {
        let staged = run_git(worktree, &["diff", "--cached", "--unified=3"])?;
        let mut patches = split_unified_diff_by_file(&staged);
        for path in missing {
            if let Some(diff) = patches.remove(path) {
                let (ins, del) = count_diff_lines(&diff);
                items.push((path.to_owned(), "M".into(), diff, ins, del));
            }
        }
    }
    Ok(())
}

fn resolve_template_merge_base(repo: &TaskRepoWorktree) -> String {
    let candidate = repo
        .local_template_branch
        .as_deref()
        .or(repo.upstream_template_branch.as_deref());
    if let Some(tpl) = candidate {
        if run_git_status_ok(&repo.worktree_path, &["rev-parse", "--verify", "--quiet", tpl]) {
            return run_git(&repo.worktree_path, &["merge-base", tpl, "HEAD"])
                .map(|s| s.trim().to_string())
                .unwrap_or_else(|_| "HEAD".to_string());
        }
    }
    "HEAD".to_string()
}

/// Split a multi-file `git diff --unified=3` output into a `rel_path -> file_diff` map in O(N).
fn split_unified_diff_by_file(full_diff: &str) -> HashMap<String, String> {
    let mut map = HashMap::new();
    let mut cur_path: Option<String> = None;
    let mut cur_buf = String::new();

    for line in full_diff.split_inclusive('\n') {
        if let Some(rest) = line.strip_prefix("diff --git ") {
            if let Some(prev) = cur_path.take() {
                map.insert(prev, std::mem::take(&mut cur_buf));
            }
            // Extract `b/<path>` from `diff --git a/<old> b/<new>`.
            let trimmed = rest.trim_end_matches(&['\r', '\n'][..]);
            let b_path = trimmed
                .rsplit_once(" b/")
                .map(|(_, right)| right.trim_matches('"').to_string())
                .unwrap_or_default();
            cur_path = (!b_path.is_empty()).then_some(b_path);
            cur_buf.push_str(line);
        } else if cur_path.is_some() {
            cur_buf.push_str(line);
        }
    }
    if let Some(prev) = cur_path {
        map.insert(prev, cur_buf);
    }
    map
}

/// NUL-delimited porcelain preserves literal paths (including spaces and ` -> `).
fn collect_porcelain_flags(worktree_path: &Path) -> HashMap<String, (bool, bool)> {
    let mut map = HashMap::new();
    let Ok(out) = run_git(worktree_path, &["status", "--porcelain", "-z"]) else {
        return map;
    };
    let mut fields = out.split('\0');
    while let Some(line) = fields.next() {
        if line.len() < 4 {
            continue;
        }
        let bytes = line.as_bytes();
        let x = bytes[0];
        let y = bytes[1];
        let rel = &line[3..];
        if matches!(x, b'R' | b'C') || matches!(y, b'R' | b'C') {
            // With -z the destination comes first, followed by the old path.
            fields.next();
        }
        let staged = x != b' ' && x != b'?';
        let unstaged = y != b' ' || x == b'?';
        map.insert(rel.to_string(), (staged, unstaged));
    }
    map
}

fn build_untracked_diff(rel_path: &str, abs_path: &Path) -> String {
    let Ok(bytes) = std::fs::read(abs_path) else {
        return String::new();
    };
    // Skip binary blobs cleanly.
    if bytes.iter().take(4096).any(|&b| b == 0) {
        return format!("diff --git a/{rel_path} b/{rel_path}
new file
Binary file ({} bytes)
", bytes.len());
    }
    let text = String::from_utf8_lossy(&bytes);
    let lines: Vec<&str> = text.lines().collect();
    let mut out = format!(
        "diff --git a/{rel_path} b/{rel_path}
new file mode 100644
--- /dev/null
+++ b/{rel_path}
@@ -0,0 +1,{} @@
",
        lines.len()
    );
    for line in lines.iter().take(2000) {
        out.push('+');
        out.push_str(line);
        out.push('\n');
    }
    if lines.len() > 2000 {
        out.push_str(&format!("+... ({} more lines truncated in preview)
", lines.len() - 2000));
    }
    out
}

fn count_diff_lines(diff: &str) -> (usize, usize) {
    let mut ins = 0usize;
    let mut del = 0usize;
    for line in diff.lines() {
        if line.starts_with('+') && !line.starts_with("+++") {
            ins += 1;
        } else if line.starts_with('-') && !line.starts_with("---") {
            del += 1;
        }
    }
    (ins, del)
}

/// Hash new files without following a symlink outside the worktree.
fn new_file_fingerprint(path: &Path) -> Option<String> {
    let meta = path.symlink_metadata().ok()?;
    let mut hash = Sha256::new();
    if meta.is_symlink() {
        hash.update(b"symlink");
        hash.update(std::fs::read_link(path).ok()?.as_os_str().as_encoded_bytes());
    } else if meta.is_file() {
        hash.update(b"file");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            hash.update((meta.permissions().mode() & 0o100).to_le_bytes());
        }
        use std::io::Read;
        let mut file = std::fs::File::open(path).ok()?;
        let mut buf = [0u8; 8192];
        loop {
            let n = file.read(&mut buf).ok()?;
            if n == 0 {
                break;
            }
            hash.update(&buf[..n]);
        }
    } else {
        return None;
    }
    Some(format!("{:x}", hash.finalize()))
}

fn fingerprint_diff(diff: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(diff.as_bytes());
    format!("{:x}", hasher.finalize())
}

/// Stage just this literal path, then verify the index rather than trusting a no-op `git add`.
pub fn stage_review_file(file: &ReviewFileItem) -> Result<()> {
    let wt = Path::new(&file.worktree_path);
    let path = file.rel_path.as_str();
    run_git_locked(wt, &["--literal-pathspecs", "add", "--", path], &[], None)?;
    let out = run_git(wt, &["--literal-pathspecs", "status", "--porcelain=v1", "-z", "--", path])?;
    // An ignored path, clean worktree or concurrent edit must not be reported as fully staged.
    let entry = out.split('\0').next().unwrap_or_default();
    if !matches!(entry.as_bytes(), [b'M' | b'A' | b'D' | b'R' | b'C' | b'T', b' ', b' ', ..])
        || entry.get(3..) != Some(path)
    {
        return Err(ReviewError::NotFound(format!("未确认文件已完整暂存：{path}")));
    }
    Ok(())
}

/// Save only after any required Git operation succeeds. Return whether this call staged a file.
pub fn apply_file_review(
    store: &ReviewStore,
    workspace_id: &str,
    req_id: &str,
    file: &ReviewFileItem,
    status: FileReviewStatus,
    auto_stage: bool,
) -> std::result::Result<bool, String> {
    let stage = auto_stage && status == FileReviewStatus::Reviewed && file.unstaged;
    if stage {
        stage_review_file(file).map_err(|e| format!("暂存失败：{e}"))?;
    }
    store.set_file_status(workspace_id, req_id, &file.repo_id, &file.rel_path,
        &file.diff_fingerprint, status).map_err(|e| {
        let prefix = if stage { "已暂存，但" } else { "" };
        format!("{prefix}保存审阅状态失败：{e}")
    })?;
    Ok(stage)
}

/// Stage a selected unified diff patch (hunk or line selection) into the index.
pub fn stage_patch(worktree_path: &Path, unified_patch: &str) -> Result<()> {
    run_git_locked(
        worktree_path,
        &["apply", "--cached", "--unidiff-zero", "--whitespace=nowarn", "-"],
        &[],
        Some(unified_patch.as_bytes()),
    )?;
    Ok(())
}

/// Unstage a selected unified diff patch from the index.
pub fn unstage_patch(worktree_path: &Path, unified_patch: &str) -> Result<()> {
    run_git_locked(
        worktree_path,
        &["apply", "--cached", "--reverse", "--unidiff-zero", "--whitespace=nowarn", "-"],
        &[],
        Some(unified_patch.as_bytes()),
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Migrate original rows without marking new pending decisions as completed.
    #[test]
    fn review_status_migrates_and_expires_on_content_change() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("review.db");
        rusqlite::Connection::open(&path).unwrap().execute_batch(
            "CREATE TABLE reviewed_files (
                workspace_id TEXT, req_id TEXT, repo_id TEXT, file_path TEXT,
                diff_fingerprint TEXT, reviewed_at TEXT,
                PRIMARY KEY (workspace_id, req_id, repo_id, file_path)
            ); INSERT INTO reviewed_files VALUES ('w', 'r', 'ui', 'a', 'fp', 'then');",
        ).unwrap();
        let store = ReviewStore::open(&path).unwrap();
        let key = ("ui".into(), "a".into());
        let read = || store.load_file_reviews("w", "r").unwrap();
        assert_eq!(read().status(&key, "fp"), FileReviewStatus::Reviewed);
        for (status, complete) in [
            (FileReviewStatus::Pending, false),
            (FileReviewStatus::Skipped, true),
            (FileReviewStatus::Reviewed, true),
            (FileReviewStatus::Unreviewed, false),
        ] {
            store.set_file_status("w", "r", "ui", "a", "fp", status).unwrap();
            assert_eq!(read().status(&key, "fp"), status);
            assert_eq!(read().status(&key, "changed"), FileReviewStatus::Unreviewed);
            assert_eq!(store.load_reviewed_map("w", "r").unwrap().contains_key(&key), complete);
        }
        assert!(ReviewStore::open(&path).unwrap().load_reviewed_map("w", "r").unwrap().is_empty());
    }

    /// A blocked index must not turn a pending file green; retry stages only the literal path.
    #[test]
    fn review_staging_verifies_index_before_saving() {
        let dir = tempfile::tempdir().unwrap();
        let wt = dir.path();
        run_git(wt, &["init", "-q"]).unwrap();
        let path = "view[1].vue";
        let abs = wt.join(path);
        std::fs::write(&abs, "<template/>\n").unwrap();
        std::fs::write(wt.join("view1.vue"), "other\n").unwrap();
        let store = ReviewStore::open_in_memory().unwrap();
        let file = ReviewFileItem {
            repo_id: "ui".into(), repo_name: "ui".into(),
            worktree_path: wt.to_string_lossy().into_owned(), rel_path: path.into(),
            status_code: "?".into(), staged: false, unstaged: true,
            insertions: 1, deletions: 0, bucket: ReviewBucket::Tests,
            risk_reasons: vec![], symbols: vec![], diff_fingerprint: new_file_fingerprint(&abs).unwrap(),
            reviewed: false, open_annotations: 0, unified_diff: String::new(),
        };
        let apply = |status| apply_file_review(&store, "w", "r", &file, status, true);
        let key = (file.repo_id.clone(), file.rel_path.clone());
        let status = || store.load_file_reviews("w", "r").unwrap().status(&key, &file.diff_fingerprint);
        assert!(!apply(FileReviewStatus::Skipped).unwrap());
        assert!(!apply(FileReviewStatus::Pending).unwrap());
        assert!(run_git(wt, &["ls-files"]).unwrap().is_empty());
        let lock = wt.join(".git/index.lock");
        std::fs::write(&lock, "").unwrap();
        assert!(apply(FileReviewStatus::Reviewed).unwrap_err().contains("暂存失败"));
        assert_eq!(status(), FileReviewStatus::Pending);
        // Only the fixture owner releases its own lock; a retry must not delete it.
        assert!(lock.exists());
        let release = std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(75));
            std::fs::remove_file(lock).unwrap();
        });
        assert!(apply(FileReviewStatus::Reviewed).unwrap());
        release.join().unwrap();
        assert_eq!(status(), FileReviewStatus::Reviewed);
        assert_eq!(run_git(wt, &["ls-files", "-z"]).unwrap(), format!("{path}\0"));
        assert_eq!(new_file_fingerprint(&abs).unwrap(), file.diff_fingerprint);
        std::fs::write(&abs, "changed\n").unwrap();
        assert_ne!(new_file_fingerprint(&abs).unwrap(), file.diff_fingerprint);
    }

    /// A successful exit code from `git add` on a clean tracked file is not a staged diff.
    #[test]
    fn review_staging_rejects_clean_noop() {
        let dir = tempfile::tempdir().unwrap();
        let wt = dir.path();
        run_git(wt, &["init", "-q"]).unwrap();
        std::fs::write(wt.join("a"), "unchanged\n").unwrap();
        run_git(wt, &["add", "--", "a"]).unwrap();
        run_git(wt, &["-c", "user.name=test", "-c", "user.email=test@example.com",
            "-c", "commit.gpgsign=false", "commit", "-qm", "base"]).unwrap();
        let file = ReviewFileItem {
            repo_id: "ui".into(), repo_name: "ui".into(),
            worktree_path: wt.to_string_lossy().into_owned(), rel_path: "a".into(),
            status_code: "M".into(), staged: false, unstaged: true,
            insertions: 1, deletions: 0, bucket: ReviewBucket::Tests,
            risk_reasons: vec![], symbols: vec![], diff_fingerprint: "stale".into(),
            reviewed: false, open_annotations: 0, unified_diff: String::new(),
        };
        let store = ReviewStore::open_in_memory().unwrap();
        assert!(apply_file_review(&store, "w", "r", &file, FileReviewStatus::Reviewed, true).is_err());
        assert!(store.load_reviewed_map("w", "r").unwrap().is_empty());
    }

    /// Inverse changes disappear from the net diff but must stay visible in both panes.
    #[test]
    fn partial_stage_with_zero_net_diff_is_visible_once() {
        let dir = tempfile::tempdir().unwrap();
        let wt = dir.path();
        run_git(wt, &["init", "-q"]).unwrap();
        let file = wt.join("a b");
        std::fs::write(&file, "base\n").unwrap();
        run_git(wt, &["add", "--", "a b"]).unwrap();
        run_git(wt, &["-c", "user.name=test", "-c", "user.email=test@example.com",
            "-c", "commit.gpgsign=false", "commit", "-qm", "base"]).unwrap();
        std::fs::write(&file, "index\n").unwrap();
        run_git(wt, &["add", "--", "a b"]).unwrap();
        std::fs::write(&file, "base\n").unwrap();
        assert!(run_git(wt, &["diff", "HEAD"]).unwrap().is_empty());
        let flags = collect_porcelain_flags(wt);
        assert_eq!(flags["a b"], (true, true));
        let mut items = Vec::new();
        include_cancelled_deltas(wt, &flags, &mut items).unwrap();
        include_cancelled_deltas(wt, &flags, &mut items).unwrap();
        assert_eq!(items.len(), 1);
        assert!(items[0].2.contains("+index"));
    }

    #[test]
    fn classifies_flyway_locks_contracts_and_tests_accurately() {
        let (b1, _) = classify_file_risk("db/migration/V20261212__add_col.sql", "+ALTER TABLE mes_order ADD COLUMN x INT;");
        assert_eq!(b1, ReviewBucket::CriticalSchema);

        let (b2, reasons) = classify_file_risk("MesOrderServiceImpl.java", "+@Transactional(rollbackFor = Exception.class)
+SELECT * FROM t FOR UPDATE");
        assert_eq!(b2, ReviewBucket::HighConcurrency);
        assert!(reasons.len() >= 2);

        let (b3, _) = classify_file_risk("src/test/java/MesOrderServiceTest.java", "+void testOrder() {}");
        assert_eq!(b3, ReviewBucket::Tests);
        assert!(b3.default_collapsed());
    }

    #[test]
    fn persists_reviewed_progress_and_exports_ai_feedback_markdown() {
        let store = ReviewStore::open_in_memory().unwrap();
        store.set_file_reviewed("aotu", "REQ-1", "backend", "A.java", "fp1", true).unwrap();
        let map = store.load_reviewed_map("aotu", "REQ-1").unwrap();
        assert_eq!(map.get(&("backend".to_string(), "A.java".to_string())).map(String::as_str), Some("fp1"));

        let ann = store.add_annotation(NewAnnotation {
            workspace_id: "aotu".to_string(),
            req_id: "REQ-1".to_string(),
            repo_id: "backend".to_string(),
            file_path: "MesService.java".to_string(),
            line_start: 42,
            line_end: 48,
            side: "new".to_string(),
            severity: AnnotationSeverity::Blocker,
            body: "这里缺乐观锁校验，并发审核会重复扣减".to_string(),
            code_snippet: "updateById(entity);".to_string(),
        }).unwrap();

        let md = store.export_ai_feedback_markdown("aotu", "REQ-1").unwrap();
        assert!(md.contains("BLOCKER"));
        assert!(md.contains(&ann.id));
        assert!(md.contains("乐观锁校验"));

        store.mark_addressed(&ann.id, "已补 version 乐观锁", Some(2)).unwrap();
        let open = store.list_annotations("aotu", "REQ-1", Some(AnnotationStatus::Open)).unwrap();
        assert!(open.is_empty());
    }

    #[test]
    fn static_risk_audit_catches_destructive_sql_tx_and_debug_leftovers() {
        let bundle = TaskReviewBundle {
            workspace_id: "haomei".to_string(),
            req_id: "REQ-9".to_string(),
            title: "demo".to_string(),
            scope: ReviewScope::WorkingTree,
            filtered_local_files: 0,
            total_files: 2,
            reviewed_files: 0,
            file_reviews: FileReviews::default(),
            total_insertions: 10,
            total_deletions: 0,
            groups: vec![ReviewGroup {
                bucket: ReviewBucket::CriticalSchema,
                label: ReviewBucket::CriticalSchema.label_zh().to_string(),
                default_collapsed: false,
                files: vec![
                    ReviewFileItem {
                        repo_id: "backend".to_string(),
                        repo_name: "后端".to_string(),
                        worktree_path: ".".to_string(),
                        rel_path: "db/migration/V2__drop.sql".to_string(),
                        status_code: "A".to_string(),
                        staged: false,
                        unstaged: true,
                        insertions: 2,
                        deletions: 0,
                        bucket: ReviewBucket::CriticalSchema,
                        risk_reasons: vec![],
                        symbols: vec![],
                        diff_fingerprint: "a".to_string(),
                        reviewed: false,
                        open_annotations: 0,
                        unified_diff: "@@ -0,0 +1,2 @@
+DROP TABLE legacy_tmp;
".to_string(),
                    },
                    ReviewFileItem {
                        repo_id: "backend".to_string(),
                        repo_name: "后端".to_string(),
                        worktree_path: ".".to_string(),
                        rel_path: "OrderService.java".to_string(),
                        status_code: "M".to_string(),
                        staged: false,
                        unstaged: true,
                        insertions: 5,
                        deletions: 0,
                        bucket: ReviewBucket::HighConcurrency,
                        risk_reasons: vec![],
                        symbols: vec![],
                        diff_fingerprint: "b".to_string(),
                        reviewed: false,
                        open_annotations: 0,
                        unified_diff: "@@ -1,1 +1,3 @@
+@Transactional
+System.out.println(123);
+// TODO 补全库存回滚
".to_string(),
                    },
                ],
            }],
            praxis: Some(PraxisTaskMeta {
                requirement_id: "REQ-9".to_string(),
                status: "verifying".to_string(),
                status_label_zh: "验收中".to_string(),
                domains: vec!["mes".to_string()],
                original_request: "修复工序报工超时与级联锁问题".to_string(),
                manual_acceptance_status: Some("awaiting_manual_acceptance".to_string()),
                acceptance_label_zh: Some("待人工验收".to_string()),
                plan_steps: vec!["拆分事务边界".to_string()],
                active_constraints: vec!["不得修改生产配置".to_string()],
                artifact_count: 1,
                bound_via_praxis: true,
            }),
            forbidden_hits: vec![("backend".to_string(), "deploy/prod.yml".to_string())],
        };
        let report = run_static_risk_audit(&bundle);
        assert_eq!(report.critical_count, 2); // DROP TABLE + forbidden_path
        assert!(report.warning_count >= 3); // @Transactional + println + TODO
        let brief = build_ai_review_brief(&bundle, &[], &report, Some("Turn 1"));
        assert!(brief.contains("DROP TABLE"));
        assert!(brief.contains("Praxis 需求上下文与约束"));
        assert!(brief.contains("不得修改生产配置"));
        assert!(brief.contains("turn_complete_rework"));

        let draft = generate_commit_message_draft(&bundle, Some("backend"));
        assert!(draft.subject.starts_with("fix(mes):"), "got: {}", draft.subject);
        let readiness = evaluate_commit_readiness(&bundle, &[], &report);
        assert!(!readiness.ready_to_commit);
        assert!(readiness.blockers.len() >= 2);

        // Template-formatted multiline commit message generation.
        let multi = generate_commit_message_with_template(
            &bundle,
            Some("backend"),
            "{type}({scope}): {title} [{req_id}]\n\n关联需求：{req_id}\n涉及仓库：{repo}\n主要变更：\n{files_summary}",
            None,
        );
        assert!(multi.subject.starts_with("fix(mes):"));
        assert!(multi.full_message.contains("关联需求：REQ-9"));
        assert!(multi.full_message.contains("OrderService.java"));
        let feat_override = generate_commit_message_with_template(
            &bundle,
            Some("backend"),
            "{type}({scope}): {title}",
            Some("feat"),
        );
        assert!(feat_override.subject.starts_with("feat(mes):"));
        assert!(!feat_override.subject.contains("REQ-9"));
    }
}
