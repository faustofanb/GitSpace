//! Persistent, flexible user configuration for GitSpace (`config.json`).

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// Pull strategy used by single-repo and batch-workspace pull actions.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum PullMode {
    #[default]
    FfOnly,
    Rebase,
    Merge,
}

impl PullMode {
    pub fn label_zh(self) -> &'static str {
        match self {
            Self::FfOnly => "仅快进 (ff-only)",
            Self::Rebase => "变基拉取 (rebase)",
            Self::Merge => "合并拉取 (merge)",
        }
    }

    pub fn next(self) -> Self {
        match self {
            Self::FfOnly => Self::Rebase,
            Self::Rebase => Self::Merge,
            Self::Merge => Self::FfOnly,
        }
    }
}

/// Default layout preference for the AI Review diff pane.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum DefaultDiffLayout {
    #[default]
    Split,
    Inline,
}

impl DefaultDiffLayout {
    pub fn label_zh(self) -> &'static str {
        match self {
            Self::Split => "左右分栏",
            Self::Inline => "上下行内",
        }
    }
}

/// File list grouping mode in the AI Review view.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum FileListGrouping {
    #[default]
    RiskBucket,
    ByRepo,
    FlatPath,
}

impl FileListGrouping {
    pub fn label_zh(self) -> &'static str {
        match self {
            Self::RiskBucket => "风险分级",
            Self::ByRepo => "按仓库",
            Self::FlatPath => "平铺路径",
        }
    }
}

/// Strategy used to aggregate linked worktrees across repositories into reviewable requirement tasks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum TaskAggregationMode {
    /// Prefer live Praxis requirement & worktree bindings from `.praxis/workspace.db`,
    /// and optionally fall back to directory / branch naming rules for unbound worktrees.
    #[default]
    PraxisFirst,
    /// Only aggregate worktrees linked to existing Praxis requirement items.
    PraxisOnly,
    /// Group worktrees by their directory folder name under `.worktrees/`.
    WorktreeDir,
    /// Group worktrees by their checked-out branch name prefix and delimiter.
    BranchPattern,
}

impl TaskAggregationMode {
    pub fn label_zh(self) -> &'static str {
        match self {
            Self::PraxisFirst => "Praxis 需求优先（目录回退）",
            Self::PraxisOnly => "仅按 Praxis 需求项聚合",
            Self::WorktreeDir => "按工作树目录规则聚合",
            Self::BranchPattern => "按分支名规则聚合",
        }
    }

    pub fn short_label_zh(self) -> &'static str {
        match self {
            Self::PraxisFirst => "Praxis 优先",
            Self::PraxisOnly => "仅 Praxis",
            Self::WorktreeDir => "目录规则",
            Self::BranchPattern => "分支规则",
        }
    }

    pub fn next(self) -> Self {
        match self {
            Self::PraxisFirst => Self::PraxisOnly,
            Self::PraxisOnly => Self::WorktreeDir,
            Self::WorktreeDir => Self::BranchPattern,
            Self::BranchPattern => Self::PraxisFirst,
        }
    }
}

/// Configurable rule controlling how cross-repo worktrees are grouped into requirement review units.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct TaskAggregationRule {
    pub mode: TaskAggregationMode,
    /// Path to Praxis SQLite DB relative to workspace root (default `.praxis/workspace.db`).
    pub praxis_db_rel_path: String,
    /// Praxis requirement statuses to include. Empty = all non-cancelled statuses.
    pub praxis_include_statuses: Vec<String>,
    /// Branch prefix stripped when matching branch-based rules (e.g. `praxis/`).
    pub branch_prefix: String,
    /// Delimiter separating requirement ID and human-readable title (e.g. `__`).
    pub id_delimiter: String,
    /// Optional requirement ID prefix filter (e.g. `REQ-`); empty disables prefix filtering.
    pub req_id_prefix: String,
    /// Include task groups whose linked worktrees have 0 uncommitted files (useful for committed branch review).
    pub include_clean_worktrees: bool,
    /// In `PraxisFirst` mode, also show worktrees that are not bound in `.praxis/workspace.db`.
    pub include_unbound_worktrees: bool,
}

impl Default for TaskAggregationRule {
    fn default() -> Self {
        Self {
            mode: TaskAggregationMode::PraxisFirst,
            praxis_db_rel_path: ".praxis/workspace.db".to_string(),
            praxis_include_statuses: Vec::new(),
            branch_prefix: "praxis/".to_string(),
            id_delimiter: "__".to_string(),
            req_id_prefix: "REQ-".to_string(),
            include_clean_worktrees: true,
            include_unbound_worktrees: true,
        }
    }
}

