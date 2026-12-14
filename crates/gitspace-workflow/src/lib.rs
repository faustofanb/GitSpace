//! GitSpace v2 Requirement & Worktree Workflow Engine (`plugin-workflow`).
//!
//! Smooth, lightweight drop-in replacement for Praxis:
//! - Stores native requirements, worktree bindings, artifacts, and bounded audit events in
//!   `~/.gitspace/workflow/<ws-id>-<hash>.db` (zero repo-tree pollution, zero 135 MB bloat).
//! - Seamlessly reads & merges legacy `.praxis/workspace.db` records in strict read-only mode
//!   and offers idempotent one-click import.
//! - Generates collision-free `REQ-YYYYMMDD-NNN` IDs across both native and legacy Praxis records.
//! - Enforces configurable worktree contracts: optional upstream->local template sync, linked
//!   worktree & branch creation, `local_files` copy, and `worktree_setup_commands`.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, anyhow};
use chrono::Local;
use gitspace_workspace::{
    CreateWorktreeRequest, TaskAggregationRule, WorkflowConfigRule, WorkspaceConfig,
    count_commits_ahead_of_base, create_worktree_from_branch, extract_task_identity_with_rule,
    git_cmd::run_git, praxis_acceptance_label_zh, praxis_status_label_zh, read_praxis_snapshot,
    run_worktree_setup_commands, sync_local_templates,
};
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// Canonical requirement status values (100% compatible with Praxis status codes).
pub const REQUIREMENT_STATUSES: &[(&str, &str)] = &[
    ("captured", "已登记"),
    ("investigating", "调查中"),
    ("planned", "已规划"),
    ("in_progress", "开发中"),
    ("implemented", "已实现"),
    ("verifying", "验收中"),
    ("completed", "已完成"),
    ("cancelled", "已取消"),
];

pub const ACCEPTANCE_STATUSES: &[(&str, &str)] = &[
    ("awaiting_manual_acceptance", "待人工验收"),
    ("accepted", "已人工验收"),
    ("rejected", "验收驳回"),
    ("not_required", "无需人工验收"),
];

/// Default lightweight workflow DB path: `~/.gitspace/workflow/<ws-id>-<hash>.db`.
pub fn default_workflow_db_path(workspace_id: &str, workspace_root: &Path) -> PathBuf {
    if let Ok(explicit) = std::env::var("GITSPACE_WORKFLOW_DB_DIR") {
        if !explicit.trim().is_empty() {
            return PathBuf::from(explicit).join(workflow_db_filename(workspace_id, workspace_root));
        }
    }
    let base = std::env::var("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from("."))
        .join(".gitspace")
        .join("workflow");
    base.join(workflow_db_filename(workspace_id, workspace_root))
}

fn workflow_db_filename(workspace_id: &str, workspace_root: &Path) -> String {
    let canon = fs::canonicalize(workspace_root).unwrap_or_else(|_| workspace_root.to_path_buf());
    let mut hasher = Sha256::new();
    hasher.update(canon.to_string_lossy().as_bytes());
    let digest = hasher.finalize();
    let hash_hex = format!(
        "{:02x}{:02x}{:02x}{:02x}",
        digest[0], digest[1], digest[2], digest[3]
    );
    let safe_id: String = workspace_id
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '_' })
        .collect();
    format!("{safe_id}-{hash_hex}.db")
}

/// Bound repository worktree belonging to a requirement.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorktreeBindingRecord {
    pub id: String,
    pub req_id: String,
    pub repo_id: String,
    pub worktree_path: PathBuf,
    pub branch: String,
    pub base_branch: String,
    pub base_revision: Option<String>,
    #[serde(default)]
    pub local_files: Vec<String>,
    pub setup_status: String,
    pub created_at: String,
}

/// Artifact registered against a requirement (SQL script, verification guide, evidence doc, note).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorkflowArtifact {
    pub id: String,
    pub req_id: String,
    pub kind: String,
    pub rel_path: String,
    pub summary: String,
    pub updated_at: String,
}

/// Full requirement record (either native GitSpace v2 or merged legacy read-only Praxis record).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorkflowRequirement {
    pub req_id: String,
    pub workspace_id: String,
    pub short_name: String,
    pub title: String,
    pub status: String,
    pub status_label_zh: String,
    pub description: String,
    #[serde(default)]
    pub systems: Vec<String>,
    #[serde(default)]
    pub domains: Vec<String>,
    #[serde(default)]
    pub constraints: Vec<String>,
    #[serde(default)]
    pub plan_steps: Vec<String>,
    pub acceptance_status: String,
    pub acceptance_label_zh: String,
    pub acceptance_note: String,
    /// `"gitspace"` | `"praxis_import"` | `"praxis_legacy"`
    pub source: String,
    pub created_at: String,
    pub updated_at: String,
    #[serde(default)]
    pub worktrees: Vec<WorktreeBindingRecord>,
    #[serde(default)]
    pub artifacts: Vec<WorkflowArtifact>,
    /// Count of matched live worktrees currently present on disk.
    #[serde(default)]
    pub live_worktree_count: usize,
    /// Total commits across matched live worktrees ahead of their template/base branches.
    #[serde(default)]
    pub ahead_commits: usize,
}

/// Input payload for creating a new requirement.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct CreateRequirementInput {
    pub req_id: Option<String>,
    pub short_name: String,
    pub title: Option<String>,
    pub description: String,
    #[serde(default)]
    pub status: Option<String>,
    #[serde(default)]
    pub systems: Vec<String>,
    #[serde(default)]
    pub domains: Vec<String>,
    #[serde(default)]
    pub constraints: Vec<String>,
    #[serde(default)]
    pub plan_steps: Vec<String>,
}

/// Input payload for updating an existing requirement.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct UpdateRequirementInput {
    pub req_id: String,
    pub title: Option<String>,
    pub status: Option<String>,
    pub description: Option<String>,
    pub domains: Option<Vec<String>>,
    pub constraints: Option<Vec<String>>,
    pub plan_steps: Option<Vec<String>>,
    pub acceptance_status: Option<String>,
    pub acceptance_note: Option<String>,
    pub event_note: Option<String>,
}

/// Input payload for registering or upserting a requirement artifact.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RegisterArtifactInput {
    pub req_id: String,
    pub kind: String,
    pub rel_path: String,
    pub summary: String,
}

/// Preview entry for one repository worktree to be created.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorktreePreviewItem {
    pub repo_id: String,
    pub repo_name: String,
    pub repo_path: PathBuf,
    pub worktree_path: PathBuf,
    pub branch: String,
    pub base_branch: String,
    pub upstream_template: Option<String>,
    pub local_files: Vec<String>,
    pub setup_commands: Vec<String>,
    pub path_exists: bool,
    pub branch_exists: bool,
    pub ready: bool,
    pub warnings: Vec<String>,
}

/// Full deterministic dry-run preview before creating multi-repo worktrees for a requirement.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorktreePreviewPlan {
    pub req_id: String,
    pub short_name: String,
    pub task_dir: PathBuf,
    pub items: Vec<WorktreePreviewItem>,
}

/// Outcome of creating one repository worktree under a requirement.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorktreeCreateOutcome {
    pub repo_id: String,
    pub worktree_path: PathBuf,
    pub branch: String,
    pub base_branch: String,
    pub ok: bool,
    pub synced_template: bool,
    pub setup_ran: bool,
    pub message: String,
}

/// Summary returned after importing historical requirements from `.praxis/workspace.db`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PraxisImportReport {
    pub imported_requirements: usize,
    pub imported_worktrees: usize,
    pub skipped_existing: usize,
}

