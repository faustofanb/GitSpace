//! GitSpace compiled-in extension for GitComet.
//!
//! Provides Fork-inspired multi-repo workspace aggregation, 3-tier branch governance,
//! daily Git operations (checkout / cherry-pick / fetch / pull / push / create worktree /
//! conditional cleanup), native persistent settings, cross-repo AI review cockpit, and
//! per-turn AI shadow timeline — with all heavy commands executing off the UI thread.

pub mod design;
pub mod file_tree;
pub mod matrix_view;
pub mod review_view;
pub mod settings_view;
pub mod sidebar;
pub mod sidebar_view;
pub mod state;
pub mod turns_panel;
pub mod watcher;
pub mod workspace_view;

use gitcomet_core::identity::{ProductBranding, ProductIdentity, ProductLinks, WindowKind};
use gitcomet_extension_api::{
    BottomPanelDescriptor, ChromeDescriptor, CommandContext, CommandDescriptor, Extension,
    ExtensionId, MenuLocation, Registrar, RepositoryViewDescriptor, SettingsPageDescriptor,
    SettingsTarget, ShellEvent, SidebarDecorator, SidebarProvider, SidebarTabDescriptor,
    StatusItemDescriptor, ViewTarget, WindowExtension, WindowHost,
};
use gitcomet_ui_kit::gpui::prelude::*;
use gitcomet_ui_kit::gpui::{
    App, AsyncApp, Bounds, ClipboardItem, ColorExt, Context, Entity, FontWeight, Pixels,
    SharedString, Subscription, Window, div, img, point, px,
};
use gitcomet_ui_kit::icons::svg_icon;
use gitcomet_ui_kit::tooltip::GitCometTooltipExt as _;
use gitspace_review::ReviewStore;
use gitspace_turns::{TurnRepoInput, TurnSource, TurnStore};
use gitspace_workspace::{batch_fetch_workspace, run_safe_hygiene_cleanup, sync_local_templates};

use crate::matrix_view::WorkspaceHubView;
use crate::review_view::AiReviewView;
use crate::settings_view::GitSpaceSettingsView;
use crate::sidebar::{sidebar_branch_overrides, sidebar_sections};
use crate::sidebar_view::WorkspaceSidebarView;
use crate::state::{
    GITSPACE_SIGNAL, GitSpaceState, build_workspace_switch_menu_items, gitspace_state,
    notify_gitspace_changed, open_in_external_app, refresh_workspace_for,
};
use crate::turns_panel::AiTurnsPanel;
use crate::workspace_view::AiWorkspaceView;

pub const EXTENSION_ID: &str = "local.gitspace.workspace";
pub const DISPLAY_NAME: &str = "GitSpace";
pub const EXECUTABLE_NAME: &str = "gitspace";

pub const AI_REVIEW_VIEW: &str = "ai-review";
pub const WORKSPACE_HUB_VIEW: &str = "workspace-hub";
pub const AI_WORKSPACE_VIEW: &str = "ai-workspace";
pub const WORKSPACE_SIDEBAR_TAB: &str = "workspace-sidebar";
pub const AI_TURNS_PANEL: &str = "ai-turns";
pub const SETTINGS_PAGE: &str = "gitspace-settings";

pub const ICON_REVIEW_PATH: &str = "extensions/local.gitspace.workspace/icons/review.svg";
pub const ICON_MATRIX_PATH: &str = "extensions/local.gitspace.workspace/icons/matrix.svg";
pub const ICON_WORKSPACE_PATH: &str = "extensions/local.gitspace.workspace/icons/workspace.svg";
pub const ICON_TURN_PATH: &str = "extensions/local.gitspace.workspace/icons/turn.svg";
pub const ICON_BRAND_PATH: &str = "extensions/local.gitspace.workspace/icons/gitspace.svg";

