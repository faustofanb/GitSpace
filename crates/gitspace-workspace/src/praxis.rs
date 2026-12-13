//! Read-only integration with Praxis workspace SQLite state (`.praxis/workspace.db`).
//!
//! Opens the database strictly in read-only + immutable URI mode (`?mode=ro&immutable=1`)
//! so GitSpace never acquires write locks or interferes with active Praxis / AI sessions.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};

use rusqlite::{Connection, OpenFlags};
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Single repository worktree binding recorded by Praxis under `runtime_state (scope='worktree')`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PraxisWorktreeBinding {
    pub binding_id: String,
    pub requirement_id: String,
    pub repository_id: String,
    pub repository_path: PathBuf,
    pub task_dir: PathBuf,
    pub branch: Option<String>,
    pub base_branch: Option<String>,
    pub base_revision: Option<String>,
    #[serde(default)]
    pub local_files: Vec<String>,
    #[serde(default)]
    pub forbidden_paths: Vec<String>,
    pub codegraph_status: Option<String>,
    pub display_slug: Option<String>,
    pub short_name_snapshot: Option<String>,
}

/// Requirement record enriched with Praxis delivery, plan, constraint, and worktree metadata.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PraxisRequirement {
    pub requirement_id: String,
    pub short_name: String,
    pub status: String,
    pub original_request: String,
    #[serde(default)]
    pub systems: Vec<String>,
    #[serde(default)]
    pub domains: Vec<String>,
    #[serde(default)]
    pub created_at: String,
    #[serde(default)]
    pub updated_at: String,
    #[serde(default)]
    pub manual_acceptance_status: Option<String>,
    #[serde(default)]
    pub plan_steps: Vec<String>,
    #[serde(default)]
    pub active_constraints: Vec<String>,
    #[serde(default)]
    pub artifact_count: usize,
    #[serde(default)]
    pub worktrees: Vec<PraxisWorktreeBinding>,
}

impl PraxisRequirement {
    pub fn status_label_zh(&self) -> &'static str {
        praxis_status_label_zh(&self.status)
    }

    pub fn acceptance_label_zh(&self) -> Option<&'static str> {
        self.manual_acceptance_status
            .as_deref()
            .map(praxis_acceptance_label_zh)
    }
}

/// Map a Praxis requirement status string to a concise Chinese label.
pub fn praxis_status_label_zh(status: &str) -> &'static str {
    match status {
        "captured" => "已登记",
        "investigating" => "调查中",
        "analyzed" => "已分析",
        "planned" => "已规划",
        "ready" => "待开发",
        "in_progress" => "开发中",
        "implemented" => "已实现",
        "verifying" => "验收中",
        "completed" => "已完成",
        "cancelled" => "已取消",
        _ => "其他状态",
    }
}

/// Map Praxis manual acceptance state to a Chinese label.
pub fn praxis_acceptance_label_zh(status: &str) -> &'static str {
    match status {
        "awaiting_manual_acceptance" => "待人工验收",
        "accepted" | "approved" => "已人工验收",
        "rejected" => "验收驳回",
        "not_required" => "无需人工验收",
        _ => "验收状态未知",
    }
}

/// Read-only snapshot of a workspace's `.praxis/workspace.db`.
#[derive(Debug, Clone, Default)]
pub struct PraxisWorkspaceSnapshot {
    pub db_path: PathBuf,
    pub available: bool,
    pub requirements: BTreeMap<String, PraxisRequirement>,
    pub bindings_by_path: HashMap<PathBuf, PraxisWorktreeBinding>,
    pub bindings_by_branch: HashMap<(String, String), PraxisWorktreeBinding>,
}

impl PraxisWorkspaceSnapshot {
    /// Look up a worktree binding by exact/canonical path or `(repo_id, branch)`.
    pub fn find_binding(
        &self,
        repo_id: &str,
        wt_path: &Path,
        branch: Option<&str>,
    ) -> Option<&PraxisWorktreeBinding> {
        if let Some(b) = self.bindings_by_path.get(wt_path) {
            return Some(b);
        }
        if let Ok(canon) = std::fs::canonicalize(wt_path) {
            if let Some(b) = self.bindings_by_path.get(&canon) {
                return Some(b);
            }
        }
        if let Some(br) = branch {
            if let Some(b) = self
                .bindings_by_branch
                .get(&(repo_id.to_string(), br.to_string()))
            {
                return Some(b);
            }
        }
        None
    }
}

