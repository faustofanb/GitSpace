//! Per-turn AI modification shadow snapshot engine (`gitspace-turns`).
//!
//! Captures immutable Git tree/commit snapshots using an isolated temporary index
//! (`GIT_INDEX_FILE`) and pins them under `refs/gitspace/turns/...` without ever
//! mutating `HEAD`, the real staging index, or `git status`.

use std::path::{Path, PathBuf};

use chrono::Utc;
use gitspace_workspace::git_cmd::{run_git, run_git_locked, run_git_with_env};
use rusqlite::{Connection, params};
use serde::{Deserialize, Serialize};
use tempfile::TempDir;
use thiserror::Error;
use uuid::Uuid;

/// Errors produced by the shadow turn snapshot store.
#[derive(Debug, Error)]
pub enum TurnError {
    #[error("sqlite error: {0}")]
    Sqlite(#[from] rusqlite::Error),
    #[error("workspace git error: {0}")]
    Workspace(#[from] gitspace_workspace::WorkspaceError),
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
    #[error("not found: {0}")]
    NotFound(String),
}

pub type Result<T> = std::result::Result<T, TurnError>;

/// Trigger source of a recorded AI turn.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TurnSource {
    Mcp,
    Auto,
    Manual,
    PreRollback,
}

impl TurnSource {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Mcp => "mcp",
            Self::Auto => "auto",
            Self::Manual => "manual",
            Self::PreRollback => "pre_rollback",
        }
    }

    pub fn parse(s: &str) -> Self {
        match s {
            "mcp" => Self::Mcp,
            "auto" => Self::Auto,
            "pre_rollback" => Self::PreRollback,
            _ => Self::Manual,
        }
    }
}

/// Input target for snapshotting one repository worktree in a turn.
#[derive(Debug, Clone)]
pub struct TurnRepoInput {
    pub repo_id: String,
    pub worktree_path: PathBuf,
    pub branch: Option<String>,
}

/// Recorded per-repo snapshot belonging to a turn.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TurnRepoRecord {
    pub repo_id: String,
    pub worktree_path: PathBuf,
    pub branch: Option<String>,
    pub head_oid: String,
    pub snapshot_commit_oid: String,
    pub tree_oid: String,
    pub files_changed: usize,
    pub insertions: usize,
    pub deletions: usize,
}

/// One recorded cross-repo AI modification turn.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TurnRecord {
    pub id: String,
    pub workspace_id: String,
    pub req_id: String,
    pub turn_number: i64,
    pub source: TurnSource,
    pub agent_name: Option<String>,
    pub summary: String,
    pub resolved_annotation_ids: Vec<String>,
    pub created_at: String,
    pub repos: Vec<TurnRepoRecord>,
}

/// Incremental diff between two turn snapshots (or base/working tree).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TurnDiffOutput {
    pub repo_id: String,
    pub from_label: String,
    pub to_label: String,
    pub files_changed: usize,
    pub insertions: usize,
    pub deletions: usize,
    pub file_stats: Vec<TurnFileStat>,
    pub unified_diff: String,
}

/// Per-file numstat entry inside a turn diff.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TurnFileStat {
    pub path: String,
    pub insertions: usize,
    pub deletions: usize,
    pub binary: bool,
}

/// SQLite-backed store managing per-turn AI shadow checkpoints.
pub struct TurnStore {
    conn: Connection,
}

impl TurnStore {
    /// Open or create the turn ledger at `db_path`.
    pub fn open(db_path: impl AsRef<Path>) -> Result<Self> {
        if let Some(parent) = db_path.as_ref().parent() {
            std::fs::create_dir_all(parent)?;
        }
        let conn = Connection::open(db_path)?;
        conn.pragma_update(None, "journal_mode", "WAL")?;
        conn.pragma_update(None, "foreign_keys", "ON")?;
        let store = Self { conn };
        store.init_schema()?;
        Ok(store)
    }

