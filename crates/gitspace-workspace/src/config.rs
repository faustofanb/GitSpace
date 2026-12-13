//! Native parser for `praxis.toml` (schema_version = 3) and sibling workspace discovery.

use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::error::{Result, WorkspaceError};

/// Top-level `praxis.toml` document.
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct PraxisManifest {
    #[serde(default)]
    pub schema_version: u32,
    pub workspace: WorkspaceMeta,
    #[serde(default)]
    pub systems: Vec<SystemConfig>,
}

/// Workspace-level metadata section in `praxis.toml`.
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct WorkspaceMeta {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub language: Option<String>,
    #[serde(default = "default_worktree_root")]
    pub worktree_root: String,
    #[serde(default)]
    pub state_root: Option<String>,
    #[serde(default)]
    pub knowledge_root: Option<String>,
}

fn default_worktree_root() -> String {
    ".worktrees".to_string()
}

/// A logical system grouping one or more repositories in `praxis.toml`.
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct SystemConfig {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub domains: Vec<String>,
    #[serde(default)]
    pub repositories: Vec<RepoConfig>,
}

/// Single repository definition within a system.
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct RepoConfig {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub kind: String,
    /// Path relative to the workspace root directory.
    pub path: String,
    /// Local development template branch (e.g. `auto/local`, `local`, `station/local`).
    #[serde(default)]
    pub default_branch: Option<String>,
    /// Upstream integration / template branches (e.g. `auto/test`, `haomei/develop`).
    #[serde(default)]
    pub template_branches: Vec<String>,
    /// Production / customer release branches (e.g. `auto/th/prod`, `auto/wj/prod`).
    #[serde(default)]
    pub release_branches: Vec<String>,
    /// Local-only configuration files whose diffs should be filtered out during review.
    #[serde(default)]
    pub local_files: Vec<String>,
    #[serde(default)]
    pub worktree_setup_commands: Vec<String>,
    #[serde(default)]
    pub typecheck_commands: Vec<String>,
}

/// Resolved workspace ready for runtime inspection.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorkspaceConfig {
    pub id: String,
    pub name: String,
    pub root_dir: PathBuf,
    pub worktree_root: PathBuf,
    pub manifest_path: Option<PathBuf>,
    #[serde(default)]
    pub domains: Vec<String>,
    pub repositories: Vec<ResolvedRepoConfig>,
}

/// Repository config enriched with resolved absolute paths.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ResolvedRepoConfig {
    pub system_id: String,
    pub id: String,
    pub name: String,
    pub kind: String,
    pub rel_path: String,
    pub abs_path: PathBuf,
    /// Expected local template worktree directory: `<worktree_root>/.templates/<repo_id>`.
    pub template_worktree_path: PathBuf,
    pub default_branch: Option<String>,
    pub template_branches: Vec<String>,
    pub release_branches: Vec<String>,
    pub local_files: Vec<String>,
    #[serde(default)]
    pub worktree_setup_commands: Vec<String>,
    pub typecheck_commands: Vec<String>,
}

impl WorkspaceConfig {
    /// Locate the workspace manifest file: prefers native `gitspace.toml`, falling back
    /// seamlessly to legacy `praxis.toml` when present.
    pub fn find_manifest_in_dir(root_dir: &Path) -> Option<PathBuf> {
        let native = root_dir.join("gitspace.toml");
        if native.is_file() {
            return Some(native);
        }
        let legacy = root_dir.join("praxis.toml");
        if legacy.is_file() {
            return Some(legacy);
        }
        None
    }

    /// Load a workspace from a directory containing `gitspace.toml` or `praxis.toml`,
    /// or fall back to scanning direct child Git repositories if no manifest exists.
    pub fn load_from_dir(root_dir: impl AsRef<Path>) -> Result<Self> {
        let root_dir = fs::canonicalize(root_dir.as_ref())
            .unwrap_or_else(|_| root_dir.as_ref().to_path_buf());
        if let Some(manifest_path) = Self::find_manifest_in_dir(&root_dir) {
            Self::load_from_manifest(&root_dir, &manifest_path)
        } else {
            Self::discover_plain_workspace(&root_dir)
        }
    }

