//! 内置常见主题预设库（4 套浅色 + 8 套深色），采用实色高对比层次，无毛玻璃透明材质。

use gpui_kit::{
    App, Hsla, Window,
    component::{Theme, ThemeMode},
    rgb,
};
use std::sync::atomic::{AtomicUsize, Ordering};

static ACTIVE_PRESET_INDEX: AtomicUsize = AtomicUsize::new(0);

/// 单个内置主题预设的完整实色配色方案。
#[derive(Clone, Copy, Debug)]
pub struct ThemePreset {
    /// 持久化标识（如 `github-dark`）。
    pub id: &'static str,
    /// 显示名称。
    pub name: &'static str,
    /// 简短风格说明。
    pub subtitle: &'static str,
    /// 所属明暗模式（浅色 / 深色）。
    pub mode: ThemeMode,
    /// 主工作区画布背景色（`#RRGGBB`）。
    pub bg: u32,
    /// 侧栏与顶栏/导轨壳层底色。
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
    /// 链接与选中指示强调色。
    pub accent: u32,
    /// 列表/提交/表格选中行底色。
    pub list_active: u32,
    /// 列表/表格悬停行底色。
    pub list_hover: u32,
    /// 成功语义色。
    pub success: u32,
    /// 警告语义色。
    pub warning: u32,
    /// 错误/危险语义色。
    pub danger: u32,
    /// 信息提示语义色。
    pub info: u32,
}

