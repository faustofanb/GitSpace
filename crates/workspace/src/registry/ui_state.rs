//! 单工作区界面布局与视图偏好（`<workspace_uid>/ui-state.json`）的持久化模型与读写实现。

use super::*;

/// 上次退出时保存的后台命令或交互终端恢复条目（仅记录目录、检出相对路径与命令参数，不含环境变量或密钥）。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SavedBgSession {
    /// 简短展示标题（如 `dev`、`zsh`）。
    pub title: String,
    /// 展示命令行。
    pub display_cmd: String,
    /// 检出相对路径（相对于工作区根）。
    pub checkout_rel: String,
    /// 实际工作目录绝对路径。
    pub cwd: String,
    /// 是否为交互式 Shell 会话。
    pub is_shell: bool,
    /// 可重放的参数向量（交互式 Shell 为 `None`）。
    #[serde(default)]
    pub replay_argv: Option<Vec<String>>,
}

/// 单工作区可持久化的界面布局与视图偏好，严格隔离存储于 `<workspace_uid>/ui-state.json`，不含审批或正文。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkspaceUiState {
    /// 结构版本。
    pub schema_version: u32,
    /// 最后访问的一级视图：work | git | ops | documents | mcp。
    pub view: String,
    /// 详情栏停靠覆盖。
    pub pinned: Option<bool>,
    /// Git 页打开的检出相对路径顺序。
    pub git_tabs: Vec<String>,
    /// Git 页最后聚焦的检出相对路径。
    pub git_active: Option<String>,
    /// Git 引用树显隐覆盖。
    pub git_refs_visible: Option<bool>,
    /// Git 差异并排/统一覆盖。
    pub git_split: Option<bool>,
    /// Git 差异自动换行。
    pub git_wrap: Option<bool>,
    /// Git 差异完整上下文。
    pub git_full: Option<bool>,
    /// Git 文件面板是否采用树形展示。
    pub git_file_tree: bool,
    /// Git 变动详情是否停靠在下方（默认停靠右侧）。
    #[serde(default)]
    pub git_detail_bottom: bool,
    /// Git 左侧引用分栏分组顺序。
    #[serde(default)]
    pub git_ref_order: Vec<String>,
    /// Git 左侧引用分栏隐藏的分组键。
    #[serde(default)]
    pub git_ref_hidden: Vec<String>,
    /// 各仓库左侧引用分组排序方式：current_first | name | name_desc。
    #[serde(default)]
    pub git_ref_sort: String,
    /// 各仓库左侧分支显隐筛选持久化（仓库相对路径 → 选中的引用全名列表，空表示全部引用）。
    #[serde(default)]
    pub git_ref_anchors: std::collections::BTreeMap<String, Vec<String>>,
    /// 各仓库左侧分支隐藏黑名单持久化（仓库相对路径 → 被隐藏的引用全名列表，与白名单互斥）。
    #[serde(default)]
    pub git_ref_hidden_refs: std::collections::BTreeMap<String, Vec<String>>,
    /// 各规范仓库左侧隐藏的引用目录前缀（如 `refs/heads/feature/`），由该仓全部工作树继承并自动隐藏新分支。
    #[serde(default)]
    pub git_ref_hidden_prefixes: std::collections::BTreeMap<String, Vec<String>>,
    /// 工作区级全局隐藏引用规则（精确引用全名或以 `/` 结尾的目录前缀），由工作区全部仓库与工作树继承。
    #[serde(default)]
    pub git_workspace_hidden_ref_rules: Vec<String>,
    /// Git 左侧工作树名称是否允许自动换行显示。
    #[serde(default = "default_true")]
    pub git_worktree_wrap: bool,
    /// Git 工作树与主仓切换时是否复用已打开的同检出页签（关闭则新开页签）。
    #[serde(default = "default_true")]
    pub git_reuse_tab: bool,
    /// Git 提交历史是否显示作者列。
    #[serde(default = "default_true")]
    pub git_show_author: bool,
    /// Git 提交历史是否显示日期列。
    #[serde(default = "default_true")]
    pub git_show_date: bool,
    /// Git 提交历史是否显示提交号列。
    #[serde(default = "default_true")]
    pub git_show_sha: bool,
    /// Git 差异与文件预览是否启用语法高亮。
    #[serde(default = "default_true")]
    pub git_syntax_highlight: bool,
    /// 启动工作区时默认打开的一级视图。
    #[serde(default = "default_view_name")]
    pub default_view: String,
    /// Git 提交历史每页加载条数（50..=1000）。
    #[serde(default = "default_page_size")]
    pub git_page_size: usize,
    /// Git 提交时间是否使用相对时间格式（如「3 小时前」）。
    #[serde(default)]
    pub git_relative_time: bool,
    /// 差异视图中 Tab 展开宽度（2/4/8）。
    #[serde(default = "default_tab_width")]
    pub git_tab_width: u8,
    /// Git 差异变更行标记方式：both（行颜色 + +- 号）| color（仅行颜色）| sign（仅 +- 号）。
    #[serde(default = "default_diff_marker")]
    pub git_diff_marker_style: String,
    /// 只读补丁缓存字节预算（MiB）。
    #[serde(default = "default_cache_mb")]
    pub cache_budget_mb: usize,
    /// 后台并发读取槽位上限（2..=6）。
    #[serde(default = "default_concurrency")]
    pub read_concurrency: usize,
    /// 用户自定义快捷键显示映射（动作键 → 组合键）。
    #[serde(default)]
    pub custom_shortcuts: std::collections::BTreeMap<String, String>,
    /// 各仓库命令自定义显示顺序（仓库相对路径 → 按先后排列的命令策略键，如 `job.build`、`service.dev`）。
    #[serde(default)]
    pub repo_command_order: std::collections::BTreeMap<String, Vec<String>>,
    /// Git 提交历史作者列宽（px）。
    #[serde(default = "default_git_col_author")]
    pub git_col_author_w: u16,
    /// Git 提交历史日期列宽（px）。
    #[serde(default = "default_git_col_date")]
    pub git_col_date_w: u16,
    /// Git 提交历史提交号列宽（px）。
    #[serde(default = "default_git_col_sha")]
    pub git_col_sha_w: u16,
    /// Git 拉取与获取时是否同步所选远端的全部远程分支（`false` 仅当前检出分支，`true` 全部远端分支）。
    #[serde(default)]
    pub git_pull_all_branches: bool,
    /// Git 拉取时的整合策略（默认 `PullStrategy::Rebase`，可选 `PullStrategy::Merge`）。
    #[serde(default)]
    pub git_pull_strategy: gitspace_domain::history::PullStrategy,
    /// 纯净 Git 模式：开启后单仓 Git 操作跳过仓库策略、构建生成文件过滤、人工验收保护与需求锁定。
    #[serde(default)]
    pub git_pure_mode: bool,
    /// 用户在 CI/CD 视图手动清除状态时对应的最近运行 ID（重启后不再重复显示上次爆红）。
    #[serde(default)]
    pub cicd_dismissed_run_id: Option<String>,
    /// 文档目录树已折叠的节点键集合。
    #[serde(default)]
    pub doc_folded_dirs: Vec<String>,
    /// 文档目录树分组模式：`semantic` | `physical` | `flat`。
    #[serde(default = "default_doc_tree_grouping")]
    pub doc_tree_grouping: String,
    /// 文档右侧抽屉当前页签：`outline` | `properties` | `links` | `health`。
    #[serde(default = "default_doc_right_tab")]
    pub doc_right_tab: String,
    /// 文档左侧导航栏显隐覆盖。
    #[serde(default)]
    pub doc_sidebar_visible: Option<bool>,
    /// 文档默认视图模式：`reading` | `split` | `source`。
    #[serde(default = "default_doc_view_mode")]
    pub doc_view_mode: String,
    /// 上次退出时用户选择保留恢复的后台服务与交互终端快照列表。
    #[serde(default)]
    pub saved_bg_sessions: Vec<SavedBgSession>,
    /// 嵌入式终端是否启用不换行水平滚动模式。
    #[serde(default)]
    pub terminal_nowrap: bool,
    /// Git 差异视图是否忽略空白字符变更（`-w`）。
    #[serde(default)]
    pub git_ignore_ws: bool,
    /// 需求工作台默认视图模式：`workbench` | `board`。
    #[serde(default = "default_work_view_mode")]
    pub work_view_mode: String,
    /// 需求工作台默认分组：`directory_tree` | `status` | `repository` | `flat`。
    #[serde(default = "default_work_group_by")]
    pub work_group_by: String,
}

