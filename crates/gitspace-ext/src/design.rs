//! GitSpace Calm Native Design System — macOS Precision + Linear Clarity.
//!
//! Prioritizes quiet visual hierarchy, zero idle GPU redraws (no continuous idle
//! animations), crisp 1px hairlines, compact 24px toolbar density, and pixel-aligned
//! dropdown menu anchors that blend seamlessly into GitComet's Light & Dark themes.

use std::cell::RefCell;
use std::rc::Rc;
use std::time::Duration;

use gitcomet_ui_kit::components::{ResizeGripAxis, resize_grip};
use gitcomet_ui_kit::gpui::prelude::*;
use gitcomet_ui_kit::gpui::{
    Animation, AnimationExt, AnyElement, Bounds, BoxShadow, ClickEvent, ColorExt, Context,
    CursorStyle, Div, DragMoveEvent, DragMoveRefresh, ElementId, FontWeight, MouseButton,
    MouseDownEvent, Pixels, Point, Rgba, SharedString, Stateful, Window, div, linear_color_stop,
    linear_gradient, point, px,
};
use gitcomet_ui_kit::icons::{svg_icon, svg_spinner};
use gitcomet_ui_kit::theme::{AppTheme, StatusColorSet};
use gitcomet_ui_kit::tooltip::GitCometTooltipExt as _;
use gitcomet_ui_kit::ui_scale::UiScale;
use gitspace_review::ReviewBucket;
use gitspace_workspace::LayoutPreferences;

/// Anchor point directly below a clicked button's bounds for `WindowHost::open_menu` / `open_popover`.
pub fn anchor_below(bounds: Bounds<Pixels>) -> Point<Pixels> {
    point(bounds.left(), bounds.bottom() + px(4.0))
}

/// Subtle hairline shadow reserved only for floating composers or primary elevated cards.
pub fn subtle_shadow(theme: AppTheme) -> Vec<BoxShadow> {
    let alpha = if theme.is_dark { 0.28 } else { 0.06 };
    vec![BoxShadow {
        color: theme.colors.shadow.opacity(alpha).into(),
        offset: point(px(0.0), px(3.0)),
        blur_radius: px(10.0),
        spread_radius: px(-1.0),
        inset: false,
    }]
}

/// Subtle accent halo reserved for active inline annotation composer.
pub fn accent_glow(color: Rgba, theme: AppTheme) -> Vec<BoxShadow> {
    let alpha = if theme.is_dark { 0.26 } else { 0.14 };
    vec![BoxShadow {
        color: color.opacity(alpha).into(),
        offset: point(px(0.0), px(2.0)),
        blur_radius: px(10.0),
        spread_radius: px(0.0),
        inset: false,
    }]
}

/// Crisp progress bar fill gradient from brand accent to emerald success.
pub fn progress_gradient(theme: AppTheme) -> gitcomet_ui_kit::gpui::Background {
    linear_gradient(
        90.0,
        linear_color_stop(theme.colors.accent.solid, 0.0),
        linear_color_stop(theme.colors.status.success.foreground, 1.0),
    )
}

/// Quiet flat surface card (1px subtle stroke, zero heavy drop-shadow clutter).
pub fn flat_card(theme: AppTheme) -> Div {
    div()
        .p_3()
        .rounded(px(8.0))
        .border_1()
        .border_color(theme.colors.stroke.subtle)
        .bg(theme.colors.surface.raised)
        .flex()
        .flex_col()
        .gap_2()
}

/// Elevated floating card (for inline annotation composer or focal dialog blocks).
pub fn elevated_card(theme: AppTheme) -> Div {
    flat_card(theme)
        .rounded(px(10.0))
        .shadow(subtle_shadow(theme))
}

/// Quiet 1px vertical separator between toolbar control groups.
pub fn toolbar_divider(theme: AppTheme) -> Div {
    div()
        .w(px(1.0))
        .h(px(14.0))
        .mx(px(2.0))
        .flex_shrink_0()
        .bg(theme.colors.stroke.subtle)
}

