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

/// Resolve which manifest path to write for a workspace:
/// prefers existing `gitspace.toml`, falls back to existing `praxis.toml`,
/// and defaults to native `gitspace.toml` when neither exists yet.
pub fn resolve_manifest_write_path(ws_root: &Path) -> PathBuf {
    let native = ws_root.join("gitspace.toml");
    if native.is_file() {
        return native;
    }
    let legacy = ws_root.join("praxis.toml");
    if legacy.is_file() {
        return legacy;
    }
    native
}

/// Safely register a sub-repository into the workspace manifest (`gitspace.toml` or `praxis.toml`)
/// without disturbing existing comments or unrelated sections. Creates a minimal `gitspace.toml` if absent.
pub fn register_repo_in_manifest(ws_root: &Path, req: &RegisterRepoRequest) -> Result<()> {
    let id = req.id.trim();
    let rel_path = req.rel_path.trim();
    if id.is_empty() || rel_path.is_empty() {
        return Err(WorkspaceError::SafetyBlocked(
            "仓库 ID 与相对路径均不能为空".to_string(),
        ));
    }
    let manifest_path = resolve_manifest_write_path(ws_root);
    let manifest_name = manifest_path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("gitspace.toml");
    let mut existing = if manifest_path.is_file() {
        let cfg = WorkspaceConfig::load_from_dir(ws_root)?;
        if cfg
            .repositories
            .iter()
            .any(|r| r.id == id || r.rel_path == rel_path)
        {
            return Err(WorkspaceError::SafetyBlocked(format!(
                "仓库 '{id}' 或路径 '{rel_path}' 已存在于 {manifest_name}"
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
        message: format!("生成后的 {manifest_name} 校验失败：{e}"),
    })?;
    let tmp = manifest_path.with_extension("toml.tmp");
    fs::write(&tmp, existing)?;
    fs::rename(&tmp, &manifest_path)?;
    Ok(())
}

/// Remove a `[[systems.repositories]]` registration from the workspace manifest
/// (`gitspace.toml` or `praxis.toml`). Never deletes files on disk.
pub fn unregister_repo_from_manifest(ws_root: &Path, repo_id: &str) -> Result<bool> {
    let Some(manifest_path) = WorkspaceConfig::find_manifest_in_dir(ws_root) else {
        return Ok(false);
    };
    let manifest_name = manifest_path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("gitspace.toml");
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
        message: format!("移除后 {manifest_name} 校验失败：{e}"),
    })?;
    let tmp = manifest_path.with_extension("toml.tmp");
    fs::write(&tmp, next_raw)?;
    fs::rename(&tmp, &manifest_path)?;
    Ok(true)
}

/// Input parameters for initializing a native `gitspace.toml` aggregate workspace.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct InitWorkspaceRequest {
    pub workspace_id: Option<String>,
    pub workspace_name: Option<String>,
    #[serde(default)]
    pub domains: Vec<String>,
    /// Overwrite an existing `gitspace.toml` when true (never overwrites `praxis.toml`).
    #[serde(default)]
    pub force: bool,
    /// When true, also create `knowledge/` and `.worktrees/` directories.
    #[serde(default = "default_true_init")]
    pub create_dirs: bool,
}

fn default_true_init() -> bool {
    true
}

/// Outcome returned by `init_workspace_manifest`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InitWorkspaceOutcome {
    pub workspace_id: String,
    pub workspace_name: String,
    pub manifest_path: PathBuf,
    pub discovered_repos: Vec<String>,
    pub created_dirs: Vec<String>,
    pub message: String,
}

