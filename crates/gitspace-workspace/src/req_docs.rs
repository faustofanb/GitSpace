//! Generic, configurable requirement document discovery & safe preview reader.
//!
//! Works with native GitSpace workflow artifacts, workspace doc roots (`docs/`, `产出物/`,
//! `生成内容/`), worktree-local docs, and optional external workflow artifact adapters
//! (such as `.praxis/artifacts/{req_id}`). Zero hardcoded workflow dependency.

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::settings::RequirementDocConfig;

/// Semantic category for a discovered requirement document.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RequirementDocCategory {
    CodeChange,
    DatabaseMigration,
    TestReport,
    RequirementSpec,
    ContextPack,
    Other,
}

impl RequirementDocCategory {
    pub fn label_zh(self) -> &'static str {
        match self {
            Self::CodeChange => "变更说明",
            Self::DatabaseMigration => "数据库迁移",
            Self::TestReport => "测试报告",
            Self::RequirementSpec => "需求文档",
            Self::ContextPack => "上下文包",
            Self::Other => "关联文档",
        }
    }
}

/// One discovered document associated with a requirement task.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RequirementDocItem {
    /// Human-readable file name (e.g. `summary.md`).
    pub name: String,
    /// Path relative to workspace root (or display path).
    pub rel_path: String,
    /// Absolute path on disk.
    pub abs_path: PathBuf,
    /// Inferred document category for UI grouping & badges.
    pub category: RequirementDocCategory,
    /// File size in bytes.
    pub size_bytes: u64,
    /// Last modification timestamp (unix seconds).
    pub modified_unix: i64,
    /// Source root label (e.g. `需求产物`, `工作树`, `文档目录`).
    pub source_label: String,
}

fn infer_category(rel_path: &str, name: &str) -> RequirementDocCategory {
    let lower = format!("{}/{}", rel_path.to_lowercase(), name.to_lowercase());
    if lower.contains("database-migration")
        || lower.contains("migration")
        || lower.ends_with(".sql")
    {
        RequirementDocCategory::DatabaseMigration
    } else if lower.contains("test-report")
        || lower.contains("verify")
        || lower.contains("验收")
        || lower.contains("测试")
    {
        RequirementDocCategory::TestReport
    } else if lower.contains("code-change")
        || lower.contains("changelog")
        || lower.contains("变更")
    {
        RequirementDocCategory::CodeChange
    } else if lower.contains("上下文") || lower.contains("ctx-") || lower.contains("context") {
        RequirementDocCategory::ContextPack
    } else if lower.contains("req")
        || lower.contains("spec")
        || lower.contains("plan")
        || lower.contains("需求")
        || lower.contains("设计")
    {
        RequirementDocCategory::RequirementSpec
    } else {
        RequirementDocCategory::Other
    }
}

fn ext_allowed(path: &Path, allowed_exts: &[String]) -> bool {
    if allowed_exts.is_empty() {
        return true;
    }
    let Some(ext) = path.extension().and_then(|e| e.to_str()) else {
        return false;
    };
    let lower = ext.to_ascii_lowercase();
    allowed_exts
        .iter()
        .any(|a| a.trim().trim_start_matches('.').eq_ignore_ascii_case(&lower))
}

fn push_doc(
    ws_root: &Path,
    abs_path: PathBuf,
    source_label: &str,
    seen: &mut BTreeSet<PathBuf>,
    out: &mut Vec<RequirementDocItem>,
) {
    let canon = fs::canonicalize(&abs_path).unwrap_or_else(|_| abs_path.clone());
    if !seen.insert(canon) {
        return;
    }
    let Ok(meta) = fs::metadata(&abs_path) else {
        return;
    };
    if !meta.is_file() {
        return;
    }
    let name = abs_path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("doc")
        .to_string();
    let rel_path = abs_path
        .strip_prefix(ws_root)
        .map(|p| p.to_string_lossy().replace('\\', "/"))
        .unwrap_or_else(|_| abs_path.to_string_lossy().to_string());
    let modified_unix = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    let category = infer_category(&rel_path, &name);
    out.push(RequirementDocItem {
        name,
        rel_path,
        abs_path,
        category,
        size_bytes: meta.len(),
        modified_unix,
        source_label: source_label.to_string(),
    });
}

fn collect_recursive(
    ws_root: &Path,
    dir: &Path,
    max_depth: usize,
    allowed_exts: &[String],
    filter_token: Option<&str>,
    source_label: &str,
    seen: &mut BTreeSet<PathBuf>,
    out: &mut Vec<RequirementDocItem>,
    cap: usize,
) {
    if out.len() >= cap || !dir.is_dir() {
        return;
    }
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let mut paths: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
    paths.sort();
    for p in paths {
        if out.len() >= cap {
            break;
        }
        let Some(fname) = p.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if fname.starts_with('.') || fname == "node_modules" || fname == "target" {
            continue;
        }
        if p.is_dir() {
            if max_depth > 0 {
                // If this directory itself matches the requirement token, collect everything under it!
                let dir_matches = filter_token
                    .map(|tok| fname.to_lowercase().contains(&tok.to_lowercase()))
                    .unwrap_or(false);
                let next_filter = if dir_matches { None } else { filter_token };
                collect_recursive(
                    ws_root,
                    &p,
                    max_depth - 1,
                    allowed_exts,
                    next_filter,
                    source_label,
                    seen,
                    out,
                    cap,
                );
            }
        } else if p.is_file() && ext_allowed(&p, allowed_exts) {
            let matched = match filter_token {
                None => true,
                Some(tok) => {
                    let lower_tok = tok.to_lowercase();
                    fname.to_lowercase().contains(&lower_tok)
                }
            };
            if matched {
                push_doc(ws_root, p, source_label, seen, out);
            }
        }
    }
}

