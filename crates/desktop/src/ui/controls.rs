//! 基础可复用交互控件：零塌陷弹簧滑块分段器、防竞态复制按钮、列表行、徽标与骨架屏。

use super::{
    artwork::seal_stamp,
    file_icons::icon,
    tokens::{
        ThemeIndicatorStyle, Tone, active_preset, active_style, drop_shadow_ink, elevated_border,
        list_active_unfocused, mix_hsla, ornaments_enabled, selection_accent,
        surface_inset_highlight, tabular_figures, type_scale,
    },
};
use gpui_kit::{
    base::motion::spring,
    component::{
        ActiveTheme, ElementExt, Sizable,
        button::{Button, ButtonVariants},
        h_flex,
        kbd::Kbd,
        skeleton::Skeleton,
        tooltip::Tooltip,
        v_flex,
    },
    prelude::FluentBuilder,
    *,
};
use std::{rc::Rc, time::Duration};

/// 原地复制微反馈按钮：点击后从 `Copy` 切换为青山苍翠 `Check` 并停留 `1.2s` 还原。
/// 内置代际号 `seq` 防止快速连击导致旧定时器提前重置状态。
#[derive(IntoElement)]
pub struct CopyButton {
    id: ElementId,
    value: SharedString,
    tooltip: SharedString,
}

#[derive(Default)]
struct CopyButtonState {
    copied: bool,
    seq: u64,
}

impl CopyButton {
    /// 创建带稳定 `ElementId` 的原地复制微反馈按钮。
    pub fn new(id: impl Into<ElementId>) -> Self {
        Self {
            id: id.into(),
            value: SharedString::default(),
            tooltip: SharedString::from("复制全文"),
        }
    }

    /// 设置要写入系统剪贴板的文本内容。
    pub fn value(mut self, value: impl Into<SharedString>) -> Self {
        self.value = value.into();
        self
    }

    /// 设置未复制态的悬停提示文字。
    pub fn tooltip(mut self, tooltip: impl Into<SharedString>) -> Self {
        self.tooltip = tooltip.into();
        self
    }
}

impl RenderOnce for CopyButton {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let state = window.use_keyed_state(self.id.clone(), cx, |_, _| CopyButtonState::default());
        let copied = state.read(cx).copied;
        let success_color = cx.theme().success;
        let value = self.value;
        Button::new(self.id)
            .xsmall()
            .ghost()
            .icon(if copied {
                icon("check").size(px(12.5)).text_color(success_color)
            } else {
                icon("copy").size(px(12.5))
            })
            .tooltip(if copied {
                SharedString::from("已复制")
            } else {
                self.tooltip
            })
            .accessibility_label(if copied {
                SharedString::from("已复制")
            } else {
                SharedString::from("复制")
            })
            .on_click(move |_, _, cx| {
                cx.stop_propagation();
                cx.write_to_clipboard(ClipboardItem::new_string(value.to_string()));
                let mut token = 0u64;
                state.update(cx, |s, cx| {
                    s.seq = s.seq.wrapping_add(1);
                    token = s.seq;
                    s.copied = true;
                    cx.notify();
                });
                let state_reset = state.clone();
                cx.spawn(async move |cx| {
                    cx.background_executor()
                        .timer(Duration::from_millis(1200))
                        .await;
                    state_reset.update(cx, |s, cx| {
                        if s.seq == token {
                            s.copied = false;
                            cx.notify();
                        }
                    });
                })
                .detach();
            })
    }
}

/// 分段控件单个选项定义。
#[derive(Clone, Debug)]
pub struct SegmentedOption {
    /// 展示文本。
    pub label: SharedString,
    /// 可选前置 Lucide 图标名。
    pub icon: Option<&'static str>,
    /// 可选悬停说明文字。
    pub tooltip: Option<SharedString>,
}

#[derive(Default)]
struct SegmentedGeom {
    origin_x: f32,
    items: Vec<(f32, f32)>,
    placed: Option<(usize, f32, f32)>,
}

/// 索引切换回调类型别名（分段控件与导航导轨共用）。
type IndexCallback = Rc<dyn Fn(usize, &mut Window, &mut App)>;

