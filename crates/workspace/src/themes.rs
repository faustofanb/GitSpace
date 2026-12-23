//! 东方毛泽东诗词意象主题目录（12 套内置：6 浅 + 6 深）、外部 JSON 动态加载、
//! 校验诊断、模板导出与非递归防抖热重载监听器。
//!
//! 配置文件约定：
//! - 存放于全局数据目录下的 `themes/*.json`（忽略隐藏文件、符号链接与超过 256 KiB 的文件）。
//! - 同时支持「单主题 JSON 对象」与「主题包 `{ "schema_version": 1, "themes": [...] }`」。
//! - 极简配置仅需填写 `id`、`name`、`mode` 与 `colors.{bg,fg,primary}`，其余 14 色自动派生。
//! - 支持可选 `seal`、`quote`、`style`（表面材质/激活指示/圆角/阴影）与 `backdrop`（内置底图键/本地相对图片路径/不透明度）。
//! - 若自定义主题 `id` 与内置主题相同，则在原位覆写并标记 `overrides_builtin = true`。

use crate::registry::{read_regular, write_json};
use notify::{Config, Event, RecommendedWatcher, RecursiveMode, Watcher};
use serde::{Deserialize, Serialize};
use std::{
    fs, io,
    path::{Component, Path, PathBuf},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

/// 单个主题配置文件允许的最大字节数（256 KiB），避免误放超大文件阻塞启动。
pub const MAX_THEME_FILE_BYTES: u64 = 256 * 1024;

/// 单个外部主题背景图片允许的最大字节数（8 MiB），避免误放超大图片阻塞解码。
pub const MAX_THEME_IMAGE_BYTES: u64 = 8 * 1024 * 1024;

/// 连续写入时的最大防抖等待时长，避免编辑器高频写入导致热重载饿死。
const MAX_DEBOUNCE_WAIT: Duration = Duration::from_millis(1500);

/// 控件与卡片的表面材质风格。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ThemeSurfaceStyle {
    /// 宣纸素雅：克制 1px 细边、柔和内高光与轻投影。
    #[default]
    Paper,
    /// 金石碑刻：小圆角、硬朗高对比描边、关闭浮起阴影。
    Engraved,
    /// 丹漆釉面：微渐变釉面底色、饱和主色描边与深邃抬升阴影。
    Lacquer,
    /// 云岚玉润：温润大圆角、轻柔半透表面与柔和主色光晕。
    Mist,
}

impl ThemeSurfaceStyle {
    /// 返回表面材质对应的中文短标签。
    pub fn label(self) -> &'static str {
        match self {
            Self::Paper => "宣纸",
            Self::Engraved => "碑刻",
            Self::Lacquer => "丹漆",
            Self::Mist => "云岚",
        }
    }
}

/// 导轨、分段器与列表选中态的激活指示器风格。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ThemeIndicatorStyle {
    /// 玉箸竖标：经典弹簧竖条与抬升胶囊。
    #[default]
    Bar,
    /// 朱砂印记：主题色印章浅底与 1px 主色实边框。
    Seal,
    /// 天光微晕：主色微渐变填充与柔和外发光阴影。
    Glow,
    /// 墨线横批：利落底部 2px 强调横线，去厚重胶囊背景。
    Underline,
}

impl ThemeIndicatorStyle {
    /// 返回激活指示器对应的中文短标签。
    pub fn label(self) -> &'static str {
        match self {
            Self::Bar => "玉箸",
            Self::Seal => "朱印",
            Self::Glow => "天光",
            Self::Underline => "墨线",
        }
    }
}

/// 随主题切换的控件几何与材质参数。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ThemeControlStyle {
    /// 卡片与容器表面材质风格。
    pub surface: ThemeSurfaceStyle,
    /// 导航与列表激活指示器风格。
    pub indicator: ThemeIndicatorStyle,
    /// 常规控件圆角（px，钳制至 `2..=12`）。
    pub radius: u8,
    /// 面板、卡片与弹窗大圆角（px，钳制至 `4..=16`）。
    pub radius_lg: u8,
    /// 是否启用浮起投影（碑刻风格默认关闭）。
    pub shadow: bool,
}

impl Default for ThemeControlStyle {
    /// 返回默认宣纸素雅、玉箸竖标、6/10px 圆角与开启阴影的控件参数。
    fn default() -> Self {
        Self {
            surface: ThemeSurfaceStyle::Paper,
            indicator: ThemeIndicatorStyle::Bar,
            radius: 6,
            radius_lg: 10,
            shadow: true,
        }
    }
}

impl ThemeControlStyle {
    /// 将圆角钳制至安全区间 `[2..=12]` 与 `[4..=16]`。
    pub fn normalized(self) -> Self {
        Self {
            surface: self.surface,
            indicator: self.indicator,
            radius: self.radius.clamp(2, 12),
            radius_lg: self.radius_lg.clamp(4, 16),
            shadow: self.shadow,
        }
    }
}

/// 主题艺术底图来源与默认不透明度规范。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ThemeBackdropSpec {
    /// 内置水墨/青绿山水底图键（默认等于内置主题 ID）。
    pub builtin_art: Option<String>,
    /// 经安全校验的外部本地图片规范路径（仅限 `themes/` 目录内常规文件）。
    pub image_path: Option<PathBuf>,
    /// 基准底图不透明度百分比（`0..=60`，对应 `0.0..=0.60`）。
    pub opacity: u8,
}

impl Default for ThemeBackdropSpec {
    /// 返回无默认底图、基准不透明度 26% 的配置。
    fn default() -> Self {
        Self {
            builtin_art: None,
            image_path: None,
            opacity: 26,
        }
    }
}

impl ThemeBackdropSpec {
    /// 返回钳制后的浮点不透明度（`0.0..=0.60`）。
    pub fn opacity_f32(&self) -> f32 {
        f32::from(self.opacity.min(60)) / 100.0
    }

    /// 是否绑定了内置底图键或已校验的外部图片路径。
    pub fn has_art(&self) -> bool {
        self.image_path.is_some()
            || self
                .builtin_art
                .as_deref()
                .is_some_and(|key| !key.trim().is_empty())
    }
}

/// 主题明暗模式分类（独立于 UI 框架，供工作区存储层与桌面层共用）。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ThemeModeKind {
    /// 浅色主题。
    Light,
    /// 深色主题。
    Dark,
}

impl ThemeModeKind {
    /// 是否为深色主题。
    pub fn is_dark(self) -> bool {
        matches!(self, Self::Dark)
    }
}

/// 主题定义来源。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ThemeSource {
    /// 程序内置的毛泽东诗词意象主题。
    Builtin,
    /// 从用户配置目录动态加载的 JSON 文件。
    UserFile(PathBuf),
}

impl ThemeSource {
    /// 是否来自用户外部配置文件。
    pub fn is_user(&self) -> bool {
        matches!(self, Self::UserFile(_))
    }

    /// 若来自用户文件则返回其路径。
    pub fn path(&self) -> Option<&Path> {
        match self {
            Self::Builtin => None,
            Self::UserFile(p) => Some(p.as_path()),
        }
    }
}

/// 词法高亮 6 色扩展覆盖（可选）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ThemeSyntaxColors {
    /// 关键字颜色（`0xRRGGBB`）。
    pub keyword: u32,
    /// 字符串颜色（`0xRRGGBB`）。
    pub string: u32,
    /// 注释颜色（`0xRRGGBB`）。
    pub comment: u32,
    /// 数字常量颜色（`0xRRGGBB`）。
    pub number: u32,
    /// 类型与类名颜色（`0xRRGGBB`）。
    pub kind: u32,
    /// 属性与函数名颜色（`0xRRGGBB`）。
    pub attr: u32,
}

/// 单个诗词金石主题的完整规范定义（17 个核心实色 + 可选语法与提交图扩展）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ThemeSpec {
    /// 持久化标识（ASCII 小写字母/数字/`-`/`_`，如 `snow-clear`、`changsha-autumn`）。
    pub id: String,
    /// 中文显示名称。
    pub name: String,
    /// 简短配色意象说明。
    pub subtitle: String,
    /// 诗词篇目出处（如 `《沁园春·长沙》`）。
    pub poem: String,
    /// `⌘⇧L` 明暗配对切换的目标主题 ID（可选）。
    pub pair_id: Option<String>,
    /// 所属明暗模式。
    pub mode: ThemeModeKind,
    /// 主题来源（内置或外部配置文件）。
    pub source: ThemeSource,
    /// 是否覆写了同 ID 的内置主题。
    pub overrides_builtin: bool,
    /// 主工作区画布背景色（`0xRRGGBB`）。
    pub bg: u32,
    /// 侧栏、顶栏、导轨与状态栏壳层底色。
    pub sidebar: u32,
    /// 次级容器与静音背景色。
    pub muted: u32,
    /// 浮层、弹窗与下拉菜单背景色。
    pub popover: u32,
    /// 常规分割线与边框色。
    pub border: u32,
    /// 主正文前景色。
    pub fg: u32,
    /// 次要说明文字色。
    pub muted_fg: u32,
    /// 主操作按钮/强强调底色。
    pub primary: u32,
    /// 主操作按钮前景色。
    pub primary_fg: u32,
    /// 焦点环、链接与激活指示强调色。
    pub accent: u32,
    /// 焦点面板内的列表/表格选中行底色。
    pub list_active: u32,
    /// 失焦面板内的列表/表格静默选中行底色。
    pub list_active_unfocused: u32,
    /// 列表/表格悬停行底色。
    pub list_hover: u32,
    /// 信息/数据流语义色（江水碧青）。
    pub info: u32,
    /// 成功/就绪/通过语义色（青山苍翠 / 漫江碧透）。
    pub success: u32,
    /// 警告/慢查询/断点语义色（秋林琥珀 / 晨曦赭金）。
    pub warning: u32,
    /// 错误/异常/破坏性操作语义色（赤焰深绯）。
    pub danger: u32,
    /// 可选词法高亮 6 色覆盖。
    pub syntax: Option<ThemeSyntaxColors>,
    /// 可选提交历史图与需求页签组 8 色覆盖。
    pub graph: Option<[u32; 8]>,
    /// 1–2 字方印题款文字。
    pub seal: String,
    /// 毛诗词代表名句（用于总览顶栏、空状态与主题 Tooltip 题款）。
    pub quote: String,
    /// 控件表面材质、激活指示器、圆角与阴影风格。
    pub style: ThemeControlStyle,
    /// 主题艺术底图来源与默认不透明度。
    pub backdrop: ThemeBackdropSpec,
}