/// Discover all documents associated with `req_id` under `workspace_root` using user-configured rules.
///
/// Supports:
/// - `{req_id}` template substitution in `config.search_roots` (collects all matching files inside that directory)
/// - Plain workspace doc roots (finds subdirectories or files whose name contains `req_id`)
/// - Optional registered artifact relative paths (`registered_rel_paths`)
/// - Optional task worktree parent folder docs (`task_dir`)
pub fn discover_requirement_docs(
    workspace_root: &Path,
    req_id: &str,
    task_dir: Option<&Path>,
    registered_rel_paths: &[String],
    config: &RequirementDocConfig,
) -> Vec<RequirementDocItem> {
    if !config.enabled || req_id.trim().is_empty() {
        return Vec::new();
    }

    let ws_root = fs::canonicalize(workspace_root).unwrap_or_else(|_| workspace_root.to_path_buf());
    let mut seen: BTreeSet<PathBuf> = BTreeSet::new();
    let mut out: Vec<RequirementDocItem> = Vec::new();
    let cap = 120usize;

    // 1. Explicitly registered artifact paths from workflow store (highest fidelity).
    for rel in registered_rel_paths {
        let trimmed = rel.trim();
        if trimmed.is_empty() {
            continue;
        }
        let candidate = Path::new(trimmed);
        let abs = if candidate.is_absolute() {
            candidate.to_path_buf()
        } else {
            ws_root.join(candidate)
        };
        if abs.is_file() {
            push_doc(&ws_root, abs, "工作流产物", &mut seen, &mut out);
        } else if abs.is_dir() {
            collect_recursive(
                &ws_root,
                &abs,
                3,
                &config.extensions,
                None,
                "工作流产物",
                &mut seen,
                &mut out,
                cap,
            );
        }
    }

    // 2. Configured document search roots (supports `{req_id}` interpolation).
    for pattern in &config.search_roots {
        let trimmed = pattern.trim();
        if trimmed.is_empty() {
            continue;
        }
        if trimmed.contains("{req_id}") {
            let expanded = trimmed.replace("{req_id}", req_id);
            let target = ws_root.join(&expanded);
            if target.is_dir() {
                collect_recursive(
                    &ws_root,
                    &target,
                    3,
                    &config.extensions,
                    None,
                    "需求目录",
                    &mut seen,
                    &mut out,
                    cap,
                );
            } else if target.is_file() && ext_allowed(&target, &config.extensions) {
                push_doc(&ws_root, target, "需求目录", &mut seen, &mut out);
            }
        } else {
            let root = ws_root.join(trimmed);
            if root.is_dir() {
                // Direct `<root>/<req_id>` match first.
                let direct = root.join(req_id);
                if direct.is_dir() {
                    collect_recursive(
                        &ws_root,
                        &direct,
                        3,
                        &config.extensions,
                        None,
                        "文档目录",
                        &mut seen,
                        &mut out,
                        cap,
                    );
                }
                // Then match any file or folder mentioning `req_id` up to 3 levels deep.
                collect_recursive(
                    &ws_root,
                    &root,
                    3,
                    &config.extensions,
                    Some(req_id),
                    "文档目录",
                    &mut seen,
                    &mut out,
                    cap,
                );
            }
        }
    }

    // 3. Optional docs placed directly inside the task's worktree container folder.
    if config.include_worktree_docs {
        if let Some(tdir) = task_dir {
            if tdir.is_dir() {
                if let Ok(entries) = fs::read_dir(tdir) {
                    for entry in entries.flatten() {
                        let p = entry.path();
                        if p.is_file() && ext_allowed(&p, &config.extensions) {
                            push_doc(&ws_root, p, "工作树目录", &mut seen, &mut out);
                        }
                    }
                }
            }
        }
    }

    // Sort human-readable docs (.md/.sql/.txt) ahead of raw data files, then newest first.
    let ext_rank = |p: &Path| -> u8 {
        match p
            .extension()
            .and_then(|e| e.to_str())
            .map(|e| e.to_ascii_lowercase())
            .as_deref()
        {
            Some("md") => 0,
            Some("sql") => 1,
            Some("txt") => 2,
            Some("yaml" | "yml" | "toml") => 3,
            _ => 4,
        }
    };
    out.sort_by(|a, b| {
        ext_rank(&a.abs_path)
            .cmp(&ext_rank(&b.abs_path))
            .then_with(|| b.modified_unix.cmp(&a.modified_unix))
            .then_with(|| a.rel_path.cmp(&b.rel_path))
    });
    out
}

/// Safely read a UTF-8 preview of a requirement document (capped at `max_bytes` to stay instant).
pub fn read_requirement_doc_preview(path: &Path, max_bytes: usize) -> std::io::Result<(String, bool)> {
    let raw = fs::read(path)?;
    let truncated = raw.len() > max_bytes;
    let slice = if truncated { &raw[..max_bytes] } else { &raw[..] };
    let text = String::from_utf8_lossy(slice).to_string();
    Ok((text, truncated))
}
