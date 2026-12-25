//! 本机新版登记。独立快照先落盘，只有成功替换索引才改变活动工作区。

pub(crate) mod actions;
pub(crate) mod checkpoints;
mod delivery;
pub(crate) mod documents;
mod editor;
pub(crate) mod handoff;
mod jobs;
pub mod mcp;
mod policy;
pub(crate) mod remote;
pub(crate) mod review;
mod rounds;
mod services;
pub(crate) mod spec_versions;
pub(crate) mod trees;
mod validation;

use gitspace_application::{Catalog, Registration, Registry, WorkspaceRef};
use gitspace_domain::{WorkspaceKey, discovery::DiscoveryConfig};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use std::{
    collections::BTreeMap,
    fs::{self, File},
    io::{self, Read, Write},
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

/// 全局索引与工作区数据分离。启动或预览不会创建文件。
#[derive(Clone, Debug)]
pub struct LocalRegistry {
    directory: PathBuf,
    /// 正式登记按工作区根分区，显式指定的隔离存储仍完全位于调用者指定目录。
    workspace_home_boundary: Option<PathBuf>,
    /// 仅供服务端在用户选定范围内查询和返工，不改登记表的活动指针。
    pub(crate) pinned: Option<WorkspaceRef>,
}

/// 窗口级工作区标签页持久化状态，仅保存稳定工作区键与排列顺序，不包含敏感路径或业务数据。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WindowTabs {
    /// 配置结构版本。
    pub schema_version: u32,
    /// 已打开的工作区标签顺序（无重复）。
    pub tabs: Vec<WorkspaceKey>,
    /// 最后聚焦的工作区标签。
    pub active: Option<WorkspaceKey>,
}

/// 文档库设置文件的镜像结构，供桌面设置表单与 `documents.json` 无损往返。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DocSettingsDraft {
    /// 配置结构版本。
    pub schema_version: u32,
    /// 可选自定义文档根路径（留空使用 `<工作区>/.gitspace-vault`）。
    pub root: Option<String>,
    /// 目录与文件名布局约定。
    #[serde(default)]
    pub layout: gitspace_domain::documents::Layout,
}

impl Default for DocSettingsDraft {
    /// 返回默认文档库布局配置。
    fn default() -> Self {
        Self {
            schema_version: 1,
            root: None,
            layout: gitspace_domain::documents::Layout::default(),
        }
    }
}

/// 行级代码批注与受管需求审阅文档 `review-notes.md` 的同步状态。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AnnotationSyncState {
    /// 仅保存在本地工作区（非受管需求树或未触发同步）。
    #[default]
    LocalOnly,
    /// 正在同步或等待重试。
    Pending,
    /// 已同步至受管需求审阅文档。
    Synced,
    /// 同步失败（本地批注仍安全保留）。
    Failed,
    /// 本地与官方审阅文档状态已分歧，需人工复核或恢复。
    Diverged,
}

/// 单工作区可持久化的 Git 差异行级批注，存储于 `<workspace_uid>/git-annotations.json`。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GitLineAnnotation {
    /// 批注唯一标识。
    pub id: uuid::Uuid,
    /// 所属检出相对工作区的路径。
    pub checkout_rel: String,
    /// 文件相对检出根的路径。
    pub file_path: String,
    /// 变更侧键（`working` / `index` / `new` / `conflict` / `commit:<short>`）。
    pub side_key: String,
    /// 是否锚定在左侧（旧版本/删除行）。
    pub left: bool,
    /// 目标源码行号（1-based）。
    pub line_no: usize,
    /// 创建时的代码行摘要。
    pub snippet: String,
    /// 锚定行原始全文（去换行，用于防漂移定位）。
    #[serde(default)]
    pub line_text: String,
    /// 锚定行上一行原始文本（用于行内容改写后的上下文重定位）。
    #[serde(default)]
    pub context_before: Option<String>,
    /// 锚定行下一行原始文本（用于行内容改写后的上下文重定位）。
    #[serde(default)]
    pub context_after: Option<String>,
    /// 批注正文。
    pub body: String,
    /// 是否已标记解决。
    #[serde(default)]
    pub resolved: bool,
    /// 可选关联需求编号（需求工作树内自动绑定）。
    #[serde(default)]
    pub linked_req_id: Option<String>,
    /// 可选关联的需求审阅文档 `review-notes.md` 批注唯一标识。
    #[serde(default)]
    pub linked_note_id: Option<uuid::Uuid>,
    /// 与官方需求审阅文档的同步状态（旧版 JSON 缺失时默认为 `local_only`）。
    #[serde(default)]
    pub sync_state: AnnotationSyncState,
    /// 最近一次同步失败或分歧原因摘要。
    #[serde(default)]
    pub sync_error: Option<String>,
    /// 创建时间（可读本地时间戳）。
    pub created_at: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct GitAnnotationsFile {
    schema_version: u32,
    #[serde(default)]
    items: Vec<GitLineAnnotation>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct CommandOriginsFile {
    schema_version: u32,
    #[serde(default)]
    scopes: crate::repo_ops::CommandOrigins,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct CommandMetasFile {
    schema_version: u32,
    #[serde(default)]
    scopes: crate::repo_ops::CommandMetas,
}

/// 单条带单调序号的外部刷新路径记录（有界环形缓冲，防止连续写覆盖路径）。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RefreshPathEvent {
    /// 发出该路径变更的刷新序号。
    pub seq: u64,
    /// 文档相对路径。
    pub path: String,
}

/// 外部工具（如 MCP 客户端）向桌面端发送的轻量工作区刷新信号（存储于 `<workspace_uid>/refresh-signal.json`）。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspaceRefreshSignal {
    /// 信号结构版本（当前固定为 `1`）。
    pub schema_version: u32,
    /// 工作区内单调递增的信号序号。
    pub seq: u64,
    /// 写入时间戳（Unix 毫秒）。
    pub updated_at_ms: u64,
    /// 建议刷新的视图范围（`git` / `work` / `documents` / `ops` / `all`）。
    #[serde(default)]
    pub scopes: Vec<String>,
    /// 各刷新范围最近一次被触达的单调序号（合并写入时保留其他范围历史序号不丢失）。
    #[serde(default)]
    pub scope_seqs: BTreeMap<String, u64>,
    /// 最近变更路径的有界环形记录（最多保留 64 条）。
    #[serde(default)]
    pub recent_paths: Vec<RefreshPathEvent>,
    /// 可选目标仓库相对路径或工作树路径提示。
    #[serde(default)]
    pub repo: Option<String>,
    /// 可选简短触发原因。
    #[serde(default)]
    pub reason: Option<String>,
    /// 可选发生变更的文档相对路径列表（供桌面端精准增量刷新）。
    #[serde(default)]
    pub paths: Vec<String>,
}

/// 全局页面与代码字体偏好配置（持久化于 `appearance.json`，不绑定单一工作区）。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppearanceConfig {
    /// 结构版本。
    #[serde(default = "default_appearance_schema")]
    pub schema_version: u32,
    /// 页面字体族名称（空串表示系统默认 `.SystemUIFont`）。
    #[serde(default)]
    pub ui_font_family: String,
    /// 页面基准字号（px，有效范围 `11..=18`）。
    #[serde(default = "default_ui_font_size")]
    pub ui_font_size: u16,
    /// 代码与终端等宽字体族名称（空串表示系统默认 `Menlo`）。
    #[serde(default)]
    pub code_font_family: String,
    /// 代码与终端等宽字号（px，有效范围 `10..=20`）。
    #[serde(default = "default_code_font_size")]
    pub code_font_size: u16,
    /// 文字清晰度/对比度档位（`standard` | `crisp` | `high`，默认 `crisp`）。
    #[serde(default = "default_text_clarity")]
    pub text_clarity: String,
    /// 页面基准字重（`normal` | `medium`，默认 `normal`；外接低分屏可选 `medium` 抗发虚）。
    #[serde(default = "default_ui_font_weight")]
    pub ui_font_weight: String,
    /// 界面主题预设 ID（内置 12 套毛泽东诗词意象主题，亦支持 `themes/*.json` 自定义 slug，默认 `snow-clear`）。
    #[serde(default = "default_theme_preset")]
    pub theme_preset: String,
    /// 顶部灵动状态胶囊宽度档位（`compact` | `standard` | `wide`，默认 `standard`）。
    #[serde(default = "default_island_width")]
    pub island_width: String,
    /// 右上角通知胶囊形状（`pill` | `square`，默认 `pill`）。
    #[serde(default = "default_capsule_shape")]
    pub capsule_shape: String,
    /// 右上角通知胶囊配色（`auto` | `obsidian` | `ocean` | `violet` | `emerald` | `amber` | `rose` | `custom`，默认 `auto`）。
    #[serde(default = "default_capsule_color")]
    pub capsule_color: String,
    /// 右上角通知胶囊自定义 6 位十六进制颜色（如 `#6366f1`）。
    #[serde(default)]
    pub capsule_custom_hex: String,
    /// 右上角通知胶囊表面材质（`subtle` | `tinted` | `solid`，默认 `subtle`）。
    #[serde(default = "default_capsule_surface")]
    pub capsule_surface: String,
    /// 通知在右上角胶囊高亮播报自动收起时长（秒，`0` 表示常驻，有效范围 `3..=15`，默认 `5`）。
    #[serde(default = "default_capsule_duration_secs")]
    pub capsule_duration_secs: u8,
    /// 主题艺术底图浓度档位（`off` | `subtle` | `standard` | `vivid`，默认 `standard`）。
    #[serde(default = "default_backdrop_intensity")]
    pub backdrop_intensity: String,
    /// 是否显示东方诗词方印、题句、装裱光丝与金石微角饰（默认开启）。
    #[serde(default = "default_true")]
    pub show_theme_ornaments: bool,
}

fn default_appearance_schema() -> u32 {
    1
}

fn default_ui_font_size() -> u16 {
    13
}

fn default_code_font_size() -> u16 {
    12
}

fn default_text_clarity() -> String {
    "crisp".to_owned()
}

fn default_ui_font_weight() -> String {
    "normal".to_owned()
}

fn default_theme_preset() -> String {
    "snow-clear".to_owned()
}

fn default_island_width() -> String {
    "standard".to_owned()
}

fn default_capsule_shape() -> String {
    "pill".to_owned()
}

fn default_capsule_color() -> String {
    "auto".to_owned()
}

fn default_capsule_surface() -> String {
    "subtle".to_owned()
}

fn default_capsule_duration_secs() -> u8 {
    5
}

fn default_backdrop_intensity() -> String {
    "standard".to_owned()
}

/// 校验并规范化可选 `#RRGGBB` 颜色字符串。
fn normalize_hex_color(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let digits = trimmed.strip_prefix('#').unwrap_or(trimmed);
    if digits.len() == 6 && digits.bytes().all(|b| b.is_ascii_hexdigit()) {
        format!("#{}", digits.to_ascii_lowercase())
    } else {
        String::new()
    }
}

impl Default for AppearanceConfig {
    /// 返回默认外观字体配置（系统 UI 字体 13px，Menlo 代码字体 12px，清晰锐利对比度，标准字重，「红装素裹 · 晴空」主题）。
    fn default() -> Self {
        Self {
            schema_version: 1,
            ui_font_family: String::new(),
            ui_font_size: default_ui_font_size(),
            code_font_family: String::new(),
            code_font_size: default_code_font_size(),
            text_clarity: default_text_clarity(),
            ui_font_weight: default_ui_font_weight(),
            theme_preset: default_theme_preset(),
            island_width: default_island_width(),
            capsule_shape: default_capsule_shape(),
            capsule_color: default_capsule_color(),
            capsule_custom_hex: String::new(),
            capsule_surface: default_capsule_surface(),
            capsule_duration_secs: default_capsule_duration_secs(),
            backdrop_intensity: default_backdrop_intensity(),
            show_theme_ornaments: true,
        }
    }
}

impl AppearanceConfig {
    /// 裁剪字体名称首尾空白并将字号、清晰度、字重与主题预设钳制/回退到合法范围内。
    pub fn normalized(&self) -> Self {
        let text_clarity = match self.text_clarity.trim() {
            "standard" => "standard",
            "high" => "high",
            _ => "crisp",
        }
        .to_owned();
        let ui_font_weight = match self.ui_font_weight.trim() {
            "medium" => "medium",
            _ => "normal",
        }
        .to_owned();
        let theme_preset = crate::themes::normalize_theme_id(&self.theme_preset);
        let island_width = match self.island_width.trim() {
            "compact" => "compact",
            "wide" => "wide",
            _ => "standard",
        }
        .to_owned();
        let capsule_shape = match self.capsule_shape.trim() {
            "square" => "square",
            _ => "pill",
        }
        .to_owned();
        let capsule_color = match self.capsule_color.trim() {
            "obsidian" => "obsidian",
            "ocean" => "ocean",
            "violet" => "violet",
            "emerald" => "emerald",
            "amber" => "amber",
            "rose" => "rose",
            "custom" => "custom",
            _ => "auto",
        }
        .to_owned();
        let capsule_custom_hex = normalize_hex_color(&self.capsule_custom_hex);
        let capsule_surface = match self.capsule_surface.trim() {
            "tinted" => "tinted",
            "solid" => "solid",
            _ => "subtle",
        }
        .to_owned();
        let capsule_duration_secs = if self.capsule_duration_secs == 0 {
            0
        } else {
            self.capsule_duration_secs.clamp(3, 15)
        };
        let backdrop_intensity = match self.backdrop_intensity.trim() {
            "off" => "off",
            "subtle" => "subtle",
            "vivid" => "vivid",
            _ => "standard",
        }
        .to_owned();
        Self {
            schema_version: 1,
            ui_font_family: self.ui_font_family.trim().to_owned(),
            ui_font_size: self.ui_font_size.clamp(11, 18),
            code_font_family: self.code_font_family.trim().to_owned(),
            code_font_size: self.code_font_size.clamp(10, 20),
            text_clarity,
            ui_font_weight,
            theme_preset,
            island_width,
            capsule_shape,
            capsule_color,
            capsule_custom_hex,
            capsule_surface,
            capsule_duration_secs,
            backdrop_intensity,
            show_theme_ornaments: self.show_theme_ornaments,
        }
    }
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

/// 供 `WorkspaceUiState` 默认启用的布尔开关复用。
fn default_true() -> bool {
    true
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
            cicd_dismissed_run_id: None,
            doc_folded_dirs: Vec::new(),
            doc_tree_grouping: default_doc_tree_grouping(),
            doc_right_tab: default_doc_right_tab(),
            doc_sidebar_visible: None,
            doc_view_mode: default_doc_view_mode(),
        }
    }
}

