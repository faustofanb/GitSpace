//! 本机新版登记。独立快照先落盘，只有成功替换索引才改变活动工作区。

pub(crate) mod actions;
mod annotations;
mod app_prefs;
pub(crate) mod checkpoints;
mod delivery;
pub(crate) mod documents;
mod editor;
pub(crate) mod handoff;
mod jobs;
pub mod mcp;
mod policy;
mod refresh_signal;
pub(crate) mod remote;
pub(crate) mod review;
mod rounds;
mod services;
pub(crate) mod spec_versions;
pub(crate) mod trees;
mod ui_state;
mod validation;

pub use annotations::{AnnotationSyncState, GitLineAnnotation};
pub use app_prefs::{
    AppPrefsConfig, DocumentsPrefs, GitGlobalPrefs, McpPrefs, OpsPrefs, ShellPrefs, TerminalPrefs,
    WorkPrefs, format_now_hms,
};
pub use refresh_signal::WorkspaceRefreshSignal;
pub use ui_state::{SavedBgSession, WorkspaceUiState};

use gitspace_application::{Catalog, Registration, Registry, WorkspaceRef, policy::Fingerprint};
use gitspace_domain::{WorkspaceKey, discovery::DiscoveryConfig};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use std::{
    collections::BTreeMap,
    fs::{self, File},
    io::{self, Read, Write},
    path::{Path, PathBuf},
    time::{Duration, Instant, SystemTime},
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
        let theme_preset = normalize_theme_id(&self.theme_preset);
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

/// 供 `AppearanceConfig` 与 `WorkspaceUiState` 默认启用的布尔开关复用。
fn default_true() -> bool {
    true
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
    /// 桌面与独立 MCP 按同一可执行文件定位项目，客户端的工作目录不参与选择（结果进程内缓存）。
    pub fn for_user() -> io::Result<Self> {
        static CACHED_ROOT: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();
        let explicit = std::env::var_os("GITSPACE_PROJECT_ROOT").map(PathBuf::from);
        if let Some(ref root) = explicit {
            return Self::in_project(root, dirs::home_dir().as_deref());
        }
        let root = if let Some(cached) = CACHED_ROOT.get() {
            cached.clone()
        } else {
            let exe = std::env::current_exe()?;
            let found = exe
                .ancestors()
                .skip(1)
                .find(|p| {
                    p.join("Cargo.toml").is_file()
                        && p.join("crates/workspace/Cargo.toml").is_file()
                })
                .map(Path::to_path_buf)
                .ok_or_else(|| {
                    io::Error::other(
                        "无法定位 GitSpace 项目根，请设置 GITSPACE_PROJECT_ROOT 为项目绝对路径",
                    )
                })?;
            let _ = CACHED_ROOT.set(found.clone());
            found
        };
        Self::in_project(&root, dirs::home_dir().as_deref())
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
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(fallback()),
            Ok(_) | Err(_) => {
                backup_corrupt_json(&self.directory.join("tabs.json"));
                return Ok(fallback());
            }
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

    /// 解析当前有效活动工作区：非受限句柄下优先采信 `tabs.json` 中 `schema_version == 1` 且仍存在于
    /// `catalog.workspaces` 的 `active`；文件缺失、损坏或对应工作区已移除时回退 `index.json` 的 `catalog.active`。
    pub fn effective_active_workspace(&self, catalog: &Catalog) -> Option<WorkspaceKey> {
        if self.pinned.is_none()
            && require_directory(&self.directory).is_ok()
            && let Ok(tabs) = read_json::<WindowTabs>(&self.directory.join("tabs.json"))
            && tabs.schema_version == 1
            && let Some(active) = tabs.active
            && catalog.workspaces.iter().any(|w| w.key == active)
        {
            return Some(active);
        }
        catalog
            .active
            .filter(|key| catalog.workspaces.iter().any(|w| w.key == *key))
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
        let _guard = self.lock_registry()?;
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

    /// 返回指定授权工作区在应用数据目录下的独立状态目录路径。
    pub fn workspace_data_dir(&self, key: WorkspaceKey) -> io::Result<PathBuf> {
        if self.pinned.as_ref().is_some_and(|scope| scope.key != key) {
            return Err(io::Error::other("超出授权工作区"));
        }
        let dir = self.checked_folder(key)?;
        require_directory(&dir)?;
        Ok(dir)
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

    /// 更新 `ui-state.json` 中某仓库的命令自定义排序列表（供重命名、删除时同步维护，统一持 `lock_ui_state` 短锁防丢失更新）。
    pub fn update_repo_command_order(
        &self,
        key: WorkspaceKey,
        repo_rel: &str,
        transform: impl FnOnce(&mut Vec<String>),
    ) -> io::Result<()> {
        if self.pinned.as_ref().is_some_and(|scope| scope.key != key) {
            return Err(io::Error::other("超出授权工作区"));
        }
        let _lock = self.lock_ui_state(key)?;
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
        self.save_discovery_text_checked(key, raw, None)
    }

    /// 带可选前像指纹校验（CAS）的发现配置保存入口。
    pub fn save_discovery_text_checked(
        &self,
        key: WorkspaceKey,
        raw: &str,
        expected: Option<&Fingerprint>,
    ) -> io::Result<()> {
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
        let _guard = self.lock_workspace(key)?;
        let path = self.settings_path(key);
        check_optional_file_cas(&path, expected)?;
        write_json(&path, &config, true)
    }

    /// 读取本区策略草稿（`policy.json`）文本，缺失时返回最小合法草稿。
    pub fn read_policy_draft_text(&self, key: WorkspaceKey) -> io::Result<String> {
        let fallback = "{\n  \"schema_version\": 1\n}\n";
        self.read_optional_config(key, self.policy_path(key), fallback)
    }

    /// 校验完整 `Policy` 结构并原子保存策略草稿（调用方须已持有 `lock_workspace(key)`）。
    pub(crate) fn save_policy_draft_text_locked(
        &self,
        key: WorkspaceKey,
        raw: &str,
    ) -> io::Result<()> {
        self.save_policy_draft_text_locked_checked(key, raw, None)
    }

    /// 校验完整 `Policy` 结构并按可选前像指纹（CAS）保存策略草稿（调用方须已持有 `lock_workspace(key)`）。
    pub(crate) fn save_policy_draft_text_locked_checked(
        &self,
        key: WorkspaceKey,
        raw: &str,
        expected: Option<&Fingerprint>,
    ) -> io::Result<()> {
        if self.pinned.as_ref().is_some_and(|scope| scope.key != key) {
            return Err(io::Error::other("超出授权工作区"));
        }
        let dir = self.folder(key);
        require_directory(&dir)?;
        let parsed = Self::parse_policy(raw)?;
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
        let _ = parsed;
        let path = self.policy_path(key);
        check_optional_file_cas(&path, expected)?;
        write_json(&path, &value, true)
    }

    /// 校验完整 `Policy` 结构并原子保存策略草稿（不直接启用，仍须通过策略预览与确认）。
    pub fn save_policy_draft_text(&self, key: WorkspaceKey, raw: &str) -> io::Result<()> {
        self.save_policy_draft_text_checked(key, raw, None)
    }

    /// 带可选前像指纹校验（CAS）的策略草稿保存入口。
    pub fn save_policy_draft_text_checked(
        &self,
        key: WorkspaceKey,
        raw: &str,
        expected: Option<&Fingerprint>,
    ) -> io::Result<()> {
        let _guard = self.lock_workspace(key)?;
        self.save_policy_draft_text_locked_checked(key, raw, expected)
    }

    /// 读取本区文档库设置（`documents.json`）文本，缺失时返回默认模板。
    pub fn read_documents_settings_text(&self, key: WorkspaceKey) -> io::Result<String> {
        let fallback = "{\n  \"schema_version\": 1\n}\n";
        self.read_optional_config(key, self.document_settings(key), fallback)
    }

    /// 校验并原子保存本区文档库设置（`documents.json`），若已绑定 `vault.json` 则同步更新其 `layout` 并失效旧索引。
    pub fn save_documents_settings_text(&self, key: WorkspaceKey, raw: &str) -> io::Result<()> {
        self.apply_documents_settings_checked(key, raw, None)
    }

    /// 带可选前像指纹校验（CAS）的文档库设置保存入口。
    pub fn save_documents_settings_text_checked(
        &self,
        key: WorkspaceKey,
        raw: &str,
        expected: Option<&Fingerprint>,
    ) -> io::Result<()> {
        self.apply_documents_settings_checked(key, raw, expected)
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

    /// 读取全局外观与字体偏好；缺失时返回默认值，文件损坏或版本不符时备份现场后返回默认值。
    pub fn load_appearance(&self) -> io::Result<AppearanceConfig> {
        if require_directory(&self.directory).is_err() {
            return Ok(AppearanceConfig::default());
        }
        let path = self.appearance_path();
        match read_json::<AppearanceConfig>(&path) {
            Ok(cfg) if cfg.schema_version == 1 => Ok(cfg.normalized()),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(AppearanceConfig::default()),
            Ok(_) => {
                backup_corrupt_json(&path);
                Ok(AppearanceConfig::default())
            }
            Err(e) if e.kind() == io::ErrorKind::InvalidData => {
                backup_corrupt_json(&path);
                Ok(AppearanceConfig::default())
            }
            Err(e) => Err(e),
        }
    }

    /// 确保登记目录以 `0700` 创建，且在缺失 `index.json` 时原子补齐空索引，防止预写全局配置破坏 `load()`/`initialize()`。
    pub(crate) fn ensure_registry_initialized(&self) -> io::Result<()> {
        if !self.directory.is_absolute() {
            return Err(io::Error::other("登记目录必须是绝对路径"));
        }
        if let Some(parent) = self.directory.parent() {
            fs::create_dir_all(parent)?;
        }
        match private_directory(&self.directory) {
            Ok(()) => {}
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
                require_directory(&self.directory)?;
            }
            Err(e) => return Err(e),
        }
        let _guard = self.lock_registry()?;
        let idx_path = self.directory.join("index.json");
        match fs::symlink_metadata(&idx_path) {
            Ok(_) => Ok(()),
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                write_json(&idx_path, &Index::new(&Catalog::default()), false)
            }
            Err(e) => Err(e),
        }
    }

    /// 原子保存全局外观与字体偏好（先确保目录与空索引就绪，再持登记锁防止并发写入覆盖）。
    pub fn save_appearance(&self, cfg: &AppearanceConfig) -> io::Result<()> {
        self.save_appearance_checked(cfg, None)
    }

    /// 带可选前像指纹校验（CAS）的全局外观偏好保存入口。
    pub fn save_appearance_checked(
        &self,
        cfg: &AppearanceConfig,
        expected: Option<&Fingerprint>,
    ) -> io::Result<()> {
        if self.pinned.is_some() {
            return Err(io::Error::other("受限工作区句柄不可修改全局外观偏好"));
        }
        self.ensure_registry_initialized()?;
        let _guard = self.lock_registry()?;
        let path = self.appearance_path();
        check_optional_file_cas(&path, expected)?;
        let clean = cfg.normalized();
        write_json(&path, &clean, true)
    }

    /// 全局自定义主题配置目录路径（`<data_dir>/themes`，不绑定单一客户工作区）。
    pub fn themes_dir(&self) -> PathBuf {
        self.directory.join("themes")
    }

    /// 确保全局自定义主题配置目录存在并返回其路径（先确保登记目录与 `index.json` 已初始化）。
    pub fn ensure_themes_dir(&self) -> io::Result<PathBuf> {
        self.ensure_registry_initialized()?;
        let dir = self.themes_dir();
        if !dir.exists() {
            match private_directory(&dir) {
                Ok(()) => {}
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => require_directory(&dir)?,
                Err(e) => return Err(e),
            }
        }
        Ok(dir)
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
    pub(super) fn lock_refresh_signal(&self, key: WorkspaceKey) -> io::Result<File> {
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

    /// 独立工作区界面布局状态锁（避免折叠/切换页签与 Git 或文档写入争用 `workspace.lock`）。
    pub(crate) fn lock_ui_state(&self, key: WorkspaceKey) -> io::Result<File> {
        let dir = self.folder(key);
        require_directory(&dir)?;
        Self::exclusive_with_budget(
            &dir.join("ui-state.lock"),
            Duration::from_millis(2500),
            None,
            "界面状态正在写入，请稍后重试",
        )
    }

    /// 独立编辑器草稿锁（避免草稿自动保存阻塞主工作区文档与 Git 操作）。
    pub(crate) fn lock_editor_drafts(&self, key: WorkspaceKey) -> io::Result<File> {
        let dir = self.folder(key);
        require_directory(&dir)?;
        Self::exclusive_with_budget(
            &dir.join("editor-drafts.lock"),
            Duration::from_millis(2500),
            None,
            "编辑草稿正在写入，请稍后重试",
        )
    }

    /// 物理仓和资源门禁保留短超时快速失败锁（不掩盖真实系统/权限错误，兼顾外置盘 APFS 双 fsync 延迟）。
    fn exclusive(lock_path: &Path) -> io::Result<File> {
        Self::exclusive_with_budget(
            lock_path,
            Duration::from_millis(250),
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
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
                require_directory(&self.directory)?;
                let idx_path = self.directory.join("index.json");
                match fs::symlink_metadata(&idx_path) {
                    Ok(_) => self.load().map(|_| ()),
                    Err(e) if e.kind() == io::ErrorKind::NotFound => {
                        let mut has_known = false;
                        let mut has_unknown = false;
                        for ent in fs::read_dir(&self.directory)? {
                            let ent = ent?;
                            let name = ent.file_name();
                            match name.to_str() {
                                Some(
                                    "global-policy.json"
                                    | "global-policy-audit.json"
                                    | "app-prefs.json"
                                    | "appearance.json"
                                    | "tabs.json"
                                    | "external-apps.json"
                                    | "ai-agents.json"
                                    | "themes",
                                ) => has_known = true,
                                Some("registry.lock" | "global-policy.lock") => {}
                                _ => has_unknown = true,
                            }
                        }
                        if has_known && !has_unknown {
                            let _guard = self.lock_registry()?;
                            write_json(&idx_path, &Index::new(&Catalog::default()), false)
                        } else {
                            Err(io::Error::other(
                                "目标目录已存在但不是已初始化的 GitSpace 数据目录",
                            ))
                        }
                    }
                    Err(e) => Err(e),
                }
            }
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

/// 校验主题 ID 是否为安全的 slug：`1..=64` 字节、首字符为 ASCII 字母或数字，其余仅允许 `-`/`_`。
pub fn is_valid_theme_id(raw: &str) -> bool {
    let s = raw.trim();
    if s.is_empty() || s.len() > 64 {
        return false;
    }
    let bytes = s.as_bytes();
    if !bytes[0].is_ascii_alphanumeric() {
        return false;
    }
    bytes
        .iter()
        .all(|b| b.is_ascii_alphanumeric() || *b == b'-' || *b == b'_')
}

/// 规范化持久化主题 ID：迁移历史深浅旧 ID、保留合法自定义主题 slug，非法值回退 `snow-clear`。
pub fn normalize_theme_id(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return "snow-clear".to_owned();
    }
    let lowered = trimmed.to_ascii_lowercase();
    if matches!(
        lowered.as_str(),
        "default-dark"
            | "github-dark"
            | "one-dark"
            | "tokyo-night"
            | "dracula"
            | "nord"
            | "catppuccin-mocha"
            | "gruvbox-dark"
    ) {
        return "youyan-dawn".to_owned();
    }
    if matches!(
        lowered.as_str(),
        "default-light"
            | "github-light"
            | "catppuccin-latte"
            | "solarized-light"
            | "one-light"
            | "tokyo-day"
            | "nord-snow"
            | "rose-pine-dawn"
            | "everforest-light"
            | "gruvbox-light"
            | "ayu-light"
            | "porcelain-mint"
    ) {
        return "snow-clear".to_owned();
    }
    if is_valid_theme_id(&lowered) {
        lowered
    } else {
        "snow-clear".to_owned()
    }
}

/// 安全读取常规文件（拒绝软链、目录、硬链接与超限对象，供桌面主题目录复用）。
pub fn read_regular_file(path: &Path, limit: u64) -> io::Result<Vec<u8>> {
    read_regular(path, limit)
}

/// 原子写入 JSON 文件（供桌面主题目录导出复用）。
pub fn write_atomic_json<T: Serialize>(path: &Path, value: &T, overwrite: bool) -> io::Result<()> {
    write_json(path, value, overwrite)
}

/// 当 JSON 状态文件损坏或版本不兼容时，将其无覆写备份为 `<name>.corrupt-<epoch>.bak` 以保留现场。
/// 校验目标配置文件当前内容指纹是否与调用方持有的前像一致（`expected == None` 时跳过检查）。
pub(super) fn check_optional_file_cas(
    path: &Path,
    expected: Option<&Fingerprint>,
) -> io::Result<()> {
    let Some(exp) = expected else {
        return Ok(());
    };
    let actual_bytes = match fs::read(path) {
        Ok(b) => b,
        Err(e) if e.kind() == io::ErrorKind::NotFound => Vec::new(),
        Err(e) => return Err(e),
    };
    let actual = Fingerprint::bytes(&actual_bytes);
    if &actual != exp {
        return Err(io::Error::other(
            "配置在编辑期间已被其他窗口或外部工具修改，请保留当前输入并重新载入核对",
        ));
    }
    Ok(())
}

/// 按前缀、后缀、文件数量与可选总字节上限淘汰最旧的历史辅助文件（永远保留 `keep_path`）。
pub(super) fn prune_prefixed_files(
    dir: &Path,
    prefix: &str,
    suffix: &str,
    keep_count: usize,
    max_total_bytes: Option<u64>,
    keep_path: &Path,
) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let mut rows: Vec<(SystemTime, u64, PathBuf)> = Vec::new();
    let mut keep_size = keep_path.metadata().map(|m| m.len()).unwrap_or(0);
    for entry in entries.flatten() {
        let fname = entry.file_name();
        let Some(name) = fname.to_str() else {
            continue;
        };
        if !name.starts_with(prefix) || (!suffix.is_empty() && !name.ends_with(suffix)) {
            continue;
        }
        let path = entry.path();
        if path == keep_path {
            continue;
        }
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        if !meta.is_file() {
            continue;
        }
        let modified = meta.modified().unwrap_or(SystemTime::UNIX_EPOCH);
        rows.push((modified, meta.len(), path));
    }
    rows.sort_unstable_by_key(|row| std::cmp::Reverse(row.0));
    let other_budget = keep_count.saturating_sub(1);
    for (idx, (_, len, path)) in rows.into_iter().enumerate() {
        let over_count = idx >= other_budget;
        let over_bytes = max_total_bytes.is_some_and(|cap| keep_size.saturating_add(len) > cap);
        if over_count || over_bytes {
            let _ = fs::remove_file(path);
        } else {
            keep_size = keep_size.saturating_add(len);
        }
    }
}

pub(super) fn backup_corrupt_json(path: &Path) {
    let Ok(meta) = path.symlink_metadata() else {
        return;
    };
    if !meta.is_file() {
        return;
    }
    let ts = std::time::SystemTime::now()
        .duration_since(std::time::SystemTime::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let stem = path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("state.json");
    let bak = path.with_file_name(format!("{stem}.corrupt-{ts}.bak"));
    if !bak.exists() {
        let _ = fs::rename(path, &bak);
    }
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
            repos
                .into_iter()
                .next()
                .map(|r| r.commands)
                .ok_or_else(|| io::Error::other("缺少仓库命令快照"))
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
        assert!(remove(&original).is_err_and(|e| e.contains("已变化")));
        let before = db.read_policy_draft_text(key)?;
        assert!(remove(&units()?).is_err_and(|e| e.contains("引用")));
        assert_eq!(db.read_policy_draft_text(key)?, before);
        let mut policy = read_ops_policy(&db, key)?;
        policy
            .repositories
            .get_mut("backend")
            .ok_or_else(|| io::Error::other("缺少 backend 仓库配置"))?
            .remove("needs.compile");
        db.save_policy_draft_text(key, &LocalRegistry::format_policy(&policy))?;
        db.set_commands_temporary(key, "backend", &root, &units()?, false)?;
        assert!(units()?.iter().all(|c| !c.temporary && c.show_in_shortcuts));
        assert!(units()?.iter().any(|c| c.origin == CommandOrigin::Ai));
        let shared = list()?
            .into_iter()
            .find(|c| c.key == "job.common")
            .ok_or_else(|| io::Error::other("缺少 job.common"))?;
        assert!(remove(&[units()?[0].clone(), shared]).is_err());
        let auto = list()?
            .into_iter()
            .find(|c| c.key == "job.test")
            .ok_or_else(|| io::Error::other("缺少 job.test"))?;
        assert!(remove(&[auto]).is_err());
        let mut selected = units()?;
        selected.push(
            list()?
                .into_iter()
                .find(|c| c.key == "job.compile")
                .ok_or_else(|| io::Error::other("缺少 job.compile"))?,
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

        // 代表性诗词主题预设与合法自定义 slug 必须原样保留（完整 12 套目录校验在桌面端 `themes::catalog::tests`）。
        for preset_id in ["snow-clear", "youyan-dawn", "kunlun-ink"] {
            assert!(is_valid_theme_id(preset_id));
            let cfg = AppearanceConfig {
                theme_preset: preset_id.into(),
                ..loaded.clone()
            };
            assert_eq!(cfg.normalized().theme_preset, preset_id);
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

    #[test]
    fn corrupt_ui_state_and_appearance_are_backed_up_before_fallback() -> io::Result<()> {
        let temp = tempfile::tempdir()?;
        let db = LocalRegistry::at(temp.path().join("data"));
        fs::create_dir_all(&db.directory)?;
        let key = WorkspaceKey::fresh();
        fs::create_dir_all(db.folder(key))?;

        let app_path = db.appearance_path();
        fs::write(&app_path, "{broken-json")?;
        let app_cfg = db.load_appearance()?;
        assert_eq!(app_cfg.schema_version, 1);
        let app_baks = fs::read_dir(&db.directory)?
            .filter_map(Result::ok)
            .filter(|e| {
                e.file_name()
                    .to_string_lossy()
                    .starts_with("appearance.json.corrupt-")
            })
            .count();
        assert_eq!(app_baks, 1);

        let ui_path = db.folder(key).join("ui-state.json");
        fs::write(&ui_path, "{broken-ui")?;
        let ui_state = db.load_ui_state(key)?;
        assert_eq!(ui_state.schema_version, 1);
        let ui_baks = fs::read_dir(db.folder(key))?
            .filter_map(Result::ok)
            .filter(|e| {
                e.file_name()
                    .to_string_lossy()
                    .starts_with("ui-state.json.corrupt-")
            })
            .count();
        assert_eq!(ui_baks, 1);
        Ok(())
    }

    #[test]
    fn save_git_annotations_prunes_above_2000_items() -> io::Result<()> {
        let temp = tempfile::tempdir()?;
        let db = LocalRegistry::at(temp.path().join("data"));
        let key = WorkspaceKey::fresh();
        fs::create_dir_all(db.folder(key))?;
        let items: Vec<GitLineAnnotation> = (0..2050)
            .map(|i| GitLineAnnotation {
                id: Uuid::new_v4(),
                checkout_rel: "api".into(),
                file_path: "src/lib.rs".into(),
                side_key: "working".into(),
                left: false,
                line_no: i + 1,
                snippet: "s".into(),
                line_text: String::new(),
                context_before: None,
                context_after: None,
                body: format!("n-{i}"),
                resolved: false,
                linked_req_id: None,
                linked_note_id: None,
                sync_state: AnnotationSyncState::LocalOnly,
                sync_error: None,
                created_at: "2026-12-26 00:00".into(),
            })
            .collect();
        db.save_git_annotations(key, &items)?;
        let reloaded = db.load_git_annotations(key)?;
        assert_eq!(reloaded.len(), 2000);
        assert_eq!(reloaded.first().map(|a| a.body.as_str()), Some("n-50"));
        assert_eq!(reloaded.last().map(|a| a.body.as_str()), Some("n-2049"));
        Ok(())
    }

    /// 回归测试：类外置卷/符号链接工作区激活且存在受限句柄时，受限句柄仍被拒绝写全局配置，
    /// 而非受限全局句柄可正常持久化主题、外观/字体、应用偏好、外部软件与 AI Agent 配置。
    #[test]
    fn global_prefs_reject_scoped_handle_but_persist_via_unscoped_with_external_volume_style_workspace()
    -> io::Result<()> {
        let temp = tempfile::tempdir()?;
        let ext_real = temp.path().join("Volumes/ext-disk/demo-ws");
        let git_dir = ext_real.join("app/.git");
        fs::create_dir_all(&git_dir)?;
        let ws_canon = ext_real.canonicalize()?;
        let git_canon = git_dir.canonicalize()?;
        let link_path = temp.path().join("ws-symlink");
        #[cfg(unix)]
        std::os::unix::fs::symlink(&ws_canon, &link_path)?;

        let db = LocalRegistry::at(temp.path().join("data"));
        let key = WorkspaceKey::fresh();
        let entry = WorkspaceRef {
            key,
            root: crate::identity(&ws_canon)?,
            version: Uuid::new_v4(),
        };
        let profile = Registration {
            workspace: entry.clone(),
            repositories: vec![gitspace_domain::CheckoutIdentity {
                repo: gitspace_domain::RepoKey {
                    workspace: key,
                    common: crate::identity(&git_canon)?,
                },
                git_dir: git_canon,
                relative_path: PathBuf::from("app"),
            }],
        };
        let mut catalog = Catalog::default();
        catalog.workspaces.push(entry.clone());
        catalog.active = Some(key);
        db.publish(&Catalog::default(), &catalog, Some(&profile))?;

        let scoped = db.scoped(entry);
        let appearance = AppearanceConfig {
            theme_preset: "jinggang-night".into(),
            ui_font_size: 14,
            code_font_size: 13,
            ..AppearanceConfig::default()
        };
        let app_prefs = AppPrefsConfig::default();
        let ext_apps = crate::ExternalAppsConfig {
            schema_version: 1,
            default_terminal: Some("terminal".into()),
            ..crate::ExternalAppsConfig::default()
        };
        let ai_agents = crate::AiAgentsConfig::default();

        // 受限句柄必须继续被拦截（安全边界不放松）。
        assert!(
            scoped
                .save_appearance(&appearance)
                .err()
                .is_some_and(|e| e.to_string().contains("受限工作区"))
        );
        assert!(
            scoped
                .save_app_prefs(&app_prefs)
                .err()
                .is_some_and(|e| e.to_string().contains("受限工作区"))
        );
        assert!(
            scoped
                .save_external_apps(&ext_apps)
                .err()
                .is_some_and(|e| e.to_string().contains("受限工作区"))
        );
        assert!(
            scoped
                .save_ai_agents(&ai_agents)
                .err()
                .is_some_and(|e| e.to_string().contains("受限工作区"))
        );

        // 非受限全局句柄在同一外置卷风格工作区激活期间可正常保存并回读全部全局偏好。
        db.save_appearance(&appearance)?;
        assert_eq!(db.load_appearance()?.theme_preset, "jinggang-night");
        assert_eq!(db.load_appearance()?.ui_font_size, 14);
        db.save_app_prefs(&app_prefs)?;
        db.save_external_apps(&ext_apps)?;
        assert_eq!(
            db.load_external_apps()?.default_terminal.as_deref(),
            Some("terminal")
        );
        db.save_ai_agents(&ai_agents)?;
        let _ = link_path;
        Ok(())
    }
}