/// 全部 12 套内置常见主题预设（浅色 4 套、深色 8 套）。
pub const PRESETS: &[ThemePreset] = &[
    ThemePreset {
        id: "default-light",
        name: "默认浅色",
        subtitle: "清爽中性白底",
        mode: ThemeMode::Light,
        bg: 0xffffff,
        sidebar: 0xf4f5f7,
        muted: 0xecedf0,
        popover: 0xffffff,
        border: 0xd8dce3,
        fg: 0x0f172a,
        muted_fg: 0x52525b,
        primary: 0x18181b,
        primary_fg: 0xffffff,
        accent: 0x2563eb,
        list_active: 0xe6f0ff,
        list_hover: 0xf1f5f9,
        success: 0x16a34a,
        warning: 0xd97706,
        danger: 0xdc2626,
        info: 0x0284c7,
    },
    ThemePreset {
        id: "github-light",
        name: "GitHub Light",
        subtitle: "经典开源浅色",
        mode: ThemeMode::Light,
        bg: 0xffffff,
        sidebar: 0xf6f8fa,
        muted: 0xeff2f5,
        popover: 0xffffff,
        border: 0xd0d7de,
        fg: 0x1f2328,
        muted_fg: 0x656d76,
        primary: 0x0969da,
        primary_fg: 0xffffff,
        accent: 0x0969da,
        list_active: 0xddf4ff,
        list_hover: 0xf3f4f6,
        success: 0x1a7f37,
        warning: 0x9a6700,
        danger: 0xcf222e,
        info: 0x0969da,
    },
    ThemePreset {
        id: "catppuccin-latte",
        name: "Catppuccin Latte",
        subtitle: "柔和奶油紫灰",
        mode: ThemeMode::Light,
        bg: 0xeff1f5,
        sidebar: 0xe6e9ef,
        muted: 0xdce0e8,
        popover: 0xf5f7fa,
        border: 0xccd0da,
        fg: 0x4c4f69,
        muted_fg: 0x6c6f85,
        primary: 0x8839ef,
        primary_fg: 0xffffff,
        accent: 0x1e66f5,
        list_active: 0xdce6fa,
        list_hover: 0xe4e8f0,
        success: 0x40a02b,
        warning: 0xdf8e1d,
        danger: 0xd20f39,
        info: 0x04a5e5,
    },
    ThemePreset {
        id: "solarized-light",
        name: "Solarized Light",
        subtitle: "暖黄纸感护眼",
        mode: ThemeMode::Light,
        bg: 0xfdf6e3,
        sidebar: 0xeee8d5,
        muted: 0xe6dfcb,
        popover: 0xfef9ec,
        border: 0xd5ccb4,
        fg: 0x073642,
        muted_fg: 0x586e75,
        primary: 0x268bd2,
        primary_fg: 0xfdf6e3,
        accent: 0x268bd2,
        list_active: 0xdcebf4,
        list_hover: 0xf2ebd8,
        success: 0x859900,
        warning: 0xb58900,
        danger: 0xdc322f,
        info: 0x2aa198,
    },
    ThemePreset {
        id: "default-dark",
        name: "默认深色",
        subtitle: "沉稳石墨暗底",
        mode: ThemeMode::Dark,
        bg: 0x111215,
        sidebar: 0x18191e,
        muted: 0x22242b,
        popover: 0x1b1d23,
        border: 0x2d3039,
        fg: 0xf4f4f6,
        muted_fg: 0x9ca3af,
        primary: 0x3b82f6,
        primary_fg: 0xffffff,
        accent: 0x60a5fa,
        list_active: 0x1e2d45,
        list_hover: 0x23262f,
        success: 0x22c55e,
        warning: 0xf59e0b,
        danger: 0xef4444,
        info: 0x38bdf8,
    },
    ThemePreset {
        id: "github-dark",
        name: "GitHub Dark",
        subtitle: "深蓝灰代码风",
        mode: ThemeMode::Dark,
        bg: 0x0d1117,
        sidebar: 0x161b22,
        muted: 0x21262d,
        popover: 0x161b22,
        border: 0x30363d,
        fg: 0xe6edf3,
        muted_fg: 0x8b949e,
        primary: 0x2f81f7,
        primary_fg: 0xffffff,
        accent: 0x58a6ff,
        list_active: 0x192b44,
        list_hover: 0x1f242c,
        success: 0x3fb950,
        warning: 0xd29922,
        danger: 0xf85149,
        info: 0x58a6ff,
    },
    ThemePreset {
        id: "one-dark",
        name: "One Dark Pro",
        subtitle: "经典编辑器暗色",
        mode: ThemeMode::Dark,
        bg: 0x282c34,
        sidebar: 0x21252b,
        muted: 0x2c313a,
        popover: 0x252931,
        border: 0x3b4048,
        fg: 0xd7dae0,
        muted_fg: 0x848b98,
        primary: 0x61afef,
        primary_fg: 0x1b1f24,
        accent: 0x61afef,
        list_active: 0x2c3e55,
        list_hover: 0x2f343f,
        success: 0x98c379,
        warning: 0xe5c07b,
        danger: 0xe06c75,
        info: 0x56b6c2,
    },
    ThemePreset {
        id: "tokyo-night",
        name: "Tokyo Night",
        subtitle: "夜幕霓虹蓝紫",
        mode: ThemeMode::Dark,
        bg: 0x1a1b26,
        sidebar: 0x16161e,
        muted: 0x24283b,
        popover: 0x1f2335,
        border: 0x2f3549,
        fg: 0xc0caf5,
        muted_fg: 0x7a82a6,
        primary: 0x7aa2f7,
        primary_fg: 0x16161e,
        accent: 0x7aa2f7,
        list_active: 0x253252,
        list_hover: 0x24283b,
        success: 0x9ece6a,
        warning: 0xe0af68,
        danger: 0xf7768e,
        info: 0x7dcfff,
    },
    ThemePreset {
        id: "dracula",
        name: "Dracula",
        subtitle: "紫粉高对比暗色",
        mode: ThemeMode::Dark,
        bg: 0x282a36,
        sidebar: 0x21222c,
        muted: 0x343746,
        popover: 0x2c2e3b,
        border: 0x44475a,
        fg: 0xf8f8f2,
        muted_fg: 0x9aa2c5,
        primary: 0xbd93f9,
        primary_fg: 0x1e1f29,
        accent: 0xbd93f9,
        list_active: 0x3c3457,
        list_hover: 0x333646,
        success: 0x50fa7b,
        warning: 0xffb86c,
        danger: 0xff5555,
        info: 0x8be9fd,
    },
    ThemePreset {
        id: "nord",
        name: "Nord",
        subtitle: "北欧冰蓝灰调",
        mode: ThemeMode::Dark,
        bg: 0x2e3440,
        sidebar: 0x272c36,
        muted: 0x3b4252,
        popover: 0x323846,
        border: 0x434c5e,
        fg: 0xeceff4,
        muted_fg: 0xa5b1c5,
        primary: 0x88c0d0,
        primary_fg: 0x1e222a,
        accent: 0x88c0d0,
        list_active: 0x364758,
        list_hover: 0x384050,
        success: 0xa3be8c,
        warning: 0xebcb8b,
        danger: 0xbf616a,
        info: 0x81a1c1,
    },
    ThemePreset {
        id: "catppuccin-mocha",
        name: "Catppuccin Mocha",
        subtitle: "温润薰衣草暗色",
        mode: ThemeMode::Dark,
        bg: 0x1e1e2e,
        sidebar: 0x181825,
        muted: 0x313244,
        popover: 0x242437,
        border: 0x45475a,
        fg: 0xcdd6f4,
        muted_fg: 0xa6adc8,
        primary: 0xcba6f7,
        primary_fg: 0x181825,
        accent: 0xcba6f7,
        list_active: 0x332c4c,
        list_hover: 0x2a2b3d,
        success: 0xa6e3a1,
        warning: 0xf9e2af,
        danger: 0xf38ba8,
        info: 0x89dceb,
    },
    ThemePreset {
        id: "gruvbox-dark",
        name: "Gruvbox Dark",
        subtitle: "复古暖棕琥珀",
        mode: ThemeMode::Dark,
        bg: 0x282828,
        sidebar: 0x1d2021,
        muted: 0x3c3836,
        popover: 0x2f2d2c,
        border: 0x504945,
        fg: 0xebdbb2,
        muted_fg: 0xa89984,
        primary: 0xd79921,
        primary_fg: 0x1d2021,
        accent: 0xfabd2f,
        list_active: 0x453b25,
        list_hover: 0x363230,
        success: 0xb8bb26,
        warning: 0xfe8019,
        danger: 0xfb4934,
        info: 0x83a598,
    },
];