/// Calm static status indicator dot (zero idle CPU/GPU redraw cost).
pub fn status_dot(color: Rgba, size: f32) -> Div {
    div()
        .w(px(size))
        .h(px(size))
        .rounded(px(999.0))
        .flex_shrink_0()
        .bg(color)
}

/// Live spinning indicator ONLY shown while an async task is actively running.
pub fn busy_spinner(id: impl Into<ElementId>, color: Rgba, size: f32) -> AnyElement {
    svg_spinner(id, color, px(size)).into_any_element()
}

/// Smooth one-shot 160ms cubic-out reveal for drawers and panels.
pub fn smooth_enter(id: impl Into<ElementId>, content: Div) -> AnyElement {
    content
        .with_animation(
            id,
            Animation::new(Duration::from_millis(160)).with_max_fps(60.0),
            |el, delta| {
                let ease = 1.0 - (1.0 - delta).powi(3);
                el.opacity(0.35 + 0.65 * ease)
            },
        )
        .into_any_element()
}

/// Compact semantic capsule badge (10.5px, subtle tint, crisp text in both Light & Dark themes).
pub fn semantic_pill(
    label: impl Into<SharedString>,
    colors: StatusColorSet,
    theme: AppTheme,
) -> Div {
    div()
        .flex_shrink_0()
        .px(px(6.0))
        .py(px(1.0))
        .rounded(px(999.0))
        .bg(colors.background.opacity(if theme.is_dark { 0.85 } else { 0.90 }))
        .when(theme.is_dark, |d| {
            d.border_1().border_color(colors.foreground.opacity(0.24))
        })
        .text_size(theme.ui_text(10.5))
        .text_color(colors.foreground)
        .child(label.into())
}

/// Quiet tabular `+ins -del` diff delta text (no heavy pill boxes on every row).
pub fn diff_delta_text(insertions: usize, deletions: usize, theme: AppTheme) -> Div {
    let mut row = div()
        .flex_shrink_0()
        .flex()
        .items_center()
        .gap(px(4.0))
        .text_size(theme.ui_text(10.5));
    if insertions > 0 {
        row = row.child(
            div()
                .text_color(theme.colors.status.success.foreground)
                .child(format!("+{insertions}")),
        );
    }
    if deletions > 0 {
        row = row.child(
            div()
                .text_color(theme.colors.status.danger.foreground)
                .child(format!("-{deletions}")),
        );
    }
    row
}

/// Compact 24px icon-only toolbar button with crisp hover/active state and tooltip.
pub fn icon_toolbar_btn<V: 'static>(
    id: impl Into<SharedString>,
    icon_path: &'static str,
    tooltip: impl Into<SharedString>,
    active: bool,
    theme: AppTheme,
    cx: &mut Context<V>,
    on_click: impl Fn(&mut V, &ClickEvent, &mut Window, &mut Context<V>) + 'static,
) -> Stateful<Div> {
    let id: SharedString = id.into();
    let fg = if active {
        theme.colors.accent.foreground
    } else {
        theme.colors.foreground.secondary
    };
    let bg = if active {
        theme.colors.accent.subtle_background
    } else {
        theme.colors.surface.canvas.opacity(0.0)
    };
    div()
        .id(id)
        .w(px(26.0))
        .h(px(24.0))
        .flex_shrink_0()
        .rounded(px(6.0))
        .bg(bg)
        .hover_style(move |s| s.bg(theme.hover_overlay()))
        .cursor_pointer()
        .flex()
        .items_center()
        .justify_center()
        .child(svg_icon(icon_path, fg, px(14.0)))
        .gitcomet_tooltip(theme, tooltip.into())
        .on_click(cx.listener(on_click))
}

