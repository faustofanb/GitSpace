//! GitSpace 原生启动入口。恢复新版登记及本区需求，Git 扫描由用户发起。

mod preview;
mod repositories;
mod shell;
mod themes;
mod ui;

use gpui_kit::{
    AppContext, Bounds, TaskExt, WindowBackgroundAppearance, WindowBounds, WindowOptions,
    component::TitleBar, point, px, size,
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
    if mode.as_deref() == Some(std::ffi::OsStr::new("--gitspace-commit-msg")) {
        if let Some(path) = args.next()
            && args.next().is_none()
            && gitspace_workspace::commit_msg_editor(std::path::Path::new(&path)).is_ok()
        {
            return;
        }
        std::process::exit(1)
    }
    if mode.as_deref() == Some(std::ffi::OsStr::new("--mcp-workspace")) {
        let mut scope = gitspace_workspace::mcp::WorkspaceMcpScope::ActiveOnly;
        let mut ok = true;
        while let Some(flag) = args.next() {
            if flag == std::ffi::OsStr::new("--allow-multi-workspace") {
                scope = gitspace_workspace::mcp::WorkspaceMcpScope::MultiWorkspace;
            } else if flag == std::ffi::OsStr::new("--workspace-key") {
                match args.next().and_then(|v| v.into_string().ok()) {
                    Some(k) if !k.trim().is_empty() => {
                        scope = gitspace_workspace::mcp::WorkspaceMcpScope::Pinned(k);
                    }
                    _ => {
                        ok = false;
                        break;
                    }
                }
            } else {
                ok = false;
                break;
            }
        }
        if ok && gitspace_workspace::mcp::workspace_stdio_with_scope(scope).is_ok() {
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
            ui::prefs::UiPrefs::init(cx);
            gpui_kit::component::tooltip::TooltipDefaults::new()
                .with_show_delay(std::time::Duration::from_millis(360))
                .with_grace_period(std::time::Duration::from_millis(320))
                .with_move_transition(true)
                .install(cx);
            preview::register_actions(cx);
            cx.set_menus(vec![gpui_kit::Menu {
                name: "GitSpace".into(),
                items: vec![gpui_kit::MenuItem::action(
                    "退出 GitSpace",
                    preview::QuitApp,
                )],
                disabled: false,
            }]);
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
            let mut titlebar_opts = TitleBar::title_bar_options();
            #[cfg(target_os = "macos")]
            {
                // 顶栏高 38px，交通灯直径 12px，垂直居中 y = (38 - 12) / 2 = 13px。
                titlebar_opts.traffic_light_position = Some(point(px(14.0), px(13.0)));
            }
            let options = WindowOptions {
                titlebar: Some(titlebar_opts),
                is_resizable: true,
                window_min_size: Some(size(px(840.), px(540.))),
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                window_background: WindowBackgroundAppearance::Opaque,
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
