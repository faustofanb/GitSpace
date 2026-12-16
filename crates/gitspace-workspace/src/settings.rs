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
            Self::PraxisFirst => "工作流账本优先（目录回退）",
            Self::PraxisOnly => "仅按工作流需求项聚合",
            Self::WorktreeDir => "按工作树目录规则聚合",
            Self::BranchPattern => "按分支名规则聚合",
        }
    }

    pub fn short_label_zh(self) -> &'static str {
        match self {
            Self::PraxisFirst => "账本优先",
            Self::PraxisOnly => "仅需求项",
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

/// Where a saved command preset runs by default.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum CommandRunTarget {
    /// Run inside GitSpace's embedded GPU Alacritty terminal tab.
    #[default]
    Embedded,
    /// Run inside the configured external terminal app (e.g. `cmux` or macOS `Terminal`).
    External,
}

impl CommandRunTarget {
    pub fn label_zh(self) -> &'static str {
        match self {
            Self::Embedded => "内置终端",
            Self::External => "外部终端",
        }
    }

    pub fn toggle(self) -> Self {
        match self {
            Self::Embedded => Self::External,
            Self::External => Self::Embedded,
        }
    }
}

/// Named shell command preset executable inside any repository or linked worktree terminal.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommandPreset {
    pub label: String,
    pub command: String,
    /// Empty follows the current worktree/repository; relative paths use it as their base.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub working_dir: String,
    #[serde(default)]
    pub target: CommandRunTarget,
    #[serde(default)]
    pub pinned: bool,
}

/// Resolve without shell expansion or falling back when the explicit path is missing.
/// Callers validate the result at launch, not while rendering the presets.
pub fn command_directory(base: &Path, binding: &str) -> PathBuf {
    let path = binding.trim();
    if path.is_empty() {
        return base.to_owned();
    }
    if path == "~" || path.starts_with("~/") {
        return std::env::home_dir()
            .map(|home| home.join(path[1..].trim_start_matches('/')))
            .unwrap_or_default();
    }
    base.join(path)
}

/// Old unbound history entries remain JSON strings; a bound entry also retains its folder.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum RecentCommand {
    Unbound(String),
    Bound { command: String, working_dir: String },
}

impl RecentCommand {
    /// Return editable values; don't turn implicit directories into fixed paths.
    pub fn parts(&self) -> (&str, &str) {
        match self {
            Self::Unbound(command) => (command, ""),
            Self::Bound { command, working_dir } => (command, working_dir),
        }
    }
}

/// Storage scope of a resolved command preset.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CommandPresetScope {
    /// Dedicated to one workspace repository (`"<ws_id>/<repo_id>"`).
    Repo(String),
    /// Shared across all repositories of a technology stack (`"java-maven"`, `"pnpm-web"`, `"default"`, etc.).
    Stack(String),
    /// Derived read-only from `praxis.toml` (`typecheck_commands` / `worktree_setup_commands`).
    Manifest,
}

impl CommandPresetScope {
    pub fn badge_zh(&self) -> &'static str {
        match self {
            Self::Repo(_) => "专属",
            Self::Stack(_) => "技术栈",
            Self::Manifest => "清单",
        }
    }
}

/// A resolved command preset with its owning scope and index (for in-place edit/pin/delete).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedCommandPreset {
    pub scope: CommandPresetScope,
    pub index: Option<usize>,
    pub preset: CommandPreset,
}

/// One repository step inside a multi-repo compound run group (e.g. `backend` Maven + `web` pnpm dev).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CompoundCommandStep {
    pub repo_id: String,
    pub command: String,
    /// Preserve the preset binding, even if the group runs in another requirement.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub working_dir: String,
    #[serde(default)]
    pub target: CommandRunTarget,
}

/// Named multi-repository compound command group executable with 1 click across a requirement's worktrees.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CompoundCommandGroup {
    pub id: String,
    pub label: String,
    pub steps: Vec<CompoundCommandStep>,
    #[serde(default)]
    pub pinned: bool,
}

/// Configurable rules for GitSpace v2 built-in Requirement & Worktree Workflow Engine
/// (smooth drop-in replacement for Praxis worktree contracts).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct WorkflowConfigRule {
    /// Prefix for newly generated requirement IDs (default `REQ-`, yielding `REQ-YYYYMMDD-NNN`).
    pub req_id_prefix: String,
    /// Delimiter separating REQ ID, short name, and repo ID (default `__`).
    pub slug_delimiter: String,
    /// Git branch prefix for task branches (default `praxis/`, compatible with existing Praxis worktrees).
    pub branch_prefix: String,
    /// Worktree container directory relative to workspace root (default `.worktrees`).
    pub worktree_root: String,
    /// Automatically sync upstream `template_branch` -> local `default_branch` (ff-only) before creating worktrees.
    pub auto_sync_template_before_create: bool,
    /// Automatically run `worktree_setup_commands` from manifest after creating worktrees.
    pub auto_run_setup_commands: bool,
    /// Automatically include legacy read-only `.praxis/workspace.db` requirements alongside native workflow records.
    pub merge_legacy_praxis_records: bool,
    /// Literal initial description for the new requirement form; empty disables prefill.
    pub requirement_template: String,
    /// Literal initial body for the new knowledge document form; never a file path.
    pub document_template: String,
}

impl Default for WorkflowConfigRule {
    /// Preserve the original workflow, with both templates opt-in.
    fn default() -> Self {
        Self {
            req_id_prefix: "REQ-".to_string(),
            slug_delimiter: "__".to_string(),
            branch_prefix: "praxis/".to_string(),
            worktree_root: ".worktrees".to_string(),
            auto_sync_template_before_create: false,
            auto_run_setup_commands: true,
            merge_legacy_praxis_records: true,
            requirement_template: String::new(),
            document_template: String::new(),
        }
    }
}

impl WorkflowConfigRule {
    /// Supply a literal template only when opening an empty form, never on render or submit.
    pub fn prefill<'a>(template: &'a str, draft: &str) -> Option<&'a str> {
        (draft.trim().is_empty() && !template.trim().is_empty()).then_some(template)
    }

    /// Check the shared path/Git naming contract before saving a new workflow rule.
    pub fn validate_naming(&self) -> Result<(), &'static str> {
        let invalid = |s: &str| {
            s.contains("..")
                || s.contains("@{")
                || s.chars().any(|c| c.is_control() || c.is_whitespace() || "\\:*?\"<>|~^[".contains(c))
        };
        let id = self.req_id_prefix.as_str();
        if id.is_empty() || id.starts_with(['.', '-']) || id.contains('/') || invalid(id) {
            return Err("需求编号前缀不能为空、以点或短横线开头，或包含空格、路径及 Git 禁用字符");
        }
        // The scanner splits once; the generated date and sequence already use digits and '-'.
        let delim = self.slug_delimiter.as_str();
        if delim.is_empty() || delim == "-" || id.contains(delim) || invalid(delim)
            || delim.contains('/') || delim.chars().any(|c| c.is_ascii_digit())
        {
            return Err("请使用与需求编号不冲突的分隔符，如 __ 或 --，不能含数字、空格或路径符");
        }
        // A trailing slash is valid: the requirement ID becomes the final branch component.
        let branch = format!("{}{id}20000101-001{delim}示例", self.branch_prefix);
        if branch.starts_with('-') || invalid(&branch) || branch.split('/').any(|part| {
            part.is_empty() || part.starts_with('.') || part.ends_with(".lock")
        }) {
            return Err("分支前缀不符合 Git 命名规则，请使用如 feature/ 的前缀或留空");
        }
        Ok(())
    }
}