const ICON_BRAND_SVG: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16"><rect x="4.4" y="4.4" width="7.2" height="7.2" rx="1.5" transform="rotate(45 8 8)" fill="none" stroke="currentColor" stroke-opacity="0.5" stroke-width="1"/><path d="M5.2 10.8 V9.2 C5.2 7.5 6.6 6.8 8 6.2 M10.8 10.8 V9.2 C10.8 7.5 9.4 6.8 8 6.2" stroke="currentColor" fill="none" stroke-width="1.5" stroke-linecap="round"/><circle cx="5.2" cy="11.3" r="1.55" fill="currentColor"/><circle cx="10.8" cy="11.3" r="1.55" fill="currentColor"/><polygon points="8,3.2 10.2,4.45 10.2,6.95 8,8.2 5.8,6.95 5.8,4.45" fill="currentColor"/></svg>"#;
const ICON_REVIEW_SVG: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16"><path d="M2 8l4 4 8-8" stroke="currentColor" fill="none" stroke-width="2"/></svg>"#;
const ICON_MATRIX_SVG: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16"><rect x="2" y="2" width="5" height="5" stroke="currentColor" fill="none" stroke-width="1.5"/><rect x="9" y="2" width="5" height="5" stroke="currentColor" fill="none" stroke-width="1.5"/><rect x="2" y="9" width="5" height="5" stroke="currentColor" fill="none" stroke-width="1.5"/><rect x="9" y="9" width="5" height="5" stroke="currentColor" fill="none" stroke-width="1.5"/></svg>"#;
const ICON_WORKSPACE_SVG: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16"><polygon points="8,1.8 13.5,4.9 13.5,11.1 8,14.2 2.5,11.1 2.5,4.9" stroke="currentColor" fill="none" stroke-width="1.4"/><circle cx="8" cy="8" r="2.2" fill="currentColor"/></svg>"#;
const ICON_TURN_SVG: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16"><circle cx="8" cy="8" r="5.5" stroke="currentColor" fill="none" stroke-width="1.5"/><path d="M8 5v3l2 1.5" stroke="currentColor" fill="none" stroke-width="1.5"/></svg>"#;

pub(crate) const BUILTIN_BACKDROP_DARK_PNG: &[u8] =
    include_bytes!("../assets/brand/backdrop-dark.png");
pub(crate) const BUILTIN_BACKDROP_LIGHT_PNG: &[u8] =
    include_bytes!("../assets/brand/backdrop-light.png");

/// Brand assets for the GitSpace desktop binary (original sapphire prism-constellation identity).
pub const BRANDING: ProductBranding = ProductBranding::new()
    .with_tagline("多仓聚合工作树治理 · 智能代码审阅 · 本地 MCP 协同工作台")
    .with_app_icon_png(include_bytes!("../assets/brand/app-icon.png"))
    .with_window_icon_png(include_bytes!("../assets/brand/window-icon.png"))
    .with_logo_svg(include_bytes!("../assets/brand/logo.svg"))
    .with_mark_svg(include_bytes!("../assets/brand/mark.svg"))
    .with_splash_backdrops_png(BUILTIN_BACKDROP_DARK_PNG, BUILTIN_BACKDROP_LIGHT_PNG);

pub fn extension_id() -> ExtensionId {
    ExtensionId::new(EXTENSION_ID).expect("valid GitSpace extension id")
}

pub fn identity() -> ProductIdentity {
    ProductIdentity::builder(DISPLAY_NAME, EXECUTABLE_NAME)
        .version(env!("CARGO_PKG_VERSION"))
        .macos_bundle_id("local.gitspace.desktop")
        .links(ProductLinks::default())
        .branding(BRANDING)
        .build()
        .expect("valid GitSpace identity")
}

struct StatusStrip {
    window: WindowHost,
    state: Entity<GitSpaceState>,
    _observe: Subscription,
}

impl StatusStrip {
    fn new(window: WindowHost, cx: &mut Context<Self>) -> Self {
        let state = gitspace_state(cx);
        let observe = cx.observe(&state, |_, _, cx| cx.notify());
        Self {
            window,
            state,
            _observe: observe,
        }
    }

    fn open_switcher(&mut self, bounds: Bounds<Pixels>, cx: &mut Context<Self>) {
        let preserve = extension_id()
            .contribution(AI_REVIEW_VIEW)
            .ok()
            .map(ViewTarget::Extension);
        let items = build_workspace_switch_menu_items(&self.window, preserve, true, cx);
        let anchor = point(bounds.left(), (bounds.top() - px(4.0)).max(px(40.0)));
        let _ = self.window.open_menu(anchor, items, cx);
    }
}

impl Render for StatusStrip {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = self.window.theme(cx);
        let repo_opt = self.window.active_repository(cx).ok().flatten();
        let label = match repo_opt
            .as_ref()
            .and_then(|r| self.state.read(cx).workspace_for_path(r.workdir()))
        {
            Some(ws) => {
                let open_anns = self.state.read(cx).total_open_annotations(&ws.config.id);
                format!(
                    "{} ({} 仓 · {} 任务 · {} 批注)",
                    ws.config.id,
                    ws.overview.repositories.len(),
                    ws.overview.active_tasks.len(),
                    open_anns
                )
            }
            None => "GitSpace · 切换工作区".to_string(),
        };

