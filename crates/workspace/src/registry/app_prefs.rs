//! 全局应用与运行行为偏好（`<registry_dir>/app-prefs.json`）的持久化模型、归一化与时间格式化工具。

use super::{LocalRegistry, read_json, require_directory, write_json};
use gitspace_domain::history::PullStrategy;
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, io, path::PathBuf};

/// 启动、退出与通知中心全局偏好。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShellPrefs {
    /// 启动默认落点模式：`restore_last`（恢复上次视图）| `default_view`（始终打开默认首页）。
    #[serde(default = "default_startup_mode")]
    pub startup_view_mode: String,
    /// 新建工作区的默认首页视图键（`overview` | `work` | `git` | `ops` | `documents` | `mcp`）。
    #[serde(default = "default_home_view")]
    pub default_view: String,
    /// 退出时存在活跃终端或服务的处置方式：`ask` | `save_and_stop` | `stop_only`。
    #[serde(default = "default_quit_behavior")]
    pub quit_with_active_sessions: String,
    /// 打开工作区时是否自动恢复上次保存的终端/服务快照。
    #[serde(default)]
    pub auto_restore_bg_sessions: bool,
    /// 通知时间戳是否使用本机时区（关闭则使用 UTC）。
    #[serde(default = "default_true")]
    pub notify_use_local_time: bool,
    /// 通知中心保留条数上限（`20..=200`）。
    #[serde(default = "default_notify_max_items")]
    pub notify_max_items: usize,
}

impl Default for ShellPrefs {
    fn default() -> Self {
        Self {
            startup_view_mode: default_startup_mode(),
            default_view: default_home_view(),
            quit_with_active_sessions: default_quit_behavior(),
            auto_restore_bg_sessions: false,
            notify_use_local_time: true,
            notify_max_items: default_notify_max_items(),
        }
    }
}

/// 内置 PTY 终端与显示交互偏好。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TerminalPrefs {
    /// 终端回滚历史行数（`500..=20000`）。
    #[serde(default = "default_scrollback")]
    pub scrollback_lines: usize,
    /// 自定义 Shell 可执行文件路径（留空则自动读取 `$SHELL` 或系统默认 Shell）。
    #[serde(default)]
    pub shell_path: String,
    /// 是否以登录 Shell 方式启动（追加 `-l`）。
    #[serde(default)]
    pub login_shell: bool,
    /// 终端语言环境变量 `LANG`（默认 `zh_CN.UTF-8`）。
    #[serde(default = "default_term_lang")]
    pub lang: String,
    /// 启动终端时注入的附加环境变量。
    #[serde(default)]
    pub extra_env: BTreeMap<String, String>,
    /// 启动交互终端前是否移除 `CI` 与 `CLAUDECODE` 等自动化标记环境变量。
    #[serde(default = "default_true")]
    pub strip_ci_env: bool,
    /// 独立终端字体族（留空则继承全局代码字体）。
    #[serde(default)]
    pub font_family: String,
    /// 独立终端字号（`0` 表示继承全局代码字号；非零范围 `10..=24`）。
    #[serde(default)]
    pub font_size: u16,
    /// 终端行高倍率（百分数，`110..=200`，默认 `148` 表示 `1.48`）。
    #[serde(default = "default_line_height_x100")]
    pub line_height_x100: u16,
    /// 新建工作区默认是否开启不换行水平滚动模式。
    #[serde(default)]
    pub default_nowrap: bool,
    /// 不换行模式下分配给 PTY 的虚拟列宽（`160..=1024`）。
    #[serde(default = "default_nowrap_cols")]
    pub nowrap_cols: u16,
    /// Option/Alt 键 + ASCII 字符是否作为 Meta 键发送 ESC 前缀。
    #[serde(default = "default_true")]
    pub option_as_meta: bool,
    /// 鼠标拖选文本结束时是否自动复制至系统剪贴板。
    #[serde(default)]
    pub copy_on_select: bool,
}

