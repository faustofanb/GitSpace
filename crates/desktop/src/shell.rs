//! 五个视图共用的窗口部件。只在这里定义面板、行状态、动效、骨架屏与主题语义。

use gpui_kit::{
    base::motion::{
        MotionReveal, Presence, PresenceSample, Spring, Stagger, StaggerOrigin, Transition,
        TransitionId, spring,
    },
    component::{
        ActiveTheme, Disableable, Icon, Sizable,
        animation::{EffectTransition, ease_out_cubic},
        button::{Button, ButtonVariants},
        clipboard::Clipboard,
        h_flex,
        kbd::Kbd,
        popover::Popover,
        scroll::{Scrollbar, ScrollbarMode},
        skeleton::Skeleton,
        tooltip::Tooltip,
        v_flex,
    },
    prelude::FluentBuilder,
    *,
};
use std::collections::BTreeSet;
use std::rc::Rc;
use std::sync::{
    OnceLock, RwLock,
    atomic::{AtomicU16, Ordering},
};
use std::time::Duration;

static ACTIVE_ISLAND_WIDTH_PX: AtomicU16 = AtomicU16::new(212);
static ACTIVE_CAPSULE_STYLE: OnceLock<RwLock<CapsuleStyleConfig>> = OnceLock::new();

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

fn capsule_store() -> &'static RwLock<CapsuleStyleConfig> {
    ACTIVE_CAPSULE_STYLE.get_or_init(|| RwLock::new(CapsuleStyleConfig::default()))
}

/// 更新进程级通知胶囊外观与播报时长配置。
pub fn set_capsule_style(
    shape: &str,
    color: &str,
    custom_hex: &str,
    surface: &str,
    duration_secs: u8,
) {
    let mut guard = capsule_store()
        .write()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    guard.shape = if shape.trim() == "square" {
        "square".to_owned()
    } else {
        "pill".to_owned()
    };
    guard.color = match color.trim() {
        "obsidian" | "ocean" | "violet" | "emerald" | "amber" | "rose" | "custom" => {
            color.trim().to_owned()
        }
        _ => "auto".to_owned(),
    };
    guard.custom_hex = custom_hex.trim().to_owned();
    guard.surface = match surface.trim() {
        "tinted" | "solid" => surface.trim().to_owned(),
        _ => "subtle".to_owned(),
    };
    guard.duration_secs = if duration_secs == 0 {
        0
    } else {
        duration_secs.clamp(3, 15)
    };
}

/// 读取当前进程级通知胶囊配置快照。
pub fn capsule_style() -> CapsuleStyleConfig {
    capsule_store()
        .read()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .clone()
}

/// 解析 `#RRGGBB` 或 `RRGGBB` 为 24 位 RGB 数值。
pub fn parse_hex_rgb(raw: &str) -> Option<u32> {
    let digits = raw.trim().strip_prefix('#').unwrap_or(raw.trim());
    if digits.len() == 6 && digits.bytes().all(|b| b.is_ascii_hexdigit()) {
        u32::from_str_radix(digits, 16).ok()
    } else {
        None
    }
}

/// 设置顶部灵动状态胶囊目标宽度档位（`compact` | `standard` | `wide`）。
pub fn set_island_width(preset: &str) {
    let w = match preset.trim() {
        "compact" => 176,
        "wide" => 256,
        _ => 212,
    };
    ACTIVE_ISLAND_WIDTH_PX.store(w, Ordering::Relaxed);
}

/// 返回顶部灵动状态胶囊当前配置的基准宽度（px）。
pub fn island_width_px() -> f32 {
    f32::from(ACTIVE_ISLAND_WIDTH_PX.load(Ordering::Relaxed))
}

/// 返回窗口壳层（顶栏、左导轨、底部状态栏）实色背景色。
pub fn chrome_bg(cx: &App) -> Hsla {
    cx.theme().sidebar
}

/// 返回中部主画布面板实色背景色。
pub fn panel_bg(cx: &App) -> Hsla {
    cx.theme().background
}