        let trigger = div()
            .id("gitspace_status_pill")
            .h(px(20.0))
            .px(px(6.0))
            .rounded(px(4.0))
            .hover_style(move |s| s.bg(theme.hover_overlay()))
            .cursor_pointer()
            .flex()
            .items_center()
            .gap(px(5.0))
            .text_size(theme.ui_text(11.0))
            .text_color(theme.colors.foreground.secondary)
            .gitcomet_tooltip(theme, "点击快速切换聚合工作区或打开工作台 / AI 轮次".into())
            .child(design::status_dot(theme.colors.status.success.foreground, 6.0))
            .child(label)
            .child(svg_icon(
                "icons/chevron_up.svg",
                theme.colors.foreground.secondary,
                px(10.0),
            ));

        design::with_click_bounds(
            "gitspace_status_pill".into(),
            trigger,
            cx,
            |this, _, bounds, _, cx| {
                this.open_switcher(bounds, cx);
            },
        )
    }
}

/// Calm, native macOS title-bar brand mark + 1-click aggregate workspace quick switcher
/// (always reachable from History, AI Review, and Workspace Hub views).
struct TitleBrand {
    window: WindowHost,
    state: Entity<GitSpaceState>,
    _observe: Subscription,
}

impl TitleBrand {
    fn new(window: WindowHost, cx: &mut Context<Self>) -> Self {
        let state = gitspace_state(cx);
        let observe = cx.observe(&state, |_, _, cx| cx.notify());
        Self {
            window,
            state,
            _observe: observe,
        }
    }

    fn open_workspace_switcher(&mut self, bounds: Bounds<Pixels>, cx: &mut Context<Self>) {
        let preserve = extension_id()
            .contribution(AI_REVIEW_VIEW)
            .ok()
            .map(ViewTarget::Extension);
        let items = build_workspace_switch_menu_items(&self.window, preserve, false, cx);
        let _ = self.window.open_menu(design::anchor_below(bounds), items, cx);
    }
}

impl Render for TitleBrand {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = self.window.theme(cx);
        let repo_opt = self.window.active_repository(cx).ok().flatten();
        let (ws_label, repo_cnt, ws_count) = {
            let s = self.state.read(cx);
            let ws_opt = repo_opt
                .as_ref()
                .and_then(|r| s.workspace_for_path(r.workdir()));
            let cur = ws_opt
                .map(|ws| ws.config.id.clone())
                .or_else(|| {
                    s.explicit_workspace_root
                        .as_ref()
                        .and_then(|p| p.file_name().map(|n| n.to_string_lossy().to_string()))
                });
            let r_cnt = ws_opt.map(|ws| ws.overview.repositories.len()).unwrap_or(0);
            (cur, r_cnt, s.known_workspaces.len())
        };

        let chip_label: SharedString = match ws_label {
            Some(id) => id.into(),
            None => "切换工作区".into(),
        };
        let tip: SharedString = if ws_count > 1 {
            format!("快速切换聚合工作区（已发现 {ws_count} 个工作区 · ⌥⌘W）").into()
        } else {
            "快速切换或打开聚合工作区（⌥⌘W）".into()
        };

        let mut switcher_chip = div()
            .id("gitspace_title_ws_switcher")
            .h(px(22.0))
            .px(px(7.0))
            .rounded(px(5.0))
            .border_1()
            .border_color(theme.colors.accent.foreground.opacity(if theme.is_dark { 0.30 } else { 0.22 }))
            .bg(theme.colors.accent.subtle_background.opacity(if theme.is_dark { 0.55 } else { 0.65 }))
            .hover_style(move |s| {
                s.bg(theme.colors.accent.subtle_background)
                    .border_color(theme.colors.accent.foreground.opacity(0.45))
            })
            .cursor_pointer()
            .flex()
            .items_center()
            .gap(px(5.0))
            .text_size(theme.ui_text(11.5))
            .text_color(theme.colors.foreground.emphasis)
            .gitcomet_tooltip(theme, tip)
            .child(svg_icon(
                "icons/swap.svg",
                theme.colors.accent.foreground,
                px(11.5),
            ))
            .child(
                div()
                    .max_w(px(110.0))
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_ellipsis()
                    .font_weight(FontWeight::MEDIUM)
                    .child(chip_label),
            );
        if repo_cnt > 0 {
            switcher_chip = switcher_chip.child(
                div()
                    .text_size(theme.ui_text(10.0))
                    .text_color(theme.colors.accent.foreground)
                    .child(format!("{repo_cnt}仓")),
            );
        }
        let switcher_chip = switcher_chip.child(svg_icon(
            "icons/chevron_down.svg",
            theme.colors.foreground.secondary,
            px(10.0),
        ));

        let switcher = design::with_click_bounds(
            "gitspace_title_ws_switcher".into(),
            switcher_chip,
            cx,
            |this, _, bounds, _, cx| {
                this.open_workspace_switcher(bounds, cx);
            },
        );