impl Default for TerminalPrefs {
    fn default() -> Self {
        Self {
            scrollback_lines: default_scrollback(),
            shell_path: String::new(),
            login_shell: false,
            lang: default_term_lang(),
            extra_env: BTreeMap::new(),
            strip_ci_env: true,
            font_family: String::new(),
            font_size: 0,
            line_height_x100: default_line_height_x100(),
            default_nowrap: false,
            nowrap_cols: default_nowrap_cols(),
            option_as_meta: true,
            copy_on_select: false,
        }
    }
}

/// Git 视图默认偏好、差异上下文与远端传输全局开关。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct GitGlobalPrefs {
    /// 差异视图上下文行数（`1..=20`，默认 `3`）。
    #[serde(default = "default_diff_context")]
    pub diff_context_lines: u8,
    /// 新建工作区差异视图默认是否忽略空白差异。
    #[serde(default)]
    pub diff_ignore_whitespace: bool,
    /// 获取时是否自动清理远端已删除分支的本地跟踪引用（`--prune`）。
    #[serde(default)]
    pub fetch_prune: bool,
    /// 获取时是否一并同步远端标签（`--tags`）。
    #[serde(default)]
    pub fetch_tags: bool,
    /// 变基拉取前是否自动储藏并在结束后恢复未提交修改（`--autostash`）。
    #[serde(default)]
    pub pull_autostash: bool,
    /// 推送时是否附带可达的附注标签（`--follow-tags`）。
    #[serde(default)]
    pub push_follow_tags: bool,
    /// 建树时默认是否自动同步 `init.copy` / `init.link` 白名单文件（可被仓库策略覆盖）。
    #[serde(default = "default_true")]
    pub auto_sync_init_files: bool,
    /// 新建工作区默认是否开启纯净 Git 模式。
    #[serde(default)]
    pub default_pure_mode: bool,
    /// 新建工作区提交历史单页加载条数（`50..=1000`）。
    #[serde(default = "default_page_size")]
    pub default_page_size: usize,
    /// 新建工作区差异 Tab 展开宽度（`2` / `4` / `8`）。
    #[serde(default = "default_tab_width")]
    pub default_tab_width: u8,
    /// 新建工作区默认拉取整合策略。
    #[serde(default)]
    pub default_pull_strategy: PullStrategy,
}

impl Default for GitGlobalPrefs {
    fn default() -> Self {
        Self {
            diff_context_lines: default_diff_context(),
            diff_ignore_whitespace: false,
            fetch_prune: false,
            fetch_tags: false,
            pull_autostash: false,
            push_follow_tags: false,
            auto_sync_init_files: true,
            default_pure_mode: false,
            default_page_size: default_page_size(),
            default_tab_width: default_tab_width(),
            default_pull_strategy: PullStrategy::Rebase,
        }
    }
}

/// 运维命令运行资源、超时与日志缓冲全局偏好。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OpsPrefs {
    /// 非交互命令默认超时秒数（`30..=3600`）。
    #[serde(default = "default_ops_timeout")]
    pub default_timeout_secs: u64,
    /// 受管构建/初始化子进程默认 Node 堆上限（MiB，`512..=16384`）。
    #[serde(default = "default_node_heap_mb")]
    pub node_heap_mb: u32,
    /// 受管构建/初始化子进程默认 JVM 堆上限（MiB，`512..=16384`）。
    #[serde(default = "default_jvm_heap_mb")]
    pub jvm_heap_mb: u32,
    /// 是否启用 macOS 内存压力保护（压力升高时暂停新建受管步骤）。
    #[serde(default = "default_true")]
    pub vm_pressure_guard: bool,
    /// 命令输出缓冲保留最大行数（`200..=5000`）。
    #[serde(default = "default_max_log_lines")]
    pub max_log_lines: usize,
}

impl Default for OpsPrefs {
    fn default() -> Self {
        Self {
            default_timeout_secs: default_ops_timeout(),
            node_heap_mb: default_node_heap_mb(),
            jvm_heap_mb: default_jvm_heap_mb(),
            vm_pressure_guard: true,
            max_log_lines: default_max_log_lines(),
        }
    }
}

