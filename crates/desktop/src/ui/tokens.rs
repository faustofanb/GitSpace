//! 东方毛泽东诗词意象语义主题系统（内置 12 套：6 浅 + 6 深 + `themes/*.json` 动态配置）、
//! 表面辅助与相对字号阶梯。
//!
//! 设计原则：「九分金石水墨作骨，一分诗词丹青点睛（Quiet Chrome, Loud Signal）」。
//! 全部内置主题数据与动态加载/校验/导出逻辑统一收敛于 `crate::themes`。

use super::prefs::UiPrefs;
pub use crate::themes::builtin::{
    ThemeCatalog, ThemeControlStyle, ThemeIndicatorStyle, ThemeLoadDiagnostic, ThemeModeKind,
    ThemeSpec as ThemePreset, ThemeSurfaceStyle,
};
use gitspace_workspace::LocalRegistry;
use gpui_kit::{
    App, Background, BoxShadow, FontFeatures, Hsla, Pixels, Rgba, Window,
    base::motion::Spring,
    component::{ActiveTheme, Theme, ThemeMode},
    linear_color_stop, linear_gradient, px, rgb,
};
use std::{path::PathBuf, time::Duration};

/// 将工作区层主题明暗枚举映射至 `gpui-component` 的 `ThemeMode`。
pub fn preset_mode(preset: &ThemePreset) -> ThemeMode {
    match preset.mode {
        ThemeModeKind::Dark => ThemeMode::Dark,
        ThemeModeKind::Light => ThemeMode::Light,
    }
}

/// 基于当前主题基准字号（`cx.theme().font_size`，默认 `13px`）派生的相对字号阶梯。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TypeScale {
    /// `9–10px`：微徽标、紧凑角标。
    pub micro: Pixels,
    /// `10–11px`：次级元信息、时间戳、状态栏、键帽说明。
    pub caption: Pixels,
    /// `11–12px`：紧凑列表副文本、分段控件、行内标签。
    pub compact: Pixels,
    /// 基准正文（默认 `13px`）。
    pub body: Pixels,
    /// 卡片/面板标题（`base + 1.5px`）。
    pub title: Pixels,
    /// 页面区段标题（`base + 3.5px`）。
    pub heading: Pixels,
    /// 空状态/大号数字指标（`base + 8px`）。
    pub display: Pixels,
}

/// 纯函数：按基准字号（px）计算 7 级相对字号阶梯。
pub fn type_scale_for_base(base: f32) -> TypeScale {
    TypeScale {
        micro: px((base - 3.0).clamp(9.0, 13.0)),
        caption: px((base - 2.0).clamp(10.0, 14.0)),
        compact: px((base - 1.0).clamp(10.5, 15.0)),
        body: px(base),
        title: px(base + 1.5),
        heading: px(base + 3.5),
        display: px(base + 8.0),
    }
}

/// 按当前主题基准字号计算 7 级相对字号阶梯，确保用户调整字号后全界面等比缩放。
pub fn type_scale(cx: &App) -> TypeScale {
    type_scale_for_base(cx.theme().font_size.as_f32())
}

/// 徽章与状态指示共用的语义色调。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tone {
    /// 中性辅助信息。
    Neutral,
    /// 当前选中或进行中。
    Primary,
    /// 已通过、已就绪或在线。
    Success,
    /// 待核对、受保护或草稿。
    Warning,
    /// 错误、冲突或待审批。
    Danger,
}

impl Tone {
    /// 返回该色调在当前主题下的语义前景色。
    pub fn color(self, cx: &App) -> Hsla {
        let t = cx.theme();
        match self {
            Tone::Neutral => t.muted_foreground,
            Tone::Primary => t.link,
            Tone::Success => t.success,
            Tone::Warning => t.warning,
            Tone::Danger => t.danger,
        }
    }
}

/// 在 RGB 空间线性混合两个颜色（`t` 自动钳制至 `0.0..=1.0`），用于生成跨主题和谐的微渐变与着色层。
pub fn mix_hsla(a: Hsla, b: Hsla, t: f32) -> Hsla {
    let k = t.clamp(0.0, 1.0);
    let ca = a.to_rgb();
    let cb = b.to_rgb();
    Rgba {
        r: ca.r + (cb.r - ca.r) * k,
        g: ca.g + (cb.g - ca.g) * k,
        b: ca.b + (cb.b - ca.b) * k,
        a: ca.a + (cb.a - ca.a) * k,
    }
    .into()
}

/// 返回 OpenType 等宽数字特性（`tnum`），防止计数、端口、耗时、时间戳跳动引起列宽抖动。
pub fn tabular_figures() -> FontFeatures {
    FontFeatures(std::sync::Arc::new(vec![("tnum".to_owned(), 1)]))
}

/// 为动态列表、页签与动画通道生成基于业务唯一键的稳定 64 位 ID（替代数组下标）。
pub fn stable_key(key: &str) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    key.hash(&mut hasher);
    hasher.finish()
}

/// 返回窗口壳层最底层纯实色基准底色（防止不透明窗口根部透出系统黑边）。
pub fn chrome_base_bg(cx: &App) -> Hsla {
    cx.theme().sidebar
}

/// 返回当前生效主题的控件风格参数（表面材质、激活指示器、圆角与阴影开关）。
pub fn active_style(cx: &App) -> ThemeControlStyle {
    active_preset(cx).style.normalized()
}

/// 返回当前生效主题在当前底图浓度档位下的实际底图不透明度（`0.0..=0.85`）。
pub fn effective_backdrop_opacity(cx: &App) -> f32 {
    let scale = super::prefs::backdrop_intensity(cx);
    (active_preset(cx).backdrop.opacity_f32() * scale).clamp(0.0, 0.85)
}

/// 当前主题是否实际激活了可见的艺术底图（含底图来源且浓度大于 0）。
pub fn backdrop_active(cx: &App) -> bool {
    active_preset(cx).backdrop.has_art() && effective_backdrop_opacity(cx) > 0.005
}

/// 当前是否开启东方诗词方印、题句、装裱光丝与金石微角饰。
pub fn ornaments_enabled(cx: &App) -> bool {
    super::prefs::show_theme_ornaments(cx)
}

/// 返回窗口壳层（顶栏、左导轨、底部状态栏）背景色；开启艺术底图时适度半透以贯通画卷。
pub fn chrome_bg(cx: &App) -> Hsla {
    let t = cx.theme();
    if backdrop_active(cx) {
        t.sidebar.opacity(if t.is_dark() { 0.80 } else { 0.82 })
    } else {
        t.sidebar
    }
}