/// SQLite-backed store for GitSpace v2 native workflow records.
pub struct WorkflowStore {
    conn: Connection,
}

impl WorkflowStore {
    /// Open or initialize a lightweight SQLite workflow store at `db_path`.
    pub fn open(db_path: &Path) -> Result<Self> {
        if let Some(parent) = db_path.parent() {
            fs::create_dir_all(parent)
                .with_context(|| format!("create workflow db dir {}", parent.display()))?;
        }
        let conn = Connection::open(db_path)
            .with_context(|| format!("open workflow db {}", db_path.display()))?;
        conn.busy_timeout(std::time::Duration::from_secs(5))?;
        conn.pragma_update(None, "journal_mode", "WAL")?;
        conn.pragma_update(None, "synchronous", "NORMAL")?;
        conn.execute_batch(
            r#"
            CREATE TABLE IF NOT EXISTS requirements (
                req_id TEXT PRIMARY KEY,
                workspace_id TEXT NOT NULL,
                short_name TEXT NOT NULL,
                title TEXT NOT NULL,
                status TEXT NOT NULL,
                description TEXT NOT NULL,
                systems_json TEXT NOT NULL,
                domains_json TEXT NOT NULL,
                constraints_json TEXT NOT NULL,
                plan_steps_json TEXT NOT NULL,
                acceptance_status TEXT NOT NULL,
                acceptance_note TEXT NOT NULL,
                source TEXT NOT NULL,
                created_at TEXT NOT NULL,
                updated_at TEXT NOT NULL
            );

            CREATE TABLE IF NOT EXISTS worktree_bindings (
                id TEXT PRIMARY KEY,
                req_id TEXT NOT NULL,
                repo_id TEXT NOT NULL,
                worktree_path TEXT NOT NULL,
                branch TEXT NOT NULL,
                base_branch TEXT NOT NULL,
                base_revision TEXT,
                local_files_json TEXT NOT NULL,
                setup_status TEXT NOT NULL,
                created_at TEXT NOT NULL,
                UNIQUE(req_id, repo_id)
            );

            CREATE TABLE IF NOT EXISTS artifacts (
                id TEXT PRIMARY KEY,
                req_id TEXT NOT NULL,
                kind TEXT NOT NULL,
                rel_path TEXT NOT NULL,
                summary TEXT NOT NULL,
                updated_at TEXT NOT NULL,
                UNIQUE(req_id, rel_path)
            );

            CREATE TABLE IF NOT EXISTS workflow_events (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                req_id TEXT NOT NULL,
                event_type TEXT NOT NULL,
                detail TEXT NOT NULL,
                created_at TEXT NOT NULL
            );

            CREATE INDEX IF NOT EXISTS idx_req_ws_updated ON requirements(workspace_id, updated_at DESC);
            CREATE INDEX IF NOT EXISTS idx_wt_req ON worktree_bindings(req_id);
            CREATE INDEX IF NOT EXISTS idx_art_req ON artifacts(req_id);
            "#,
        )?;
        Ok(Self { conn })
    }

    /// Generate the next collision-free requirement ID (e.g. `REQ-20261213-001`) for today,
    /// accounting for both native DB rows and any legacy Praxis IDs.
    pub fn next_req_id(
        &self,
        prefix: &str,
        extra_existing_ids: &BTreeSet<String>,
    ) -> Result<String> {
        let clean_prefix = if prefix.trim().is_empty() {
            "REQ-"
        } else {
            prefix.trim()
        };
        let date_str = Local::now().format("%Y%m%d").to_string();
        let day_prefix = format!("{clean_prefix}{date_str}-");

        let mut max_seq: u32 = 0;
        let mut stmt = self
            .conn
            .prepare("SELECT req_id FROM requirements WHERE req_id LIKE ?1")?;
        let rows = stmt.query_map(params![format!("{day_prefix}%")], |r| r.get::<_, String>(0))?;
        for id in rows.flatten() {
            if let Some(tail) = id.strip_prefix(&day_prefix) {
                if let Ok(n) = tail.parse::<u32>() {
                    max_seq = max_seq.max(n);
                }
            }
        }
        for id in extra_existing_ids {
            if let Some(tail) = id.strip_prefix(&day_prefix) {
                if let Ok(n) = tail.parse::<u32>() {
                    max_seq = max_seq.max(n);
                }
            }
        }
        Ok(format!("{day_prefix}{:03}", max_seq + 1))
    }

    /// Create a new native requirement record in `workflow.db`.
    pub fn create_requirement(
        &self,
        workspace_id: &str,
        rule: &WorkflowConfigRule,
        legacy_ids: &BTreeSet<String>,
        input: CreateRequirementInput,
    ) -> Result<WorkflowRequirement> {
        let short_name = sanitize_short_name(&input.short_name);
        if short_name.is_empty() {
            return Err(anyhow!("需求简称不能为空"));
        }
        let req_id = match input.req_id.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            Some(id) => id.to_string(),
            None => self.next_req_id(&rule.req_id_prefix, legacy_ids)?,
        };
        if self.get_native_requirement(&req_id)?.is_some() {
            return Err(anyhow!("需求 ID `{req_id}` 已存在"));
        }

        let title = input
            .title
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(&short_name)
            .to_string();
        let status = normalize_status(input.status.as_deref().unwrap_or("captured"));
        let now = Local::now().to_rfc3339();
        let acceptance = "awaiting_manual_acceptance".to_string();