/// 固有宽度、零塌陷、临界阻尼弹簧滑块分段控件（严格遵循同心圆角 `outer 8px = inner 6px + padding 2px`）。
#[derive(IntoElement)]
pub struct SegmentedControl {
    id: ElementId,
    selected_index: Option<usize>,
    options: Vec<SegmentedOption>,
    on_select: IndexCallback,
    disabled: bool,
    fill_width: bool,
}

impl SegmentedControl {
    /// 创建带稳定 `ElementId` 与选中下标的分段控件。
    pub fn new(id: impl Into<ElementId>, selected_index: usize) -> Self {
        Self::new_optional(id, Some(selected_index))
    }

    /// 创建支持无选中态（`None`）的分段控件；`None` 时隐藏滑块且全部选项可点击。
    pub fn new_optional(id: impl Into<ElementId>, selected_index: Option<usize>) -> Self {
        Self {
            id: id.into(),
            selected_index,
            options: Vec::new(),
            on_select: Rc::new(|_, _, _| {}),
            disabled: false,
            fill_width: false,
        }
    }

    /// 追加纯文本选项。
    pub fn option(mut self, label: impl Into<SharedString>) -> Self {
        self.options.push(SegmentedOption {
            label: label.into(),
            icon: None,
            tooltip: None,
        });
        self
    }

    /// 追加完整自定义选项（支持图标与悬停提示）。
    pub fn option_full(
        mut self,
        icon_name: Option<&'static str>,
        label: impl Into<SharedString>,
        tooltip: Option<SharedString>,
    ) -> Self {
        self.options.push(SegmentedOption {
            label: label.into(),
            icon: icon_name,
            tooltip,
        });
        self
    }

    /// 设置禁用态。
    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }

    /// 设置是否撑满父容器宽度并按内容固有宽度分配剩余空间（超窄时横向滚动防挤压）。
    pub fn fill_width(mut self, fill: bool) -> Self {
        self.fill_width = fill;
        self
    }

    /// 注册选项点击回调（仅当用户切换或点击项时触发，数据区 0ms 切换）。
    pub fn on_select(mut self, handler: impl Fn(usize, &mut Window, &mut App) + 'static) -> Self {
        self.on_select = Rc::new(handler);
        self
    }
}

impl RenderOnce for SegmentedControl {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let ts = type_scale(cx);
        let style = active_style(cx);
        let indicator = style.indicator;
        let (
            dark,
            radius,
            spring_policy,
            hover_bg,
            press_bg,
            fg,
            muted_fg,
            popover_bg,
            primary,
            track_bg,
            track_border,
        ) = {
            let t = cx.theme();
            (
                t.is_dark(),
                t.radius,
                t.motion_tokens().spring_move,
                t.background.opacity(0.55),
                t.secondary_active,
                t.foreground,
                t.muted_foreground,
                t.popover,
                t.primary,
                t.muted.opacity(0.72),
                t.border.opacity(0.5),
            )
        };
        let outer_radius = radius + px(2.);
        let seg_id = self.id;
        let selected = self.selected_index.filter(|&ix| ix < self.options.len());
        let geom = window.use_keyed_state((seg_id.clone(), "seg-geom"), cx, |_, _| {
            SegmentedGeom::default()
        });
        let count = self.options.len();
        let initial_target = selected.and_then(|sel| {
            geom.read(cx)
                .items
                .get(sel)
                .copied()
                .filter(|(_, w)| *w > 0.5)
        });
        let has_thumb = initial_target.is_some();
        let (target_x, target_w) = initial_target.unwrap_or((0.0, 0.0));
        let cur_x = if has_thumb {
            spring(
                (seg_id.clone(), "seg-x"),
                target_x,
                spring_policy,
                window,
                cx,
            )
        } else {
            0.0
        };
        let cur_w = if has_thumb {
            spring(
                (seg_id.clone(), "seg-w"),
                target_w,
                spring_policy,
                window,
                cx,
            )
        } else {
            0.0
        };

