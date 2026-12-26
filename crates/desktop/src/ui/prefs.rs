//! 桌面端运行时外观偏好（以 GPUI `Global` 统一托管，替代零散可变全局静态变量）。

use crate::themes::{ThemeCatalog, load_theme_catalog_from_dir};
use gitspace_workspace::LocalRegistry;
use gpui_kit::{App, BorrowAppContext, FontWeight, Global};
use std::sync::LazyLock;

/// 默认偏好只读回退实例（供尚未初始化 `UiPrefs` 的纯函数测试或早期读取安全退回）。
static DEFAULT_PREFS: LazyLock<UiPrefs> = LazyLock::new(UiPrefs::default);

/// 右上角信息胶囊外观与动效偏好快照。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CapsuleStyleConfig {
    /// 形状：`pill`（圆形胶囊）或 `square`（方形胶囊）。
    pub shape: String,
    /// 配色键：`auto` | `obsidian` | `ocean` | `violet` | `emerald` | `amber` | `rose` | `custom`。
    pub color: String,
    /// 自定义 6 位十六进制颜色（如 `#6366f1`）。
    pub custom_hex: String,
    /// 表面材质：`subtle` | `tinted` | `solid`。
    pub surface: String,
    /// 高亮播报自动收起秒数（`0` 常驻）。
    pub duration_secs: u8,
}

impl Default for CapsuleStyleConfig {
    /// 返回默认圆形简洁浅底自动配色胶囊配置。
    fn default() -> Self {
        Self {
            shape: "pill".to_owned(),
            color: "auto".to_owned(),
            custom_hex: String::new(),
            surface: "subtle".to_owned(),
            duration_secs: 5,
        }
    }
}

/// 桌面端运行时外观偏好（挂载为 GPUI `Global`，确保单源状态与线程安全）。
#[derive(Clone, Debug, PartialEq)]
pub struct UiPrefs {
    /// 当前生效的主题预设 ID（内置 12 套或用户自定义 slug）。
    pub active_preset_id: String,
    /// 当前合并后的运行时主题目录（内置 12 套 + `themes/*.json` 动态加载）。
    pub theme_catalog: ThemeCatalog,
    /// 顶部状态胶囊基准宽度（px）。
    pub island_width_px: f32,
    /// 顶部灵动岛视觉材质与自动收起配置。
    pub capsule_style: CapsuleStyleConfig,
    /// 是否启用 Medium 全局正文字重。
    pub ui_font_medium: bool,
    /// 主题艺术底图浓度档位（`off` | `subtle` | `standard` | `vivid`）。
    pub backdrop_intensity: String,
    /// 是否显示东方诗词方印、题句、装裱光丝与金石微角饰。
    pub show_theme_ornaments: bool,
}

impl Default for UiPrefs {
    fn default() -> Self {
        Self {
            active_preset_id: "snow-clear".to_owned(),
            theme_catalog: ThemeCatalog::builtin(),
            island_width_px: 212.0,
            capsule_style: CapsuleStyleConfig::default(),
            ui_font_medium: false,
            backdrop_intensity: "standard".to_owned(),
            show_theme_ornaments: true,
        }
    }
}

impl Global for UiPrefs {}

impl UiPrefs {
    /// 在应用启动阶段幂等挂载全局外观偏好，并同步扫描用户 `themes/*.json` 配置目录。
    pub fn init(cx: &mut App) {
        if !cx.has_global::<Self>() {
            let theme_catalog = LocalRegistry::for_user()
                .map(|db| load_theme_catalog_from_dir(&db.themes_dir()))
                .unwrap_or_else(|_| ThemeCatalog::builtin());
            cx.set_global(Self {
                theme_catalog,
                ..Self::default()
            });
        }
    }

    /// 只读读取当前全局外观偏好；若尚未初始化则返回只读默认值。
    pub fn global(cx: &App) -> &Self {
        cx.try_global::<Self>().unwrap_or(&DEFAULT_PREFS)
    }

    /// 以事务方式更新全局外观偏好（未初始化时自动先挂载默认值）。
    pub fn update(cx: &mut App, f: impl FnOnce(&mut Self)) {
        Self::init(cx);
        cx.update_global::<Self, _>(|prefs, _| f(prefs));
    }
}

/// 将顶部灵动状态胶囊档位（`compact` | `standard` | `wide`）映射为目标基准宽度（px）。
pub fn island_width_for_preset(preset: &str) -> f32 {
    match preset.trim() {
        "compact" => 176.0,
        "wide" => 256.0,
        _ => 212.0,
    }
}