        self.conn.execute(
            r#"
            INSERT INTO requirements (
                req_id, workspace_id, short_name, title, status, description,
                systems_json, domains_json, constraints_json, plan_steps_json,
                acceptance_status, acceptance_note, source, created_at, updated_at
            ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, 'gitspace', ?13, ?14)
            "#,
            params![
                req_id,
                workspace_id,
                short_name,
                title,
                status,
                input.description.trim(),
                serde_json::to_string(&input.systems)?,
                serde_json::to_string(&input.domains)?,
                serde_json::to_string(&input.constraints)?,
                serde_json::to_string(&input.plan_steps)?,
                acceptance,
                "",
                now,
                now
            ],
        )?;
        self.record_event(&req_id, "requirement.created", &format!("创建需求 {short_name}"))?;
        self.get_native_requirement(&req_id)?
            .ok_or_else(|| anyhow!("failed to reload newly created requirement"))
    }

    /// Update an existing native requirement (status, description, plan steps, constraints, acceptance).
    pub fn update_requirement(&self, input: UpdateRequirementInput) -> Result<WorkflowRequirement> {
        let mut cur = self
            .get_native_requirement(&input.req_id)?
            .ok_or_else(|| anyhow!("未找到原生需求 `{}`（若为历史 Praxis 需求请先导入）", input.req_id))?;

        if let Some(t) = input.title.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            cur.title = t.to_string();
        }
        if let Some(st) = input.status.as_deref() {
            cur.status = normalize_status(st);
        }
        if let Some(desc) = input.description {
            cur.description = desc;
        }
        if let Some(doms) = input.domains {
            cur.domains = doms;
        }
        if let Some(cons) = input.constraints {
            cur.constraints = cons;
        }
        if let Some(steps) = input.plan_steps {
            cur.plan_steps = steps;
        }
        if let Some(acc) = input.acceptance_status.as_deref() {
            cur.acceptance_status = normalize_acceptance(acc);
        }
        if let Some(note) = input.acceptance_note {
            cur.acceptance_note = note;
        }

        let now = Local::now().to_rfc3339();
        self.conn.execute(
            r#"
            UPDATE requirements
            SET title = ?2, status = ?3, description = ?4, domains_json = ?5,
                constraints_json = ?6, plan_steps_json = ?7,
                acceptance_status = ?8, acceptance_note = ?9, updated_at = ?10
            WHERE req_id = ?1
            "#,
            params![
                cur.req_id,
                cur.title,
                cur.status,
                cur.description,
                serde_json::to_string(&cur.domains)?,
                serde_json::to_string(&cur.constraints)?,
                serde_json::to_string(&cur.plan_steps)?,
                cur.acceptance_status,
                cur.acceptance_note,
                now
            ],
        )?;
        let note = input
            .event_note
            .unwrap_or_else(|| format!("更新需求状态为 {}", praxis_status_label_zh(&cur.status)));
        self.record_event(&cur.req_id, "requirement.updated", &note)?;
        self.get_native_requirement(&cur.req_id)?
            .ok_or_else(|| anyhow!("failed to reload updated requirement"))
    }

    /// Upsert a bound repository worktree record under `req_id`.
    pub fn upsert_worktree_binding(&self, binding: &WorktreeBindingRecord) -> Result<()> {
        self.conn.execute(
            r#"
            INSERT INTO worktree_bindings (
                id, req_id, repo_id, worktree_path, branch, base_branch,
                base_revision, local_files_json, setup_status, created_at
            ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)
            ON CONFLICT(req_id, repo_id) DO UPDATE SET
                worktree_path = excluded.worktree_path,
                branch = excluded.branch,
                base_branch = excluded.base_branch,
                base_revision = excluded.base_revision,
                local_files_json = excluded.local_files_json,
                setup_status = excluded.setup_status
            "#,
            params![
                binding.id,
                binding.req_id,
                binding.repo_id,
                binding.worktree_path.to_string_lossy(),
                binding.branch,
                binding.base_branch,
                binding.base_revision,
                serde_json::to_string(&binding.local_files)?,
                binding.setup_status,
                binding.created_at
            ],
        )?;
        Ok(())
    }

    /// Upsert an artifact record (test SQL, guide, verification evidence) for a requirement.
    pub fn register_artifact(&self, input: RegisterArtifactInput) -> Result<WorkflowArtifact> {
        let now = Local::now().to_rfc3339();
        let id = uuid::Uuid::new_v4().to_string();
        let kind = if input.kind.trim().is_empty() {
            "evidence".to_string()
        } else {
            input.kind.trim().to_string()
        };
        let rel = input.rel_path.trim().to_string();
        if rel.is_empty() {
            return Err(anyhow!("产出物路径不能为空"));
        }
        self.conn.execute(
            r#"
            INSERT INTO artifacts (id, req_id, kind, rel_path, summary, updated_at)
            VALUES (?1, ?2, ?3, ?4, ?5, ?6)
            ON CONFLICT(req_id, rel_path) DO UPDATE SET
                kind = excluded.kind,
                summary = excluded.summary,
                updated_at = excluded.updated_at
            "#,
            params![id, input.req_id, kind, rel, input.summary.trim(), now],
        )?;
        self.record_event(&input.req_id, "artifact.registered", &rel)?;
        Ok(WorkflowArtifact {
            id,
            req_id: input.req_id,
            kind,
            rel_path: rel,
            summary: input.summary.trim().to_string(),
            updated_at: now,
        })
    }

    /// Read a single native requirement with its bound worktrees and artifacts.
    pub fn get_native_requirement(&self, req_id: &str) -> Result<Option<WorkflowRequirement>> {
        let row = self
            .conn
            .query_row(
                r#"
                SELECT req_id, workspace_id, short_name, title, status, description,
                       systems_json, domains_json, constraints_json, plan_steps_json,
                       acceptance_status, acceptance_note, source, created_at, updated_at
                FROM requirements WHERE req_id = ?1
                "#,
                params![req_id],
                |r| {
                    let status: String = r.get(4)?;
                    let acc: String = r.get(10)?;
                    Ok(WorkflowRequirement {
                        req_id: r.get(0)?,
                        workspace_id: r.get(1)?,
                        short_name: r.get(2)?,
                        title: r.get(3)?,
                        status_label_zh: praxis_status_label_zh(&status).to_string(),
                        status,
                        description: r.get(5)?,
                        systems: parse_str_vec(&r.get::<_, String>(6)?),
                        domains: parse_str_vec(&r.get::<_, String>(7)?),
                        constraints: parse_str_vec(&r.get::<_, String>(8)?),
                        plan_steps: parse_str_vec(&r.get::<_, String>(9)?),
                        acceptance_label_zh: praxis_acceptance_label_zh(&acc).to_string(),
                        acceptance_status: acc,
                        acceptance_note: r.get(11)?,
                        source: r.get(12)?,
                        created_at: r.get(13)?,
                        updated_at: r.get(14)?,
                        worktrees: Vec::new(),
                        artifacts: Vec::new(),
                        live_worktree_count: 0,
                        ahead_commits: 0,
                    })
                },
            )
            .optional()?;

        let Some(mut req) = row else {
            return Ok(None);
        };
        req.worktrees = self.list_worktrees_for_req(&req.req_id)?;
        req.live_worktree_count = req
            .worktrees
            .iter()
            .filter(|w| w.worktree_path.is_dir())
            .count();
        req.artifacts = self.list_artifacts_for_req(&req.req_id)?;
        Ok(Some(req))
    }

    /// List all native requirements stored in `workflow.db` for `workspace_id`.
    pub fn list_native_requirements(&self, workspace_id: &str) -> Result<Vec<WorkflowRequirement>> {
        let mut stmt = self.conn.prepare(
            r#"
            SELECT req_id FROM requirements
            WHERE workspace_id = ?1
            ORDER BY updated_at DESC, req_id DESC
            "#,
        )?;
        let ids: Vec<String> = stmt
            .query_map(params![workspace_id], |r| r.get::<_, String>(0))?
            .flatten()
            .collect();
        let mut out = Vec::with_capacity(ids.len());
        for id in ids {
            if let Some(req) = self.get_native_requirement(&id)? {
                out.push(req);
            }
        }
        Ok(out)
    }

    fn list_worktrees_for_req(&self, req_id: &str) -> Result<Vec<WorktreeBindingRecord>> {
        let mut stmt = self.conn.prepare(
            r#"
            SELECT id, req_id, repo_id, worktree_path, branch, base_branch,
                   base_revision, local_files_json, setup_status, created_at
            FROM worktree_bindings WHERE req_id = ?1
            ORDER BY repo_id ASC
            "#,
        )?;
        let rows = stmt.query_map(params![req_id], |r| {
            Ok(WorktreeBindingRecord {
                id: r.get(0)?,
                req_id: r.get(1)?,
                repo_id: r.get(2)?,
                worktree_path: PathBuf::from(r.get::<_, String>(3)?),
                branch: r.get(4)?,
                base_branch: r.get(5)?,
                base_revision: r.get(6)?,
                local_files: parse_str_vec(&r.get::<_, String>(7)?),
                setup_status: r.get(8)?,
                created_at: r.get(9)?,
            })
        })?;
        Ok(rows.flatten().collect())
    }

    pub fn list_artifacts_for_req(&self, req_id: &str) -> Result<Vec<WorkflowArtifact>> {
        let mut stmt = self.conn.prepare(
            r#"
            SELECT id, req_id, kind, rel_path, summary, updated_at
            FROM artifacts WHERE req_id = ?1
            ORDER BY updated_at DESC
            "#,
        )?;
        let rows = stmt.query_map(params![req_id], |r| {
            Ok(WorkflowArtifact {
                id: r.get(0)?,
                req_id: r.get(1)?,
                kind: r.get(2)?,
                rel_path: r.get(3)?,
                summary: r.get(4)?,
                updated_at: r.get(5)?,
            })
        })?;
        Ok(rows.flatten().collect())
    }

    /// Import historical requirements & worktree bindings from read-only `.praxis/workspace.db`.
    /// Idempotent: already-imported requirements are safely skipped.
    pub fn import_from_praxis(
        &self,
        ws: &WorkspaceConfig,
        praxis_db_rel_path: &str,
        only_req_id: Option<&str>,
    ) -> Result<PraxisImportReport> {
        let snap = read_praxis_snapshot(&ws.root_dir, praxis_db_rel_path);
        if !snap.available {
            return Ok(PraxisImportReport {
                imported_requirements: 0,
                imported_worktrees: 0,
                skipped_existing: 0,
            });
        }

        let mut imported_requirements = 0usize;
        let mut imported_worktrees = 0usize;
        let mut skipped_existing = 0usize;

        for (req_id, preq) in &snap.requirements {
            if let Some(target) = only_req_id {
                if target != req_id {
                    continue;
                }
            }
            if self.get_native_requirement(req_id)?.is_some() {
                skipped_existing += 1;
                continue;
            }
            let acc = preq
                .manual_acceptance_status
                .clone()
                .unwrap_or_else(|| "awaiting_manual_acceptance".to_string());
            let now = Local::now().to_rfc3339();
            let created = if preq.created_at.is_empty() { &now } else { &preq.created_at };
            let updated = if preq.updated_at.is_empty() { &now } else { &preq.updated_at };

            self.conn.execute(
                r#"
                INSERT INTO requirements (
                    req_id, workspace_id, short_name, title, status, description,
                    systems_json, domains_json, constraints_json, plan_steps_json,
                    acceptance_status, acceptance_note, source, created_at, updated_at
                ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, '', 'praxis_import', ?12, ?13)
                "#,
                params![
                    preq.requirement_id,
                    ws.id,
                    preq.short_name,
                    preq.short_name,
                    preq.status,
                    preq.original_request,
                    serde_json::to_string(&preq.systems)?,
                    serde_json::to_string(&preq.domains)?,
                    serde_json::to_string(&preq.active_constraints)?,
                    serde_json::to_string(&preq.plan_steps)?,
                    acc,
                    created,
                    updated
                ],
            )?;
            imported_requirements += 1;

            for b in &preq.worktrees {
                let rec = WorktreeBindingRecord {
                    id: b.binding_id.clone(),
                    req_id: preq.requirement_id.clone(),
                    repo_id: b.repository_id.clone(),
                    worktree_path: b.repository_path.clone(),
                    branch: b.branch.clone().unwrap_or_default(),
                    base_branch: b.base_branch.clone().unwrap_or_default(),
                    base_revision: b.base_revision.clone(),
                    local_files: b.local_files.clone(),
                    setup_status: "imported".to_string(),
                    created_at: created.to_string(),
                };
                self.upsert_worktree_binding(&rec)?;
                imported_worktrees += 1;
            }
        }

        Ok(PraxisImportReport {
            imported_requirements,
            imported_worktrees,
            skipped_existing,
        })
    }

    fn update_status_silently(&self, req_id: &str, new_status: &str) -> Result<()> {
        let now = Local::now().to_rfc3339();
        self.conn.execute(
            "UPDATE requirements SET status = ?1, updated_at = ?2 WHERE req_id = ?3",
            params![new_status, now, req_id],
        )?;
        Ok(())
    }

    fn record_event(&self, req_id: &str, event_type: &str, detail: &str) -> Result<()> {
        let now = Local::now().to_rfc3339();
        self.conn.execute(
            "INSERT INTO workflow_events (req_id, event_type, detail, created_at) VALUES (?1, ?2, ?3, ?4)",
            params![req_id, event_type, detail, now],
        )?;
        // Keep workflow_events compact (cap at newest 2000 rows so DB never balloons).
        self.conn.execute(
            "DELETE FROM workflow_events WHERE id NOT IN (SELECT id FROM workflow_events ORDER BY id DESC LIMIT 2000)",
            [],
        )?;
        Ok(())
    }
}

