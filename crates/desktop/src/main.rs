//! GitSpace 原生启动入口。恢复新版登记及本区需求，Git 扫描由用户发起。

mod preview;
mod repositories;
mod shell;

use gpui_kit::{
    AppContext, Bounds, TaskExt, WindowBackgroundAppearance, WindowBounds, WindowOptions,
    component::TitleBar, px, size,
};

/// 装配组件、图标与窗口。关闭最后一个窗口时退出，不留下后台进程。
fn main() {
    let mut args = std::env::args_os().skip(1);
    let mode = args.next();
    if mode.as_deref() == Some(std::ffi::OsStr::new("--gitspace-sequence")) {
        if let Some(path) = args.next()
            && args.next().is_none()
            && gitspace_workspace::sequence_editor(std::path::Path::new(&path)).is_ok()
        {
            return;
        }
        std::process::exit(1)
    }
    if mode.as_deref() == Some(std::ffi::OsStr::new("--mcp-workspace")) {
        if args.next().is_none() && gitspace_workspace::mcp::workspace_stdio().is_ok() {
            return;
        }
        eprintln!("GitSpace 工作区级 MCP 启动或通信异常");
        std::process::exit(1);
    }
    if mode.as_deref() == Some(std::ffi::OsStr::new("--mcp-stdio")) {
        match args.next() {
            None => {
                if gitspace_workspace::mcp::workspace_stdio().is_ok() {
                    return;
                }
                eprintln!("GitSpace 工作区级 MCP 启动或通信异常");
                std::process::exit(1);
            }
            Some(id) => {
                if let Some(id) = id.into_string().ok()
                    && args.next().is_none()
                    && gitspace_workspace::mcp::stdio(&id).is_ok()
                {
                    return;
                }
                eprintln!("MCP 本机授权或传输失效，请在原工作区重新核对");
                std::process::exit(1);
            }
        }
    }
    gpui_kit::application()
        // 默认组件集缺少导轨和工具栏使用的 Lucide 图标，如 list-checks、git-branch。
        .with_assets(gpui_kit::assets::AllAssets)
        .run(|cx| {
            gpui_kit::init(cx);
            preview::register_actions(cx);
            cx.on_window_closed(|cx, _| {
                if cx.windows().is_empty() {
                    cx.quit();
                }
            })
            .detach();
            // 首屏给三栏和并排差异留出空间，小屏仍保留系统菜单栏和窗口边缘。
            let initial = cx
                .primary_display()
                .map(|display| {
                    let area = display.visible_bounds().size;
                    size(
                        (area.width - px(48.)).clamp(px(840.), px(1460.)),
                        (area.height - px(48.)).clamp(px(540.), px(920.)),
                    )
                })
                .unwrap_or(size(px(1180.), px(760.)));
            let bounds = Bounds::centered(None, initial, cx);
            let options = WindowOptions {
                is_resizable: true,
                window_min_size: Some(size(px(840.), px(540.))),
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                window_background: if cfg!(target_os = "macos") {
                    WindowBackgroundAppearance::Blurred
                } else {
                    WindowBackgroundAppearance::Opaque
                },
                ..TitleBar::window_options()
            };
            gpui_kit::open_window(options, cx, |window, cx| {
                window.set_window_title("GitSpace");
                cx.new(|cx| preview::AppShell::new(window, cx))
            })
            .detach_and_log_err(cx);
            cx.activate(true);
        });
}