        div()
            .pl_2()
            .pr_1()
            .py(px(2.0))
            .flex()
            .items_center()
            .gap(px(6.0))
            .text_size(theme.ui_text(12.0))
            .child(
                img("brand/window-icon.png")
                    .size(px(18.0))
                    .rounded(px(4.5))
                    .flex_shrink_0(),
            )
            .child(
                div()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme.colors.foreground.emphasis)
                    .child("GitSpace"),
            )
            .child(
                div()
                    .w(px(1.0))
                    .h(px(12.0))
                    .bg(theme.colors.stroke.subtle),
            )
            .child(switcher)
    }
}

struct GitSpaceWindow {
    initial_navigated: bool,
}

impl GitSpaceWindow {
    fn sync_active_repository(&mut self, host: &WindowHost, cx: &mut App) {
        let Ok(Some(repo)) = host.active_repository(cx) else {
            return;
        };
        let wd = repo.workdir().to_path_buf();
        let canon_wd = std::fs::canonicalize(&wd).unwrap_or_else(|_| wd.clone());
        let model = gitspace_state(cx);
        let (needs_load, pending_view) = {
            let s = model.read(cx);
            let load = s.workspace_for_path(&wd).is_none()
                && s.find_workspace_root(&wd)
                    .is_some_and(|r| !s.loading_roots.contains(&r));
            let pending = s.pending_view_after_switch.as_ref().and_then(|(root, view)| {
                canon_wd.starts_with(root).then(|| view.clone())
            });
            (load, pending)
        };
        if needs_load {
            refresh_workspace_for(&wd, None, cx);
        }
        if let Some(target_view) = pending_view {
            model.update(cx, |s, _| {
                s.pending_view_after_switch = None;
            });
            let _ = host.navigate(&repo, target_view, cx);
        }
        if !self.initial_navigated {
            self.initial_navigated = true;
            match std::env::var("GITSPACE_INITIAL_VIEW").ok().as_deref() {
                Some("history") => {
                    // Stay on native History commit graph view.
                }
                Some("hub") => {
                    if let Ok(cid) = extension_id().contribution(WORKSPACE_HUB_VIEW) {
                        let _ = host.navigate(&repo, gitcomet_extension_api::ViewTarget::Extension(cid), cx);
                    }
                }
                Some("workspace") => {
                    if let Ok(cid) = extension_id().contribution(AI_WORKSPACE_VIEW) {
                        let _ = host.navigate(&repo, gitcomet_extension_api::ViewTarget::Extension(cid), cx);
                    }
                }
                _ => {
                    if let Ok(cid) = extension_id().contribution(AI_REVIEW_VIEW) {
                        let _ = host.navigate(&repo, gitcomet_extension_api::ViewTarget::Extension(cid), cx);
                    }
                }
            }
            if std::env::var("GITSPACE_OPEN_TURNS").ok().as_deref() == Some("1") {
                if let Ok(tcid) = extension_id().contribution(AI_TURNS_PANEL) {
                    let _ = host.open_bottom_panel(&repo, &tcid, cx);
                }
            }
            if std::env::var("GITSPACE_OPEN_SETTINGS").ok().as_deref() == Some("1") {
                if let Ok(scid) = extension_id().contribution(SETTINGS_PAGE) {
                    let _ = host.open_settings_at(SettingsTarget::Extension(scid), cx);
                }
            }
            let open_ws_sidebar = match std::env::var("GITSPACE_SIDEBAR_TAB").ok().as_deref() {
                Some("branches") | Some("files") => false,
                Some("workspace") => true,
                _ => model.read(cx).settings.layout.sidebar_default_workspace_tab,
            };
            if open_ws_sidebar {
                if let Ok(sbtid) = extension_id().contribution(WORKSPACE_SIDEBAR_TAB) {
                    let _ = host.show_sidebar_tab(&repo, &sbtid, cx);
                }
            }
            if let Ok(dir) = std::env::var("GITSPACE_OPEN_TERMINAL_DIR") {
                let trimmed = dir.trim();
                if !trimmed.is_empty() {
                    let cwd = std::path::PathBuf::from(trimmed);
                    let cmd = std::env::var("GITSPACE_OPEN_TERMINAL_CMD").ok();
                    let _ = match cmd.as_deref().map(str::trim).filter(|c| !c.is_empty()) {
                        Some(c) => host.open_terminal_with_command(&repo, &cwd, c, cx),
                        None => host.open_terminal(&repo, &cwd, cx),
                    };
                }
            }
        }
    }
}