#[derive(Debug, Clone)]
struct LiveDiscoveredWorktree {
    req_id: String,
    title: String,
    repo_id: String,
    worktree_path: PathBuf,
    branch: String,
    base_branch: String,
}

fn discover_live_worktrees_by_req(
    ws: &WorkspaceConfig,
    rule: &WorkflowConfigRule,
) -> HashMap<String, Vec<LiveDiscoveredWorktree>> {
    let mut agg_rule = TaskAggregationRule::default();
    if !rule.branch_prefix.is_empty() {
        agg_rule.branch_prefix = rule.branch_prefix.clone();
    }
    if !rule.slug_delimiter.is_empty() {
        agg_rule.id_delimiter = rule.slug_delimiter.clone();
    }
    if !rule.req_id_prefix.is_empty() {
        agg_rule.req_id_prefix = rule.req_id_prefix.clone();
    }

    let mut by_req: HashMap<String, Vec<LiveDiscoveredWorktree>> = HashMap::new();
    let wt_root = if rule.worktree_root.trim().is_empty() {
        ws.worktree_root.clone()
    } else {
        ws.root_dir.join(rule.worktree_root.trim())
    };
    let canon_wt_root = fs::canonicalize(&wt_root).unwrap_or_else(|_| wt_root.clone());

    for repo in &ws.repositories {
        if !repo.abs_path.is_dir() {
            continue;
        }
        let Ok(raw) = run_git(&repo.abs_path, &["worktree", "list", "--porcelain"]) else {
            continue;
        };
        let main_canon = fs::canonicalize(&repo.abs_path).unwrap_or_else(|_| repo.abs_path.clone());
        let tpl_prefix = canon_wt_root.join(".templates");

        let mut cur_path: Option<PathBuf> = None;
        let mut cur_branch: Option<String> = None;
        let mut flush = |path: &mut Option<PathBuf>, branch: &mut Option<String>| {
            let Some(p) = path.take() else {
                *branch = None;
                return;
            };
            let b = branch.take();
            if !p.is_dir() {
                return;
            }
            let p_canon = fs::canonicalize(&p).unwrap_or_else(|_| p.clone());
            if p_canon == main_canon || p_canon.starts_with(&tpl_prefix) {
                return;
            }
            let id_opt = extract_task_identity_with_rule(&wt_root, &p, b.as_deref(), &agg_rule)
                .or_else(|| {
                    extract_task_identity_with_rule(&canon_wt_root, &p_canon, b.as_deref(), &agg_rule)
                })
                .or_else(|| {
                    let br = b.as_deref()?;
                    let stripped = if !agg_rule.branch_prefix.is_empty() {
                        br.strip_prefix(&agg_rule.branch_prefix)?
                    } else {
                        br
                    };
                    let (req_id, title) = if !agg_rule.id_delimiter.is_empty() {
                        stripped
                            .split_once(&agg_rule.id_delimiter)
                            .map(|(a, b)| (a.to_string(), b.to_string()))
                            .unwrap_or_else(|| (stripped.to_string(), stripped.to_string()))
                    } else {
                        (stripped.to_string(), stripped.to_string())
                    };
                    if !agg_rule.req_id_prefix.is_empty()
                        && !req_id.starts_with(&agg_rule.req_id_prefix)
                    {
                        return None;
                    }
                    Some((stripped.to_string(), req_id, title, p.clone()))
                });

            if let Some((_key, req_id, title, _task_dir)) = id_opt {
                let base_branch = repo
                    .default_branch
                    .clone()
                    .or_else(|| repo.template_branches.first().cloned())
                    .unwrap_or_default();
                by_req
                    .entry(req_id.clone())
                    .or_default()
                    .push(LiveDiscoveredWorktree {
                        req_id,
                        title,
                        repo_id: repo.id.clone(),
                        worktree_path: p,
                        branch: b.unwrap_or_default(),
                        base_branch,
                    });
            }
        };

        for line in raw.lines() {
            if line.trim().is_empty() {
                flush(&mut cur_path, &mut cur_branch);
                continue;
            }
            if let Some(rest) = line.strip_prefix("worktree ") {
                cur_path = Some(PathBuf::from(rest.trim()));
            } else if let Some(rest) = line.strip_prefix("branch ") {
                let short = rest.trim().strip_prefix("refs/heads/").unwrap_or(rest.trim());
                cur_branch = Some(short.to_string());
            }
        }
        flush(&mut cur_path, &mut cur_branch);
    }

    by_req
}