/// Density preset for the left workspace sidebar cards & rows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum SidebarDensity {
    Compact,
    #[default]
    Comfortable,
}

impl SidebarDensity {
    pub fn label_zh(self) -> &'static str {
        match self {
            Self::Compact => "紧凑",
            Self::Comfortable => "舒适",
        }
    }

    pub fn toggle(self) -> Self {
        match self {
            Self::Compact => Self::Comfortable,
            Self::Comfortable => Self::Compact,
        }
    }
}

/// How requirement rows in the sidebar prioritize title vs ID readability.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum SidebarReqTitleMode {
    /// Human-readable requirement title on line 1, compact REQ ID & metadata on line 2.
    #[default]
    TitleFirst,
    /// Full REQ ID + title on line 1.
    IdFirst,
}

impl SidebarReqTitleMode {
    pub fn label_zh(self) -> &'static str {
        match self {
            Self::TitleFirst => "标题优先（推荐）",
            Self::IdFirst => "编号优先",
        }
    }

    pub fn toggle(self) -> Self {
        match self {
            Self::TitleFirst => Self::IdFirst,
            Self::IdFirst => Self::TitleFirst,
        }
    }
}

/// Persisted resizable pane widths, collapse states, and sidebar customization preferences.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct LayoutPreferences {
    /// Width (px) of the file tree pane in 智能审阅.
    pub review_tree_width: f32,
    /// Width (px) of the requirement list rail in AI 工作区 → 需求与工作树.
    pub workflow_list_width: f32,
    /// Width (px) of the document tree rail in AI 工作区 → 知识库.
    pub knowledge_tree_width: f32,
    /// Width (px) of the navigation rail in AI 工作区 → 代码图谱.
    pub codegraph_rail_width: f32,
    /// Width (px) of the left repo selector rail in 聚合工作台 → 分支治理.
    pub hub_branch_rail_width: f32,
    /// Width (px) of the left repo/stash rail in 聚合工作台 → 储藏与工作树.
    pub hub_stash_rail_width: f32,
    /// Width (px) of the left commit results rail in 聚合工作台 → 跨仓提交检索.
    pub hub_search_rail_width: f32,

    /// Collapse state of the 智能审阅 file tree rail.
    pub review_tree_collapsed: bool,
    /// Collapse state of the AI 工作区 requirement list rail.
    pub workflow_list_collapsed: bool,
    /// Collapse state of the AI 工作区 knowledge tree rail.
    pub knowledge_tree_collapsed: bool,
    /// Collapse state of the AI 工作区 codegraph rail.
    pub codegraph_rail_collapsed: bool,
    /// Collapse state of the 聚合工作台 secondary rails.
    pub hub_branch_rail_collapsed: bool,
    pub hub_stash_rail_collapsed: bool,
    pub hub_search_rail_collapsed: bool,

    /// Visual density of the custom 工作区 sidebar tab.
    pub sidebar_density: SidebarDensity,
    /// Title-first vs ID-first formatting for requirement cards in sidebar.
    pub sidebar_req_title_mode: SidebarReqTitleMode,
    /// Open the dedicated rich `工作区` sidebar tab automatically when launching a workspace.
    pub sidebar_default_workspace_tab: bool,
    /// Show the quick-view jump pills (`智能审阅 / AI 工作区 / 工作台`) at the top of the sidebar.
    pub sidebar_show_quick_nav: bool,
    /// Show the active cross-repo requirements section in the sidebar.
    pub sidebar_show_active_reqs: bool,
    /// Show the collapsible aggregate sub-repositories section in the sidebar.
    pub sidebar_show_repos: bool,
    /// Show the collapsible quick workspace switcher section in the sidebar.
    pub sidebar_show_workspaces: bool,
    /// Keep an inline GitSpace summary section inside the native `分支` tab (off by default to keep Branches ultra clean).
    pub sidebar_inline_summary_in_branches: bool,
    /// Pinned requirement IDs kept at the top of the sidebar (`"<ws_id>/<req_id>"`).
    pub pinned_req_ids: Vec<String>,
    /// Pinned sub-repository IDs kept at the top of the sidebar (`"<ws_id>/<repo_id>"`).
    pub pinned_repo_ids: Vec<String>,
}

impl Default for LayoutPreferences {
    fn default() -> Self {
        Self {
            review_tree_width: 300.0,
            workflow_list_width: 296.0,
            knowledge_tree_width: 288.0,
            codegraph_rail_width: 312.0,
            hub_branch_rail_width: 212.0,
            hub_stash_rail_width: 320.0,
            hub_search_rail_width: 276.0,
            review_tree_collapsed: false,
            workflow_list_collapsed: false,
            knowledge_tree_collapsed: false,
            codegraph_rail_collapsed: false,
            hub_branch_rail_collapsed: false,
            hub_stash_rail_collapsed: false,
            hub_search_rail_collapsed: false,
            sidebar_density: SidebarDensity::Comfortable,
            sidebar_req_title_mode: SidebarReqTitleMode::TitleFirst,
            sidebar_default_workspace_tab: true,
            sidebar_show_quick_nav: true,
            sidebar_show_active_reqs: true,
            sidebar_show_repos: true,
            sidebar_show_workspaces: true,
            sidebar_inline_summary_in_branches: false,
            pinned_req_ids: Vec::new(),
            pinned_repo_ids: Vec::new(),
        }
    }
}

impl LayoutPreferences {
    pub fn clamp_width(val: f32, min: f32, max: f32) -> f32 {
        if !val.is_finite() {
            return min;
        }
        val.clamp(min, max).round()
    }

    pub fn reset_all_pane_widths(&mut self) {
        let def = Self::default();
        self.review_tree_width = def.review_tree_width;
        self.workflow_list_width = def.workflow_list_width;
        self.knowledge_tree_width = def.knowledge_tree_width;
        self.codegraph_rail_width = def.codegraph_rail_width;
        self.hub_branch_rail_width = def.hub_branch_rail_width;
        self.hub_stash_rail_width = def.hub_stash_rail_width;
        self.hub_search_rail_width = def.hub_search_rail_width;
        self.review_tree_collapsed = false;
        self.workflow_list_collapsed = false;
        self.knowledge_tree_collapsed = false;
        self.codegraph_rail_collapsed = false;
        self.hub_branch_rail_collapsed = false;
        self.hub_stash_rail_collapsed = false;
        self.hub_search_rail_collapsed = false;
    }