/// Initialize a native `gitspace.toml` manifest for a multi-repo directory by scanning its direct
/// child Git repositories and auto-detecting tech stack kinds and template branches.
pub fn init_workspace_manifest(
    ws_root: &Path,
    req: &InitWorkspaceRequest,
) -> Result<InitWorkspaceOutcome> {
    let root = fs::canonicalize(ws_root).unwrap_or_else(|_| ws_root.to_path_buf());
    if !root.is_dir() {
        return Err(WorkspaceError::NotFound(format!(
            "工作空间目录不存在：{}",
            root.display()
        )));
    }
    let manifest_path = root.join("gitspace.toml");
    if manifest_path.is_file() && !req.force {
        return Err(WorkspaceError::SafetyBlocked(format!(
            "已存在 {}（如需覆盖请显式传入 force=true）",
            manifest_path.display()
        )));
    }

    let ws_id = req
        .workspace_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| {
            root.file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("workspace")
                .to_string()
        });
    let ws_name = req
        .workspace_name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| format!("{ws_id} 开发工作空间"));

    let mut child_dirs: Vec<PathBuf> = fs::read_dir(&root)?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| {
            p.is_dir()
                && !p
                    .file_name()
                    .and_then(|s| s.to_str())
                    .map(|n| n.starts_with('.'))
                    .unwrap_or(true)
                && (p.join(".git").exists())
        })
        .collect();
    child_dirs.sort();

    let mut out = String::new();
    out.push_str("schema_version = 3\n\n");
    out.push_str("[workspace]\n");
    out.push_str(&format!("id = {}\n", toml_quote(&ws_id)));
    out.push_str(&format!("name = {}\n", toml_quote(&ws_name)));
    out.push_str("language = \"zh-CN\"\n");
    out.push_str("knowledge_root = \"knowledge\"\n");
    out.push_str("worktree_root = \".worktrees\"\n\n");
    out.push_str("[[systems]]\n");
    out.push_str(&format!("id = {}\n", toml_quote(&ws_id)));
    out.push_str(&format!("name = {}\n", toml_quote(&ws_name)));
    if !req.domains.is_empty() {
        let doms: Vec<String> = req.domains.iter().map(|d| toml_quote(d.trim())).collect();
        out.push_str(&format!("domains = [{}]\n", doms.join(", ")));
    }

    let mut discovered_repos = Vec::new();
    for repo_dir in &child_dirs {
        let rel = repo_dir
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("repo")
            .to_string();
        let kind = detect_repo_kind_for_init(repo_dir, &rel);
        let head_branch = crate::git_cmd::run_git(repo_dir, &["symbolic-ref", "--short", "HEAD"])
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "main".to_string());
        let has_local_branch = crate::git_cmd::run_git_status_ok(
            repo_dir,
            &["show-ref", "--verify", "--quiet", "refs/heads/local"],
        );
        let default_branch = if has_local_branch {
            "local".to_string()
        } else {
            head_branch.clone()
        };

        out.push_str("\n[[systems.repositories]]\n");
        out.push_str(&format!("id = {}\n", toml_quote(&rel)));
        out.push_str(&format!("name = {}\n", toml_quote(&rel)));
        out.push_str(&format!("kind = {}\n", toml_quote(kind)));
        out.push_str(&format!("path = {}\n", toml_quote(&rel)));
        out.push_str(&format!("default_branch = {}\n", toml_quote(&default_branch)));
        out.push_str(&format!(
            "template_branches = [{}]\n",
            toml_quote(&head_branch)
        ));
        if kind == "pnpm-web" || kind == "pnpm-uniapp" {
            out.push_str("worktree_setup_commands = [\"pnpm install --offline --frozen-lockfile\"]\n");
        }
        discovered_repos.push(rel);
    }

    let _: PraxisManifest = toml::from_str(&out).map_err(|e| WorkspaceError::Config {
        path: manifest_path.clone(),
        message: format!("生成后的 gitspace.toml 校验失败：{e}"),
    })?;
    let tmp = manifest_path.with_extension("toml.tmp");
    fs::write(&tmp, &out)?;
    fs::rename(&tmp, &manifest_path)?;

    let mut created_dirs = Vec::new();
    if req.create_dirs {
        for sub in ["knowledge", ".worktrees"] {
            let p = root.join(sub);
            if !p.exists() {
                fs::create_dir_all(&p)?;
                created_dirs.push(sub.to_string());
            }
        }
    }

    Ok(InitWorkspaceOutcome {
        workspace_id: ws_id,
        workspace_name: ws_name,
        manifest_path,
        discovered_repos: discovered_repos.clone(),
        created_dirs,
        message: format!(
            "已初始化原生 gitspace.toml，共自动纳管 {} 个子仓库",
            discovered_repos.len()
        ),
    })
}