/// Merge native `workflow.db` requirements with optional read-only legacy `.praxis/workspace.db` records,
/// reconcile live on-disk worktrees & commit counts, and apply automatic status rules:
/// - No matched live worktree -> `completed` ("已完成", unless `cancelled`)
/// - Has matched live worktree(s) with commits ahead of base -> `verifying` ("验收中")
pub fn list_merged_requirements(
    store: &WorkflowStore,
    ws: &WorkspaceConfig,
    rule: &WorkflowConfigRule,
    praxis_db_rel_path: &str,
    status_filter: Option<&str>,
    query: Option<&str>,
    limit: usize,
) -> Result<Vec<WorkflowRequirement>> {
    let mut by_id: BTreeMap<String, WorkflowRequirement> = BTreeMap::new();

    for req in store.list_native_requirements(&ws.id)? {
        by_id.insert(req.req_id.clone(), req);
    }

    if rule.merge_legacy_praxis_records {
        let snap = read_praxis_snapshot(&ws.root_dir, praxis_db_rel_path);
        if snap.available {
            for (req_id, preq) in snap.requirements {
                if by_id.contains_key(&req_id) {
                    continue;
                }
                let acc = preq
                    .manual_acceptance_status
                    .clone()
                    .unwrap_or_else(|| "awaiting_manual_acceptance".to_string());
                let worktrees = preq
                    .worktrees
                    .iter()
                    .map(|b| WorktreeBindingRecord {
                        id: b.binding_id.clone(),
                        req_id: preq.requirement_id.clone(),
                        repo_id: b.repository_id.clone(),
                        worktree_path: b.repository_path.clone(),
                        branch: b.branch.clone().unwrap_or_default(),
                        base_branch: b.base_branch.clone().unwrap_or_default(),
                        base_revision: b.base_revision.clone(),
                        local_files: b.local_files.clone(),
                        setup_status: "praxis_legacy".to_string(),
                        created_at: preq.created_at.clone(),
                    })
                    .collect();
                by_id.insert(
                    req_id,
                    WorkflowRequirement {
                        req_id: preq.requirement_id,
                        workspace_id: ws.id.clone(),
                        short_name: preq.short_name.clone(),
                        title: preq.short_name,
                        status_label_zh: praxis_status_label_zh(&preq.status).to_string(),
                        status: preq.status,
                        description: preq.original_request,
                        systems: preq.systems,
                        domains: preq.domains,
                        constraints: preq.active_constraints,
                        plan_steps: preq.plan_steps,
                        acceptance_label_zh: praxis_acceptance_label_zh(&acc).to_string(),
                        acceptance_status: acc,
                        acceptance_note: String::new(),
                        source: "praxis_legacy".to_string(),
                        created_at: preq.created_at,
                        updated_at: preq.updated_at,
                        worktrees,
                        artifacts: Vec::new(),
                        live_worktree_count: 0,
                        ahead_commits: 0,
                    },
                );
            }
        }
    }

    // Cross-check live on-disk git worktrees across all repositories in this workspace.
    let mut live_discovered = discover_live_worktrees_by_req(ws, rule);
    let now_rfc = Local::now().to_rfc3339();

    for (req_id, discovered_list) in live_discovered.iter() {
        if !by_id.contains_key(req_id) {
            if let Some(first) = discovered_list.first() {
                by_id.insert(
                    req_id.clone(),
                    WorkflowRequirement {
                        req_id: req_id.clone(),
                        workspace_id: ws.id.clone(),
                        short_name: first.title.clone(),
                        title: first.title.clone(),
                        status: "in_progress".to_string(),
                        status_label_zh: praxis_status_label_zh("in_progress").to_string(),
                        description: String::new(),
                        systems: vec![ws.id.clone()],
                        domains: Vec::new(),
                        constraints: Vec::new(),
                        plan_steps: Vec::new(),
                        acceptance_status: "awaiting_manual_acceptance".to_string(),
                        acceptance_label_zh: praxis_acceptance_label_zh(
                            "awaiting_manual_acceptance",
                        )
                        .to_string(),
                        acceptance_note: String::new(),
                        source: "worktree_scan".to_string(),
                        created_at: now_rfc.clone(),
                        updated_at: now_rfc.clone(),
                        worktrees: Vec::new(),
                        artifacts: Vec::new(),
                        live_worktree_count: 0,
                        ahead_commits: 0,
                    },
                );
            }
        }
    }

    // Reconcile live worktrees, commit ahead count, and derived lifecycle status.
    for req in by_id.values_mut() {
        let mut live_wts: Vec<WorktreeBindingRecord> = Vec::new();
        let mut seen_paths: BTreeSet<PathBuf> = BTreeSet::new();

        for wt in req.worktrees.drain(..) {
            if wt.worktree_path.is_dir() {
                let canon =
                    fs::canonicalize(&wt.worktree_path).unwrap_or_else(|_| wt.worktree_path.clone());
                if seen_paths.insert(canon) {
                    live_wts.push(wt);
                }
            }
        }

        if let Some(extra_list) = live_discovered.remove(&req.req_id) {
            for live in extra_list {
                let canon = fs::canonicalize(&live.worktree_path)
                    .unwrap_or_else(|_| live.worktree_path.clone());
                if seen_paths.insert(canon) {
                    live_wts.push(WorktreeBindingRecord {
                        id: format!("scan-{}-{}", live.req_id, live.repo_id),
                        req_id: live.req_id,
                        repo_id: live.repo_id,
                        worktree_path: live.worktree_path,
                        branch: live.branch,
                        base_branch: live.base_branch,
                        base_revision: None,
                        local_files: Vec::new(),
                        setup_status: "live_scan".to_string(),
                        created_at: now_rfc.clone(),
                    });
                }
            }
        }

        let mut total_ahead = 0usize;
        for wt in &live_wts {
            let repo_cfg = ws.find_repo(&wt.repo_id);
            let local_tpl = repo_cfg.and_then(|r| r.default_branch.as_deref());
            let upstream_tpl = repo_cfg
                .and_then(|r| r.template_branches.first().map(String::as_str))
                .or_else(|| (!wt.base_branch.is_empty()).then_some(wt.base_branch.as_str()));
            total_ahead += count_commits_ahead_of_base(
                &wt.worktree_path,
                local_tpl,
                upstream_tpl,
                wt.base_revision.as_deref(),
            );
        }

        req.live_worktree_count = live_wts.len();
        req.ahead_commits = total_ahead;
        req.worktrees = live_wts;

        if req.status != "cancelled" {
            let is_native_record = !matches!(req.source.as_str(), "praxis_legacy" | "worktree_scan");
            if req.live_worktree_count == 0 {
                if req.status != "completed" {
                    req.status = "completed".to_string();
                    req.status_label_zh = praxis_status_label_zh("completed").to_string();
                    if is_native_record {
                        let _ = store.update_status_silently(&req.req_id, "completed");
                    }
                }
            } else if req.ahead_commits > 0 {
                if !matches!(req.status.as_str(), "completed" | "cancelled" | "verifying") {
                    req.status = "verifying".to_string();
                    req.status_label_zh = praxis_status_label_zh("verifying").to_string();
                    if is_native_record {
                        let _ = store.update_status_silently(&req.req_id, "verifying");
                    }
                }
            } else {
                req.status_label_zh = praxis_status_label_zh(&req.status).to_string();
            }
        }
    }

    let q_lower = query.map(|q| q.trim().to_lowercase()).unwrap_or_default();
    let st_filter = status_filter
        .map(str::trim)
        .filter(|s| !s.is_empty() && *s != "all");

    let mut list: Vec<WorkflowRequirement> = by_id
        .into_values()
        .filter(|r| {
            if let Some(st) = st_filter {
                match st {
                    "with_worktrees" => {
                        if r.live_worktree_count == 0 {
                            return false;
                        }
                    }
                    "active" => {
                        if matches!(r.status.as_str(), "completed" | "cancelled") {
                            return false;
                        }
                    }
                    "in_progress" => {
                        if !matches!(
                            r.status.as_str(),
                            "in_progress" | "captured" | "investigating" | "planned" | "implemented"
                        ) {
                            return false;
                        }
                    }
                    _ => {
                        if r.status != st {
                            return false;
                        }
                    }
                }
            }
            if !q_lower.is_empty() {
                let hay = format!(
                    "{} {} {} {} {}",
                    r.req_id,
                    r.short_name,
                    r.title,
                    r.description,
                    r.domains.join(" ")
                )
                .to_lowercase();
                if !hay.contains(&q_lower) {
                    return false;
                }
            }
            true
        })
        .collect();

    list.sort_by(|a, b| {
        (b.live_worktree_count > 0)
            .cmp(&(a.live_worktree_count > 0))
            .then_with(|| b.updated_at.cmp(&a.updated_at))
            .then_with(|| b.req_id.cmp(&a.req_id))
    });
    if limit > 0 && list.len() > limit {
        list.truncate(limit);
    }
    Ok(list)
}