/// 返回全部内置主题预设切片。
pub fn all_presets() -> &'static [ThemePreset] {
    PRESETS
}

/// 按 ID 查找主题预设，未知 ID 回退至默认浅色主题。
pub fn find_preset(id: &str) -> &'static ThemePreset {
    let trimmed = id.trim();
    PRESETS
        .iter()
        .find(|p| p.id == trimmed)
        .unwrap_or(&PRESETS[0])
}

/// 返回明暗快速切换对应的配对主题 ID（`⌘⇧L`）。
pub fn paired_opposite(id: &str) -> &'static str {
    let cur = find_preset(id);
    if cur.mode == ThemeMode::Dark {
        match cur.id {
            "github-dark" => "github-light",
            "catppuccin-mocha" => "catppuccin-latte",
            "gruvbox-dark" => "solarized-light",
            _ => "default-light",
        }
    } else {
        match cur.id {
            "github-light" => "github-dark",
            "catppuccin-latte" => "catppuccin-mocha",
            "solarized-light" => "gruvbox-dark",
            _ => "default-dark",
        }
    }
}

/// 返回当前生效的主题预设引用（O(1) 内存读取）。
pub fn active_preset() -> &'static ThemePreset {
    let idx = ACTIVE_PRESET_INDEX.load(Ordering::Relaxed);
    PRESETS.get(idx).unwrap_or(&PRESETS[0])
}

/// 返回当前生效的主题预设 ID。
pub fn active_preset_id() -> &'static str {
    active_preset().id
}

/// 按比例线性混合两个 `#RRGGBB` 颜色（`t = 0.0` 返回 `a`，`t = 1.0` 返回 `b`）。
fn mix_rgb(a: u32, b: u32, t: f32) -> u32 {
    let mix_c = |shift: u32| -> u32 {
        let ca = ((a >> shift) & 0xff) as f32;
        let cb = ((b >> shift) & 0xff) as f32;
        (ca + (cb - ca) * t).round().clamp(0.0, 255.0) as u32
    };
    (mix_c(16) << 16) | (mix_c(8) << 8) | mix_c(0)
}

