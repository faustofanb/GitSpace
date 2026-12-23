//! 窗口壳层结构组件：左导轨（接入受管 `TooltipOverlay`）、主面板、工具栏、状态栏与日志滚动容器。

use super::{
    artwork::accent_hairline,
    file_icons::icon,
    motion::{pulse_dot, spring_move_f32},
    tokens::{
        ThemeIndicatorStyle, ThemeSurfaceStyle, Tone, active_style, chrome_shell_bg,
        drop_shadow_ink, elevated_border, elevated_tab_bg, mix_hsla, ornaments_enabled, pane_bg,
        panel_bg, surface_inset_highlight, type_scale,
    },
};
use gpui_kit::{
    component::{
        ActiveTheme, Disableable,
        button::{Button, ButtonCustomVariant, ButtonVariants},
        h_flex,
        kbd::Kbd,
        scroll::{Scrollbar, ScrollbarMode},
        v_flex,
    },
    prelude::FluentBuilder,
    *,
};

/// 导轨视图切换回调类型别名。
type RailSwitchCallback = std::rc::Rc<dyn Fn(usize, &mut Window, &mut App)>;

/// 构造单个左导轨导航按钮（圆角与选中态随主题 `indicator` / `surface` 变形，接入受管 `TooltipOverlay`）。
#[allow(clippy::too_many_arguments)]
fn rail_item(
    index: usize,
    name: &'static str,
    glyph: &'static str,
    tip: &'static str,
    selected: bool,
    enabled: bool,
    show_pulse: bool,
    indicator: ThemeIndicatorStyle,
    radius: Pixels,
    active_bg: Background,
    active_border: Hsla,
    active_shadow: Vec<BoxShadow>,
    fg: Hsla,
    muted_fg: Hsla,
    link: Hsla,
    danger: Hsla,
    caption_size: Pixels,
    on_switch: RailSwitchCallback,
) -> Button {
    let body = v_flex()
        .relative()
        .size_full()
        .items_center()
        .justify_center()
        .gap(px(3.))
        .text_size(caption_size)
        .when(selected, |e| e.font_weight(FontWeight::SEMIBOLD))
        .when(show_pulse, |e| {
            e.child(
                div()
                    .absolute()
                    .top(px(6.))
                    .right(px(6.))
                    .child(pulse_dot("rail-mcp-pulse", danger)),
            )
        })
        .when(
            selected && indicator == ThemeIndicatorStyle::Underline,
            |e| {
                e.child(
                    div()
                        .absolute()
                        .bottom(px(2.))
                        .left(px(9.))
                        .right(px(9.))
                        .h(px(2.5))
                        .rounded_full()
                        .bg(link),
                )
            },
        )
        .child(
            icon(glyph)
                .size(px(17.))
                .text_color(if selected { link } else { muted_fg }),
        )
        .child(name);

    let mut btn = Button::new(("view", index))
        .p_0()
        .w(px(46.))
        .h(px(46.))
        .rounded(radius)
        .tooltip(tip)
        .accessibility_label(name)
        .disabled(!selected && !enabled)
        .child(body);
    if selected {
        btn = btn
            .cursor_default()
            .bg(active_bg)
            .border_1()
            .border_color(if indicator == ThemeIndicatorStyle::Underline {
                transparent_black()
            } else {
                active_border
            })
            .shadow(active_shadow)
            .text_color(fg);
    } else {
        let on_switch = on_switch.clone();
        btn = btn
            .border_1()
            .border_color(transparent_black())
            .when(enabled, |b| {
                b.on_click(move |_, window, cx| on_switch(index, window, cx))
            });
    }
    btn
}