/// Collect all legacy Praxis requirement IDs so newly generated REQ IDs never collide.
pub fn collect_legacy_praxis_ids(ws: &WorkspaceConfig, praxis_db_rel_path: &str) -> BTreeSet<String> {
    let snap = read_praxis_snapshot(&ws.root_dir, praxis_db_rel_path);
    snap.requirements.into_keys().collect()
}

/// Deterministic dry-run preview for creating cross-repo linked worktrees under a requirement.
pub fn preview_worktrees(
    ws: &WorkspaceConfig,
    req_id: &str,
    short_name: &str,
    repo_ids: &[String],
    rule: &WorkflowConfigRule,
) -> Result<WorktreePreviewPlan> {
    let clean_short = sanitize_short_name(short_name);
    if clean_short.is_empty() {
        return Err(anyhow!("需求简称不能为空"));
    }
    let delim = if rule.slug_delimiter.is_empty() {
        "__"
    } else {
        rule.slug_delimiter.as_str()
    };
    let wt_base = if rule.worktree_root.trim().is_empty() {
        ws.worktree_root.clone()
    } else {
        ws.root_dir.join(rule.worktree_root.trim())
    };
    let slug = format!("{req_id}{delim}{clean_short}");
    let task_dir = wt_base.join(&slug);
    let branch_name = format!("{}{}", rule.branch_prefix, slug);

    let mut items = Vec::new();
    for repo_id in repo_ids {
        let Some(repo) = ws.find_repo(repo_id) else {
            return Err(anyhow!("工作空间 `{}` 中未找到子仓 `{repo_id}`", ws.id));
        };
        let mut warnings = Vec::new();
        if !repo.abs_path.is_dir() {
            warnings.push(format!("主仓库目录不存在：{}", repo.abs_path.display()));
        }
        let base_branch = repo
            .default_branch
            .clone()
            .or_else(|| repo.template_branches.first().cloned())
            .unwrap_or_else(|| "HEAD".to_string());
        let wt_path = task_dir.join(format!("{slug}{delim}{repo_id}"));
        let path_exists = wt_path.exists();
        if path_exists {
            warnings.push("目标工作树目录已存在".to_string());
        }
        let branch_exists = repo.abs_path.is_dir()
            && run_git(
                &repo.abs_path,
                &["show-ref", "--verify", "--quiet", &format!("refs/heads/{branch_name}")],
            )
            .is_ok();
        if branch_exists {
            warnings.push(format!("本地分支 `{branch_name}` 已存在（将直接检出已有分支）"));
        }

        let ready = repo.abs_path.is_dir() && !path_exists;
        items.push(WorktreePreviewItem {
            repo_id: repo.id.clone(),
            repo_name: repo.name.clone(),
            repo_path: repo.abs_path.clone(),
            worktree_path: wt_path,
            branch: branch_name.clone(),
            base_branch,
            upstream_template: repo.template_branches.first().cloned(),
            local_files: repo.local_files.clone(),
            setup_commands: repo.worktree_setup_commands.clone(),
            path_exists,
            branch_exists,
            ready,
            warnings,
        });
    }

    Ok(WorktreePreviewPlan {
        req_id: req_id.to_string(),
        short_name: clean_short,
        task_dir,
        items,
    })
}