/// 入口文件的格式标识，意外重名、未知字段及未来版本均不得覆写。
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Index {
    format: String,
    schema_version: u32,
    catalog: Catalog,
}

impl Index {
    /// 仅将切换需要的身份和版本写入索引。
    fn new(catalog: &Catalog) -> Self {
        Self {
            format: "gitspace-native".into(),
            schema_version: 1,
            catalog: catalog.clone(),
        }
    }
}

impl LocalRegistry {
    /// 桌面与独立 MCP 按同一可执行文件定位项目，客户端的工作目录不参与选择。
    pub fn for_user() -> io::Result<Self> {
        let exe = std::env::current_exe()?;
        let explicit = std::env::var_os("GITSPACE_PROJECT_ROOT").map(PathBuf::from);
        let root = explicit
            .as_deref()
            .or_else(|| {
                exe.ancestors().skip(1).find(|p| {
                    p.join("Cargo.toml").is_file()
                        && p.join("crates/workspace/Cargo.toml").is_file()
                })
            })
            .ok_or_else(|| {
                io::Error::other(
                    "无法定位 GitSpace 项目根，请设置 GITSPACE_PROJECT_ROOT 为项目绝对路径",
                )
            })?;
        Self::in_project(root, dirs::home_dir().as_deref())
    }