/// 单个外部主题文件解析失败时记录的诊断信息（不阻塞其余合法主题加载）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ThemeLoadDiagnostic {
    /// 配置文件名（不含目录）。
    pub file_name: String,
    /// 配置文件完整路径。
    pub path: PathBuf,
    /// 简明中文错误原因。
    pub message: String,
}

/// 已合并内置主题与用户动态配置的运行时主题目录。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ThemeCatalog {
    /// 按展示顺序排列的全部主题（内置 12 套在原位，覆写保留原位，新增自定义追加其后）。
    pub themes: Vec<ThemeSpec>,
    /// 动态加载过程中产生的非致命诊断错误列表。
    pub diagnostics: Vec<ThemeLoadDiagnostic>,
    /// 扫描过的用户主题目录路径（纯内置测试目录为 `None`）。
    pub themes_dir: Option<PathBuf>,
}

impl Default for ThemeCatalog {
    fn default() -> Self {
        Self::builtin()
    }
}

impl ThemeCatalog {
    /// 构造仅包含 12 套内置毛泽东诗词意象主题的目录。
    pub fn builtin() -> Self {
        Self {
            themes: builtin_themes(),
            diagnostics: Vec::new(),
            themes_dir: None,
        }
    }

    /// 按 ID 查找主题；历史深色 ID 迁移至 `youyan-dawn`，其余未命中回退至首套 `snow-clear`。
    pub fn find(&self, id: &str) -> &ThemeSpec {
        let trimmed = id.trim();
        let lowered = trimmed.to_ascii_lowercase();
        if let Some(found) = self.themes.iter().find(|t| t.id == lowered) {
            return found;
        }
        if is_legacy_dark_preset(&lowered)
            && let Some(dark) = self.themes.iter().find(|t| t.id == "youyan-dawn")
        {
            return dark;
        }
        self.themes
            .iter()
            .find(|t| t.id == "snow-clear")
            .unwrap_or(&self.themes[0])
    }

    /// 返回 `⌘⇧L` 快速明暗切换对应的配对主题 ID（优先尊重 `pair_id` 且确保目标存在）。
    pub fn paired_opposite(&self, id: &str) -> &str {
        let cur = self.find(id);
        if let Some(pair) = cur.pair_id.as_deref()
            && let Some(target) = self.themes.iter().find(|t| t.id == pair)
            && target.mode != cur.mode
        {
            return target.id.as_str();
        }
        let fallback_id = if cur.mode.is_dark() {
            "snow-clear"
        } else {
            "youyan-dawn"
        };
        if let Some(target) = self.themes.iter().find(|t| t.id == fallback_id) {
            return target.id.as_str();
        }
        self.themes
            .iter()
            .find(|t| t.mode != cur.mode)
            .map_or(cur.id.as_str(), |t| t.id.as_str())
    }

    /// 返回来自外部配置文件的主题数量（含覆写内置的主题）。
    pub fn custom_count(&self) -> usize {
        self.themes.iter().filter(|t| t.source.is_user()).count()
    }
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

/// 判断历史主题 ID 是否属于暗色系（用于无损迁移至「幽燕破晓」）。
fn is_legacy_dark_preset(id: &str) -> bool {
    matches!(
        id,
        "default-dark"
            | "github-dark"
            | "one-dark"
            | "tokyo-night"
            | "dracula"
            | "nord"
            | "catppuccin-mocha"
            | "gruvbox-dark"
    )
}

/// 判断历史主题 ID 是否属于已下线的旧浅色预设。
fn is_legacy_light_preset(id: &str) -> bool {
    matches!(
        id,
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
    )
}

/// 规范化持久化主题 ID：迁移历史深浅旧 ID、保留合法自定义主题 slug，非法值回退 `snow-clear`。
pub fn normalize_theme_id(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return "snow-clear".to_owned();
    }
    let lowered = trimmed.to_ascii_lowercase();
    if is_legacy_dark_preset(&lowered) {
        return "youyan-dawn".to_owned();
    }
    if is_legacy_light_preset(&lowered) {
        return "snow-clear".to_owned();
    }
    if is_valid_theme_id(&lowered) {
        lowered
    } else {
        "snow-clear".to_owned()
    }
}

/// 内置 12 套毛泽东诗词意象主题常量切片参数，便于集中校对与保持可读对比度。
struct BuiltinSeed {
    id: &'static str,
    name: &'static str,
    subtitle: &'static str,
    poem: &'static str,
    seal: &'static str,
    quote: &'static str,
    surface: ThemeSurfaceStyle,
    indicator: ThemeIndicatorStyle,
    radius: u8,
    radius_lg: u8,
    backdrop_opacity: u8,
    pair_id: &'static str,
    mode: ThemeModeKind,
    bg: u32,
    sidebar: u32,
    muted: u32,
    popover: u32,
    border: u32,
    fg: u32,
    muted_fg: u32,
    primary: u32,
    primary_fg: u32,
    accent: u32,
    list_active: u32,
    list_active_unfocused: u32,
    list_hover: u32,
    info: u32,
    success: u32,
    warning: u32,
    danger: u32,
}