/// Create isolated multi-repo worktrees according to the workflow contract,
/// optionally syncing upstream template -> local template and running setup commands,
/// and persist bindings into `workflow.db`.
pub fn create_worktrees_for_requirement(
    store: &WorkflowStore,
    ws: &WorkspaceConfig,
    req_id: &str,
    repo_ids: &[String],
    rule: &WorkflowConfigRule,
    praxis_db_rel_path: &str,
    sync_template_override: Option<bool>,
    run_setup_override: Option<bool>,
) -> Result<Vec<WorktreeCreateOutcome>> {
    // Ensure requirement exists natively (auto-importing if it was a legacy Praxis record).
    let req = match store.get_native_requirement(req_id)? {
        Some(r) => r,
        None => {
            let _ = store.import_from_praxis(ws, praxis_db_rel_path, Some(req_id));
            store
                .get_native_requirement(req_id)?
                .ok_or_else(|| anyhow!("需求 `{req_id}` 不存在，请先新建需求"))?
        }
    };

    let plan = preview_worktrees(ws, &req.req_id, &req.short_name, repo_ids, rule)?;
    fs::create_dir_all(&plan.task_dir)
        .with_context(|| format!("create task dir {}", plan.task_dir.display()))?;

    let do_sync = sync_template_override.unwrap_or(rule.auto_sync_template_before_create);
    let do_setup = run_setup_override.unwrap_or(rule.auto_run_setup_commands);
    let now = Local::now().to_rfc3339();

    let mut outcomes = Vec::new();
    let mut any_created = false;

    for item in &plan.items {
        if item.path_exists {
            outcomes.push(WorktreeCreateOutcome {
                repo_id: item.repo_id.clone(),
                worktree_path: item.worktree_path.clone(),
                branch: item.branch.clone(),
                base_branch: item.base_branch.clone(),
                ok: false,
                synced_template: false,
                setup_ran: false,
                message: "目标工作树目录已存在，已跳过".to_string(),
            });
            continue;
        }

        let mut synced = false;
        if do_sync {
            match sync_local_templates(ws, Some(&item.repo_id), true) {
                Ok(sync_res) => {
                    if let Some(o) = sync_res.first() {
                        match o.status {
                            gitspace_workspace::SyncStatus::Updated
                            | gitspace_workspace::SyncStatus::AlreadyUpToDate => {
                                synced = true;
                            }
                            gitspace_workspace::SyncStatus::SkippedMissingTemplate => {
                                // Plain workspace / repo without `.worktrees/.templates/<repo>` proceeds cleanly.
                                synced = false;
                            }
                            gitspace_workspace::SyncStatus::SkippedDirty
                            | gitspace_workspace::SyncStatus::ConflictAborted
                            | gitspace_workspace::SyncStatus::Failed => {
                                // Fail-closed: refuse to branch off a dirty, conflicted, or stale local template.
                                outcomes.push(WorktreeCreateOutcome {
                                    repo_id: item.repo_id.clone(),
                                    worktree_path: item.worktree_path.clone(),
                                    branch: item.branch.clone(),
                                    base_branch: item.base_branch.clone(),
                                    ok: false,
                                    synced_template: false,
                                    setup_ran: false,
                                    message: format!(
                                        "模板同步阻断（{:?}）：{}；请先处理后重试，或显式传 sync_template=false 跳过同步",
                                        o.status, o.message
                                    ),
                                });
                                continue;
                            }
                        }
                    }
                }
                Err(e) => {
                    outcomes.push(WorktreeCreateOutcome {
                        repo_id: item.repo_id.clone(),
                        worktree_path: item.worktree_path.clone(),
                        branch: item.branch.clone(),
                        base_branch: item.base_branch.clone(),
                        ok: false,
                        synced_template: false,
                        setup_ran: false,
                        message: format!(
                            "模板同步失败：{e}；请检查配置或显式传 sync_template=false 跳过同步"
                        ),
                    });
                    continue;
                }
            }
        }

        let base_rev = run_git(&item.repo_path, &["rev-parse", &item.base_branch])
            .ok()
            .map(|s| s.trim().to_string());

        let create_req = CreateWorktreeRequest {
            repo_id: item.repo_id.clone(),
            base_branch: item.base_branch.clone(),
            new_branch: item.branch.clone(),
            target_dir: item.worktree_path.clone(),
            copy_local_files: true,
        };

        let wt_res = create_worktree_from_branch(ws, &create_req);

        match wt_res {
            Ok(out) => {
                any_created = true;
                let mut setup_ran = false;
                let mut setup_status = "ready".to_string();
                let mut msg = format!(
                    "已创建工作树 {}（分支 {}，已复制 {} 个本地配置）",
                    out.worktree_path.display(),
                    out.branch,
                    out.copied_local_files.len()
                );

                if do_setup && !item.setup_commands.is_empty() {
                    if let Some(repo) = ws.find_repo(&item.repo_id) {
                        let setup_outcomes = run_worktree_setup_commands(repo, &out.worktree_path);
                        setup_ran = true;
                        let all_ok = setup_outcomes.iter().all(|o| o.ok);
                        setup_status = if all_ok {
                            "setup_ok".to_string()
                        } else {
                            "setup_warn".to_string()
                        };
                        if !all_ok {
                            msg.push_str("（部分初始化脚本执行失败，请检查依赖）");
                        }
                    }
                }

                let binding = WorktreeBindingRecord {
                    id: uuid::Uuid::new_v4().to_string(),
                    req_id: req.req_id.clone(),
                    repo_id: item.repo_id.clone(),
                    worktree_path: out.worktree_path.clone(),
                    branch: out.branch.clone(),
                    base_branch: item.base_branch.clone(),
                    base_revision: base_rev,
                    local_files: out.copied_local_files,
                    setup_status,
                    created_at: now.clone(),
                };
                let _ = store.upsert_worktree_binding(&binding);
                let _ = store.record_event(
                    &req.req_id,
                    "worktree.created",
                    &format!("{} -> {}", item.repo_id, out.branch),
                );

                outcomes.push(WorktreeCreateOutcome {
                    repo_id: item.repo_id.clone(),
                    worktree_path: out.worktree_path,
                    branch: out.branch,
                    base_branch: item.base_branch.clone(),
                    ok: true,
                    synced_template: synced,
                    setup_ran,
                    message: msg,
                });
            }
            Err(e) => {
                outcomes.push(WorktreeCreateOutcome {
                    repo_id: item.repo_id.clone(),
                    worktree_path: item.worktree_path.clone(),
                    branch: item.branch.clone(),
                    base_branch: item.base_branch.clone(),
                    ok: false,
                    synced_template: synced,
                    setup_ran: false,
                    message: e.to_string(),
                });
            }
        }
    }

    if any_created && matches!(req.status.as_str(), "captured" | "investigating" | "planned" | "ready") {
        let _ = store.update_requirement(UpdateRequirementInput {
            req_id: req.req_id.clone(),
            status: Some("in_progress".to_string()),
            event_note: Some("已创建关联工作树，自动推进至「开发中」".to_string()),
            ..Default::default()
        });
    }

    Ok(outcomes)
}

/// Build a map of native requirements indexed by `req_id` for fast UI/review enrichment.
pub fn load_native_requirements_map(
    ws: &WorkspaceConfig,
) -> HashMap<String, WorkflowRequirement> {
    let db = default_workflow_db_path(&ws.id, &ws.root_dir);
    if !db.is_file() {
        return HashMap::new();
    }
    let Ok(store) = WorkflowStore::open(&db) else {
        return HashMap::new();
    };
    store
        .list_native_requirements(&ws.id)
        .unwrap_or_default()
        .into_iter()
        .map(|r| (r.req_id.clone(), r))
        .collect()
}

pub fn sanitize_short_name(raw: &str) -> String {
    raw.trim()
        .chars()
        .map(|c| match c {
            '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|' => '-',
            c if c.is_whitespace() => '-',
            other => other,
        })
        .collect::<String>()
        .trim_matches('-')
        .to_string()
}

fn normalize_status(raw: &str) -> String {
    let lower = raw.trim().to_lowercase();
    match lower.as_str() {
        "captured" | "investigating" | "analyzed" | "planned" | "ready" | "in_progress"
        | "implemented" | "verifying" | "completed" | "cancelled" => lower,
        _ => "captured".to_string(),
    }
}

fn normalize_acceptance(raw: &str) -> String {
    let lower = raw.trim().to_lowercase();
    match lower.as_str() {
        "awaiting_manual_acceptance" | "accepted" | "approved" | "rejected" | "not_required" => {
            lower
        }
        _ => "awaiting_manual_acceptance".to_string(),
    }
}

