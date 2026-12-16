//! SQLite persistence for Reviewed file checkmarks and inline Diff annotations.

use std::collections::HashMap;
use std::path::Path;

use chrono::Utc;
use rusqlite::{Connection, params};
use serde::{Deserialize, Serialize};
use thiserror::Error;
use uuid::Uuid;

/// Errors from the review persistence store.
#[derive(Debug, Error)]
pub enum ReviewError {
    #[error("sqlite error: {0}")]
    Sqlite(#[from] rusqlite::Error),
    #[error("workspace git error: {0}")]
    Workspace(#[from] gitspace_workspace::WorkspaceError),
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
    #[error("not found: {0}")]
    NotFound(String),
}

pub type Result<T> = std::result::Result<T, ReviewError>;

/// A decision applies only to the exact diff that was reviewed. No row means unreviewed.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum FileReviewStatus {
    #[default]
    Unreviewed,
    Pending,
    Skipped,
    Reviewed,
}

impl FileReviewStatus {
    /// Pending files must remain in the review queue and readiness checks.
    pub fn is_complete(self) -> bool {
        matches!(self, Self::Reviewed | Self::Skipped)
    }

    /// Stable storage values, independent of localized labels.
    fn as_str(self) -> &'static str {
        match self {
            Self::Unreviewed => "unreviewed",
            Self::Pending => "pending",
            Self::Skipped => "skipped",
            Self::Reviewed => "reviewed",
        }
    }

    /// Unknown statuses cannot mark a file complete.
    fn from_db(value: &str) -> Self {
        match value {
            "pending" => Self::Pending,
            "skipped" => Self::Skipped,
            "reviewed" => Self::Reviewed,
            _ => Self::Unreviewed,
        }
    }
}

/// Review decisions for one workspace task, keyed by repository and file path.
#[derive(Clone, Debug, Default)]
pub struct FileReviews(HashMap<(String, String), (String, FileReviewStatus)>);

impl FileReviews {
    /// Invalidate all decisions, including exemptions, when the file changes.
    pub fn status(&self, key: &(String, String), fingerprint: &str) -> FileReviewStatus {
        self.0.get(key)
            .filter(|(saved, _)| saved == fingerprint)
            .map(|(_, status)| *status)
            .unwrap_or_default()
    }
}

/// Lifecycle state of an inline code review annotation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AnnotationStatus {
    /// Created by the human reviewer; waiting for AI or author to fix.
    Open,
    /// Marked by AI via MCP after a fix turn; waiting for human verification.
    Addressed,
    /// Verified and closed by the human reviewer.
    Resolved,
}

impl AnnotationStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Open => "open",
            Self::Addressed => "addressed",
            Self::Resolved => "resolved",
        }
    }

    pub fn parse(s: &str) -> Self {
        match s {
            "addressed" => Self::Addressed,
            "resolved" => Self::Resolved,
            _ => Self::Open,
        }
    }
}

/// Severity tag attached to a review annotation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AnnotationSeverity {
    Blocker,
    Warning,
    Suggestion,
    Question,
}

impl AnnotationSeverity {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Blocker => "blocker",
            Self::Warning => "warning",
            Self::Suggestion => "suggestion",
            Self::Question => "question",
        }
    }

    pub fn parse(s: &str) -> Self {
        match s {
            "blocker" => Self::Blocker,
            "warning" => Self::Warning,
            "question" => Self::Question,
            _ => Self::Suggestion,
        }
    }
}

/// One inline review comment anchored to a specific repo, file, and line range.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReviewAnnotation {
    pub id: String,
    pub workspace_id: String,
    pub req_id: String,
    pub repo_id: String,
    pub file_path: String,
    pub line_start: usize,
    pub line_end: usize,
    pub side: String,
    pub severity: AnnotationSeverity,
    pub body: String,
    pub code_snippet: String,
    pub status: AnnotationStatus,
    pub addressed_note: Option<String>,
    pub addressed_in_turn: Option<i64>,
    pub created_at: String,
    pub updated_at: String,
}