/// 文档库阅读、分组与自动暂存全局偏好。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DocumentsPrefs {
    /// 新建工作区文档默认视图模式：`reading` | `split` | `source`。
    #[serde(default = "default_doc_view")]
    pub default_view_mode: String,
    /// 新建工作区文档默认分组模式：`semantic` | `physical` | `flat`。
    #[serde(default = "default_doc_grouping")]
    pub default_grouping: String,
    /// 新建工作区文档默认右侧抽屉页签：`outline` | `properties` | `links` | `health`。
    #[serde(default = "default_doc_right_tab")]
    pub default_right_tab: String,
    /// 是否开启编辑草稿空闲自动暂存。
    #[serde(default = "default_true")]
    pub autosave_enabled: bool,
    /// 自动暂存空闲防抖秒数（`1..=30`）。
    #[serde(default = "default_autosave_delay")]
    pub autosave_delay_secs: u8,
}

impl Default for DocumentsPrefs {
    fn default() -> Self {
        Self {
            default_view_mode: default_doc_view(),
            default_grouping: default_doc_grouping(),
            default_right_tab: default_doc_right_tab(),
            autosave_enabled: true,
            autosave_delay_secs: default_autosave_delay(),
        }
    }
}

/// 需求工作台默认视图与分组偏好。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkPrefs {
    /// 新建工作区默认需求视图模式：`workbench` | `board`。
    #[serde(default = "default_work_view")]
    pub default_view_mode: String,
    /// 新建工作区默认需求分组：`directory_tree` | `status` | `repository` | `flat`。
    #[serde(default = "default_work_group")]
    pub default_group_by: String,
}

impl Default for WorkPrefs {
    fn default() -> Self {
        Self {
            default_view_mode: default_work_view(),
            default_group_by: default_work_group(),
        }
    }
}

/// MCP 配置导出默认作用域偏好。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpPrefs {
    /// 导出客户端配置的作用域模式：`pinned` | `auto_cwd` | `multi_workspace`。
    #[serde(default = "default_mcp_export_scope")]
    pub export_scope_mode: String,
}

impl Default for McpPrefs {
    fn default() -> Self {
        Self {
            export_scope_mode: default_mcp_export_scope(),
        }
    }
}

/// 全局应用与运行行为偏好根结构（存储于 `<registry_dir>/app-prefs.json`）。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppPrefsConfig {
    /// 结构版本。
    #[serde(default = "default_schema_version")]
    pub schema_version: u32,
    /// 启动、退出与通知偏好。
    #[serde(default)]
    pub shell: ShellPrefs,
    /// 内置 PTY 终端偏好。
    #[serde(default)]
    pub terminal: TerminalPrefs,
    /// Git 视图与传输默认偏好。
    #[serde(default)]
    pub git: GitGlobalPrefs,
    /// 运维命令资源与超时偏好。
    #[serde(default)]
    pub ops: OpsPrefs,
    /// 文档阅读与自动暂存偏好。
    #[serde(default)]
    pub documents: DocumentsPrefs,
    /// 需求工作台默认偏好。
    #[serde(default)]
    pub work: WorkPrefs,
    /// MCP 配置导出偏好。
    #[serde(default)]
    pub mcp: McpPrefs,
}

impl Default for AppPrefsConfig {
    fn default() -> Self {
        Self {
            schema_version: 1,
            shell: ShellPrefs::default(),
            terminal: TerminalPrefs::default(),
            git: GitGlobalPrefs::default(),
            ops: OpsPrefs::default(),
            documents: DocumentsPrefs::default(),
            work: WorkPrefs::default(),
            mcp: McpPrefs::default(),
        }
    }
}