/// 已实现的视图共用导航和草稿保护；顶部 6 项按主题 `indicator` 切换玉箸/朱印/天光/墨线激活态。
pub fn rail(
    current: usize,
    available: bool,
    approvals: usize,
    switch: impl Fn(usize, &mut Window, &mut App) + 'static,
    window: &mut Window,
    cx: &mut App,
) -> Div {
    let caption_size = type_scale(cx).caption;
    let style = active_style(cx);
    let indicator = style.indicator;
    let (
        dark,
        radius,
        tab_bg,
        elev_border,
        fg,
        muted_fg,
        link,
        primary,
        list_hover,
        active_press,
        danger,
    ) = {
        let t = cx.theme();
        (
            t.is_dark(),
            px(10.),
            elevated_tab_bg(cx),
            elevated_border(cx),
            t.foreground,
            t.muted_foreground,
            t.link,
            t.primary,
            t.list_hover,
            t.secondary_active,
            t.danger,
        )
    };
    let (active_bg, active_bg_hsla, active_border, active_shadow) = match indicator {
        ThemeIndicatorStyle::Bar => {
            let shadow = if style.shadow && style.surface != ThemeSurfaceStyle::Engraved {
                vec![
                    BoxShadow::new(px(0.), px(1.), surface_inset_highlight(cx, false)).inset(),
                    BoxShadow::new(
                        px(0.),
                        px(1.),
                        drop_shadow_ink(cx).opacity(if dark { 0.30 } else { 0.06 }),
                    )
                    .blur_radius(px(4.)),
                ]
            } else {
                Vec::new()
            };
            (tab_bg.into(), tab_bg, elev_border, shadow)
        }
        ThemeIndicatorStyle::Seal => {
            let fill = primary.opacity(if dark { 0.28 } else { 0.16 });
            (
                fill.into(),
                fill,
                primary.opacity(if dark { 0.85 } else { 0.78 }),
                vec![BoxShadow::new(px(0.), px(0.), primary.opacity(0.28)).inset()],
            )
        }
        ThemeIndicatorStyle::Glow => {
            let top = mix_hsla(tab_bg, primary, if dark { 0.36 } else { 0.22 });
            let bottom = mix_hsla(tab_bg, primary, if dark { 0.18 } else { 0.09 });
            let bg = linear_gradient(
                180.,
                linear_color_stop(top, 0.0),
                linear_color_stop(bottom, 1.0),
            );
            let shadow = if style.shadow {
                vec![
                    BoxShadow::new(
                        px(0.),
                        px(0.),
                        primary.opacity(if dark { 0.44 } else { 0.28 }),
                    )
                    .blur_radius(px(12.)),
                ]
            } else {
                Vec::new()
            };
            (
                bg,
                top,
                primary.opacity(if dark { 0.62 } else { 0.46 }),
                shadow,
            )
        }
        ThemeIndicatorStyle::Underline => (
            transparent_black().into(),
            transparent_black(),
            transparent_black(),
            Vec::new(),
        ),
    };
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
        let tip = if selected || enabled {
            if i == 0 {
                "多仓空间总览   ⌘0"
            } else {
                name
            }
        } else {
            "请先完成登记或当前操作"
        };
        let btn_style = ButtonCustomVariant::new(cx)
            .color(transparent_black())
            .foreground(if selected { fg } else { muted_fg })
            .hover_foreground(fg)
            .hover(if selected {
                active_bg_hsla
            } else {
                list_hover.opacity(0.85)
            })
            .active(if selected {
                active_bg_hsla
            } else {
                active_press
            });
        let btn = rail_item(
            i,
            name,
            glyph,
            tip,
            selected,
            enabled,
            i == 5 && approvals > 0,
            indicator,
            radius,
            active_bg,
            active_border,
            active_shadow.clone(),
            fg,
            muted_fg,
            link,
            danger,
            caption_size,
            switch.clone(),
        )
        .custom(btn_style);
        top_group = top_group.child(btn);
    }
    if current <= 5 && indicator == ThemeIndicatorStyle::Bar {
        let target_y = current as f32 * 50.0 + 14.0;
        let y = spring_move_f32("rail-glide-y", target_y, window, cx);
        top_group = top_group.child(
            div()
                .absolute()
                .left(px(2.))
                .top(px(y))
                .w(px(3.5))
                .h(px(20.))
                .rounded_full()
                .bg(link),
        );
    }
    let settings_selected = current == 6;
    let settings_enabled = !settings_selected && available;
    let settings_tip = if settings_selected || settings_enabled {
        "设置   ⌘,"
    } else {
        "请先完成登记或当前操作"
    };
    let settings_style = ButtonCustomVariant::new(cx)
        .color(transparent_black())
        .foreground(if settings_selected { fg } else { muted_fg })
        .hover_foreground(fg)
        .hover(if settings_selected {
            active_bg_hsla
        } else {
            list_hover.opacity(0.85)
        })
        .active(if settings_selected {
            active_bg_hsla
        } else {
            active_press
        });
    let settings_btn = rail_item(
        6,
        "设置",
        "settings",
        settings_tip,
        settings_selected,
        settings_enabled,
        false,
        indicator,
        radius,
        active_bg,
        active_border,
        active_shadow,
        fg,
        muted_fg,
        link,
        danger,
        caption_size,
        switch,
    )
    .custom(settings_style);

    let bottom_group = v_flex()
        .relative()
        .w_full()
        .items_center()
        .mb_1p5()
        .when(
            settings_selected && indicator == ThemeIndicatorStyle::Bar,
            |g| {
                g.child(
                    div()
                        .absolute()
                        .left(px(2.))
                        .top_0()
                        .bottom_0()
                        .flex()
                        .items_center()
                        .child(div().w(px(3.)).h(px(18.)).rounded_full().bg(link)),
                )
            },
        )
        .child(settings_btn);
    rail = rail
        .child(top_group)
        .child(div().flex_1().min_h_0())
        .child(bottom_group);
    rail
}

