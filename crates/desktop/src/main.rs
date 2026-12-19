//! GitSpace 原生启动入口。恢复新版登记及本区需求，Git 扫描由用户发起。

mod preview;
mod repositories;
mod shell;

use gpui_kit::{
    AppContext, Bounds, TaskExt, WindowBounds, WindowOptions, component::TitleBar, px, size,
};

/// 装配组件、图标与窗口。关闭最后一个窗口时退出，不留下后台进程。
fn main() {
    gpui_kit::application()
        .with_assets(gpui_kit::assets::Assets)
        .run(|cx| {
            gpui_kit::init(cx);
            preview::register_actions(cx);
            cx.on_window_closed(|cx, _| {
                if cx.windows().is_empty() {
                    cx.quit();
                }
            })
            .detach();
            let bounds = Bounds::centered(None, size(px(1180.), px(760.)), cx);
            let options = WindowOptions {
                window_min_size: Some(size(px(840.), px(540.))),
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                ..TitleBar::window_options()
            };
            gpui_kit::open_window(options, cx, |window, cx| {
                window.set_window_title("GitSpace");
                cx.new(|cx| preview::WorkspacePreview::new(window, cx))
            })
            .detach_and_log_err(cx);
            cx.activate(true);
        });
}