fn default_work_view_mode() -> String {
    "workbench".into()
}

fn default_work_group_by() -> String {
    "directory_tree".into()
}

fn default_doc_tree_grouping() -> String {
    "semantic".into()
}

fn default_doc_right_tab() -> String {
    "outline".into()
}

fn default_doc_view_mode() -> String {
    "reading".into()
}

fn default_git_col_author() -> u16 {
    96
}

fn default_git_col_date() -> u16 {
    82
}

fn default_git_col_sha() -> u16 {
    64
}

fn default_view_name() -> String {
    "work".into()
}

fn default_page_size() -> usize {
    200
}

fn default_tab_width() -> u8 {
    4
}

fn default_diff_marker() -> String {
    "both".into()
}

fn default_cache_mb() -> usize {
    12
}

fn default_concurrency() -> usize {
    3
}

impl Default for WorkspaceUiState {
    /// 新建工作区默认进入需求首页并开启差异自动换行。
    fn default() -> Self {
        Self {
            schema_version: 1,
            view: "work".into(),
            pinned: None,
            git_tabs: vec![],
            git_active: None,
            git_refs_visible: None,
            git_split: None,
            git_wrap: Some(true),
            git_full: None,
            git_file_tree: false,
            git_detail_bottom: false,
            git_ref_order: vec![],
            git_ref_hidden: vec![],
            git_ref_sort: String::new(),
            git_ref_anchors: std::collections::BTreeMap::new(),
            git_ref_hidden_refs: std::collections::BTreeMap::new(),
            git_ref_hidden_prefixes: std::collections::BTreeMap::new(),
            git_workspace_hidden_ref_rules: vec![],
            git_worktree_wrap: true,
            git_reuse_tab: true,
            git_show_author: true,
            git_show_date: true,
            git_show_sha: true,
            git_syntax_highlight: true,
            default_view: default_view_name(),
            git_page_size: default_page_size(),
            git_relative_time: false,
            git_tab_width: default_tab_width(),
            git_diff_marker_style: default_diff_marker(),
            cache_budget_mb: default_cache_mb(),
            read_concurrency: default_concurrency(),
            custom_shortcuts: std::collections::BTreeMap::new(),
            repo_command_order: std::collections::BTreeMap::new(),
            git_col_author_w: default_git_col_author(),
            git_col_date_w: default_git_col_date(),
            git_col_sha_w: default_git_col_sha(),
            git_pull_all_branches: false,
            git_pull_strategy: gitspace_domain::history::PullStrategy::Rebase,
            git_pure_mode: false,
            cicd_dismissed_run_id: None,
            doc_folded_dirs: Vec::new(),
            doc_tree_grouping: default_doc_tree_grouping(),
            doc_right_tab: default_doc_right_tab(),
            doc_sidebar_visible: None,
            doc_view_mode: default_doc_view_mode(),
            saved_bg_sessions: Vec::new(),
            terminal_nowrap: false,
            git_ignore_ws: false,
            work_view_mode: default_work_view_mode(),
            work_group_by: default_work_group_by(),
        }
    }
}