const BUILTIN_SEEDS: &[BuiltinSeed] = &[
    // ── 浅色 6 套 ──────────────────────────────────────────────────────────
    BuiltinSeed {
        id: "snow-clear",
        name: "红装素裹 · 晴空",
        subtitle: "淡天青壳 · 素雪宣纸 · 六盘天青",
        poem: "《沁园春·雪》《清平乐·六盘山》",
        seal: "晴空",
        quote: "天高云淡，望断南飞雁",
        surface: ThemeSurfaceStyle::Paper,
        indicator: ThemeIndicatorStyle::Bar,
        radius: 6,
        radius_lg: 10,
        backdrop_opacity: 28,
        pair_id: "youyan-dawn",
        mode: ThemeModeKind::Light,
        bg: 0xf3f7fa,
        sidebar: 0xd8e8f6,
        muted: 0xcde0f0,
        popover: 0xffffff,
        border: 0xa8c5de,
        fg: 0x12202e,
        muted_fg: 0x435b70,
        primary: 0x155fb5,
        primary_fg: 0xf7fbff,
        accent: 0x155fb5,
        list_active: 0xcbe2fa,
        list_active_unfocused: 0xdbe6ef,
        list_hover: 0xe1edf7,
        info: 0x14748f,
        success: 0x1a7f5d,
        warning: 0xb5620e,
        danger: 0xba3125,
    },
    BuiltinSeed {
        id: "snow-vermilion",
        name: "红装素裹 · 霁红",
        subtitle: "淡朱釉壳 · 暖宣玉白 · 印泥朱砂",
        poem: "《沁园春·雪》《清平乐·六盘山》",
        seal: "霁红",
        quote: "看红装素裹，分外妖娆",
        surface: ThemeSurfaceStyle::Lacquer,
        indicator: ThemeIndicatorStyle::Seal,
        radius: 5,
        radius_lg: 9,
        backdrop_opacity: 28,
        pair_id: "jinggang-torch",
        mode: ThemeModeKind::Light,
        bg: 0xf8f5f2,
        sidebar: 0xf0dad5,
        muted: 0xe8ccc5,
        popover: 0xfffcfa,
        border: 0xd6aba3,
        fg: 0x211413,
        muted_fg: 0x664c47,
        primary: 0xbf2c22,
        primary_fg: 0xfffafa,
        accent: 0xbf2c22,
        list_active: 0xf7d2cc,
        list_active_unfocused: 0xebdedb,
        list_hover: 0xf2e3e0,
        info: 0x1d6c87,
        success: 0x207e5d,
        warning: 0xb5620e,
        danger: 0x7a1226,
    },
    BuiltinSeed {
        id: "changsha-autumn",
        name: "橘子洲头 · 层林",
        subtitle: "暖杏宣壳 · 熟宣秋光 · 枫林赭橘",
        poem: "《沁园春·长沙》",
        seal: "层林",
        quote: "看万山红遍，层林尽染",
        surface: ThemeSurfaceStyle::Paper,
        indicator: ThemeIndicatorStyle::Seal,
        radius: 7,
        radius_lg: 12,
        backdrop_opacity: 30,
        pair_id: "loushan-dusk",
        mode: ThemeModeKind::Light,
        bg: 0xfaf3e8,
        sidebar: 0xf0dac0,
        muted: 0xe7cbaa,
        popover: 0xfffdf8,
        border: 0xd4b388,
        fg: 0x26190f,
        muted_fg: 0x664e38,
        primary: 0xb5440a,
        primary_fg: 0xfffcf7,
        accent: 0xb5440a,
        list_active: 0xf7d6b0,
        list_active_unfocused: 0xebdccb,
        list_hover: 0xf2e4d3,
        info: 0x1a7082,
        success: 0x227a54,
        warning: 0xa65d0a,
        danger: 0x911a32,
    },
    BuiltinSeed {
        id: "huichang-jade",
        name: "会昌青山 · 碧透",
        subtitle: "青瓷竹壳 · 浅竹宣纸 · 青山苍翠",
        poem: "《清平乐·会昌》《沁园春·长沙》",
        seal: "青山",
        quote: "踏遍青山人未老，风景这边独好",
        surface: ThemeSurfaceStyle::Mist,
        indicator: ThemeIndicatorStyle::Underline,
        radius: 9,
        radius_lg: 14,
        backdrop_opacity: 30,
        pair_id: "swimming-jade",
        mode: ThemeModeKind::Light,
        bg: 0xeff6f2,
        sidebar: 0xd2e8dc,
        muted: 0xc5e0d1,
        popover: 0xfbfffe,
        border: 0x9ec7b2,
        fg: 0x10241d,
        muted_fg: 0x3e5e53,
        primary: 0x0f7556,
        primary_fg: 0xf5fcf9,
        accent: 0x0f7556,
        list_active: 0xc2e8d6,
        list_active_unfocused: 0xd8e7df,
        list_hover: 0xdfeee6,
        info: 0x176e87,
        success: 0x197a4e,
        warning: 0xab5f0e,
        danger: 0xb52e27,
    },
    BuiltinSeed {
        id: "loushan-mist",
        name: "娄山关 · 苍山雾",
        subtitle: "铁石冷壳 · 银石素纸 · 苍山靛青",
        poem: "《忆秦娥·娄山关》",
        seal: "雄关",
        quote: "雄关漫道真如铁，而今迈步从头越",
        surface: ThemeSurfaceStyle::Engraved,
        indicator: ThemeIndicatorStyle::Underline,
        radius: 2,
        radius_lg: 4,
        backdrop_opacity: 28,
        pair_id: "chishui-ink",
        mode: ThemeModeKind::Light,
        bg: 0xedf1f5,
        sidebar: 0xd3dde9,
        muted: 0xc5d2e1,
        popover: 0xf7fafe,
        border: 0x99aec4,
        fg: 0x121d29,
        muted_fg: 0x425466,
        primary: 0x244c87,
        primary_fg: 0xf7faff,
        accent: 0x244c87,
        list_active: 0xc9daf2,
        list_active_unfocused: 0xd8e0e8,
        list_hover: 0xdfe7f0,
        info: 0x1b6c85,
        success: 0x1f7758,
        warning: 0xa85d10,
        danger: 0xb32e25,
    },
    BuiltinSeed {
        id: "plum-blossom",
        name: "咏梅 · 俏寒",
        subtitle: "冰梅淡紫壳 · 寒玉雪白 · 寒梅紫绛",
        poem: "《卜算子·咏梅》",
        seal: "咏梅",
        quote: "已是悬崖百丈冰，犹有花枝俏",
        surface: ThemeSurfaceStyle::Mist,
        indicator: ThemeIndicatorStyle::Glow,
        radius: 9,
        radius_lg: 14,
        backdrop_opacity: 30,
        pair_id: "kunlun-night",
        mode: ThemeModeKind::Light,
        bg: 0xf6f2f8,
        sidebar: 0xe6d6f0,
        muted: 0xdac6e8,
        popover: 0xfefbff,
        border: 0xbfa5d1,
        fg: 0x211329,
        muted_fg: 0x5c456b,
        primary: 0x7e3494,
        primary_fg: 0xfdf9ff,
        accent: 0x7e3494,
        list_active: 0xe8ccf5,
        list_active_unfocused: 0xe5dbec,
        list_hover: 0xede2f3,
        info: 0x1f6d8f,
        success: 0x217c5c,
        warning: 0xad6010,
        danger: 0xb3273f,
    },
    // ── 深色 6 套 ──────────────────────────────────────────────────────────
    BuiltinSeed {
        id: "youyan-dawn",
        name: "幽燕破晓",
        subtitle: "深海冷青壳 · 破晓墨黛 · 楚天霁青",
        poem: "《浪淘沙·北戴河》《清平乐·会昌》",
        seal: "破晓",
        quote: "东方欲晓，莫道君行早",
        surface: ThemeSurfaceStyle::Paper,
        indicator: ThemeIndicatorStyle::Bar,
        radius: 6,
        radius_lg: 10,
        backdrop_opacity: 32,
        pair_id: "snow-clear",
        mode: ThemeModeKind::Dark,
        bg: 0x11171d,
        sidebar: 0x162636,
        muted: 0x1e3347,
        popover: 0x192938,
        border: 0x2d4a66,
        fg: 0xe8f0f7,
        muted_fg: 0x8ea6bd,
        primary: 0x4ea0ff,
        primary_fg: 0x09111a,
        accent: 0x4ea0ff,
        list_active: 0x193b5c,
        list_active_unfocused: 0x1a2733,
        list_hover: 0x192938,
        info: 0x4cc4d6,
        success: 0x4cc79c,
        warning: 0xe3a244,
        danger: 0xeb6057,
    },
    BuiltinSeed {
        id: "loushan-dusk",
        name: "娄山关 · 残阳",
        subtitle: "炙炭赤褐壳 · 玄铁暗褐 · 残阳琥珀",
        poem: "《忆秦娥·娄山关》",
        seal: "残阳",
        quote: "苍山如海，残阳如血",
        surface: ThemeSurfaceStyle::Lacquer,
        indicator: ThemeIndicatorStyle::Underline,
        radius: 4,
        radius_lg: 8,
        backdrop_opacity: 32,
        pair_id: "changsha-autumn",
        mode: ThemeModeKind::Dark,
        bg: 0x161210,
        sidebar: 0x281a13,
        muted: 0x36241b,
        popover: 0x291d16,
        border: 0x543929,
        fg: 0xf2e8df,
        muted_fg: 0xad9887,
        primary: 0xed9237,
        primary_fg: 0x140d08,
        accent: 0xed9237,
        list_active: 0x472c16,
        list_active_unfocused: 0x2a201a,
        list_hover: 0x291e18,
        info: 0x52bac7,
        success: 0x58c493,
        warning: 0xedad44,
        danger: 0xed5950,
    },
    BuiltinSeed {
        id: "swimming-jade",
        name: "楚天舒 · 碧波",
        subtitle: "深江墨翠壳 · 碧潭夜青 · 漫江碧青",
        poem: "《水调歌头·游泳》《沁园春·长沙》",
        seal: "楚天",
        quote: "不管风吹浪打，胜似闲庭信步",
        surface: ThemeSurfaceStyle::Mist,
        indicator: ThemeIndicatorStyle::Glow,
        radius: 9,
        radius_lg: 14,
        backdrop_opacity: 34,
        pair_id: "huichang-jade",
        mode: ThemeModeKind::Dark,
        bg: 0x0f1817,
        sidebar: 0x132b27,
        muted: 0x1b3b36,
        popover: 0x16302c,
        border: 0x2a574f,
        fg: 0xe4f3ee,
        muted_fg: 0x87ada2,
        primary: 0x34cca8,
        primary_fg: 0x081411,
        accent: 0x34cca8,
        list_active: 0x13453b,
        list_active_unfocused: 0x192d29,
        list_hover: 0x172f2b,
        info: 0x4ac6db,
        success: 0x4fd193,
        warning: 0xe3a646,
        danger: 0xeb635a,
    },
    BuiltinSeed {
        id: "jinggang-torch",
        name: "井冈星火 · 丹青",
        subtitle: "丹漆夜岩壳 · 焦墨松烟 · 星火丹朱",
        poem: "《西江月·井冈山》",
        seal: "星火",
        quote: "早已森严壁垒，更加众志成城",
        surface: ThemeSurfaceStyle::Lacquer,
        indicator: ThemeIndicatorStyle::Seal,
        radius: 5,
        radius_lg: 9,
        backdrop_opacity: 32,
        pair_id: "snow-vermilion",
        mode: ThemeModeKind::Dark,
        bg: 0x151215,
        sidebar: 0x29171c,
        muted: 0x382027,
        popover: 0x2b1b20,
        border: 0x57323d,
        fg: 0xf2ebf0,
        muted_fg: 0xa895a4,
        primary: 0xf07543,
        primary_fg: 0x140b08,
        accent: 0xf07543,
        list_active: 0x4a211b,
        list_active_unfocused: 0x2b2025,
        list_hover: 0x291f24,
        info: 0x53bcd1,
        success: 0x52c796,
        warning: 0xeba844,
        danger: 0xf04f66,
    },
    BuiltinSeed {
        id: "kunlun-night",
        name: "昆仑夜雪 · 紫气",
        subtitle: "星夜深靛壳 · 昆仑玄紫 · 玉龙紫霭",
        poem: "《念奴娇·昆仑》",
        seal: "昆仑",
        quote: "横空出世，莽昆仑",
        surface: ThemeSurfaceStyle::Mist,
        indicator: ThemeIndicatorStyle::Glow,
        radius: 9,
        radius_lg: 14,
        backdrop_opacity: 34,
        pair_id: "plum-blossom",
        mode: ThemeModeKind::Dark,
        bg: 0x12131e,
        sidebar: 0x1b1d38,
        muted: 0x26294d,
        popover: 0x1f223d,
        border: 0x3e4375,
        fg: 0xe9ebfa,
        muted_fg: 0x959cc2,
        primary: 0xa389fa,
        primary_fg: 0x0c0d1a,
        accent: 0xa389fa,
        list_active: 0x302a61,
        list_active_unfocused: 0x20223a,
        list_hover: 0x1e213b,
        info: 0x55bdd9,
        success: 0x50c99c,
        warning: 0xe6a748,
        danger: 0xed5e68,
    },
    BuiltinSeed {
        id: "chishui-ink",
        name: "苍山铁马 · 金石",
        subtitle: "乌蒙玄铁壳 · 墨砚冷石 · 金沙霜青",
        poem: "《七律·长征》",
        seal: "长征",
        quote: "红军不怕远征难，万水千山只等闲",
        surface: ThemeSurfaceStyle::Engraved,
        indicator: ThemeIndicatorStyle::Underline,
        radius: 2,
        radius_lg: 4,
        backdrop_opacity: 30,
        pair_id: "loushan-mist",
        mode: ThemeModeKind::Dark,
        bg: 0x131619,
        sidebar: 0x1d252d,
        muted: 0x27323d,
        popover: 0x202932,
        border: 0x3e4f5e,
        fg: 0xeaf0f5,
        muted_fg: 0x96a4b0,
        primary: 0x6cb7e6,
        primary_fg: 0x0b1116,
        accent: 0x6cb7e6,
        list_active: 0x1d3b52,
        list_active_unfocused: 0x202830,
        list_hover: 0x1e2831,
        info: 0x54c0cf,
        success: 0x54c497,
        warning: 0xe0a246,
        danger: 0xe86159,
    },
];