/// 返回按 4 种表面材质渲染的窗口壳层大气渐变背景（`opaque = true` 用于根壳层防黑边，`false` 用于顶栏/状态栏透出底图）。
pub fn chrome_shell_bg(cx: &App, opaque: bool) -> Background {
    let t = cx.theme();
    let dark = t.is_dark();
    let base = if opaque {
        chrome_base_bg(cx)
    } else {
        chrome_bg(cx)
    };
    let alpha_if_bar = |c: Hsla| -> Hsla {
        if !opaque && backdrop_active(cx) {
            c.opacity(if dark { 0.78 } else { 0.80 })
        } else {
            c
        }
    };
    match active_style(cx).surface {
        ThemeSurfaceStyle::Lacquer => {
            let start = alpha_if_bar(mix_hsla(base, t.primary, if dark { 0.22 } else { 0.11 }));
            let end = alpha_if_bar(mix_hsla(base, t.sidebar, if dark { 0.25 } else { 0.15 }));
            linear_gradient(
                135.,
                linear_color_stop(start, 0.0),
                linear_color_stop(end, 1.0),
            )
        }
        ThemeSurfaceStyle::Mist => {
            let start = alpha_if_bar(mix_hsla(base, t.info, if dark { 0.16 } else { 0.09 }));
            let end = alpha_if_bar(mix_hsla(base, t.primary, if dark { 0.14 } else { 0.08 }));
            linear_gradient(
                135.,
                linear_color_stop(start, 0.0),
                linear_color_stop(end, 1.0),
            )
        }
        ThemeSurfaceStyle::Engraved => {
            let start = alpha_if_bar(mix_hsla(base, t.foreground, if dark { 0.04 } else { 0.03 }));
            let end = alpha_if_bar(mix_hsla(base, t.background, if dark { 0.20 } else { 0.16 }));
            linear_gradient(
                180.,
                linear_color_stop(start, 0.0),
                linear_color_stop(end, 1.0),
            )
        }
        ThemeSurfaceStyle::Paper => {
            let start = alpha_if_bar(mix_hsla(base, t.primary, if dark { 0.09 } else { 0.045 }));
            let end = alpha_if_bar(base);
            linear_gradient(
                160.,
                linear_color_stop(start, 0.0),
                linear_color_stop(end, 1.0),
            )
        }
    }
}

/// 返回卡片头部按 4 种表面材质渲染的装裱底带（配合 `settings::card` 呈现鲜明质感差异）。
pub fn card_header_bg(cx: &App) -> Background {
    let t = cx.theme();
    let dark = t.is_dark();
    let base = card_bg(cx);
    match active_style(cx).surface {
        ThemeSurfaceStyle::Lacquer => {
            let start = mix_hsla(base, t.primary, if dark { 0.18 } else { 0.085 });
            let end = mix_hsla(base, t.primary, if dark { 0.05 } else { 0.02 });
            linear_gradient(
                90.,
                linear_color_stop(start, 0.0),
                linear_color_stop(end, 1.0),
            )
        }
        ThemeSurfaceStyle::Engraved => {
            mix_hsla(base, t.sidebar, if dark { 0.55 } else { 0.45 }).into()
        }
        ThemeSurfaceStyle::Mist => {
            let start = mix_hsla(base, t.primary, if dark { 0.12 } else { 0.065 });
            let end = base.opacity(if backdrop_active(cx) { 0.62 } else { 0.90 });
            linear_gradient(
                90.,
                linear_color_stop(start, 0.0),
                linear_color_stop(end, 1.0),
            )
        }
        ThemeSurfaceStyle::Paper => {
            let start = mix_hsla(base, t.primary, if dark { 0.08 } else { 0.035 });
            let end = base;
            linear_gradient(
                90.,
                linear_color_stop(start, 0.0),
                linear_color_stop(end, 1.0),
            )
        }
    }
}

/// 返回中部主画布面板背景色；开启底图时保持高不透明宣纸/墨玉遮罩以确保阅读舒适度。
pub fn panel_bg(cx: &App) -> Hsla {
    let t = cx.theme();
    if backdrop_active(cx) {
        t.background.opacity(if t.is_dark() { 0.90 } else { 0.92 })
    } else {
        t.background
    }
}

/// 返回主面板内部拆分栏位背景色；高可读遮罩保障代码 Diff、终端与表格绝对清晰。
pub fn pane_bg(cx: &App) -> Hsla {
    let t = cx.theme();
    if backdrop_active(cx) {
        t.background.opacity(if t.is_dark() { 0.93 } else { 0.95 })
    } else {
        t.background
    }
}

/// 返回卡片、活动标签与分段控件选中态实色背景色。
pub fn elevated_bg(cx: &App) -> Hsla {
    cx.theme().tab_active
}

/// 返回视图内次级侧栏（设置左栏、引用树等）实色背景色。
pub fn sidebar_inner_bg(cx: &App) -> Hsla {
    cx.theme().sidebar
}

/// 返回浮层面板（状态胶囊、悬浮命令中心、通知中心）使用的实色表面底色。
pub fn surface_bg(cx: &App) -> Hsla {
    cx.theme().popover
}

/// 返回主题自适应的卡片表面纯色基底（按 4 种表面材质拉开明暗与色相浸润层次）。
pub fn card_bg(cx: &App) -> Hsla {
    let t = cx.theme();
    let dark = t.is_dark();
    let style = active_style(cx);
    let base = match style.surface {
        ThemeSurfaceStyle::Paper => {
            if dark {
                mix_hsla(t.popover, t.foreground, 0.03)
            } else {
                t.popover
            }
        }
        ThemeSurfaceStyle::Engraved => {
            if dark {
                mix_hsla(t.background, t.popover, 0.72)
            } else {
                mix_hsla(t.popover, t.sidebar, 0.30)
            }
        }
        ThemeSurfaceStyle::Lacquer => {
            if dark {
                mix_hsla(t.popover, t.primary, 0.055)
            } else {
                mix_hsla(t.popover, t.primary, 0.028)
            }
        }
        ThemeSurfaceStyle::Mist => {
            if dark {
                mix_hsla(t.popover, t.foreground, 0.045)
            } else {
                mix_hsla(t.popover, t.background, 0.16)
            }
        }
    };
    if backdrop_active(cx) {
        let alpha = match style.surface {
            ThemeSurfaceStyle::Mist => {
                if dark {
                    0.80
                } else {
                    0.84
                }
            }
            ThemeSurfaceStyle::Paper => {
                if dark {
                    0.90
                } else {
                    0.92
                }
            }
            ThemeSurfaceStyle::Lacquer => 0.93,
            ThemeSurfaceStyle::Engraved => 0.95,
        };
        base.opacity(alpha)
    } else {
        base
    }
}