        let elevated_border_c = elevated_border(cx);
        let (thumb_bg, thumb_border, thumb_shadow) = match indicator {
            ThemeIndicatorStyle::Bar => {
                let sh = vec![
                    BoxShadow::new(px(0.), px(1.), surface_inset_highlight(cx, false)).inset(),
                    BoxShadow::new(
                        px(0.),
                        px(1.),
                        drop_shadow_ink(cx).opacity(if dark { 0.25 } else { 0.05 }),
                    )
                    .blur_radius(px(3.)),
                ];
                (popover_bg.into(), elevated_border_c, sh)
            }
            ThemeIndicatorStyle::Seal => (
                primary.opacity(if dark { 0.22 } else { 0.12 }).into(),
                primary.opacity(if dark { 0.72 } else { 0.62 }),
                Vec::new(),
            ),
            ThemeIndicatorStyle::Glow => {
                let top = mix_hsla(popover_bg, primary, if dark { 0.28 } else { 0.15 });
                let bottom = mix_hsla(popover_bg, primary, if dark { 0.12 } else { 0.06 });
                let bg = linear_gradient(
                    180.,
                    linear_color_stop(top, 0.0),
                    linear_color_stop(bottom, 1.0),
                );
                let sh = vec![
                    BoxShadow::new(
                        px(0.),
                        px(0.),
                        primary.opacity(if dark { 0.34 } else { 0.22 }),
                    )
                    .blur_radius(px(8.)),
                ];
                (bg, primary.opacity(if dark { 0.48 } else { 0.34 }), sh)
            }
            ThemeIndicatorStyle::Underline => {
                (transparent_black().into(), transparent_black(), Vec::new())
            }
        };

        let fill_width = self.fill_width;
        let geom_track = geom.clone();
        let mut inner = h_flex()
            .relative()
            .when(fill_width, |el| el.min_w(relative(1.)).flex_shrink_0())
            .when(!fill_width, |el| el.flex_shrink_0())
            .items_center()
            .gap(px(2.))
            // 在子项之前记录无边框无内边距内层轨道的绝对 X 原点，确保滑块与子项完全同坐标系。
            .on_prepaint(move |bounds, _w, cx| {
                geom_track.update(cx, |g, _| {
                    g.origin_x = bounds.origin.x.as_f32();
                    if g.items.len() != count {
                        g.items.resize(count, (0.0, 0.0));
                    }
                });
            });

        if has_thumb {
            if indicator == ThemeIndicatorStyle::Underline {
                inner = inner.child(
                    div()
                        .absolute()
                        .bottom_0()
                        .left(px(cur_x + 4.0))
                        .w(px((cur_w - 8.0).max(8.0)))
                        .h(px(2.))
                        .rounded_full()
                        .bg(primary),
                );
            } else {
                inner = inner.child(
                    div()
                        .absolute()
                        .top_0()
                        .bottom_0()
                        .left(px(cur_x))
                        .w(px(cur_w))
                        .rounded(radius)
                        .bg(thumb_bg)
                        .border_1()
                        .border_color(thumb_border)
                        .shadow(thumb_shadow.clone()),
                );
            }
        }