/// 返回全部 12 套内置毛泽东诗词意象主题（6 浅 + 6 深）。
pub fn builtin_themes() -> Vec<ThemeSpec> {
    BUILTIN_SEEDS
        .iter()
        .map(|s| ThemeSpec {
            id: s.id.to_owned(),
            name: s.name.to_owned(),
            subtitle: s.subtitle.to_owned(),
            poem: s.poem.to_owned(),
            pair_id: Some(s.pair_id.to_owned()),
            mode: s.mode,
            source: ThemeSource::Builtin,
            overrides_builtin: false,
            bg: s.bg,
            sidebar: s.sidebar,
            muted: s.muted,
            popover: s.popover,
            border: s.border,
            fg: s.fg,
            muted_fg: s.muted_fg,
            primary: s.primary,
            primary_fg: s.primary_fg,
            accent: s.accent,
            list_active: s.list_active,
            list_active_unfocused: s.list_active_unfocused,
            list_hover: s.list_hover,
            info: s.info,
            success: s.success,
            warning: s.warning,
            danger: s.danger,
            syntax: None,
            graph: None,
            seal: s.seal.to_owned(),
            quote: s.quote.to_owned(),
            style: ThemeControlStyle {
                surface: s.surface,
                indicator: s.indicator,
                radius: s.radius,
                radius_lg: s.radius_lg,
                shadow: s.surface != ThemeSurfaceStyle::Engraved,
            }
            .normalized(),
            backdrop: ThemeBackdropSpec {
                builtin_art: Some(s.id.to_owned()),
                image_path: None,
                opacity: s.backdrop_opacity,
            },
        })
        .collect()
}

/// 外部 JSON 文件的顶层结构：既支持主题包，也支持单主题对象。
#[derive(Debug, Serialize, Deserialize)]
#[serde(untagged)]
enum ThemeFileDocument {
    Pack(ThemePackFile),
    Single(Box<ThemeFileEntry>),
}

/// 主题包 JSON 文件格式。
#[derive(Debug, Serialize, Deserialize)]
struct ThemePackFile {
    #[serde(default = "default_theme_schema")]
    schema_version: u32,
    themes: Vec<ThemeFileEntry>,
}

/// 单条主题 JSON 配置对象。
#[derive(Debug, Serialize, Deserialize)]
struct ThemeFileEntry {
    #[serde(default = "default_theme_schema")]
    schema_version: u32,
    id: String,
    name: String,
    #[serde(default)]
    subtitle: String,
    #[serde(default)]
    poem: String,
    #[serde(default)]
    pair_id: Option<String>,
    mode: ThemeModeKind,
    colors: ThemeFileColors,
    #[serde(default)]
    syntax: Option<ThemeFileSyntax>,
    #[serde(default)]
    graph: Option<Vec<String>>,
    #[serde(default)]
    seal: String,
    #[serde(default)]
    quote: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    style: Option<ThemeFileStyle>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    backdrop: Option<ThemeFileBackdrop>,
}

/// 可选控件风格 JSON 对象。
#[derive(Debug, Serialize, Deserialize)]
struct ThemeFileStyle {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    surface: Option<ThemeSurfaceStyle>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    indicator: Option<ThemeIndicatorStyle>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    radius: Option<u8>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    radius_lg: Option<u8>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    shadow: Option<bool>,
}

/// 可选艺术底图 JSON 对象。
#[derive(Debug, Serialize, Deserialize)]
struct ThemeFileBackdrop {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    builtin_art: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    image: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    opacity: Option<f64>,
}

/// 核心色板 JSON 对象：仅 `bg`、`fg`、`primary` 必填，其余 14 色自动推导。
#[derive(Debug, Serialize, Deserialize)]
struct ThemeFileColors {
    bg: String,
    fg: String,
    primary: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    sidebar: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    muted: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    popover: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    border: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    muted_fg: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    primary_fg: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    accent: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    list_active: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    list_active_unfocused: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    list_hover: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    info: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    success: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    warning: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    danger: Option<String>,
}

/// 可选词法高亮 6 色 JSON 对象。
#[derive(Debug, Serialize, Deserialize)]
struct ThemeFileSyntax {
    keyword: String,
    string: String,
    comment: String,
    number: String,
    kind: String,
    attr: String,
}

fn default_theme_schema() -> u32 {
    1
}

/// 解析 `#RRGGBB` 或 `RRGGBB` 为 24 位 RGB 数值。
fn parse_hex_color(raw: &str, field: &str) -> Result<u32, String> {
    let trimmed = raw.trim();
    let digits = trimmed.strip_prefix('#').unwrap_or(trimmed);
    if digits.len() == 6 && digits.bytes().all(|b| b.is_ascii_hexdigit()) {
        u32::from_str_radix(digits, 16).map_err(|_| format!("字段 `{field}` 色值无效：{trimmed}"))
    } else {
        Err(format!(
            "字段 `{field}` 须为 6 位十六进制色值（如 #2b6cb0）：{trimmed}"
        ))
    }
}

/// 将可选色值字段解析为 `u32`；缺失时使用派生默认值，存在但非法时返回明确错误。
fn parse_opt_color(raw: Option<&str>, field: &str, fallback: u32) -> Result<u32, String> {
    match raw {
        Some(s) if !s.trim().is_empty() => parse_hex_color(s, field),
        _ => Ok(fallback),
    }
}

/// 在 RGB 空间线性混合两个 `0xRRGGBB` 颜色。
fn mix_rgb(a: u32, b: u32, t: f32) -> u32 {
    let mix_c = |shift: u32| -> u32 {
        let ca = ((a >> shift) & 0xff) as f32;
        let cb = ((b >> shift) & 0xff) as f32;
        (ca + (cb - ca) * t).round().clamp(0.0, 255.0) as u32
    };
    (mix_c(16) << 16) | (mix_c(8) << 8) | mix_c(0)
}

/// 计算 sRGB 通道相对亮度（WCAG 2.1）。
pub(crate) fn relative_luminance(hex: u32) -> f32 {
    let lin = |shift: u32| -> f32 {
        let v = ((hex >> shift) & 0xff) as f32 / 255.0;
        if v <= 0.03928 {
            v / 12.92
        } else {
            ((v + 0.055) / 1.055).powf(2.4)
        }
    };
    0.2126 * lin(16) + 0.7152 * lin(8) + 0.0722 * lin(0)
}