/// 返回按 4 种表面材质生成的卡片背景（`Lacquer` 微渐变釉面、`Mist` 柔和上光、`Paper`/`Engraved` 纯色表面）。
pub fn card_surface_bg(cx: &App) -> Background {
    let t = cx.theme();
    let dark = t.is_dark();
    let base = card_bg(cx);
    match active_style(cx).surface {
        ThemeSurfaceStyle::Lacquer => {
            let top = mix_hsla(base, t.primary, if dark { 0.14 } else { 0.065 });
            let bottom = mix_hsla(base, t.sidebar, if dark { 0.22 } else { 0.12 });
            linear_gradient(
                180.,
                linear_color_stop(top, 0.0),
                linear_color_stop(bottom, 1.0),
            )
        }
        ThemeSurfaceStyle::Mist => {
            let hi = if dark {
                mix_hsla(base, t.foreground, 0.055)
            } else {
                mix_hsla(base, t.popover, 0.50)
            };
            let lo = base.opacity(if backdrop_active(cx) { 0.78 } else { 0.94 });
            linear_gradient(180., linear_color_stop(hi, 0.0), linear_color_stop(lo, 1.0))
        }
        ThemeSurfaceStyle::Paper | ThemeSurfaceStyle::Engraved => base.into(),
    }
}

/// 返回主题自适应的活动标签与导轨选中态底色，按表面材质呈现清晰抬升层次。
pub fn elevated_tab_bg(cx: &App) -> Hsla {
    let t = cx.theme();
    let dark = t.is_dark();
    match active_style(cx).surface {
        ThemeSurfaceStyle::Lacquer => mix_hsla(
            if dark {
                mix_hsla(t.title_bar, t.foreground, 0.08)
            } else {
                t.popover
            },
            t.primary,
            if dark { 0.12 } else { 0.06 },
        ),
        ThemeSurfaceStyle::Engraved => {
            if dark {
                mix_hsla(t.background, t.foreground, 0.08)
            } else {
                mix_hsla(t.background, t.popover, 0.82)
            }
        }
        ThemeSurfaceStyle::Mist => {
            if dark {
                mix_hsla(t.popover, t.primary, 0.08).opacity(0.92)
            } else {
                t.popover.opacity(0.92)
            }
        }
        ThemeSurfaceStyle::Paper => {
            if dark {
                mix_hsla(t.title_bar, t.foreground, 0.075)
            } else {
                t.popover
            }
        }
    }
}

/// 返回卡片默认的多层克制物理阴影（含顶部内高光与柔和环境抬升）。
pub fn card_shadow(cx: &App) -> Vec<BoxShadow> {
    let dark = cx.theme().is_dark();
    let ink = drop_shadow_ink(cx);
    let hi = surface_inset_highlight(cx, false);
    if dark {
        vec![
            BoxShadow::new(px(0.), px(1.), hi).inset(),
            BoxShadow::new(px(0.), px(4.), ink.opacity(0.32))
                .blur_radius(px(14.))
                .spread_radius(px(-2.)),
        ]
    } else {
        vec![
            BoxShadow::new(px(0.), px(1.), hi).inset(),
            BoxShadow::new(px(0.), px(1.), ink.opacity(0.045)).blur_radius(px(2.)),
            BoxShadow::new(px(0.), px(4.), ink.opacity(0.045))
                .blur_radius(px(14.))
                .spread_radius(px(-2.)),
        ]
    }
}

/// 返回卡片悬停态的增强浮起阴影（柔和主题色微晕 + 抬升投影）。
pub fn card_hover_shadow(accent: Hsla, cx: &App) -> Vec<BoxShadow> {
    let dark = cx.theme().is_dark();
    let ink = drop_shadow_ink(cx);
    let hi = surface_inset_highlight(cx, true);
    if dark {
        vec![
            BoxShadow::new(px(0.), px(1.), hi).inset(),
            BoxShadow::new(px(0.), px(6.), ink.opacity(0.38))
                .blur_radius(px(18.))
                .spread_radius(px(-3.)),
            BoxShadow::new(px(0.), px(0.), accent.opacity(0.20)).blur_radius(px(10.)),
        ]
    } else {
        vec![
            BoxShadow::new(px(0.), px(1.), hi).inset(),
            BoxShadow::new(px(0.), px(2.), ink.opacity(0.05)).blur_radius(px(4.)),
            BoxShadow::new(px(0.), px(8.), ink.opacity(0.07))
                .blur_radius(px(20.))
                .spread_radius(px(-4.)),
            BoxShadow::new(px(0.), px(0.), accent.opacity(0.14)).blur_radius(px(8.)),
        ]
    }
}

/// 返回树/列表/提交行选中态的主题强调色（随当前内置主题自适应）。
pub fn selection_accent(cx: &App) -> Hsla {
    cx.theme().list_active_border
}

/// 诗词词法高亮色板（降饱和，兼顾长时代码阅读舒适度与清晰层次）。
#[derive(Clone, Copy, Debug)]
pub struct PoeticSyntaxPalette {
    /// 关键字（远山暮紫 / 绛紫）。
    pub keyword: Hsla,
    /// 字符串（青山苍翠 / 漫江碧透）。
    pub string: Hsla,
    /// 注释（远山雾灰）。
    pub comment: Hsla,
    /// 数字常量（秋林琥珀 / 晨曦赭金）。
    pub number: Hsla,
    /// 类型与类名（赭石金）。
    pub kind: Hsla,
    /// 属性、注解与函数名（楚天霁青 / 六盘天青）。
    pub attr: Hsla,
}

/// 内置终端配色快照（与当前主题金石水墨骨架及 16 色诗词 ANSI 映射一致）。
#[derive(Clone, Copy, Debug)]
pub struct TerminalColors {
    /// 终端画布背景色。
    pub bg: Hsla,
    /// 终端默认文字前景色。
    pub fg: Hsla,
    /// 光标色。
    pub cursor: Hsla,
    /// 选区高亮色。
    pub selection: Hsla,
    /// 弱化文字透明度因子。
    pub dim_factor: f32,
    /// 16 色 ANSI 调色板。
    pub ansi: [Rgba; 16],
}

/// 通知胶囊「深邃釉面」材质的完整语义色令牌。
#[derive(Clone, Copy, Debug)]
pub struct CapsuleSolidTokens {
    /// 渐变顶部色。
    pub top: Hsla,
    /// 渐变底部色。
    pub bottom: Hsla,
    /// 主文字前景色。
    pub fg: Hsla,
    /// 次要文字与图标色。
    pub fg_muted: Hsla,
    /// 常规边框色。
    pub border: Hsla,
    /// 悬停态边框色。
    pub hover_border: Hsla,
    /// 顶部 1px 内高光。
    pub inset_hi: Hsla,
    /// 内部细分隔线。
    pub divider: Hsla,
    /// 倒计时轨道底色。
    pub track_bg: Hsla,
    /// 倒计时进度条前景色。
    pub bar_color: Hsla,
    /// 深邃底面上的图标与文字高亮前景色。
    pub icon_accent: Hsla,
}