    /// Open an in-memory SQLite turn ledger (for unit tests).
    pub fn open_in_memory() -> Result<Self> {
        let conn = Connection::open_in_memory()?;
        conn.pragma_update(None, "foreign_keys", "ON")?;
        let store = Self { conn };
        store.init_schema()?;
        Ok(store)
    }

    fn init_schema(&self) -> Result<()> {
        self.conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS turns (
                id TEXT PRIMARY KEY,
                workspace_id TEXT NOT NULL,
                req_id TEXT NOT NULL,
                turn_number INTEGER NOT NULL,
                source TEXT NOT NULL,
                agent_name TEXT,
                summary TEXT NOT NULL,
                resolved_annotations_json TEXT NOT NULL DEFAULT '[]',
                created_at TEXT NOT NULL
            );
            CREATE INDEX IF NOT EXISTS idx_turns_ws_req ON turns(workspace_id, req_id, turn_number);
            CREATE TABLE IF NOT EXISTS turn_repos (
                turn_id TEXT NOT NULL REFERENCES turns(id) ON DELETE CASCADE,
                repo_id TEXT NOT NULL,
                worktree_path TEXT NOT NULL,
                branch TEXT,
                head_oid TEXT NOT NULL,
                snapshot_commit_oid TEXT NOT NULL,
                tree_oid TEXT NOT NULL,
                files_changed INTEGER NOT NULL DEFAULT 0,
                insertions INTEGER NOT NULL DEFAULT 0,
                deletions INTEGER NOT NULL DEFAULT 0,
                PRIMARY KEY (turn_id, repo_id)
            );",
        )?;
        Ok(())
    }

    /// Capture a zero-pollution shadow snapshot across `repos` for `(workspace_id, req_id)`.
    ///
    /// When `skip_if_unchanged` is true and every repo tree OID matches the latest recorded turn,
    /// returns the existing latest turn without creating a duplicate row.
    #[allow(clippy::too_many_arguments)]
    pub fn checkpoint_turn(
        &self,
        workspace_id: &str,
        req_id: &str,
        source: TurnSource,
        agent_name: Option<&str>,
        summary: &str,
        resolved_annotation_ids: &[String],
        repos: &[TurnRepoInput],
        skip_if_unchanged: bool,
    ) -> Result<TurnRecord> {
        let latest = self.latest_turn(workspace_id, req_id)?;
        let next_num = latest.as_ref().map(|t| t.turn_number + 1).unwrap_or(1);
        let turn_id = Uuid::new_v4().to_string();
        let created_at = Utc::now().to_rfc3339();

        let mut captured = Vec::with_capacity(repos.len());
        let mut all_unchanged = latest.is_some() && !repos.is_empty();

        for input in repos {
            let prev_repo = latest
                .as_ref()
                .and_then(|t| t.repos.iter().find(|r| r.repo_id == input.repo_id));
            let prev_commit = prev_repo.map(|r| r.snapshot_commit_oid.as_str());

            let (head_oid, tree_oid, snapshot_commit_oid) = capture_shadow_snapshot(
                &input.worktree_path,
                req_id,
                next_num,
                prev_commit,
                summary,
            )?;

            if prev_repo.map(|r| r.tree_oid.as_str()) != Some(tree_oid.as_str()) {
                all_unchanged = false;
            }

            // Measure delta against previous turn (or HEAD for Turn 1).
            let compare_base = prev_commit.unwrap_or(&head_oid);
            let (files_changed, insertions, deletions, _) =
                compute_numstat(&input.worktree_path, compare_base, &snapshot_commit_oid)?;

            captured.push(TurnRepoRecord {
                repo_id: input.repo_id.clone(),
                worktree_path: input.worktree_path.clone(),
                branch: input.branch.clone(),
                head_oid,
                snapshot_commit_oid,
                tree_oid,
                files_changed,
                insertions,
                deletions,
            });
        }

        if skip_if_unchanged && all_unchanged {
            if let Some(prev) = latest {
                return Ok(prev);
            }
        }

        let resolved_json = serde_json::to_string(resolved_annotation_ids).unwrap_or_else(|_| "[]".to_string());
        self.conn.execute(
            "INSERT INTO turns (id, workspace_id, req_id, turn_number, source, agent_name, summary, resolved_annotations_json, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
            params![
                &turn_id,
                workspace_id,
                req_id,
                next_num,
                source.as_str(),
                agent_name,
                summary,
                &resolved_json,
                &created_at,
            ],
        )?;

        for rec in &captured {
            self.conn.execute(
                "INSERT INTO turn_repos (turn_id, repo_id, worktree_path, branch, head_oid, snapshot_commit_oid, tree_oid, files_changed, insertions, deletions)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
                params![
                    &turn_id,
                    &rec.repo_id,
                    rec.worktree_path.to_string_lossy().as_ref(),
                    rec.branch.as_deref(),
                    &rec.head_oid,
                    &rec.snapshot_commit_oid,
                    &rec.tree_oid,
                    rec.files_changed as i64,
                    rec.insertions as i64,
                    rec.deletions as i64,
                ],
            )?;
        }

        Ok(TurnRecord {
            id: turn_id,
            workspace_id: workspace_id.to_string(),
            req_id: req_id.to_string(),
            turn_number: next_num,
            source,
            agent_name: agent_name.map(str::to_string),
            summary: summary.to_string(),
            resolved_annotation_ids: resolved_annotation_ids.to_vec(),
            created_at,
            repos: captured,
        })
    }

    /// List all recorded turns for a `(workspace_id, req_id)` in ascending turn order.
    pub fn list_turns(&self, workspace_id: &str, req_id: &str) -> Result<Vec<TurnRecord>> {
        let mut stmt = self.conn.prepare(
            "SELECT id, workspace_id, req_id, turn_number, source, agent_name, summary, resolved_annotations_json, created_at
             FROM turns WHERE workspace_id = ?1 AND req_id = ?2 ORDER BY turn_number ASC",
        )?;
        let rows = stmt.query_map(params![workspace_id, req_id], |row| {
            let resolved_raw: String = row.get(7)?;
            let resolved: Vec<String> = serde_json::from_str(&resolved_raw).unwrap_or_default();
            Ok(TurnRecord {
                id: row.get(0)?,
                workspace_id: row.get(1)?,
                req_id: row.get(2)?,
                turn_number: row.get(3)?,
                source: TurnSource::parse(&row.get::<_, String>(4)?),
                agent_name: row.get(5)?,
                summary: row.get(6)?,
                resolved_annotation_ids: resolved,
                created_at: row.get(8)?,
                repos: Vec::new(),
            })
        })?;

        let mut turns = Vec::new();
        for row in rows {
            let mut turn = row?;
            turn.repos = self.load_turn_repos(&turn.id)?;
            turns.push(turn);
        }
        Ok(turns)
    }

    /// Fetch the most recent recorded turn for `(workspace_id, req_id)`.
    pub fn latest_turn(&self, workspace_id: &str, req_id: &str) -> Result<Option<TurnRecord>> {
        let mut turns = self.list_turns(workspace_id, req_id)?;
        Ok(turns.pop())
    }

    /// Fetch a specific turn by number.
    pub fn get_turn_by_number(
        &self,
        workspace_id: &str,
        req_id: &str,
        turn_number: i64,
    ) -> Result<Option<TurnRecord>> {
        let turns = self.list_turns(workspace_id, req_id)?;
        Ok(turns.into_iter().find(|t| t.turn_number == turn_number))
    }

    fn load_turn_repos(&self, turn_id: &str) -> Result<Vec<TurnRepoRecord>> {
        let mut stmt = self.conn.prepare(
            "SELECT repo_id, worktree_path, branch, head_oid, snapshot_commit_oid, tree_oid, files_changed, insertions, deletions
             FROM turn_repos WHERE turn_id = ?1 ORDER BY repo_id ASC",
        )?;
        let rows = stmt.query_map(params![turn_id], |row| {
            Ok(TurnRepoRecord {
                repo_id: row.get(0)?,
                worktree_path: PathBuf::from(row.get::<_, String>(1)?),
                branch: row.get(2)?,
                head_oid: row.get(3)?,
                snapshot_commit_oid: row.get(4)?,
                tree_oid: row.get(5)?,
                files_changed: row.get::<_, i64>(6)? as usize,
                insertions: row.get::<_, i64>(7)? as usize,
                deletions: row.get::<_, i64>(8)? as usize,
            })
        })?;
        let mut list = Vec::new();
        for r in rows {
            list.push(r?);
        }
        Ok(list)
    }

    /// Compute incremental diff for a requirement between `from_turn` (0 = HEAD baseline)
    /// and `to_turn` (None = latest turn).
    pub fn diff_between_turns(
        &self,
        workspace_id: &str,
        req_id: &str,
        from_turn: i64,
        to_turn: Option<i64>,
        repo_filter: Option<&str>,
    ) -> Result<Vec<TurnDiffOutput>> {
        let turns = self.list_turns(workspace_id, req_id)?;
        let target = match to_turn {
            Some(n) => turns.iter().find(|t| t.turn_number == n),
            None => turns.last(),
        }
        .ok_or_else(|| TurnError::NotFound(format!("turn {to_turn:?} for {req_id}")))?;

        let prev = if from_turn > 0 {
            Some(
                turns
                    .iter()
                    .find(|t| t.turn_number == from_turn)
                    .ok_or_else(|| TurnError::NotFound(format!("turn {from_turn} for {req_id}")))?,
            )
        } else {
            None
        };

        let mut outputs = Vec::new();
        for repo in &target.repos {
            if let Some(filter) = repo_filter {
                if repo.repo_id != filter {
                    continue;
                }
            }
            let from_oid = prev
                .and_then(|p| p.repos.iter().find(|r| r.repo_id == repo.repo_id))
                .map(|r| r.snapshot_commit_oid.as_str())
                .unwrap_or(&repo.head_oid);
            let from_label = if from_turn > 0 {
                format!("Turn {from_turn}")
            } else {
                "Base (HEAD)".to_string()
            };
            let to_label = format!("Turn {}", target.turn_number);
            let (files_changed, insertions, deletions, file_stats) =
                compute_numstat(&repo.worktree_path, from_oid, &repo.snapshot_commit_oid)?;
            let unified_diff = run_git(
                &repo.worktree_path,
                &["diff", "--unified=3", from_oid, &repo.snapshot_commit_oid],
            )?;
            outputs.push(TurnDiffOutput {
                repo_id: repo.repo_id.clone(),
                from_label,
                to_label,
                files_changed,
                insertions,
                deletions,
                file_stats,
                unified_diff,
            });
        }
        Ok(outputs)
    }

    /// Compare a recorded turn (default: latest turn, or 0 = HEAD) against the current live',
    /// uncommitted working tree (including untracked files) without creating any snapshot or touching HEAD.
    pub fn diff_turn_to_working_tree(
        &self,
        workspace_id: &str,
        req_id: &str,
        from_turn: Option<i64>,
        repos: &[TurnRepoInput],
    ) -> Result<Vec<TurnDiffOutput>> {
        let turns = self.list_turns(workspace_id, req_id)?;
        let base_turn = match from_turn {
            Some(0) => None,
            Some(n) => Some(
                turns
                    .iter()
                    .find(|t| t.turn_number == n)
                    .ok_or_else(|| TurnError::NotFound(format!("turn {n} for {req_id}")))?,
            ),
            None => turns.last(),
        };

        let mut outputs = Vec::new();
        for input in repos {
            if !input.worktree_path.is_dir() {
                continue;
            }
            let live_tree = capture_ephemeral_tree(&input.worktree_path)?;
            let head_oid = run_git(&input.worktree_path, &["rev-parse", "HEAD"])?
                .trim()
                .to_string();
            let (from_oid, from_label) = match base_turn
                .and_then(|t| t.repos.iter().find(|r| r.repo_id == input.repo_id).map(|r| (t.turn_number, r)))
            {
                Some((num, rec)) => (rec.snapshot_commit_oid.clone(), format!("Turn {num}")),
                None => (head_oid, "Base (HEAD)".to_string()),
            };
            let (files_changed, insertions, deletions, file_stats) =
                compute_numstat(&input.worktree_path, &from_oid, &live_tree)?;
            let unified_diff = if files_changed > 0 {
                run_git(&input.worktree_path, &["diff", "--unified=3", &from_oid, &live_tree])?
            } else {
                String::new()
            };
            outputs.push(TurnDiffOutput {
                repo_id: input.repo_id.clone(),
                from_label,
                to_label: "Working Tree (Live)".to_string(),
                files_changed,
                insertions,
                deletions,
                file_stats,
                unified_diff,
            });
        }
        Ok(outputs)
    }

    /// Count total turns stored in this SQLite ledger (for diagnostics/settings status).
    pub fn total_turn_count(&self) -> Result<usize> {
        let cnt: i64 = self.conn.query_row("SELECT COUNT(*) FROM turns", [], |r| r.get(0))?;
        Ok(cnt.max(0) as usize)
    }

    /// Safely restore working tree files back to a specific recorded turn.
    ///
    /// Always records a `PreRollback` safety checkpoint first so the user can never lose
    /// uncommitted edits if they change their mind.
    pub fn rollback_to_turn(
        &self,
        workspace_id: &str,
        req_id: &str,
        target_turn_number: i64,
        repo_filter: Option<&str>,
    ) -> Result<TurnRecord> {
        let target = self
            .get_turn_by_number(workspace_id, req_id, target_turn_number)?
            .ok_or_else(|| TurnError::NotFound(format!("turn {target_turn_number} for {req_id}")))?;

        let inputs: Vec<TurnRepoInput> = target
            .repos
            .iter()
            .filter(|r| repo_filter.map(|f| f == r.repo_id).unwrap_or(true))
            .map(|r| TurnRepoInput {
                repo_id: r.repo_id.clone(),
                worktree_path: r.worktree_path.clone(),
                branch: r.branch.clone(),
            })
            .collect();

        // 1. Always preserve current state before modifying working tree.
        let safety_turn = self.checkpoint_turn(
            workspace_id,
            req_id,
            TurnSource::PreRollback,
            None,
            &format!("Auto-saved before rolling back to Turn {target_turn_number}"),
            &[],
            &inputs,
            false,
        )?;

        // 2. Restore files from target tree and remove files added after target turn.
        for target_repo in &target.repos {
            if let Some(filter) = repo_filter {
                if target_repo.repo_id != filter {
                    continue;
                }
            }
            if let Some(cur_repo) = safety_turn.repos.iter().find(|r| r.repo_id == target_repo.repo_id) {
                let added_since = run_git(
                    &target_repo.worktree_path,
                    &[
                        "diff",
                        "--name-only",
                        "--diff-filter=A",
                        &target_repo.tree_oid,
                        &cur_repo.tree_oid,
                    ],
                )?;
                for rel in added_since.lines().map(str::trim).filter(|s| !s.is_empty()) {
                    let abs = target_repo.worktree_path.join(rel);
                    if abs.is_file() {
                        let _ = std::fs::remove_file(&abs);
                    }
                }
            }
            run_git_locked(
                &target_repo.worktree_path,
                &["checkout", &target_repo.snapshot_commit_oid, "--", "."],
                &[],
                None,
            )?;
        }

        Ok(safety_turn)
    }
}