        for (i, opt) in self.options.into_iter().enumerate() {
            let active = selected == Some(i);
            let on_select = self.on_select.clone();
            let geom_item = geom.clone();
            let disabled = self.disabled;
            let fallback_thumb = thumb_shadow.clone();
            let item_id = (seg_id.clone(), format!("opt-{i}"));

            let mut item = h_flex()
                .id(item_id)
                .relative()
                .when(fill_width, |el| {
                    el.flex_grow_1().flex_shrink_0().justify_center().px_1()
                })
                .when(!fill_width, |el| el.flex_shrink_0().px_2p5())
                .h((ts.compact + px(11.)).max(px(23.)))
                .gap_1()
                .items_center()
                .rounded(radius)
                .text_size(ts.compact)
                .whitespace_nowrap()
                .on_prepaint(move |bounds, window, cx| {
                    let mut need_notify = false;
                    geom_item.update(cx, |g, _| {
                        if g.items.len() != count {
                            g.items.resize(count, (0.0, 0.0));
                        }
                        let rel_x = (bounds.origin.x.as_f32() - g.origin_x).max(0.0);
                        let w = bounds.size.width.as_f32();
                        g.items[i] = (rel_x, w);
                        if selected == Some(i) && w > 0.5 {
                            let same = g.placed.is_some_and(|(pi, px_, pw)| {
                                pi == i && (px_ - rel_x).abs() <= 0.5 && (pw - w).abs() <= 0.5
                            });
                            if !same {
                                g.placed = Some((i, rel_x, w));
                                need_notify = true;
                            }
                        }
                    });
                    if need_notify {
                        let view = window.current_view();
                        window.on_next_frame(move |_, cx| cx.notify(view));
                    }
                })
                .when(active && !has_thumb, |e| {
                    if indicator == ThemeIndicatorStyle::Underline {
                        e.border_b_2().border_color(primary)
                    } else {
                        e.bg(thumb_bg)
                            .border_1()
                            .border_color(thumb_border)
                            .shadow(fallback_thumb)
                    }
                })
                .when(active, |e| e.text_color(fg).font_weight(FontWeight::MEDIUM))
                .when(!active, |e| {
                    e.text_color(muted_fg).when(!disabled, |el| {
                        el.cursor_pointer()
                            .hover(move |s| s.bg(hover_bg))
                            .active(move |s| s.bg(press_bg))
                    })
                })
                .when(!disabled && !active, |e| {
                    e.on_click(move |_, w, cx| on_select(i, w, cx))
                })
                .when_some(opt.tooltip, |e, tip| {
                    e.tooltip(move |w, cx| Tooltip::new(tip.clone()).build(w, cx))
                })
                .when_some(opt.icon, |e, glyph| {
                    e.child(
                        icon(glyph)
                            .size(px(12.))
                            .flex_shrink_0()
                            .text_color(if active { fg } else { muted_fg }),
                    )
                })
                .child(opt.label);

            if disabled {
                item = item.opacity(0.55);
            }
            inner = inner.child(item);
        }

        h_flex()
            .id(seg_id)
            .when(fill_width, |el| el.w_full().min_w_0().overflow_x_scroll())
            .when(!fill_width, |el| el.flex_shrink_0())
            .items_center()
            .p(px(2.))
            .rounded(outer_radius)
            .bg(track_bg)
            .border_1()
            .border_color(track_border)
            .child(inner)
    }
}

/// 便携构建纯文本标签型临界阻尼弹簧滑块分段控件（数据区 0ms 切换，绝无 `TabBar` 塌陷风险）。
pub fn segmented_bar<F>(
    id: impl Into<ElementId>,
    labels: &[&str],
    selected_index: usize,
    on_select: F,
) -> SegmentedControl
where
    F: Fn(usize, &mut Window, &mut App) + 'static,
{
    segmented_bar_opt(id, labels, Some(selected_index), on_select)
}

/// 便携构建支持无选中态（`Option<usize>`）的分段控件；用于可继承策略或开区间数值快捷档位。
pub fn segmented_bar_opt<F>(
    id: impl Into<ElementId>,
    labels: &[&str],
    selected_index: Option<usize>,
    on_select: F,
) -> SegmentedControl
where
    F: Fn(usize, &mut Window, &mut App) + 'static,
{
    let mut ctrl = SegmentedControl::new_optional(id, selected_index).on_select(on_select);
    for lbl in labels {
        ctrl = ctrl.option(*lbl);
    }
    ctrl
}

/// 紧凑分段控件外托（仅保留给含折行 `flex_wrap` 或复合计数徽章的极少数场景）。
pub fn segmented_wrap(cx: &App) -> Div {
    let t = cx.theme();
    h_flex()
        .flex_shrink_0()
        .items_center()
        .p(px(2.))
        .gap(px(2.))
        .rounded(t.radius + px(2.))
        .bg(t.muted.opacity(0.72))
        .border_1()
        .border_color(t.border.opacity(0.5))
}