/// 返回主面板内部拆分栏位实色背景色。
pub fn pane_bg(cx: &App) -> Hsla {
    cx.theme().background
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
    fn color(self, cx: &App) -> Hsla {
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

/// 返回主题自适应的卡片表面底色；深色主题自动轻提亮，避免与画布背景融为一体。
pub fn card_bg(cx: &App) -> Hsla {
    let t = cx.theme();
    if t.is_dark() {
        mix_hsla(t.popover, rgb(0xffffff).into(), 0.035)
    } else {
        t.popover
    }
}

/// 返回主题自适应的活动标签与导轨选中态底色，确保 `github-dark` 等主题仍有清晰抬升层次。
pub fn elevated_tab_bg(cx: &App) -> Hsla {
    let t = cx.theme();
    if t.is_dark() {
        mix_hsla(t.title_bar, rgb(0xffffff).into(), 0.075)
    } else {
        t.popover
    }
}

/// 返回卡片默认的多层克制物理阴影（含顶部内高光与柔和环境抬升）。
pub fn card_shadow(dark: bool) -> Vec<BoxShadow> {
    if dark {
        vec![
            BoxShadow::new(px(0.), px(1.), rgba(0xffffff14).into()).inset(),
            BoxShadow::new(px(0.), px(4.), black().opacity(0.32))
                .blur_radius(px(14.))
                .spread_radius(px(-2.)),
        ]
    } else {
        vec![
            BoxShadow::new(px(0.), px(1.), rgba(0xffffffd8).into()).inset(),
            BoxShadow::new(px(0.), px(1.), black().opacity(0.045)).blur_radius(px(2.)),
            BoxShadow::new(px(0.), px(4.), black().opacity(0.045))
                .blur_radius(px(14.))
                .spread_radius(px(-2.)),
        ]
    }
}

/// 返回卡片悬停态的增强浮起阴影（柔和主题色微晕 + 抬升投影）。
pub fn card_hover_shadow(dark: bool, accent: Hsla) -> Vec<BoxShadow> {
    if dark {
        vec![
            BoxShadow::new(px(0.), px(1.), rgba(0xffffff1f).into()).inset(),
            BoxShadow::new(px(0.), px(6.), black().opacity(0.38))
                .blur_radius(px(18.))
                .spread_radius(px(-3.)),
            BoxShadow::new(px(0.), px(0.), accent.opacity(0.22)).blur_radius(px(10.)),
        ]
    } else {
        vec![
            BoxShadow::new(px(0.), px(1.), rgba(0xffffffe8).into()).inset(),
            BoxShadow::new(px(0.), px(2.), black().opacity(0.05)).blur_radius(px(4.)),
            BoxShadow::new(px(0.), px(8.), black().opacity(0.07))
                .blur_radius(px(20.))
                .spread_radius(px(-4.)),
            BoxShadow::new(px(0.), px(0.), accent.opacity(0.14)).blur_radius(px(8.)),
        ]
    }
}

/// 现代圆角药丸状态标签（语义柔底 + 细描边 + 可选状态圆点），适用于总览与头部关键状态。
pub fn status_pill(label: impl Into<SharedString>, tone: Tone, with_dot: bool, cx: &App) -> Div {
    let t = cx.theme();
    let dark = t.is_dark();
    let fg = tone.color(cx);
    let (bg, border, dot_color) = match tone {
        Tone::Neutral => (
            t.muted.opacity(if dark { 0.7 } else { 0.72 }),
            t.border.opacity(if dark { 0.6 } else { 0.58 }),
            t.muted_foreground.opacity(0.75),
        ),
        _ => (
            fg.opacity(if dark { 0.16 } else { 0.10 }),
            fg.opacity(if dark { 0.34 } else { 0.24 }),
            fg,
        ),
    };
    h_flex()
        .flex_shrink_0()
        .h(px(22.))
        .px(px(8.))
        .gap(px(5.))
        .items_center()
        .rounded_full()
        .border_1()
        .border_color(border)
        .bg(bg)
        .text_color(fg)
        .text_size(px(11.5))
        .font_weight(FontWeight::MEDIUM)
        .when(with_dot, |el| {
            el.child(
                div()
                    .size(px(5.5))
                    .flex_shrink_0()
                    .rounded_full()
                    .bg(dot_color),
            )
        })
        .child(label.into())
}

/// 紧凑语义徽章。中性态使用柔和底色与细边，其余色调使用低透明语义底托与微描边。
pub fn badge(label: impl Into<SharedString>, tone: Tone, cx: &App) -> Div {
    let t = cx.theme();
    let dark = t.is_dark();
    let fg = tone.color(cx);
    let (bg, border) = match tone {
        Tone::Neutral => (t.muted.opacity(0.75), t.border.opacity(0.45)),
        _ => (
            fg.opacity(if dark { 0.16 } else { 0.10 }),
            fg.opacity(if dark { 0.24 } else { 0.16 }),
        ),
    };
    h_flex()
        .flex_shrink_0()
        .h(px(20.))
        .px(px(7.))
        .items_center()
        .justify_center()
        .rounded(px(6.))
        .border_1()
        .border_color(border)
        .bg(bg)
        .text_color(fg)
        .text_size(px(11.))
        .font_weight(FontWeight::MEDIUM)
        .child(label.into())
}

/// 静音圆角计数徽标，用于目录与分组右侧数量。
pub fn count_badge(count: usize, cx: &App) -> Div {
    let t = cx.theme();
    div()
        .flex_shrink_0()
        .flex()
        .items_center()
        .justify_center()
        .h(px(18.))
        .min_w(px(18.))
        .px(px(5.5))
        .rounded_full()
        .border_1()
        .border_color(t.border.opacity(0.5))
        .bg(t.muted)
        .text_color(t.muted_foreground)
        .text_size(px(10.))
        .font_weight(FontWeight::MEDIUM)
        .text_center()
        .child(count.to_string())
}

/// 工具栏内分组之间的垂直细分隔线。
pub fn divider_v(cx: &App) -> Div {
    div()
        .w(px(1.))
        .h(px(16.))
        .mx(px(2.))
        .flex_shrink_0()
        .bg(cx.theme().border)
}

/// 侧栏或主面板底部操作条，统一使用上边框和轻量衬底。
pub fn footer_bar(cx: &App) -> Div {
    h_flex()
        .h(px(34.))
        .flex_shrink_0()
        .px_2()
        .gap_2()
        .items_center()
        .border_t_1()
        .border_color(cx.theme().border)
        .bg(cx.theme().muted.opacity(0.28))
}

/// 列表内分组标题行，替代沉重的二级工具栏嵌套。
pub fn section_header(title: impl Into<SharedString>, count: Option<usize>, cx: &App) -> Div {
    h_flex()
        .h(px(28.))
        .flex_shrink_0()
        .px_3()
        .gap_2()
        .items_center()
        .border_b_1()
        .border_color(cx.theme().border.opacity(0.65))
        .bg(cx.theme().muted.opacity(0.2))
        .text_size(px(11.))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(cx.theme().muted_foreground)
        .child(div().flex_1().min_w_0().truncate().child(title.into()))
        .when_some(count, |row, n| row.child(count_badge(n, cx)))
}

/// 底部或空态使用的键盘提示组合。
pub fn kbd_hint(keys: &'static str, caption: &'static str, cx: &App) -> Div {
    h_flex()
        .flex_shrink_0()
        .gap(px(4.))
        .items_center()
        .child(Kbd::label(keys))
        .when(!caption.is_empty(), |row| {
            row.child(
                div()
                    .text_size(px(11.))
                    .line_height(px(14.))
                    .text_color(cx.theme().muted_foreground)
                    .child(caption),
            )
        })
}

/// 克制的呼吸圆点，仅用于实时连接或待审批提醒，自动遵循系统减少动态效果设置。
pub fn pulse_dot(id: impl Into<ElementId>, color: Hsla) -> AnyElement {
    div()
        .size(px(6.))
        .flex_shrink_0()
        .rounded_full()
        .bg(color)
        .with_animation(
            id,
            Animation::new(Duration::from_millis(1600))
                .repeat()
                .with_easing(pulsating_between(0.42, 1.0)),
            |el, alpha| el.opacity(alpha),
        )
        .into_any_element()
}

/// 双层同心涟漪脉冲圆点（实心核心 + 外环平滑扩张淡出），用于通知胶囊与活跃告警。
pub fn pulse_ring(id: impl Into<ElementId>, color: Hsla) -> AnyElement {
    div()
        .relative()
        .size(px(10.))
        .flex_shrink_0()
        .flex()
        .items_center()
        .justify_center()
        .child(
            div().absolute().rounded_full().bg(color).with_animation(
                id,
                Animation::new(Duration::from_millis(1500))
                    .repeat()
                    .with_easing(ease_out_cubic),
                |el, t| {
                    let sz = 6.0 + 9.0 * t;
                    el.size(px(sz)).opacity((1.0 - t) * 0.55)
                },
            ),
        )
        .child(div().size(px(6.)).rounded_full().bg(color))
        .into_any_element()
}

/// 切换工作区或视图时的轻淡入上浮过渡（160ms，ease-out-cubic）。
pub fn enter_fade(id: impl Into<ElementId>, element: Div) -> AnyElement {
    EffectTransition::new(Duration::from_millis(160))
        .ease(ease_out_cubic)
        .slide_y(px(4.), px(0.))
        .fade(0.68, 1.0)
        .apply(element.relative(), id)
        .into_any_element()
}

/// 带方向记忆的空间切换过渡（170ms，ease-out-cubic）。`dir == 0` 时退化为轻量淡入上浮。
pub fn enter_directional(id: impl Into<ElementId>, dir: i8, element: Div) -> AnyElement {
    if dir == 0 {
        return enter_fade(id, element);
    }
    EffectTransition::new(Duration::from_millis(170))
        .ease(ease_out_cubic)
        .slide_x(px(14. * f32::from(dir.signum())), px(0.))
        .fade(0.65, 1.0)
        .apply(element.relative(), id)
        .into_any_element()
}

/// 纵向导航切换过渡（160ms，ease-out-cubic）。`dir == 0` 时退化为轻量淡入上浮。
pub fn enter_vertical(id: impl Into<ElementId>, dir: i8, element: Div) -> AnyElement {
    if dir == 0 {
        return enter_fade(id, element);
    }
    EffectTransition::new(Duration::from_millis(160))
        .ease(ease_out_cubic)
        .slide_y(px(8. * f32::from(dir.signum())), px(0.))
        .fade(0.68, 1.0)
        .apply(element.relative(), id)
        .into_any_element()
}

/// 条件工具栏或提示条展开时的微位移淡入（150ms，ease-out-cubic）。
pub fn enter_slide(id: impl Into<ElementId>, element: Div) -> AnyElement {
    EffectTransition::new(Duration::from_millis(150))
        .ease(ease_out_cubic)
        .slide_y(px(-6.), px(0.))
        .fade(0.0, 1.0)
        .apply(element.relative(), id)
        .into_any_element()
}

/// 连续物理弹簧插值（自动遵循系统减弱动态效果设置，快速连点可保持速度折返）。
pub fn spring_f32(
    id: impl Into<TransitionId>,
    target: f32,
    response_ms: u64,
    damping: f32,
    epsilon: f32,
    window: &mut Window,
    cx: &mut App,
) -> f32 {
    spring(
        id,
        target,
        Spring::new(Duration::from_millis(response_ms))
            .with_damping(damping)
            .with_epsilon(epsilon),
        window,
        cx,
    )
}

/// 对条件元素的进场与离场进行双向平滑采样（自动遵循减弱动态效果）。
pub fn presence(
    id: impl Into<TransitionId>,
    present: bool,
    duration_ms: u64,
    window: &mut Window,
    cx: &mut App,
) -> PresenceSample {
    Presence::new(id, present)
        .transition(Transition::new(Duration::from_millis(duration_ms)))
        .sample(window, cx)
}

/// 按归一化进度 `0.0..=1.0` 对子元素做实测高度裁剪展开/收起。
pub fn motion_reveal(id: impl Into<ElementId>, progress: f32, child: AnyElement) -> AnyElement {
    MotionReveal::new(id, progress, child).into_any_element()
}

/// 列表/卡片墙首屏轻量错峰入场（仅前 10 项生效，避免长列表开销与高频刷新抖动）。
pub fn stagger_enter(
    id: impl Into<ElementId>,
    index: usize,
    count: usize,
    element: Div,
) -> AnyElement {
    if index >= 10 {
        return element.into_any_element();
    }
    let delay =
        Stagger::new(Duration::from_millis(20), StaggerOrigin::First).delay(index, count.min(10));
    let base_ms = 180.0_f32;
    let delay_ms = delay.as_secs_f32() * 1000.0;
    let total_ms = base_ms + delay_ms;
    let anim = Animation::new(Duration::from_secs_f32(total_ms / 1000.0));
    element
        .relative()
        .with_animation(id, anim, move |el, t| {
            let linear = ((t * total_ms - delay_ms) / base_ms).clamp(0.0, 1.0);
            let p = ease_out_cubic(linear);
            el.opacity(p).top(px(6. * (1.0 - p)))
        })
        .into_any_element()
}

/// 列表异步读取时的温和骨架占位，避免白屏或突兀跳动。
pub fn skeleton_list(rows: usize, _cx: &App) -> Div {
    let widths = [0.68, 0.52, 0.82, 0.60, 0.74, 0.46];
    let mut list = v_flex().flex_1().min_h_0().p_3().gap_3();
    for i in 0..rows {
        let ratio = widths[i % widths.len()];
        list = list.child(
            h_flex()
                .gap_2()
                .items_center()
                .child(
                    Skeleton::new()
                        .size(px(16.))
                        .rounded(px(4.))
                        .flex_shrink_0(),
                )
                .child(
                    Skeleton::new()
                        .h(px(13.))
                        .w(relative(ratio))
                        .rounded(px(4.)),
                ),
        );
    }
    list
}

/// 休眠工作区标签唤醒时呈现的两栏结构骨架。
pub fn skeleton_workbench(cx: &App) -> Div {
    h_flex()
        .flex_1()
        .min_h_0()
        .w_full()
        .child(
            v_flex()
                .w(px(220.))
                .h_full()
                .flex_shrink_0()
                .border_r_1()
                .border_color(cx.theme().border)
                .child(skeleton_list(7, cx)),
        )
        .child(
            v_flex()
                .flex_1()
                .min_w_0()
                .h_full()
                .p_4()
                .gap_4()
                .child(Skeleton::new().h(px(22.)).w(relative(0.36)).rounded(px(6.)))
                .child(
                    h_flex()
                        .gap_2()
                        .child(Skeleton::new().h(px(18.)).w(px(64.)).rounded(px(5.)))
                        .child(Skeleton::new().h(px(18.)).w(px(56.)).rounded(px(5.)))
                        .child(Skeleton::new().h(px(18.)).w(px(72.)).rounded(px(5.))),
                )
                .child(skeleton_list(5, cx)),
        )
}

/// Kit 内置 24 单位、2 单位描边的 SVG，按 18 px 展示为 1.5 px 线条。
pub fn icon(name: &'static str) -> Icon {
    Icon::default()
        .path(format!("icons/{name}.svg"))
        .size(px(18.))
}

/// 右键与下拉菜单专用的紧凑图标（14 px），避免默认 18 px 图标造成菜单拥挤。
pub fn menu_icon(name: &'static str) -> Icon {
    Icon::default()
        .path(format!("icons/{name}.svg"))
        .size(px(14.))
}

/// 自研右侧悬浮抽屉（避开 `gpui-component::Sheet` 顶距遮挡与左侧滚动裁切问题）。
#[allow(clippy::too_many_arguments)]
pub fn right_drawer(
    title: impl Into<SharedString>,
    width: f32,
    progress: f32,
    body: AnyElement,
    on_close: impl Fn(&mut Window, &mut App) + 'static,
    cx: &App,
) -> AnyElement {
    let t = cx.theme();
    let dark = t.is_dark();
    let close_bg = std::rc::Rc::new(on_close);
    let close_btn = close_bg.clone();
    let p = progress.clamp(0.0, 1.0);
    let right_offset = -width * (1.0 - p);

    div()
        .id("gitspace-right-drawer-backdrop")
        .absolute()
        .top(px(38.))
        .left_0()
        .right_0()
        .bottom_0()
        .bg(black().opacity(0.18 * p))
        .on_mouse_down(MouseButton::Left, move |_, w, cx| {
            cx.stop_propagation();
            close_bg(w, cx);
        })
        .child(
            v_flex()
                .id("gitspace-right-drawer-panel")
                .absolute()
                .top_0()
                .bottom_0()
                .right(px(right_offset))
                .w(px(width))
                .max_w(relative(0.92))
                .overflow_hidden()
                .rounded_tl(px(12.))
                .border_t_1()
                .border_l_1()
                .border_color(if dark {
                    rgba(0xffffff22).into()
                } else {
                    t.border.opacity(0.95)
                })
                .bg(surface_bg(cx))
                .shadow_xl()
                .opacity(p)
                .on_mouse_down(MouseButton::Left, |_, _, cx| {
                    cx.stop_propagation();
                })
                .child(
                    h_flex()
                        .w_full()
                        .h(px(44.))
                        .flex_shrink_0()
                        .px_4()
                        .gap_2()
                        .items_center()
                        .border_b_1()
                        .border_color(t.border.opacity(0.72))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_sm()
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(t.foreground)
                                .child(title.into()),
                        )
                        .child(
                            Button::new("right-drawer-close")
                                .xsmall()
                                .ghost()
                                .icon(icon("x").size(px(14.)))
                                .tooltip("关闭抽屉   Esc")
                                .on_click(move |_, w, cx| close_btn(w, cx)),
                        ),
                )
                .child(
                    v_flex()
                        .id("right-drawer-scroll")
                        .flex_1()
                        .min_h_0()
                        .w_full()
                        .overflow_y_scroll()
                        .px_4()
                        .py_3()
                        .gap_3()
                        .child(body),
                ),
        )
        .into_any_element()
}

/// 已实现的视图共用导航和草稿保护；顶部 6 项共享一条物理弹簧滑动指示条。
pub fn rail(
    current: usize,
    available: bool,
    approvals: usize,
    switch: impl Fn(usize, &mut Window, &mut App) + 'static,
    window: &mut Window,
    cx: &mut App,
) -> Div {
    let (dark, active_bg, active_border, fg, muted_fg, link, list_hover, danger) = {
        let t = cx.theme();
        let dark = t.is_dark();
        let active_bg = elevated_tab_bg(cx);
        let active_border: Hsla = if dark {
            rgba(0xffffff1a).into()
        } else {
            t.border.opacity(0.82)
        };
        (
            dark,
            active_bg,
            active_border,
            t.foreground,
            t.muted_foreground,
            t.link,
            t.list_hover,
            t.danger,
        )
    };
    let active_shadow = vec![
        BoxShadow::new(
            px(0.),
            px(1.),
            if dark {
                rgba(0xffffff18).into()
            } else {
                rgba(0xffffffe0).into()
            },
        )
        .inset(),
        BoxShadow::new(
            px(0.),
            px(1.),
            black().opacity(if dark { 0.30 } else { 0.06 }),
        )
        .blur_radius(px(4.)),
    ];
    let switch = std::rc::Rc::new(switch);
    let mut rail = v_flex()
        .w(px(60.))
        .h_full()
        .min_h_0()
        .flex_shrink_0()
        .items_center()
        .gap_1();
    let mut top_group = v_flex().relative().w_full().items_center().gap_1();
    for (i, (name, glyph)) in [
        ("总览", "layout-grid"),
        ("需求", "list-checks"),
        ("Git", "git-branch"),
        ("运维", "server"),
        ("文档", "book-open"),
        ("MCP", "plug"),
    ]
    .into_iter()
    .enumerate()
    {
        let selected = i == current;
        let enabled = !selected && available;
        let switch = switch.clone();
        let show_pulse = i == 5 && approvals > 0;
        let active_sh = active_shadow.clone();
        top_group = top_group.child(
            v_flex()
                .id(("view", i))
                .relative()
                .items_center()
                .justify_center()
                .w(px(46.))
                .h(px(46.))
                .gap(px(3.))
                .rounded(px(10.))
                .border_1()
                .border_color(transparent_black())
                .text_size(px(11.))
                .text_color(muted_fg)
                .when(selected, |e| {
                    e.bg(active_bg)
                        .border_color(active_border)
                        .shadow(active_sh)
                        .text_color(fg)
                        .font_weight(FontWeight::SEMIBOLD)
                })
                .when(enabled, |e| {
                    e.cursor_pointer()
                        .hover(move |s| s.bg(list_hover.opacity(0.85)).text_color(fg))
                        .on_click(move |_, window, cx| switch(i, window, cx))
                })
                .when(!selected && !enabled, |e| e.opacity(0.62))
                .tooltip(move |window, cx| {
                    Tooltip::new(if selected || enabled {
                        if i == 0 {
                            "多仓空间总览   ⌘0".to_owned()
                        } else {
                            name.to_owned()
                        }
                    } else {
                        "请先完成登记或当前操作".to_owned()
                    })
                    .build(window, cx)
                })
                .when(show_pulse, |e| {
                    e.child(
                        div()
                            .absolute()
                            .top(px(6.))
                            .right(px(6.))
                            .child(pulse_dot("rail-mcp-pulse", danger)),
                    )
                })
                .child(
                    icon(glyph)
                        .size(px(17.))
                        .text_color(if selected { link } else { muted_fg }),
                )
                .child(name),
        );
    }
    if current <= 5 {
        let target_y = current as f32 * 50.0 + 14.0;
        let y = spring_f32("rail-glide-y", target_y, 260, 0.86, 0.4, window, cx);
        top_group = top_group.child(
            div()
                .absolute()
                .left(px(2.))
                .top(px(y))
                .w(px(3.))
                .h(px(18.))
                .rounded_full()
                .bg(link),
        );
    }
    let settings_selected = current == 6;
    let settings_enabled = !settings_selected && available;
    let bottom_group = v_flex()
        .relative()
        .w_full()
        .items_center()
        .mb_1p5()
        .when(settings_selected, |g| {
            g.child(
                div()
                    .absolute()
                    .left(px(2.))
                    .top_0()
                    .bottom_0()
                    .flex()
                    .items_center()
                    .child(div().w(px(3.)).rounded_full().bg(link).with_animation(
                        ("rail-pill", 6usize),
                        Animation::new(Duration::from_millis(150)).with_easing(ease_out_cubic),
                        |bar, p| bar.h(px(6. + 12. * p)).opacity(0.4 + 0.6 * p),
                    )),
            )
        })
        .child(
            v_flex()
                .id(("view", 6usize))
                .relative()
                .items_center()
                .justify_center()
                .w(px(46.))
                .h(px(46.))
                .gap(px(3.))
                .rounded(px(10.))
                .border_1()
                .border_color(transparent_black())
                .text_size(px(11.))
                .text_color(muted_fg)
                .when(settings_selected, |e| {
                    e.bg(active_bg)
                        .border_color(active_border)
                        .shadow(active_shadow)
                        .text_color(fg)
                        .font_weight(FontWeight::SEMIBOLD)
                })
                .when(settings_enabled, |e| {
                    e.cursor_pointer()
                        .hover(move |s| s.bg(list_hover.opacity(0.85)).text_color(fg))
                        .on_click(move |_, window, cx| switch(6, window, cx))
                })
                .when(!settings_selected && !settings_enabled, |e| e.opacity(0.62))
                .tooltip(move |window, cx| {
                    Tooltip::new(if settings_selected || settings_enabled {
                        "设置   ⌘,".to_owned()
                    } else {
                        "请先完成登记或当前操作".to_owned()
                    })
                    .build(window, cx)
                })
                .child(
                    icon("settings")
                        .size(px(17.))
                        .text_color(if settings_selected { link } else { muted_fg }),
                )
                .child("设置"),
        );
    rail = rail
        .child(top_group)
        .child(div().flex_1().min_h_0())
        .child(bottom_group);
    rail
}

/// 主画布面板：圆角、清晰实色底、微描边与轻量外投影。
pub fn panel(cx: &App) -> Div {
    let t = cx.theme();
    let dark = t.is_dark();
    v_flex()
        .h_full()
        .min_h_0()
        .min_w_0()
        .overflow_hidden()
        .rounded(px(12.))
        .border_1()
        .border_color(if dark {
            rgba(0xffffff16).into()
        } else {
            t.border.opacity(0.82)
        })
        .bg(panel_bg(cx))
        .shadow(vec![
            BoxShadow::new(
                px(0.),
                px(1.),
                black().opacity(if dark { 0.28 } else { 0.04 }),
            )
            .blur_radius(px(6.)),
        ])
}

/// 内部齐平无边框分栏容器，避免与 `h_resizable` / `v_resizable` 拖拽手柄叠加成双线。
pub fn pane(cx: &App) -> Div {
    v_flex()
        .flex_1()
        .min_w_0()
        .min_h_0()
        .h_full()
        .overflow_hidden()
        .bg(pane_bg(cx))
}

/// 根据文件路径扩展名返回已验证存在于 `gpui-kit-assets` 的 SVG 图标名。
pub fn file_icon(path: &std::path::Path) -> &'static str {
    let name = path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    if matches!(
        name.as_str(),
        "cargo.lock" | "pnpm-lock.yaml" | "package-lock.json" | "yarn.lock" | "go.sum"
    ) {
        return "file-cog";
    }
    if name.starts_with(".env") || name == "dockerfile" || name == "makefile" {
        return "file-cog";
    }
    let ext = path
        .extension()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    match ext.as_str() {
        "rs" | "java" | "kt" | "kts" | "ts" | "tsx" | "js" | "jsx" | "mjs" | "cjs" | "py"
        | "go" | "c" | "cc" | "cpp" | "h" | "hpp" | "sh" | "zsh" | "bash" | "vue" | "svelte"
        | "html" | "htm" | "css" | "scss" | "less" | "xml" | "gradle" | "groovy" | "swift" => {
            "file-code"
        }
        "sql" => "database",
        "json" | "jsonc" | "toml" | "yaml" | "yml" => "file-braces",
        "md" | "markdown" | "txt" | "rst" | "adoc" => "file-text",
        "lock" | "ini" | "cfg" | "conf" | "env" | "properties" => "file-cog",
        "png" | "jpg" | "jpeg" | "gif" | "svg" | "webp" | "ico" => "file-image",
        "zip" | "tar" | "gz" | "tgz" | "jar" | "war" => "file-archive",
        _ => "file",
    }
}