/// Compute an ephemeral tree OID for the live working tree (tracked + untracked non-ignored)
/// without writing any ref or touching the real `.git/index`.
fn capture_ephemeral_tree(worktree_path: &Path) -> Result<String> {
    let tmp_dir = TempDir::new()?;
    let tmp_index = tmp_dir.path().join("ephemeral.index");
    let tmp_index_str = tmp_index.to_string_lossy().to_string();
    let env = [("GIT_INDEX_FILE", tmp_index_str.as_str())];
    run_git_with_env(worktree_path, &["read-tree", "HEAD"], &env, None)?;
    run_git_with_env(worktree_path, &["add", "-A"], &env, None)?;
    Ok(run_git_with_env(worktree_path, &["write-tree"], &env, None)?
        .trim()
        .to_string())
}

/// Create a zero-pollution shadow commit object via temporary `GIT_INDEX_FILE` + `git write-tree`
/// and pin it under `refs/gitspace/turns/<sanitized_req>/turn-<n>`.
fn capture_shadow_snapshot(
    worktree_path: &Path,
    req_id: &str,
    turn_number: i64,
    parent_commit_oid: Option<&str>,
    summary: &str,
) -> Result<(String, String, String)> {
    let head_oid = run_git(worktree_path, &["rev-parse", "HEAD"])?.trim().to_string();
    let tmp_dir = TempDir::new()?;
    let tmp_index = tmp_dir.path().join("shadow.index");
    let tmp_index_str = tmp_index.to_string_lossy().to_string();
    let env = [("GIT_INDEX_FILE", tmp_index_str.as_str())];

    // Seed isolated index from HEAD, then capture all tracked + untracked non-ignored files.
    run_git_with_env(worktree_path, &["read-tree", "HEAD"], &env, None)?;
    run_git_with_env(worktree_path, &["add", "-A"], &env, None)?;
    let tree_oid = run_git_with_env(worktree_path, &["write-tree"], &env, None)?
        .trim()
        .to_string();

    let parent = parent_commit_oid.unwrap_or(&head_oid);
    let commit_msg = format!("[gitspace turn {turn_number}] {summary}");
    let commit_oid = run_git_with_env(
        worktree_path,
        &["commit-tree", &tree_oid, "-p", parent, "-m", &commit_msg],
        &[
            ("GIT_AUTHOR_NAME", "GitSpace Turn"),
            ("GIT_AUTHOR_EMAIL", "turns@gitspace.local"),
            ("GIT_COMMITTER_NAME", "GitSpace Turn"),
            ("GIT_COMMITTER_EMAIL", "turns@gitspace.local"),
        ],
        None,
    )?
    .trim()
    .to_string();

    let safe_req: String = req_id
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '_' })
        .collect();
    let ref_name = format!("refs/gitspace/turns/{safe_req}/turn-{turn_number:04}");
    let _ = run_git_locked(worktree_path, &["update-ref", &ref_name, &commit_oid], &[], None);

    Ok((head_oid, tree_oid, commit_oid))
}