impl WindowExtension for GitSpaceWindow {
    fn on_event(&mut self, event: &ShellEvent, host: &WindowHost, cx: &mut App) {
        match event {
            ShellEvent::RepositoryOpened(_)
            | ShellEvent::ActiveRepositoryChanged(_)
            | ShellEvent::StateChanged => {
                self.sync_active_repository(host, cx);
            }
            ShellEvent::ThemeChanged => {
                let is_dark = gitcomet_ui_kit::theme::AppTheme::current(cx).is_dark;
                crate::state::apply_backdrop_from_settings(is_dark, cx);
            }
            _ => {}
        }
    }
}

/// Compiled-in GitSpace extension registered into GitComet.
pub struct GitSpaceExtension;

impl Extension for GitSpaceExtension {
    fn id(&self) -> ExtensionId {
        extension_id()
    }

    fn register(&self, registrar: &mut Registrar) {
        registrar
            .repository_view(
                AI_REVIEW_VIEW,
                RepositoryViewDescriptor::new("智能审阅", ICON_REVIEW_PATH, |context, _, cx| {
                    cx.new(|cx| AiReviewView::new(context, cx)).into()
                }),
            )
            .repository_view(
                WORKSPACE_HUB_VIEW,
                RepositoryViewDescriptor::new("聚合工作台", ICON_MATRIX_PATH, |context, _, cx| {
                    cx.new(|cx| WorkspaceHubView::new(context, cx)).into()
                }),
            )
            .repository_view(
                AI_WORKSPACE_VIEW,
                RepositoryViewDescriptor::new("AI 工作区", ICON_WORKSPACE_PATH, |context, _, cx| {
                    cx.new(|cx| AiWorkspaceView::new(context, cx)).into()
                }),
            )
            .sidebar_tab(
                WORKSPACE_SIDEBAR_TAB,
                SidebarTabDescriptor::new("工作区", |context, _, cx| {
                    cx.new(|cx| WorkspaceSidebarView::new(context, cx)).into()
                })
                .with_icon(ICON_WORKSPACE_PATH),
            )
            .bottom_panel(
                AI_TURNS_PANEL,
                BottomPanelDescriptor::new("AI 轮次", ICON_TURN_PATH, |context, _, cx| {
                    cx.new(|cx| AiTurnsPanel::new(context, cx)).into()
                }),
            )
            .settings_page(
                SETTINGS_PAGE,
                SettingsPageDescriptor::new("GitSpace 配置", ICON_MATRIX_PATH, |context, _, cx| {
                    cx.new(|cx| GitSpaceSettingsView::new(context, cx)).into()
                })
                .with_keywords("gitspace workspace praxis fork review cleanup pull 需求 聚合 规则 编辑器 本机软件 清理 背景图片 壁纸 透明 磨砂 backdrop wallpaper"),
            )
            .status_item(
                "gitspace-status",
                StatusItemDescriptor::new(|window, _, cx| {
                    cx.new(|cx| StatusStrip::new(window, cx)).into()
                }),
            )
            .title_bar_brand(
                "gitspace-brand",
                ChromeDescriptor::new(|window, _, cx| {
                    cx.new(|cx| TitleBrand::new(window, cx)).into()
                }),
            )
            .sidebar_provider(
                "gitspace-workspace-sidebar",
                SidebarProvider::new(GITSPACE_SIGNAL.clone(), sidebar_sections),
            )
            .sidebar_decorator(
                "gitspace-branch-governance",
                SidebarDecorator::new(GITSPACE_SIGNAL.clone(), sidebar_branch_overrides),
            )
            .command(
                "refresh-workspace",
                CommandDescriptor::new("GitSpace: 刷新工作空间状态", "GitSpace", cmd_refresh)
                    .requiring_repository(),
            )
            .command(
                "batch-fetch-workspace",
                CommandDescriptor::new("GitSpace: 全仓抓取", "GitSpace", cmd_batch_fetch)
                    .requiring_repository(),
            )
            .command(
                "sync-local-templates",
                CommandDescriptor::new(
                    "GitSpace: 同步上游模板 → 本地模板",
                    "GitSpace",
                    cmd_sync_templates,
                )
                .requiring_repository(),
            )
            .command(
                "hygiene-clean-shells",
                CommandDescriptor::new("GitSpace: 清理空壳工作树目录", "GitSpace", cmd_clean_shells)
                    .requiring_repository(),
            )
            .command(
                "checkpoint-turn",
                CommandDescriptor::new("GitSpace: 拍一轮 AI 修改快照", "GitSpace", cmd_checkpoint_turn)
                    .requiring_repository(),
            )
            .command(
                "copy-ai-feedback",
                CommandDescriptor::new(
                    "GitSpace: 复制行间批注为 AI 提示词",
                    "GitSpace",
                    cmd_copy_feedback,
                )
                .requiring_repository(),
            )
            .command(
                "toggle-remote-filter",
                CommandDescriptor::new(
                    "GitSpace: 切换多客户远端分支过滤",
                    "GitSpace",
                    cmd_toggle_remote_filter,
                ),
            )
            .command(
                "open-in-fork",
                CommandDescriptor::new(
                    "GitSpace: 在外部 Git 工具（Fork）中打开",
                    "GitSpace",
                    cmd_open_in_fork,
                )
                .requiring_repository(),
            )
            .command(
                "open-settings",
                CommandDescriptor::new("GitSpace: 打开配置中心", "GitSpace", cmd_open_settings),
            )
            .command(
                "toggle-ai-turns",
                CommandDescriptor::new("GitSpace: 切换 AI 轮次时间线", "GitSpace", cmd_toggle_turns)
                    .requiring_repository(),
            )
            .command(
                "switch-workspace",
                CommandDescriptor::new(
                    "GitSpace: 快速切换聚合工作区",
                    "GitSpace",
                    cmd_switch_workspace,
                ),
            )
            .command(
                "nav-ai-review",
                CommandDescriptor::new("GitSpace: 切换至智能审阅", "GitSpace", cmd_nav_review)
                    .requiring_repository(),
            )
            .command(
                "nav-workspace-hub",
                CommandDescriptor::new("GitSpace: 切换至聚合工作台", "GitSpace", cmd_nav_hub)
                    .requiring_repository(),
            )
            .command(
                "nav-ai-workspace",
                CommandDescriptor::new("GitSpace: 切换至 AI 工作区（需求/知识库/代码图谱/插件）", "GitSpace", cmd_nav_ai_workspace)
                    .requiring_repository(),
            )
            .key_binding("secondary-alt-g", "refresh-workspace", None)
            .key_binding("secondary-alt-w", "switch-workspace", None)
            .key_binding("secondary-alt-t", "toggle-ai-turns", None)
            .key_binding("secondary-alt-1", "nav-ai-review", None)
            .key_binding("secondary-alt-2", "nav-workspace-hub", None)
            .key_binding("secondary-alt-3", "nav-ai-workspace", None)
            .menu_item(MenuLocation::Application, "switch-workspace")
            .menu_item(MenuLocation::Application, "open-settings")
            .menu_item(MenuLocation::RepositoryTab, "refresh-workspace")
            .menu_item(MenuLocation::RepositoryTab, "batch-fetch-workspace")
            .menu_item(MenuLocation::RepositoryTab, "sync-local-templates")
            .menu_item(MenuLocation::RepositoryTab, "checkpoint-turn")
            .menu_item(MenuLocation::RepositoryTab, "open-in-fork")
            .asset("icons/review.svg", ICON_REVIEW_SVG)
            .asset("icons/matrix.svg", ICON_MATRIX_SVG)
            .asset("icons/workspace.svg", ICON_WORKSPACE_SVG)
            .asset("icons/turn.svg", ICON_TURN_SVG)
            .asset("icons/gitspace.svg", ICON_BRAND_SVG);
    }