    fn load_from_manifest(root_dir: &Path, manifest_path: &Path) -> Result<Self> {
        let raw = fs::read_to_string(manifest_path).map_err(|e| WorkspaceError::Config {
            path: manifest_path.to_path_buf(),
            message: e.to_string(),
        })?;
        let parsed: PraxisManifest =
            toml::from_str(&raw).map_err(|e| WorkspaceError::Config {
                path: manifest_path.to_path_buf(),
                message: e.to_string(),
            })?;

        let worktree_root = root_dir.join(&parsed.workspace.worktree_root);
        let mut repositories = Vec::new();
        let mut domains = Vec::new();
        for sys in &parsed.systems {
            for d in &sys.domains {
                if !domains.contains(d) {
                    domains.push(d.clone());
                }
            }
            for repo in &sys.repositories {
                let abs_path = root_dir.join(&repo.path);
                let template_worktree_path = worktree_root.join(".templates").join(&repo.id);
                repositories.push(ResolvedRepoConfig {
                    system_id: sys.id.clone(),
                    id: repo.id.clone(),
                    name: repo.name.clone(),
                    kind: repo.kind.clone(),
                    rel_path: repo.path.clone(),
                    abs_path,
                    template_worktree_path,
                    default_branch: repo.default_branch.clone(),
                    template_branches: repo.template_branches.clone(),
                    release_branches: repo.release_branches.clone(),
                    local_files: repo.local_files.clone(),
                    worktree_setup_commands: repo.worktree_setup_commands.clone(),
                    typecheck_commands: repo.typecheck_commands.clone(),
                });
            }
        }

        Ok(Self {
            id: parsed.workspace.id,
            name: parsed.workspace.name,
            root_dir: root_dir.to_path_buf(),
            worktree_root,
            manifest_path: Some(manifest_path.to_path_buf()),
            domains,
            repositories,
        })
    }

    /// Fallback loader for a plain directory containing multiple Git repositories.
    fn discover_plain_workspace(root_dir: &Path) -> Result<Self> {
        let id = root_dir
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("workspace")
            .to_string();
        let worktree_root = root_dir.join(".worktrees");
        let mut repositories = Vec::new();

        if let Ok(entries) = fs::read_dir(root_dir) {
            let mut dirs: Vec<PathBuf> = entries
                .flatten()
                .map(|e| e.path())
                .filter(|p| p.is_dir() && p.join(".git").exists())
                .collect();
            dirs.sort();
            for abs_path in dirs {
                let name = abs_path
                    .file_name()
                    .and_then(|s| s.to_str())
                    .unwrap_or("repo")
                    .to_string();
                repositories.push(ResolvedRepoConfig {
                    system_id: id.clone(),
                    id: name.clone(),
                    name: name.clone(),
                    kind: "git".to_string(),
                    rel_path: name.clone(),
                    abs_path,
                    template_worktree_path: worktree_root.join(".templates").join(&name),
                    default_branch: None,
                    template_branches: Vec::new(),
                    release_branches: Vec::new(),
                    local_files: Vec::new(),
                    worktree_setup_commands: Vec::new(),
                    typecheck_commands: Vec::new(),
                });
            }
        }

        Ok(Self {
            id: id.clone(),
            name: id,
            root_dir: root_dir.to_path_buf(),
            worktree_root,
            manifest_path: None,
            domains: Vec::new(),
            repositories,
        })
    }

    /// Return true if `dir` is an aggregate workspace root (either has `gitspace.toml` /
    /// `praxis.toml` or is a non-git directory whose immediate children include at least one Git repo).
    pub fn is_aggregate_workspace_dir(dir: &Path) -> bool {
        if !dir.is_dir() {
            return false;
        }
        if Self::find_manifest_in_dir(dir).is_some() {
            return true;
        }
        if dir.join(".git").exists() {
            return false;
        }
        fs::read_dir(dir)
            .ok()
            .map(|mut it| {
                it.any(|entry| {
                    entry.ok().is_some_and(|e| {
                        let p = e.path();
                        let name = e.file_name();
                        let s = name.to_string_lossy();
                        !s.starts_with('.')
                            && s != "node_modules"
                            && s != "target"
                            && p.is_dir()
                            && p.join(".git").exists()
                    })
                })
            })
            .unwrap_or(false)
    }