/// 根据文件路径渲染高辨识度的彩色文件类型微标或着色 SVG 图标（删除态固定为红色删除图标）。
pub fn file_type_icon(path: &std::path::Path, deleted: bool, cx: &App) -> AnyElement {
    let dark = cx.theme().is_dark();
    if deleted {
        return icon("file-minus")
            .size(px(15.))
            .flex_shrink_0()
            .text_color(cx.theme().danger)
            .into_any_element();
    }
    let name = path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    let ext = path
        .extension()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();

    let badge = |label: &'static str, light_rgb: u32, dark_rgb: u32| -> AnyElement {
        let color: Hsla = if dark {
            rgb(dark_rgb).into()
        } else {
            rgb(light_rgb).into()
        };
        let font_sz = if label.len() >= 3 { 7.5 } else { 8.5 };
        div()
            .flex_shrink_0()
            .w(px(16.))
            .h(px(16.))
            .rounded(px(4.))
            .bg(color.opacity(if dark { 0.18 } else { 0.11 }))
            .border_1()
            .border_color(color.opacity(if dark { 0.38 } else { 0.28 }))
            .text_color(color)
            .text_center()
            .line_height(px(14.))
            .font_family(cx.theme().mono_font_family.clone())
            .text_size(px(font_sz))
            .font_weight(FontWeight::BOLD)
            .child(label)
            .into_any_element()
    };

    let tinted_svg = |glyph: &'static str, light_rgb: u32, dark_rgb: u32| -> AnyElement {
        let color: Hsla = if dark {
            rgb(dark_rgb).into()
        } else {
            rgb(light_rgb).into()
        };
        icon(glyph)
            .size(px(15.))
            .flex_shrink_0()
            .text_color(color)
            .into_any_element()
    };

    match name.as_str() {
        "dockerfile" | "containerfile" => return badge("DK", 0x0284c7, 0x38bdf8),
        "makefile" => return badge("MK", 0x475569, 0x94a3b8),
        "pom.xml" => return badge("POM", 0xc2410c, 0xfb923c),
        "package.json" => return badge("JS", 0xb45309, 0xfbbf24),
        "cargo.toml" => return badge("RS", 0xb45309, 0xfb923c),
        "build.gradle" | "build.gradle.kts" | "settings.gradle" | "settings.gradle.kts" => {
            return badge("GR", 0x0f766e, 0x2dd4bf);
        }
        "cargo.lock" | "pnpm-lock.yaml" | "package-lock.json" | "yarn.lock" | "go.sum" => {
            return tinted_svg("file-cog", 0x64748b, 0x94a3b8);
        }
        ".gitignore" | ".gitattributes" => return tinted_svg("file-cog", 0xc2410c, 0xfb923c),
        _ if name.starts_with(".env") => return badge("ENV", 0x4f46e5, 0x818cf8),
        _ if name.starts_with("dockerfile.") => return badge("DK", 0x0284c7, 0x38bdf8),
        _ => {}
    }

    match ext.as_str() {
        "java" => badge("JV", 0xc2410c, 0xfb923c),
        "kt" | "kts" => badge("KT", 0x7c3aed, 0xa78bfa),
        "groovy" | "gradle" => badge("GR", 0x0f766e, 0x2dd4bf),
        "vue" => badge("V", 0x15803d, 0x4ade80),
        "svelte" => badge("SV", 0xea580c, 0xfb923c),
        "ts" | "mts" | "cts" => badge("TS", 0x1d4ed8, 0x60a5fa),
        "tsx" => badge("TX", 0x0369a1, 0x38bdf8),
        "js" | "mjs" | "cjs" => badge("JS", 0xa16207, 0xfacc15),
        "jsx" => badge("JX", 0x0284c7, 0x38bdf8),
        "rs" => badge("RS", 0xb45309, 0xfb923c),
        "go" => badge("GO", 0x0e7490, 0x22d3ee),
        "py" | "pyi" => badge("PY", 0x4338ca, 0x818cf8),
        "c" | "h" => badge("C", 0x4338ca, 0x818cf8),
        "cc" | "cpp" | "cxx" | "hpp" => badge("C+", 0x3730a3, 0x818cf8),
        "swift" => badge("SW", 0xea580c, 0xfb923c),
        "xml" | "xsd" | "xsl" => badge("XML", 0xc2410c, 0xfb923c),
        "json" | "jsonc" | "json5" => badge("{}", 0xb45309, 0xfbbf24),
        "yml" | "yaml" => badge("YML", 0xbe123c, 0xfb7185),
        "toml" => badge("TML", 0x6d28d9, 0xa78bfa),
        "md" | "markdown" | "mdx" => badge("MD", 0x4f46e5, 0x818cf8),
        "html" | "htm" => badge("HTM", 0xea580c, 0xfb923c),
        "css" => badge("CSS", 0x1d4ed8, 0x60a5fa),
        "scss" | "sass" | "less" => badge("CSS", 0xbe185d, 0xf472b6),
        "sh" | "zsh" | "bash" | "fish" => badge("SH", 0x15803d, 0x4ade80),
        "properties" | "ini" | "cfg" | "conf" => badge("CFG", 0x475569, 0x94a3b8),
        "sql" => tinted_svg("database", 0x0e7490, 0x22d3ee),
        "png" | "jpg" | "jpeg" | "gif" | "svg" | "webp" | "ico" | "bmp" => {
            tinted_svg("file-image", 0x7c3aed, 0xc084fc)
        }
        "zip" | "tar" | "gz" | "tgz" | "bz2" | "xz" | "jar" | "war" | "7z" => {
            tinted_svg("file-archive", 0xb45309, 0xfbbf24)
        }
        "lock" => tinted_svg("file-cog", 0x64748b, 0x94a3b8),
        "txt" | "log" | "csv" | "rst" | "adoc" => tinted_svg("file-text", 0x64748b, 0x94a3b8),
        _ => icon("file")
            .size(px(15.))
            .flex_shrink_0()
            .text_color(cx.theme().muted_foreground)
            .into_any_element(),
    }
}