fn compute_numstat(
    worktree_path: &Path,
    from_oid: &str,
    to_oid: &str,
) -> Result<(usize, usize, usize, Vec<TurnFileStat>)> {
    let out = run_git(worktree_path, &["diff", "--numstat", from_oid, to_oid])?;
    let mut files = Vec::new();
    let mut total_ins = 0usize;
    let mut total_del = 0usize;
    for line in out.lines() {
        let mut cols = line.splitn(3, '\t');
        let ins_s = cols.next().unwrap_or("");
        let del_s = cols.next().unwrap_or("");
        let path = cols.next().unwrap_or("").trim();
        if path.is_empty() {
            continue;
        }
        let binary = ins_s == "-" || del_s == "-";
        let insertions = ins_s.parse::<usize>().unwrap_or(0);
        let deletions = del_s.parse::<usize>().unwrap_or(0);
        total_ins += insertions;
        total_del += deletions;
        files.push(TurnFileStat {
            path: path.to_string(),
            insertions,
            deletions,
            binary,
        });
    }
    Ok((files.len(), total_ins, total_del, files))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn shadow_turns_capture_incremental_diffs_without_touching_head_or_index() {
        let tmp = TempDir::new().unwrap();
        let repo = tmp.path().join("backend");
        fs::create_dir_all(&repo).unwrap();
        run_git(&repo, &["init", "-b", "praxis/REQ-1__demo"]).unwrap();
        run_git(&repo, &["config", "user.email", "t@e.com"]).unwrap();
        run_git(&repo, &["config", "user.name", "T"]).unwrap();
        fs::write(repo.join("App.java"), "class App { int a = 1; }
").unwrap();
        run_git(&repo, &["add", "."]).unwrap();
        run_git(&repo, &["commit", "-m", "base"]).unwrap();
        let head_before = run_git(&repo, &["rev-parse", "HEAD"]).unwrap();

        let store = TurnStore::open_in_memory().unwrap();
        let input = vec![TurnRepoInput {
            repo_id: "backend".to_string(),
            worktree_path: repo.clone(),
            branch: Some("praxis/REQ-1__demo".to_string()),
        }];

        // Turn 1: AI edits App.java and adds NewService.java.
        fs::write(repo.join("App.java"), "class App { int a = 2; }
").unwrap();
        fs::write(repo.join("NewService.java"), "class NewService {}
").unwrap();
        let t1 = store
            .checkpoint_turn("aotu", "REQ-1", TurnSource::Mcp, Some("dsh"), "Turn 1 initial impl", &[], &input, true)
            .unwrap();
        assert_eq!(t1.turn_number, 1);
        assert_eq!(t1.repos[0].files_changed, 2);

        // Real HEAD and real git index MUST be completely untouched!
        let head_after = run_git(&repo, &["rev-parse", "HEAD"]).unwrap();
        assert_eq!(head_before, head_after);
        let staged = run_git(&repo, &["diff", "--cached", "--name-only"]).unwrap();
        assert!(staged.trim().is_empty());

        // Turn 2: AI adds Another.java.
        fs::write(repo.join("Another.java"), "class Another {}
").unwrap();
        let t2 = store
            .checkpoint_turn("aotu", "REQ-1", TurnSource::Mcp, Some("dsh"), "Turn 2 fix review", &["ann-1".to_string()], &input, true)
            .unwrap();
        assert_eq!(t2.turn_number, 2);
        assert_eq!(t2.repos[0].files_changed, 1);

        // Incremental diff Turn 1 -> Turn 2 only shows Another.java.
        let inc = store.diff_between_turns("aotu", "REQ-1", 1, Some(2), None).unwrap();
        assert_eq!(inc.len(), 1);
        assert_eq!(inc[0].files_changed, 1);
        assert!(inc[0].unified_diff.contains("Another.java"));
        assert!(!inc[0].unified_diff.contains("NewService.java"));

        // Unsnapshotted live working tree edit after Turn 2 is detected by diff_turn_to_working_tree.
        fs::write(repo.join("Unsaved.java"), "class Unsaved {}
").unwrap();
        let live = store.diff_turn_to_working_tree("aotu", "REQ-1", None, &input).unwrap();
        assert_eq!(live[0].files_changed, 1);
        assert!(live[0].unified_diff.contains("Unsaved.java"));
        let _ = fs::remove_file(repo.join("Unsaved.java"));

        // Rollback to Turn 1 removes Another.java and keeps Turn 1 files while auto-saving Turn 3.
        let pre = store.rollback_to_turn("aotu", "REQ-1", 1, None).unwrap();
        assert_eq!(pre.source, TurnSource::PreRollback);
        assert!(!repo.join("Another.java").exists());
        assert!(repo.join("NewService.java").exists());
    }
}