/// 重新从用户数据目录 `themes/*.json` 扫描并加载主题目录，返回 `(总数, 自定义数, 诊断错误数)`。
pub fn reload_theme_catalog(cx: &mut App) -> (usize, usize, usize) {
    let catalog = LocalRegistry::for_user()
        .map(|db| crate::themes::load_theme_catalog_from_dir(&db.themes_dir()))
        .unwrap_or_else(|_| ThemeCatalog::builtin());
    let summary = (
        catalog.themes.len(),
        catalog.custom_count(),
        catalog.diagnostics.len(),
    );
    UiPrefs::update(cx, |prefs| {
        prefs.theme_catalog = catalog;
    });
    summary
}

/// 返回全部已加载主题切片（含 12 套内置毛诗词主题与动态配置文件主题）。
pub fn all_presets(cx: &App) -> &[ThemePreset] {
    &UiPrefs::global(cx).theme_catalog.themes
}

/// 返回最近一次加载外部主题配置文件产生的非致命诊断列表。
pub fn theme_diagnostics(cx: &App) -> &[ThemeLoadDiagnostic] {
    &UiPrefs::global(cx).theme_catalog.diagnostics
}

/// 返回当前扫描的用户主题配置目录路径（若可用）。
pub fn themes_dir(cx: &App) -> Option<PathBuf> {
    UiPrefs::global(cx)
        .theme_catalog
        .themes_dir
        .clone()
        .or_else(|| LocalRegistry::for_user().ok().map(|db| db.themes_dir()))
}

/// 按 ID 解析主题预设；历史深色 ID 迁移至「幽燕破晓」，其余未命中回退「红装素裹 · 晴空」。
pub fn find_preset<'a>(id: &str, cx: &'a App) -> &'a ThemePreset {
    UiPrefs::global(cx).theme_catalog.find(id)
}

/// 返回预设缩略预览所需的 5 个语义色 `(border, sidebar, bg, muted, accent)`。
pub fn preset_preview_colors(preset: &ThemePreset) -> (Hsla, Hsla, Hsla, Hsla, Hsla) {
    (
        rgb(preset.border).into(),
        rgb(preset.sidebar).into(),
        rgb(preset.bg).into(),
        rgb(preset.muted).into(),
        rgb(preset.accent).into(),
    )
}

/// 返回提交历史图与分支共用的 8 色降饱和诗词金石调色板。
pub fn graph_palette(dark: bool) -> [Hsla; 8] {
    if dark {
        [
            rgb(0x5b9bd5).into(), // 楚天霁青
            rgb(0x55b08f).into(), // 漫江碧透
            rgb(0x9b8ec4).into(), // 远山暮紫
            rgb(0xd49a4c).into(), // 晨曦赭金
            rgb(0x4db0bd).into(), // 江水碧青
            rgb(0xd46a63).into(), // 霁红浅绯
            rgb(0x7c97c2).into(), // 寒玉淡靛
            rgb(0xb89f6d).into(), // 金石古铜
        ]
    } else {
        [
            rgb(0x2b6cb0).into(), // 六盘天青
            rgb(0x2a7f62).into(), // 青山苍翠
            rgb(0x6b5b95).into(), // 远黛清紫
            rgb(0xb86b14).into(), // 秋林琥珀
            rgb(0x1f7a8c).into(), // 江水碧青
            rgb(0xb83b2e).into(), // 印泥朱砂
            rgb(0x3f5e8a).into(), // 黛蓝石青
            rgb(0x8c6d3f).into(), // 赭石松烟
        ]
    }
}

/// 返回当前生效主题的提交图与页签组 8 色调色板（优先应用主题 JSON 覆写）。
pub fn graph_palette_for(cx: &App) -> [Hsla; 8] {
    if let Some(custom) = active_preset(cx).graph {
        return custom.map(|hex| rgb(hex).into());
    }
    graph_palette(cx.theme().is_dark())
}

/// 返回需求页签组对应的诗词金石强调色。
pub fn tab_group_accent(index: usize, cx: &App) -> Hsla {
    let palette = graph_palette_for(cx);
    palette[index % palette.len()]
}

/// 返回 Git 变更状态对应的 `(徽标色, 文件名色, 删除线标记)`，严格映射至主题语义 Token。
pub fn git_change_colors(code: char, cx: &App) -> (Hsla, Hsla, bool) {
    let t = cx.theme();
    match code {
        // 暂存新增：青山苍翠 / 漫江碧透
        'A' => (t.success, t.success, false),
        // 未跟踪新建：江水碧青
        '?' => (t.info, t.info, false),
        // 已修改：秋林琥珀 / 晨曦赭金
        'M' => (t.warning, t.warning, false),
        // 已删除：赤焰深绯 + 删除线
        'D' => (t.danger, t.danger, true),
        // 重命名 / 复制：远山暮紫（chart_3）
        'R' | 'C' => (t.chart_3, t.chart_3, false),
        // 合并冲突：赤焰深绯
        'U' => (t.danger, t.danger, false),
        _ => (t.muted_foreground, t.foreground, false),
    }
}

/// 返回与当前明暗模式协调的诗词词法高亮色板。
pub fn syntax_palette(dark: bool) -> PoeticSyntaxPalette {
    if dark {
        PoeticSyntaxPalette {
            keyword: rgb(0xa392c9).into(),
            string: rgb(0x63b594).into(),
            comment: rgb(0x73818e).into(),
            number: rgb(0xd69e54).into(),
            kind: rgb(0xc9b079).into(),
            attr: rgb(0x5fa2dc).into(),
        }
    } else {
        PoeticSyntaxPalette {
            keyword: rgb(0x6a4e8c).into(),
            string: rgb(0x2a7f62).into(),
            comment: rgb(0x74828d).into(),
            number: rgb(0xa15f14).into(),
            kind: rgb(0x8a6421).into(),
            attr: rgb(0x2b6cb0).into(),
        }
    }
}

/// 返回当前生效主题的诗词词法高亮色板（优先应用主题 JSON 覆写）。
pub fn syntax_palette_for(cx: &App) -> PoeticSyntaxPalette {
    if let Some(s) = active_preset(cx).syntax {
        return PoeticSyntaxPalette {
            keyword: rgb(s.keyword).into(),
            string: rgb(s.string).into(),
            comment: rgb(s.comment).into(),
            number: rgb(s.number).into(),
            kind: rgb(s.kind).into(),
            attr: rgb(s.attr).into(),
        };
    }
    syntax_palette(cx.theme().is_dark())
}