/// 主画布面板：统一克制圆角、边框与投影，并在开启装饰时挂载顶部丹青光丝。
pub fn panel(cx: &App) -> Div {
    let dark = cx.theme().is_dark();
    let shadows = vec![
        BoxShadow::new(
            px(0.),
            px(1.),
            drop_shadow_ink(cx).opacity(if dark { 0.28 } else { 0.04 }),
        )
        .blur_radius(px(6.)),
    ];
    v_flex()
        .relative()
        .h_full()
        .min_h_0()
        .min_w_0()
        .overflow_hidden()
        .rounded(px(10.))
        .border_1()
        .border_color(elevated_border(cx))
        .bg(panel_bg(cx))
        .shadow(shadows)
        .when(ornaments_enabled(cx), |el| el.child(accent_hairline(cx)))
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

/// 底部状态栏可交互微胶囊按钮，用于显示实时状态、主题名或跳转入口。
pub fn status_chip(
    id: impl Into<ElementId>,
    glyph: &'static str,
    label: impl Into<SharedString>,
    tone: Option<Tone>,
    cx: &App,
) -> Stateful<Div> {
    let t = cx.theme();
    let ts = type_scale(cx);
    let fg = tone.map_or(t.muted_foreground, |tn| tn.color(cx));
    let hover_bg = t.list_hover;
    let hover_fg = t.foreground;
    let press_bg = t.secondary_active;
    h_flex()
        .id(id)
        .flex_shrink_0()
        .h(px(20.))
        .px_1p5()
        .gap_1()
        .items_center()
        .rounded(px(4.))
        .text_size(ts.caption)
        .text_color(fg)
        .cursor_pointer()
        .hover(move |s| s.bg(hover_bg).text_color(hover_fg))
        .active(move |s| s.bg(press_bg))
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
    let ts = type_scale(cx);
    let hover_bg = t.list_hover;
    let press_bg = t.secondary_active;
    h_flex()
        .id(id)
        .flex_shrink_0()
        .h(px(20.))
        .px_1()
        .gap(px(4.))
        .items_center()
        .rounded(px(4.))
        .cursor_pointer()
        .hover(move |s| s.bg(hover_bg))
        .active(move |s| s.bg(press_bg))
        .child(Kbd::label(keys))
        .child(
            div()
                .text_size(ts.caption)
                .line_height((ts.caption + px(3.)).max(px(14.)))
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
    let ts = type_scale(cx);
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
        .border_color(t.border.opacity(0.65))
        .bg(chrome_shell_bg(cx, false))
        .text_size(ts.caption)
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