    fn window_opened(
        &self,
        host: WindowHost,
        _window: &mut Window,
        cx: &mut App,
    ) -> Option<Box<dyn WindowExtension>> {
        if host.kind() != WindowKind::Main {
            return None;
        }
        let model = gitspace_state(cx);
        let notifier = host.notifier();
        model.update(cx, |s, _| s.register_notifier(notifier));
        let is_dark = gitcomet_ui_kit::theme::AppTheme::current(cx).is_dark;
        crate::state::apply_backdrop_from_settings(is_dark, cx);
        let mut ext = GitSpaceWindow {
            initial_navigated: false,
        };
        ext.sync_active_repository(&host, cx);
        Some(Box::new(ext))
    }
}

fn cmd_refresh(context: CommandContext, _window: &mut Window, cx: &mut App) {
    if let Some(repo) = &context.repository {
        refresh_workspace_for(repo.workdir(), Some(&context.window), cx);
    }
}

fn cmd_batch_fetch(context: CommandContext, _window: &mut Window, cx: &mut App) {
    let Some(repo) = &context.repository else { return };
    let workdir = repo.workdir().to_path_buf();
    let model = gitspace_state(cx);
    let Some(ws) = model.read(cx).workspace_for_path(&workdir).cloned() else { return };
    let win = context.window.clone();
    let _ = win.notify("正在后台执行全仓 Fetch…", cx);
    cx.spawn(async move |cx: &mut AsyncApp| {
        let outcomes = cx
            .background_executor()
            .spawn(async move { batch_fetch_workspace(&ws.config) })
            .await;
        let ok = outcomes.iter().filter(|o| o.ok).count();
        let total = outcomes.len();
        let _ = cx.update(|cx| {
            let _ = win.notify(format!("全仓 Fetch 完成：{ok}/{total} 仓成功"), cx);
            refresh_workspace_for(&workdir, None, cx);
        });
    })
    .detach();
}