    pub fn req_pin_key(workspace_id: &str, req_id: &str) -> String {
        format!("{workspace_id}/{req_id}")
    }

    pub fn is_req_pinned(&self, workspace_id: &str, req_id: &str) -> bool {
        let key = Self::req_pin_key(workspace_id, req_id);
        self.pinned_req_ids.iter().any(|k| k == &key)
    }

    pub fn toggle_req_pin(&mut self, workspace_id: &str, req_id: &str) -> bool {
        let key = Self::req_pin_key(workspace_id, req_id);
        if let Some(pos) = self.pinned_req_ids.iter().position(|k| k == &key) {
            self.pinned_req_ids.remove(pos);
            false
        } else {
            self.pinned_req_ids.push(key);
            true
        }
    }

    pub fn is_repo_pinned(&self, workspace_id: &str, repo_id: &str) -> bool {
        let key = Self::req_pin_key(workspace_id, repo_id);
        self.pinned_repo_ids.iter().any(|k| k == &key)
    }

    pub fn toggle_repo_pin(&mut self, workspace_id: &str, repo_id: &str) -> bool {
        let key = Self::req_pin_key(workspace_id, repo_id);
        if let Some(pos) = self.pinned_repo_ids.iter().position(|k| k == &key) {
            self.pinned_repo_ids.remove(pos);
            false
        } else {
            self.pinned_repo_ids.push(key);
            true
        }
    }
}

/// How the translucent background image scales inside the main window.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum BackdropFit {
    /// Fill the entire window while preserving aspect ratio (cropped symmetrically).
    #[default]
    Cover,
    /// Fit the full image inside the window without cropping.
    Contain,
    /// Stretch the image to fill the window bounds.
    Fill,
}

impl BackdropFit {
    pub fn label_zh(self) -> &'static str {
        match self {
            Self::Cover => "裁剪铺满",
            Self::Contain => "完整适应",
            Self::Fill => "拉伸填充",
        }
    }

    pub fn next(self) -> Self {
        match self {
            Self::Cover => Self::Contain,
            Self::Contain => Self::Fill,
            Self::Fill => Self::Cover,
        }
    }
}

/// Panel frost intensity controlling how much of the background shows through UI chrome/cards.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum BackdropFrost {
    /// Maximum translucency across sidebars, cards, and diff highlights.
    Clear,
    /// Balanced Apple-style frosted separation between sidebar, cards, and code canvas.
    #[default]
    Balanced,
    /// Higher surface veil for maximum contrast during long coding/review sessions.
    Soft,
}

impl BackdropFrost {
    pub fn label_zh(self) -> &'static str {
        match self {
            Self::Clear => "极透玻璃",
            Self::Balanced => "均衡磨砂",
            Self::Soft => "护眼柔雾",
        }
    }

    pub fn next(self) -> Self {
        match self {
            Self::Clear => Self::Balanced,
            Self::Balanced => Self::Soft,
            Self::Soft => Self::Clear,
        }
    }
}

/// Persistent translucent background-image configuration for the GitSpace main window.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct BackdropSettings {
    /// Master switch for rendering the translucent background image behind the UI.
    pub enabled: bool,
    /// Path to a local image file (PNG / JPEG / WebP / GIF / BMP / TIFF). Supports leading `~/`.
    pub image_path: String,
    /// Fall back to GitSpace's built-in soft artwork when `image_path` is empty (or explicitly selected).
    pub use_builtin_artwork: bool,
    /// Visibility / opacity of the background image (`0.05..=0.85`, default `0.26`).
    pub opacity: f32,
    /// Pre-computed Gaussian blur radius in pixels (`0.0..=24.0`, default `0.0`).
    pub blur_px: f32,
    /// Image framing mode (`Cover` / `Contain` / `Fill`).
    pub fit: BackdropFit,
    /// Surface frosted depth (`Clear` / `Balanced` / `Soft`).
    pub frost: BackdropFrost,
}

impl Default for BackdropSettings {
    fn default() -> Self {
        Self {
            enabled: false,
            image_path: String::new(),
            use_builtin_artwork: false,
            opacity: 0.26,
            blur_px: 0.0,
            fit: BackdropFit::Cover,
            frost: BackdropFrost::Balanced,
        }
    }
}

impl BackdropSettings {
    /// Expand leading `~/` against `$HOME` and normalize whitespace.
    pub fn resolved_image_path(&self) -> Option<PathBuf> {
        let trimmed = self.image_path.trim();
        if trimmed.is_empty() {
            return None;
        }
        if let Some(rest) = trimmed.strip_prefix("~/") {
            if let Ok(home) = std::env::var("HOME") {
                return Some(PathBuf::from(home).join(rest));
            }
        }
        Some(PathBuf::from(trimmed))
    }

    /// Clamped visibility opacity (`0.05..=0.85`).
    pub fn clamped_opacity(&self) -> f32 {
        if !self.opacity.is_finite() {
            return 0.26;
        }
        self.opacity.clamp(0.05, 0.85)
    }

    /// Clamped Gaussian blur sigma (`0.0..=24.0`).
    pub fn clamped_blur_px(&self) -> f32 {
        if !self.blur_px.is_finite() {
            return 0.0;
        }
        self.blur_px.clamp(0.0, 24.0)
    }

    /// Rounded percentage label (e.g. `26`).
    pub fn opacity_percent(&self) -> u32 {
        (self.clamped_opacity() * 100.0).round() as u32
    }

    /// Whether a background source (local file path or built-in artwork) is configured.
    pub fn has_source(&self) -> bool {
        self.resolved_image_path().is_some() || self.use_builtin_artwork
    }
}

/// Diff line / word highlight style applied across line-by-line & structural (Difftastic) diffs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum DiffHighlightMode {
    /// Highlight the full row background AND accent changed words/tokens (IDEA / Fork style).
    #[default]
    FullLineAndWord,
    /// Highlight the full row background cleanly without extra token highlight pills.
    FullLineOnly,
    /// Highlight changed characters/tokens only (legacy Difftastic style).
    WordOnly,
}

impl DiffHighlightMode {
    pub fn label_zh(self) -> &'static str {
        match self {
            Self::FullLineAndWord => "整行 + 词级强调（推荐）",
            Self::FullLineOnly => "仅整行高亮",
            Self::WordOnly => "仅字符/词级高亮",
        }
    }

    pub fn short_label_zh(self) -> &'static str {
        match self {
            Self::FullLineAndWord => "整行+词级",
            Self::FullLineOnly => "整行高亮",
            Self::WordOnly => "词级高亮",
        }
    }

    pub fn next(self) -> Self {
        match self {
            Self::FullLineAndWord => Self::FullLineOnly,
            Self::FullLineOnly => Self::WordOnly,
            Self::WordOnly => Self::FullLineAndWord,
        }
    }
}