    /// 只接受已存在的根。解析真实位置后拒绝用户目录、卷根和指向其他位置的缓存目录。
    fn in_project(root: &Path, home: Option<&Path>) -> io::Result<Self> {
        if !root.is_absolute() {
            return Err(io::Error::other("GitSpace 项目根必须为绝对路径"));
        }
        let root = root.canonicalize()?;
        require_directory(&root)?;
        let home = home
            .ok_or_else(|| io::Error::other("无法核对用户目录边界"))?
            .canonicalize()?;
        if root.parent().is_none() || root.starts_with(&home) {
            return Err(io::Error::other(
                "请将 GITSPACE_PROJECT_ROOT 指向用户目录以外的项目根",
            ));
        }
        let dir = root.join(".gitspace-local");
        match require_directory(&dir) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => (),
            other => other?,
        }
        Ok(Self {
            workspace_home_boundary: Some(home),
            ..Self::at(dir)
        })
    }

    /// 指定独占的新版目录，供装配和隔离测试使用。
    pub fn at(directory: PathBuf) -> Self {
        Self {
            directory,
            workspace_home_boundary: None,
            pinned: None,
        }
    }

    /// 向用户说明真实保存位置。
    pub fn directory(&self) -> &Path {
        &self.directory
    }

    /// 返回绑定到单一工作区快照版本的受限句柄。切到其他标签页不会令本句柄失效。
    pub fn scoped(&self, entry: WorkspaceRef) -> Self {
        Self {
            directory: self.directory.clone(),
            workspace_home_boundary: self.workspace_home_boundary.clone(),
            pinned: Some(entry),
        }
    }

    /// 轻量核验指定工作区登记与磁盘身份，不启动 Git 或扫描子仓。
    pub fn verify_workspace(&self, entry: &WorkspaceRef) -> io::Result<Registration> {
        let profile = self.read(entry)?;
        match crate::identity(&entry.root.path) {
            Ok(current) if current == entry.root => Ok(profile),
            Ok(_) => Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!(
                    "同路径的目录身份已变化，禁止自动接管同名目录，请核对原卷或重新扫描 · {}",
                    entry.root.path.display()
                ),
            )),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Err(io::Error::new(
                io::ErrorKind::NotFound,
                format!(
                    "工作区目录不存在或外置卷未挂载，请重新挂载后重试（不会自动绑定同名目录） · {}",
                    entry.root.path.display()
                ),
            )),
            Err(e) => Err(io::Error::new(
                e.kind(),
                format!("无法核对工作区目录 · {} · {e}", entry.root.path.display()),
            )),
        }
    }

    /// 读取窗口级标签页顺序与最后聚焦工作区；损坏或缺失时回退至全局活动区。
    pub fn load_window_tabs(&self, catalog: &Catalog) -> io::Result<WindowTabs> {
        let fallback = || WindowTabs {
            schema_version: 1,
            tabs: catalog.active.into_iter().collect(),
            active: catalog.active,
        };
        if require_directory(&self.directory).is_err() {
            return Ok(fallback());
        }
        let raw: WindowTabs = match read_json::<WindowTabs>(&self.directory.join("tabs.json")) {
            Ok(value) if value.schema_version == 1 => value,
            Ok(_) | Err(_) => return Ok(fallback()),
        };
        let mut seen = std::collections::BTreeSet::new();
        let tabs: Vec<WorkspaceKey> = raw
            .tabs
            .into_iter()
            .filter(|key| catalog.workspaces.iter().any(|w| w.key == *key))
            .filter(|key| seen.insert(*key))
            .collect();
        let active = raw
            .active
            .filter(|key| tabs.contains(key))
            .or_else(|| catalog.active.filter(|key| tabs.contains(key)))
            .or_else(|| tabs.first().copied());
        if tabs.is_empty() && catalog.active.is_some() {
            return Ok(fallback());
        }
        Ok(WindowTabs {
            schema_version: 1,
            tabs,
            active,
        })
    }

    /// 保存窗口级标签页顺序。受限句柄与未初始化数据目录均拒绝写入。
    pub fn save_window_tabs(&self, tabs: &WindowTabs) -> io::Result<()> {
        if self.pinned.is_some() {
            return Err(io::Error::other("受限句柄不可修改窗口标签状态"));
        }
        if tabs.schema_version != 1 {
            return Err(io::Error::other("不支持的标签状态版本"));
        }
        match require_directory(&self.directory) {
            Ok(()) => {}
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(e) => return Err(e),
        }
        let mut seen = std::collections::BTreeSet::new();
        let clean_tabs: Vec<WorkspaceKey> = tabs
            .tabs
            .iter()
            .copied()
            .filter(|key| seen.insert(*key))
            .collect();
        let active = tabs.active.filter(|key| clean_tabs.contains(key));
        let clean = WindowTabs {
            schema_version: 1,
            tabs: clean_tabs,
            active,
        };
        write_json(&self.directory.join("tabs.json"), &clean, true)
    }

    /// 读取单工作区界面布局状态；缺失或损坏时回退默认值，不阻断工作区打开。
    pub fn load_ui_state(&self, key: WorkspaceKey) -> io::Result<WorkspaceUiState> {
        if self.pinned.as_ref().is_some_and(|scope| scope.key != key) {
            return Err(io::Error::other("超出授权工作区"));
        }
        let dir = self.folder(key);
        if require_directory(&dir).is_err() {
            return Ok(WorkspaceUiState::default());
        }
        match read_json::<WorkspaceUiState>(&dir.join("ui-state.json")) {
            Ok(state) if state.schema_version == 1 => Ok(state),
            Ok(_) | Err(_) => Ok(WorkspaceUiState::default()),
        }
    }

    /// 内部无锁写入单工作区界面布局状态（调用方必须已持有 `lock_workspace(key)`）。
    fn save_ui_state_unlocked(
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

    /// 保存单工作区界面布局状态。仅写入该工作区独立数据目录并持有工作区短锁防并发覆写。
    pub fn save_ui_state(&self, key: WorkspaceKey, state: &WorkspaceUiState) -> io::Result<()> {
        if self.pinned.as_ref().is_some_and(|scope| scope.key != key) {
            return Err(io::Error::other("超出授权工作区"));
        }
        let _lock = self.lock_workspace(key)?;
        self.save_ui_state_unlocked(key, state)
    }

    /// 返回指定授权工作区在应用数据目录下的独立状态目录路径。
    pub fn workspace_data_dir(&self, key: WorkspaceKey) -> io::Result<PathBuf> {
        if self.pinned.as_ref().is_some_and(|scope| scope.key != key) {
            return Err(io::Error::other("超出授权工作区"));
        }
        let dir = self.checked_folder(key)?;
        require_directory(&dir)?;
        Ok(dir)
    }

    /// 读取指定工作区最新的外部刷新信号；目录或文件缺失、版本不兼容时返回 `Ok(None)`。
    pub fn load_refresh_signal(
        &self,
        key: WorkspaceKey,
    ) -> io::Result<Option<WorkspaceRefreshSignal>> {
        if self.pinned.as_ref().is_some_and(|scope| scope.key != key) {
            return Err(io::Error::other("超出授权工作区"));
        }
        let dir = self.folder(key);
        if require_directory(&dir).is_err() {
            return Ok(None);
        }
        match read_json::<WorkspaceRefreshSignal>(&dir.join("refresh-signal.json")) {
            Ok(sig) if sig.schema_version == 1 => Ok(Some(sig)),
            Ok(_) => Ok(None),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e),
        }
    }

    /// 原子递增并写入指定工作区的外部刷新信号（写入应用数据目录，不污染业务仓库）。
    pub fn emit_refresh_signal(
        &self,
        key: WorkspaceKey,
        scopes: &[&str],
        repo: Option<&str>,
        reason: Option<&str>,
    ) -> io::Result<WorkspaceRefreshSignal> {
        self.emit_refresh_signal_with_paths(key, scopes, repo, reason, &[])
    }

    /// 原子递增并写入带变更文档相对路径清单的外部刷新信号，供桌面端增量刷新或触发编辑态警示。
    pub fn emit_refresh_signal_with_paths(
        &self,
        key: WorkspaceKey,
        scopes: &[&str],
        repo: Option<&str>,
        reason: Option<&str>,
        paths: &[&str],
    ) -> io::Result<WorkspaceRefreshSignal> {
        if self.pinned.as_ref().is_some_and(|scope| scope.key != key) {
            return Err(io::Error::other("超出授权工作区"));
        }
        let _guard = self.lock_refresh_signal(key)?;
        let dir = self.folder(key);
        require_directory(&dir)?;
        let prev = match read_json::<WorkspaceRefreshSignal>(&dir.join("refresh-signal.json")) {
            Ok(sig) if sig.schema_version == 1 => Some(sig),
            _ => None,
        };
        let prev_seq = prev.as_ref().map_or(0, |s| s.seq);
        let new_seq = prev_seq.saturating_add(1);
        let mut normalized_scopes: Vec<String> = Vec::new();
        for s in scopes {
            let trimmed = s.trim();
            if !trimmed.is_empty() && !normalized_scopes.iter().any(|x| x == trimmed) {
                normalized_scopes.push(trimmed.to_owned());
            }
        }
        if normalized_scopes.is_empty() {
            normalized_scopes.push("git".to_owned());
        }
        let mut scope_seqs = prev
            .as_ref()
            .map(|s| s.scope_seqs.clone())
            .unwrap_or_default();
        for s in &normalized_scopes {
            if s == "all" {
                for target in ["git", "work", "documents", "ops", "all"] {
                    scope_seqs.insert(target.to_owned(), new_seq);
                }
            } else {
                scope_seqs.insert(s.clone(), new_seq);
            }
        }
        let normalized_paths: Vec<String> = paths
            .iter()
            .map(|p| p.trim())
            .filter(|p| !p.is_empty() && p.len() <= 240)
            .take(64)
            .map(ToOwned::to_owned)
            .collect();
        let mut recent_paths = prev.map(|s| s.recent_paths).unwrap_or_default();
        for p in &normalized_paths {
            recent_paths.push(RefreshPathEvent {
                seq: new_seq,
                path: p.clone(),
            });
        }
        if recent_paths.len() > 64 {
            let drop_n = recent_paths.len() - 64;
            recent_paths.drain(0..drop_n);
        }
        let updated_at_ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0);
        let sig = WorkspaceRefreshSignal {
            schema_version: 1,
            seq: new_seq,
            updated_at_ms,
            scopes: normalized_scopes,
            scope_seqs,
            recent_paths,
            repo: repo
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToOwned::to_owned),
            reason: reason
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToOwned::to_owned),
            paths: normalized_paths,
        };
        write_json(&dir.join("refresh-signal.json"), &sig, true)?;
        Ok(sig)
    }

    /// 读取指定工作区的 Git 行级批注列表；文件不存在时返回空列表。
    pub fn load_git_annotations(&self, key: WorkspaceKey) -> io::Result<Vec<GitLineAnnotation>> {
        if self.pinned.as_ref().is_some_and(|scope| scope.key != key) {
            return Err(io::Error::other("超出授权工作区"));
        }
        let dir = self.folder(key);
        require_directory(&dir)?;
        match read_json::<GitAnnotationsFile>(&dir.join("git-annotations.json")) {
            Ok(file) if file.schema_version == 1 || file.schema_version == 2 => Ok(file.items),
            Ok(_) => Err(io::Error::other("不支持的批注文件版本")),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Vec::new()),
            Err(e) => Err(e),
        }
    }

    /// 原子保存指定工作区的 Git 行级批注列表（仅限授权工作区）。
    pub fn save_git_annotations(
        &self,
        key: WorkspaceKey,
        items: &[GitLineAnnotation],
    ) -> io::Result<()> {
        if self.pinned.as_ref().is_some_and(|scope| scope.key != key) {
            return Err(io::Error::other("超出授权工作区"));
        }
        let _guard = self.lock_workspace(key)?;
        let dir = self.folder(key);
        require_directory(&dir)?;
        let file = GitAnnotationsFile {
            schema_version: 2,
            items: items.to_vec(),
        };
        write_json(&dir.join("git-annotations.json"), &file, true)
    }

    /// 在工作区锁中比对当前检出的打开版。其他仓与其他工作树的较新批注原样保留。
    pub fn save_checkout_annotations(
        &self,
        key: WorkspaceKey,
        checkout: &str,
        expected: &[GitLineAnnotation],
        items: &[GitLineAnnotation],
    ) -> io::Result<()> {
        self.check_scope(key)?;
        let _guard = self.lock_workspace(key)?;
        let mut current = self.load_git_annotations(key)?;
        let here = |n: &&GitLineAnnotation| n.checkout_rel == checkout;
        if !current.iter().filter(here).eq(expected.iter().filter(here)) {
            return Err(io::Error::other(
                "此检出的批注已在其他窗口更新，请保留输入并刷新",
            ));
        }
        current.retain(|n| n.checkout_rel != checkout);
        current.extend(items.iter().filter(here).cloned());
        write_json(
            &self.folder(key).join("git-annotations.json"),
            &GitAnnotationsFile {
                schema_version: 2,
                items: current,
            },
            true,
        )
    }

    /// 读取指定工作区的仓库命令来源标记（独立文件 `command-origins.json`）。
    pub fn load_command_origins(
        &self,
        key: WorkspaceKey,
    ) -> io::Result<crate::repo_ops::CommandOrigins> {
        if self.pinned.as_ref().is_some_and(|scope| scope.key != key) {
            return Err(io::Error::other("超出授权工作区"));
        }
        let dir = self.folder(key);
        require_directory(&dir)?;
        match read_json::<CommandOriginsFile>(&dir.join("command-origins.json")) {
            Ok(file) if file.schema_version == 1 => Ok(file.scopes),
            Ok(_) => Err(io::Error::other("不支持的命令来源文件版本")),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Default::default()),
            Err(e) => Err(e),
        }
    }

    /// 原子更新指定作用域（`""` 为工作区级，其余为仓库相对路径）下某条命令的来源标记（仅允许 `Manual` / `Ai` 或清除）。
    pub fn set_command_origin(
        &self,
        key: WorkspaceKey,
        scope_key: &str,
        policy_key: &str,
        origin: Option<crate::repo_ops::CommandOrigin>,
    ) -> io::Result<()> {
        if self.pinned.as_ref().is_some_and(|scope| scope.key != key) {
            return Err(io::Error::other("超出授权工作区"));
        }
        if let Some(o) = origin
            && !matches!(
                o,
                crate::repo_ops::CommandOrigin::Manual | crate::repo_ops::CommandOrigin::Ai
            )
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "仅允许持久化记录 manual 或 ai 命令来源",
            ));
        }
        let _guard = self.lock_workspace(key)?;
        self.set_command_origin_locked(key, scope_key, policy_key, origin)
    }

    /// 调用方须已持有 `lock_workspace(key)`：原子写入或移除单条命令来源标记。
    pub(crate) fn set_command_origin_locked(
        &self,
        key: WorkspaceKey,
        scope_key: &str,
        policy_key: &str,
        origin: Option<crate::repo_ops::CommandOrigin>,
    ) -> io::Result<()> {
        let dir = self.folder(key);
        require_directory(&dir)?;
        let path = dir.join("command-origins.json");
        let mut scopes = match read_json::<CommandOriginsFile>(&path) {
            Ok(file) if file.schema_version == 1 => file.scopes,
            Ok(_) => return Err(io::Error::other("不支持的命令来源文件版本")),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Default::default(),
            Err(e) => return Err(e),
        };
        match origin {
            Some(o) => {
                scopes
                    .entry(scope_key.to_owned())
                    .or_default()
                    .insert(policy_key.to_owned(), o);
            }
            None => {
                if let Some(map) = scopes.get_mut(scope_key) {
                    map.remove(policy_key);
                }
            }
        }
        scopes.retain(|_, m| !m.is_empty());
        let file = CommandOriginsFile {
            schema_version: 1,
            scopes,
        };
        write_json(&path, &file, true)
    }

    /// 读取指定工作区的仓库命令扩展元数据（独立文件 `command-meta.json`）。
    pub fn load_command_metas(
        &self,
        key: WorkspaceKey,
    ) -> io::Result<crate::repo_ops::CommandMetas> {
        if self.pinned.as_ref().is_some_and(|scope| scope.key != key) {
            return Err(io::Error::other("超出授权工作区"));
        }
        let dir = self.folder(key);
        require_directory(&dir)?;
        match read_json::<CommandMetasFile>(&dir.join("command-meta.json")) {
            Ok(file) if file.schema_version == 1 => Ok(file.scopes),
            Ok(_) => Err(io::Error::other("不支持的命令元数据文件版本")),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Default::default()),
            Err(e) => Err(e),
        }
    }

    /// 原子写入或移除指定作用域（`""` 为工作区级，其余为仓库相对路径）下某条命令的扩展元数据。
    pub fn set_command_meta(
        &self,
        key: WorkspaceKey,
        scope_key: &str,
        policy_key: &str,
        meta: Option<crate::repo_ops::RepoCommandMeta>,
    ) -> io::Result<()> {
        if self.pinned.as_ref().is_some_and(|scope| scope.key != key) {
            return Err(io::Error::other("超出授权工作区"));
        }
        let _guard = self.lock_workspace(key)?;
        self.set_command_meta_locked(key, scope_key, policy_key, meta)
    }

    /// 调用方须已持有 `lock_workspace(key)`：原子写入或移除单条命令扩展元数据。
    pub(crate) fn set_command_meta_locked(
        &self,
        key: WorkspaceKey,
        scope_key: &str,
        policy_key: &str,
        meta: Option<crate::repo_ops::RepoCommandMeta>,
    ) -> io::Result<()> {
        let dir = self.folder(key);
        require_directory(&dir)?;
        let path = dir.join("command-meta.json");
        let mut scopes = match read_json::<CommandMetasFile>(&path) {
            Ok(file) if file.schema_version == 1 => file.scopes,
            Ok(_) => return Err(io::Error::other("不支持的命令元数据文件版本")),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Default::default(),
            Err(e) => return Err(e),
        };
        match meta.filter(|m| !m.is_empty()) {
            Some(m) => {
                scopes
                    .entry(scope_key.to_owned())
                    .or_default()
                    .insert(policy_key.to_owned(), m);
            }
            None => {
                if let Some(map) = scopes.get_mut(scope_key) {
                    map.remove(policy_key);
                }
            }
        }
        scopes.retain(|_, m| !m.is_empty());
        let file = CommandMetasFile {
            schema_version: 1,
            scopes,
        };
        write_json(&path, &file, true)
    }

    /// 调用方持有登记锁，移除本批指定作用域的来源与元数据，每个文件至多保存一次。
    pub(crate) fn prune_command_metadata(
        &self,
        key: WorkspaceKey,
        scope: &str,
        keys: &std::collections::BTreeSet<&str>,
    ) -> io::Result<()> {
        let mut origins = self.load_command_origins(key)?;
        let mut metas = self.load_command_metas(key)?;
        let dir = self.folder(key);
        if let Some(layer) = origins.get_mut(scope) {
            layer.retain(|k, _| !keys.contains(k.as_str()));
            origins.retain(|_, m| !m.is_empty());
            write_json(
                &dir.join("command-origins.json"),
                &CommandOriginsFile {
                    schema_version: 1,
                    scopes: origins,
                },
                true,
            )?;
        }
        if let Some(layer) = metas.get_mut(scope) {
            layer.retain(|k, _| !keys.contains(k.as_str()));
            metas.retain(|_, m| !m.is_empty());
            write_json(
                &dir.join("command-meta.json"),
                &CommandMetasFile {
                    schema_version: 1,
                    scopes: metas,
                },
                true,
            )?;
        }
        Ok(())
    }

    /// 锁内核对勾选时的命令快照，整批更新本仓临时标记。来源与其它仓库保持不变。
    pub fn set_commands_temporary(
        &self,
        key: WorkspaceKey,
        repo: &str,
        root: &Path,
        commands: &[crate::RepoCommand],
        temporary: bool,
    ) -> io::Result<()> {
        use crate::repo_ops::{assemble_repo_commands_full, read_ops_policy};
        if repo.is_empty() || commands.is_empty() || commands.iter().any(|c| !c.repo_override) {
            return Err(io::Error::other("请选择本仓配置的命令"));
        }
        if self.pinned.as_ref().is_some_and(|scope| scope.key != key) {
            return Err(io::Error::other("超出授权工作区"));
        }
        let _guard = self.lock_workspace(key)?;
        let mut scopes = self.load_command_metas(key)?;
        let policy = read_ops_policy(self, key)?;
        let (actual, _) = assemble_repo_commands_full(self, key, root, repo, &policy);
        let layer = scopes.entry(repo.to_owned()).or_default();
        for cmd in commands {
            if !actual.contains(cmd) {
                return Err(io::Error::other(format!(
                    "命令 {} 已变化，请刷新后重选",
                    cmd.key
                )));
            }
            let meta = layer.entry(cmd.key.clone()).or_default();
            meta.temporary = temporary;
            if temporary {
                meta.show_in_shortcuts = None;
            } else {
                meta.requirement_id = None;
                meta.worktree_path = None;
            }
        }
        layer.retain(|_, m| !m.is_empty());
        scopes.retain(|_, l| !l.is_empty());
        write_json(
            &self.folder(key).join("command-meta.json"),
            &CommandMetasFile {
                schema_version: 1,
                scopes,
            },
            true,
        )
    }

    /// 更新 `ui-state.json` 中某仓库的命令自定义排序列表（供重命名、删除时同步维护，持工作区短锁防丢失更新）。
    pub fn update_repo_command_order(
        &self,
        key: WorkspaceKey,
        repo_rel: &str,
        transform: impl FnOnce(&mut Vec<String>),
    ) -> io::Result<()> {
        if self.pinned.as_ref().is_some_and(|scope| scope.key != key) {
            return Err(io::Error::other("超出授权工作区"));
        }
        let _lock = self.lock_workspace(key)?;
        let mut state = self.load_ui_state(key)?;
        if let Some(order) = state.repo_command_order.get_mut(repo_rel) {
            transform(order);
            if order.is_empty() {
                state.repo_command_order.remove(repo_rel);
            }
            self.save_ui_state_unlocked(key, &state)?;
        }
        Ok(())
    }

    /// 每个工作区只读取自身的可选差量，不使用客户目录中的历史清单。
    pub fn settings_path(&self, key: WorkspaceKey) -> PathBuf {
        self.folder(key).join("discovery.json")
    }

    /// 读取指定工作区配置文件原文（缺失时返回默认模板）。
    fn read_optional_config(
        &self,
        key: WorkspaceKey,
        path: PathBuf,
        fallback: &str,
    ) -> io::Result<String> {
        if self.pinned.as_ref().is_some_and(|scope| scope.key != key) {
            return Err(io::Error::other("超出授权工作区"));
        }
        let dir = self.folder(key);
        require_directory(&dir)?;
        match read_regular(&path, 512 * 1024) {
            Ok(bytes) => String::from_utf8(bytes)
                .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "配置文件不是有效 UTF-8")),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(fallback.to_owned()),
            Err(e) => Err(e),
        }
    }

    /// 读取本区发现配置（`discovery.json`）文本，缺失时返回默认 JSON。
    pub fn read_discovery_text(&self, key: WorkspaceKey) -> io::Result<String> {
        let default = serde_json::to_string_pretty(&DiscoveryConfig::default())
            .unwrap_or_else(|_| "{\n  \"schema_version\": 1\n}\n".into());
        self.read_optional_config(key, self.settings_path(key), &default)
    }

    /// 校验并原子保存本区发现配置（`discovery.json`）。
    pub fn save_discovery_text(&self, key: WorkspaceKey, raw: &str) -> io::Result<()> {
        if self.pinned.as_ref().is_some_and(|scope| scope.key != key) {
            return Err(io::Error::other("超出授权工作区"));
        }
        let dir = self.folder(key);
        require_directory(&dir)?;
        let trimmed = raw.trim();
        let config: DiscoveryConfig = if trimmed.is_empty() {
            DiscoveryConfig::default()
        } else {
            serde_json::from_str(trimmed).map_err(|e| {
                io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("发现配置格式错误 · {e}"),
                )
            })?
        };
        config.validate().map_err(io::Error::other)?;
        write_json(&self.settings_path(key), &config, true)
    }

    /// 读取本区策略草稿（`policy.json`）文本，缺失时返回最小合法草稿。
    pub fn read_policy_draft_text(&self, key: WorkspaceKey) -> io::Result<String> {
        let fallback = "{\n  \"schema_version\": 1\n}\n";
        self.read_optional_config(key, self.policy_path(key), fallback)
    }

    /// 校验 JSON 对象并原子保存策略草稿（不直接启用，仍须通过策略预览与确认）。
    pub fn save_policy_draft_text(&self, key: WorkspaceKey, raw: &str) -> io::Result<()> {
        if self.pinned.as_ref().is_some_and(|scope| scope.key != key) {
            return Err(io::Error::other("超出授权工作区"));
        }
        let dir = self.folder(key);
        require_directory(&dir)?;
        let value: serde_json::Value = serde_json::from_str(raw.trim()).map_err(|e| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                format!("策略草稿格式错误 · {e}"),
            )
        })?;
        if !value.is_object() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "策略草稿必须是 JSON 对象",
            ));
        }
        write_json(&self.policy_path(key), &value, true)
    }

    /// 读取本区文档库设置（`documents.json`）文本，缺失时返回默认模板。
    pub fn read_documents_settings_text(&self, key: WorkspaceKey) -> io::Result<String> {
        let fallback = "{\n  \"schema_version\": 1\n}\n";
        self.read_optional_config(key, self.document_settings(key), fallback)
    }

    /// 校验并原子保存本区文档库设置（`documents.json`），若已绑定 `vault.json` 则同步更新其 `layout` 并失效旧索引。
    pub fn save_documents_settings_text(&self, key: WorkspaceKey, raw: &str) -> io::Result<()> {
        self.apply_documents_settings(key, raw)
    }

    /// 供桌面端设置表单使用的发现配置解析与校验。
    pub fn parse_discovery(raw: &str) -> io::Result<DiscoveryConfig> {
        let cfg: DiscoveryConfig = serde_json::from_str(raw.trim()).map_err(|e| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                format!("发现配置 JSON 语法错误 · {e}"),
            )
        })?;
        cfg.validate()
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        Ok(cfg)
    }

    /// 供桌面端设置表单使用的发现配置格式化。
    pub fn format_discovery(cfg: &DiscoveryConfig) -> String {
        serde_json::to_string_pretty(cfg)
            .map(|mut s| {
                s.push('\n');
                s
            })
            .unwrap_or_else(|_| "{\n  \"schema_version\": 1\n}\n".into())
    }

    /// 供桌面端设置表单使用的策略配置解析与校验。
    pub fn parse_policy(raw: &str) -> io::Result<gitspace_domain::policy::Policy> {
        let pol: gitspace_domain::policy::Policy =
            serde_json::from_str(raw.trim()).map_err(|e| {
                io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("策略配置 JSON 语法错误 · {e}"),
                )
            })?;
        pol.validate()
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        Ok(pol)
    }

    /// 供桌面端设置表单使用的策略配置格式化。
    pub fn format_policy(pol: &gitspace_domain::policy::Policy) -> String {
        serde_json::to_string_pretty(pol)
            .map(|mut s| {
                s.push('\n');
                s
            })
            .unwrap_or_else(|_| "{\n  \"schema_version\": 1\n}\n".into())
    }

    /// 供桌面端设置表单使用的文档库配置解析与校验。
    pub fn parse_documents_settings(raw: &str) -> io::Result<DocSettingsDraft> {
        let doc: DocSettingsDraft = serde_json::from_str(raw.trim()).map_err(|e| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                format!("文档库配置 JSON 语法错误 · {e}"),
            )
        })?;
        if doc.schema_version != 1 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "不支持的文档库设置版本",
            ));
        }
        doc.layout
            .validate()
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        Ok(doc)
    }

    /// 供桌面端设置表单使用的文档库配置格式化。
    pub fn format_documents_settings(doc: &DocSettingsDraft) -> String {
        serde_json::to_string_pretty(doc)
            .map(|mut s| {
                s.push('\n');
                s
            })
            .unwrap_or_else(|_| "{\n  \"schema_version\": 1\n}\n".into())
    }

    /// 检查受限句柄是否允许访问指定工作区。
    pub(crate) fn check_scope(&self, key: WorkspaceKey) -> io::Result<()> {
        if self.pinned.as_ref().is_some_and(|scope| scope.key != key) {
            return Err(io::Error::other("超出授权工作区"));
        }
        self.checked_folder(key).map(|_| ())
    }

    /// 只用已核实的根和稳定 ID 定位。仅登记事务可初始化目录，读取时不采纳同路径替换或软链。
    fn workspace_folder(&self, entry: &WorkspaceRef, create: bool) -> io::Result<PathBuf> {
        let Some(home) = &self.workspace_home_boundary else {
            return Ok(self.directory.join(entry.key.0.to_string()));
        };
        let root = &entry.root.path;
        if root.parent().is_none() || root.starts_with(home) || crate::identity(root)? != entry.root
        {
            return Err(io::Error::other(
                "工作区根身份已变化或位于用户目录内，已停止访问",
            ));
        }
        let base = root.join(".gitspace-local");
        if create && !base.try_exists()? {
            private_directory(&base)?;
            // 忽略规则只写入本次新建的私有目录，不改业务仓的 .gitignore。
            File::create_new(base.join(".gitignore"))?.write_all(b"*\n")?;
        }
        require_directory(&base)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            let meta = base.symlink_metadata()?;
            if meta.uid() != home.metadata()?.uid() || meta.mode() & 0o077 != 0 {
                return Err(io::Error::other(
                    "工作区私有目录须归当前用户所有且仅本人可访问",
                ));
            }
        }
        let path = base.join(entry.key.0.to_string());
        if !create {
            require_directory(&path)?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::MetadataExt;
                let meta = path.symlink_metadata()?;
                if meta.uid() != home.metadata()?.uid() || meta.mode() & 0o077 != 0 {
                    return Err(io::Error::other("工作区配置子目录权限不安全"));
                }
            }
        }
        Ok(path)
    }

    /// 查询不依赖当前活动区，防止异步写入在切换标签页后错写到其他工作区。
    fn checked_folder(&self, key: WorkspaceKey) -> io::Result<PathBuf> {
        if self.workspace_home_boundary.is_none() {
            return Ok(self.directory.join(key.0.to_string()));
        }
        if self.pinned.as_ref().is_some_and(|scope| scope.key != key) {
            return Err(io::Error::other("超出授权工作区"));
        }
        let catalog = self.load()?;
        self.workspace_folder(catalog.find(key)?, false)
    }

    /// 兼容旧的纯路径接口。无法确认归属时使用系统拒绝的 NUL 路径，绝不回退至当前目录。
    pub(crate) fn folder(&self, key: WorkspaceKey) -> PathBuf {
        self.checked_folder(key)
            .unwrap_or_else(|_| PathBuf::from("\0"))
    }

    /// 一个索引版本只指向一个不可变快照。
    #[cfg(test)]
    fn snapshot_path(&self, entry: &WorkspaceRef) -> PathBuf {
        self.folder(entry.key)
            .join(format!("{}.json", entry.version))
    }

    /// 初次预览没有配置文件。已有区的错误应显式报告，不能静默改用默认值。
    pub(crate) fn discovery(&self, catalog: &Catalog, root: &Path) -> io::Result<DiscoveryConfig> {
        let Some(item) = catalog.workspaces.iter().find(|w| w.root.path == root) else {
            return Ok(DiscoveryConfig::default());
        };
        require_directory(&self.directory)?;
        require_directory(&self.folder(item.key))?;
        let path = self.settings_path(item.key);
        let config: DiscoveryConfig = match read_json(&path) {
            Ok(config) => config,
            Err(e) if e.kind() == io::ErrorKind::NotFound => DiscoveryConfig::default(),
            Err(e) => return Err(e),
        };
        config.validate().map_err(io::Error::other)?;
        Ok(config)
    }

    /// 全局外观与字体偏好文件路径（不绑定单一客户工作区）。
    pub fn appearance_path(&self) -> PathBuf {
        self.directory.join("appearance.json")
    }

    /// 读取全局外观与字体偏好；缺失或版本不符时返回默认值。
    pub fn load_appearance(&self) -> io::Result<AppearanceConfig> {
        if require_directory(&self.directory).is_err() {
            return Ok(AppearanceConfig::default());
        }
        match read_json::<AppearanceConfig>(&self.appearance_path()) {
            Ok(cfg) if cfg.schema_version == 1 => Ok(cfg.normalized()),
            Ok(_) | Err(_) => Ok(AppearanceConfig::default()),
        }
    }

    /// 原子保存全局外观与字体偏好。
    pub fn save_appearance(&self, cfg: &AppearanceConfig) -> io::Result<()> {
        if !self.directory.exists() {
            fs::create_dir_all(&self.directory)?;
        }
        let clean = cfg.normalized();
        write_json(&self.appearance_path(), &clean, true)
    }

    /// 全局自定义主题配置目录路径（`<data_dir>/themes`，不绑定单一客户工作区）。
    pub fn themes_dir(&self) -> PathBuf {
        self.directory.join("themes")
    }

    /// 确保全局自定义主题配置目录存在并返回其路径。
    pub fn ensure_themes_dir(&self) -> io::Result<PathBuf> {
        let dir = self.themes_dir();
        if !dir.exists() {
            fs::create_dir_all(&dir)?;
        }
        Ok(dir)
    }

    /// 扫描全局自定义主题目录并与 12 套内置毛泽东诗词主题合并。
    pub fn load_theme_catalog(&self) -> crate::themes::ThemeCatalog {
        crate::themes::load_theme_catalog_from_dir(&self.themes_dir())
    }

    /// 将指定主题导出为全局 `themes/` 目录下的自定义单主题 JSON 模板文件。
    pub fn export_theme_template(&self, spec: &crate::themes::ThemeSpec) -> io::Result<PathBuf> {
        let dir = self.ensure_themes_dir()?;
        crate::themes::export_theme_to_dir(&dir, spec)
    }

    /// 全局索引（`index.json`）与全局策略文件共用此锁；单工作区业务操作请改用 `lock_workspace(key)`。
    pub(crate) fn lock_registry(&self) -> io::Result<File> {
        require_directory(&self.directory)?;
        let lock_path = self.directory.join("registry.lock");
        Self::exclusive_with_budget(
            &lock_path,
            Duration::from_millis(1200),
            None,
            "登记表正在写入，请稍后重试",
        )
    }

    /// 按工作区隔离的独占写锁（避免多工作区之间或与全局登记表相互阻塞）。
    pub(crate) fn lock_workspace(&self, key: WorkspaceKey) -> io::Result<File> {
        let dir = self.folder(key);
        require_directory(&dir)?;
        Self::exclusive_with_budget(
            &dir.join("workspace.lock"),
            Duration::from_millis(1200),
            None,
            "工作区正在写入，请稍后重试",
        )
    }

    /// 机会式短超时工作区锁（用于只读探测时的可选自动绑定，避免同线程持锁下长阻塞）。
    pub(crate) fn try_lock_workspace(&self, key: WorkspaceKey) -> io::Result<File> {
        let dir = self.folder(key);
        require_directory(&dir)?;
        Self::exclusive_with_budget(
            &dir.join("workspace.lock"),
            Duration::from_millis(15),
            None,
            "工作区正在写入，请稍后重试",
        )
    }

    /// 独立轻量刷新信号锁（仅保护 `refresh-signal.json` 原子递增，不与扫描或 Git 争用）。
    fn lock_refresh_signal(&self, key: WorkspaceKey) -> io::Result<File> {
        let dir = self.folder(key);
        require_directory(&dir)?;
        Self::exclusive_with_budget(
            &dir.join("refresh-signal.lock"),
            Duration::from_millis(800),
            None,
            "刷新信号正在写入，请稍后重试",
        )
    }

    /// 独立 SQLite 文档索引投影锁（仅保护 `project_cancellable`，不阻塞文件读取与立项）。
    pub(crate) fn lock_vault_index(
        &self,
        key: WorkspaceKey,
        cancel: &crate::CancelToken,
    ) -> io::Result<File> {
        let dir = self.folder(key);
        require_directory(&dir)?;
        Self::exclusive_with_budget(
            &dir.join("vault-index.lock"),
            Duration::from_millis(600),
            Some(cancel),
            "文档索引正在更新，请稍后重试",
        )
    }

    /// 物理仓和资源门禁保留短超时快速失败锁（不掩盖真实系统/权限错误）。
    fn exclusive(lock_path: &Path) -> io::Result<File> {
        Self::exclusive_with_budget(
            lock_path,
            Duration::from_millis(45),
            None,
            "目标资源正在使用中，请稍后重试",
        )
    }

    /// 有界指数退避与可取消的文件锁获取；严格区分瞬态争用（`WouldBlock`）与真实 I/O 异常。
    fn exclusive_with_budget(
        lock_path: &Path,
        max_wait: Duration,
        cancel: Option<&crate::CancelToken>,
        busy_msg: &str,
    ) -> io::Result<File> {
        if let Ok(meta) = lock_path.symlink_metadata()
            && !meta.is_file()
        {
            return Err(io::Error::other("锁文件不是普通文件"));
        }
        let mut options = File::options();
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
        }
        let lock = options
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(lock_path)?;
        let started = Instant::now();
        let mut step_ms = 10u64;
        loop {
            match lock.try_lock() {
                Ok(()) => return Ok(lock),
                Err(std::fs::TryLockError::WouldBlock) => {
                    if cancel.is_some_and(crate::CancelToken::is_cancelled) {
                        return Err(io::Error::new(
                            io::ErrorKind::Interrupted,
                            "等待文件锁已取消",
                        ));
                    }
                    let elapsed = started.elapsed();
                    if elapsed >= max_wait {
                        return Err(io::Error::new(io::ErrorKind::WouldBlock, busy_msg));
                    }
                    let remain = max_wait.saturating_sub(elapsed);
                    std::thread::sleep(Duration::from_millis(step_ms).min(remain));
                    step_ms = (step_ms + 10).min(50);
                }
                Err(std::fs::TryLockError::Error(err)) => {
                    return Err(io::Error::new(
                        err.kind(),
                        format!("锁文件异常（{}） · {err}", lock_path.display()),
                    ));
                }
            }
        }
    }

    /// 仅在第一次确认时建立私有目录。先前存在的未知目录不自动采纳。
    fn initialize(&self) -> io::Result<()> {
        if !self.directory.is_absolute() {
            return Err(io::Error::other("登记目录必须是绝对路径"));
        }
        if let Some(parent) = self.directory.parent() {
            fs::create_dir_all(parent)?;
        }
        match private_directory(&self.directory) {
            Ok(()) => write_json(
                &self.directory.join("index.json"),
                &Index::new(&Catalog::default()),
                false,
            ),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => self.load().map(|_| ()),
            Err(e) => Err(e),
        }
    }
}