/// Compact 24px icon-only menu trigger button that reports its exact bounds for `open_menu`.
pub fn icon_menu_btn<V: 'static>(
    id: impl Into<SharedString>,
    icon_path: &'static str,
    tooltip: impl Into<SharedString>,
    theme: AppTheme,
    cx: &mut Context<V>,
    on_click: impl Fn(&mut V, &ClickEvent, Bounds<Pixels>, &mut Window, &mut Context<V>) + 'static,
) -> Stateful<Div> {
    let id: SharedString = id.into();
    let base = div()
        .id(id.clone())
        .w(px(26.0))
        .h(px(24.0))
        .flex_shrink_0()
        .rounded(px(6.0))
        .hover_style(move |s| s.bg(theme.hover_overlay()))
        .cursor_pointer()
        .flex()
        .items_center()
        .justify_center()
        .child(svg_icon(icon_path, theme.colors.foreground.secondary, px(14.0)))
        .gitcomet_tooltip(theme, tooltip.into());
    with_click_bounds(id, base, cx, on_click)
}

/// Compact 24px dropdown trigger (`[icon] label [badge] ▾`) anchored for `open_menu`.
pub fn dropdown_trigger<V: 'static>(
    id: impl Into<SharedString>,
    icon_path: Option<&'static str>,
    label: impl Into<SharedString>,
    trailing_badge: Option<(SharedString, StatusColorSet)>,
    emphasized: bool,
    tooltip: impl Into<SharedString>,
    theme: AppTheme,
    cx: &mut Context<V>,
    on_click: impl Fn(&mut V, &ClickEvent, Bounds<Pixels>, &mut Window, &mut Context<V>) + 'static,
) -> Stateful<Div> {
    dropdown_trigger_sized(
        id,
        icon_path,
        label,
        trailing_badge,
        emphasized,
        220.0,
        tooltip,
        theme,
        cx,
        on_click,
    )
}

/// Compact 24px dropdown trigger with customizable label max-width so long requirement titles
/// stay fully legible without pushing sibling controls off-screen.
#[allow(clippy::too_many_arguments)]
pub fn dropdown_trigger_sized<V: 'static>(
    id: impl Into<SharedString>,
    icon_path: Option<&'static str>,
    label: impl Into<SharedString>,
    trailing_badge: Option<(SharedString, StatusColorSet)>,
    emphasized: bool,
    max_label_w: f32,
    tooltip: impl Into<SharedString>,
    theme: AppTheme,
    cx: &mut Context<V>,
    on_click: impl Fn(&mut V, &ClickEvent, Bounds<Pixels>, &mut Window, &mut Context<V>) + 'static,
) -> Stateful<Div> {
    let id: SharedString = id.into();
    let fg = if emphasized {
        theme.colors.foreground.emphasis
    } else {
        theme.colors.foreground.primary
    };
    let mut inner = div()
        .id(id.clone())
        .h(px(24.0))
        .px(px(8.0))
        .min_w_0()
        .flex_shrink(1.0)
        .rounded(px(6.0))
        .border_1()
        .border_color(if emphasized {
            theme.colors.stroke.default
        } else {
            theme.colors.stroke.subtle
        })
        .bg(if emphasized {
            theme.colors.surface.raised
        } else {
            theme.colors.surface.canvas.opacity(0.0)
        })
        .hover_style(move |s| s.bg(theme.hover_overlay()).border_color(theme.colors.stroke.default))
        .cursor_pointer()
        .flex()
        .items_center()
        .gap(px(5.0))
        .text_size(theme.ui_text(12.0))
        .text_color(fg)
        .gitcomet_tooltip(theme, tooltip.into());

    if let Some(icon) = icon_path {
        inner = inner.child(svg_icon(
            icon,
            if emphasized {
                theme.colors.accent.foreground
            } else {
                theme.colors.foreground.secondary
            },
            px(13.0),
        ));
    }
    inner = inner.child(
        div()
            .min_w_0()
            .max_w(px(max_label_w))
            .overflow_hidden()
            .whitespace_nowrap()
            .text_ellipsis()
            .when(emphasized, |d| d.font_weight(FontWeight::MEDIUM))
            .child(label.into()),
    );
    if let Some((badge_text, colors)) = trailing_badge {
        inner = inner.child(semantic_pill(badge_text, colors, theme));
    }
    inner = inner.child(svg_icon(
        "icons/chevron_down.svg",
        theme.colors.foreground.secondary,
        px(11.0),
    ));

    with_click_bounds(id, inner, cx, on_click)
}