/// 紧凑分段控件单项（配合 `segmented_wrap` 用于折行或复合徽章场景，随主题 `indicator` 变形）。
pub fn segmented_item(id: impl Into<ElementId>, active: bool, cx: &App) -> Stateful<Div> {
    let t = cx.theme();
    let dark = t.is_dark();
    let ts = type_scale(cx);
    let style = active_style(cx);
    let hover_bg = t.background.opacity(0.55);
    let press_bg = t.secondary_active;
    h_flex()
        .id(id)
        .flex_shrink_0()
        .h((ts.compact + px(11.)).max(px(23.)))
        .px_2p5()
        .gap_1()
        .items_center()
        .rounded(t.radius)
        .text_size(ts.compact)
        .when(active, |e| {
            let e = match style.indicator {
                ThemeIndicatorStyle::Bar => e
                    .bg(t.popover)
                    .border_1()
                    .border_color(elevated_border(cx))
                    .shadow(vec![
                        BoxShadow::new(px(0.), px(1.), surface_inset_highlight(cx, false)).inset(),
                        BoxShadow::new(
                            px(0.),
                            px(1.),
                            drop_shadow_ink(cx).opacity(if dark { 0.25 } else { 0.05 }),
                        )
                        .blur_radius(px(3.)),
                    ]),
                ThemeIndicatorStyle::Seal => e
                    .bg(t.primary.opacity(if dark { 0.22 } else { 0.12 }))
                    .border_1()
                    .border_color(t.primary.opacity(if dark { 0.72 } else { 0.62 })),
                ThemeIndicatorStyle::Glow => e
                    .bg(linear_gradient(
                        180.,
                        linear_color_stop(
                            mix_hsla(t.popover, t.primary, if dark { 0.28 } else { 0.15 }),
                            0.0,
                        ),
                        linear_color_stop(
                            mix_hsla(t.popover, t.primary, if dark { 0.12 } else { 0.06 }),
                            1.0,
                        ),
                    ))
                    .border_1()
                    .border_color(t.primary.opacity(if dark { 0.48 } else { 0.34 }))
                    .shadow(vec![
                        BoxShadow::new(
                            px(0.),
                            px(0.),
                            t.primary.opacity(if dark { 0.34 } else { 0.22 }),
                        )
                        .blur_radius(px(8.)),
                    ]),
                ThemeIndicatorStyle::Underline => e.border_b_2().border_color(t.primary),
            };
            e.text_color(t.foreground).font_weight(FontWeight::MEDIUM)
        })
        .when(!active, |e| {
            e.cursor_pointer()
                .text_color(t.muted_foreground)
                .hover(move |s| s.bg(hover_bg))
                .active(move |s| s.bg(press_bg))
        })
}