/// 进程内按 `index.json` 的 `(inode, size, mtime_ns)` 缓存已验证 `Catalog`，避免高频 `checked_folder` 重复解析。
#[derive(Clone, Debug, PartialEq, Eq)]
struct IndexStamp {
    inode: u64,
    size: u64,
    mtime_nanos: u128,
}

fn index_stamp(path: &Path) -> Option<IndexStamp> {
    let meta = fs::symlink_metadata(path).ok()?;
    if !meta.file_type().is_file() {
        return None;
    }
    let mtime_nanos = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    #[cfg(unix)]
    let inode = {
        use std::os::unix::fs::MetadataExt;
        meta.ino()
    };
    #[cfg(not(unix))]
    let inode = 0u64;
    Some(IndexStamp {
        inode,
        size: meta.len(),
        mtime_nanos,
    })
}

fn catalog_cache()
-> &'static std::sync::Mutex<std::collections::HashMap<PathBuf, (IndexStamp, Catalog)>> {
    static CACHE: std::sync::OnceLock<
        std::sync::Mutex<std::collections::HashMap<PathBuf, (IndexStamp, Catalog)>>,
    > = std::sync::OnceLock::new();
    CACHE.get_or_init(|| std::sync::Mutex::new(std::collections::HashMap::new()))
}