/// 返回树/列表/提交行选中态的主题强调色（随当前内置主题自适应）。
pub fn selection_accent(cx: &App) -> Hsla {
    cx.theme().list_active_border
}

/// 具有高辨识度选中态（原生蓝左侧 3px 动态高亮条 + 柔和底色与描边）的树/列表行容器。
pub fn selectable_row(id: impl Into<ElementId>, selected: bool, cx: &App) -> Stateful<Div> {
    let dark = cx.theme().is_dark();
    let accent = selection_accent(cx);
    let id = id.into();
    let bar_id = ElementId::NamedChild(id.clone().into(), "bar".into());
    h_flex()
        .id(id)
        .relative()
        .w_full()
        .h(px(30.))
        .px_2()
        .gap_1p5()
        .rounded(px(6.))
        .border_1()
        .cursor_pointer()
        .when(selected, |e| {
            e.bg(accent.opacity(if dark { 0.22 } else { 0.13 }))
                .border_color(accent.opacity(if dark { 0.45 } else { 0.34 }))
                .child(
                    div()
                        .absolute()
                        .left_0()
                        .w(px(3.))
                        .rounded_r(px(2.))
                        .bg(accent)
                        .with_animation(
                            bar_id,
                            Animation::new(Duration::from_millis(140)).with_easing(ease_out_cubic),
                            |bar, t| bar.h(px(6. + 16. * t)).opacity(0.45 + 0.55 * t),
                        ),
                )
        })
        .when(!selected, |e| {
            e.border_color(transparent_black())
                .hover(|s| s.bg(cx.theme().list_hover))
        })
}