/// Built-in commit message formatting preset for Smart Review.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum CommitMessagePreset {
    /// Conventional Commits + requirement ID suffix: `feat(scope): title [REQ-xxx]`
    #[default]
    ConventionalWithReq,
    /// Clean Conventional Commits without requirement suffix: `feat(scope): title`
    ConventionalSimple,
    /// Requirement ID leading: `[REQ-xxx] feat(scope): title`
    ReqPrefix,
    /// Multi-line subject + body listing requirement ID, repo, and changed file summary.
    MultilineDetailed,
    /// Custom user-defined template string.
    Custom,
}

impl CommitMessagePreset {
    pub fn label_zh(self) -> &'static str {
        match self {
            Self::ConventionalWithReq => "约定式 + 需求号",
            Self::ConventionalSimple => "约定式简洁",
            Self::ReqPrefix => "需求号前置",
            Self::MultilineDetailed => "多行详述（含文件摘要）",
            Self::Custom => "自定义模板",
        }
    }

    pub fn template(self) -> &'static str {
        match self {
            Self::ConventionalWithReq => "{type}({scope}): {title} [{req_id}]",
            Self::ConventionalSimple => "{type}({scope}): {title}",
            Self::ReqPrefix => "[{req_id}] {type}({scope}): {title}",
            Self::MultilineDetailed => {
                "{type}({scope}): {title}\n\n需求编号：{req_id}\n涉及仓库：{repo}\n主要改动：\n{files_summary}"
            }
            Self::Custom => "{type}({scope}): {title} [{req_id}]",
        }
    }

    pub fn next(self) -> Self {
        match self {
            Self::ConventionalWithReq => Self::ConventionalSimple,
            Self::ConventionalSimple => Self::ReqPrefix,
            Self::ReqPrefix => Self::MultilineDetailed,
            Self::MultilineDetailed => Self::Custom,
            Self::Custom => Self::ConventionalWithReq,
        }
    }
}

/// How an external AI / coding agent is invoked.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum AiAgentLaunchMode {
    /// Run a non-interactive CLI prompt (e.g. `codex exec "{prompt}"` / `claude -p "{prompt}"`).
    #[default]
    CliPrompt,
    /// Launch interactive CLI agent inside embedded/external terminal at the target directory.
    InteractiveTerminal,
    /// Open target directory with a desktop AI IDE / app (e.g. Antigravity / Cursor / Windsurf).
    DesktopApp,
}

impl AiAgentLaunchMode {
    pub fn label_zh(self) -> &'static str {
        match self {
            Self::CliPrompt => "命令行无头调用",
            Self::InteractiveTerminal => "终端交互启动",
            Self::DesktopApp => "桌面应用打开",
        }
    }

    pub fn next(self) -> Self {
        match self {
            Self::CliPrompt => Self::InteractiveTerminal,
            Self::InteractiveTerminal => Self::DesktopApp,
            Self::DesktopApp => Self::CliPrompt,
        }
    }
}

/// Configurable AI / Coding Agent profile (Codex, Antigravity, DSH, Claude Code, OpenCode, or custom).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AiAgentProfile {
    pub id: String,
    pub name: String,
    /// Executable binary name or full path / `.app` bundle path (e.g. `codex`, `agy`, `dsh`, `claude`).
    pub command: String,
    /// Arguments template supporting `{prompt}` and `{path}` placeholders.
    #[serde(default)]
    pub args_template: String,
    #[serde(default)]
    pub mode: AiAgentLaunchMode,
    #[serde(default = "default_true_flag")]
    pub enabled: bool,
}

fn default_true_flag() -> bool {
    true
}

impl AiAgentProfile {
    pub fn default_profiles() -> Vec<Self> {
        vec![
            Self {
                id: "codex".to_string(),
                name: "Codex".to_string(),
                command: "codex".to_string(),
                args_template: "exec \"{prompt}\"".to_string(),
                mode: AiAgentLaunchMode::CliPrompt,
                enabled: true,
            },
            Self {
                id: "antigravity".to_string(),
                name: "Antigravity".to_string(),
                command: "agy".to_string(),
                args_template: "\"{path}\"".to_string(),
                mode: AiAgentLaunchMode::DesktopApp,
                enabled: true,
            },
            Self {
                id: "dsh".to_string(),
                name: "DSH".to_string(),
                command: "dsh".to_string(),
                args_template: "--cwd \"{path}\" \"{prompt}\"".to_string(),
                mode: AiAgentLaunchMode::InteractiveTerminal,
                enabled: true,
            },
            Self {
                id: "claude".to_string(),
                name: "Claude Code".to_string(),
                command: "claude".to_string(),
                args_template: "-p \"{prompt}\"".to_string(),
                mode: AiAgentLaunchMode::CliPrompt,
                enabled: true,
            },
            Self {
                id: "opencode".to_string(),
                name: "OpenCode".to_string(),
                command: "opencode".to_string(),
                args_template: "\"{path}\"".to_string(),
                mode: AiAgentLaunchMode::InteractiveTerminal,
                enabled: true,
            },
        ]
    }
}

/// Target window strategy when opening a repository or workspace.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum OpenTargetWindowMode {
    /// Open as a new tab in the current active window (default, supports side-by-side workspaces).
    #[default]
    CurrentWindowTab,
    /// Always open in a dedicated new window.
    NewWindow,
}

impl OpenTargetWindowMode {
    pub fn label_zh(self) -> &'static str {
        match self {
            Self::CurrentWindowTab => "当前窗口新建标签页（推荐）",
            Self::NewWindow => "在独立新窗口打开",
        }
    }

    pub fn toggle(self) -> Self {
        match self {
            Self::CurrentWindowTab => Self::NewWindow,
            Self::NewWindow => Self::CurrentWindowTab,
        }
    }
}

/// Default landing view when opening an aggregate workspace root tab.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum WorkspaceDefaultView {
    #[default]
    AiWorkspace,
    AiReview,
    WorkspaceHub,
}

impl WorkspaceDefaultView {
    pub fn label_zh(self) -> &'static str {
        match self {
            Self::AiWorkspace => "AI 工作区",
            Self::AiReview => "智能审阅",
            Self::WorkspaceHub => "聚合工作台",
        }
    }

    pub fn next(self) -> Self {
        match self {
            Self::AiWorkspace => Self::AiReview,
            Self::AiReview => Self::WorkspaceHub,
            Self::WorkspaceHub => Self::AiWorkspace,
        }
    }
}

/// Generic, configurable discovery rules for requirement-associated documents & artifacts.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct RequirementDocConfig {
    /// Master switch for discovering & previewing requirement-linked documents.
    pub enabled: bool,
    /// Relative paths or `{req_id}` templates scanned under each workspace root.
    pub search_roots: Vec<String>,
    /// Allowed document file extensions (case-insensitive, without leading dot).
    pub extensions: Vec<String>,
    /// Also include standalone doc files placed inside a requirement's `.worktrees/<REQ>` folder.
    pub include_worktree_docs: bool,
}