    /// Return all existing child repository absolute paths in configured order.
    pub fn existing_repo_paths(&self) -> Vec<PathBuf> {
        self.repositories
            .iter()
            .filter(|r| r.abs_path.is_dir() && r.abs_path.join(".git").exists())
            .map(|r| r.abs_path.clone())
            .collect()
    }

    /// Look up a configured repository by its short `id` (e.g. `backend`, `web`) or directory name.
    pub fn find_repo(&self, repo_id_or_path: &str) -> Option<&ResolvedRepoConfig> {
        self.repositories
            .iter()
            .find(|r| r.id == repo_id_or_path || r.rel_path == repo_id_or_path)
    }
}

/// Discover all workspaces under a parent container directory (e.g. `../project/ifc`).
/// Any direct child directory containing `praxis.toml` is loaded as a workspace.
pub fn discover_workspaces(parent_dir: impl AsRef<Path>) -> Result<Vec<WorkspaceConfig>> {
    let parent = parent_dir.as_ref();
    if WorkspaceConfig::find_manifest_in_dir(parent).is_some() {
        return Ok(vec![WorkspaceConfig::load_from_dir(parent)?]);
    }

    let mut workspaces = Vec::new();
    let entries = fs::read_dir(parent)?;
    let mut dirs: Vec<PathBuf> = entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            let not_hidden = p
                .file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| !n.starts_with('.'));
            not_hidden
                && p.is_dir()
                && (WorkspaceConfig::find_manifest_in_dir(p).is_some()
                    || WorkspaceConfig::is_aggregate_workspace_dir(p))
        })
        .collect();
    dirs.sort();

    for dir in dirs {
        if let Ok(ws) = WorkspaceConfig::load_from_dir(&dir) {
            workspaces.push(ws);
        }
    }
    Ok(workspaces)
}

/// Request to register a sub-repository in `praxis.toml`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RegisterRepoRequest {
    pub id: String,
    pub name: String,
    pub kind: String,
    pub rel_path: String,
    pub default_branch: Option<String>,
    pub template_branches: Vec<String>,
    pub release_branches: Vec<String>,
}

/// Safely register a sub-repository into `<ws_root>/praxis.toml` without disturbing
/// existing comments or unrelated sections. Creates a minimal `praxis.toml` if absent.
pub fn register_repo_in_manifest(ws_root: &Path, req: &RegisterRepoRequest) -> Result<()> {
    let id = req.id.trim();
    let rel_path = req.rel_path.trim();
    if id.is_empty() || rel_path.is_empty() {
        return Err(WorkspaceError::SafetyBlocked(
            "仓库 ID 与相对路径均不能为空".to_string(),
        ));
    }
    let manifest_path = ws_root.join("praxis.toml");
    let mut existing = if manifest_path.is_file() {
        let cfg = WorkspaceConfig::load_from_dir(ws_root)?;
        if cfg
            .repositories
            .iter()
            .any(|r| r.id == id || r.rel_path == rel_path)
        {
            return Err(WorkspaceError::SafetyBlocked(format!(
                "仓库 '{id}' 或路径 '{rel_path}' 已存在于 praxis.toml"
            )));
        }
        fs::read_to_string(&manifest_path)?
    } else {
        let ws_id = ws_root
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("workspace");
        format!(
            "schema_version = 3\n\n[workspace]\nid = \"{ws_id}\"\nname = \"{ws_id}\"\nworktree_root = \".worktrees\"\n\n[[systems]]\nid = \"{ws_id}\"\nname = \"{ws_id}\"\n"
        )
    };

    let name = if req.name.trim().is_empty() {
        id
    } else {
        req.name.trim()
    };
    let kind = if req.kind.trim().is_empty() {
        "git"
    } else {
        req.kind.trim()
    };

    let mut block = String::new();
    if !existing.ends_with('\n') {
        block.push('\n');
    }
    block.push_str("\n[[systems.repositories]]\n");
    block.push_str(&format!("id = {}\n", toml_quote(id)));
    block.push_str(&format!("name = {}\n", toml_quote(name)));
    block.push_str(&format!("kind = {}\n", toml_quote(kind)));
    block.push_str(&format!("path = {}\n", toml_quote(rel_path)));
    if let Some(ref db) = req.default_branch.as_deref().filter(|s| !s.trim().is_empty()) {
        block.push_str(&format!("default_branch = {}\n", toml_quote(db.trim())));
    }
    if !req.template_branches.is_empty() {
        let arr: Vec<String> = req
            .template_branches
            .iter()
            .map(|s| toml_quote(s.trim()))
            .collect();
        block.push_str(&format!("template_branches = [{}]\n", arr.join(", ")));
    }
    if !req.release_branches.is_empty() {
        let arr: Vec<String> = req
            .release_branches
            .iter()
            .map(|s| toml_quote(s.trim()))
            .collect();
        block.push_str(&format!("release_branches = [{}]\n", arr.join(", ")));
    }

    existing.push_str(&block);
    // Validate TOML before overwriting
    let _: PraxisManifest = toml::from_str(&existing).map_err(|e| WorkspaceError::Config {
        path: manifest_path.clone(),
        message: format!("生成后的 praxis.toml 校验失败：{e}"),
    })?;
    let tmp = manifest_path.with_extension("toml.tmp");
    fs::write(&tmp, existing)?;
    fs::rename(&tmp, &manifest_path)?;
    Ok(())
}