/// 计算两色 WCAG 2.1 对比度。
pub(crate) fn contrast_ratio(a: u32, b: u32) -> f32 {
    let la = relative_luminance(a);
    let lb = relative_luminance(b);
    let (hi, lo) = if la >= lb { (la, lb) } else { (lb, la) };
    (hi + 0.05) / (lo + 0.05)
}

/// 为主按钮底色在浅白与深墨中择取 WCAG 对比度更高者。
fn pick_on_color(surface: u32) -> u32 {
    let light_fg = 0xfafbfc;
    let dark_fg = 0x101418;
    if contrast_ratio(surface, light_fg) >= contrast_ratio(surface, dark_fg) {
        light_fg
    } else {
        dark_fg
    }
}

/// 将 24 位 RGB 格式化为小写 `#rrggbb`。
fn fmt_hex(hex: u32) -> String {
    format!("#{:06x}", hex & 0xffffff)
}

/// 校验并解析外部主题 JSON 引用的相对背景图片路径，严禁越界、绝对路径、符号链接及非法格式。
fn resolve_backdrop_image(themes_dir: &Path, raw: &str) -> Result<PathBuf, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("backdrop.image 不可为空字符串".to_owned());
    }
    let rel = Path::new(trimmed);
    if rel.is_absolute() {
        return Err(format!(
            "backdrop.image 须为 themes 目录内的相对路径：{trimmed}"
        ));
    }
    let mut cur = themes_dir.to_path_buf();
    let mut has_normal = false;
    for comp in rel.components() {
        match comp {
            Component::Normal(seg) => {
                has_normal = true;
                cur.push(seg);
                let meta = cur
                    .symlink_metadata()
                    .map_err(|e| format!("backdrop.image 无法访问 `{trimmed}`：{e}"))?;
                if meta.file_type().is_symlink() {
                    return Err(format!("backdrop.image 禁止引用符号链接：{trimmed}"));
                }
            }
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(format!("backdrop.image 禁止使用越界路径：{trimmed}"));
            }
        }
    }
    if !has_normal {
        return Err(format!("backdrop.image 路径无效：{trimmed}"));
    }
    let ext_ok = cur.extension().and_then(|s| s.to_str()).is_some_and(|ext| {
        matches!(
            ext.to_ascii_lowercase().as_str(),
            "webp" | "png" | "jpg" | "jpeg"
        )
    });
    if !ext_ok {
        return Err(format!(
            "backdrop.image 仅支持 .webp/.png/.jpg/.jpeg 格式：{trimmed}"
        ));
    }
    let meta = cur
        .symlink_metadata()
        .map_err(|e| format!("backdrop.image 读取失败 `{trimmed}`：{e}"))?;
    if !meta.is_file() {
        return Err(format!("backdrop.image 须为普通文件：{trimmed}"));
    }
    if meta.len() == 0 {
        return Err(format!("backdrop.image 文件为空：{trimmed}"));
    }
    if meta.len() > MAX_THEME_IMAGE_BYTES {
        return Err(format!("backdrop.image 超过 8 MiB 大小限制：{trimmed}"));
    }
    let canon_dir = themes_dir
        .canonicalize()
        .map_err(|e| format!("无法规范化主题目录：{e}"))?;
    let canon_file = cur
        .canonicalize()
        .map_err(|e| format!("无法规范化背景图片路径 `{trimmed}`：{e}"))?;
    if !canon_file.starts_with(&canon_dir) {
        return Err(format!("backdrop.image 超出主题目录范围：{trimmed}"));
    }
    Ok(canon_file)
}

/// 校验并转换单条 JSON 主题定义，缺失的可选字段按明暗模式自动线性派生。
fn compile_entry(
    entry: ThemeFileEntry,
    source_path: &Path,
    themes_dir: &Path,
) -> Result<ThemeSpec, String> {
    if entry.schema_version != 1 {
        return Err(format!(
            "不支持的 schema_version={}（当前仅支持 1）",
            entry.schema_version
        ));
    }
    let id = entry.id.trim().to_ascii_lowercase();
    if !is_valid_theme_id(&id) {
        return Err(format!(
            "主题 id 无效（仅允许字母/数字/-/_，长度 1..=64）：{}",
            entry.id.trim()
        ));
    }
    let name = entry.name.trim().to_owned();
    if name.is_empty() {
        return Err(format!("主题 `{id}` 缺少非空 name 字段"));
    }
    let dark = entry.mode.is_dark();
    let bg = parse_hex_color(&entry.colors.bg, "colors.bg")?;
    let fg = parse_hex_color(&entry.colors.fg, "colors.fg")?;
    let primary = parse_hex_color(&entry.colors.primary, "colors.primary")?;

    let (
        d_sidebar,
        d_muted,
        d_popover,
        d_border,
        d_muted_fg,
        d_info,
        d_success,
        d_warning,
        d_danger,
    ) = if dark {
        (
            mix_rgb(bg, fg, 0.04),
            mix_rgb(bg, fg, 0.08),
            mix_rgb(bg, fg, 0.05),
            mix_rgb(bg, fg, 0.14),
            mix_rgb(bg, fg, 0.60),
            0x4db6c7,
            0x4eb891,
            0xd99b43,
            0xe06058,
        )
    } else {
        (
            mix_rgb(bg, fg, 0.04),
            mix_rgb(bg, fg, 0.08),
            0xffffff,
            mix_rgb(bg, fg, 0.13),
            mix_rgb(bg, fg, 0.66),
            0x1f7a8c,
            0x2a7f62,
            0xb86b14,
            0xb3342e,
        )
    };

    let sidebar = parse_opt_color(entry.colors.sidebar.as_deref(), "colors.sidebar", d_sidebar)?;
    let muted = parse_opt_color(entry.colors.muted.as_deref(), "colors.muted", d_muted)?;
    let popover = parse_opt_color(entry.colors.popover.as_deref(), "colors.popover", d_popover)?;
    let border = parse_opt_color(entry.colors.border.as_deref(), "colors.border", d_border)?;
    let muted_fg = parse_opt_color(
        entry.colors.muted_fg.as_deref(),
        "colors.muted_fg",
        d_muted_fg,
    )?;
    let primary_fg = parse_opt_color(
        entry.colors.primary_fg.as_deref(),
        "colors.primary_fg",
        pick_on_color(primary),
    )?;
    let accent = parse_opt_color(entry.colors.accent.as_deref(), "colors.accent", primary)?;
    let list_active = parse_opt_color(
        entry.colors.list_active.as_deref(),
        "colors.list_active",
        mix_rgb(bg, accent, if dark { 0.18 } else { 0.12 }),
    )?;
    let list_active_unfocused = parse_opt_color(
        entry.colors.list_active_unfocused.as_deref(),
        "colors.list_active_unfocused",
        mix_rgb(bg, fg, if dark { 0.09 } else { 0.07 }),
    )?;
    let list_hover = parse_opt_color(
        entry.colors.list_hover.as_deref(),
        "colors.list_hover",
        mix_rgb(bg, fg, if dark { 0.06 } else { 0.045 }),
    )?;
    let info = parse_opt_color(entry.colors.info.as_deref(), "colors.info", d_info)?;
    let success = parse_opt_color(entry.colors.success.as_deref(), "colors.success", d_success)?;
    let warning = parse_opt_color(entry.colors.warning.as_deref(), "colors.warning", d_warning)?;
    let danger = parse_opt_color(entry.colors.danger.as_deref(), "colors.danger", d_danger)?;

    let syntax = match entry.syntax {
        Some(syn) => Some(ThemeSyntaxColors {
            keyword: parse_hex_color(&syn.keyword, "syntax.keyword")?,
            string: parse_hex_color(&syn.string, "syntax.string")?,
            comment: parse_hex_color(&syn.comment, "syntax.comment")?,
            number: parse_hex_color(&syn.number, "syntax.number")?,
            kind: parse_hex_color(&syn.kind, "syntax.kind")?,
            attr: parse_hex_color(&syn.attr, "syntax.attr")?,
        }),
        None => None,
    };

    let graph = match entry.graph {
        Some(items) => {
            if items.len() != 8 {
                return Err(format!("主题 `{id}` 的 graph 数组须恰好包含 8 个色值"));
            }
            let mut arr = [0u32; 8];
            for (i, item) in items.iter().enumerate() {
                arr[i] = parse_hex_color(item, &format!("graph[{i}]"))?;
            }
            Some(arr)
        }
        None => None,
    };

    let pair_id = entry
        .pair_id
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| is_valid_theme_id(s));

    let raw_seal: String = entry
        .seal
        .trim()
        .chars()
        .filter(|c| !c.is_whitespace())
        .take(2)
        .collect();
    let seal = if raw_seal.is_empty() {
        name.chars()
            .filter(|c| !c.is_whitespace())
            .take(2)
            .collect()
    } else {
        raw_seal
    };
    let quote = entry.quote.trim().to_owned();

    let style = match entry.style {
        Some(st) => {
            let surface = st.surface.unwrap_or_default();
            let indicator = st.indicator.unwrap_or_default();
            ThemeControlStyle {
                surface,
                indicator,
                radius: st.radius.unwrap_or(6),
                radius_lg: st.radius_lg.unwrap_or(10),
                shadow: st.shadow.unwrap_or(surface != ThemeSurfaceStyle::Engraved),
            }
            .normalized()
        }
        None => ThemeControlStyle::default(),
    };

    let backdrop = match entry.backdrop {
        Some(bd) => {
            let builtin_art = bd
                .builtin_art
                .map(|s| s.trim().to_ascii_lowercase())
                .filter(|s| !s.is_empty());
            if let Some(ref art_key) = builtin_art
                && !is_valid_theme_id(art_key)
            {
                return Err(format!("backdrop.builtin_art 键无效：{art_key}"));
            }
            let image_path = match bd.image.as_deref() {
                Some(raw) if !raw.trim().is_empty() => {
                    Some(resolve_backdrop_image(themes_dir, raw)?)
                }
                _ => None,
            };
            let opacity = match bd.opacity {
                Some(v) => {
                    if !v.is_finite() || !(0.0..=0.60).contains(&v) {
                        return Err(format!("backdrop.opacity 须在 0.0..=0.6 范围内：{v}"));
                    }
                    (v * 100.0).round() as u8
                }
                None => ThemeBackdropSpec::default().opacity,
            };
            ThemeBackdropSpec {
                builtin_art,
                image_path,
                opacity,
            }
        }
        None => ThemeBackdropSpec::default(),
    };

    Ok(ThemeSpec {
        id,
        name,
        subtitle: entry.subtitle.trim().to_owned(),
        poem: entry.poem.trim().to_owned(),
        pair_id,
        mode: entry.mode,
        source: ThemeSource::UserFile(source_path.to_owned()),
        overrides_builtin: false,
        bg,
        sidebar,
        muted,
        popover,
        border,
        fg,
        muted_fg,
        primary,
        primary_fg,
        accent,
        list_active,
        list_active_unfocused,
        list_hover,
        info,
        success,
        warning,
        danger,
        syntax,
        graph,
        seal,
        quote,
        style,
        backdrop,
    })
}

