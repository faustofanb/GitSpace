//! 桌面端运行时外观偏好（以 GPUI `Global` 统一托管，替代零散可变全局静态变量）。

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
    /// 当前生效的诗词主题预设 ID（`snow-clear` / `snow-vermilion` / `youyan-dawn`）。
    pub active_preset_id: &'static str,
    /// 顶部状态胶囊基准宽度（px）。
    pub island_width_px: f32,
    /// 顶部灵动岛视觉材质与自动收起配置。
    pub capsule_style: CapsuleStyleConfig,
    /// 是否启用 Medium 全局正文字重。
    pub ui_font_medium: bool,
}

impl Default for UiPrefs {
    fn default() -> Self {
        Self {
            active_preset_id: "snow-clear",
            island_width_px: 212.0,
            capsule_style: CapsuleStyleConfig::default(),
            ui_font_medium: false,
        }
    }
}

impl Global for UiPrefs {}

impl UiPrefs {
    /// 在应用启动阶段幂等挂载全局外观偏好。
    pub fn init(cx: &mut App) {
        if !cx.has_global::<Self>() {
            cx.set_global(Self::default());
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

#[cfg(test)]
mod tests {
    use super::island_width_for_preset;

    #[test]
    fn island_width_for_preset_maps_compact_standard_wide() {
        assert_eq!(island_width_for_preset("compact"), 176.0);
        assert_eq!(island_width_for_preset("wide"), 256.0);
        assert_eq!(island_width_for_preset("standard"), 212.0);
        assert_eq!(island_width_for_preset("unknown"), 212.0);
    }
}
