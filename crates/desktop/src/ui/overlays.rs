//! 浮层、抽屉、弹窗内容卡片与内联标签筛选器。

use super::{
    controls::{count_badge, field},
    file_icons::icon,
    tokens::{
        Tone, drop_shadow_ink, elevated_border, selection_accent, surface_bg, tabular_figures,
        type_scale,
    },
};
use gpui_kit::{
    component::{
        ActiveTheme, Disableable, Sizable,
        button::{Button, ButtonVariants},
        collapsible::Collapsible,
        h_flex,
        popover::Popover,
        v_flex,
    },
    prelude::FluentBuilder,
    *,
};
use std::{collections::BTreeSet, rc::Rc};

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
    let ts = type_scale(cx);
    let close_bg = Rc::new(on_close);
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
        .bg(drop_shadow_ink(cx).opacity(0.18 * p))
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
                .rounded_tl(t.radius_lg)
                .border_t_1()
                .border_l_1()
                .border_color(elevated_border(cx))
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
                                .text_size(ts.title)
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
                    div()
                        .id("right-drawer-scroll")
                        .flex_1()
                        .min_h_0()
                        .w_full()
                        .overflow_y_scroll()
                        .overflow_x_hidden()
                        .child(
                            v_flex()
                                .w_full()
                                .min_w_0()
                                .px_4()
                                .py_3()
                                .gap_3()
                                .child(body),
                        ),
                ),
        )
        .into_any_element()
}

/// 统一确认弹窗内的圆角描边键值信息卡片。
pub fn dialog_kv_card(rows: &[(&'static str, String)], mono_value: bool, cx: &App) -> Div {
    let t = cx.theme();
    let ts = type_scale(cx);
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
            .text_size(ts.compact)
            .line_height((ts.compact + px(5.)).max(px(17.)))
            .text_color(t.foreground)
            .whitespace_normal();
        if mono_value {
            val_el = val_el
                .font_family(t.mono_font_family.clone())
                .font_features(tabular_figures());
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
                        .text_size(ts.compact)
                        .line_height((ts.compact + px(5.)).max(px(17.)))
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
    let ts = type_scale(cx);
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
                .text_size(ts.compact)
                .line_height(px(18.))
                .text_color(text_color)
                .whitespace_normal()
                .child(text.into()),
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
        .overflow_x_hidden()
        .rounded_md()
        .border_1()
        .border_color(t.border)
        .bg(t.background)
        .child(content.w_full().min_w_0().p_2p5())
}

/// 统一确认弹窗内默认折叠的技术核对与审计指纹卡片（采用 `gpui-component` 原生 `Collapsible` 与稳定 `motion_id`）。
pub fn dialog_fingerprint_toggle(
    id: &'static str,
    label: &'static str,
    show: Entity<bool>,
    fields: Vec<(usize, &'static str, String)>,
    lines: Vec<String>,
    cx: &App,
) -> Div {
    let t = cx.theme();
    let ts = type_scale(cx);
    let expanded = *show.read(cx);
    let show_btn = show;
    let header = h_flex()
        .id(id)
        .w_full()
        .h(px(30.))
        .px_3()
        .gap_1p5()
        .items_center()
        .bg(t.muted.opacity(0.2))
        .cursor_pointer()
        .hover(|s| s.bg(t.muted.opacity(0.35)))
        .active(|s| s.bg(t.secondary_active))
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
        .child(
            div()
                .text_size(ts.compact)
                .text_color(t.muted_foreground)
                .child(label),
        );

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
                .text_size(ts.compact)
                .font_family(t.mono_font_family.clone())
                .font_features(tabular_figures())
                .text_color(t.muted_foreground)
                .whitespace_normal()
                .child(line),
        );
    }
    for (i, k, v) in fields {
        body = body.child(field(i, k, v, cx));
    }

    let collapsible = Collapsible::new()
        .motion_id(SharedString::from(format!("{id}-collapsible")))
        .open(expanded)
        .child(header)
        .content(body);

    v_flex()
        .w_full()
        .flex_shrink_0()
        .rounded_md()
        .border_1()
        .border_color(t.border.opacity(0.75))
        .overflow_hidden()
        .child(collapsible)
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
            let ts = type_scale(cx);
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
                        .text_size(ts.compact)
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
            for (tag, count) in tags {
                let key = tag.to_lowercase();
                let checked = selected.contains(&key);
                let toggle_cb = on_toggle.clone();
                let opt_id = SharedString::from(format!("{id_prefix}-opt-{key}"));
                let row_key = key;
                list = list.child(
                    h_flex()
                        .id(opt_id)
                        .w_full()
                        .h(px(26.))
                        .px_2()
                        .gap_2()
                        .items_center()
                        .rounded(px(5.))
                        .cursor_pointer()
                        .when(checked, |r| r.bg(cx.theme().list_active))
                        .when(!checked, |r| {
                            r.hover(|s| s.bg(cx.theme().list_hover))
                                .active(|s| s.bg(cx.theme().secondary_active))
                        })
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
                                        icon("check")
                                            .size(px(10.))
                                            .text_color(cx.theme().primary_foreground),
                                    )
                                })
                                .when(!checked, |box_el| box_el.border_color(cx.theme().border)),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_size(ts.compact)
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