/// 从指定目录加载 `*.json` 外部主题并与 12 套内置毛诗词主题合并。
/// 目录不存在时静默返回内置主题；单个损坏文件仅记录诊断，不影响其余合法主题。
pub fn load_theme_catalog_from_dir(dir: &Path) -> ThemeCatalog {
    let mut catalog = ThemeCatalog {
        themes: builtin_themes(),
        diagnostics: Vec::new(),
        themes_dir: Some(dir.to_owned()),
    };
    if !dir.exists() {
        return catalog;
    }
    let dir_meta = match dir.symlink_metadata() {
        Ok(m) => m,
        Err(e) => {
            catalog.diagnostics.push(ThemeLoadDiagnostic {
                file_name: dir
                    .file_name()
                    .map_or_else(|| "themes".into(), |s| s.to_string_lossy().into_owned()),
                path: dir.to_owned(),
                message: format!("无法读取主题目录：{e}"),
            });
            return catalog;
        }
    };
    if !dir_meta.is_dir() {
        catalog.diagnostics.push(ThemeLoadDiagnostic {
            file_name: dir
                .file_name()
                .map_or_else(|| "themes".into(), |s| s.to_string_lossy().into_owned()),
            path: dir.to_owned(),
            message: "主题路径不是普通目录（或为符号链接）".into(),
        });
        return catalog;
    }

    let entries = match fs::read_dir(dir) {
        Ok(it) => it,
        Err(e) => {
            catalog.diagnostics.push(ThemeLoadDiagnostic {
                file_name: "themes".into(),
                path: dir.to_owned(),
                message: format!("扫描主题目录失败：{e}"),
            });
            return catalog;
        }
    };

    let mut files: Vec<(String, PathBuf)> = Vec::new();
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with('.') {
            continue;
        }
        let path = entry.path();
        let is_json = path
            .extension()
            .and_then(|s| s.to_str())
            .is_some_and(|ext| ext.eq_ignore_ascii_case("json"));
        if !is_json {
            continue;
        }
        let Ok(meta) = path.symlink_metadata() else {
            continue;
        };
        if !meta.is_file() {
            continue;
        }
        if meta.len() > MAX_THEME_FILE_BYTES {
            catalog.diagnostics.push(ThemeLoadDiagnostic {
                file_name: name,
                path,
                message: "主题文件超过 256 KiB 上限，已跳过".into(),
            });
            continue;
        }
        files.push((name, path));
    }
    files.sort_by(|a, b| a.0.cmp(&b.0));

    for (file_name, path) in files {
        let bytes = match read_regular(&path, MAX_THEME_FILE_BYTES) {
            Ok(b) => b,
            Err(e) => {
                catalog.diagnostics.push(ThemeLoadDiagnostic {
                    file_name,
                    path,
                    message: format!("读取失败：{e}"),
                });
                continue;
            }
        };
        let doc: ThemeFileDocument = match serde_json::from_slice(&bytes) {
            Ok(d) => d,
            Err(e) => {
                catalog.diagnostics.push(ThemeLoadDiagnostic {
                    file_name,
                    path,
                    message: format!("JSON 格式错误（第 {} 行第 {} 列）", e.line(), e.column()),
                });
                continue;
            }
        };
        let items = match doc {
            ThemeFileDocument::Pack(pack) => {
                if pack.schema_version != 1 {
                    catalog.diagnostics.push(ThemeLoadDiagnostic {
                        file_name,
                        path,
                        message: format!(
                            "不支持的主题包 schema_version={}（仅支持 1）",
                            pack.schema_version
                        ),
                    });
                    continue;
                }
                pack.themes
            }
            ThemeFileDocument::Single(single) => vec![*single],
        };
        for (idx, item) in items.into_iter().enumerate() {
            let has_explicit_backdrop = item.backdrop.is_some();
            match compile_entry(item, &path, dir) {
                Ok(mut spec) => {
                    if let Some(pos) = catalog.themes.iter().position(|t| t.id == spec.id) {
                        let was_builtin = !catalog.themes[pos].source.is_user();
                        if was_builtin && !has_explicit_backdrop {
                            spec.backdrop.builtin_art =
                                catalog.themes[pos].backdrop.builtin_art.clone();
                        }
                        spec.overrides_builtin =
                            was_builtin || catalog.themes[pos].overrides_builtin;
                        catalog.themes[pos] = spec;
                    } else {
                        catalog.themes.push(spec);
                    }
                }
                Err(msg) => {
                    catalog.diagnostics.push(ThemeLoadDiagnostic {
                        file_name: file_name.clone(),
                        path: path.clone(),
                        message: format!("第 {} 项：{msg}", idx + 1),
                    });
                }
            }
        }
    }

    catalog
}

/// 将给定主题导出为易编辑的自定义单主题 JSON 文件，自动生成不冲突 ID 与文件名。
pub fn export_theme_to_dir(dir: &Path, spec: &ThemeSpec) -> io::Result<PathBuf> {
    if !dir.exists() {
        fs::create_dir_all(dir)?;
    }
    let base_id = spec
        .id
        .trim()
        .strip_suffix("-custom")
        .unwrap_or(spec.id.trim());
    let mut seq = 1usize;
    let (custom_id, path) = loop {
        let candidate_id = if seq == 1 {
            format!("{base_id}-custom")
        } else {
            format!("{base_id}-custom-{seq}")
        };
        let candidate_path = dir.join(format!("{candidate_id}.json"));
        if !candidate_path.exists() {
            break (candidate_id, candidate_path);
        }
        seq += 1;
        if seq > 999 {
            return Err(io::Error::other(
                "同名自定义主题模板过多，请先清理 themes 目录",
            ));
        }
    };
    let suffix = if seq == 1 {
        "自定义".to_owned()
    } else {
        format!("自定义 {seq}")
    };
    let entry = ThemeFileEntry {
        schema_version: 1,
        id: custom_id,
        name: format!("{} · {suffix}", spec.name),
        subtitle: spec.subtitle.clone(),
        poem: spec.poem.clone(),
        pair_id: spec.pair_id.clone(),
        mode: spec.mode,
        colors: ThemeFileColors {
            bg: fmt_hex(spec.bg),
            fg: fmt_hex(spec.fg),
            primary: fmt_hex(spec.primary),
            sidebar: Some(fmt_hex(spec.sidebar)),
            muted: Some(fmt_hex(spec.muted)),
            popover: Some(fmt_hex(spec.popover)),
            border: Some(fmt_hex(spec.border)),
            muted_fg: Some(fmt_hex(spec.muted_fg)),
            primary_fg: Some(fmt_hex(spec.primary_fg)),
            accent: Some(fmt_hex(spec.accent)),
            list_active: Some(fmt_hex(spec.list_active)),
            list_active_unfocused: Some(fmt_hex(spec.list_active_unfocused)),
            list_hover: Some(fmt_hex(spec.list_hover)),
            info: Some(fmt_hex(spec.info)),
            success: Some(fmt_hex(spec.success)),
            warning: Some(fmt_hex(spec.warning)),
            danger: Some(fmt_hex(spec.danger)),
        },
        syntax: spec.syntax.map(|s| ThemeFileSyntax {
            keyword: fmt_hex(s.keyword),
            string: fmt_hex(s.string),
            comment: fmt_hex(s.comment),
            number: fmt_hex(s.number),
            kind: fmt_hex(s.kind),
            attr: fmt_hex(s.attr),
        }),
        graph: spec.graph.map(|arr| arr.into_iter().map(fmt_hex).collect()),
        seal: spec.seal.clone(),
        quote: spec.quote.clone(),
        style: Some(ThemeFileStyle {
            surface: Some(spec.style.surface),
            indicator: Some(spec.style.indicator),
            radius: Some(spec.style.radius),
            radius_lg: Some(spec.style.radius_lg),
            shadow: Some(spec.style.shadow),
        }),
        backdrop: Some(ThemeFileBackdrop {
            builtin_art: spec.backdrop.builtin_art.clone(),
            image: None,
            opacity: Some(f64::from(spec.backdrop.opacity.min(60)) / 100.0),
        }),
    };
    write_json(&path, &entry, false)?;
    Ok(path)
}