/// Configurable branch visibility & pinning rules (Fork & IntelliJ IDEA Branches parity).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct BranchVisibilityRule {
    /// Pinned favorite branches keyed by `"<workspace_id>/<repo_id>"`.
    pub pinned_branches: BTreeMap<String, Vec<String>>,
    /// Explicitly hidden exact branch names keyed by `"<workspace_id>/<repo_id>"`.
    pub hidden_branches: BTreeMap<String, Vec<String>>,
    /// Branch prefixes hidden across repos (e.g. `"archive/"`, `"legacy/"`).
    pub hidden_prefixes: Vec<String>,
    /// Remote names hidden across repos (e.g. `"upstream-old"`).
    pub hidden_remotes: Vec<String>,
    /// Group branches by slash prefix (`praxis/`, `feat/`, `app/`) like Fork & IDEA.
    pub group_by_prefix: bool,
    /// Default filter: only show branches authored/committed by current Git user.
    pub default_only_mine: bool,
    /// Default filter: only show branches active within last N days (`None` = unlimited).
    pub default_active_days: Option<u32>,
}

impl Default for BranchVisibilityRule {
    fn default() -> Self {
        Self {
            pinned_branches: BTreeMap::new(),
            hidden_branches: BTreeMap::new(),
            hidden_prefixes: Vec::new(),
            hidden_remotes: Vec::new(),
            group_by_prefix: true,
            default_only_mine: false,
            default_active_days: None,
        }
    }
}

impl BranchVisibilityRule {
    pub fn repo_key(workspace_id: &str, repo_id: &str) -> String {
        format!("{workspace_id}/{repo_id}")
    }

    pub fn is_pinned(&self, repo_key: &str, branch: &str) -> bool {
        self.pinned_branches
            .get(repo_key)
            .is_some_and(|list| list.iter().any(|b| b == branch))
    }

    pub fn toggle_pin(&mut self, repo_key: &str, branch: &str) -> bool {
        let list = self
            .pinned_branches
            .entry(repo_key.to_string())
            .or_default();
        if let Some(pos) = list.iter().position(|b| b == branch) {
            list.remove(pos);
            false
        } else {
            list.push(branch.to_string());
            true
        }
    }

    pub fn is_hidden_exact(&self, repo_key: &str, branch: &str) -> bool {
        self.hidden_branches
            .get(repo_key)
            .is_some_and(|list| list.iter().any(|b| b == branch))
    }

    pub fn toggle_hide_branch(&mut self, repo_key: &str, branch: &str) -> bool {
        let list = self
            .hidden_branches
            .entry(repo_key.to_string())
            .or_default();
        if let Some(pos) = list.iter().position(|b| b == branch) {
            list.remove(pos);
            false
        } else {
            list.push(branch.to_string());
            true
        }
    }

    pub fn add_hidden_prefix(&mut self, prefix: &str) -> bool {
        let trimmed = prefix.trim();
        if trimmed.is_empty() || self.hidden_prefixes.iter().any(|p| p == trimmed) {
            return false;
        }
        self.hidden_prefixes.push(trimmed.to_string());
        true
    }

    pub fn remove_hidden_prefix(&mut self, prefix: &str) -> bool {
        if let Some(pos) = self.hidden_prefixes.iter().position(|p| p == prefix) {
            self.hidden_prefixes.remove(pos);
            true
        } else {
            false
        }
    }

    /// Returns true if a branch should be hidden by explicit branch, prefix, or remote rules.
    pub fn matches_hidden_rule(&self, repo_key: &str, branch: &str, is_remote: bool) -> bool {
        if self.is_hidden_exact(repo_key, branch) {
            return true;
        }
        if is_remote {
            if let Some((remote, rest)) = branch.split_once('/') {
                if self.hidden_remotes.iter().any(|r| r == remote) {
                    return true;
                }
                if self
                    .hidden_prefixes
                    .iter()
                    .any(|p| !p.is_empty() && (rest.starts_with(p) || branch.starts_with(p)))
                {
                    return true;
                }
            }
        }
        self.hidden_prefixes
            .iter()
            .any(|p| !p.is_empty() && branch.starts_with(p))
    }
}