impl Default for RequirementDocConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            search_roots: vec![
                ".gitspace/artifacts/{req_id}".to_string(),
                ".praxis/artifacts/{req_id}".to_string(),
                "产出物/{req_id}".to_string(),
                "产出物".to_string(),
                "生成内容".to_string(),
                "docs".to_string(),
            ],
            extensions: vec![
                "md".to_string(),
                "sql".to_string(),
                "txt".to_string(),
                "toml".to_string(),
                "yaml".to_string(),
                "yml".to_string(),
            ],
            include_worktree_docs: true,
        }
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
    /// Preferred external terminal app (e.g. `cmux`, `iTerm`, `Ghostty`, `Terminal`).
    pub external_terminal_app: String,
    /// Per-repo-kind quick command presets (`java-maven`, `pnpm-web`, `pnpm-uniapp`, `npm-dashboard`, `default`).
    pub repo_command_presets: BTreeMap<String, Vec<CommandPreset>>,
    /// Per-repository dedicated command presets keyed by `"<ws_id>/<repo_id>"` (e.g. `"aotu/backend"`).
    pub repo_id_command_presets: BTreeMap<String, Vec<CommandPreset>>,
    /// Most-recently executed custom commands (capped at 12, persisted across restarts).
    pub recent_commands: Vec<RecentCommand>,
    /// Multi-repository compound command groups keyed by `workspace_id`.
    pub compound_commands: BTreeMap<String, Vec<CompoundCommandGroup>>,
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
    /// Workflow & worktree creation rules for the v2 Praxis-replacement engine.
    pub workflow_rule: WorkflowConfigRule,
    /// Per-plugin enable/disable overrides keyed by plugin ID (`gitspace.workflow`, `gitspace.knowledge`, etc.).
    pub enabled_plugins: BTreeMap<String, bool>,
    /// Extra directories scanned for third-party external plugins (`*/plugin.toml`).
    pub external_plugin_dirs: Vec<PathBuf>,
    /// Persisted resizable pane widths, collapse states, and sidebar customization preferences.
    pub layout: LayoutPreferences,
    /// Persistent translucent background image & panel frost configuration.
    pub backdrop: BackdropSettings,
    /// Commit message formatting preset used in Smart Review.
    pub commit_message_preset: CommitMessagePreset,
    /// Commit message format template (`{type}`, `{scope}`, `{title}`, `{req_id}`, `{repo}`, `{files_summary}`).
    pub commit_message_template: String,
    /// Show multi-line commit message editor in Smart Review.
    pub commit_message_multiline: bool,
    /// Append requirement ID tag when formatting commit messages.
    pub commit_message_include_req_id: bool,
    /// Automatically stage a file in Git when marked as reviewed.
    pub review_auto_stage_on_reviewed: bool,
    /// Show standalone Stage/Unstage button in the bottom-right Smart Review diff bar.
    pub review_show_stage_button_in_footer: bool,
    /// Visually highlight staged files with a distinct badge and emerald tint in the review tree.
    pub review_highlight_staged_files: bool,
    /// Diff highlight rendering mode (`FullLineAndWord`, `FullLineOnly`, `WordOnly`).
    pub diff_highlight_mode: DiffHighlightMode,
    /// Configured AI / Coding Agent profiles (Codex, Antigravity, DSH, Claude, OpenCode, custom).
    pub ai_agents: Vec<AiAgentProfile>,
    /// Selected default AI / Agent ID (`"codex"`, `"antigravity"`, `"dsh"`, `"builtin"`, etc.).
    pub default_ai_agent_id: String,
    /// Prefer calling the configured external CLI Agent for generating commit messages.
    pub use_ai_agent_for_commit_msg: bool,
    /// Default window target when opening a standalone Git repository (`CurrentWindowTab` by default).
    pub repo_open_window_mode: OpenTargetWindowMode,
    /// Default window target when opening/switching an aggregate workspace (`CurrentWindowTab` by default).
    pub workspace_open_window_mode: OpenTargetWindowMode,
    /// Display aggregate workspaces as root workspace tabs (`haomei`) instead of opening a sub-repo tab by default.
    pub workspace_tab_use_root_label: bool,
    /// Default view to open when entering a workspace root tab.
    pub workspace_default_view: WorkspaceDefaultView,
    /// Configurable requirement-associated document discovery & preview rules.
    pub requirement_docs: RequirementDocConfig,
}

impl Default for GitSpaceSettings {
    fn default() -> Self {
        let has_winc = Path::new("/Applications/winc.app").exists();
        let has_cmux = Path::new("/Applications/cmux.app").exists();
        let mut presets: BTreeMap<String, Vec<CommandPreset>> = BTreeMap::new();
        presets.insert(
            "java-maven".to_string(),
            vec![
                CommandPreset {
                    label: "Maven 极速安装 (-T 4)".to_string(),
                    command: "mvn -B -T 4 clean install -DskipTests -Dmaven.test.skip=true".to_string(),
                    working_dir: String::new(),
                    target: CommandRunTarget::Embedded,
                    pinned: true,
                },
                CommandPreset {
                    label: "Maven 快速编译校验".to_string(),
                    command: "mvn -q -DskipTests compile".to_string(),
                    working_dir: String::new(),
                    target: CommandRunTarget::Embedded,
                    pinned: false,
                },
            ],
        );
        presets.insert(
            "pnpm-web".to_string(),
            vec![
                CommandPreset {
                    label: "启动前端 (pnpm dev)".to_string(),
                    command: "pnpm dev".to_string(),
                    working_dir: String::new(),
                    target: CommandRunTarget::Embedded,
                    pinned: true,
                },
                CommandPreset {
                    label: "离线安装依赖".to_string(),
                    command: "pnpm install --offline --frozen-lockfile".to_string(),
                    working_dir: String::new(),
                    target: CommandRunTarget::Embedded,
                    pinned: false,
                },
                CommandPreset {
                    label: "前端打包构建".to_string(),
                    command: "pnpm build".to_string(),
                    working_dir: String::new(),
                    target: CommandRunTarget::Embedded,
                    pinned: false,
                },
            ],
        );
        presets.insert(
            "pnpm-uniapp".to_string(),
            vec![
                CommandPreset {
                    label: "启动 H5 调试 (pnpm dev:h5)".to_string(),
                    command: "pnpm dev:h5".to_string(),
                    working_dir: String::new(),
                    target: CommandRunTarget::Embedded,
                    pinned: true,
                },
                CommandPreset {
                    label: "离线安装依赖".to_string(),
                    command: "pnpm install --offline --frozen-lockfile".to_string(),
                    working_dir: String::new(),
                    target: CommandRunTarget::Embedded,
                    pinned: false,
                },
            ],
        );
        presets.insert(
            "npm-dashboard".to_string(),
            vec![
                CommandPreset {
                    label: "启动可视化大屏 (pnpm dev)".to_string(),
                    command: "pnpm dev".to_string(),
                    working_dir: String::new(),
                    target: CommandRunTarget::Embedded,
                    pinned: true,
                },
                CommandPreset {
                    label: "离线安装依赖".to_string(),
                    command: "pnpm install --offline --frozen-lockfile".to_string(),
                    working_dir: String::new(),
                    target: CommandRunTarget::Embedded,
                    pinned: false,
                },
            ],
        );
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
            external_terminal_app: if has_cmux {
                "/Applications/cmux.app".to_string()
            } else {
                "Terminal".to_string()
            },
            repo_command_presets: presets,
            repo_id_command_presets: BTreeMap::new(),
            recent_commands: Vec::new(),
            compound_commands: BTreeMap::new(),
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
            workflow_rule: WorkflowConfigRule::default(),
            enabled_plugins: BTreeMap::new(),
            external_plugin_dirs: Vec::new(),
            layout: LayoutPreferences::default(),
            backdrop: BackdropSettings::default(),
            commit_message_preset: CommitMessagePreset::ConventionalWithReq,
            commit_message_template: CommitMessagePreset::ConventionalWithReq
                .template()
                .to_string(),
            commit_message_multiline: true,
            commit_message_include_req_id: true,
            review_auto_stage_on_reviewed: true,
            review_show_stage_button_in_footer: false,
            review_highlight_staged_files: true,
            diff_highlight_mode: DiffHighlightMode::FullLineAndWord,
            ai_agents: AiAgentProfile::default_profiles(),
            default_ai_agent_id: "codex".to_string(),
            use_ai_agent_for_commit_msg: false,
            repo_open_window_mode: OpenTargetWindowMode::CurrentWindowTab,
            workspace_open_window_mode: OpenTargetWindowMode::CurrentWindowTab,
            workspace_tab_use_root_label: true,
            workspace_default_view: WorkspaceDefaultView::AiWorkspace,
            requirement_docs: RequirementDocConfig::default(),
        }
    }
}