/// 紧凑分段控件外托，呈现 macOS / GeeTree 风格的互斥视图切换。
pub fn segmented_wrap(cx: &App) -> Div {
    h_flex()
        .flex_shrink_0()
        .items_center()
        .p(px(2.5))
        .gap(px(2.))
        .rounded(px(8.))
        .bg(cx.theme().muted.opacity(0.72))
        .border_1()
        .border_color(cx.theme().border.opacity(0.5))
}

/// 紧凑分段控件单项。选中项使用主题浮层背景托起并附带顶部内高光与轻阴影，未选中项仅在悬停时轻高亮。
pub fn segmented_item(id: impl Into<ElementId>, active: bool, cx: &App) -> Stateful<Div> {
    let t = cx.theme();
    let dark = t.is_dark();
    h_flex()
        .id(id)
        .flex_shrink_0()
        .h(px(23.))
        .px_2p5()
        .gap_1()
        .items_center()
        .rounded(px(6.))
        .text_xs()
        .when(active, |e| {
            e.bg(t.popover)
                .border_1()
                .border_color(if dark {
                    rgba(0xffffff1a).into()
                } else {
                    t.border.opacity(0.8)
                })
                .shadow(vec![
                    BoxShadow::new(
                        px(0.),
                        px(1.),
                        if dark {
                            rgba(0xffffff14).into()
                        } else {
                            rgba(0xffffffe0).into()
                        },
                    )
                    .inset(),
                    BoxShadow::new(
                        px(0.),
                        px(1.),
                        black().opacity(if dark { 0.25 } else { 0.05 }),
                    )
                    .blur_radius(px(3.)),
                ])
                .text_color(t.foreground)
                .font_weight(FontWeight::MEDIUM)
        })
        .when(!active, |e| {
            e.cursor_pointer()
                .text_color(t.muted_foreground)
                .hover(|s| s.bg(t.background.opacity(0.55)))
        })
}