#[derive(Default)]
struct PendingThemeChange {
    dirty: bool,
    first_event_at: Option<Instant>,
    last_event_at: Option<Instant>,
}

/// 绑定到全局 `themes/` 目录的轻量非递归热重载监听器（回调内零磁盘 I/O）。
pub struct ThemesDirWatcher {
    _watcher: RecommendedWatcher,
    pending: Arc<Mutex<PendingThemeChange>>,
}

impl ThemesDirWatcher {
    /// 启动对指定主题目录的非递归监听；目录不存在时会先尝试创建。
    pub fn start(dir: &Path) -> io::Result<Self> {
        if !dir.exists() {
            fs::create_dir_all(dir)?;
        }
        let pending = Arc::new(Mutex::new(PendingThemeChange::default()));
        let sink = Arc::clone(&pending);
        let mut watcher = RecommendedWatcher::new(
            move |res: notify::Result<Event>| {
                let Ok(event) = res else { return };
                let touches_theme_asset = event.paths.is_empty()
                    || event.paths.iter().any(|p| {
                        p.extension().and_then(|s| s.to_str()).is_some_and(|ext| {
                            matches!(
                                ext.to_ascii_lowercase().as_str(),
                                "json" | "webp" | "png" | "jpg" | "jpeg"
                            )
                        })
                    });
                if !touches_theme_asset {
                    return;
                }
                if let Ok(mut guard) = sink.lock() {
                    let now = Instant::now();
                    if guard.first_event_at.is_none() {
                        guard.first_event_at = Some(now);
                    }
                    guard.last_event_at = Some(now);
                    guard.dirty = true;
                }
            },
            Config::default(),
        )
        .map_err(io::Error::other)?;
        watcher
            .watch(dir, RecursiveMode::NonRecursive)
            .map_err(io::Error::other)?;
        Ok(Self {
            _watcher: watcher,
            pending,
        })
    }

    /// 若存在已满足防抖窗口的主题配置变更信号，则消费并返回 `true`。
    pub fn take_if_ready(&self, debounce: Duration) -> bool {
        let Ok(mut guard) = self.pending.lock() else {
            return false;
        };
        if !guard.dirty {
            return false;
        }
        let now = Instant::now();
        let last_ok = guard
            .last_event_at
            .is_some_and(|t| now.saturating_duration_since(t) >= debounce);
        let max_ok = guard
            .first_event_at
            .is_some_and(|t| now.saturating_duration_since(t) >= MAX_DEBOUNCE_WAIT);
        if !last_ok && !max_ok {
            return false;
        }
        guard.dirty = false;
        guard.first_event_at = None;
        guard.last_event_at = None;
        true
    }
}

#[cfg(test)]
mod tests {
    use super::{
        MAX_THEME_FILE_BYTES, MAX_THEME_IMAGE_BYTES, ThemeCatalog, ThemeIndicatorStyle,
        ThemeModeKind, ThemeSurfaceStyle, builtin_themes, contrast_ratio, export_theme_to_dir,
        is_valid_theme_id, load_theme_catalog_from_dir, normalize_theme_id,
    };
    use std::{collections::BTreeSet, fs, io};

    fn rgb_distance(a: u32, b: u32) -> f32 {
        let dr = (((a >> 16) & 0xff) as f32) - (((b >> 16) & 0xff) as f32);
        let dg = (((a >> 8) & 0xff) as f32) - (((b >> 8) & 0xff) as f32);
        let db = ((a & 0xff) as f32) - ((b & 0xff) as f32);
        (dr * dr + dg * dg + db * db).sqrt()
    }

    #[test]
    fn twelve_poetic_builtins_meet_wcag_and_pair_invariants() {
        let list = builtin_themes();
        assert_eq!(list.len(), 12);
        let light_count = list
            .iter()
            .filter(|t| t.mode == ThemeModeKind::Light)
            .count();
        let dark_count = list
            .iter()
            .filter(|t| t.mode == ThemeModeKind::Dark)
            .count();
        assert_eq!(light_count, 6);
        assert_eq!(dark_count, 6);

        let catalog = ThemeCatalog::builtin();
        let mut ids = BTreeSet::new();
        for t in &list {
            assert!(is_valid_theme_id(&t.id), "invalid id: {}", t.id);
            assert!(ids.insert(t.id.clone()), "duplicate id: {}", t.id);
            assert!(!t.poem.is_empty(), "missing poem for {}", t.id);
            assert!(!t.subtitle.is_empty(), "missing subtitle for {}", t.id);
            assert!(!t.seal.is_empty(), "missing seal for {}", t.id);
            assert!(!t.quote.is_empty(), "missing quote for {}", t.id);
            assert_eq!(t.backdrop.builtin_art.as_deref(), Some(t.id.as_str()));
            assert!(t.backdrop.opacity >= 24 && t.backdrop.opacity <= 40);
            assert_eq!(
                t.style.shadow,
                t.style.surface != ThemeSurfaceStyle::Engraved
            );
            assert!(
                contrast_ratio(t.fg, t.bg) >= 10.0,
                "preset {} fg/bg contrast too low: {:.2}",
                t.id,
                contrast_ratio(t.fg, t.bg)
            );
            assert!(
                contrast_ratio(t.muted_fg, t.bg) >= 4.5,
                "preset {} muted_fg/bg contrast too low: {:.2}",
                t.id,
                contrast_ratio(t.muted_fg, t.bg)
            );
            assert!(
                contrast_ratio(t.primary_fg, t.primary) >= 4.5,
                "preset {} primary contrast too low: {:.2}",
                t.id,
                contrast_ratio(t.primary_fg, t.primary)
            );
            if t.mode.is_dark() {
                assert_ne!(t.bg, 0x000000);
            }
            assert_ne!(t.list_active, t.list_active_unfocused);
            let pair = catalog.paired_opposite(&t.id);
            assert_ne!(pair, t.id);
            let pair_spec = catalog.find(pair);
            assert_ne!(
                pair_spec.mode, t.mode,
                "pair of {} ({}) must cross light/dark",
                t.id, pair
            );
        }

        for distinct_id in ["snow-vermilion", "changsha-autumn"] {
            let p = catalog.find(distinct_id);
            assert!(
                rgb_distance(p.primary, p.danger) >= 45.0,
                "{distinct_id} primary and danger too close: {:06x} vs {:06x}",
                p.primary,
                p.danger
            );
        }
    }

    #[test]
    fn normalize_theme_id_migrates_legacy_and_keeps_custom_slugs() {
        assert_eq!(normalize_theme_id("tokyo-night"), "youyan-dawn");
        assert_eq!(normalize_theme_id("default-light"), "snow-clear");
        assert_eq!(normalize_theme_id("My-West_Lake"), "my-west_lake");
        assert_eq!(normalize_theme_id("bad/theme name"), "snow-clear");
        assert_eq!(normalize_theme_id(""), "snow-clear");
    }

    #[test]
    fn loads_minimal_pack_override_and_isolates_invalid_files() -> io::Result<()> {
        let dir = tempfile::tempdir()?;
        let themes_dir = dir.path().join("themes");
        fs::create_dir_all(&themes_dir)?;

        // 1. 极简 3 色单主题 JSON（自动补全剩余 14 色）
        fs::write(
            themes_dir.join("01-west-lake.json"),
            r##"{
                "id": "west-lake-rain",
                "name": "西湖烟雨",
                "subtitle": "烟柳画桥 · 淡墨天青",
                "poem": "自定义诗意",
                "mode": "light",
                "colors": {
                    "bg": "#f4f7f6",
                    "fg": "#1a2422",
                    "primary": "#2f6e62"
                }
            }"##,
        )?;