impl GitSpaceSettings {
    /// Whether a plugin ID is enabled (defaults to `default_enabled` if not explicitly overridden).
    pub fn is_plugin_enabled(&self, plugin_id: &str, default_enabled: bool) -> bool {
        self.enabled_plugins
            .get(plugin_id)
            .copied()
            .unwrap_or(default_enabled)
    }

    /// Set explicit enable/disable state for a plugin ID.
    pub fn set_plugin_enabled(&mut self, plugin_id: &str, enabled: bool) {
        self.enabled_plugins.insert(plugin_id.to_string(), enabled);
    }

    /// Canonical key for per-repository command presets (`"<ws_id>/<repo_id>"`).
    pub fn repo_preset_key(workspace_id: &str, repo_id: &str) -> String {
        format!("{workspace_id}/{repo_id}")
    }

    /// Generate a crisp human-friendly default label when saving a command without an explicit title.
    pub fn suggest_label_for_command(command: &str) -> String {
        let trimmed = command.trim();
        let lower = trimmed.to_lowercase();
        if lower.starts_with("mvn") {
            if lower.contains("install") {
                return "Maven 编译安装".to_string();
            }
            if lower.contains("package") {
                return "Maven 打包".to_string();
            }
            if lower.contains("spring-boot:run") {
                return "启动 Spring Boot".to_string();
            }
            if lower.contains("compile") {
                return "Maven 编译".to_string();
            }
            if lower.contains("test") {
                return "Maven 测试".to_string();
            }
        } else if lower.starts_with("pnpm") || lower.starts_with("npm") || lower.starts_with("yarn") {
            if lower.contains("dev") || lower.contains("serve") {
                return "启动开发服务".to_string();
            }
            if lower.contains("build") {
                return "前端构建打包".to_string();
            }
            if lower.contains("install") {
                return "安装前端依赖".to_string();
            }
        } else if lower.starts_with("cargo") {
            if lower.contains("test") {
                return "Cargo 测试".to_string();
            }
            if lower.contains("build") {
                return "Cargo 编译".to_string();
            }
        }
        let short: String = trimmed.chars().take(20).collect();
        if trimmed.chars().count() > 20 {
            format!("{short}…")
        } else {
            short
        }
    }

    /// Resolve all command presets for a specific repository & stack (pinned first,
    /// then per-repo dedicated presets, then stack presets, then `default`, then manifest commands).
    pub fn resolve_commands_for_repo(
        &self,
        workspace_id: Option<&str>,
        repo_id: Option<&str>,
        repo_kind: &str,
        typecheck_commands: &[String],
        setup_commands: &[String],
    ) -> Vec<ResolvedCommandPreset> {
        let mut out: Vec<ResolvedCommandPreset> = Vec::new();
        let mut seen_cmds = std::collections::HashSet::new();

        if let (Some(ws), Some(rid)) = (workspace_id, repo_id) {
            let key = Self::repo_preset_key(ws, rid);
            if let Some(list) = self.repo_id_command_presets.get(&key) {
                for (idx, p) in list.iter().enumerate() {
                    let cmd = p.command.trim();
                    if !cmd.is_empty() && seen_cmds.insert((cmd, p.working_dir.trim())) {
                        out.push(ResolvedCommandPreset {
                            scope: CommandPresetScope::Repo(key.clone()),
                            index: Some(idx),
                            preset: p.clone(),
                        });
                    }
                }
            }
        }
        if let Some(list) = self.repo_command_presets.get(repo_kind) {
            for (idx, p) in list.iter().enumerate() {
                let cmd = p.command.trim();
                if !cmd.is_empty() && seen_cmds.insert((cmd, p.working_dir.trim())) {
                    out.push(ResolvedCommandPreset {
                        scope: CommandPresetScope::Stack(repo_kind.to_string()),
                        index: Some(idx),
                        preset: p.clone(),
                    });
                }
            }
        }
        if repo_kind != "default" {
            if let Some(list) = self.repo_command_presets.get("default") {
                for (idx, p) in list.iter().enumerate() {
                    let cmd = p.command.trim();
                    if !cmd.is_empty() && seen_cmds.insert((cmd, p.working_dir.trim())) {
                        out.push(ResolvedCommandPreset {
                            scope: CommandPresetScope::Stack("default".to_string()),
                            index: Some(idx),
                            preset: p.clone(),
                        });
                    }
                }
            }
        }
        for cmd in typecheck_commands {
            let trimmed = cmd.trim();
            if !trimmed.is_empty() && seen_cmds.insert((trimmed, "")) {
                out.push(ResolvedCommandPreset {
                    scope: CommandPresetScope::Manifest,
                    index: None,
                    preset: CommandPreset {
                        label: format!("项目校验 · {}", trimmed.chars().take(20).collect::<String>()),
                        command: trimmed.to_string(),
                        working_dir: String::new(),
                        target: CommandRunTarget::Embedded,
                        pinned: false,
                    },
                });
            }
        }
        for cmd in setup_commands {
            let trimmed = cmd.trim();
            if !trimmed.is_empty() && seen_cmds.insert((trimmed, "")) {
                out.push(ResolvedCommandPreset {
                    scope: CommandPresetScope::Manifest,
                    index: None,
                    preset: CommandPreset {
                        label: format!("环境初始化 · {}", trimmed.chars().take(18).collect::<String>()),
                        command: trimmed.to_string(),
                        working_dir: String::new(),
                        target: CommandRunTarget::Embedded,
                        pinned: false,
                    },
                });
            }
        }

        // Stable sort: pinned commands first, preserving scope priority within each group.
        out.sort_by_key(|item| !item.preset.pinned);
        out
    }