fn cmd_sync_templates(context: CommandContext, _window: &mut Window, cx: &mut App) {
    let Some(repo) = &context.repository else { return };
    let workdir = repo.workdir().to_path_buf();
    let model = gitspace_state(cx);
    let Some(ws) = model.read(cx).workspace_for_path(&workdir).cloned() else { return };
    let win = context.window.clone();
    let _ = win.notify("正在后台同步上游模板 → 本地模板…", cx);
    cx.spawn(async move |cx: &mut AsyncApp| {
        let res = cx
            .background_executor()
            .spawn(async move { sync_local_templates(&ws.config, None, true) })
            .await;
        let _ = cx.update(|cx| match res {
            Ok(list) => {
                let updated = list
                    .iter()
                    .filter(|o| o.status == gitspace_workspace::SyncStatus::Updated)
                    .count();
                let _ = win.notify(format!("模板同步完成：{updated}/{} 仓已更新", list.len()), cx);
                refresh_workspace_for(&workdir, None, cx);
            }
            Err(e) => {
                let _ = win.notify(format!("模板同步失败：{e}"), cx);
            }
        });
    })
    .detach();
}

fn cmd_clean_shells(context: CommandContext, _window: &mut Window, cx: &mut App) {
    let Some(repo) = &context.repository else { return };
    let workdir = repo.workdir().to_path_buf();
    let model = gitspace_state(cx);
    let Some(ws) = model.read(cx).workspace_for_path(&workdir).cloned() else { return };
    let win = context.window.clone();
    cx.spawn(async move |cx: &mut AsyncApp| {
        let res = cx
            .background_executor()
            .spawn(async move { run_safe_hygiene_cleanup(&ws.config, true, false) })
            .await;
        let _ = cx.update(|cx| match res {
            Ok(r) => {
                let _ = win.notify(format!("已清理 {} 个空壳目录", r.removed_empty_dirs), cx);
                refresh_workspace_for(&workdir, None, cx);
            }
            Err(e) => {
                let _ = win.notify(format!("清理失败：{e}"), cx);
            }
        });
    })
    .detach();
}

fn cmd_checkpoint_turn(context: CommandContext, _window: &mut Window, cx: &mut App) {
    let Some(repo) = &context.repository else { return };
    let model = gitspace_state(cx);
    let (db_path, ws_opt, req_opt) = {
        let s = model.read(cx);
        let ws = s.workspace_for_path(repo.workdir()).cloned();
        let req = ws.as_ref().and_then(|w| s.active_req_id(w));
        (s.db_path.clone(), ws, req)
    };
    let (Some(ws), Some(req_id)) = (ws_opt, req_opt) else { return };
    let Some(task) = ws.overview.active_tasks.iter().find(|t| t.req_id == req_id).cloned() else { return };
    let inputs: Vec<TurnRepoInput> = task
        .repos
        .iter()
        .map(|r| TurnRepoInput {
            repo_id: r.repo_id.clone(),
            worktree_path: r.worktree_path.clone(),
            branch: r.branch.clone(),
        })
        .collect();
    let win = context.window.clone();
    cx.spawn(async move |cx: &mut AsyncApp| {
        let res = cx
            .background_executor()
            .spawn(async move {
                let store = TurnStore::open(&db_path).map_err(|e| e.to_string())?;
                store
                    .checkpoint_turn(
                        &ws.config.id,
                        &task.req_id,
                        TurnSource::Manual,
                        Some("human"),
                        "快捷快照",
                        &[],
                        &inputs,
                        true,
                    )
                    .map_err(|e| e.to_string())
            })
            .await;
        let _ = cx.update(|cx| match res {
            Ok(rec) => {
                notify_gitspace_changed(cx);
                let _ = win.notify(format!("已记录 Turn #{}", rec.turn_number), cx);
            }
            Err(e) => {
                let _ = win.notify(format!("快照失败：{e}"), cx);
            }
        });
    })
    .detach();
}

fn cmd_copy_feedback(context: CommandContext, _window: &mut Window, cx: &mut App) {
    let Some(repo) = &context.repository else { return };
    let model = gitspace_state(cx);
    let (db_path, ws_opt, req_opt) = {
        let s = model.read(cx);
        let ws = s.workspace_for_path(repo.workdir()).cloned();
        let req = ws.as_ref().and_then(|w| s.active_req_id(w));
        (s.db_path.clone(), ws, req)
    };
    let (Some(ws), Some(req_id)) = (ws_opt, req_opt) else { return };
    if let Ok(store) = ReviewStore::open(&db_path) {
        if let Ok(md) = store.export_ai_feedback_markdown(&ws.config.id, &req_id) {
            cx.write_to_clipboard(ClipboardItem::new_string(md));
            let _ = context.window.notify("已复制 AI 审阅批注 Prompt", cx);
        }
    }
}