        // 2. 主题包：包含 1 条覆写内置 + 1 条带 syntax/graph 的新深色主题 + 1 条坏色值
        fs::write(
            themes_dir.join("02-pack.json"),
            r##"{
                "schema_version": 1,
                "themes": [
                    {
                        "id": "snow-clear",
                        "name": "晴空覆写版",
                        "mode": "light",
                        "colors": {
                            "bg": "#f8fafb",
                            "fg": "#161e24",
                            "primary": "#1f5f9e"
                        }
                    },
                    {
                        "id": "amber-night",
                        "name": "星火夜色",
                        "mode": "dark",
                        "colors": {
                            "bg": "#15171a",
                            "fg": "#e6eaef",
                            "primary": "#d9923b"
                        },
                        "syntax": {
                            "keyword": "#b19cd9",
                            "string": "#5fb892",
                            "comment": "#74828f",
                            "number": "#d99b43",
                            "kind": "#c9b079",
                            "attr": "#5ba2dc"
                        },
                        "graph": ["#5b9bd5", "#55b08f", "#9b8ec4", "#d49a4c", "#4db0bd", "#d46a63", "#7c97c2", "#b89f6d"]
                    },
                    {
                        "id": "broken-color",
                        "name": "坏颜色",
                        "mode": "dark",
                        "colors": {
                            "bg": "not-hex",
                            "fg": "#e6eaef",
                            "primary": "#d9923b"
                        }
                    }
                ]
            }"##,
        )?;

        // 3. 损坏 JSON、隐藏文件、超大文件、符号链接
        fs::write(themes_dir.join("03-bad.json"), "{ invalid json")?;
        fs::write(
            themes_dir.join(".hidden.json"),
            r##"{"id":"hidden","name":"隐藏","mode":"light","colors":{"bg":"#ffffff","fg":"#000000","primary":"#2255aa"}}"##,
        )?;
        let oversized = vec![b' '; (MAX_THEME_FILE_BYTES + 1) as usize];
        fs::write(themes_dir.join("04-huge.json"), oversized)?;
        #[cfg(unix)]
        std::os::unix::fs::symlink(
            themes_dir.join("01-west-lake.json"),
            themes_dir.join("05-link.json"),
        )?;

        let catalog = load_theme_catalog_from_dir(&themes_dir);
        // 12 内置 + 2 新增自定义（west-lake-rain, amber-night）；snow-clear 为原位覆写。
        assert_eq!(catalog.themes.len(), 14);
        assert_eq!(catalog.custom_count(), 3);
        assert_eq!(catalog.themes[0].id, "snow-clear");
        assert_eq!(catalog.themes[0].name, "晴空覆写版");
        assert!(catalog.themes[0].overrides_builtin);
        assert!(catalog.themes[0].source.is_user());

        let lake = catalog.find("west-lake-rain");
        assert_eq!(lake.name, "西湖烟雨");
        assert!(contrast_ratio(lake.primary_fg, lake.primary) >= 4.5);
        assert_ne!(lake.list_active, lake.list_active_unfocused);

        let amber = catalog.find("amber-night");
        assert!(amber.syntax.is_some());
        assert!(amber.graph.is_some());

        // hidden 未加载；损坏项产出诊断（broken-color + 03-bad.json + 04-huge.json）。
        assert_ne!(catalog.find("hidden").id, "hidden");
        assert_eq!(catalog.diagnostics.len(), 3);

        // 导出模板后可再次无损加载且自动去重。
        let exported1 = export_theme_to_dir(&themes_dir, catalog.find("huichang-jade"))?;
        let exported2 = export_theme_to_dir(&themes_dir, catalog.find("huichang-jade"))?;
        assert_ne!(exported1, exported2);
        let reloaded = load_theme_catalog_from_dir(&themes_dir);
        assert_eq!(reloaded.themes.len(), 16);
        assert_eq!(reloaded.custom_count(), 5);
        assert_eq!(reloaded.diagnostics.len(), 3);
        let exported_spec = reloaded.find("huichang-jade-custom");
        assert_eq!(exported_spec.seal, "青山");
        assert_eq!(exported_spec.quote, "踏遍青山人未老，风景这边独好");
        assert_eq!(exported_spec.style.surface, ThemeSurfaceStyle::Mist);
        assert_eq!(
            exported_spec.style.indicator,
            ThemeIndicatorStyle::Underline
        );
        assert_eq!(exported_spec.style.radius, 9);
        assert_eq!(exported_spec.style.radius_lg, 14);
        assert_eq!(
            exported_spec.backdrop.builtin_art.as_deref(),
            Some("huichang-jade")
        );
        assert_eq!(exported_spec.backdrop.opacity, 30);
        // 覆写内置且未显式指定 backdrop 时保留原内置底图键。
        assert_eq!(
            reloaded.find("snow-clear").backdrop.builtin_art.as_deref(),
            Some("snow-clear")
        );
        Ok(())
    }

    #[test]
    fn validates_style_clamping_and_rejects_unsafe_backdrop_images() -> io::Result<()> {
        let dir = tempfile::tempdir()?;
        let themes_dir = dir.path().join("themes");
        fs::create_dir_all(themes_dir.join("art"))?;

        let valid_img = themes_dir.join("art/river.webp");
        fs::write(&valid_img, b"RIFF\x10\x00\x00\x00WEBPVP8 ")?;
        let bad_ext = themes_dir.join("art/note.txt");
        fs::write(&bad_ext, b"not an image")?;
        let outside = dir.path().join("outside.webp");
        fs::write(&outside, b"RIFF\x10\x00\x00\x00WEBPVP8 ")?;
        let too_big = themes_dir.join("art/huge.png");
        {
            let f = fs::File::create(&too_big)?;
            f.set_len(MAX_THEME_IMAGE_BYTES + 1)?;
        }
        #[cfg(unix)]
        let symlink_img = {
            let link = themes_dir.join("art/link.webp");
            std::os::unix::fs::symlink(&valid_img, &link)?;
            link
        };
        #[cfg(not(unix))]
        let _ = &valid_img;

        // 1. 合法相对路径 + 越界圆角自动钳制
        fs::write(
            themes_dir.join("01-ok.json"),
            r##"{
                "id": "custom-river",
                "name": "江月夜",
                "mode": "dark",
                "colors": { "bg": "#12161c", "fg": "#e8edf2", "primary": "#5a9bd5" },
                "style": { "surface": "engraved", "indicator": "underline", "radius": 1, "radius_lg": 99 },
                "backdrop": { "image": "art/river.webp", "opacity": 0.42 }
            }"##,
        )?;
        // 2. 路径穿越
        fs::write(
            themes_dir.join("02-traversal.json"),
            r##"{
                "id": "bad-traversal",
                "name": "穿越",
                "mode": "dark",
                "colors": { "bg": "#12161c", "fg": "#e8edf2", "primary": "#5a9bd5" },
                "backdrop": { "image": "../outside.webp", "opacity": 0.3 }
            }"##,
        )?;
        // 3. 绝对路径
        let abs_json = format!(
            r##"{{
                "id": "bad-abs",
                "name": "绝对",
                "mode": "dark",
                "colors": {{ "bg": "#12161c", "fg": "#e8edf2", "primary": "#5a9bd5" }},
                "backdrop": {{ "image": "{}", "opacity": 0.3 }}
            }}"##,
            outside.display()
        );
        fs::write(themes_dir.join("03-abs.json"), abs_json)?;
        // 4. 非法扩展名
        fs::write(
            themes_dir.join("04-ext.json"),
            r##"{
                "id": "bad-ext",
                "name": "扩展名",
                "mode": "dark",
                "colors": { "bg": "#12161c", "fg": "#e8edf2", "primary": "#5a9bd5" },
                "backdrop": { "image": "art/note.txt" }
            }"##,
        )?;
        // 5. 超出 8 MiB
        fs::write(
            themes_dir.join("05-big.json"),
            r##"{
                "id": "bad-big",
                "name": "超大",
                "mode": "dark",
                "colors": { "bg": "#12161c", "fg": "#e8edf2", "primary": "#5a9bd5" },
                "backdrop": { "image": "art/huge.png" }
            }"##,
        )?;
        // 6. 不透明度越界
        fs::write(
            themes_dir.join("06-opacity.json"),
            r##"{
                "id": "bad-opacity",
                "name": "透明越界",
                "mode": "dark",
                "colors": { "bg": "#12161c", "fg": "#e8edf2", "primary": "#5a9bd5" },
                "backdrop": { "opacity": 0.85 }
            }"##,
        )?;
        // 7. 符号链接拒绝
        #[cfg(unix)]
        {
            let _ = symlink_img;
            fs::write(
                themes_dir.join("07-symlink.json"),
                r##"{
                    "id": "bad-link",
                    "name": "软链",
                    "mode": "dark",
                    "colors": { "bg": "#12161c", "fg": "#e8edf2", "primary": "#5a9bd5" },
                    "backdrop": { "image": "art/link.webp" }
                }"##,
            )?;
        }

        let catalog = load_theme_catalog_from_dir(&themes_dir);
        assert_eq!(catalog.themes.len(), 13);
        let river = catalog.find("custom-river");
        assert_eq!(river.id, "custom-river");
        assert_eq!(river.seal, "江月");
        assert_eq!(river.style.surface, ThemeSurfaceStyle::Engraved);
        assert_eq!(river.style.indicator, ThemeIndicatorStyle::Underline);
        assert_eq!(river.style.radius, 2);
        assert_eq!(river.style.radius_lg, 16);
        assert!(!river.style.shadow);
        assert!(river.backdrop.image_path.is_some());
        assert_eq!(river.backdrop.opacity, 42);

        #[cfg(unix)]
        assert_eq!(catalog.diagnostics.len(), 6);
        #[cfg(not(unix))]
        assert_eq!(catalog.diagnostics.len(), 5);
        Ok(())
    }
}