/// 将指定内置主题预设与字体/清晰度设置完整应用到全局 `Theme`（无毛玻璃透明材质）。
#[allow(clippy::too_many_arguments)]
pub fn apply_theme_preset(
    preset_id: &str,
    text_clarity: &str,
    ui_font_family: &str,
    ui_font_size: u16,
    code_font_family: &str,
    code_font_size: u16,
    window: Option<&mut Window>,
    cx: &mut App,
) {
    let idx = PRESETS
        .iter()
        .position(|p| p.id == preset_id.trim())
        .unwrap_or(0);
    let preset = &PRESETS[idx];
    ACTIVE_PRESET_INDEX.store(idx, Ordering::Relaxed);

    // 必须先按 mode 切换基础与语法高亮主题，再通过 Theme::update 覆盖实色令牌。
    Theme::change(preset.mode, window, cx);

    let ui_font = if ui_font_family.trim().is_empty() {
        #[cfg(target_os = "macos")]
        {
            "PingFang SC".to_owned()
        }
        #[cfg(not(target_os = "macos"))]
        {
            ".SystemUIFont".to_owned()
        }
    } else {
        ui_font_family.trim().to_owned()
    };
    let code_font = if code_font_family.trim().is_empty() {
        "Menlo".to_owned()
    } else {
        code_font_family.trim().to_owned()
    };
    let dark = preset.mode.is_dark();
    let (muted_fg_hex, border_hex) = match text_clarity.trim() {
        "standard" => (preset.muted_fg, preset.border),
        "high" => (
            mix_rgb(preset.muted_fg, preset.fg, 0.26),
            mix_rgb(preset.border, preset.fg, 0.20),
        ),
        _ => (
            mix_rgb(preset.muted_fg, preset.fg, 0.12),
            mix_rgb(preset.border, preset.fg, 0.08),
        ),
    };

    let bg: Hsla = rgb(preset.bg).into();
    let sidebar: Hsla = rgb(preset.sidebar).into();
    let muted: Hsla = rgb(preset.muted).into();
    let popover: Hsla = rgb(preset.popover).into();
    let border: Hsla = rgb(border_hex).into();
    let fg: Hsla = rgb(preset.fg).into();
    let muted_fg: Hsla = rgb(muted_fg_hex).into();
    let primary: Hsla = rgb(preset.primary).into();
    let primary_fg: Hsla = rgb(preset.primary_fg).into();
    let primary_hover: Hsla = rgb(mix_rgb(
        preset.primary,
        preset.fg,
        if dark { 0.12 } else { 0.08 },
    ))
    .into();
    let primary_active: Hsla = rgb(mix_rgb(preset.primary, preset.bg, 0.12)).into();
    let secondary: Hsla = muted;
    let secondary_hover: Hsla = rgb(mix_rgb(preset.muted, preset.fg, 0.08)).into();
    let secondary_active: Hsla = rgb(mix_rgb(preset.muted, preset.fg, 0.14)).into();
    let accent: Hsla = rgb(preset.accent).into();
    let accent_hover: Hsla = rgb(mix_rgb(preset.accent, preset.fg, 0.14)).into();
    let list_active: Hsla = rgb(preset.list_active).into();
    let list_hover: Hsla = rgb(preset.list_hover).into();
    let list_even: Hsla = rgb(mix_rgb(preset.bg, preset.sidebar, 0.35)).into();
    let success: Hsla = rgb(preset.success).into();
    let warning: Hsla = rgb(preset.warning).into();
    let danger: Hsla = rgb(preset.danger).into();
    let info: Hsla = rgb(preset.info).into();
    let sidebar_accent: Hsla = rgb(mix_rgb(
        preset.sidebar,
        preset.accent,
        if dark { 0.18 } else { 0.12 },
    ))
    .into();
    let selection: Hsla = accent.opacity(if dark { 0.30 } else { 0.22 });
    let scrollbar_thumb: Hsla = muted_fg.opacity(if dark { 0.42 } else { 0.36 });
    let scrollbar_thumb_hover: Hsla = muted_fg.opacity(if dark { 0.68 } else { 0.62 });

    Theme::update(cx, |theme| {
        theme.font_family = ui_font.into();
        theme.font_size = gpui_kit::px(ui_font_size as f32);
        theme.mono_font_family = code_font.into();
        theme.mono_font_size = gpui_kit::px(code_font_size as f32);

        theme.background = bg;
        theme.foreground = fg;
        theme.sidebar = sidebar;
        theme.sidebar_foreground = fg;
        theme.sidebar_accent = sidebar_accent;
        theme.sidebar_accent_foreground = fg;
        theme.sidebar_border = border;
        theme.sidebar_primary = primary;
        theme.sidebar_primary_foreground = primary_fg;

        theme.muted = muted;
        theme.muted_foreground = muted_fg;
        theme.border = border;
        theme.input = border;
        theme.popover = popover;
        theme.popover_foreground = fg;
        theme.accent = list_hover;
        theme.accent_foreground = fg;

        theme.primary = primary;
        theme.primary_foreground = primary_fg;
        theme.primary_hover = primary_hover;
        theme.primary_active = primary_active;
        theme.button_primary = primary;
        theme.button_primary_foreground = primary_fg;
        theme.button_primary_hover = primary_hover;
        theme.button_primary_active = primary_active;

        theme.secondary = secondary;
        theme.secondary_foreground = fg;
        theme.secondary_hover = secondary_hover;
        theme.secondary_active = secondary_active;

        theme.colors.list = bg;
        theme.list_hover = list_hover;
        theme.list_active = list_active;
        theme.list_active_border = accent;
        theme.list_even = list_even;
        theme.list_head = sidebar;

        theme.table = bg;
        theme.table_hover = list_hover;
        theme.table_active = list_active;
        theme.table_active_border = accent;
        theme.table_even = list_even;
        theme.table_head = sidebar;
        theme.table_row_border = border.opacity(0.75);

        theme.tab_active = bg;
        theme.tab_active_foreground = fg;
        theme.tab_bar = sidebar;
        theme.tab_bar_segmented = muted;

        theme.title_bar = sidebar;
        theme.title_bar_border = border;
        theme.status_bar = sidebar;
        theme.status_bar_border = border;

        theme.ring = accent;
        theme.link = accent;
        theme.link_hover = accent_hover;
        theme.link_active = accent;

        theme.success = success;
        theme.warning = warning;
        theme.danger = danger;
        theme.info = info;

        theme.selection = selection;
        theme.caret = fg;
        theme.scrollbar_thumb = scrollbar_thumb;
        theme.scrollbar_thumb_hover = scrollbar_thumb_hover;
        theme.group_box = sidebar;
        theme.accordion = bg;
        theme.switch = border;
        theme.progress_bar = primary;
        theme.slider_bar = primary;
        theme.skeleton = muted;
    });
}