impl AppPrefsConfig {
    /// 将所有枚举键与数值字段收敛到合法安全边界。
    pub fn normalize(&mut self) {
        self.schema_version = 1;
        if !matches!(
            self.shell.startup_view_mode.as_str(),
            "restore_last" | "default_view"
        ) {
            self.shell.startup_view_mode = default_startup_mode();
        }
        if !matches!(
            self.shell.default_view.as_str(),
            "overview" | "work" | "git" | "ops" | "documents" | "mcp"
        ) {
            self.shell.default_view = default_home_view();
        }
        if !matches!(
            self.shell.quit_with_active_sessions.as_str(),
            "ask" | "save_and_stop" | "stop_only"
        ) {
            self.shell.quit_with_active_sessions = default_quit_behavior();
        }
        self.shell.notify_max_items = self.shell.notify_max_items.clamp(20, 200);

        self.terminal.scrollback_lines = self.terminal.scrollback_lines.clamp(500, 20_000);
        let shell = self.terminal.shell_path.trim().to_owned();
        if !shell.is_empty()
            && (shell.chars().any(char::is_control) || !std::path::Path::new(&shell).is_absolute())
        {
            self.terminal.shell_path.clear();
        } else {
            self.terminal.shell_path = shell;
        }
        let lang_clean: String = self
            .terminal
            .lang
            .trim()
            .chars()
            .filter(|c| !c.is_control())
            .collect();
        self.terminal.lang = if lang_clean.is_empty() {
            default_term_lang()
        } else {
            lang_clean
        };
        self.terminal.extra_env.retain(|k, v| {
            let kt = k.trim();
            !kt.is_empty()
                && !v.chars().any(char::is_control)
                && crate::repo_ops::validate_env_entry(kt, v).is_ok()
        });
        self.terminal.font_family = self.terminal.font_family.trim().to_owned();
        if self.terminal.font_size != 0 {
            self.terminal.font_size = self.terminal.font_size.clamp(10, 24);
        }
        self.terminal.line_height_x100 = self.terminal.line_height_x100.clamp(110, 200);
        self.terminal.nowrap_cols = self.terminal.nowrap_cols.clamp(160, 1024);

        self.git.diff_context_lines = self.git.diff_context_lines.clamp(1, 20);
        self.git.default_page_size = self.git.default_page_size.clamp(50, 1000);
        if !matches!(self.git.default_tab_width, 2 | 4 | 8) {
            self.git.default_tab_width = 4;
        }

        self.ops.default_timeout_secs = self.ops.default_timeout_secs.clamp(30, 3600);
        self.ops.node_heap_mb = self.ops.node_heap_mb.clamp(512, 16_384);
        self.ops.jvm_heap_mb = self.ops.jvm_heap_mb.clamp(512, 16_384);
        self.ops.max_log_lines = self.ops.max_log_lines.clamp(200, 5000);

        if !matches!(
            self.documents.default_view_mode.as_str(),
            "reading" | "split" | "source"
        ) {
            self.documents.default_view_mode = default_doc_view();
        }
        if !matches!(
            self.documents.default_grouping.as_str(),
            "semantic" | "physical" | "flat"
        ) {
            self.documents.default_grouping = default_doc_grouping();
        }
        if !matches!(
            self.documents.default_right_tab.as_str(),
            "outline" | "properties" | "links" | "health"
        ) {
            self.documents.default_right_tab = default_doc_right_tab();
        }
        self.documents.autosave_delay_secs = self.documents.autosave_delay_secs.clamp(1, 30);

        if !matches!(self.work.default_view_mode.as_str(), "workbench" | "board") {
            self.work.default_view_mode = default_work_view();
        }
        if !matches!(
            self.work.default_group_by.as_str(),
            "directory_tree" | "status" | "repository" | "flat"
        ) {
            self.work.default_group_by = default_work_group();
        }

        if !matches!(
            self.mcp.export_scope_mode.as_str(),
            "pinned" | "auto_cwd" | "multi_workspace"
        ) {
            self.mcp.export_scope_mode = default_mcp_export_scope();
        }
    }
}