fn invalidate_catalog_cache(dir: &Path) {
    if let Ok(mut map) = catalog_cache().lock() {
        map.remove(dir);
    }
}

impl Registry for LocalRegistry {
    /// 新用户只得到空列表。已有未知目录或失效活动指针保留现场。
    fn load(&self) -> io::Result<Catalog> {
        match require_directory(&self.directory) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Catalog::default()),
            result => result?,
        }
        let idx_path = self.directory.join("index.json");
        let stamp_opt = index_stamp(&idx_path);
        let mut catalog = if let Some(ref stamp) = stamp_opt
            && let Ok(map) = catalog_cache().lock()
            && let Some((cached_stamp, cached_cat)) = map.get(&self.directory)
            && cached_stamp == stamp
        {
            cached_cat.clone()
        } else {
            let index: Index = read_json(&idx_path).map_err(|error| {
                io::Error::new(
                    error.kind(),
                    format!(
                        "登记索引不可读，请检查 {} · {error}",
                        self.directory.display()
                    ),
                )
            })?;
            if index.format != "gitspace-native" || index.schema_version != 1 {
                return Err(io::Error::other("登记格式或版本不受支持，已保留原文件"));
            }
            index.catalog.validate()?;
            if let Some(stamp) = stamp_opt
                && let Ok(mut map) = catalog_cache().lock()
            {
                if map.len() >= 16 {
                    map.clear();
                }
                map.insert(self.directory.clone(), (stamp, index.catalog.clone()));
            }
            index.catalog
        };
        if let Some(entry) = &self.pinned {
            if catalog.find(entry.key)? != entry {
                return Err(io::Error::other("工作区已重新登记"));
            }
            catalog.active = Some(entry.key);
        }
        Ok(catalog)
    }

    /// 快照的工作区键、根、版本和仓身份都必须一致。
    fn read(&self, entry: &WorkspaceRef) -> io::Result<Registration> {
        if self.pinned.as_ref().is_some_and(|scope| scope != entry) {
            return Err(io::Error::other("超出授权工作区"));
        }
        require_directory(&self.directory)?;
        let dir = self.workspace_folder(entry, false)?;
        require_directory(&dir)?;
        let profile: Registration = read_json(&dir.join(format!("{}.json", entry.version)))?;
        profile.validate(entry)?;
        Ok(profile)
    }

    /// 跨窗口互斥。原有文件从不原位截断，失败留下的未引用版本不自动恢复或重放。
    fn publish(
        &self,
        before: &Catalog,
        after: &Catalog,
        change: Option<&Registration>,
    ) -> io::Result<()> {
        if self.pinned.is_some() {
            return Err(io::Error::other("外部会话不可变更登记"));
        }
        after.validate()?;
        let active = after.find(
            after
                .active
                .ok_or_else(|| io::Error::other("缺少切换目标"))?,
        )?;
        if let Some(profile) = change {
            profile.validate(active)?;
            if before.workspaces.is_empty() {
                self.initialize()?;
            }
        }
        let _lock = self.lock_registry()?;
        if &self.load()? != before {
            return Err(io::Error::other("另一窗口已更新登记，请重新加载后操作"));
        }
        if let Some(profile) = change {
            let known = before.workspaces.iter().any(|w| w.key == active.key);
            let dir = self.workspace_folder(active, !known)?;
            if known {
                require_directory(&dir)?;
            } else {
                private_directory(&dir)?;
            }
            write_json(
                &dir.join(format!("{}.json", active.version)),
                profile,
                false,
            )?;
            if &self.read(active)? != profile {
                return Err(io::Error::other("登记快照回读不一致，未切换工作区"));
            }
        } else {
            if before.workspaces != after.workspaces {
                return Err(io::Error::other("切换不能改变登记内容"));
            }
            self.read(active)?;
        }
        if &self.load()? != before {
            return Err(io::Error::other("索引已变更，请重新加载"));
        }
        write_json(&self.directory.join("index.json"), &Index::new(after), true)?;
        invalidate_catalog_cache(&self.directory);
        if &self.load()? != after {
            return Err(io::Error::other("发布后索引不一致，请重新加载核对"));
        }
        Ok(())
    }
}

/// 子目录拒绝符号链接和特殊文件。
pub(crate) fn require_directory(path: &Path) -> io::Result<()> {
    if !path.symlink_metadata()?.is_dir() {
        return Err(io::Error::other(format!(
            "登记位置不是独立目录 · {}",
            path.display()
        )));
    }
    Ok(())
}

/// 不复用已有目录。Unix 限定为本人访问。
fn private_directory(path: &Path) -> io::Result<()> {
    let mut builder = fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.create(path)
}

/// 有界读取受管普通文件。JSON 诊断不显示原始配置内容。
pub(crate) fn read_json<T: DeserializeOwned>(path: &Path) -> io::Result<T> {
    let bytes = read_regular(path, 8 * 1024 * 1024)?;
    serde_json::from_slice(&bytes).map_err(|e| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            format!(
                "{} 格式异常 · 第 {} 行 {} 列",
                path.display(),
                e.line(),
                e.column()
            ),
        )
    })
}