/// Input payload for creating an inline review annotation.
#[derive(Debug, Clone)]
pub struct NewAnnotation {
    pub workspace_id: String,
    pub req_id: String,
    pub repo_id: String,
    pub file_path: String,
    pub line_start: usize,
    pub line_end: usize,
    pub side: String,
    pub severity: AnnotationSeverity,
    pub body: String,
    pub code_snippet: String,
}

/// SQLite persistence layer for `Reviewed` file progress and inline annotations.
pub struct ReviewStore {
    conn: Connection,
}

impl ReviewStore {
    /// Open or create the review database at `db_path`.
    pub fn open(db_path: impl AsRef<Path>) -> Result<Self> {
        if let Some(parent) = db_path.as_ref().parent() {
            std::fs::create_dir_all(parent)?;
        }
        let conn = Connection::open(db_path)?;
        conn.pragma_update(None, "journal_mode", "WAL")?;
        let store = Self { conn };
        store.init_schema()?;
        Ok(store)
    }

    /// Open an in-memory review database for tests.
    pub fn open_in_memory() -> Result<Self> {
        let conn = Connection::open_in_memory()?;
        let store = Self { conn };
        store.init_schema()?;
        Ok(store)
    }

    /// Preserve existing reviewed rows when installing support for additional decisions.
    fn init_schema(&self) -> Result<()> {
        self.conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS reviewed_files (
                workspace_id TEXT NOT NULL,
                req_id TEXT NOT NULL,
                repo_id TEXT NOT NULL,
                file_path TEXT NOT NULL,
                diff_fingerprint TEXT NOT NULL,
                reviewed_at TEXT NOT NULL,
                status TEXT NOT NULL DEFAULT 'reviewed',
                PRIMARY KEY (workspace_id, req_id, repo_id, file_path)
            );
            CREATE TABLE IF NOT EXISTS review_annotations (
                id TEXT PRIMARY KEY,
                workspace_id TEXT NOT NULL,
                req_id TEXT NOT NULL,
                repo_id TEXT NOT NULL,
                file_path TEXT NOT NULL,
                line_start INTEGER NOT NULL,
                line_end INTEGER NOT NULL,
                side TEXT NOT NULL DEFAULT 'new',
                severity TEXT NOT NULL DEFAULT 'warning',
                body TEXT NOT NULL,
                code_snippet TEXT NOT NULL DEFAULT '',
                status TEXT NOT NULL DEFAULT 'open',
                addressed_note TEXT,
                addressed_in_turn INTEGER,
                created_at TEXT NOT NULL,
                updated_at TEXT NOT NULL
            );
            CREATE INDEX IF NOT EXISTS idx_annotations_ws_req ON review_annotations(workspace_id, req_id, status);",
        )?;
        let has_status = || self.conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM pragma_table_info('reviewed_files') WHERE name='status')",
            [], |row| row.get::<_, bool>(0),
        );
        if !has_status()? {
            if let Err(err) = self.conn.execute(
                "ALTER TABLE reviewed_files ADD COLUMN status TEXT NOT NULL DEFAULT 'reviewed'", [],
            ) {
                // Another view may have opened and migrated this database concurrently.
                if !has_status()? {
                    return Err(err.into());
                }
            }
        }
        Ok(())
    }

    /// Mark a file as reviewed for a specific diff content fingerprint.
    /// If AI edits the file later, the fingerprint changes so it automatically becomes unreviewed.
    pub fn set_file_reviewed(
        &self,
        workspace_id: &str,
        req_id: &str,
        repo_id: &str,
        file_path: &str,
        diff_fingerprint: &str,
        reviewed: bool,
    ) -> Result<()> {
        self.set_file_status(workspace_id, req_id, repo_id, file_path, diff_fingerprint,
            if reviewed { FileReviewStatus::Reviewed } else { FileReviewStatus::Unreviewed })
    }

    /// Replace the decision for this file or explicitly return it to the unreviewed queue.
    pub fn set_file_status(
        &self,
        workspace_id: &str,
        req_id: &str,
        repo_id: &str,
        file_path: &str,
        diff_fingerprint: &str,
        status: FileReviewStatus,
    ) -> Result<()> {
        if status != FileReviewStatus::Unreviewed {
            let now = Utc::now().to_rfc3339();
            self.conn.execute(
                "INSERT OR REPLACE INTO reviewed_files (workspace_id, req_id, repo_id, file_path, diff_fingerprint, reviewed_at, status)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                params![workspace_id, req_id, repo_id, file_path, diff_fingerprint, now, status.as_str()],
            )?;
        } else {
            self.conn.execute(
                "DELETE FROM reviewed_files WHERE workspace_id = ?1 AND req_id = ?2 AND repo_id = ?3 AND file_path = ?4",
                params![workspace_id, req_id, repo_id, file_path],
            )?;
        }
        Ok(())
    }

    /// Compatibility view for callers interested only in completed reviews.
    pub fn load_reviewed_map(
        &self,
        workspace_id: &str,
        req_id: &str,
    ) -> Result<HashMap<(String, String), String>> {
        Ok(self.load_file_reviews(workspace_id, req_id)?.0.into_iter()
            .filter_map(|(key, (fp, status))| status.is_complete().then_some((key, fp)))
            .collect())
    }

    /// Load all decisions including pending reviews in one query.
    pub fn load_file_reviews(&self, workspace_id: &str, req_id: &str) -> Result<FileReviews> {
        let mut stmt = self.conn.prepare(
            "SELECT repo_id, file_path, diff_fingerprint, status FROM reviewed_files WHERE workspace_id = ?1 AND req_id = ?2",
        )?;
        let rows = stmt.query_map(params![workspace_id, req_id], |r| {
            let status = FileReviewStatus::from_db(&r.get::<_, String>(3)?);
            Ok(((r.get(0)?, r.get(1)?), (r.get(2)?, status)))
        })?;
        Ok(FileReviews(rows.collect::<rusqlite::Result<_>>()?))
    }

    /// Add a new inline review annotation.
    pub fn add_annotation(&self, input: NewAnnotation) -> Result<ReviewAnnotation> {
        let id = Uuid::new_v4().to_string();
        let now = Utc::now().to_rfc3339();
        self.conn.execute(
            "INSERT INTO review_annotations (id, workspace_id, req_id, repo_id, file_path, line_start, line_end, side, severity, body, code_snippet, status, created_at, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, 'open', ?12, ?12)",
            params![
                &id,
                &input.workspace_id,
                &input.req_id,
                &input.repo_id,
                &input.file_path,
                input.line_start as i64,
                input.line_end as i64,
                &input.side,
                input.severity.as_str(),
                &input.body,
                &input.code_snippet,
                &now,
            ],
        )?;
        Ok(ReviewAnnotation {
            id,
            workspace_id: input.workspace_id,
            req_id: input.req_id,
            repo_id: input.repo_id,
            file_path: input.file_path,
            line_start: input.line_start,
            line_end: input.line_end,
            side: input.side,
            severity: input.severity,
            body: input.body,
            code_snippet: input.code_snippet,
            status: AnnotationStatus::Open,
            addressed_note: None,
            addressed_in_turn: None,
            created_at: now.clone(),
            updated_at: now,
        })
    }

    /// List annotations for a `(workspace_id, req_id)` with optional status filter.
    pub fn list_annotations(
        &self,
        workspace_id: &str,
        req_id: &str,
        status_filter: Option<AnnotationStatus>,
    ) -> Result<Vec<ReviewAnnotation>> {
        let sql = match status_filter {
            Some(_) => "SELECT id, workspace_id, req_id, repo_id, file_path, line_start, line_end, side, severity, body, code_snippet, status, addressed_note, addressed_in_turn, created_at, updated_at FROM review_annotations WHERE workspace_id = ?1 AND req_id = ?2 AND status = ?3 ORDER BY repo_id, file_path, line_start",
            None => "SELECT id, workspace_id, req_id, repo_id, file_path, line_start, line_end, side, severity, body, code_snippet, status, addressed_note, addressed_in_turn, created_at, updated_at FROM review_annotations WHERE workspace_id = ?1 AND req_id = ?2 ORDER BY repo_id, file_path, line_start",
        };
        let mut stmt = self.conn.prepare(sql)?;
        let map_row = |row: &rusqlite::Row<'_>| -> rusqlite::Result<ReviewAnnotation> {
            Ok(ReviewAnnotation {
                id: row.get(0)?,
                workspace_id: row.get(1)?,
                req_id: row.get(2)?,
                repo_id: row.get(3)?,
                file_path: row.get(4)?,
                line_start: row.get::<_, i64>(5)? as usize,
                line_end: row.get::<_, i64>(6)? as usize,
                side: row.get(7)?,
                severity: AnnotationSeverity::parse(&row.get::<_, String>(8)?),
                body: row.get(9)?,
                code_snippet: row.get(10)?,
                status: AnnotationStatus::parse(&row.get::<_, String>(11)?),
                addressed_note: row.get(12)?,
                addressed_in_turn: row.get(13)?,
                created_at: row.get(14)?,
                updated_at: row.get(15)?,
            })
        };

        let mut list = Vec::new();
        if let Some(st) = status_filter {
            for r in stmt.query_map(params![workspace_id, req_id, st.as_str()], map_row)? {
                list.push(r?);
            }
        } else {
            for r in stmt.query_map(params![workspace_id, req_id], map_row)? {
                list.push(r?);
            }
        }
        Ok(list)
    }

    /// Mark an annotation as `addressed` by an AI agent (awaits human verification).
    pub fn mark_addressed(
        &self,
        annotation_id: &str,
        note: &str,
        turn_number: Option<i64>,
    ) -> Result<()> {
        let now = Utc::now().to_rfc3339();
        let affected = self.conn.execute(
            "UPDATE review_annotations SET status = 'addressed', addressed_note = ?2, addressed_in_turn = ?3, updated_at = ?4 WHERE id = ?1",
            params![annotation_id, note, turn_number, now],
        )?;
        if affected == 0 {
            return Err(ReviewError::NotFound(format!("annotation {annotation_id}")));
        }
        Ok(())
    }

    /// Human reviewer resolves (or reopens) an annotation.
    pub fn set_annotation_status(&self, annotation_id: &str, status: AnnotationStatus) -> Result<()> {
        let now = Utc::now().to_rfc3339();
        let affected = self.conn.execute(
            "UPDATE review_annotations SET status = ?2, updated_at = ?3 WHERE id = ?1",
            params![annotation_id, status.as_str(), now],
        )?;
        if affected == 0 {
            return Err(ReviewError::NotFound(format!("annotation {annotation_id}")));
        }
        Ok(())
    }

    /// Count total annotations (all statuses) in the SQLite store (for diagnostics/settings).
    pub fn total_annotation_count(&self) -> Result<(usize, usize)> {
        let total: i64 = self.conn.query_row("SELECT COUNT(*) FROM review_annotations", [], |r| r.get(0))?;
        let open: i64 = self.conn.query_row(
            "SELECT COUNT(*) FROM review_annotations WHERE status = 'open'",
            [],
            |r| r.get(0),
        )?;
        Ok((total.max(0) as usize, open.max(0) as usize))
    }

    /// Export all open annotations for a requirement as a ready-to-paste Markdown prompt for AI.
    pub fn export_ai_feedback_markdown(&self, workspace_id: &str, req_id: &str) -> Result<String> {
        let open = self.list_annotations(workspace_id, req_id, Some(AnnotationStatus::Open))?;
        if open.is_empty() {
            return Ok(format!("# 审阅反馈（{workspace_id} / {req_id}）

当前无待处理行间批注。
"));
        }

        let mut out = format!(
            "# 代码审阅修改意见（{workspace_id} / {req_id}）

请按以下 {count} 条行间批注逐项修改；改完后请调用 `turn_checkpoint` 记录本轮快照，并调用 `review_mark_addressed` 标注对应批注 ID（勿执行 `git commit`）。

",
            count = open.len()
        );
        for (idx, ann) in open.iter().enumerate() {
            out.push_str(&format!(
                "## {}. [{}] `{}` `{}`:L{}-L{} (ID: `{}`)

",
                idx + 1,
                ann.severity.as_str().to_uppercase(),
                ann.repo_id,
                ann.file_path,
                ann.line_start,
                ann.line_end,
                ann.id,
            ));
            out.push_str(&format!("**意见**：{}

", ann.body));
            if !ann.code_snippet.trim().is_empty() {
                out.push_str("```text
");
                out.push_str(ann.code_snippet.trim_end());
                out.push_str("
```

");
            }
        }
        Ok(out)
    }
}