/// Full user-editable GitSpace configuration persisted as JSON.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct GitSpaceSettings {
    /// Root directories to scan for multi-repo workspaces (e.g. `.../project/ifc`).
    pub workspace_roots: Vec<PathBuf>,
    /// Custom Git executable path (empty = auto-detect Homebrew git then PATH).
    pub git_binary: String,
    /// Preferred external Git GUI fallback app (macOS app name, e.g. `Fork`).
    pub external_git_app: String,
    /// Preferred external IDE/editor app (macOS app name or `.app`/binary path, e.g. `winc`, `/Applications/winc.app`).
    pub external_editor_app: String,
    /// Optional backup/heavyweight IDE app (e.g. `IntelliJ IDEA`), shown as a secondary choice in context menus.
    pub backup_editor_app: String,
    /// Optional per-repo-kind default editor overrides (e.g. `java-maven` -> `IntelliJ IDEA`, `pnpm-uniapp` -> `HBuilderX`).
    pub repo_kind_editors: BTreeMap<String, String>,
    /// Optional pinned local applications shown first in "用本机软件打开" menus.
    pub favorite_open_apps: Vec<String>,
    /// Configurable requirement & worktree aggregation rule.
    pub aggregation_rule: TaskAggregationRule,
    /// Configurable branch pinning & conditional show/hide rules.
    pub branch_visibility: BranchVisibilityRule,
    /// Default Pull mode for single and batch pulls.
    pub pull_mode: PullMode,
    /// Auto-hide remote branches belonging to other customers on shared remotes.
    pub hide_other_customer_remotes: bool,
    /// Auto-hide already-merged `praxis/*` branches in sidebar.
    pub hide_merged_task_branches: bool,
    /// Extra remote branch filter whitelist keywords (comma-separated in UI).
    pub remote_whitelist_keywords: Vec<String>,
    /// Protected branch names/prefixes that conditional cleanup will NEVER delete.
    pub protected_branches: Vec<String>,
    /// Default Diff layout (`Split` matches Fork side-by-side habit).
    pub default_diff_layout: DefaultDiffLayout,
    /// Default file list grouping.
    pub default_file_grouping: FileListGrouping,
    /// Render the AI review file list as a collapsible hierarchical directory tree.
    pub review_tree_view: bool,
    /// Compact single-child empty intermediate directories (IDEA/VS Code `compactFolders` style).
    pub review_compact_empty_dirs: bool,
    /// Use Difftastic structural diff by default.
    pub default_difftastic: bool,
    /// Exclude `local_files` (like `.env.development`) from review diffs by default.
    pub exclude_local_files: bool,
    /// Default age threshold (days) in conditional worktree/branch cleanup.
    pub cleanup_default_days: u32,
    /// Default branch prefix filter in conditional cleanup.
    pub cleanup_branch_prefix: String,
    /// Copy `local_files` from local template when creating a new worktree.
    pub copy_local_files_on_worktree_create: bool,
    /// Extra high-risk code keywords highlighted during AI code review.
    pub extra_risk_keywords: Vec<String>,
}

impl Default for GitSpaceSettings {
    fn default() -> Self {
        let has_winc = Path::new("/Applications/winc.app").exists();
        Self {
            workspace_roots: Vec::new(),
            git_binary: String::new(),
            external_git_app: "Fork".to_string(),
            external_editor_app: if has_winc {
                "/Applications/winc.app".to_string()
            } else {
                "IntelliJ IDEA".to_string()
            },
            backup_editor_app: if has_winc {
                "IntelliJ IDEA".to_string()
            } else {
                String::new()
            },
            repo_kind_editors: BTreeMap::new(),
            favorite_open_apps: Vec::new(),
            aggregation_rule: TaskAggregationRule::default(),
            branch_visibility: BranchVisibilityRule::default(),
            pull_mode: PullMode::FfOnly,
            hide_other_customer_remotes: true,
            hide_merged_task_branches: true,
            remote_whitelist_keywords: Vec::new(),
            protected_branches: vec![
                "main".to_string(),
                "master".to_string(),
                "develop".to_string(),
                "local".to_string(),
            ],
            default_diff_layout: DefaultDiffLayout::Split,
            default_file_grouping: FileListGrouping::ByRepo,
            review_tree_view: true,
            review_compact_empty_dirs: true,
            default_difftastic: false,
            exclude_local_files: true,
            cleanup_default_days: 14,
            cleanup_branch_prefix: "praxis/".to_string(),
            copy_local_files_on_worktree_create: true,
            extra_risk_keywords: vec![
                "@Transactional".to_string(),
                "FOR UPDATE".to_string(),
                "RLock".to_string(),
            ],
        }
    }
}

impl GitSpaceSettings {
    /// Default macOS configuration file path: `~/Library/Application Support/GitSpace/config.json`.
    pub fn default_path() -> PathBuf {
        if let Ok(explicit) = std::env::var("GITSPACE_CONFIG_PATH") {
            if !explicit.trim().is_empty() {
                return PathBuf::from(explicit);
            }
        }
        if let Ok(home) = std::env::var("HOME") {
            return PathBuf::from(home)
                .join("Library")
                .join("Application Support")
                .join("GitSpace")
                .join("config.json");
        }
        PathBuf::from(".gitspace-config.json")
    }

    /// Load settings from `path`, falling back to defaults if absent or malformed.
    pub fn load_from(path: &Path) -> Self {
        let Ok(raw) = fs::read_to_string(path) else {
            return Self::default();
        };
        serde_json::from_str(&raw).unwrap_or_default()
    }

    /// Load settings from the default per-user location.
    pub fn load_default() -> Self {
        Self::load_from(&Self::default_path())
    }

    /// Persist settings atomically to `path`.
    pub fn save_to(&self, path: &Path) -> std::io::Result<()> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let json = serde_json::to_string_pretty(self)
            .unwrap_or_else(|_| "{}".to_string());
        let tmp = path.with_extension("json.tmp");
        fs::write(&tmp, json)?;
        fs::rename(&tmp, path)?;
        Ok(())
    }

    /// Persist settings to the default per-user location.
    pub fn save_default(&self) -> std::io::Result<()> {
        self.save_to(&Self::default_path())
    }
}