fn default_schema_version() -> u32 {
    1
}
fn default_true() -> bool {
    true
}
fn default_startup_mode() -> String {
    "restore_last".into()
}
fn default_home_view() -> String {
    "work".into()
}
fn default_quit_behavior() -> String {
    "ask".into()
}
fn default_notify_max_items() -> usize {
    60
}
fn default_scrollback() -> usize {
    2_000
}
fn default_term_lang() -> String {
    "zh_CN.UTF-8".into()
}
fn default_line_height_x100() -> u16 {
    148
}
fn default_nowrap_cols() -> u16 {
    512
}
fn default_diff_context() -> u8 {
    3
}
fn default_page_size() -> usize {
    200
}
fn default_tab_width() -> u8 {
    4
}
fn default_ops_timeout() -> u64 {
    180
}
fn default_node_heap_mb() -> u32 {
    4096
}
fn default_jvm_heap_mb() -> u32 {
    2048
}
fn default_max_log_lines() -> usize {
    800
}
fn default_doc_view() -> String {
    "reading".into()
}
fn default_doc_grouping() -> String {
    "semantic".into()
}
fn default_doc_right_tab() -> String {
    "outline".into()
}
fn default_autosave_delay() -> u8 {
    2
}
fn default_work_view() -> String {
    "workbench".into()
}
fn default_work_group() -> String {
    "directory_tree".into()
}
fn default_mcp_export_scope() -> String {
    "pinned".into()
}

/// 按本机时区或 UTC 格式化当前时间为 `HH:MM:SS`（基于 `jiff`，零 `unsafe`）。
pub fn format_now_hms(use_local: bool) -> String {
    if use_local {
        jiff::Zoned::now().strftime("%H:%M:%S").to_string()
    } else {
        jiff::Timestamp::now().strftime("%H:%M:%S").to_string()
    }
}

impl LocalRegistry {
    /// 全局应用偏好文件路径（`app-prefs.json`）。
    pub fn app_prefs_path(&self) -> PathBuf {
        self.directory.join("app-prefs.json")
    }