fn parse_str_vec(json_str: &str) -> Vec<String> {
    serde_json::from_str::<Vec<String>>(json_str).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    fn init_repo(dir: &Path, branch: &str) {
        fs::create_dir_all(dir).unwrap();
        run_git(dir, &["init", "-b", branch]).unwrap();
        run_git(dir, &["config", "user.name", "Test"]).unwrap();
        run_git(dir, &["config", "user.email", "test@example.com"]).unwrap();
        fs::write(dir.join("README.md"), "hello\n").unwrap();
        run_git(dir, &["add", "."]).unwrap();
        run_git(dir, &["commit", "-m", "init"]).unwrap();
    }

    #[test]
    fn creates_requirement_previews_and_builds_multi_repo_worktrees_with_local_files() {
        let tmp = TempDir::new().unwrap();
        let ws_root = tmp.path().join("demo");
        let backend = ws_root.join("svc-backend");
        let web = ws_root.join("svc-web");
        init_repo(&backend, "local");
        init_repo(&web, "local");
        fs::write(web.join(".env.development"), "VITE_API=http://localhost:8080\n").unwrap();

        fs::write(
            ws_root.join("praxis.toml"),
            r#"
schema_version = 3

[workspace]
id = "demo"
name = "Demo Workspace"
worktree_root = ".worktrees"

[[systems]]
id = "demo"
name = "Demo"

[[systems.repositories]]
id = "backend"
name = "后端"
kind = "java-maven"
path = "svc-backend"
default_branch = "local"
template_branches = ["develop"]

[[systems.repositories]]
id = "web"
name = "前端"
kind = "pnpm-web"
path = "svc-web"
default_branch = "local"
template_branches = ["develop"]
local_files = [".env.development"]
"#,
        )
        .unwrap();

        let ws = WorkspaceConfig::load_from_dir(&ws_root).unwrap();
        let store = WorkflowStore::open(&tmp.path().join("workflow.db")).unwrap();
        let rule = WorkflowConfigRule::default();

        let req = store
            .create_requirement(
                &ws.id,
                &rule,
                &BTreeSet::new(),
                CreateRequirementInput {
                    req_id: None,
                    short_name: "盘点审核优化".to_string(),
                    title: Some("工序在制盘点审核优化".to_string()),
                    description: "优化长事务与行锁竞争".to_string(),
                    status: None,
                    systems: vec!["demo".to_string()],
                    domains: vec!["wms".to_string()],
                    constraints: vec!["禁止在事务内调用外部 HTTP".to_string()],
                    plan_steps: vec!["拆分快照读事务".to_string(), "补齐集成测试".to_string()],
                },
            )
            .unwrap();
        assert!(req.req_id.starts_with("REQ-"));
        assert_eq!(req.status, "captured");

        let plan = preview_worktrees(
            &ws,
            &req.req_id,
            &req.short_name,
            &["backend".to_string(), "web".to_string()],
            &rule,
        )
        .unwrap();
        assert_eq!(plan.items.len(), 2);
        assert!(plan.items.iter().all(|i| i.ready));

        let outcomes = create_worktrees_for_requirement(
            &store,
            &ws,
            &req.req_id,
            &["backend".to_string(), "web".to_string()],
            &rule,
            ".praxis/workspace.db",
            Some(false),
            Some(false),
        )
        .unwrap();
        assert_eq!(outcomes.len(), 2);
        assert!(outcomes.iter().all(|o| o.ok));
        assert!(outcomes[1].worktree_path.join(".env.development").is_file());

        let reloaded = store.get_native_requirement(&req.req_id).unwrap().unwrap();
        assert_eq!(reloaded.status, "in_progress");
        assert_eq!(reloaded.worktrees.len(), 2);

        store
            .register_artifact(RegisterArtifactInput {
                req_id: req.req_id.clone(),
                kind: "sql".to_string(),
                rel_path: "knowledge/测试/盘点审核优化/seed.sql".to_string(),
                summary: "测试造数 SQL".to_string(),
            })
            .unwrap();
        let with_art = store.get_native_requirement(&req.req_id).unwrap().unwrap();
        assert_eq!(with_art.artifacts.len(), 1);
    }

    #[test]
    fn reconciles_worktree_filter_and_auto_statuses() {
        let tmp = TempDir::new().unwrap();
        let ws_root = tmp.path().join("demo");
        let backend = ws_root.join("svc-backend");
        init_repo(&backend, "local");

        fs::write(
            ws_root.join("praxis.toml"),
            r#"
schema_version = 3

[workspace]
id = "demo"
name = "Demo Workspace"
worktree_root = ".worktrees"

[[systems]]
id = "demo"
name = "Demo"

[[systems.repositories]]
id = "backend"
name = "后端"
kind = "java-maven"
path = "svc-backend"
default_branch = "local"
template_branches = ["develop"]
"#,
        )
        .unwrap();

        let ws = WorkspaceConfig::load_from_dir(&ws_root).unwrap();
        let store = WorkflowStore::open(&tmp.path().join("workflow.db")).unwrap();
        let rule = WorkflowConfigRule::default();

        // 1. Requirement with NO worktree -> auto-reconciled to completed ("已完成"), excluded from with_worktrees.
        let req_no_wt = store
            .create_requirement(
                &ws.id,
                &rule,
                &BTreeSet::new(),
                CreateRequirementInput {
                    req_id: Some("REQ-20261214-001".to_string()),
                    short_name: "无工作树需求".to_string(),
                    status: Some("in_progress".to_string()),
                    ..Default::default()
                },
            )
            .unwrap();

        // 2. Requirement with live worktree & 0 commits -> stays in_progress ("开发中"), shown in with_worktrees.
        let req_clean_wt = store
            .create_requirement(
                &ws.id,
                &rule,
                &BTreeSet::new(),
                CreateRequirementInput {
                    req_id: Some("REQ-20261214-002".to_string()),
                    short_name: "未提交需求".to_string(),
                    ..Default::default()
                },
            )
            .unwrap();
        let out_clean = create_worktrees_for_requirement(
            &store,
            &ws,
            &req_clean_wt.req_id,
            &["backend".to_string()],
            &rule,
            ".praxis/workspace.db",
            Some(false),
            Some(false),
        )
        .unwrap();
        assert!(out_clean[0].ok);

        // 3. Requirement with live worktree & 1 commit ahead -> auto-reconciled to verifying ("验收中").
        let req_committed = store
            .create_requirement(
                &ws.id,
                &rule,
                &BTreeSet::new(),
                CreateRequirementInput {
                    req_id: Some("REQ-20261214-003".to_string()),
                    short_name: "已提交待验需求".to_string(),
                    ..Default::default()
                },
            )
            .unwrap();
        let out_commit = create_worktrees_for_requirement(
            &store,
            &ws,
            &req_committed.req_id,
            &["backend".to_string()],
            &rule,
            ".praxis/workspace.db",
            Some(false),
            Some(false),
        )
        .unwrap();
        assert!(out_commit[0].ok);
        fs::write(out_commit[0].worktree_path.join("feature.txt"), "done\n").unwrap();
        run_git(&out_commit[0].worktree_path, &["add", "."]).unwrap();
        run_git(&out_commit[0].worktree_path, &["commit", "-m", "feat: add work"]).unwrap();

        let with_wt = list_merged_requirements(
            &store,
            &ws,
            &rule,
            ".praxis/workspace.db",
            Some("with_worktrees"),
            None,
            50,
        )
        .unwrap();
        assert_eq!(with_wt.len(), 2);
        assert!(with_wt.iter().all(|r| r.live_worktree_count > 0));
        assert!(!with_wt.iter().any(|r| r.req_id == req_no_wt.req_id));

        let clean_entry = with_wt.iter().find(|r| r.req_id == req_clean_wt.req_id).unwrap();
        assert_eq!(clean_entry.status, "in_progress");
        assert_eq!(clean_entry.ahead_commits, 0);

        let committed_entry = with_wt.iter().find(|r| r.req_id == req_committed.req_id).unwrap();
        assert_eq!(committed_entry.status, "verifying");
        assert_eq!(committed_entry.status_label_zh, "验收中");
        assert_eq!(committed_entry.ahead_commits, 1);

        let all = list_merged_requirements(
            &store,
            &ws,
            &rule,
            ".praxis/workspace.db",
            Some("all"),
            None,
            50,
        )
        .unwrap();
        let no_wt_entry = all.iter().find(|r| r.req_id == req_no_wt.req_id).unwrap();
        assert_eq!(no_wt_entry.live_worktree_count, 0);
        assert_eq!(no_wt_entry.status, "completed");
        assert_eq!(no_wt_entry.status_label_zh, "已完成");
    }
}