/// 更新顶部灵动状态胶囊目标宽度档位。
pub fn set_island_width(preset: &str, cx: &mut App) {
    let w = island_width_for_preset(preset);
    UiPrefs::update(cx, |prefs| {
        prefs.island_width_px = w;
    });
}

/// 返回顶部灵动状态胶囊当前配置的基准宽度（px）。
pub fn island_width_px(cx: &App) -> f32 {
    UiPrefs::global(cx).island_width_px
}

/// 更新全局通知胶囊外观与播报时长配置。
pub fn set_capsule_style(
    shape: &str,
    color: &str,
    custom_hex: &str,
    surface: &str,
    duration_secs: u8,
    cx: &mut App,
) {
    let norm_shape = if shape.trim() == "square" {
        "square".to_owned()
    } else {
        "pill".to_owned()
    };
    let norm_color = match color.trim() {
        "obsidian" | "ocean" | "violet" | "emerald" | "amber" | "rose" | "custom" => {
            color.trim().to_owned()
        }
        _ => "auto".to_owned(),
    };
    let norm_hex = custom_hex.trim().to_owned();
    let norm_surface = match surface.trim() {
        "tinted" | "solid" => surface.trim().to_owned(),
        _ => "subtle".to_owned(),
    };
    let norm_duration = if duration_secs == 0 {
        0
    } else {
        duration_secs.clamp(3, 15)
    };
    UiPrefs::update(cx, |prefs| {
        prefs.capsule_style = CapsuleStyleConfig {
            shape: norm_shape,
            color: norm_color,
            custom_hex: norm_hex,
            surface: norm_surface,
            duration_secs: norm_duration,
        };
    });
}

/// 读取当前全局通知胶囊配置快照。
pub fn capsule_style(cx: &App) -> CapsuleStyleConfig {
    UiPrefs::global(cx).capsule_style.clone()
}

/// 设置全局正文是否启用 `FontWeight::MEDIUM`。
pub fn set_ui_font_medium(medium: bool, cx: &mut App) {
    UiPrefs::update(cx, |prefs| {
        prefs.ui_font_medium = medium;
    });
}

/// 返回当前生效的全局根字重。
pub fn ui_font_weight(cx: &App) -> FontWeight {
    if UiPrefs::global(cx).ui_font_medium {
        FontWeight::MEDIUM
    } else {
        FontWeight::NORMAL
    }
}

/// 将艺术底图浓度档位（`off` | `subtle` | `standard` | `vivid`）映射为不透明度倍率。
pub fn backdrop_intensity_scale(level: &str) -> f32 {
    match level.trim() {
        "off" => 0.0,
        "subtle" => 0.55,
        "vivid" => 1.45,
        _ => 1.0,
    }
}

/// 更新主题艺术底图浓度档位。
pub fn set_backdrop_intensity(level: &str, cx: &mut App) {
    let normalized = match level.trim() {
        "off" => "off",
        "subtle" => "subtle",
        "vivid" => "vivid",
        _ => "standard",
    }
    .to_owned();
    UiPrefs::update(cx, |prefs| {
        prefs.backdrop_intensity = normalized;
    });
}

/// 返回当前生效的艺术底图浓度倍率。
pub fn backdrop_intensity(cx: &App) -> f32 {
    backdrop_intensity_scale(&UiPrefs::global(cx).backdrop_intensity)
}

/// 设置是否显示东方诗词方印、题句、顶丝与角饰。
pub fn set_show_theme_ornaments(show: bool, cx: &mut App) {
    UiPrefs::update(cx, |prefs| {
        prefs.show_theme_ornaments = show;
    });
}

/// 返回当前是否开启东方诗词装饰。
pub fn show_theme_ornaments(cx: &App) -> bool {
    UiPrefs::global(cx).show_theme_ornaments
}

#[cfg(test)]
mod tests {
    use super::{backdrop_intensity_scale, island_width_for_preset};

    #[test]
    fn island_width_for_preset_maps_compact_standard_wide() {
        assert_eq!(island_width_for_preset("compact"), 176.0);
        assert_eq!(island_width_for_preset("wide"), 256.0);
        assert_eq!(island_width_for_preset("standard"), 212.0);
        assert_eq!(island_width_for_preset("unknown"), 212.0);
    }

    #[test]
    fn backdrop_intensity_scale_maps_four_levels() {
        assert_eq!(backdrop_intensity_scale("off"), 0.0);
        assert!((backdrop_intensity_scale("subtle") - 0.55).abs() < 1e-5);
        assert!((backdrop_intensity_scale("standard") - 1.0).abs() < 1e-5);
        assert!((backdrop_intensity_scale("vivid") - 1.45).abs() < 1e-5);
        assert!((backdrop_intensity_scale("unknown") - 1.0).abs() < 1e-5);
    }
}