    /// 读取全局应用偏好；缺失返回默认值，文件损坏或版本不符时先备份现场再回退默认值。
    pub fn load_app_prefs(&self) -> io::Result<AppPrefsConfig> {
        if require_directory(&self.directory).is_err() {
            return Ok(AppPrefsConfig::default());
        }
        let path = self.app_prefs_path();
        match read_json::<AppPrefsConfig>(&path) {
            Ok(mut cfg) if cfg.schema_version == 1 => {
                cfg.normalize();
                Ok(cfg)
            }
            Ok(_) => {
                super::backup_corrupt_json(&path);
                Ok(AppPrefsConfig::default())
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(AppPrefsConfig::default()),
            Err(e) if e.kind() == io::ErrorKind::InvalidData => {
                super::backup_corrupt_json(&path);
                Ok(AppPrefsConfig::default())
            }
            Err(e) => Err(e),
        }
    }

    /// 原子保存全局应用偏好（先归一化参数并在登记锁下写盘）。
    pub fn save_app_prefs(&self, cfg: &AppPrefsConfig) -> io::Result<()> {
        self.save_app_prefs_checked(cfg, None)
    }

    /// 带可选前像指纹校验（CAS）的全局应用偏好保存入口。
    pub fn save_app_prefs_checked(
        &self,
        cfg: &AppPrefsConfig,
        expected: Option<&gitspace_application::policy::Fingerprint>,
    ) -> io::Result<()> {
        if self.pinned.is_some() {
            return Err(io::Error::other("受限工作区句柄不可修改全局应用偏好"));
        }
        self.ensure_registry_initialized()?;
        let mut normalized = cfg.clone();
        normalized.normalize();
        let _guard = self.lock_registry()?;
        let path = self.app_prefs_path();
        super::check_optional_file_cas(&path, expected)?;
        let overwrite = path.exists();
        write_json(&path, &normalized, overwrite)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn app_prefs_round_trip_normalize_and_recover_corrupt_file() -> io::Result<()> {
        let tmp = tempfile::tempdir()?;
        let db = LocalRegistry::at(tmp.path().join("data"));
        db.initialize()?;

        // 缺失时返回默认配置
        let def = db.load_app_prefs()?;
        assert_eq!(def, AppPrefsConfig::default());
        assert_eq!(def.terminal.scrollback_lines, 2_000);
        assert!(def.git.auto_sync_init_files);
        assert_eq!(def.mcp.export_scope_mode, "pinned");

        // 越界值应自动归一化
        let mut custom = def;
        custom.shell.startup_view_mode = "invalid".into();
        custom.shell.notify_max_items = 999;
        custom.terminal.scrollback_lines = 10;
        custom.terminal.shell_path = "relative/zsh".into();
        custom.terminal.lang = "en_US.UTF-8\n".into();
        custom
            .terminal
            .extra_env
            .insert("LD_PRELOAD".into(), "/tmp/evil.so".into());
        custom
            .terminal
            .extra_env
            .insert("DYLD_INSERT_LIBRARIES".into(), "/tmp/evil.dylib".into());
        custom
            .terminal
            .extra_env
            .insert("MY_SAFE_FLAG".into(), "1".into());
        custom.terminal.font_size = 99;
        custom.terminal.line_height_x100 = 50;
        custom.terminal.nowrap_cols = 4096;
        custom.git.diff_context_lines = 0;
        custom.git.default_tab_width = 3;
        custom.ops.default_timeout_secs = 5;
        custom.ops.max_log_lines = 99_999;
        custom.documents.autosave_delay_secs = 99;
        custom.mcp.export_scope_mode = "auto_cwd".into();
        db.save_app_prefs(&custom)?;

        let loaded = db.load_app_prefs()?;
        assert_eq!(loaded.shell.startup_view_mode, "restore_last");
        assert_eq!(loaded.shell.notify_max_items, 200);
        assert_eq!(loaded.terminal.scrollback_lines, 500);
        assert!(loaded.terminal.shell_path.is_empty());
        assert_eq!(loaded.terminal.lang, "en_US.UTF-8");
        assert!(!loaded.terminal.extra_env.contains_key("LD_PRELOAD"));
        assert!(
            !loaded
                .terminal
                .extra_env
                .contains_key("DYLD_INSERT_LIBRARIES")
        );
        assert_eq!(
            loaded
                .terminal
                .extra_env
                .get("MY_SAFE_FLAG")
                .map(String::as_str),
            Some("1")
        );
        assert_eq!(loaded.terminal.font_size, 24);
        assert_eq!(loaded.terminal.line_height_x100, 110);
        assert_eq!(loaded.terminal.nowrap_cols, 1024);
        assert_eq!(loaded.git.diff_context_lines, 1);
        assert_eq!(loaded.git.default_tab_width, 4);
        assert_eq!(loaded.ops.default_timeout_secs, 30);
        assert_eq!(loaded.ops.max_log_lines, 5000);
        assert_eq!(loaded.documents.autosave_delay_secs, 30);
        assert_eq!(loaded.mcp.export_scope_mode, "auto_cwd");

        // 损坏 JSON 应先备份并回退默认值
        std::fs::write(db.app_prefs_path(), "{corrupt")?;
        let recovered = db.load_app_prefs()?;
        assert_eq!(recovered, AppPrefsConfig::default());
        let has_bak = std::fs::read_dir(db.directory())?.any(|e| {
            e.ok()
                .and_then(|e| e.file_name().into_string().ok())
                .is_some_and(|n| n.starts_with("app-prefs.json.corrupt-"))
        });
        assert!(has_bak);

        // 时间格式化应输出 `HH:MM:SS`
        for use_local in [true, false] {
            let s = format_now_hms(use_local);
            assert_eq!(s.len(), 8, "{s}");
            assert_eq!(s.as_bytes()[2], b':');
            assert_eq!(s.as_bytes()[5], b':');
        }
        Ok(())
    }
}