/// 每栏固定标题基线，把当前对象和主操作留在一行。
pub fn toolbar(cx: &App) -> Div {
    h_flex()
        .h(px(38.))
        .flex_shrink_0()
        .items_center()
        .px_3()
        .gap_2()
        .border_b_1()
        .border_color(cx.theme().border)
}

/// 标题与右侧操作之间的弹性留白。
pub fn title(label: impl Into<SharedString>) -> Div {
    div()
        .flex_1()
        .min_w_0()
        .truncate()
        .font_weight(FontWeight::SEMIBOLD)
        .child(label.into())
}

/// 所有表格共用悬停、选中和键盘焦点表现。
pub fn row(id: impl Into<ElementId>, selected: bool, focused: bool, cx: &App) -> Stateful<Div> {
    h_flex()
        .id(id)
        .w_full()
        .h(px(34.))
        .px_2()
        .gap_2()
        .rounded(px(6.))
        .border_1()
        .border_color(transparent_black())
        .cursor_pointer()
        .when(selected, |e| e.bg(cx.theme().list_active))
        .when(!selected, |e| e.hover(|s| s.bg(cx.theme().list_hover)))
        .when(focused, |e| e.border_color(cx.theme().ring))
}

/// 工具按钮只用一处可点击入口，并提供可访问名称。
pub fn tool(id: &'static str, glyph: &'static str, hint: &'static str) -> Button {
    Button::new(id)
        .ghost()
        .small()
        .icon(icon(glyph))
        .tooltip(hint)
        .accessibility_label(hint)
}

/// 胶囊的激活态与普通态使用同一套语义色。
pub fn pill(id: impl Into<ElementId>, text: String, active: bool) -> Button {
    let button = Button::new(id).small().rounded(px(14.)).label(text);
    if active {
        button.primary()
    } else {
        button.outline()
    }
}

/// 空状态只写事实和下一步，图标包裹在柔和圆徽中以增强层次。
pub fn empty(glyph: &'static str, label: &'static str, note: &'static str, cx: &App) -> Div {
    v_flex()
        .flex_1()
        .min_h_0()
        .items_center()
        .justify_center()
        .gap_2()
        .px_4()
        .text_color(cx.theme().muted_foreground)
        .child(
            div()
                .flex()
                .items_center()
                .justify_center()
                .size(px(40.))
                .rounded_full()
                .bg(cx.theme().muted.opacity(0.65))
                .border_1()
                .border_color(cx.theme().border.opacity(0.6))
                .child(icon(glyph).size(px(18.))),
        )
        .child(
            div()
                .text_sm()
                .font_weight(FontWeight::MEDIUM)
                .text_color(cx.theme().foreground)
                .child(label),
        )
        .child(div().max_w(px(360.)).text_xs().text_center().child(note))
}

/// 文字仅在行内截断，悬停可见原文。
pub fn text(id: impl Into<ElementId>, value: String) -> Stateful<Div> {
    div()
        .id(id)
        .min_w_0()
        .flex_1()
        .truncate()
        .child(value.clone())
        .tooltip(move |window, cx| Tooltip::new(value.clone()).build(window, cx))
}

/// 判断字段值是否为路径、标识符或摘要等适合等宽显示的文本。
fn is_mono_value(value: &str) -> bool {
    value.starts_with('/')
        || value.contains("::")
        || (value.len() >= 16 && value.chars().all(|c| c.is_ascii_hexdigit()))
}

/// 路径、证据及错误均可复制原值。ID 由所属详情面板按行提供。
pub fn field(index: usize, label: &str, value: String, cx: &App) -> Div {
    let mono = is_mono_value(&value);
    v_flex()
        .flex_shrink_0()
        .gap_1()
        .px_3()
        .py_1()
        .child(
            div()
                .text_xs()
                .font_weight(FontWeight::MEDIUM)
                .text_color(cx.theme().muted_foreground)
                .child(label.to_owned()),
        )
        .child(
            h_flex()
                .gap_1()
                .items_center()
                .child(
                    text(("value", index), value.clone())
                        .text_xs()
                        .when(mono, |el| {
                            el.font_family(cx.theme().mono_font_family.clone())
                        }),
                )
                .child(
                    Clipboard::new(("copy", index))
                        .value(value)
                        .tooltip("复制全文"),
                ),
        )
}

/// 底部行内轻提示，用于表单或列表内的局部错误展示。
pub fn feedback(message: String, error: bool, cx: &App) -> Div {
    h_flex()
        .h(px(28.))
        .flex_shrink_0()
        .pl(px(68.))
        .pr_2()
        .gap_2()
        .items_center()
        .text_xs()
        .text_color(if error {
            cx.theme().danger
        } else {
            cx.theme().muted_foreground
        })
        .when(error, |bar| bar.child(icon("circle-alert").size(px(14.))))
        .child(text("feedback", message.clone()))
        .when(error, |bar| {
            bar.child(
                Clipboard::new("copy-error")
                    .value(message)
                    .tooltip("复制错误信息"),
            )
        })
}

/// 底部状态栏可交互微胶囊按钮，用于显示实时状态、主题名或跳转入口。
pub fn status_chip(
    id: impl Into<ElementId>,
    glyph: &'static str,
    label: impl Into<SharedString>,
    tone: Option<Tone>,
    cx: &App,
) -> Stateful<Div> {
    let t = cx.theme();
    let fg = tone.map_or(t.muted_foreground, |tn| tn.color(cx));
    h_flex()
        .id(id)
        .flex_shrink_0()
        .h(px(20.))
        .px_1p5()
        .gap_1()
        .items_center()
        .rounded(px(4.))
        .text_size(px(11.))
        .text_color(fg)
        .cursor_pointer()
        .hover(|s| s.bg(t.list_hover).text_color(t.foreground))
        .child(icon(glyph).size(px(11.5)).flex_shrink_0().text_color(fg))
        .child(label.into())
}