/// Read Praxis requirements and worktree bindings from `<root_dir>/<db_rel_path>`.
///
/// Returns an empty snapshot with `available = false` if the database does not exist
/// or cannot be read.
pub fn read_praxis_snapshot(root_dir: &Path, db_rel_path: &str) -> PraxisWorkspaceSnapshot {
    let rel = if db_rel_path.trim().is_empty() {
        ".praxis/workspace.db"
    } else {
        db_rel_path.trim()
    };
    let db_path = if Path::new(rel).is_absolute() {
        PathBuf::from(rel)
    } else {
        root_dir.join(rel)
    };
    if !db_path.is_file() {
        return PraxisWorkspaceSnapshot {
            db_path,
            available: false,
            ..Default::default()
        };
    }

    let uri = sqlite_readonly_immutable_uri(&db_path);
    let conn = match Connection::open_with_flags(
        &uri,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_URI,
    ) {
        Ok(c) => c,
        Err(_) => {
            return PraxisWorkspaceSnapshot {
                db_path,
                available: false,
                ..Default::default()
            };
        }
    };

    let mut snap = PraxisWorkspaceSnapshot {
        db_path,
        available: true,
        ..Default::default()
    };

    // 1. Load requirements table.
    if let Ok(mut stmt) = conn.prepare(
        "SELECT requirement_id, short_name, status, original_request, systems_json, domains_json, created_at, updated_at FROM requirements",
    ) {
        if let Ok(rows) = stmt.query_map([], |row| {
            let req_id: String = row.get(0)?;
            let short_name: String = row.get::<_, Option<String>>(1)?.unwrap_or_default();
            let status: String = row.get::<_, Option<String>>(2)?.unwrap_or_default();
            let original_request: String = row.get::<_, Option<String>>(3)?.unwrap_or_default();
            let systems_json: String = row.get::<_, Option<String>>(4)?.unwrap_or_default();
            let domains_json: String = row.get::<_, Option<String>>(5)?.unwrap_or_default();
            let created_at: String = row.get::<_, Option<String>>(6)?.unwrap_or_default();
            let updated_at: String = row.get::<_, Option<String>>(7)?.unwrap_or_default();
            Ok((
                req_id,
                short_name,
                status,
                original_request,
                systems_json,
                domains_json,
                created_at,
                updated_at,
            ))
        }) {
            for r in rows.flatten() {
                let (
                    requirement_id,
                    short_name,
                    status,
                    original_request,
                    systems_json,
                    domains_json,
                    created_at,
                    updated_at,
                ) = r;
                let systems = parse_string_vec(&systems_json);
                let domains = parse_string_vec(&domains_json);
                snap.requirements.insert(
                    requirement_id.clone(),
                    PraxisRequirement {
                        requirement_id,
                        short_name,
                        status,
                        original_request,
                        systems,
                        domains,
                        created_at,
                        updated_at,
                        manual_acceptance_status: None,
                        plan_steps: Vec::new(),
                        active_constraints: Vec::new(),
                        artifact_count: 0,
                        worktrees: Vec::new(),
                    },
                );
            }
        }
    }

    // 2. Load runtime_state entries for worktrees, delivery, plan steps, and constraints.
    if let Ok(mut stmt) = conn.prepare(
        "SELECT scope, key, value FROM runtime_state WHERE scope IN ('worktree', 'requirement_delivery', 'requirement_stage', 'requirement_constraint')",
    ) {
        if let Ok(rows) = stmt.query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
            ))
        }) {
            for (scope, key, raw_value) in rows.flatten() {
                let Ok(val) = serde_json::from_str::<Value>(&raw_value) else {
                    continue;
                };
                match scope.as_str() {
                    "worktree" => {
                        if let Some(binding) = parse_worktree_binding(&key, &val) {
                            let req_id = binding.requirement_id.clone();
                            snap.bindings_by_path
                                .insert(binding.repository_path.clone(), binding.clone());
                            if let Ok(canon) = std::fs::canonicalize(&binding.repository_path) {
                                snap.bindings_by_path.insert(canon, binding.clone());
                            }
                            if let Some(ref br) = binding.branch {
                                snap.bindings_by_branch.insert(
                                    (binding.repository_id.clone(), br.clone()),
                                    binding.clone(),
                                );
                            }
                            if let Some(req) = snap.requirements.get_mut(&req_id) {
                                req.worktrees.push(binding);
                            }
                        }
                    }
                    "requirement_delivery" => {
                        let req_id = val
                            .get("requirement_id")
                            .and_then(Value::as_str)
                            .unwrap_or(&key);
                        if let Some(req) = snap.requirements.get_mut(req_id) {
                            if let Some(acc) =
                                val.get("manual_acceptance_status").and_then(Value::as_str)
                            {
                                if !acc.trim().is_empty() {
                                    req.manual_acceptance_status = Some(acc.to_string());
                                }
                            }
                            let mut artifact_ids: BTreeSet<String> = BTreeSet::new();
                            if let Some(impl_map) =
                                val.get("implementation").and_then(Value::as_object)
                            {
                                for repo_entry in impl_map.values() {
                                    if let Some(arr) = repo_entry
                                        .get("artifact_ids")
                                        .and_then(Value::as_array)
                                    {
                                        for a in arr {
                                            if let Some(s) = a.as_str() {
                                                artifact_ids.insert(s.to_string());
                                            }
                                        }
                                    }
                                }
                            }
                            if !artifact_ids.is_empty() {
                                req.artifact_count = artifact_ids.len();
                            }
                        }
                    }
                    "requirement_stage" => {
                        if let Some(req_id) = key.strip_suffix(":plan") {
                            if let Some(req) = snap.requirements.get_mut(req_id) {
                                if let Some(steps) = val.get("steps").and_then(Value::as_array) {
                                    for step in steps {
                                        if let Some(s) = step.as_str() {
                                            let trimmed = s.trim();
                                            if !trimmed.is_empty() {
                                                req.plan_steps.push(trimmed.to_string());
                                            }
                                        } else if let Some(obj) = step.as_object() {
                                            let text = obj
                                                .get("title")
                                                .or_else(|| obj.get("summary"))
                                                .or_else(|| obj.get("description"))
                                                .or_else(|| obj.get("text"))
                                                .and_then(Value::as_str)
                                                .unwrap_or("")
                                                .trim();
                                            if !text.is_empty() {
                                                req.plan_steps.push(text.to_string());
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                    "requirement_constraint" => {
                        let status = val
                            .get("status")
                            .and_then(Value::as_str)
                            .unwrap_or("active");
                        if status != "active" {
                            continue;
                        }
                        let Some(req_id) = val.get("requirement_id").and_then(Value::as_str) else {
                            continue;
                        };
                        let statement = val
                            .get("statement")
                            .or_else(|| val.get("text"))
                            .or_else(|| val.get("rule"))
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .trim();
                        if !statement.is_empty() {
                            if let Some(req) = snap.requirements.get_mut(req_id) {
                                if !req.active_constraints.iter().any(|c| c == statement) {
                                    req.active_constraints.push(statement.to_string());
                                }
                            }
                        }
                    }
                    _ => {}
                }
            }
        }
    }

    snap
}

fn sqlite_readonly_immutable_uri(path: &Path) -> String {
    let raw = path.to_string_lossy();
    let mut encoded = String::with_capacity(raw.len() + 32);
    encoded.push_str("file:");
    for ch in raw.chars() {
        match ch {
            '%' => encoded.push_str("%25"),
            '?' => encoded.push_str("%3F"),
            '#' => encoded.push_str("%23"),
            _ => encoded.push(ch),
        }
    }
    encoded.push_str("?mode=ro&immutable=1");
    encoded
}

fn parse_string_vec(raw_json: &str) -> Vec<String> {
    if raw_json.trim().is_empty() {
        return Vec::new();
    }
    serde_json::from_str::<Vec<String>>(raw_json).unwrap_or_default()
}

fn json_string_vec(val: &Value, key: &str) -> Vec<String> {
    val.get(key)
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default()
}

fn parse_worktree_binding(key: &str, val: &Value) -> Option<PraxisWorktreeBinding> {
    let requirement_id = val.get("requirement_id")?.as_str()?.trim().to_string();
    let repository_id = val.get("repository_id")?.as_str()?.trim().to_string();
    let repo_path_str = val
        .get("repository_path")
        .or_else(|| val.get("path"))
        .and_then(Value::as_str)?
        .trim();
    if requirement_id.is_empty() || repository_id.is_empty() || repo_path_str.is_empty() {
        return None;
    }
    let repository_path = PathBuf::from(repo_path_str);
    let task_dir = val
        .get("path")
        .and_then(Value::as_str)
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            repository_path
                .parent()
                .map(Path::to_path_buf)
                .unwrap_or_else(|| repository_path.clone())
        });
    Some(PraxisWorktreeBinding {
        binding_id: val
            .get("binding_id")
            .and_then(Value::as_str)
            .unwrap_or(key)
            .to_string(),
        requirement_id,
        repository_id,
        repository_path,
        task_dir,
        branch: val
            .get("branch")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string),
        base_branch: val
            .get("base_branch")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string),
        base_revision: val
            .get("base_revision")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string),
        local_files: json_string_vec(val, "local_files"),
        forbidden_paths: json_string_vec(val, "forbidden_paths"),
        codegraph_status: val
            .get("codegraph_status")
            .and_then(Value::as_str)
            .map(str::to_string),
        display_slug: val
            .get("display_slug")
            .and_then(Value::as_str)
            .map(str::to_string),
        short_name_snapshot: val
            .get("short_name_snapshot")
            .and_then(Value::as_str)
            .map(str::to_string),
    })
}
