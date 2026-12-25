//! 远端服务器快捷运维独立输出控制台实体（`Entity<RemoteOpsConsoleView>`）。
//! 独立管理 ANSI 净化输出缓冲与滚动状态，仅在本控制台内容变更时局部重绘。

use super::*;

/// 远端运维抽屉内嵌的独立输出控制台视图。
pub(in crate::preview::ops) struct RemoteOpsConsoleView {
    output: Vec<String>,
    busy: bool,
    exit: Option<i32>,
    scroll: ScrollHandle,
}

impl RemoteOpsConsoleView {
    /// 创建空白的远端运维输出控制台。
    pub(super) fn new() -> Self {
        Self {
            output: Vec::new(),
            busy: false,
            exit: None,
            scroll: ScrollHandle::new(),
        }
    }

    /// 返回当前是否正在执行远端运维命令。
    pub(super) fn is_busy(&self) -> bool {
        self.busy
    }

    /// 标记命令开始，清空旧输出并写入可选标题行。
    pub(in crate::preview::ops) fn start(
        &mut self,
        header: Option<String>,
        cx: &mut Context<Self>,
    ) {
        self.busy = true;
        self.exit = None;
        self.output.clear();
        if let Some(line) = header {
            self.output.push(line);
        }
        self.scroll.scroll_to_bottom();
        cx.notify();
    }

    /// 追加已完成或脱敏的输出行并滚动到底部。
    pub(in crate::preview::ops) fn finish(
        &mut self,
        exit: Option<i32>,
        lines: Vec<String>,
        cx: &mut Context<Self>,
    ) {
        self.busy = false;
        self.exit = exit;
        self.output.extend(lines);
        self.scroll.scroll_to_bottom();
        cx.notify();
    }
}

impl Render for RemoteOpsConsoleView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = cx.theme();
        let exit_badge = self.exit.map(|code| {
            shell::badge(
                format!("退出码 {code}"),
                if code == 0 {
                    shell::Tone::Success
                } else {
                    shell::Tone::Danger
                },
                cx,
            )
        });
        let mut out_inner = v_flex()
            .w_full()
            .min_w_0()
            .p_2p5()
            .pr(px(16.))
            .gap(px(2.))
            .font_family(t.mono_font_family.clone())
            .text_xs()
            .line_height(px(17.));
        if self.output.is_empty() {
            out_inner = out_inner.child(
                div()
                    .w_full()
                    .min_w_0()
                    .whitespace_normal()
                    .text_color(t.muted_foreground)
                    .child("选择上方操作按钮执行远端运维命令，输出自动脱敏并去除 ANSI 控制符。"),
            );
        } else {
            for line in &self.output {
                out_inner = out_inner.child(
                    div()
                        .w_full()
                        .min_w_0()
                        .flex_shrink_0()
                        .whitespace_normal()
                        .child(line.clone()),
                );
            }
        }
        let out_box = div()
            .id("rops-output-scroll")
            .w_full()
            .min_h(px(220.))
            .max_h(px(420.))
            .overflow_y_scroll()
            .overflow_x_hidden()
            .track_scroll(&self.scroll)
            .bg(t.muted.opacity(0.24))
            .child(out_inner);
        let out_panel = div().relative().w_full().child(out_box).child(
            div().absolute().inset_0().child(
                Scrollbar::vertical(&self.scroll)
                    .id("rops-output-vbar")
                    .mode(ScrollbarMode::Always)
                    .viewport_from_layout(),
            ),
        );
        v_flex()
            .w_full()
            .rounded(px(8.))
            .border_1()
            .border_color(t.border)
            .overflow_hidden()
            .child(
                h_flex()
                    .px_2p5()
                    .py_1p5()
                    .gap_2()
                    .items_center()
                    .border_b_1()
                    .border_color(t.border.opacity(0.7))
                    .bg(t.muted.opacity(0.32))
                    .child(
                        div()
                            .text_xs()
                            .font_weight(FontWeight::MEDIUM)
                            .child("执行输出"),
                    )
                    .when(self.busy, |r| r.child(Spinner::new().xsmall()))
                    .when_some(exit_badge, |r, b| r.child(b))
                    .child(div().flex_1())
                    .child(
                        Button::new("rops-scroll-bottom")
                            .xsmall()
                            .ghost()
                            .icon(shell::icon("arrow-down").size(px(11.)))
                            .label("最新")
                            .tooltip("跳转到输出底部")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.scroll.scroll_to_bottom();
                                cx.notify();
                            })),
                    )
                    .child(
                        Button::new("rops-copy-out")
                            .xsmall()
                            .ghost()
                            .icon(shell::icon("copy").size(px(11.)))
                            .tooltip("复制全部输出")
                            .on_click(cx.listener(|this, _, _, cx| {
                                cx.write_to_clipboard(ClipboardItem::new_string(
                                    this.output.join("\n"),
                                ));
                            })),
                    )
                    .child(
                        Button::new("rops-clear-out")
                            .xsmall()
                            .ghost()
                            .label("清空")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.output.clear();
                                this.exit = None;
                                cx.notify();
                            })),
                    ),
            )
            .child(out_panel)
    }
}