/// 拒绝链接、设备和过大文件。读取中增长也不能绕过大小限制。
pub(crate) fn read_regular(path: &Path, limit: u64) -> io::Result<Vec<u8>> {
    let meta = path.symlink_metadata()?;
    if !meta.is_file() || meta.len() > limit {
        return Err(io::Error::other("文件过大或不是普通文件"));
    }
    let mut options = File::options();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        // 路径检查和打开之间即使被替换也不能跟随末端链接或阻塞在管道上。
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let file = options.open(path)?;
    let opened = file.metadata()?;
    if !opened.is_file() {
        return Err(io::Error::other("文件已被替换"));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if (meta.dev(), meta.ino()) != (opened.dev(), opened.ino()) {
            return Err(io::Error::other("文件身份已变化"));
        }
    }
    let mut bytes = Vec::new();
    file.take(limit + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > limit {
        return Err(io::Error::other("文件在读取时超限"));
    }
    Ok(bytes)
}

/// 文件和临时文件同卷。先同步版本，再更新目录项，保留所有先前引用的版本。
pub(crate) fn write_json<T: Serialize>(path: &Path, value: &T, replace: bool) -> io::Result<()> {
    let parent = path
        .parent()
        .ok_or_else(|| io::Error::other("登记目录无效"))?;
    let mut pending = tempfile::NamedTempFile::new_in(parent)?;
    let bytes = serde_json::to_vec_pretty(value).map_err(io::Error::other)?;
    if bytes.len() > 8 * 1024 * 1024 {
        return Err(io::Error::other("登记超过大小限制，未写入"));
    }
    pending.write_all(&bytes)?;
    pending.as_file().sync_all()?;
    if replace {
        pending.persist(path)
    } else {
        pending.persist_noclobber(path)
    }
    .map_err(|e| e.error)?;
    #[cfg(unix)]
    File::open(parent)?.sync_all()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    /// 重新打开全局索引后，各工作区配置、批注和制品缓存仍位于各自根目录。
    #[test]
    fn project_storage_scopes_profiles_and_cache_to_registered_roots() -> io::Result<()> {
        let temp = tempfile::tempdir()?;
        let base = temp.path().canonicalize()?;
        let project = base.join("app");
        let home = base.join("home");
        fs::create_dir(&project)?;
        fs::create_dir(&home)?;
        let db = LocalRegistry::in_project(&project, Some(&home))?;
        let mut catalog = Catalog::default();
        for name in ["first", "second"] {
            let root = base.join(name);
            fs::create_dir(&root)?;
            let mut p = synthetic(&root);
            p.workspace.root = crate::identity(&root)?;
            let key = p.workspace.key;
            let before = catalog.clone();
            assert!(!root.join(".gitspace-local").exists());
            catalog.active = Some(key);
            catalog.workspaces.push(p.workspace.clone());
            db.publish(&before, &catalog, Some(&p))?;
            let folder = root.join(".gitspace-local").join(key.0.to_string());
            assert_eq!(db.policy_path(key), folder.join("policy.json"));
            assert_eq!(db.cicd_cache_root(key), folder.join("cicd-cache"));
            assert!(!db.directory().join(key.0.to_string()).exists());
            fs::write(db.policy_path(key), name)?;
        }
        let scoped = db.scoped(catalog.workspaces[0].clone());
        assert!(
            scoped
                .workspace_data_dir(catalog.workspaces[1].key)
                .is_err()
        );
        assert!(scoped.checked_folder(catalog.workspaces[1].key).is_err());
        let reopened = LocalRegistry::in_project(&project, Some(&home))?;
        for (entry, name) in reopened.load()?.workspaces.iter().zip(["first", "second"]) {
            reopened.read(entry)?;
            assert_eq!(
                fs::read_to_string(reopened.scoped(entry.clone()).policy_path(entry.key))?,
                name
            );
        }
        #[cfg(unix)]
        {
            let first = &catalog.workspaces[0];
            let local = first.root.path.join(".gitspace-local");
            fs::rename(&local, first.root.path.join("backup"))?;
            std::os::unix::fs::symlink(&home, &local)?;
            assert!(reopened.read(first).is_err());
            assert!(reopened.check_scope(first.key).is_err());
        }
        assert_eq!(fs::read_dir(home)?.count(), 0);
        Ok(())
    }

    /// 项目落盘不依赖进程 cwd，也不能借符号链接回写用户目录。
    #[test]
    fn project_storage_excludes_home_and_symlinks() -> std::io::Result<()> {
        let tmp = tempfile::tempdir()?;
        let root = tmp.path().join("project");
        let home = tmp.path().join("home");
        std::fs::create_dir(&root)?;
        std::fs::create_dir(&home)?;
        let db = super::LocalRegistry::in_project(&root, Some(&home))?;
        assert_eq!(db.directory(), root.canonicalize()?.join(".gitspace-local"));
        assert!(!db.directory().exists());
        assert!(super::LocalRegistry::in_project(&home, Some(&home)).is_err());
        assert!(super::LocalRegistry::in_project(std::path::Path::new("."), Some(&home)).is_err());
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&home, db.directory())?;
            assert!(super::LocalRegistry::in_project(&root, Some(&home)).is_err());
        }
        assert_eq!(std::fs::read_dir(home)?.count(), 0);
        Ok(())
    }
    use super::*;
    use gitspace_application::{
        WorkspaceReader,
        policy::{PolicyStore, Source, confirm_policy, preview_policy},
    };
    use gitspace_domain::{CheckoutIdentity, DirectoryIdentity, RepoKey};
    use gitspace_domain::{Head, Observation, Preview, Repository, RepositoryState, policy::Pack};
    use uuid::Uuid;

    /// 不创建业务仓，仅构造可序列化的登记记录。
    pub(super) fn synthetic(root: &Path) -> Registration {
        let key = WorkspaceKey(Uuid::new_v4());
        let dir = |path| DirectoryIdentity {
            path,
            inode: 3,
            created: None,
        };
        let workspace = WorkspaceRef {
            key,
            root: dir(root.into()),
            version: Uuid::new_v4(),
        };
        let git_dir = root.join("backend/.git");
        Registration {
            workspace,
            repositories: vec![CheckoutIdentity {
                repo: RepoKey {
                    workspace: key,
                    common: dir(git_dir.clone()),
                },
                relative_path: "backend".into(),
                git_dir,
            }],
        }
    }

    /// 仅提交内存中已有的登记证据，适配器单测不调用 Git。
    pub(super) struct EvidenceReader(pub(super) Registration);

    impl WorkspaceReader for EvidenceReader {
        /// 确保每次复核都请求同一区的根。
        fn inspect(&self, root: &Path) -> io::Result<Preview> {
            let item = &self.0.repositories[0];
            assert_eq!(self.0.workspace.root.path, root);
            let repo = Repository {
                common: item.repo.common.clone(),
                git_dir: item.git_dir.clone(),
                head: Head::Branch("示例分支".into()),
                oid: None,
                remotes: vec![],
                occupied: vec![],
                evidence: Default::default(),
            };
            Ok(Preview {
                root: self.0.workspace.root.clone(),
                config: Default::default(),
                entries: vec![Observation {
                    relative_path: item.relative_path.clone(),
                    state: RepositoryState::Independent(Box::new(repo)),
                }],
            })
        }
    }

    /// 复现已启用快照包含旧命令、草稿已删除，但运维刷新又显示旧命令的情况。
    #[test]
    fn repository_command_removed_from_draft_stays_gone_on_reopen() -> io::Result<()> {
        use crate::repo_ops::{CommandOrigin, delete_repo_command};
        let temp = tempfile::tempdir()?;
        let db = LocalRegistry::at(temp.path().join("native"));
        let registration = synthetic(&temp.path().join("workspace"));
        let key = registration.workspace.key;
        let root = registration.workspace.root.path.join("backend");
        fs::create_dir_all(&root)?;
        let catalog = Catalog {
            active: Some(key),
            workspaces: vec![registration.workspace.clone()],
        };
        db.publish(&Catalog::default(), &catalog, Some(&registration))?;
        let reader = EvidenceReader(registration);
        let raw = r#"{"schema_version":1,"pack":"fixed","repositories":{"backend":{"role.template":{"set":["示例分支"]},"job.probe":{"set":["test","cargo","test"]}}}}"#;
        db.save_policy_draft_text(key, raw)?;
        let plan = preview_policy(&db, &reader, &catalog, Source::Draft)?;
        confirm_policy(&db, &reader, plan)?;
        db.set_command_origin(key, "backend", "job.probe", Some(CommandOrigin::Ai))?;
        let scan = |db: &LocalRegistry| -> io::Result<_> {
            let (repos, _) = crate::facade::scan_repo_ops_workspace(db, &catalog, key, None, None)?;
            Ok(repos.into_iter().next().unwrap().commands)
        };
        assert!(
            scan(&db)?
                .iter()
                .any(|c| c.key == "job.probe" && c.origin == CommandOrigin::Ai)
        );
        let outcome = delete_repo_command(&db, key, "backend", true, "job.probe", Some(&root))
            .map_err(io::Error::other)?;
        assert!(outcome.removed_completely);
        let reopened = LocalRegistry::at(temp.path().join("native"));
        assert!(
            reopened.load_effective_policy(key).repositories["backend"].contains_key("job.probe")
        );
        assert!(!scan(&reopened)?.iter().any(|c| c.key == "job.probe"));
        Ok(())
    }

    /// 真实文件装配与批量选择共用命令快照，覆盖标记、冲突、引用、继承和重开。
    #[test]
    fn repository_command_batch_is_scoped_and_validated_before_removal() -> io::Result<()> {
        use crate::repo_ops::{
            CommandOrigin, assemble_repo_commands_full, delete_selected_commands, read_ops_policy,
        };
        let tmp = tempfile::tempdir()?;
        let db = LocalRegistry::at(tmp.path().join("registry"));
        let registration = synthetic(&tmp.path().join("ws"));
        let key = registration.workspace.key;
        let root = registration.workspace.root.path.join("backend");
        fs::create_dir_all(&root)?;
        fs::write(root.join("pom.xml"), "<project/>")?;
        let catalog = Catalog {
            active: Some(key),
            workspaces: vec![registration.workspace.clone()],
        };
        db.publish(&Catalog::default(), &catalog, Some(&registration))?;
        let draft = r#"{"schema_version":1,"workspace":{"job.common":{"set":["test","mvn","test"]}},
          "repositories":{"backend":{
          "job.unit1":{"set":["test","mvn","test"]},
          "job.unit2":{"set":["test","mvn","test"]},
          "job.compile":{"set":["compile","mvn","verify"]},
          "needs.compile":{"set":["unit2"]}},
          "other":{"job.unit2":{"set":["test","mvn","test"]}}}}"#;
        db.save_policy_draft_text(key, draft)?;
        db.set_command_origin(key, "backend", "job.unit1", Some(CommandOrigin::Ai))?;
        let list = || -> io::Result<_> {
            let policy = read_ops_policy(&db, key)?;
            Ok(assemble_repo_commands_full(&db, key, &root, "backend", &policy).0)
        };
        let units = || -> io::Result<Vec<_>> {
            Ok(list()?
                .into_iter()
                .filter(|c| c.key.starts_with("job.unit"))
                .collect())
        };
        let remove =
            |commands: &[_]| delete_selected_commands(&db, key, "backend", &root, commands);
        let original = units()?;
        assert_eq!(original.len(), 2);
        db.set_commands_temporary(key, "backend", &root, &original, true)?;
        assert!(units()?.iter().all(|c| c.temporary && !c.show_in_shortcuts));
        assert!(remove(&original).unwrap_err().contains("已变化"));
        let before = db.read_policy_draft_text(key)?;
        assert!(remove(&units()?).unwrap_err().contains("引用"));
        assert_eq!(db.read_policy_draft_text(key)?, before);
        let mut policy = read_ops_policy(&db, key)?;
        policy
            .repositories
            .get_mut("backend")
            .unwrap()
            .remove("needs.compile");
        db.save_policy_draft_text(key, &LocalRegistry::format_policy(&policy))?;
        db.set_commands_temporary(key, "backend", &root, &units()?, false)?;
        assert!(units()?.iter().all(|c| !c.temporary && c.show_in_shortcuts));
        assert!(units()?.iter().any(|c| c.origin == CommandOrigin::Ai));
        let shared = list()?.into_iter().find(|c| c.key == "job.common").unwrap();
        assert!(remove(&[units()?[0].clone(), shared]).is_err());
        let auto = list()?.into_iter().find(|c| c.key == "job.test").unwrap();
        assert!(remove(&[auto]).is_err());
        let mut selected = units()?;
        selected.push(
            list()?
                .into_iter()
                .find(|c| c.key == "job.compile")
                .unwrap(),
        );
        let result = remove(&selected).map_err(io::Error::other)?;
        assert_eq!(result.iter().filter(|o| o.removed_completely).count(), 2);
        assert!(result.iter().any(|o| o.restored_auto));
        assert!(units()?.is_empty());
        assert!(db.load_command_origins(key)?.is_empty());
        let reopened = LocalRegistry::at(tmp.path().join("registry"));
        let saved = read_ops_policy(&reopened, key)?;
        assert!(saved.workspace.contains_key("job.common"));
        assert!(saved.repositories["other"].contains_key("job.unit2"));
        assert!(!saved.repositories.contains_key("backend"));
        Ok(())
    }

    /// 损坏草稿不允许通过历史快照静默复活命令，也不被快捷写入覆盖。
    #[test]
    fn repository_command_bad_draft_blocks_mutation() -> io::Result<()> {
        let tmp = tempfile::tempdir()?;
        let db = LocalRegistry::at(tmp.path().join("registry"));
        let profile = synthetic(&tmp.path().join("demo"));
        let key = profile.workspace.key;
        let catalog = Catalog {
            active: Some(key),
            workspaces: vec![profile.workspace.clone()],
        };
        db.publish(&Catalog::default(), &catalog, Some(&profile))?;
        fs::write(db.policy_path(key), "{")?;
        assert!(crate::repo_ops::read_ops_policy(&db, key).is_err());
        assert!(
            crate::repo_ops::upsert_repo_command_policy(
                &db, key, "backend", true, "job.test", None
            )
            .is_err()
        );
        assert_eq!(fs::read_to_string(db.policy_path(key))?, "{");
        Ok(())
    }

    /// 两个同名仓分别注册，检查版本、审计、重开和回退都不改动另一区。
    #[test]
    fn policies_roundtrip_and_rollback_without_touching_the_draft() -> io::Result<()> {
        let temp = tempfile::tempdir()?;
        let db = LocalRegistry::at(temp.path().join("native"));
        let a = synthetic(&temp.path().join("甲"));
        let b = synthetic(&temp.path().join("乙"));
        let mut catalog = Catalog::default();
        for profile in [&b, &a] {
            let before = catalog.clone();
            catalog.active = Some(profile.workspace.key);
            catalog.workspaces.push(profile.workspace.clone());
            db.publish(&before, &catalog, Some(profile))?;
        }
        let key = a.workspace.key;
        let reader = EvidenceReader(a);
        let draft = db.policy_path(key);
        let raw = r#"{"schema_version":1,"pack":"fixed","repositories":{"backend":{"role.template":{"set":["示例分支"]}}}}"#;
        fs::write(&draft, raw)?;
        let preview = preview_policy(&db, &reader, &catalog, Source::Draft)?;
        assert!(!db.folder(key).join("policy-head.json").exists());
        let first = confirm_policy(&db, &reader, preview)?;
        let audit = fs::read_to_string(
            db.folder(key)
                .join(format!("audit-{}.json", first.operation)),
        )?;
        for private in ["示例分支", "backend", "甲", "role.template", "fixed"] {
            assert!(!audit.contains(private));
        }
        let reopened = LocalRegistry::at(db.directory().to_owned());
        assert_eq!(
            reopened.inputs(key, Source::Active)?.active.pack,
            Pack::Fixed
        );
        assert_eq!(
            reopened
                .inputs(b.workspace.key, Source::Active)?
                .active
                .pack,
            Pack::General
        );
        assert_eq!(fs::read_to_string(&draft)?, raw);
        fs::write(&draft, "broken")?;
        assert!(reopened.inputs(key, Source::Draft).is_err());
        let previous = preview_policy(&reopened, &reader, &catalog, Source::Previous)?;
        assert_eq!(previous.pack(), Pack::General);
        let receipt = confirm_policy(&reopened, &reader, previous)?;
        assert_eq!(receipt.previous, Some(first.operation));
        assert_eq!(
            reopened.inputs(key, Source::Previous)?.candidate.pack,
            Pack::Fixed
        );
        assert_eq!(
            reopened.inputs(key, Source::Active)?.active.pack,
            Pack::General
        );
        assert_eq!(fs::read_to_string(&draft)?, "broken");
        Ok(())
    }

    /// 锁、草稿原文漂移、另一窗口的启用和非法配置不得覆盖有效版本。
    #[test]
    fn stale_or_conflicting_policy_cannot_replace_active_version() -> io::Result<()> {
        let temp = tempfile::tempdir()?;
        let db = LocalRegistry::at(temp.path().join("native"));
        let a = synthetic(&temp.path().join("甲"));
        let key = a.workspace.key;
        let catalog = Catalog {
            active: Some(key),
            workspaces: vec![a.workspace.clone()],
        };
        db.publish(&Catalog::default(), &catalog, Some(&a))?;
        let reader = EvidenceReader(a);
        let draft = db.policy_path(key);
        let raw = r#"{"schema_version":1,"pack":"fixed"}"#;
        fs::write(&draft, raw)?;
        let preview = || preview_policy(&db, &reader, &catalog, Source::Draft);
        let stale = preview()?;
        fs::write(&draft, format!("{raw}\n"))?;
        assert!(confirm_policy(&db, &reader, stale).is_err());
        let lock = db.lock_workspace(key)?;
        assert!(confirm_policy(&db, &reader, preview()?).is_err());
        drop(lock);
        assert_eq!(db.inputs(key, Source::Active)?.version, None);
        let concurrent = preview()?;
        let valid = confirm_policy(&db, &reader, preview()?)?;
        assert!(confirm_policy(&db, &reader, concurrent).is_err());
        fs::write(
            &draft,
            r#"{"schema_version":1,"workspace":{"base.upstream":{"set":["template"]}}}"#,
        )?;
        let blocked = preview()?;
        assert!(!blocked.can_apply());
        assert!(confirm_policy(&db, &reader, blocked).is_err());
        assert_eq!(
            db.inputs(key, Source::Active)?.version,
            Some(valid.operation)
        );
        fs::write(
            db.folder(key)
                .join(format!("policy-{}.json", valid.operation)),
            r#"{"schema_version":1}"#,
        )?;
        assert!(db.inputs(key, Source::Active).is_err());
        Ok(())
    }

    /// 仅在临时目录单测文件适配器，核对分区、重新打开、失败不覆盖。
    #[test]
    fn commits_only_confirmed_versions_and_roundtrips() -> io::Result<()> {
        let temp = tempfile::tempdir()?;
        let path = temp.path().join("new");
        let db = LocalRegistry::at(path.clone());
        let empty = db.load()?;
        assert!(!path.exists());
        let mut previous = empty.clone();
        for name in ["甲", "乙"] {
            let profile = synthetic(&temp.path().join(name));
            let mut after = previous.clone();
            after.active = Some(profile.workspace.key);
            after.workspaces.push(profile.workspace.clone());
            db.publish(&previous, &after, Some(&profile))?;
            let reopened = LocalRegistry::at(path.clone());
            assert_eq!(reopened.load()?, after);
            assert_eq!(reopened.read(&profile.workspace)?, profile);
            previous = after;
        }
        let mut switched = previous.clone();
        switched.active = Some(previous.workspaces[0].key);
        db.publish(&previous, &switched, None)?;
        assert!(db.publish(&previous, &previous, None).is_err());
        assert_eq!(db.load()?, switched);
        assert_ne!(
            db.snapshot_path(&switched.workspaces[0]),
            db.snapshot_path(&switched.workspaces[1])
        );
        Ok(())
    }

    /// 拒绝拿未知目录、未来 schema 或损坏文件当作首次使用。
    #[test]
    fn protects_unknown_data() -> io::Result<()> {
        let temp = tempfile::tempdir()?;
        let db = LocalRegistry::at(temp.path().into());
        assert!(db.initialize().is_err());
        for content in [
            "broken",
            r#"{"format":"gitspace-native","schema_version":22,"catalog":{"active":null,"workspaces":[]}}"#,
        ] {
            let path = temp.path().join("index.json");
            fs::write(&path, content)?;
            assert!(db.load().is_err());
            assert_eq!(fs::read_to_string(path)?, content);
        }
        Ok(())
    }

    /// 同名仓的配置互不传播。读取文件的实际字段决定工具及排除行为。
    #[test]
    fn config_is_local_validated_and_optional() -> io::Result<()> {
        let temp = tempfile::tempdir()?;
        let db = LocalRegistry::at(temp.path().join("native"));
        let a = synthetic(&temp.path().join("甲"));
        let b = synthetic(&temp.path().join("乙"));
        let mut catalog = Catalog::default();
        for profile in [&a, &b] {
            let mut next = catalog.clone();
            next.workspaces.push(profile.workspace.clone());
            next.active = Some(profile.workspace.key);
            db.publish(&catalog, &next, Some(profile))?;
            catalog = next;
        }
        let path = db.settings_path(a.workspace.key);
        fs::write(
            &path,
            r#"{
            "schema_version":1,
            "providers":[{"id":"custom","field":"tool.rust","requires":["Cargo.toml"],"values":["custom"]}],
            "workspace":{"scan.exclude":{"set":["cache"]}},
            "repositories":{"backend":{"tool.node":"disable"}}
        }"#,
        )?;
        let facts = ["Cargo.toml".into(), "package.json".into()].into();
        let local = db.discovery(&catalog, &a.workspace.root.path)?;
        assert_eq!(local.exclusions().values, ["cache"]);
        let first = local.tools("backend", None, &facts);
        assert_eq!(first["tool.rust"].values, ["custom"]);
        assert!(first["tool.node"].disabled);
        let other = db
            .discovery(&catalog, &b.workspace.root.path)?
            .tools("backend", None, &facts);
        assert_eq!(other["tool.rust"].values, ["Cargo"]);
        assert!(!other["tool.node"].disabled);
        fs::write(
            &path,
            r#"{"schema_version":1,"workspace":{"permissions":"disable"}}"#,
        )?;
        assert!(db.discovery(&catalog, &a.workspace.root.path).is_err());
        Ok(())
    }

    /// 锁冲突只拒绝当前发布，释放后沿原版本继续，不可提前更改指针。
    #[test]
    fn locked_catalog_stays_unchanged() -> io::Result<()> {
        let temp = tempfile::tempdir()?;
        let db = LocalRegistry::at(temp.path().join("native"));
        db.initialize()?;
        let profile = synthetic(&temp.path().join("甲"));
        let before = Catalog::default();
        let next = Catalog {
            active: Some(profile.workspace.key),
            workspaces: vec![profile.workspace.clone()],
        };
        let lock = File::create(db.directory().join("registry.lock"))?;
        lock.try_lock().map_err(io::Error::other)?;
        assert!(db.publish(&before, &next, Some(&profile)).is_err());
        assert_eq!(db.load()?, before);
        drop(lock);
        db.publish(&before, &next, Some(&profile))?;
        assert_eq!(db.load()?, next);
        Ok(())
    }

    /// 受限句柄在全局活动区切换后仍锁定原工作区，越区读取、发布与重登记均被拦截。
    #[test]
    fn scoped_registry_isolates_workspaces_and_survives_active_switch() -> io::Result<()> {
        let temp = tempfile::tempdir()?;
        let db = LocalRegistry::at(temp.path().join("native"));
        let a = synthetic(&temp.path().join("甲"));
        let b = synthetic(&temp.path().join("乙"));
        let mut catalog = Catalog::default();
        for profile in [&a, &b] {
            let before = catalog.clone();
            catalog.active = Some(profile.workspace.key);
            catalog.workspaces.push(profile.workspace.clone());
            db.publish(&before, &catalog, Some(profile))?;
        }
        // 全局 active 当前为乙，但受限句柄仍应投影甲为活动区。
        let db_a = db.scoped(a.workspace.clone());
        assert_eq!(db_a.load()?.active, Some(a.workspace.key));
        assert_eq!(db_a.read(&a.workspace)?, a);
        assert!(db_a.read(&b.workspace).is_err());
        assert!(db_a.publish(&catalog, &catalog, None).is_err());
        assert!(
            db_a.save_window_tabs(&WindowTabs {
                schema_version: 1,
                tabs: vec![a.workspace.key],
                active: Some(a.workspace.key),
            })
            .is_err()
        );

        // 重登记甲至新版本后，旧受限句柄必须失效。
        let mut a_v2 = a.clone();
        a_v2.workspace.version = Uuid::new_v4();
        let before = catalog.clone();
        catalog.active = Some(a.workspace.key);
        if let Some(entry) = catalog
            .workspaces
            .iter_mut()
            .find(|w| w.key == a.workspace.key)
        {
            *entry = a_v2.workspace.clone();
        }
        db.publish(&before, &catalog, Some(&a_v2))?;
        assert!(db_a.load().is_err());
        Ok(())
    }

    /// 窗口标签去重、过滤失效键，以及每区 UI 布局状态独立持久化。
    #[test]
    fn window_tabs_and_ui_state_persist_and_isolate() -> io::Result<()> {
        let temp = tempfile::tempdir()?;
        let db = LocalRegistry::at(temp.path().join("native"));
        let a = synthetic(&temp.path().join("甲"));
        let b = synthetic(&temp.path().join("乙"));
        let mut catalog = Catalog::default();
        for profile in [&a, &b] {
            let before = catalog.clone();
            catalog.active = Some(profile.workspace.key);
            catalog.workspaces.push(profile.workspace.clone());
            db.publish(&before, &catalog, Some(profile))?;
        }
        let missing = WorkspaceKey(Uuid::new_v4());
        db.save_window_tabs(&WindowTabs {
            schema_version: 1,
            tabs: vec![b.workspace.key, missing, a.workspace.key, b.workspace.key],
            active: Some(missing),
        })?;
        let loaded = db.load_window_tabs(&catalog)?;
        assert_eq!(loaded.tabs, vec![b.workspace.key, a.workspace.key]);
        assert_eq!(loaded.active, Some(b.workspace.key));

        let ui_a = WorkspaceUiState {
            view: "git".into(),
            git_file_tree: true,
            git_tabs: vec!["backend".into()],
            git_active: Some("backend".into()),
            git_ref_anchors: std::collections::BTreeMap::from([(
                "backend".into(),
                vec!["refs/heads/main".into(), "refs/heads/develop".into()],
            )]),
            git_ref_hidden_refs: std::collections::BTreeMap::from([(
                "web".into(),
                vec!["refs/heads/archive".into()],
            )]),
            git_ref_hidden_prefixes: std::collections::BTreeMap::from([(
                "web".into(),
                vec!["refs/heads/old/".into()],
            )]),
            git_workspace_hidden_ref_rules: vec!["refs/heads/tmp/".into()],
            cicd_dismissed_run_id: Some("run-20261222-001".into()),
            repo_command_order: std::collections::BTreeMap::from([(
                "backend".into(),
                vec!["job.test".into(), "job.compile".into()],
            )]),
            ..WorkspaceUiState::default()
        };
        db.save_ui_state(a.workspace.key, &ui_a)?;
        assert_eq!(db.load_ui_state(a.workspace.key)?, ui_a);
        assert_eq!(
            db.load_ui_state(b.workspace.key)?,
            WorkspaceUiState::default()
        );
        assert!(
            db.scoped(a.workspace.clone())
                .save_ui_state(b.workspace.key, &ui_a)
                .is_err()
        );
        Ok(())
    }

    /// Git 行级批注按工作区隔离持久化，未授权工作区写入必须被拒绝。
    #[test]
    fn git_annotations_persist_and_isolate_by_workspace() -> io::Result<()> {
        let temp = tempfile::tempdir()?;
        let temp_dir = temp.path().canonicalize()?;
        let db = LocalRegistry::at(temp_dir.join("native"));
        let a = synthetic(&temp_dir.join("甲"));
        let b = synthetic(&temp_dir.join("乙"));
        let mut catalog = Catalog::default();
        for profile in [&a, &b] {
            let before = catalog.clone();
            catalog.active = Some(profile.workspace.key);
            catalog.workspaces.push(profile.workspace.clone());
            db.publish(&before, &catalog, Some(profile))?;
        }

        assert!(db.load_git_annotations(a.workspace.key)?.is_empty());
        let note = GitLineAnnotation {
            id: Uuid::new_v4(),
            checkout_rel: ".".into(),
            file_path: "src/main.rs".into(),
            side_key: "working".into(),
            left: false,
            line_no: 42,
            snippet: "let x = 1;".into(),
            line_text: "let x = 1;".into(),
            context_before: None,
            context_after: None,
            body: "请补充边界说明".into(),
            resolved: false,
            linked_req_id: None,
            linked_note_id: None,
            sync_state: AnnotationSyncState::LocalOnly,
            sync_error: None,
            created_at: "2026-12-21 10:55".into(),
        };
        db.save_git_annotations(a.workspace.key, std::slice::from_ref(&note))?;
        assert_eq!(
            db.load_git_annotations(a.workspace.key)?,
            vec![note.clone()]
        );
        assert!(db.load_git_annotations(b.workspace.key)?.is_empty());
        let other = GitLineAnnotation {
            checkout_rel: "other".to_owned(),
            id: Uuid::new_v4(),
            ..note.clone()
        };
        db.save_checkout_annotations(a.workspace.key, "other", &[], std::slice::from_ref(&other))?;
        let mut edited = note.clone();
        edited.snippet = "  第一行\n\t第二行".into();
        db.save_checkout_annotations(
            a.workspace.key,
            ".",
            std::slice::from_ref(&note),
            std::slice::from_ref(&edited),
        )?;
        assert!(
            db.save_checkout_annotations(a.workspace.key, ".", std::slice::from_ref(&note), &[])
                .is_err()
        );
        assert_eq!(
            db.load_git_annotations(a.workspace.key)?,
            vec![other, edited]
        );
        assert!(
            db.scoped(a.workspace.clone())
                .save_git_annotations(b.workspace.key, &[note])
                .is_err()
        );
        Ok(())
    }

    /// 仓库命令来源标记按工作区隔离持久化，清除后自动清理空作用域并拒绝越权写入。
    #[test]
    fn command_origins_persist_and_isolate_by_workspace() -> io::Result<()> {
        let temp = tempfile::tempdir()?;
        let temp_dir = temp.path().canonicalize()?;
        let db = LocalRegistry::at(temp_dir.join("native"));
        let a = synthetic(&temp_dir.join("甲"));
        let b = synthetic(&temp_dir.join("乙"));
        let mut catalog = Catalog::default();
        for profile in [&a, &b] {
            let before = catalog.clone();
            catalog.active = Some(profile.workspace.key);
            catalog.workspaces.push(profile.workspace.clone());
            db.publish(&before, &catalog, Some(profile))?;
        }

        assert!(db.load_command_origins(a.workspace.key)?.is_empty());
        db.set_command_origin(
            a.workspace.key,
            "backend",
            "job.ai-check",
            Some(crate::repo_ops::CommandOrigin::Ai),
        )?;
        db.set_command_origin(
            a.workspace.key,
            "",
            "job.build",
            Some(crate::repo_ops::CommandOrigin::Manual),
        )?;
        let loaded = db.load_command_origins(a.workspace.key)?;
        assert_eq!(
            loaded
                .get("backend")
                .and_then(|m| m.get("job.ai-check"))
                .copied(),
            Some(crate::repo_ops::CommandOrigin::Ai)
        );
        assert_eq!(
            loaded.get("").and_then(|m| m.get("job.build")).copied(),
            Some(crate::repo_ops::CommandOrigin::Manual)
        );
        assert!(db.load_command_origins(b.workspace.key)?.is_empty());
        assert!(
            db.scoped(a.workspace.clone())
                .set_command_origin(
                    b.workspace.key,
                    "backend",
                    "job.x",
                    Some(crate::repo_ops::CommandOrigin::Ai),
                )
                .is_err()
        );
        assert!(
            db.set_command_origin(
                a.workspace.key,
                "backend",
                "job.bad",
                Some(crate::repo_ops::CommandOrigin::Auto),
            )
            .is_err()
        );

        db.set_command_origin(a.workspace.key, "backend", "job.ai-check", None)?;
        let after = db.load_command_origins(a.workspace.key)?;
        assert!(!after.contains_key("backend"));
        assert!(after.contains_key(""));
        Ok(())
    }

    /// 离线目录与同路径被替换的目录均明确报错，绝不自动绑定同名目录。
    #[test]
    fn verify_workspace_detects_offline_and_replaced_directory() -> io::Result<()> {
        let temp = tempfile::tempdir()?;
        let temp_dir = temp.path().canonicalize()?;
        let db = LocalRegistry::at(temp_dir.join("native"));
        let root = temp_dir.join("client");
        fs::create_dir(&root)?;
        let real_id = crate::identity(&root)?;
        let key = WorkspaceKey(Uuid::new_v4());
        let entry = WorkspaceRef {
            key,
            root: real_id,
            version: Uuid::new_v4(),
        };
        let git_dir = root.join("backend/.git");
        let profile = Registration {
            workspace: entry.clone(),
            repositories: vec![CheckoutIdentity {
                repo: RepoKey {
                    workspace: key,
                    common: DirectoryIdentity {
                        path: git_dir.clone(),
                        inode: 1,
                        created: None,
                    },
                },
                git_dir,
                relative_path: "backend".into(),
            }],
        };
        let catalog = Catalog {
            active: Some(key),
            workspaces: vec![entry.clone()],
        };
        db.publish(&Catalog::default(), &catalog, Some(&profile))?;
        assert_eq!(db.verify_workspace(&entry)?, profile);

        // 模拟目录离线。
        let moved = temp_dir.join("client-moved");
        fs::rename(&root, &moved)?;
        assert_eq!(
            db.verify_workspace(&entry).err().map(|e| e.kind()),
            Some(io::ErrorKind::NotFound)
        );

        // 模拟同名新目录替换（不同 inode）。
        fs::create_dir(&root)?;
        assert_eq!(
            db.verify_workspace(&entry).err().map(|e| e.kind()),
            Some(io::ErrorKind::InvalidData)
        );
        Ok(())
    }

    /// 验证全局外观字体配置读写往返、字号越界钳制、清晰度/字重回退与旧版 JSON 兼容。
    #[test]
    fn appearance_config_roundtrips_and_clamps_sizes() -> io::Result<()> {
        let temp = tempfile::tempdir()?;
        let db = LocalRegistry::at(temp.path().join("native"));
        assert_eq!(db.load_appearance()?, AppearanceConfig::default());

        let raw = AppearanceConfig {
            schema_version: 1,
            ui_font_family: "  PingFang SC  ".into(),
            ui_font_size: 40,
            code_font_family: "  JetBrains Mono ".into(),
            code_font_size: 4,
            text_clarity: "high".into(),
            ui_font_weight: "medium".into(),
            theme_preset: "youyan-dawn".into(),
            island_width: "wide".into(),
            capsule_shape: "square".into(),
            capsule_color: "violet".into(),
            capsule_custom_hex: " #6366F1 ".into(),
            capsule_surface: "solid".into(),
            capsule_duration_secs: 99,
            backdrop_intensity: "vivid".into(),
            show_theme_ornaments: false,
        };
        db.save_appearance(&raw)?;
        let loaded = db.load_appearance()?;
        assert_eq!(loaded.ui_font_family, "PingFang SC");
        assert_eq!(loaded.ui_font_size, 18);
        assert_eq!(loaded.code_font_family, "JetBrains Mono");
        assert_eq!(loaded.code_font_size, 10);
        assert_eq!(loaded.text_clarity, "high");
        assert_eq!(loaded.ui_font_weight, "medium");
        assert_eq!(loaded.theme_preset, "youyan-dawn");
        assert_eq!(loaded.island_width, "wide");
        assert_eq!(loaded.capsule_shape, "square");
        assert_eq!(loaded.capsule_color, "violet");
        assert_eq!(loaded.capsule_custom_hex, "#6366f1");
        assert_eq!(loaded.capsule_surface, "solid");
        assert_eq!(loaded.capsule_duration_secs, 15);
        assert_eq!(loaded.backdrop_intensity, "vivid");
        assert!(!loaded.show_theme_ornaments);

        // 非法清晰度/字重/主题 slug/胶囊宽度/材质/配色/底图浓度回退到默认值。
        let invalid = AppearanceConfig {
            text_clarity: "ultra-sharp".into(),
            ui_font_weight: "heavy".into(),
            theme_preset: "bad/theme name".into(),
            island_width: "giant".into(),
            capsule_shape: "triangle".into(),
            capsule_color: "neon".into(),
            capsule_custom_hex: "not-a-hex".into(),
            capsule_surface: "paper".into(),
            capsule_duration_secs: 1,
            backdrop_intensity: "extreme".into(),
            ..raw
        }
        .normalized();
        assert_eq!(invalid.text_clarity, "crisp");
        assert_eq!(invalid.ui_font_weight, "normal");
        assert_eq!(invalid.theme_preset, "snow-clear");
        assert_eq!(invalid.island_width, "standard");
        assert_eq!(invalid.capsule_shape, "pill");
        assert_eq!(invalid.capsule_color, "auto");
        assert_eq!(invalid.capsule_custom_hex, "");
        assert_eq!(invalid.capsule_surface, "subtle");
        assert_eq!(invalid.capsule_duration_secs, 3);
        assert_eq!(invalid.backdrop_intensity, "standard");

        // 旧版 JSON（含已移除的毛玻璃字段及 `glass` 材质）向后兼容反序列化并自动回退为 `subtle`。
        let legacy_json = r#"{"schema_version":1,"ui_font_family":"PingFang SC","ui_font_size":14,"code_font_family":"Menlo","code_font_size":13,"window_vibrancy":true,"frosted_content_style":"translucent","capsule_surface":"glass"}"#;
        let legacy: AppearanceConfig = serde_json::from_str(legacy_json)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        let legacy = legacy.normalized();
        assert_eq!(legacy.text_clarity, "crisp");
        assert_eq!(legacy.ui_font_weight, "normal");
        assert_eq!(legacy.theme_preset, "snow-clear");
        assert_eq!(legacy.island_width, "standard");
        assert_eq!(legacy.capsule_shape, "pill");
        assert_eq!(legacy.capsule_color, "auto");
        assert_eq!(legacy.capsule_surface, "subtle");
        assert_eq!(legacy.capsule_duration_secs, 5);
        assert_eq!(legacy.backdrop_intensity, "standard");
        assert!(legacy.show_theme_ornaments);

        // 全部 12 套内置诗词金石主题预设与合法自定义 slug 必须原样保留。
        for preset in crate::themes::builtin_themes() {
            let cfg = AppearanceConfig {
                theme_preset: preset.id.clone(),
                ..loaded.clone()
            };
            assert_eq!(cfg.normalized().theme_preset, preset.id);
        }
        let custom_cfg = AppearanceConfig {
            theme_preset: "  My-West_Lake  ".into(),
            ..loaded.clone()
        };
        assert_eq!(custom_cfg.normalized().theme_preset, "my-west_lake");

        // 历史深色预设平滑迁移至「幽燕破晓」，保留用户深色偏好。
        for dark_id in [
            "default-dark",
            "github-dark",
            "one-dark",
            "tokyo-night",
            "dracula",
            "nord",
            "catppuccin-mocha",
            "gruvbox-dark",
        ] {
            let cfg = AppearanceConfig {
                theme_preset: dark_id.into(),
                ..loaded.clone()
            };
            assert_eq!(cfg.normalized().theme_preset, "youyan-dawn");
        }

        // 历史浅色预设迁移至亮色主力「红装素裹 · 晴空」。
        for light_id in [
            "default-light",
            "github-light",
            "catppuccin-latte",
            "solarized-light",
            "one-light",
            "tokyo-day",
            "nord-snow",
            "rose-pine-dawn",
            "everforest-light",
            "gruvbox-light",
            "ayu-light",
            "porcelain-mint",
        ] {
            let cfg = AppearanceConfig {
                theme_preset: light_id.into(),
                ..loaded.clone()
            };
            assert_eq!(cfg.normalized().theme_preset, "snow-clear");
        }
        Ok(())
    }

    #[test]
    fn refresh_signal_increments_monotonically_and_round_trips() -> io::Result<()> {
        let dir = tempfile::tempdir()?;
        let db = LocalRegistry::at(dir.path().to_path_buf());
        let key = WorkspaceKey::fresh();
        fs::create_dir_all(db.folder(key))?;
        assert!(db.load_refresh_signal(key)?.is_none());

        let s1 = db.emit_refresh_signal(key, &["git", "git"], Some("app"), Some("edited"))?;
        assert_eq!(s1.seq, 1);
        assert_eq!(s1.scopes, vec!["git"]);
        assert_eq!(s1.repo.as_deref(), Some("app"));
        assert_eq!(s1.reason.as_deref(), Some("edited"));

        let s2 = db.emit_refresh_signal(key, &[], None, None)?;
        assert_eq!(s2.seq, 2);
        assert_eq!(s2.scopes, vec!["git"]);
        assert_eq!(db.load_refresh_signal(key)?, Some(s2));
        Ok(())
    }

    #[test]
    fn ui_state_pull_strategy_defaults_to_rebase_and_roundtrips_merge() -> io::Result<()> {
        use gitspace_domain::history::PullStrategy;
        assert_eq!(
            WorkspaceUiState::default().git_pull_strategy,
            PullStrategy::Rebase
        );
        // 旧版配置缺失 git_pull_strategy 字段时必须默认回落到 Rebase
        let mut legacy_val = serde_json::to_value(WorkspaceUiState::default())
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        if let Some(obj) = legacy_val.as_object_mut() {
            obj.remove("git_pull_strategy");
        }
        let legacy: WorkspaceUiState = serde_json::from_value(legacy_val)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        assert_eq!(legacy.git_pull_strategy, PullStrategy::Rebase);

        let dir = tempfile::tempdir()?;
        let db = LocalRegistry::at(dir.path().to_path_buf());
        let key = WorkspaceKey::fresh();
        fs::create_dir_all(db.folder(key))?;
        let state = WorkspaceUiState {
            git_pull_strategy: PullStrategy::Merge,
            ..WorkspaceUiState::default()
        };
        db.save_ui_state(key, &state)?;
        let loaded = db.load_ui_state(key)?;
        assert_eq!(loaded.git_pull_strategy, PullStrategy::Merge);
        Ok(())
    }

    #[test]
    fn git_annotations_v1_migrates_seamlessly_to_v2() -> io::Result<()> {
        let dir = tempfile::tempdir()?;
        let db = LocalRegistry::at(dir.path().to_path_buf());
        let key = WorkspaceKey::fresh();
        fs::create_dir_all(db.folder(key))?;
        let id = uuid::Uuid::new_v4();
        let v1_json = serde_json::json!({
            "schema_version": 1,
            "items": [{
                "id": id,
                "checkout_rel": "app",
                "file_path": "src/main.rs",
                "side_key": "working",
                "left": false,
                "line_no": 12,
                "snippet": "let x = 1;",
                "body": "检查此处边界",
                "resolved": false,
                "created_at": "2026-12-22 10:00"
            }]
        });
        fs::write(
            db.folder(key).join("git-annotations.json"),
            serde_json::to_vec(&v1_json)
                .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?,
        )?;
        let loaded = db.load_git_annotations(key)?;
        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded[0].id, id);
        assert!(loaded[0].line_text.is_empty());
        assert!(loaded[0].context_before.is_none());
        assert!(loaded[0].linked_req_id.is_none());
        assert!(loaded[0].linked_note_id.is_none());

        let mut updated = loaded;
        updated[0].line_text = "    let x = 1;".into();
        updated[0].context_before = Some("fn main() {".into());
        updated[0].context_after = Some("}".into());
        updated[0].linked_req_id = Some("REQ-20261222-012".into());
        db.save_git_annotations(key, &updated)?;
        let raw_v2: serde_json::Value = read_json(&db.folder(key).join("git-annotations.json"))?;
        assert_eq!(raw_v2["schema_version"], 2);
        let reloaded = db.load_git_annotations(key)?;
        assert_eq!(reloaded, updated);
        Ok(())
    }
}