/// Compact 24px action/toggle chip (12px text, crisp macOS toolbar feel — replaces bulky 14px Buttons).
pub fn compact_action<V: 'static>(
    id: impl Into<SharedString>,
    icon_path: Option<&'static str>,
    label: impl Into<SharedString>,
    primary: bool,
    active: bool,
    danger: bool,
    tooltip: Option<SharedString>,
    theme: AppTheme,
    cx: &mut Context<V>,
    on_click: impl Fn(&mut V, &ClickEvent, &mut Window, &mut Context<V>) + 'static,
) -> Stateful<Div> {
    let id: SharedString = id.into();
    let (bg, border, fg) = if danger {
        (
            theme.colors.status.danger.background,
            theme.colors.status.danger.border,
            theme.colors.status.danger.foreground,
        )
    } else if primary {
        (
            theme.colors.accent.solid,
            theme.colors.accent.solid,
            theme.colors.accent.on_solid,
        )
    } else if active {
        (
            theme.colors.accent.subtle_background,
            theme.colors.accent.foreground.opacity(0.45),
            theme.colors.accent.foreground,
        )
    } else {
        (
            theme.colors.surface.canvas.opacity(0.0),
            theme.colors.stroke.subtle,
            theme.colors.foreground.primary,
        )
    };

    let mut el = div()
        .id(id)
        .h(px(24.0))
        .px(px(8.0))
        .flex_shrink_0()
        .rounded(px(6.0))
        .border_1()
        .border_color(border)
        .bg(bg)
        .hover_style(move |s| {
            if primary {
                s.opacity(0.92)
            } else {
                s.bg(theme.hover_overlay())
            }
        })
        .cursor_pointer()
        .flex()
        .items_center()
        .gap(px(5.0))
        .text_size(theme.ui_text(12.0))
        .when(primary || active, |d| d.font_weight(FontWeight::MEDIUM))
        .text_color(fg);

    if let Some(icon) = icon_path {
        el = el.child(svg_icon(icon, fg, px(13.0)));
    }
    el = el.child(label.into());
    if let Some(tip) = tooltip {
        el = el.gitcomet_tooltip(theme, tip);
    }
    el.on_click(cx.listener(on_click))
}

/// Quiet icon+count alert badge button (e.g., risk findings or annotations).
pub fn alert_pill_btn<V: 'static>(
    id: impl Into<SharedString>,
    icon_path: &'static str,
    count: usize,
    active: bool,
    alert_colors: StatusColorSet,
    tooltip: impl Into<SharedString>,
    theme: AppTheme,
    cx: &mut Context<V>,
    on_click: impl Fn(&mut V, &ClickEvent, &mut Window, &mut Context<V>) + 'static,
) -> Stateful<Div> {
    let id: SharedString = id.into();
    let has_items = count > 0;
    let (bg, border, fg) = if active {
        (
            theme.colors.accent.subtle_background,
            theme.colors.accent.foreground.opacity(0.5),
            theme.colors.accent.foreground,
        )
    } else if has_items {
        (
            alert_colors.background.opacity(if theme.is_dark { 0.8 } else { 0.9 }),
            alert_colors.border.opacity(0.55),
            alert_colors.foreground,
        )
    } else {
        (
            theme.colors.surface.canvas.opacity(0.0),
            theme.colors.surface.canvas.opacity(0.0),
            theme.colors.foreground.secondary,
        )
    };

    div()
        .id(id)
        .h(px(24.0))
        .px(px(7.0))
        .flex_shrink_0()
        .rounded(px(6.0))
        .border_1()
        .border_color(border)
        .bg(bg)
        .hover_style(move |s| s.bg(theme.hover_overlay()))
        .cursor_pointer()
        .flex()
        .items_center()
        .gap(px(4.0))
        .text_size(theme.ui_text(11.5))
        .text_color(fg)
        .child(svg_icon(icon_path, fg, px(13.0)))
        .child(format!("{count}"))
        .gitcomet_tooltip(theme, tooltip.into())
        .on_click(cx.listener(on_click))
}

