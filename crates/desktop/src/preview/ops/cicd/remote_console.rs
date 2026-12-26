//! 远端服务器快捷运维独立输出控制台实体（`Entity<RemoteOpsConsoleView>`）。
//! 独立管理 ANSI 净化输出缓冲与滚动状态，仅在本控制台内容变更时局部重绘。

use super::*;

/// 远端运维控制台保留的最大输出行数上限。
const MAX_REMOTE_OPS_LINES: usize = 2000;

/// 远端运维抽屉内嵌的独立输出控制台视图。
pub(in crate::preview::ops) struct RemoteOpsConsoleView {
    output: Vec<String>,
    busy: bool,
    exit: Option<i32>,
    scroll: UniformListScrollHandle,
}

impl RemoteOpsConsoleView {
    /// 创建空白的远端运维输出控制台。
    pub(super) fn new() -> Self {
        Self {
            output: Vec::new(),
            busy: false,
            exit: None,
            scroll: UniformListScrollHandle::new(),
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
        cx.notify();
    }

    /// 追加已完成或脱敏的输出行（按 2,000 行上限裁剪旧行）并滚动到底部。
    pub(in crate::preview::ops) fn finish(
        &mut self,
        exit: Option<i32>,
        lines: Vec<String>,
        cx: &mut Context<Self>,
    ) {
        self.busy = false;
        self.exit = exit;
        self.output.extend(lines);
        if self.output.len() > MAX_REMOTE_OPS_LINES {
            let drop_n = self.output.len() - MAX_REMOTE_OPS_LINES;
            self.output.drain(0..drop_n);
        }
        if !self.output.is_empty() {
            self.scroll
                .scroll_to_item(self.output.len() - 1, ScrollStrategy::Bottom);
        }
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
        let out_panel = if self.output.is_empty() {
            div()
                .w_full()
                .min_h(px(220.))
                .p_2p5()
                .bg(t.muted.opacity(0.24))
                .font_family(t.mono_font_family.clone())
                .text_xs()
                .line_height(px(17.))
                .text_color(t.muted_foreground)
                .child("选择上方操作按钮执行远端运维命令，输出自动脱敏并去除 ANSI 控制符。")
                .into_any_element()
        } else {
            let lines = self.output.clone();
            let count = lines.len();
            let mono = t.mono_font_family.clone();
            uniform_list("rops-output-list", count, move |range, _, _| {
                range
                    .map(|ix| {
                        div()
                            .w_full()
                            .min_w_0()
                            .px_2p5()
                            .pr(px(16.))
                            .h(px(18.))
                            .font_family(mono.clone())
                            .text_xs()
                            .line_height(px(18.))
                            .whitespace_nowrap()
                            .overflow_hidden()
                            .text_ellipsis()
                            .child(lines[ix].clone())
                            .into_any_element()
                    })
                    .collect()
            })
            .track_scroll(&self.scroll)
            .w_full()
            .h(px(300.))
            .bg(t.muted.opacity(0.24))
            .into_any_element()
        };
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
                                if !this.output.is_empty() {
                                    this.scroll.scroll_to_item(
                                        this.output.len() - 1,
                                        ScrollStrategy::Bottom,
                                    );
                                }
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