    /// Resolve deduplicated quick command presets for a repository kind, merging
    /// user-configured presets with manifest `typecheck_commands` and `worktree_setup_commands`.
    pub fn presets_for_repo_kind(
        &self,
        repo_kind: &str,
        typecheck_commands: &[String],
        setup_commands: &[String],
    ) -> Vec<CommandPreset> {
        self.resolve_commands_for_repo(None, None, repo_kind, typecheck_commands, setup_commands)
            .into_iter()
            .map(|r| r.preset)
            .collect()
    }

    /// Guard actions from a menu or editor that predates another window's changes.
    pub fn ensure_command_current(
        &self,
        scope: &CommandPresetScope,
        index: usize,
        expected: &CommandPreset,
    ) -> std::io::Result<()> {
        let list = match scope {
            CommandPresetScope::Repo(key) => self.repo_id_command_presets.get(key),
            CommandPresetScope::Stack(key) => self.repo_command_presets.get(key),
            CommandPresetScope::Manifest => None,
        };
        if list.and_then(|items| items.get(index)) != Some(expected) {
            return Err(std::io::Error::other("命令已变动，请重新编辑"));
        }
        Ok(())
    }

    /// Validate source and destination before moving a command between scopes.
    pub fn save_command_edit(
        &mut self,
        scope: &CommandPresetScope,
        editing: Option<&(CommandPresetScope, usize, CommandPreset)>,
        mut preset: CommandPreset,
    ) -> std::io::Result<()> {
        let list = match scope {
            CommandPresetScope::Repo(key) => self.repo_id_command_presets.get(key),
            CommandPresetScope::Stack(key) => self.repo_command_presets.get(key),
            CommandPresetScope::Manifest => return Err(std::io::Error::other("项目清单只读")),
        };
        if preset.command.trim().is_empty() || preset.command.chars().any(char::is_control)
            || preset.label.chars().any(char::is_control)
            || preset.working_dir.chars().any(char::is_control)
        {
            return Err(std::io::Error::other("请输入单行命令，路径不能含控制字符"));
        }
        let mut index = None;
        if let Some((old_scope, i, old)) = editing {
            self.ensure_command_current(old_scope, *i, old)?;
            preset.pinned = old.pinned;
            index = (scope == old_scope).then_some(*i);
        }
        if list.is_some_and(|l| l.iter().enumerate().any(|(i, p)| {
            Some(i) != index && p.command.trim() == preset.command.trim()
                && p.working_dir.trim() == preset.working_dir.trim()
        })) {
            return Err(std::io::Error::other("此目录已有相同命令，请直接编辑"));
        }
        if let Some((old_scope, i, _)) = editing && old_scope != scope {
            self.remove_command_preset(old_scope, *i);
        }
        self.upsert_command_preset(scope, index, preset);
        Ok(())
    }

    /// Add or update a command preset in the chosen scope (`Repo` or `Stack`).
    pub fn upsert_command_preset(
        &mut self,
        scope: &CommandPresetScope,
        edit_index: Option<usize>,
        preset: CommandPreset,
    ) {
        let map = match scope {
            CommandPresetScope::Repo(k) => self.repo_id_command_presets.entry(k.clone()).or_default(),
            CommandPresetScope::Stack(k) => self.repo_command_presets.entry(k.clone()).or_default(),
            CommandPresetScope::Manifest => return,
        };
        if let Some(idx) = edit_index {
            if idx < map.len() {
                map[idx] = preset;
                return;
            }
        }
        if let Some(existing) = map.iter_mut().find(|p| {
            p.command.trim() == preset.command.trim() && p.working_dir.trim() == preset.working_dir.trim()
        }) {
            *existing = preset;
        } else {
            map.push(preset);
        }
    }

    /// Delete a command preset by scope and index.
    pub fn remove_command_preset(&mut self, scope: &CommandPresetScope, index: usize) -> Option<CommandPreset> {
        let list = match scope {
            CommandPresetScope::Repo(k) => self.repo_id_command_presets.get_mut(k)?,
            CommandPresetScope::Stack(k) => self.repo_command_presets.get_mut(k)?,
            CommandPresetScope::Manifest => return None,
        };
        if index < list.len() {
            Some(list.remove(index))
        } else {
            None
        }
    }

    /// Toggle pinned state on a command preset.
    pub fn toggle_pin_command_preset(&mut self, scope: &CommandPresetScope, index: usize) -> Option<bool> {
        let list = match scope {
            CommandPresetScope::Repo(k) => self.repo_id_command_presets.get_mut(k)?,
            CommandPresetScope::Stack(k) => self.repo_command_presets.get_mut(k)?,
            CommandPresetScope::Manifest => return None,
        };
        let item = list.get_mut(index)?;
        item.pinned = !item.pinned;
        Some(item.pinned)
    }

    /// Record a command into persisted recent history (deduplicated MRU, max 12 items).
    pub fn record_recent_command(&mut self, cmd: &str) {
        self.record_recent_command_in(cmd, "");
    }

    /// Deduplicate only exact command-and-directory pairs.
    pub fn record_recent_command_in(&mut self, cmd: &str, working_dir: &str) {
        let trimmed = cmd.trim();
        if trimmed.is_empty() {
            return;
        }
        let dir = working_dir.trim();
        self.recent_commands.retain(|c| c.parts() != (trimmed, dir));
        let entry = if dir.is_empty() {
            RecentCommand::Unbound(trimmed.into())
        } else {
            RecentCommand::Bound { command: trimmed.into(), working_dir: dir.into() }
        };
        self.recent_commands.insert(0, entry);
        self.recent_commands.truncate(12);
    }

    /// Return saved multi-repo compound run groups for `workspace_id` (pinned first).
    pub fn compound_commands_for_workspace(&self, workspace_id: &str) -> Vec<CompoundCommandGroup> {
        let mut out = self
            .compound_commands
            .get(workspace_id)
            .cloned()
            .unwrap_or_default();
        out.sort_by_key(|g| !g.pinned);
        out
    }