/// Interactive single metric cell inside a unified horizontal summary strip.
pub fn metric_cell<V: 'static>(
    id: impl Into<SharedString>,
    eyebrow: &str,
    value: String,
    sub: String,
    accent: Rgba,
    theme: AppTheme,
    cx: &mut Context<V>,
    on_click: impl Fn(&mut V, &ClickEvent, &mut Window, &mut Context<V>) + 'static,
) -> Stateful<Div> {
    div()
        .id(id.into())
        .flex_1()
        .min_w(px(140.0))
        .px_3()
        .py(px(10.0))
        .rounded(px(8.0))
        .hover_style(move |s| s.bg(theme.hover_overlay()))
        .cursor_pointer()
        .flex()
        .flex_col()
        .gap(px(3.0))
        .on_click(cx.listener(on_click))
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(6.0))
                .child(status_dot(accent, 6.0))
                .child(
                    div()
                        .text_size(theme.ui_text(11.0))
                        .text_color(theme.colors.foreground.secondary)
                        .child(eyebrow.to_string()),
                ),
        )
        .child(
            div()
                .text_size(theme.ui_text(20.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(theme.colors.foreground.emphasis)
                .child(value),
        )
        .child(
            div()
                .text_size(theme.ui_text(11.0))
                .text_color(theme.colors.foreground.secondary)
                .overflow_hidden()
                .whitespace_nowrap()
                .text_ellipsis()
                .child(sub),
        )
}

/// Wraps a clickable element to track its prepainted bounds for anchored dropdown menus.
pub fn with_click_bounds<V: 'static>(
    id: SharedString,
    child: Stateful<Div>,
    cx: &mut Context<V>,
    on_click: impl Fn(&mut V, &ClickEvent, Bounds<Pixels>, &mut Window, &mut Context<V>) + 'static,
) -> Stateful<Div> {
    let last_bounds: Rc<RefCell<Option<Bounds<Pixels>>>> = Rc::new(RefCell::new(None));
    let for_prepaint = Rc::clone(&last_bounds);
    let for_click = Rc::clone(&last_bounds);
    let wrapper_id: SharedString = format!("{id}_bounds").into();

    let clickable = child.on_click(cx.listener(move |this, e: &ClickEvent, window, cx| {
        let bounds = (*for_click.borrow())
            .unwrap_or_else(|| Bounds::new(e.position(), gitcomet_ui_kit::gpui::size(px(0.0), px(0.0))));
        on_click(this, e, bounds, window, cx);
    }));

    div()
        .flex_shrink_0()
        .on_children_prepainted(move |children_bounds, _window, _cx| {
            if let Some(bounds) = children_bounds.first() {
                *for_prepaint.borrow_mut() = Some(*bounds);
            }
        })
        .child(clickable)
        .id(wrapper_id)
}

/// Map a `ReviewBucket` to its semantic color accent for left rails and group indicators.
pub fn bucket_accent(bucket: ReviewBucket, theme: AppTheme) -> Rgba {
    match bucket {
        ReviewBucket::CriticalSchema => theme.colors.status.danger.foreground,
        ReviewBucket::HighConcurrency => theme.colors.status.warning.foreground,
        ReviewBucket::ApiContract => theme.colors.status.info.foreground,
        ReviewBucket::BusinessLogic => theme.colors.accent.solid,
        ReviewBucket::Tests => theme.colors.status.success.foreground,
        ReviewBucket::GeneratedOrNoise => theme.colors.foreground.secondary,
    }
}

