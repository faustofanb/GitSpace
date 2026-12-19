//! 五个视图共用的窗口部件。只在这里定义面板、行状态、间距与主题语义。

use gpui_kit::{
    component::{
        ActiveTheme, Icon, Sizable,
        button::{Button, ButtonVariants},
        clipboard::Clipboard,
        h_flex,
        tooltip::Tooltip,
        v_flex,
    },
    prelude::FluentBuilder,
    *,
};

/// Kit 内置 24 单位、2 单位描边的 SVG，按 18 px 展示为 1.5 px 线条。
pub fn icon(name: &'static str) -> Icon {
    Icon::default()
        .path(format!("icons/{name}.svg"))
        .size(px(18.))
}

/// 仅在已登记且无待处理操作时允许需求与文档互切，其余位置保留静态标识。
pub fn rail(
    documents: bool,
    available: bool,
    switch: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    cx: &App,
) -> Div {
    let switch = std::rc::Rc::new(switch);
    let mut rail = v_flex().w(px(56.)).flex_shrink_0().items_center().gap_1();
    for (i, (name, glyph)) in [
        ("需求", "list-checks"),
        ("Git", "git-branch"),
        ("运维", "server"),
        ("文档", "book-open"),
        ("MCP", "plug"),
    ]
    .into_iter()
    .enumerate()
    {
        let selected = i == if documents { 3 } else { 0 };
        let implemented = matches!(i, 0 | 3);
        let enabled = implemented && !selected && available;
        let switch = switch.clone();
        rail = rail.child(
            v_flex()
                .id(("view", i))
                .items_center()
                .justify_center()
                .w(px(46.))
                .h(px(52.))
                .gap_1()
                .rounded(px(8.))
                .text_size(px(11.))
                .text_color(cx.theme().muted_foreground)
                .when(selected, |e| {
                    e.bg(cx.theme().sidebar_accent)
                        .text_color(cx.theme().sidebar_accent_foreground)
                })
                .when(enabled, |e| {
                    e.cursor_pointer()
                        .hover(|s| s.bg(cx.theme().list_hover))
                        .on_click(move |event, window, cx| switch(event, window, cx))
                })
                .when(!selected && !enabled, |e| e.opacity(0.65))
                .tooltip(move |window, cx| {
                    Tooltip::new(if selected || enabled {
                        name.to_owned()
                    } else if implemented {
                        "请先完成登记或当前操作".to_owned()
                    } else {
                        format!("{name} · 尚未开放")
                    })
                    .build(window, cx)
                })
                .child(icon(glyph))
                .child(name),
        );
    }
    rail
}

/// 内嵌面板采用细边和统一背景，子内容自行决定宽度。
pub fn panel(cx: &App) -> Div {
    v_flex()
        .h_full()
        .min_h_0()
        .min_w_0()
        .overflow_hidden()
        .rounded(px(9.))
        .border_1()
        .border_color(cx.theme().border)
        .bg(cx.theme().background)
}

/// 每栏固定标题基线，把当前对象和主操作留在一行。
pub fn toolbar(cx: &App) -> Div {
    h_flex()
        .h(px(38.))
        .flex_shrink_0()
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
pub fn pill(id: &'static str, text: String, active: bool) -> Button {
    let button = Button::new(id).small().rounded(px(14.)).label(text);
    if active {
        button.primary()
    } else {
        button.outline()
    }
}

/// 空状态只写事实和下一步，避免用示例数据填充。
pub fn empty(glyph: &'static str, label: &'static str, note: &'static str, cx: &App) -> Div {
    v_flex()
        .flex_1()
        .min_h_0()
        .items_center()
        .justify_center()
        .gap_2()
        .px_3()
        .text_color(cx.theme().muted_foreground)
        .child(icon(glyph))
        .child(
            div()
                .font_weight(FontWeight::MEDIUM)
                .text_color(cx.theme().foreground)
                .child(label),
        )
        .child(div().text_xs().text_center().child(note))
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

/// 路径、证据及错误均可复制原值。ID 由所属详情面板按行提供。
pub fn field(index: usize, label: &str, value: String, cx: &App) -> Div {
    v_flex()
        .flex_shrink_0()
        .gap_1()
        .px_3()
        .py_1()
        .child(
            div()
                .text_xs()
                .text_color(cx.theme().muted_foreground)
                .child(label.to_owned()),
        )
        .child(
            h_flex()
                .gap_1()
                .child(text(("value", index), value.clone()))
                .child(
                    Clipboard::new(("copy", index))
                        .value(value)
                        .tooltip("复制全文"),
                ),
        )
}

/// 底部使用一行轻提示，错误不占用主操作位置。
pub fn feedback(message: String, error: bool, cx: &App) -> Div {
    h_flex()
        .h(px(28.))
        .flex_shrink_0()
        .pl(px(64.))
        .pr_2()
        .gap_2()
        .text_xs()
        .text_color(if error {
            cx.theme().danger
        } else {
            cx.theme().muted_foreground
        })
        .when(error, |bar| bar.child(icon("circle-alert")))
        .child(text("feedback", message.clone()))
        .when(error, |bar| {
            bar.child(
                Clipboard::new("copy-error")
                    .value(message)
                    .tooltip("复制错误信息"),
            )
        })
}