/// 底部状态栏可点击快捷键动作按钮（键帽 + 说明）。
pub fn status_action(
    id: impl Into<ElementId>,
    keys: &'static str,
    caption: &'static str,
    cx: &App,
) -> Stateful<Div> {
    let t = cx.theme();
    h_flex()
        .id(id)
        .flex_shrink_0()
        .h(px(20.))
        .px_1()
        .gap(px(4.))
        .items_center()
        .rounded(px(4.))
        .cursor_pointer()
        .hover(|s| s.bg(t.list_hover))
        .child(Kbd::label(keys))
        .child(
            div()
                .text_size(px(11.))
                .line_height(px(14.))
                .text_color(t.muted_foreground)
                .child(caption),
        )
}

/// 窗口底部状态栏，采用实色三区全宽布局：左侧结构化上下文、中部实时遥测与主题、右侧工具与可点击快捷操作。
pub fn status_bar(
    left_context: AnyElement,
    center_items: Vec<AnyElement>,
    right_extras: Vec<AnyElement>,
    right_actions: Vec<AnyElement>,
    cx: &App,
) -> Div {
    let t = cx.theme();
    let has_center = !center_items.is_empty();
    let has_right_tools = !right_extras.is_empty();
    let has_right_actions = !right_actions.is_empty();
    h_flex()
        .h(px(28.))
        .w_full()
        .flex_shrink_0()
        .px_3()
        .gap_2()
        .items_center()
        .border_t_1()
        .border_color(t.border.opacity(0.55))
        .bg(t.status_bar)
        .text_size(px(11.))
        .text_color(t.muted_foreground)
        .child(
            h_flex()
                .flex_1()
                .min_w_0()
                .gap_1p5()
                .items_center()
                .overflow_hidden()
                .child(left_context),
        )
        .when(has_center, |row| {
            row.child(
                h_flex()
                    .flex_shrink_0()
                    .gap_1()
                    .items_center()
                    .children(center_items),
            )
        })
        .child(
            h_flex()
                .when(has_center, |row| row.flex_1().min_w_0())
                .when(!has_center, |row| row.flex_shrink_0())
                .justify_end()
                .gap_1p5()
                .items_center()
                .children(right_extras)
                .when(has_right_tools && has_right_actions, |bar| {
                    bar.child(
                        div()
                            .w(px(1.))
                            .h(px(12.))
                            .mx(px(2.))
                            .flex_shrink_0()
                            .bg(t.border.opacity(0.8)),
                    )
                })
                .children(right_actions),
        )
}