/// 返回与当前主题语义 Token 协调的内置终端配色。
pub fn terminal_palette(cx: &App) -> TerminalColors {
    let t = cx.theme();
    let dark = t.is_dark();
    let rgba = |v: u32| -> Rgba { rgb(v) };
    let ansi = if dark {
        [
            rgba(0x1b232b), // Black（昆仑玄岩）
            rgba(0xd96b64), // Red（赤焰浅绯）
            rgba(0x55b08f), // Green（漫江碧透）
            rgba(0xd49d4f), // Yellow（晨曦赭金）
            rgba(0x5b9bd5), // Blue（楚天霁青）
            rgba(0x9e8ec7), // Magenta（远山暮紫）
            rgba(0x4eb3c2), // Cyan（江水碧青）
            rgba(0xcdd6de), // White（寒玉浅灰）
            rgba(0x5a6875), // Bright Black（远山雾灰）
            rgba(0xe5867f), // Bright Red
            rgba(0x74c7a7), // Bright Green
            rgba(0xe2b672), // Bright Yellow
            rgba(0x7ab3e6), // Bright Blue
            rgba(0xb7a9da), // Bright Magenta
            rgba(0x72c8d4), // Bright Cyan
            rgba(0xe6ecf2), // Bright White（昆仑寒玉白）
        ]
    } else {
        [
            rgba(0x1f2a32), // Black（松烟浓墨）
            rgba(0xb5372d), // Red（赤焰深绯）
            rgba(0x257359), // Green（青山苍翠）
            rgba(0x9c5f12), // Yellow（秋林琥珀）
            rgba(0x245e9b), // Blue（六盘天青）
            rgba(0x69508c), // Magenta（远黛清紫）
            rgba(0x1d7080), // Cyan（江水碧青）
            rgba(0x5c6b75), // White（石青灰）
            rgba(0x4a5863), // Bright Black
            rgba(0xc4453a), // Bright Red
            rgba(0x2f8769), // Bright Green
            rgba(0xb5711a), // Bright Yellow
            rgba(0x2f74bd), // Bright Blue
            rgba(0x7d62a3), // Bright Magenta
            rgba(0x238394), // Bright Cyan
            rgba(0x8896a0), // Bright White
        ]
    };
    TerminalColors {
        bg: if dark { t.background } else { t.sidebar },
        fg: t.foreground,
        cursor: t.primary,
        selection: t.primary.opacity(if dark { 0.30 } else { 0.20 }),
        dim_factor: 0.62,
        ansi,
    }
}

/// 返回失焦面板内的列表/树静默选中行底色，与焦点面板 `cx.theme().list_active` 明确区分。
pub fn list_active_unfocused(cx: &App) -> Hsla {
    rgb(active_preset(cx).list_active_unfocused).into()
}

/// 返回由当前主题派生的 1px 顶部内高光色（消除业务视图中的 `rgba(0xffffff..)` 字面量）。
pub fn surface_inset_highlight(cx: &App, strong: bool) -> Hsla {
    let t = cx.theme();
    if t.is_dark() {
        t.foreground.opacity(if strong { 0.12 } else { 0.07 })
    } else {
        t.popover.opacity(if strong { 0.90 } else { 0.72 })
    }
}

/// 返回浮层、激活标签与主画布面板共用的克制描边色（按表面材质差异化强度与主色浸润）。
pub fn elevated_border(cx: &App) -> Hsla {
    let t = cx.theme();
    let dark = t.is_dark();
    match active_style(cx).surface {
        ThemeSurfaceStyle::Engraved => {
            mix_hsla(t.border, t.foreground, if dark { 0.30 } else { 0.24 }).opacity(if dark {
                0.96
            } else {
                0.95
            })
        }
        ThemeSurfaceStyle::Lacquer => mix_hsla(t.border, t.primary, if dark { 0.34 } else { 0.26 })
            .opacity(if dark { 0.92 } else { 0.90 }),
        ThemeSurfaceStyle::Mist => mix_hsla(t.border, t.primary, if dark { 0.16 } else { 0.10 })
            .opacity(if dark { 0.70 } else { 0.68 }),
        ThemeSurfaceStyle::Paper => {
            mix_hsla(t.border, t.foreground, if dark { 0.16 } else { 0.06 }).opacity(if dark {
                0.85
            } else {
                0.88
            })
        }
    }
}

/// 返回模态弹窗全局遮罩层（`theme.overlay`）的半透明遮罩色，禁止使用不透明纯色遮蔽整窗。
pub fn modal_overlay_color(dark: bool) -> Hsla {
    let base: Hsla = rgb(if dark { 0x05080b } else { 0x10171e }).into();
    base.opacity(if dark { 0.48 } else { 0.22 })
}

/// 返回投影基准墨色（由主题 `overlay` 派生，强制归一化不透明度 `1.0`，避免裸露 `black()` 硬编码）。
pub fn drop_shadow_ink(cx: &App) -> Hsla {
    let t = cx.theme();
    let base = if t.is_dark() { t.overlay } else { t.foreground };
    Hsla { a: 1.0, ..base }
}

/// 解析 `#RRGGBB` 或 `RRGGBB` 为 24 位 RGB 数值（全仓唯一实现）。
pub fn parse_hex_rgb(raw: &str) -> Option<u32> {
    let digits = raw.trim().strip_prefix('#').unwrap_or(raw.trim());
    if digits.len() == 6 && digits.bytes().all(|b| b.is_ascii_hexdigit()) {
        u32::from_str_radix(digits, 16).ok()
    } else {
        None
    }
}

/// 按配置键从当前主题语义 Token 解析通知胶囊强调色（保留原有持久化键名兼容）。
pub fn capsule_preset_accent(color_key: &str, custom_hex: &str, cx: &App) -> Option<Hsla> {
    let t = cx.theme();
    match color_key {
        "obsidian" => Some(t.foreground),
        "ocean" => Some(t.info),
        "violet" => Some(t.chart_3),
        "emerald" => Some(t.success),
        "amber" => Some(t.warning),
        "rose" => Some(t.danger),
        "custom" => parse_hex_rgb(custom_hex)
            .map(|c| rgb(c).into())
            .or(Some(t.primary)),
        _ => None,
    }
}

/// 返回设置页胶囊主题色候选列表 `(配置键, 诗词中文名, 预览语义色)`。
pub fn capsule_swatch_entries(cx: &App) -> [(&'static str, &'static str, Option<Hsla>); 7] {
    let t = cx.theme();
    [
        ("auto", "自动", None),
        ("obsidian", "玄墨", Some(t.foreground)),
        ("ocean", "楚天", Some(t.info)),
        ("violet", "远黛", Some(t.chart_3)),
        ("emerald", "青山", Some(t.success)),
        ("amber", "琥珀", Some(t.warning)),
        ("rose", "霁红", Some(t.danger)),
    ]
}