fn detect_repo_kind_for_init(repo_dir: &Path, name: &str) -> &'static str {
    if name.eq_ignore_ascii_case("docs") {
        return "docs";
    }
    if repo_dir.join("pom.xml").is_file() {
        return "java-maven";
    }
    if repo_dir.join("Cargo.toml").is_file() {
        return "rust";
    }
    if repo_dir.join("src/pages.json").is_file() || repo_dir.join("pages.json").is_file() {
        return "pnpm-uniapp";
    }
    if repo_dir.join("pnpm-lock.yaml").is_file() {
        return "pnpm-web";
    }
    if repo_dir.join("package.json").is_file() {
        return "npm-web";
    }
    "git"
}

/// Operation mode for `manage_main_repo_guard_hooks`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GuardHookAction {
    Status,
    Install,
    Remove,
}

/// Per-repository result for main-repo pre-commit guard hook management.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GuardHookOutcome {
    pub repo_id: String,
    pub hook_path: PathBuf,
    pub installed: bool,
    pub skipped_custom_hooks_path: bool,
    pub message: String,
}

const GUARD_MARKER_START: &str = "# --- gitspace:main-repo-guard:start ---";
const GUARD_MARKER_END: &str = "# --- gitspace:main-repo-guard:end ---";

/// Inspect, install, or remove a non-destructive pre-commit guard in each repository's
/// `.git/hooks/pre-commit` that blocks accidental direct commits on the main repo's protected
/// template/release branches (while never blocking linked worktrees or `.worktrees/.templates/*`
/// and never clobbering `.husky`/custom `core.hooksPath`).
pub fn manage_main_repo_guard_hooks(
    ws: &WorkspaceConfig,
    action: GuardHookAction,
    repo_filter: Option<&str>,
) -> Result<Vec<GuardHookOutcome>> {
    let mut outcomes = Vec::new();
    for repo in &ws.repositories {
        if let Some(filter) = repo_filter {
            if repo.id != filter {
                continue;
            }
        }
        if !repo.abs_path.is_dir() {
            continue;
        }
        let custom_hooks_path = crate::git_cmd::run_git(&repo.abs_path, &["config", "core.hooksPath"])
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        let hooks_dir = repo.abs_path.join(".git").join("hooks");
        let hook_path = hooks_dir.join("pre-commit");
        if let Some(custom) = custom_hooks_path {
            outcomes.push(GuardHookOutcome {
                repo_id: repo.id.clone(),
                hook_path,
                installed: false,
                skipped_custom_hooks_path: true,
                message: format!(
                    "仓库已配置自定义 core.hooksPath={custom}，为避免覆盖现有钩子已跳过"
                ),
            });
            continue;
        }

        let existing = fs::read_to_string(&hook_path).unwrap_or_default();
        let has_guard =
            existing.contains(GUARD_MARKER_START) && existing.contains(GUARD_MARKER_END);

        match action {
            GuardHookAction::Status => {
                outcomes.push(GuardHookOutcome {
                    repo_id: repo.id.clone(),
                    hook_path,
                    installed: has_guard,
                    skipped_custom_hooks_path: false,
                    message: if has_guard {
                        "已启用主仓保护钩子".to_string()
                    } else {
                        "未安装主仓保护钩子".to_string()
                    },
                });
            }
            GuardHookAction::Install => {
                let mut protected: Vec<String> = Vec::new();
                for br in repo
                    .template_branches
                    .iter()
                    .chain(repo.release_branches.iter())
                {
                    if !protected.contains(br) {
                        protected.push(br.clone());
                    }
                }
                let guarded_list: String = protected
                    .iter()
                    .map(|br| format!("'{}'", br.replace('\'', "'\\''")))
                    .collect::<Vec<_>>()
                    .join("|");
                let guard_block = format!(
                    "{GUARD_MARKER_START}\n\
if [ \"${{GITSPACE_ALLOW_MAIN_COMMIT:-0}}\" != \"1\" ] && [ -d .git ]; then\n\
  _gs_br=$(git symbolic-ref --short HEAD 2>/dev/null || true)\n\
  case \"$_gs_br\" in\n\
    {patterns})\n\
      echo \"[GitSpace Guard] 禁止在主仓库受保护分支 ($_gs_br) 直接提交业务代码；请在隔离工作树开发，或显式设置 GITSPACE_ALLOW_MAIN_COMMIT=1。\" >&2\n\
      exit 1\n\
      ;;\n\
  esac\n\
fi\n\
{GUARD_MARKER_END}\n",
                    patterns = if guarded_list.is_empty() {
                        "__gitspace_none__".to_string()
                    } else {
                        guarded_list
                    }
                );

                let cleaned = strip_guard_block(&existing);
                let next_content = if cleaned.trim().is_empty() {
                    format!("#!/bin/sh\n{guard_block}")
                } else if let Some(first_nl) = cleaned.find('\n') {
                    if cleaned.starts_with("#!") {
                        format!(
                            "{}\n{guard_block}{}",
                            &cleaned[..first_nl],
                            &cleaned[first_nl + 1..]
                        )
                    } else {
                        format!("#!/bin/sh\n{guard_block}{cleaned}")
                    }
                } else if cleaned.starts_with("#!") {
                    format!("{cleaned}\n{guard_block}")
                } else {
                    format!("#!/bin/sh\n{guard_block}{cleaned}\n")
                };

                fs::create_dir_all(&hooks_dir)?;
                fs::write(&hook_path, next_content)?;
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    let mut perms = fs::metadata(&hook_path)?.permissions();
                    perms.set_mode(0o755);
                    fs::set_permissions(&hook_path, perms)?;
                }
                outcomes.push(GuardHookOutcome {
                    repo_id: repo.id.clone(),
                    hook_path,
                    installed: true,
                    skipped_custom_hooks_path: false,
                    message: "已安装主仓受保护分支防误提交钩子（支持 GITSPACE_ALLOW_MAIN_COMMIT=1 放行）".to_string(),
                });
            }
            GuardHookAction::Remove => {
                if has_guard {
                    let cleaned = strip_guard_block(&existing);
                    let only_shebang = cleaned
                        .lines()
                        .all(|l| l.trim().is_empty() || l.trim().starts_with("#!"));
                    if only_shebang {
                        let _ = fs::remove_file(&hook_path);
                    } else {
                        fs::write(&hook_path, cleaned)?;
                    }
                }
                outcomes.push(GuardHookOutcome {
                    repo_id: repo.id.clone(),
                    hook_path,
                    installed: false,
                    skipped_custom_hooks_path: false,
                    message: if has_guard {
                        "已卸载 GitSpace 主仓保护钩子".to_string()
                    } else {
                        "未安装，无需卸载".to_string()
                    },
                });
            }
        }
    }
    Ok(outcomes)
}

fn strip_guard_block(content: &str) -> String {
    let mut out = String::new();
    let mut skipping = false;
    for line in content.lines() {
        if line.trim() == GUARD_MARKER_START {
            skipping = true;
            continue;
        }
        if line.trim() == GUARD_MARKER_END {
            skipping = false;
            continue;
        }
        if !skipping {
            out.push_str(line);
            out.push('\n');
        }
    }
    out
}

fn toml_quote(s: &str) -> String {
    serde_json::to_string(s).unwrap_or_else(|_| format!("\"{}\"", s.replace('"', "\\\"")))
}