/// 统一确认弹窗内的圆角描边键值信息卡片。
pub fn dialog_kv_card(rows: &[(&'static str, String)], mono_value: bool, cx: &App) -> Div {
    let t = cx.theme();
    let mut card = v_flex()
        .w_full()
        .flex_shrink_0()
        .rounded_md()
        .border_1()
        .border_color(t.border)
        .bg(t.muted.opacity(0.18))
        .overflow_hidden();
    for (i, (key, value)) in rows.iter().enumerate() {
        let mut val_el = div()
            .flex_1()
            .min_w_0()
            .text_xs()
            .line_height(px(17.))
            .text_color(t.foreground)
            .whitespace_normal();
        if mono_value {
            val_el = val_el.font_family(t.mono_font_family.clone());
        }
        card = card.child(
            h_flex()
                .w_full()
                .px_3()
                .py_1p5()
                .gap_3()
                .items_start()
                .when(i > 0, |r| {
                    r.border_t_1().border_color(t.border.opacity(0.6))
                })
                .child(
                    div()
                        .w(px(84.))
                        .flex_shrink_0()
                        .text_xs()
                        .line_height(px(17.))
                        .text_color(t.muted_foreground)
                        .child(*key),
                )
                .child(val_el.child(value.clone())),
        );
    }
    card
}

/// 统一确认弹窗内的语义提示或警示条。
pub fn dialog_notice(
    icon_name: &'static str,
    text: impl Into<SharedString>,
    tone: Tone,
    cx: &App,
) -> Div {
    let t = cx.theme();
    let (fg, bg, border) = match tone {
        Tone::Danger => (t.danger, t.danger.opacity(0.08), t.danger.opacity(0.35)),
        Tone::Warning => (t.warning, t.warning.opacity(0.08), t.warning.opacity(0.35)),
        Tone::Success => (t.success, t.success.opacity(0.08), t.success.opacity(0.32)),
        Tone::Primary => (t.link, t.link.opacity(0.08), t.link.opacity(0.3)),
        Tone::Neutral => (
            t.muted_foreground,
            t.muted.opacity(0.22),
            t.border.opacity(0.75),
        ),
    };
    let text_color = if tone == Tone::Neutral {
        t.muted_foreground
    } else {
        fg
    };
    h_flex()
        .w_full()
        .flex_shrink_0()
        .rounded_md()
        .border_1()
        .border_color(border)
        .bg(bg)
        .px_3()
        .py_2()
        .gap_2()
        .items_start()
        .child(
            icon(icon_name)
                .size(px(14.))
                .mt(px(2.))
                .flex_shrink_0()
                .text_color(fg),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .text_xs()
                .line_height(px(18.))
                .text_color(text_color)
                .whitespace_normal()
                .child(text.into()),
        )
}

/// 判断纵向滚动容器当前是否位于底部附近（用于自动跟随日志时尊重用户手动上滚）。
pub(crate) fn is_scroll_near_bottom(handle: &ScrollHandle) -> bool {
    let max_y = f32::from(handle.max_offset().y);
    if max_y <= 1.0 {
        return true;
    }
    let cur_y = -f32::from(handle.offset().y);
    (max_y - cur_y) <= 36.0
}

/// 包装日志滚动区域并叠加右侧常显纵向滑动块（调用方须对内容设置 `.track_scroll(handle).pr(px(16.))`）。
pub(crate) fn log_scroll_box(
    scrollbar_id: impl Into<ElementId>,
    scroll_handle: &ScrollHandle,
    scroll_content: impl IntoElement,
) -> Div {
    div()
        .relative()
        .flex_1()
        .min_h_0()
        .w_full()
        .child(scroll_content)
        .child(
            div().absolute().inset_0().child(
                Scrollbar::vertical(scroll_handle)
                    .id(scrollbar_id)
                    .mode(ScrollbarMode::Always)
                    .viewport_from_layout(),
            ),
        )
}

/// 统一确认弹窗内的圆角可滚动内容卡片（外层普通块容器 + 内层纵向内容，避免 flex 压缩导致无法滑动）。
pub fn dialog_scroll_card(
    id: &'static str,
    max_h: Pixels,
    content: Div,
    cx: &App,
) -> Stateful<Div> {
    let t = cx.theme();
    div()
        .id(id)
        .w_full()
        .flex_shrink_0()
        .max_h(max_h)
        .overflow_y_scroll()
        .rounded_md()
        .border_1()
        .border_color(t.border)
        .bg(t.background)
        .child(content.w_full().p_2p5())
}

/// 统一确认弹窗内默认折叠的技术核对与审计指纹卡片。
pub fn dialog_fingerprint_toggle(
    id: &'static str,
    label: &'static str,
    show: Entity<bool>,
    fields: Vec<(usize, &'static str, String)>,
    lines: Vec<String>,
    cx: &App,
) -> Div {
    let t = cx.theme();
    let expanded = *show.read(cx);
    let show_btn = show;
    let mut card = v_flex()
        .w_full()
        .flex_shrink_0()
        .rounded_md()
        .border_1()
        .border_color(t.border.opacity(0.75))
        .overflow_hidden()
        .child(
            h_flex()
                .id(id)
                .w_full()
                .h(px(30.))
                .px_3()
                .gap_1p5()
                .items_center()
                .bg(t.muted.opacity(0.2))
                .cursor_pointer()
                .hover(|s| s.bg(t.muted.opacity(0.35)))
                .on_click(move |_, w, cx| {
                    show_btn.update(cx, |open, cx| {
                        *open = !*open;
                        cx.notify();
                    });
                    w.refresh();
                })
                .child(
                    icon(if expanded {
                        "chevron-down"
                    } else {
                        "chevron-right"
                    })
                    .size(px(12.))
                    .text_color(t.muted_foreground),
                )
                .child(div().text_xs().text_color(t.muted_foreground).child(label)),
        );
    if expanded {
        let mut body = v_flex()
            .w_full()
            .p_2()
            .gap_1()
            .border_t_1()
            .border_color(t.border.opacity(0.6))
            .bg(t.background);
        for line in lines {
            body = body.child(
                div()
                    .px_2()
                    .text_xs()
                    .font_family(t.mono_font_family.clone())
                    .text_color(t.muted_foreground)
                    .whitespace_normal()
                    .child(line),
            );
        }
        for (i, k, v) in fields {
            body = body.child(field(i, k, v, cx));
        }
        card = card.child(enter_slide(SharedString::from(format!("{id}-body")), body));
    }
    card
}

/// 紧凑内联多选业务标签下拉筛选控件（与状态筛选按钮同行展示，点击复选行保持浮层展开）。
#[allow(clippy::too_many_arguments)]
pub fn tag_filter_inline(
    id_prefix: &'static str,
    disabled: bool,
    available_tags: &[(String, usize)],
    selected_keys: &BTreeSet<String>,
    match_all: bool,
    read_state: impl Fn(&App) -> (Vec<(String, usize)>, BTreeSet<String>, bool) + 'static,
    on_toggle: impl Fn(String, &mut Window, &mut App) + 'static,
    on_clear: impl Fn(&mut Window, &mut App) + 'static,
    on_toggle_mode: impl Fn(&mut Window, &mut App) + 'static,
    _cx: &App,
) -> Div {
    let selected_names: Vec<&str> = available_tags
        .iter()
        .filter(|(t, _)| selected_keys.contains(&t.to_lowercase()))
        .map(|(t, _)| t.as_str())
        .collect();
    let label = match selected_names.len() {
        0 => "标签".to_owned(),
        1 if selected_names[0].chars().count() <= 4 => selected_names[0].to_owned(),
        n => format!("标签 {n}"),
    };
    let tooltip_text = if selected_names.is_empty() {
        "按业务标签筛选（多选）".to_owned()
    } else {
        let mode = if match_all {
            "匹配全部"
        } else {
            "匹配任一"
        };
        format!("已选标签（{mode}）：{}", selected_names.join("、"))
    };
    let has_selected = !selected_keys.is_empty();
    let read_state = Rc::new(read_state);
    let on_toggle = Rc::new(on_toggle);
    let on_clear_pop = Rc::new(on_clear);
    let on_clear_bar = on_clear_pop.clone();
    let on_toggle_mode = Rc::new(on_toggle_mode);

    let mut trigger = Button::new(SharedString::from(format!("{id_prefix}-trigger")))
        .xsmall()
        .disabled(disabled)
        .icon(icon("tag").size(px(11.)))
        .label(label)
        .tooltip(tooltip_text)
        .child(icon("chevron-down").size(px(10.)));
    trigger = if has_selected {
        trigger.primary()
    } else {
        trigger.outline()
    };

    let pop = Popover::new(SharedString::from(format!("{id_prefix}-popover")))
        .anchor(Anchor::TopLeft)
        .trigger(trigger)
        .content(move |_, _, cx| {
            let (tags, selected, all_mode) = read_state(cx);
            let sel_count = selected.len();
            let toggle_mode = on_toggle_mode.clone();
            let clear_cb = on_clear_pop.clone();
            let mut header = h_flex()
                .w_full()
                .pb_1p5()
                .gap_1p5()
                .items_center()
                .border_b_1()
                .border_color(cx.theme().border.opacity(0.65))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_xs()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(cx.theme().muted_foreground)
                        .child("按标签筛选（多选）"),
                );
            if sel_count >= 2 {
                header = header.child(
                    Button::new(SharedString::from(format!("{id_prefix}-match-mode")))
                        .xsmall()
                        .ghost()
                        .label(if all_mode {
                            "匹配全部"
                        } else {
                            "匹配任一"
                        })
                        .on_click(cx.listener(move |_, _, w, cx| {
                            toggle_mode(w, cx);
                            cx.notify();
                        })),
                );
            }
            if sel_count > 0 {
                header = header.child(
                    Button::new(SharedString::from(format!("{id_prefix}-pop-clear")))
                        .xsmall()
                        .ghost()
                        .label("清空")
                        .on_click(cx.listener(move |_, _, w, cx| {
                            clear_cb(w, cx);
                            cx.notify();
                        })),
                );
            }
            let accent = selection_accent(cx);
            let mut list = v_flex()
                .id(SharedString::from(format!("{id_prefix}-list")))
                .w_full()
                .max_h(px(260.))
                .overflow_y_scroll()
                .gap(px(2.));
            for (idx, (tag, count)) in tags.into_iter().enumerate() {
                let key = tag.to_lowercase();
                let checked = selected.contains(&key);
                let toggle_cb = on_toggle.clone();
                let row_key = key;
                list = list.child(
                    h_flex()
                        .id(SharedString::from(format!("{id_prefix}-opt-{idx}")))
                        .w_full()
                        .h(px(26.))
                        .px_2()
                        .gap_2()
                        .items_center()
                        .rounded(px(5.))
                        .cursor_pointer()
                        .when(checked, |r| r.bg(cx.theme().list_active))
                        .when(!checked, |r| r.hover(|s| s.bg(cx.theme().list_hover)))
                        .on_mouse_down(MouseButton::Left, |_, _, cx| {
                            cx.stop_propagation();
                        })
                        .on_click(cx.listener(move |_, _, w, cx| {
                            toggle_cb(row_key.clone(), w, cx);
                            cx.notify();
                        }))
                        .child(
                            div()
                                .size(px(14.))
                                .flex_shrink_0()
                                .flex()
                                .items_center()
                                .justify_center()
                                .rounded(px(3.))
                                .border_1()
                                .when(checked, |box_el| {
                                    box_el.bg(accent).border_color(accent).child(
                                        icon("check").size(px(10.)).text_color(rgb(0xffffff)),
                                    )
                                })
                                .when(!checked, |box_el| box_el.border_color(cx.theme().border)),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_xs()
                                .when(checked, |el| el.font_weight(FontWeight::MEDIUM))
                                .text_color(cx.theme().foreground)
                                .child(tag),
                        )
                        .child(count_badge(count, cx)),
                );
            }
            v_flex().w(px(248.)).gap_1p5().child(header).child(list)
        });

    h_flex()
        .flex_shrink_0()
        .items_center()
        .gap(px(2.))
        .child(pop)
        .when(has_selected, |row| {
            row.child(
                Button::new(SharedString::from(format!("{id_prefix}-clear")))
                    .xsmall()
                    .ghost()
                    .disabled(disabled)
                    .icon(icon("x").size(px(10.)))
                    .tooltip("清空标签筛选")
                    .on_click(move |_, w, cx| on_clear_bar(w, cx)),
            )
        })
}

#[cfg(test)]
mod tests {
    use super::{Hsla, island_width_px, mix_hsla, rgb, set_island_width};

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
    fn island_width_presets_map_to_refined_widths() {
        set_island_width("compact");
        assert_eq!(island_width_px(), 176.0);
        set_island_width("wide");
        assert_eq!(island_width_px(), 256.0);
        set_island_width("standard");
        assert_eq!(island_width_px(), 212.0);
        set_island_width("unknown");
        assert_eq!(island_width_px(), 212.0);
    }
}