/// 计算通知胶囊「深邃釉面」材质的完整语义色令牌，杜绝业务视图散落裸露十六进制色值。
pub fn capsule_solid_tokens(accent: Hsla, popover_open: bool, cx: &App) -> CapsuleSolidTokens {
    let t = cx.theme();
    let dark = t.is_dark();
    let obsidian: Hsla = if dark { t.sidebar } else { t.foreground };
    let ink_light: Hsla = if dark { t.foreground } else { t.popover };
    let c = accent.to_rgb();
    let is_neutral = (c.r - c.g).abs() < 0.04 && (c.g - c.b).abs() < 0.04 && c.r < 0.25;
    let (top, bottom) = if is_neutral {
        (
            mix_hsla(obsidian, ink_light, if dark { 0.08 } else { 0.10 }),
            obsidian,
        )
    } else {
        (
            mix_hsla(obsidian, accent, 0.26),
            mix_hsla(obsidian, accent, 0.14),
        )
    };
    let border = if popover_open {
        ink_light.opacity(0.38)
    } else {
        mix_hsla(ink_light.opacity(0.16), accent.opacity(0.42), 0.35)
    };
    let icon_accent = if is_neutral {
        mix_hsla(t.success, ink_light, 0.22)
    } else {
        mix_hsla(accent, ink_light, 0.36)
    };
    CapsuleSolidTokens {
        top,
        bottom,
        fg: ink_light,
        fg_muted: ink_light.opacity(0.75),
        border,
        hover_border: ink_light.opacity(0.28),
        inset_hi: ink_light.opacity(0.18),
        divider: ink_light.opacity(0.12),
        track_bg: ink_light.opacity(0.14),
        bar_color: ink_light.opacity(0.68),
        icon_accent,
    }
}

/// 返回明暗快速切换对应的配对主题 ID（`⌘⇧L`）。
pub fn paired_opposite<'a>(id: &str, cx: &'a App) -> &'a str {
    UiPrefs::global(cx).theme_catalog.paired_opposite(id)
}

/// 返回当前生效的主题预设引用（从 `UiPrefs` 全局状态读取）。
pub fn active_preset(cx: &App) -> &ThemePreset {
    let prefs = UiPrefs::global(cx);
    prefs.theme_catalog.find(&prefs.active_preset_id)
}