/// 现代圆角药丸状态标签（语义柔底 + 细描边 + 可选状态圆点）。
pub fn status_pill(label: impl Into<SharedString>, tone: Tone, with_dot: bool, cx: &App) -> Div {
    let t = cx.theme();
    let dark = t.is_dark();
    let ts = type_scale(cx);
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
        .text_size(ts.compact)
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

/// 紧凑语义徽章，统一使用 `6px` 圆角。
pub fn badge(label: impl Into<SharedString>, tone: Tone, cx: &App) -> Div {
    let t = cx.theme();
    let dark = t.is_dark();
    let ts = type_scale(cx);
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
        .text_size(ts.caption)
        .font_weight(FontWeight::MEDIUM)
        .child(label.into())
}

/// 静音圆角等宽数字计数徽标，用于目录与分组右侧数量（开启 `tnum` 防止列宽跳动）。
pub fn count_badge(count: usize, cx: &App) -> Div {
    let t = cx.theme();
    let ts = type_scale(cx);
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
        .font_family(t.mono_font_family.clone())
        .font_features(tabular_figures())
        .text_size(ts.micro)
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

/// 列表内分组标题行，替代沉重的二级工具栏嵌套。
pub fn section_header(title: impl Into<SharedString>, count: Option<usize>, cx: &App) -> Div {
    let ts = type_scale(cx);
    h_flex()
        .h(px(28.))
        .flex_shrink_0()
        .px_3()
        .gap_2()
        .items_center()
        .border_b_1()
        .border_color(cx.theme().border.opacity(0.65))
        .bg(cx.theme().muted.opacity(0.2))
        .text_size(ts.caption)
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(cx.theme().muted_foreground)
        .child(div().flex_1().min_w_0().truncate().child(title.into()))
        .when_some(count, |row, n| row.child(count_badge(n, cx)))
}

/// 底部或空态使用的键盘提示组合。
pub fn kbd_hint(keys: impl Into<SharedString>, caption: impl Into<SharedString>, cx: &App) -> Div {
    let ts = type_scale(cx);
    let caption: SharedString = caption.into();
    h_flex()
        .flex_shrink_0()
        .gap(px(4.))
        .items_center()
        .child(Kbd::label(keys.into()))
        .when(!caption.is_empty(), |row| {
            row.child(
                div()
                    .text_size(ts.caption)
                    .line_height((ts.caption + px(3.)).max(px(14.)))
                    .text_color(cx.theme().muted_foreground)
                    .child(caption),
            )
        })
}

/// 区分焦点面板激活选中色与失焦静默选中色的树/列表行容器（随主题 `indicator` 变形，0ms 瞬时响应）。
pub fn selectable_row_focused(
    id: impl Into<ElementId>,
    selected: bool,
    panel_focused: bool,
    cx: &App,
) -> Stateful<Div> {
    let t = cx.theme();
    let dark = t.is_dark();
    let accent = selection_accent(cx);
    let indicator = active_style(cx).indicator;
    let hover_bg = t.list_hover;
    let press_bg = t.secondary_active;
    h_flex()
        .id(id.into())
        .relative()
        .w_full()
        .flex_shrink_0()
        .h(px(30.))
        .px_2()
        .gap_1p5()
        .rounded(t.radius)
        .border_1()
        .cursor_pointer()
        .when(selected && panel_focused, |e| match indicator {
            ThemeIndicatorStyle::Bar => e
                .bg(t.list_active)
                .border_color(accent.opacity(0.45))
                .child(
                    div()
                        .absolute()
                        .left_0()
                        .top(px(6.))
                        .bottom(px(6.))
                        .w(px(3.))
                        .rounded_r(px(2.))
                        .bg(accent),
                ),
            ThemeIndicatorStyle::Seal => e
                .bg(accent.opacity(if dark { 0.18 } else { 0.10 }))
                .border_color(accent.opacity(if dark { 0.78 } else { 0.68 })),
            ThemeIndicatorStyle::Glow => e
                .bg(linear_gradient(
                    90.,
                    linear_color_stop(accent.opacity(if dark { 0.24 } else { 0.14 }), 0.0),
                    linear_color_stop(t.list_active.opacity(0.55), 1.0),
                ))
                .border_color(accent.opacity(if dark { 0.42 } else { 0.30 })),
            ThemeIndicatorStyle::Underline => e
                .bg(t.list_active.opacity(0.42))
                .border_color(transparent_black())
                .child(
                    div()
                        .absolute()
                        .bottom_0()
                        .left(px(6.))
                        .right(px(6.))
                        .h(px(2.))
                        .rounded_full()
                        .bg(accent),
                ),
        })
        .when(selected && !panel_focused, |e| {
            e.bg(list_active_unfocused(cx))
                .border_color(t.border.opacity(0.8))
                .child(
                    div()
                        .absolute()
                        .left_0()
                        .top(px(7.))
                        .bottom(px(7.))
                        .w(px(2.))
                        .rounded_r(px(2.))
                        .bg(t.muted_foreground.opacity(0.55)),
                )
        })
        .when(!selected, |e| {
            e.border_color(transparent_black())
                .hover(move |s| s.bg(hover_bg))
                .active(move |s| s.bg(press_bg))
        })
}

/// 所有表格共用悬停、按压、激活选中、失焦静默选中和键盘焦点表现。
pub fn row(id: impl Into<ElementId>, selected: bool, focused: bool, cx: &App) -> Stateful<Div> {
    let t = cx.theme();
    let dark = t.is_dark();
    let indicator = active_style(cx).indicator;
    let hover_bg = t.list_hover;
    let press_bg = t.secondary_active;
    h_flex()
        .id(id)
        .relative()
        .w_full()
        .min_w_0()
        .flex_shrink_0()
        .overflow_hidden()
        .h(px(34.))
        .px_2()
        .gap_2()
        .rounded(t.radius)
        .border_1()
        .border_color(transparent_black())
        .cursor_pointer()
        .when(selected && focused, |e| match indicator {
            ThemeIndicatorStyle::Bar => e.bg(t.list_active).border_color(t.ring),
            ThemeIndicatorStyle::Seal => e
                .bg(t.primary.opacity(if dark { 0.18 } else { 0.10 }))
                .border_color(t.primary.opacity(if dark { 0.80 } else { 0.72 })),
            ThemeIndicatorStyle::Glow => e
                .bg(linear_gradient(
                    90.,
                    linear_color_stop(t.primary.opacity(if dark { 0.22 } else { 0.13 }), 0.0),
                    linear_color_stop(t.list_active.opacity(0.6), 1.0),
                ))
                .border_color(t.ring.opacity(0.65)),
            ThemeIndicatorStyle::Underline => e
                .bg(t.list_active.opacity(0.45))
                .border_color(transparent_black())
                .child(
                    div()
                        .absolute()
                        .bottom_0()
                        .left(px(8.))
                        .right(px(8.))
                        .h(px(2.))
                        .rounded_full()
                        .bg(t.primary),
                ),
        })
        .when(selected && !focused, |e| {
            e.bg(list_active_unfocused(cx))
                .border_color(t.border.opacity(0.85))
        })
        .when(!selected && focused, |e| e.border_color(t.ring))
        .when(!selected, |e| {
            e.hover(move |s| s.bg(hover_bg))
                .active(move |s| s.bg(press_bg))
        })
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

/// 空状态只写事实和下一步，图标包裹在柔和圆徽中；开启装饰时底部轻柔点缀方印与诗句题款。
pub fn empty(glyph: &'static str, label: &'static str, note: &'static str, cx: &App) -> Div {
    let ts = type_scale(cx);
    let t = cx.theme();
    let preset = active_preset(cx);
    let show_ornament =
        ornaments_enabled(cx) && (!preset.seal.is_empty() || !preset.quote.is_empty());
    let ornament_el = if show_ornament {
        Some(
            h_flex()
                .mt_3()
                .gap_2()
                .items_center()
                .opacity(0.82)
                .when(!preset.seal.is_empty(), |row| {
                    row.child(seal_stamp(&preset.seal, t.primary, t.is_dark(), true, cx))
                })
                .when(!preset.quote.is_empty(), |row| {
                    row.child(
                        div()
                            .text_size(ts.caption)
                            .text_color(t.muted_foreground.opacity(0.85))
                            .child(preset.quote.clone()),
                    )
                }),
        )
    } else {
        None
    };
    let empty_backdrop = super::artwork::backdrop_layer_for_preset(
        preset,
        super::prefs::backdrop_intensity(cx) * 2.0,
        t.background,
        0.26,
        0.0,
    );
    v_flex()
        .relative()
        .overflow_hidden()
        .flex_1()
        .min_h_0()
        .items_center()
        .justify_center()
        .gap_2()
        .px_4()
        .text_color(t.muted_foreground)
        .when_some(empty_backdrop, |wrap, art| wrap.child(art))
        .child(
            v_flex()
                .relative()
                .items_center()
                .justify_center()
                .gap_2()
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_center()
                        .size(px(40.))
                        .rounded_full()
                        .bg(t.muted.opacity(0.65))
                        .border_1()
                        .border_color(t.border.opacity(0.6))
                        .child(icon(glyph).size(px(18.))),
                )
                .child(
                    div()
                        .text_size(ts.title)
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(t.foreground)
                        .child(label),
                )
                .child(
                    div()
                        .max_w(px(360.))
                        .text_size(ts.compact)
                        .text_center()
                        .child(note),
                )
                .when_some(ornament_el, |col, el| col.child(el)),
        )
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

/// 判断字段值是否为路径、URL、UUID/Hash、端口、耗时、字节数或时间戳等适合等宽与 `tnum` 对齐的文本。
fn is_mono_value(value: &str) -> bool {
    let v = value.trim();
    if v.is_empty() {
        return false;
    }
    if v.starts_with('/')
        || v.starts_with("http://")
        || v.starts_with("https://")
        || v.contains("::")
    {
        return true;
    }
    if (8..=40).contains(&v.len()) && v.bytes().all(|b| b.is_ascii_hexdigit()) {
        return true;
    }
    if v.len() == 36
        && v.as_bytes()[8] == b'-'
        && v.as_bytes()[13] == b'-'
        && v.as_bytes()[18] == b'-'
        && v.as_bytes()[23] == b'-'
        && v.bytes().all(|b| b == b'-' || b.is_ascii_hexdigit())
    {
        return true;
    }
    if let Some((_, port)) = v.rsplit_once(':')
        && !port.is_empty()
        && port.len() <= 5
        && port.bytes().all(|b| b.is_ascii_digit())
    {
        return true;
    }
    for unit in ["ms", "KB", "MB", "GB", "TB", "B", "s"] {
        if let Some(num) = v.strip_suffix(unit) {
            let num = num.trim();
            if !num.is_empty() && num.bytes().all(|b| b.is_ascii_digit() || b == b'.') {
                return true;
            }
        }
    }
    let b = v.as_bytes();
    if b.len() >= 10
        && b[0..4].iter().all(u8::is_ascii_digit)
        && b[4] == b'-'
        && b[5..7].iter().all(u8::is_ascii_digit)
        && b[7] == b'-'
        && b[8..10].iter().all(u8::is_ascii_digit)
    {
        return true;
    }
    if b.len() >= 8
        && b[0..2].iter().all(u8::is_ascii_digit)
        && b[2] == b':'
        && b[3..5].iter().all(u8::is_ascii_digit)
        && b[5] == b':'
        && b[6..8].iter().all(u8::is_ascii_digit)
    {
        return true;
    }
    false
}

/// 路径、证据及错误均可原地复制原值（漫江碧色 Check 停留 1.2s）。ID 由所属详情面板按行提供。
pub fn field(index: usize, label: &str, value: String, cx: &App) -> Div {
    let mono = is_mono_value(&value);
    let ts = type_scale(cx);
    v_flex()
        .w_full()
        .min_w_0()
        .flex_shrink_0()
        .gap_1()
        .px_3()
        .py_1()
        .child(
            div()
                .w_full()
                .min_w_0()
                .text_size(ts.compact)
                .font_weight(FontWeight::MEDIUM)
                .text_color(cx.theme().muted_foreground)
                .child(label.to_owned()),
        )
        .child(
            h_flex()
                .w_full()
                .min_w_0()
                .gap_1()
                .items_center()
                .child(
                    text(("value", index), value.clone())
                        .text_size(ts.compact)
                        .when(mono, |el| {
                            el.font_family(cx.theme().mono_font_family.clone())
                                .font_features(tabular_figures())
                        }),
                )
                .child(
                    CopyButton::new(("copy", index))
                        .value(value)
                        .tooltip("复制全文"),
                ),
        )
}

/// 底部行内轻提示，用于表单或列表内的局部错误展示。
pub fn feedback(message: String, error: bool, cx: &App) -> Div {
    let ts = type_scale(cx);
    h_flex()
        .h(px(28.))
        .flex_shrink_0()
        .pl(px(68.))
        .pr_2()
        .gap_2()
        .items_center()
        .text_size(ts.compact)
        .text_color(if error {
            cx.theme().danger
        } else {
            cx.theme().muted_foreground
        })
        .when(error, |bar| bar.child(icon("circle-alert").size(px(14.))))
        .child(text("feedback", message.clone()))
        .when(error, |bar| {
            bar.child(
                CopyButton::new("copy-error")
                    .value(message)
                    .tooltip("复制错误信息"),
            )
        })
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