/// Map Git status code (`A`/`?`, `M`, `D`, `R`) to semantic `StatusColorSet`.
pub fn git_status_colors(code: &str, theme: AppTheme) -> StatusColorSet {
    match code {
        "?" | "A" => theme.colors.status.success,
        "D" => theme.colors.status.danger,
        "R" => theme.colors.status.info,
        _ => theme.colors.status.warning,
    }
}

/// Active drag state for a resizable vertical split pane.
#[derive(Clone, Copy, Debug)]
pub struct VerticalResizeDragState<K: Copy + Eq + 'static> {
    pub key: K,
    pub start_x: Pixels,
    pub start_width: f32,
}

/// Invisible drag ghost so GPUI never draws a floating preview box while dragging a splitter.
struct ResizeDragGhost;

impl Render for ResizeDragGhost {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        div()
    }
}

/// Smooth 60fps draggable vertical pane divider with native `resize_grip`, hover tint,
/// active accent line, double-click width reset, and zero-jank `DragMoveRefresh::Preview`.
/// Resize direction is for a left-hand pane (dragging right increases width).
#[allow(clippy::too_many_arguments)]
pub fn vertical_resize_splitter<V: 'static, K: Copy + Eq + 'static>(
    id: impl Into<SharedString>,
    key: K,
    min_width: f32,
    max_width: f32,
    default_width: f32,
    dragging: bool,
    theme: AppTheme,
    cx: &mut Context<V>,
    get_width: fn(&V, &Context<V>) -> f32,
    drag_slot: fn(&mut V) -> &mut Option<VerticalResizeDragState<K>>,
    on_resize: fn(&mut V, f32, &mut Context<V>),
    on_commit: fn(&mut V, f32, &mut Context<V>),
) -> Stateful<Div> {
    vertical_resize_splitter_inner(
        id,
        key,
        min_width,
        max_width,
        default_width,
        false,
        dragging,
        theme,
        cx,
        get_width,
        drag_slot,
        on_resize,
        on_commit,
    )
}

/// Same smooth draggable vertical divider for a right-hand pane (dragging left increases width).
#[allow(clippy::too_many_arguments)]
pub fn vertical_resize_splitter_right<V: 'static, K: Copy + Eq + 'static>(
    id: impl Into<SharedString>,
    key: K,
    min_width: f32,
    max_width: f32,
    default_width: f32,
    dragging: bool,
    theme: AppTheme,
    cx: &mut Context<V>,
    get_width: fn(&V, &Context<V>) -> f32,
    drag_slot: fn(&mut V) -> &mut Option<VerticalResizeDragState<K>>,
    on_resize: fn(&mut V, f32, &mut Context<V>),
    on_commit: fn(&mut V, f32, &mut Context<V>),
) -> Stateful<Div> {
    vertical_resize_splitter_inner(
        id,
        key,
        min_width,
        max_width,
        default_width,
        true,
        dragging,
        theme,
        cx,
        get_width,
        drag_slot,
        on_resize,
        on_commit,
    )
}