fn cmd_toggle_remote_filter(context: CommandContext, _window: &mut Window, cx: &mut App) {
    let model = gitspace_state(cx);
    let enabled = model.update(cx, |s, cx| {
        s.settings.hide_other_customer_remotes = !s.settings.hide_other_customer_remotes;
        let _ = s.save_settings();
        cx.notify();
        s.settings.hide_other_customer_remotes
    });
    notify_gitspace_changed(cx);
    let msg = if enabled {
        "已开启多客户远端分支过滤"
    } else {
        "已显示全部远端分支"
    };
    let _ = context.window.notify(msg, cx);
}

fn cmd_open_in_fork(context: CommandContext, _window: &mut Window, cx: &mut App) {
    if let Some(repo) = &context.repository {
        let app_name = gitspace_state(cx).read(cx).settings.external_git_app.clone();
        match open_in_external_app(&app_name, repo.workdir()) {
            Ok(()) => {
                let _ = context
                    .window
                    .notify(format!("已在 {app_name} 中打开当前仓库"), cx);
            }
            Err(e) => {
                let _ = context.window.notify(format!("唤起 {app_name} 失败：{e}"), cx);
            }
        }
    }
}

fn cmd_open_settings(context: CommandContext, _window: &mut Window, cx: &mut App) {
    if let Ok(cid) = extension_id().contribution(SETTINGS_PAGE) {
        let _ = context.window.open_settings_at(SettingsTarget::Extension(cid), cx);
    }
}

fn cmd_toggle_turns(context: CommandContext, _window: &mut Window, cx: &mut App) {
    let Some(repo) = &context.repository else { return };
    if let Ok(cid) = extension_id().contribution(AI_TURNS_PANEL) {
        if context.window.is_bottom_panel_open(repo, &cid, cx) {
            let _ = context.window.close_bottom_panel(repo, &cid, cx);
        } else {
            let _ = context.window.open_bottom_panel(repo, &cid, cx);
        }
    }
}

fn cmd_switch_workspace(context: CommandContext, _window: &mut Window, cx: &mut App) {
    let preserve = extension_id()
        .contribution(AI_REVIEW_VIEW)
        .ok()
        .map(ViewTarget::Extension);
    let items = build_workspace_switch_menu_items(&context.window, preserve, true, cx);
    let _ = context.window.open_menu(point(px(160.0), px(42.0)), items, cx);
}

fn cmd_nav_review(context: CommandContext, _window: &mut Window, cx: &mut App) {
    if let Some(repo) = &context.repository {
        if let Ok(cid) = extension_id().contribution(AI_REVIEW_VIEW) {
            let _ = context
                .window
                .navigate(repo, gitcomet_extension_api::ViewTarget::Extension(cid), cx);
        }
    }
}

fn cmd_nav_hub(context: CommandContext, _window: &mut Window, cx: &mut App) {
    if let Some(repo) = &context.repository {
        if let Ok(cid) = extension_id().contribution(WORKSPACE_HUB_VIEW) {
            let _ = context
                .window
                .navigate(repo, gitcomet_extension_api::ViewTarget::Extension(cid), cx);
        }
    }
}

fn cmd_nav_ai_workspace(context: CommandContext, _window: &mut Window, cx: &mut App) {
    if let Some(repo) = &context.repository {
        if let Ok(cid) = extension_id().contribution(AI_WORKSPACE_VIEW) {
            let _ = context
                .window
                .navigate(repo, gitcomet_extension_api::ViewTarget::Extension(cid), cx);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gitcomet_extension_api::Registry;

    #[test]
    fn gitspace_extension_registers_cleanly() {
        let registry = Registry::build(vec![Box::new(GitSpaceExtension)])
            .expect("GitSpace extension registration must succeed");
        assert_eq!(registry.repository_views().len(), 3);
        assert_eq!(registry.sidebar_tabs().len(), 1);
        assert_eq!(registry.bottom_panels().len(), 1);
        assert_eq!(registry.settings_pages().len(), 1);
        assert_eq!(registry.status_items().len(), 1);
        assert_eq!(registry.sidebar_providers().len(), 1);
        assert_eq!(registry.sidebar_decorators().len(), 1);
        assert_eq!(registry.commands().len(), 14);
    }
}
