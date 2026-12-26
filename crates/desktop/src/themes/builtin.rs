//! 东方毛泽东诗词意象主题模型定义与 12 套内置预设数据。

use gitspace_workspace::normalize_theme_id;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

/// 单个主题配置文件允许的最大字节数（256 KiB），避免误放超大文件阻塞启动。
pub const MAX_THEME_FILE_BYTES: u64 = 256 * 1024;

/// 单个外部主题背景图片允许的最大字节数（8 MiB），避免误放超大图片阻塞解码。
pub const MAX_THEME_IMAGE_BYTES: u64 = 8 * 1024 * 1024;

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
        if normalize_theme_id(&lowered) == "youyan-dawn"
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