#[allow(clippy::too_many_arguments)]
fn vertical_resize_splitter_inner<V: 'static, K: Copy + Eq + 'static>(
    id: impl Into<SharedString>,
    key: K,
    min_width: f32,
    max_width: f32,
    default_width: f32,
    invert_delta: bool,
    dragging: bool,
    theme: AppTheme,
    cx: &mut Context<V>,
    get_width: fn(&V, &Context<V>) -> f32,
    drag_slot: fn(&mut V) -> &mut Option<VerticalResizeDragState<K>>,
    on_resize: fn(&mut V, f32, &mut Context<V>),
    on_commit: fn(&mut V, f32, &mut Context<V>),
) -> Stateful<Div> {
    let id: SharedString = id.into();
    let group_id = id.clone();
    let scale = UiScale::current(cx);

    div()
        .id(id)
        .group(group_id.clone())
        .relative()
        .w(px(7.0))
        .h_full()
        .flex_shrink_0()
        .cursor(CursorStyle::ResizeLeftRight)
        .gitcomet_tooltip(theme, "拖拽调节面板宽度 · 双击恢复默认".into())
        .child(resize_grip(
            theme,
            scale,
            group_id,
            ResizeGripAxis::Vertical,
            dragging,
            Some(theme.colors.stroke.subtle),
        ))
        .on_drag(key, |_handle, _offset, _window, cx| {
            cx.new(|_| ResizeDragGhost)
        })
        .drag_move_refresh(DragMoveRefresh::Preview)
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |this, e: &MouseDownEvent, _window, cx| {
                cx.stop_propagation();
                if e.click_count >= 2 {
                    *drag_slot(this) = None;
                    on_commit(this, default_width, cx);
                    return;
                }
                let start_width = get_width(this, cx);
                *drag_slot(this) = Some(VerticalResizeDragState {
                    key,
                    start_x: e.position.x,
                    start_width,
                });
                cx.notify();
            }),
        )
        .on_drag_move(cx.listener(
            move |this, e: &DragMoveEvent<K>, _window, cx| {
                let Some(state) = *drag_slot(this) else {
                    return;
                };
                if state.key != *e.drag(cx) {
                    return;
                }
                let raw_delta = f32::from(e.event.position.x - state.start_x);
                let delta = if invert_delta { -raw_delta } else { raw_delta };
                let next = LayoutPreferences::clamp_width(state.start_width + delta, min_width, max_width);
                if (get_width(this, cx) - next).abs() >= 0.5 {
                    on_resize(this, next, cx);
                }
            },
        ))
        .on_mouse_up(
            MouseButton::Left,
            cx.listener(move |this, _e, _window, cx| {
                if drag_slot(this).take().is_some() {
                    let final_w = get_width(this, cx);
                    on_commit(this, final_w, cx);
                }
            }),
        )
        .on_mouse_up_out(
            MouseButton::Left,
            cx.listener(move |this, _e, _window, cx| {
                if drag_slot(this).take().is_some() {
                    let final_w = get_width(this, cx);
                    on_commit(this, final_w, cx);
                }
            }),
        )
}

/// Compact 30px vertical strip shown when a secondary left rail is collapsed,
/// allowing instant 1-click re-expansion while giving the main content full width.
pub fn collapsed_pane_rail<V: 'static>(
    id: impl Into<SharedString>,
    icon_path: &'static str,
    tooltip: impl Into<SharedString>,
    badge_count: Option<usize>,
    theme: AppTheme,
    cx: &mut Context<V>,
    on_expand: impl Fn(&mut V, &ClickEvent, &mut Window, &mut Context<V>) + 'static,
) -> Stateful<Div> {
    let mut strip = div()
        .id(id.into())
        .w(px(30.0))
        .h_full()
        .flex_shrink_0()
        .border_r_1()
        .border_color(theme.colors.stroke.subtle)
        .bg(theme.colors.surface.panel)
        .hover_style(move |s| s.bg(theme.hover_overlay()))
        .cursor_pointer()
        .py_2()
        .flex()
        .flex_col()
        .items_center()
        .gap_2()
        .gitcomet_tooltip(theme, tooltip.into())
        .on_click(cx.listener(on_expand))
        .child(svg_icon(
            "icons/chevron_right.svg",
            theme.colors.foreground.secondary,
            px(12.0),
        ))
        .child(svg_icon(
            icon_path,
            theme.colors.accent.foreground,
            px(13.5),
        ));
    if let Some(count) = badge_count {
        if count > 0 {
            strip = strip.child(
                div()
                    .px(px(4.0))
                    .py(px(1.0))
                    .rounded(px(999.0))
                    .bg(theme.colors.accent.subtle_background)
                    .text_size(theme.ui_text(9.5))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(theme.colors.accent.foreground)
                    .child(count.to_string()),
            );
        }
    }
    strip
}