/// 返回当前生效的主题预设 ID。
pub fn active_preset_id(cx: &App) -> &str {
    active_preset(cx).id.as_str()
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

/// 将指定诗词金石主题预设、字体清晰度与精密仪器动效 Token 完整应用到全局 `Theme`。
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
    let preset = find_preset(preset_id, cx).clone();
    UiPrefs::update(cx, |prefs| {
        prefs.active_preset_id = preset.id.clone();
    });

    // 必须先按 mode 切换基础与语法高亮主题，再通过 Theme::update 覆盖实色语义令牌。
    Theme::change(preset_mode(&preset), window, cx);

    let ui_font = if ui_font_family.trim().is_empty() {
        #[cfg(target_os = "macos")]
        {
            "PingFang SC".to_owned()
        }
        #[cfg(target_os = "windows")]
        {
            "Segoe UI".to_owned()
        }
        #[cfg(not(any(target_os = "macos", target_os = "windows")))]
        {
            "Noto Sans".to_owned()
        }
    } else {
        ui_font_family.trim().to_owned()
    };
    let code_font = if code_font_family.trim().is_empty() {
        #[cfg(target_os = "macos")]
        {
            "Menlo".to_owned()
        }
        #[cfg(target_os = "windows")]
        {
            "Consolas".to_owned()
        }
        #[cfg(not(any(target_os = "macos", target_os = "windows")))]
        {
            "JetBrains Mono".to_owned()
        }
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
        if dark { 0.14 } else { 0.10 },
    ))
    .into();
    let primary_active: Hsla = rgb(mix_rgb(preset.primary, preset.bg, 0.14)).into();
    let secondary: Hsla = muted;
    let secondary_hover: Hsla = rgb(mix_rgb(preset.muted, preset.fg, 0.08)).into();
    let secondary_active: Hsla = rgb(mix_rgb(preset.muted, preset.fg, 0.15)).into();
    let accent: Hsla = rgb(preset.accent).into();
    let accent_hover: Hsla = rgb(mix_rgb(preset.accent, preset.fg, 0.14)).into();
    let list_active: Hsla = rgb(preset.list_active).into();
    let list_hover: Hsla = rgb(preset.list_hover).into();
    let list_even: Hsla = rgb(mix_rgb(preset.bg, preset.sidebar, 0.35)).into();

    let info: Hsla = rgb(preset.info).into();
    let info_fg: Hsla = if dark {
        rgb(0x0e141a).into()
    } else {
        rgb(0xf7f9fa).into()
    };
    let info_hover: Hsla = rgb(mix_rgb(
        preset.info,
        preset.fg,
        if dark { 0.14 } else { 0.10 },
    ))
    .into();
    let info_active: Hsla = rgb(mix_rgb(preset.info, preset.bg, 0.14)).into();

    let success: Hsla = rgb(preset.success).into();
    let success_fg: Hsla = if dark {
        rgb(0x0e141a).into()
    } else {
        rgb(0xf7f9fa).into()
    };
    let success_hover: Hsla = rgb(mix_rgb(
        preset.success,
        preset.fg,
        if dark { 0.14 } else { 0.10 },
    ))
    .into();
    let success_active: Hsla = rgb(mix_rgb(preset.success, preset.bg, 0.14)).into();

    let warning: Hsla = rgb(preset.warning).into();
    let warning_fg: Hsla = if dark {
        rgb(0x0e141a).into()
    } else {
        rgb(0xfafbfc).into()
    };
    let warning_hover: Hsla = rgb(mix_rgb(
        preset.warning,
        preset.fg,
        if dark { 0.14 } else { 0.10 },
    ))
    .into();
    let warning_active: Hsla = rgb(mix_rgb(preset.warning, preset.bg, 0.14)).into();

    let danger: Hsla = rgb(preset.danger).into();
    let danger_fg: Hsla = if dark {
        rgb(0x0e141a).into()
    } else {
        rgb(0xfafbfc).into()
    };
    let danger_hover: Hsla = rgb(mix_rgb(
        preset.danger,
        preset.fg,
        if dark { 0.14 } else { 0.10 },
    ))
    .into();
    let danger_active: Hsla = rgb(mix_rgb(preset.danger, preset.bg, 0.14)).into();

    let sidebar_accent: Hsla = rgb(mix_rgb(
        preset.sidebar,
        preset.accent,
        if dark { 0.18 } else { 0.12 },
    ))
    .into();
    let selection: Hsla = accent.opacity(if dark { 0.30 } else { 0.22 });
    let overlay: Hsla = modal_overlay_color(dark);
    let scrollbar_thumb: Hsla = muted_fg.opacity(if dark { 0.40 } else { 0.34 });
    let scrollbar_thumb_hover: Hsla = muted_fg.opacity(if dark { 0.66 } else { 0.60 });

    let chart_colors = preset
        .graph
        .map_or_else(|| graph_palette(dark), |arr| arr.map(|hex| rgb(hex).into()));
    let red_light: Hsla = rgb(mix_rgb(preset.danger, preset.bg, 0.72)).into();
    let green_light: Hsla = rgb(mix_rgb(preset.success, preset.bg, 0.72)).into();
    let blue_light: Hsla = rgb(mix_rgb(preset.accent, preset.bg, 0.72)).into();
    let yellow_light: Hsla = rgb(mix_rgb(preset.warning, preset.bg, 0.72)).into();
    let cyan_light: Hsla = rgb(mix_rgb(preset.info, preset.bg, 0.72)).into();
    let magenta: Hsla = chart_colors[2];
    let magenta_light: Hsla = if dark {
        magenta.opacity(0.32)
    } else {
        magenta.opacity(0.18)
    };

    Theme::update(cx, |theme| {
        theme.font_family = ui_font.into();
        theme.font_size = px(ui_font_size as f32);
        theme.mono_font_family = code_font.into();
        theme.mono_font_size = px(code_font_size as f32);

        // 固定高密度原生桌面圆角与阴影契约（避免不同主题圆角伸缩与卡片阴影异常）。
        theme.radius = px(6.);
        theme.radius_lg = px(10.);
        theme.shadow = true;
        theme.focus_ring = true;

        // 精密仪器级动效 Token（无过冲临界阻尼弹簧，高频 0ms 瞬时响应）。
        theme.motion.duration_instant = Duration::ZERO;
        theme.motion.duration_fast = Duration::from_millis(110);
        theme.motion.duration_normal = Duration::from_millis(180);
        theme.motion.duration_slow = Duration::from_millis(220);
        theme.motion.spring_control = Spring::new(Duration::from_millis(130))
            .with_damping(1.0)
            .with_epsilon(0.002);
        theme.motion.spring_move = Spring::new(Duration::from_millis(190))
            .with_damping(1.0)
            .with_epsilon(0.2);

        theme.background = bg;
        theme.foreground = fg;
        theme.overlay = overlay;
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

        theme.button = bg;
        theme.button_foreground = fg;
        theme.button_hover = list_hover;
        theme.button_active = secondary_active;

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
        theme.button_secondary = secondary;
        theme.button_secondary_foreground = fg;
        theme.button_secondary_hover = secondary_hover;
        theme.button_secondary_active = secondary_active;

        theme.info = info;
        theme.info_foreground = info_fg;
        theme.info_hover = info_hover;
        theme.info_active = info_active;
        theme.button_info = info;
        theme.button_info_foreground = info_fg;
        theme.button_info_hover = info_hover;
        theme.button_info_active = info_active;

        theme.success = success;
        theme.success_foreground = success_fg;
        theme.success_hover = success_hover;
        theme.success_active = success_active;
        theme.button_success = success;
        theme.button_success_foreground = success_fg;
        theme.button_success_hover = success_hover;
        theme.button_success_active = success_active;

        theme.warning = warning;
        theme.warning_foreground = warning_fg;
        theme.warning_hover = warning_hover;
        theme.warning_active = warning_active;
        theme.button_warning = warning;
        theme.button_warning_foreground = warning_fg;
        theme.button_warning_hover = warning_hover;
        theme.button_warning_active = warning_active;

        theme.danger = danger;
        theme.danger_foreground = danger_fg;
        theme.danger_hover = danger_hover;
        theme.danger_active = danger_active;
        theme.button_danger = danger;
        theme.button_danger_foreground = danger_fg;
        theme.button_danger_hover = danger_hover;
        theme.button_danger_active = danger_active;

        theme.colors.list = bg;
        theme.list_hover = list_hover;
        theme.list_active = list_active;
        theme.list_active_border = accent;
        theme.list_even = list_even;
        theme.list_head = sidebar;
        theme.list_highlight_foreground = accent;

        theme.table = bg;
        theme.table_hover = list_hover;
        theme.table_active = list_active;
        theme.table_active_border = accent;
        theme.table_even = list_even;
        theme.table_head = sidebar;
        theme.table_head_foreground = muted_fg;
        theme.table_row_border = border.opacity(0.75);

        theme.tab = sidebar;
        theme.tab_foreground = muted_fg;
        theme.tab_active = bg;
        theme.tab_active_foreground = fg;
        theme.tab_bar = sidebar;
        theme.tab_bar_segmented = muted;

        theme.title_bar = sidebar;
        theme.title_bar_border = border;
        theme.status_bar = sidebar;
        theme.status_bar_border = border;

        theme.ring = accent;
        theme.drag_border = accent;
        theme.drop_target = accent.opacity(if dark { 0.16 } else { 0.10 });
        theme.link = accent;
        theme.link_hover = accent_hover;
        theme.link_active = accent;

        theme.chart_1 = chart_colors[0];
        theme.chart_2 = chart_colors[1];
        theme.chart_3 = chart_colors[2];
        theme.chart_4 = chart_colors[3];
        theme.chart_5 = chart_colors[4];

        theme.red = danger;
        theme.red_light = red_light;
        theme.green = success;
        theme.green_light = green_light;
        theme.blue = accent;
        theme.blue_light = blue_light;
        theme.yellow = warning;
        theme.yellow_light = yellow_light;
        theme.cyan = info;
        theme.cyan_light = cyan_light;
        theme.magenta = magenta;
        theme.magenta_light = magenta_light;

        theme.selection = selection;
        theme.caret = fg;
        theme.scrollbar_thumb = scrollbar_thumb;
        theme.scrollbar_thumb_hover = scrollbar_thumb_hover;
        theme.group_box = sidebar;
        theme.group_box_foreground = fg;
        theme.accordion = bg;
        theme.switch = border;
        theme.progress_bar = primary;
        theme.slider_bar = primary;
        theme.skeleton = muted;
    });
}

#[cfg(test)]
mod tests {
    use super::{
        Hsla, ThemeCatalog, ThemeModeKind, graph_palette, mix_hsla, modal_overlay_color, px, rgb,
        syntax_palette, type_scale_for_base,
    };