    /// Synthesize a smart default compound run group for a requirement's bound `(repo_id, repo_kind)` pairs.
    pub fn synthesize_compound_group_for_repos(
        &self,
        workspace_id: &str,
        repos: &[(String, String)],
        override_repo: Option<(&str, &str, &str)>,
        default_target: CommandRunTarget,
    ) -> CompoundCommandGroup {
        let mut steps = Vec::new();
        let mut names = Vec::new();
        for (repo_id, repo_kind) in repos {
            let cmd = if let Some((ov_repo, ov_cmd, dir)) = override_repo {
                if ov_repo == repo_id && !ov_cmd.trim().is_empty() {
                    Some((ov_cmd.trim().to_string(), default_target, dir.trim().to_string()))
                } else {
                    None
                }
            } else {
                None
            }
            .or_else(|| {
                self.resolve_commands_for_repo(Some(workspace_id), Some(repo_id), repo_kind, &[], &[])
                    .into_iter()
                    .next()
                    .map(|r| (r.preset.command, r.preset.target, r.preset.working_dir))
            });

            if let Some((command, target, working_dir)) = cmd {
                names.push(repo_id.clone());
                steps.push(CompoundCommandStep {
                    repo_id: repo_id.clone(),
                    command,
                    working_dir,
                    target,
                });
            }
        }
        let joined = names.join(" + ");
        CompoundCommandGroup {
            id: format!("compound-{}", names.join("-")),
            label: if joined.is_empty() {
                "跨仓联调".to_string()
            } else {
                format!("联调 {joined}")
            },
            steps,
            pinned: false,
        }
    }

    /// Save or update a multi-repo compound run group under `workspace_id`.
    pub fn upsert_compound_command(&mut self, workspace_id: &str, mut group: CompoundCommandGroup) {
        group.label = group.label.trim().to_string();
        if group.label.is_empty() || group.steps.is_empty() {
            return;
        }
        if group.id.trim().is_empty() {
            group.id = format!(
                "compound-{}",
                group
                    .steps
                    .iter()
                    .map(|s| s.repo_id.as_str())
                    .collect::<Vec<_>>()
                    .join("-")
            );
        }
        let list = self
            .compound_commands
            .entry(workspace_id.to_string())
            .or_default();
        if let Some(existing) = list
            .iter_mut()
            .find(|g| g.id == group.id || g.label == group.label)
        {
            *existing = group;
        } else {
            list.push(group);
        }
    }

    /// Remove a saved compound command group by ID.
    pub fn remove_compound_command(&mut self, workspace_id: &str, group_id: &str) -> bool {
        let Some(list) = self.compound_commands.get_mut(workspace_id) else {
            return false;
        };
        let before = list.len();
        list.retain(|g| g.id != group_id);
        list.len() != before
    }
    /// Resolve the active commit message template honoring preset & req-id toggle.
    pub fn active_commit_template(&self) -> String {
        let base = match self.commit_message_preset {
            CommitMessagePreset::Custom => {
                if self.commit_message_template.trim().is_empty() {
                    CommitMessagePreset::ConventionalWithReq.template().to_string()
                } else {
                    self.commit_message_template.clone()
                }
            }
            preset => preset.template().to_string(),
        };
        if !self.commit_message_include_req_id {
            base.replace(" [{req_id}]", "")
                .replace("[{req_id}] ", "")
                .replace("{req_id}", "")
                .trim()
                .to_string()
        } else {
            base
        }
    }

    /// Return the currently selected enabled AI / Agent profile (if any).
    pub fn default_ai_agent(&self) -> Option<&AiAgentProfile> {
        if self.default_ai_agent_id.eq_ignore_ascii_case("builtin") {
            return None;
        }
        self.ai_agents
            .iter()
            .find(|a| a.enabled && a.id == self.default_ai_agent_id)
            .or_else(|| self.ai_agents.iter().find(|a| a.enabled))
    }

    /// Insert or update a configured AI / Agent profile by `id`.
    pub fn upsert_ai_agent(&mut self, profile: AiAgentProfile) {
        if let Some(existing) = self.ai_agents.iter_mut().find(|a| a.id == profile.id) {
            *existing = profile;
        } else {
            self.ai_agents.push(profile);
        }
    }

    /// Remove an AI / Agent profile by `id`.
    pub fn remove_ai_agent(&mut self, id: &str) -> bool {
        let before = self.ai_agents.len();
        self.ai_agents.retain(|a| a.id != id);
        if self.default_ai_agent_id == id {
            self.default_ai_agent_id = self
                .ai_agents
                .first()
                .map(|a| a.id.clone())
                .unwrap_or_else(|| "builtin".to_string());
        }
        self.ai_agents.len() != before
    }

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

#[cfg(test)]
mod workflow_rule_tests {
    use super::*;

    /// Old profiles must retain their naming rules without enabling a template.
    #[test]
    fn old_workflow_settings_accept_and_round_trip_multiline_templates() {
        let mut rule: WorkflowConfigRule = serde_json::from_str(
            r#"{"req_id_prefix":"BUG-","auto_run_setup_commands":false}"#,
        )
        .unwrap();
        assert_eq!(rule.req_id_prefix, "BUG-");
        assert!(!rule.auto_run_setup_commands);
        assert_eq!(rule.slug_delimiter, "__");
        assert!(rule.requirement_template.is_empty());
        assert!(rule.document_template.is_empty());

        rule.requirement_template = "背景：\n\n验收：\n".into();
        rule.document_template = "# 标题\n\n    示例\n".into();
        let json = serde_json::to_string(&rule).unwrap();
        assert_eq!(serde_json::from_str::<WorkflowConfigRule>(&json).unwrap(), rule);
    }

    /// Reopening a form never overwrites the user's draft or trims Markdown indentation.
    #[test]
    fn workflow_prefill_only_targets_blank_bodies() {
        let body = "    原样保留\n\n";
        assert_eq!(WorkflowConfigRule::prefill(body, " \n"), Some(body));
        assert_eq!(WorkflowConfigRule::prefill(body, "草稿"), None);
        assert_eq!(WorkflowConfigRule::prefill(" \t\n", ""), None);
    }

    /// The scanner splits at the first delimiter, and a slug also becomes a path and Git ref.
    #[test]
    fn workflow_naming_rejects_invalid_or_ambiguous_components() {
        let mut rule = WorkflowConfigRule::default();
        assert!(rule.validate_naming().is_ok());
        for prefix in ["", "../../", ".hidden", "-flag", "BAD ID", "REQ__"] {
            rule.req_id_prefix = prefix.into();
            assert!(rule.validate_naming().is_err(), "{prefix}");
        }
        rule.req_id_prefix = "任务-".into();
        for delimiter in ["", "-", "/", "..", "1", " "] {
            rule.slug_delimiter = delimiter.into();
            assert!(rule.validate_naming().is_err(), "{delimiter}");
        }
        rule.slug_delimiter = "--".into();
        for prefix in ["/", "../", "-b/", "bug//", "a@{b/", "bad.lock/", "a?", "dev/.git/"] {
            rule.branch_prefix = prefix.into();
            assert!(rule.validate_naming().is_err(), "{prefix}");
        }
        for prefix in ["", "版本/迭代/", "feature-"] {
            rule.branch_prefix = prefix.into();
            assert!(rule.validate_naming().is_ok());
        }
    }
}