/// Remove a `[[systems.repositories]]` registration from `praxis.toml` (never deletes files on disk).
pub fn unregister_repo_from_manifest(ws_root: &Path, repo_id: &str) -> Result<bool> {
    let manifest_path = ws_root.join("praxis.toml");
    if !manifest_path.is_file() {
        return Ok(false);
    }
    let raw = fs::read_to_string(&manifest_path)?;
    let lines: Vec<&str> = raw.lines().collect();
    let mut header_indices: Vec<usize> = Vec::new();
    for (idx, line) in lines.iter().enumerate() {
        let trimmed = line.trim();
        if trimmed.starts_with('[') && !trimmed.starts_with('#') {
            header_indices.push(idx);
        }
    }
    let mut remove_range: Option<(usize, usize)> = None;
    for (h_pos, &start) in header_indices.iter().enumerate() {
        if lines[start].trim() != "[[systems.repositories]]" {
            continue;
        }
        let end = header_indices
            .get(h_pos + 1)
            .copied()
            .unwrap_or(lines.len());
        let id_match = lines[start..end].iter().any(|l| {
            let t = l.trim();
            if let Some(rest) = t.strip_prefix("id") {
                let rest = rest.trim_start();
                if let Some(val) = rest.strip_prefix('=') {
                    let unquoted = val.trim().trim_matches('"').trim_matches('\'');
                    return unquoted == repo_id;
                }
            }
            false
        });
        if id_match {
            let adj_start = if start > 0 && lines[start - 1].trim().is_empty() {
                start - 1
            } else {
                start
            };
            remove_range = Some((adj_start, end));
            break;
        }
    }
    let Some((start, end)) = remove_range else {
        return Ok(false);
    };
    let mut out_lines = Vec::with_capacity(lines.len());
    out_lines.extend_from_slice(&lines[..start]);
    out_lines.extend_from_slice(&lines[end..]);
    let mut next_raw = out_lines.join("\n");
    if !next_raw.ends_with('\n') {
        next_raw.push('\n');
    }
    let _: PraxisManifest = toml::from_str(&next_raw).map_err(|e| WorkspaceError::Config {
        path: manifest_path.clone(),
        message: format!("移除后 praxis.toml 校验失败：{e}"),
    })?;
    let tmp = manifest_path.with_extension("toml.tmp");
    fs::write(&tmp, next_raw)?;
    fs::rename(&tmp, &manifest_path)?;
    Ok(true)
}

fn toml_quote(s: &str) -> String {
    serde_json::to_string(s).unwrap_or_else(|_| format!("\"{}\"", s.replace('"', "\\\"")))
}