impl WorkspaceUiState {
    /// 基于全局应用偏好生成新建工作区的初始界面偏好。
    pub fn from_global_prefs(prefs: &super::AppPrefsConfig) -> Self {
        Self {
            default_view: prefs.shell.default_view.clone(),
            git_ignore_ws: prefs.git.diff_ignore_whitespace,
            git_pure_mode: prefs.git.default_pure_mode,
            git_page_size: prefs.git.default_page_size,
            git_tab_width: prefs.git.default_tab_width,
            git_pull_strategy: prefs.git.default_pull_strategy,
            doc_view_mode: prefs.documents.default_view_mode.clone(),
            doc_tree_grouping: prefs.documents.default_grouping.clone(),
            doc_right_tab: prefs.documents.default_right_tab.clone(),
            work_view_mode: prefs.work.default_view_mode.clone(),
            work_group_by: prefs.work.default_group_by.clone(),
            terminal_nowrap: prefs.terminal.default_nowrap,
            ..Self::default()
        }
    }
}

impl LocalRegistry {
    /// 读取单工作区界面布局状态；缺失时返回默认值，文件损坏或版本不符时先备份现场再回退默认值。
    pub fn load_ui_state(&self, key: WorkspaceKey) -> io::Result<WorkspaceUiState> {
        if self.pinned.as_ref().is_some_and(|scope| scope.key != key) {
            return Err(io::Error::other("超出授权工作区"));
        }
        let dir = self.folder(key);
        if require_directory(&dir).is_err() {
            let prefs = self.load_app_prefs().unwrap_or_default();
            return Ok(WorkspaceUiState::from_global_prefs(&prefs));
        }
        let path = dir.join("ui-state.json");
        match read_json::<WorkspaceUiState>(&path) {
            Ok(state) if state.schema_version == 1 => Ok(state),
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                let prefs = self.load_app_prefs().unwrap_or_default();
                Ok(WorkspaceUiState::from_global_prefs(&prefs))
            }
            Ok(_) => {
                super::backup_corrupt_json(&path);
                let prefs = self.load_app_prefs().unwrap_or_default();
                Ok(WorkspaceUiState::from_global_prefs(&prefs))
            }
            Err(e) if e.kind() == io::ErrorKind::InvalidData => {
                super::backup_corrupt_json(&path);
                let prefs = self.load_app_prefs().unwrap_or_default();
                Ok(WorkspaceUiState::from_global_prefs(&prefs))
            }
            Err(e) => Err(e),
        }
    }

    /// 内部无锁写入单工作区界面布局状态（调用方须已持有 `lock_ui_state(key)` 或 `lock_workspace(key)`）。
    pub(super) fn save_ui_state_unlocked(
        &self,
        key: WorkspaceKey,
        state: &WorkspaceUiState,
    ) -> io::Result<()> {
        if state.schema_version != 1 {
            return Err(io::Error::other("不支持的界面状态版本"));
        }
        let dir = self.folder(key);
        require_directory(&dir)?;
        write_json(&dir.join("ui-state.json"), state, true)
    }

    /// 保存单工作区界面布局状态。仅写入该工作区独立数据目录并持有独立 `ui-state.lock` 防并发覆写。
    pub fn save_ui_state(&self, key: WorkspaceKey, state: &WorkspaceUiState) -> io::Result<()> {
        if self.pinned.as_ref().is_some_and(|scope| scope.key != key) {
            return Err(io::Error::other("超出授权工作区"));
        }
        let _lock = self.lock_ui_state(key)?;
        self.save_ui_state_unlocked(key, state)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ui_state_saved_bg_sessions_and_nowrap_round_trip_and_legacy_compat()
    -> Result<(), Box<dyn std::error::Error>> {
        let legacy = serde_json::json!({
            "schema_version": 1,
            "view": "ops",
            "pinned": null,
            "git_tabs": [],
            "git_active": null,
            "git_refs_visible": null,
            "git_split": null,
            "git_wrap": true,
            "git_full": null,
            "git_file_tree": false
        });
        let parsed: WorkspaceUiState = serde_json::from_value(legacy)?;
        assert!(parsed.saved_bg_sessions.is_empty());
        assert!(!parsed.terminal_nowrap);

        let mut next = parsed;
        next.terminal_nowrap = true;
        next.saved_bg_sessions.push(SavedBgSession {
            title: "dev".into(),
            display_cmd: "pnpm dev".into(),
            checkout_rel: "web".into(),
            cwd: "/tmp/ws/web".into(),
            is_shell: false,
            replay_argv: Some(vec!["pnpm".into(), "dev".into()]),
        });
        let raw = serde_json::to_string(&next)?;
        let round: WorkspaceUiState = serde_json::from_str(&raw)?;
        assert_eq!(round, next);
        Ok(())
    }
}