    /// 计算 sRGB 通道相对亮度（WCAG 2.1）。
    fn relative_luminance(hex: u32) -> f32 {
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

    fn contrast_ratio(a: u32, b: u32) -> f32 {
        let la = relative_luminance(a);
        let lb = relative_luminance(b);
        let (hi, lo) = if la >= lb { (la, lb) } else { (lb, la) };
        (hi + 0.05) / (lo + 0.05)
    }

    fn rgb_distance(a: u32, b: u32) -> f32 {
        let dr = (((a >> 16) & 0xff) as f32) - (((b >> 16) & 0xff) as f32);
        let dg = (((a >> 8) & 0xff) as f32) - (((b >> 8) & 0xff) as f32);
        let db = ((a & 0xff) as f32) - ((b & 0xff) as f32);
        (dr * dr + dg * dg + db * db).sqrt()
    }

    #[test]
    fn only_poetic_presets_exist_with_readable_contrast() {
        let catalog = ThemeCatalog::builtin();
        assert_eq!(catalog.themes.len(), 12);
        let light_count = catalog
            .themes
            .iter()
            .filter(|p| p.mode == ThemeModeKind::Light)
            .count();
        let dark_count = catalog
            .themes
            .iter()
            .filter(|p| p.mode == ThemeModeKind::Dark)
            .count();
        assert_eq!(light_count, 6);
        assert_eq!(dark_count, 6);

        for p in &catalog.themes {
            assert!(
                contrast_ratio(p.fg, p.bg) >= 10.0,
                "preset {} fg/bg contrast too low",
                p.id
            );
            assert!(
                contrast_ratio(p.primary_fg, p.primary) >= 4.5,
                "preset {} primary contrast too low",
                p.id
            );
            assert!(
                contrast_ratio(p.muted_fg, p.bg) >= 4.5,
                "preset {} muted_fg contrast too low",
                p.id
            );
            if p.mode == ThemeModeKind::Dark {
                assert_ne!(p.bg, 0x000000);
            }
            assert_ne!(p.list_active, p.list_active_unfocused);
        }
    }

    #[test]
    fn snow_vermilion_primary_and_danger_are_distinct() {
        let catalog = ThemeCatalog::builtin();
        let p = catalog.find("snow-vermilion");
        assert!(
            rgb_distance(p.primary, p.danger) >= 45.0,
            "snow-vermilion primary and danger are too close: {:06x} vs {:06x}",
            p.primary,
            p.danger
        );
        assert!(
            contrast_ratio(p.danger, p.bg) >= 7.0,
            "snow-vermilion danger contrast should reach AAA on light background"
        );
        assert!(
            contrast_ratio(p.danger, p.primary_fg) >= 7.0,
            "snow-vermilion danger button text contrast should reach AAA"
        );
    }

    #[test]
    fn type_scale_is_monotonic_and_clamped() {
        for base in [11.0_f32, 13.0, 16.0, 18.0] {
            let s = type_scale_for_base(base);
            assert!(s.micro >= px(9.0));
            assert!(s.caption >= px(10.0));
            assert!(s.compact >= px(10.5));
            assert!(s.micro <= s.caption);
            assert!(s.caption <= s.compact);
            assert!(s.compact <= s.body);
            assert!(s.body < s.title);
            assert!(s.title < s.heading);
            assert!(s.heading < s.display);
        }
        let default_scale = type_scale_for_base(13.0);
        assert_eq!(default_scale.micro, px(10.0));
        assert_eq!(default_scale.caption, px(11.0));
        assert_eq!(default_scale.compact, px(12.0));
        assert_eq!(default_scale.body, px(13.0));
    }

    #[test]
    fn legacy_presets_migrate_and_toggle_symmetrically() {
        let catalog = ThemeCatalog::builtin();
        assert_eq!(catalog.find("tokyo-night").id, "youyan-dawn");
        assert_eq!(catalog.find("github-dark").id, "youyan-dawn");
        assert_eq!(catalog.find("default-dark").id, "youyan-dawn");
        assert_eq!(catalog.find("default-light").id, "snow-clear");
        assert_eq!(catalog.find("one-light").id, "snow-clear");
        assert_eq!(catalog.find("unknown").id, "snow-clear");
        assert_eq!(catalog.find("snow-vermilion").id, "snow-vermilion");

        assert_eq!(catalog.paired_opposite("snow-clear"), "youyan-dawn");
        assert_eq!(catalog.paired_opposite("snow-vermilion"), "jinggang-torch");
        assert_eq!(catalog.paired_opposite("youyan-dawn"), "snow-clear");
        assert_eq!(catalog.paired_opposite("changsha-autumn"), "loushan-dusk");
        assert_eq!(graph_palette(true).len(), 8);
        assert_eq!(graph_palette(false).len(), 8);
        assert_ne!(syntax_palette(true).keyword, syntax_palette(false).keyword);
    }

    #[test]
    fn mix_hsla_clamps_and_interpolates_rgb() {
        let black_c: Hsla = rgb(0x000000).into();
        let white_c: Hsla = rgb(0xffffff).into();
        let low = mix_hsla(black_c, white_c, -0.5).to_rgb();
        assert!((low.r - 0.0).abs() < 1e-3);
        let high = mix_hsla(black_c, white_c, 1.8).to_rgb();
        assert!((high.r - 1.0).abs() < 1e-3);
        let mid = mix_hsla(black_c, white_c, 0.5).to_rgb();
        assert!((mid.r - 0.5).abs() < 0.02);
        assert!((mid.g - 0.5).abs() < 0.02);
        assert!((mid.b - 0.5).abs() < 0.02);
        let alpha_mix = mix_hsla(black_c.opacity(0.0), white_c.opacity(1.0), 0.25).to_rgb();
        assert!((alpha_mix.a - 0.25).abs() < 0.02);
    }

    #[test]
    fn modal_overlay_is_translucent_in_both_modes() {
        let light = modal_overlay_color(false);
        let dark = modal_overlay_color(true);
        assert!(
            light.a >= 0.15 && light.a <= 0.35 && light.a < 1.0,
            "light modal overlay alpha out of range: {}",
            light.a
        );
        assert!(
            dark.a >= 0.35 && dark.a <= 0.60 && dark.a < 1.0,
            "dark modal overlay alpha out of range: {}",
            dark.a
        );
    }

    #[test]
    fn default_platform_fonts_avoid_macos_private_ui_alias() {
        let src = include_str!("tokens.rs");
        assert!(!src.contains(concat!(".System", "UIFont")));
        assert!(src.contains("\"Segoe UI\""));
        assert!(src.contains("\"Noto Sans\""));
        assert!(src.contains("\"Consolas\""));
        assert!(src.contains("\"JetBrains Mono\""));
    }
}
