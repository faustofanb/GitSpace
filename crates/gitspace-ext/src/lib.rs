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
mod search_text;
pub mod settings_view;
pub mod sidebar;
pub mod sidebar_view;
pub mod state;
pub mod turns_panel;
pub mod watcher;
pub mod workspace_view;

use gitcomet_core::identity::{ProductBranding, ProductIdentity, ProductLinks, WindowKind};
use gitcomet_extension_api::{
    BarItemLocation, BottomPanelDescriptor, ChromeDescriptor, CommandContext, CommandDescriptor,
    Extension, ExtensionId, HostedAction, HostedMenuItem, MenuLocation, Registrar,
    RepositoryViewDescriptor, SettingsPageDescriptor, SettingsTarget, ShellEvent,
    SidebarDecorator, SidebarProvider, SidebarTabDescriptor, StatusItemDescriptor, ViewTarget,
    WindowExtension, WindowHost,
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
use gitspace_workspace::{
    CommandRunTarget, app_display_name, batch_fetch_workspace, run_safe_hygiene_cleanup,
    sync_local_templates,
};

use crate::matrix_view::WorkspaceHubView;
use crate::review_view::AiReviewView;
use crate::settings_view::{GitSpaceSettingsSection, GitSpaceSettingsView};
use crate::sidebar::{sidebar_branch_overrides, sidebar_sections};
use crate::sidebar_view::WorkspaceSidebarView;
use crate::state::{
    GITSPACE_SIGNAL, GitSpaceState, build_workspace_switch_menu_items, execute_worktree_command,
    gitspace_state, notify_gitspace_changed, open_in_external_app, refresh_workspace_for,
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
pub const SETTINGS_APPEARANCE_PAGE: &str = "gitspace-appearance";
pub const SETTINGS_PAGE: &str = "gitspace-settings";
pub const SETTINGS_WORKFLOW_PAGE: &str = "gitspace-workflow";
pub const SETTINGS_REVIEW_PAGE: &str = "gitspace-review";
pub const SETTINGS_COMMANDS_PAGE: &str = "gitspace-commands";
pub const SETTINGS_GOVERNANCE_PAGE: &str = "gitspace-governance";
pub const SETTINGS_PLUGINS_MCP_PAGE: &str = "gitspace-plugins-mcp";

pub const ICON_REVIEW_PATH: &str = "extensions/local.gitspace.workspace/icons/review.svg";
pub const ICON_MATRIX_PATH: &str = "extensions/local.gitspace.workspace/icons/matrix.svg";
pub const ICON_WORKSPACE_PATH: &str = "extensions/local.gitspace.workspace/icons/workspace.svg";
pub const ICON_TURN_PATH: &str = "extensions/local.gitspace.workspace/icons/turn.svg";
pub const ICON_BRAND_PATH: &str = "extensions/local.gitspace.workspace/icons/gitspace.svg";

const ICON_BRAND_SVG: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16"><path d="M4.8 4.2 V11.8" stroke="currentColor" fill="none" stroke-width="1.6" stroke-linecap="round"/><path d="M4.8 9.6 C4.8 6.8 8.2 5.0 11.2 5.0" stroke="currentColor" fill="none" stroke-width="1.5" stroke-linecap="round"/><path d="M4.8 11.2 C7.2 11.2 8.8 10.4 11.2 10.4" stroke="currentColor" stroke-opacity="0.7" fill="none" stroke-width="1.35" stroke-linecap="round"/><circle cx="4.8" cy="4.0" r="1.7" fill="currentColor"/><circle cx="4.8" cy="12.0" r="1.7" fill="currentColor"/><circle cx="11.4" cy="10.4" r="1.45" fill="currentColor"/><rect x="9.6" y="3.2" width="3.6" height="3.6" rx="0.8" transform="rotate(45 11.4 5.0)" fill="currentColor"/></svg>"#;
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

    fn open_root_context_menu(&mut self, bounds: Bounds<Pixels>, cx: &mut Context<Self>) {
        let repo_opt = self.window.active_repository(cx).ok().flatten();
        let (ws_opt, pref_editor, ext_term) = {
            let s = self.state.read(cx);
            let ws = repo_opt
                .as_ref()
                .and_then(|r| s.workspace_for_path(r.workdir()))
                .cloned();
            (
                ws,
                s.settings.external_editor_app.clone(),
                s.settings.external_terminal_app.clone(),
            )
        };
        let Some(ws) = ws_opt else {
            self.open_switcher(bounds, cx);
            return;
        };

        let ws_root = ws.config.root_dir.clone();
        let ws_id = ws.config.id.clone();
        let is_root_tab = repo_opt
            .as_ref()
            .is_some_and(|r| gitcomet_ui_kit::workspace_chrome::is_workspace_root_tab(r.workdir()));
        let mut items: Vec<HostedMenuItem> = vec![HostedMenuItem::Header(
            format!("聚合根目录 · {ws_id}").into(),
        )];

        if !is_root_tab {
            let anchor_path = ws.config.existing_repo_paths().into_iter().next();
            let ws_cfg = ws.config.clone();
            let win_root = self.window.clone();
            let st_root = self.state.clone();
            let root_for_files = ws_root.clone();
            items.push(
                HostedMenuItem::action(HostedAction::new(
                    format!("返回聚合根目录标签 ({ws_id})"),
                    move |cx| {
                        crate::state::register_workspace_tab_from_config(&ws_cfg);
                        gitcomet_ui_kit::workspace_chrome::request_open_workspace_root_files(
                            root_for_files.clone(),
                        );
                        if let Some(ref p) = anchor_path {
                            let _ = win_root.open_workspace(vec![p.clone()], cx);
                        }
                        win_root
                            .notifier()
                            .notify(gitcomet_extension_api::Slot::Sidebar);
                        st_root.update(cx, |s, cx| {
                            s.invalidate_host_slots();
                            cx.notify();
                        });
                    },
                ))
                .with_icon("icons/folder.svg"),
            );
        }

        let root_browse = ws_root.clone();
        let st_browse = self.state.clone();
        let win_browse = self.window.clone();
        items.push(
            HostedMenuItem::action(HostedAction::new("在「文件」侧栏浏览聚合根目录", move |cx| {
                gitcomet_ui_kit::workspace_chrome::request_open_workspace_root_files(
                    root_browse.clone(),
                );
                win_browse
                    .notifier()
                    .notify(gitcomet_extension_api::Slot::Sidebar);
                st_browse.update(cx, |s, cx| {
                    s.invalidate_host_slots();
                    cx.notify();
                });
            }))
            .with_icon("icons/folder.svg"),
        );

        let root_term = ws_root.clone();
        let win_term = self.window.clone();
        let ext_term_c = ext_term.clone();
        items.push(
            HostedMenuItem::action(HostedAction::new("在聚合根目录打开内置终端", move |cx| {
                execute_worktree_command(
                    &root_term,
                    None,
                    None,
                    CommandRunTarget::Embedded,
                    &ext_term_c,
                    &win_term,
                    cx,
                );
            }))
            .with_icon("icons/terminal.svg"),
        );

        let root_ed = ws_root.clone();
        let win_ed = self.window.clone();
        let ed_disp = app_display_name(&pref_editor);
        items.push(
            HostedMenuItem::action(HostedAction::new(
                format!("用默认编辑器 ({ed_disp}) 打开根目录"),
                move |cx| {
                    if let Err(e) = open_in_external_app(&pref_editor, &root_ed) {
                        let _ = win_ed.notify(format!("打开根目录失败：{e}"), cx);
                    }
                },
            ))
            .with_icon("icons/open_external.svg"),
        );

        let root_finder = ws_root.clone();
        items.push(
            HostedMenuItem::action(HostedAction::new("在访达中显示聚合根目录", move |_cx| {
                let _ = open_in_external_app("Finder", &root_finder);
            }))
            .with_icon("icons/folder.svg"),
        );

        let existing_repos: Vec<_> = ws
            .overview
            .repositories
            .iter()
            .filter(|r| r.exists)
            .collect();
        if !existing_repos.is_empty() {
            items.push(HostedMenuItem::Separator);
            items.push(HostedMenuItem::Header("打开聚合子仓标签页".into()));
            for repo in existing_repos {
                let rp = repo.abs_path.clone();
                let win_r = self.window.clone();
                let lbl = format!("{} ({})", repo.name, repo.repo_id);
                items.push(
                    HostedMenuItem::action(HostedAction::new(lbl, move |cx| {
                        let _ = win_r.open_workspace(vec![rp.clone()], cx);
                    }))
                    .with_icon("icons/box.svg"),
                );
            }
        }

        let anchor = point(bounds.left(), (bounds.top() - px(4.0)).max(px(40.0)));
        let _ = self.window.open_menu(anchor, items, cx);
    }
}

impl Render for StatusStrip {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = self.window.theme(cx);
        let repo_opt = self.window.active_repository(cx).ok().flatten();
        let (ws_summary, active_context, is_root_context) = {
            let s = self.state.read(cx);
            let ws_opt = repo_opt
                .as_ref()
                .and_then(|r| s.workspace_for_path(r.workdir()));
            let summary = match ws_opt {
                Some(ws) => {
                    let open_anns = s.total_open_annotations(&ws.config.id);
                    format!(
                        "{} · {} 仓 · {} 任务 · {} 批注",
                        ws.config.id,
                        ws.overview.repositories.len(),
                        ws.overview.active_tasks.len(),
                        open_anns
                    )
                }
                None => "GitSpace · 切换工作区".to_string(),
            };
            let is_root = repo_opt
                .as_ref()
                .is_some_and(|repo| {
                    gitcomet_ui_kit::workspace_chrome::lookup_workspace_tab_raw(repo.workdir())
                        .is_some()
                });
            let ctx = repo_opt.as_ref().and_then(|repo| {
                let wd = repo.workdir();
                let canon = std::fs::canonicalize(wd).unwrap_or_else(|_| wd.to_path_buf());
                if let Some(ws_meta) =
                    gitcomet_ui_kit::workspace_chrome::lookup_workspace_tab_raw(&canon)
                {
                    return Some(format!("根目录 · {}", ws_meta.workspace_id));
                }
                if let Some(ws) = ws_opt {
                    for r in &ws.overview.repositories {
                        let r_canon = std::fs::canonicalize(&r.abs_path)
                            .unwrap_or_else(|_| r.abs_path.clone());
                        for wt in &r.worktrees {
                            let wt_canon =
                                std::fs::canonicalize(&wt.path).unwrap_or_else(|_| wt.path.clone());
                            if wt_canon == canon {
                                let branch = wt.branch.as_deref().unwrap_or("HEAD");
                                let short_branch = branch
                                    .strip_prefix("praxis/")
                                    .unwrap_or(branch);
                                let repo_tag = if wt_canon == r_canon {
                                    r.name.as_str()
                                } else {
                                    r.repo_id.as_str()
                                };
                                return Some(format!("{repo_tag} · {short_branch}"));
                            }
                        }
                        if r_canon == canon {
                            let branch = r
                                .worktrees
                                .first()
                                .and_then(|wt| wt.branch.as_deref())
                                .unwrap_or("HEAD");
                            return Some(format!("{} · {}", r.name, branch));
                        }
                    }
                }
                wd.file_name()
                    .map(|n| n.to_string_lossy().to_string())
            });
            (summary, ctx, is_root)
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
            .child(ws_summary)
            .child(svg_icon(
                "icons/chevron_up.svg",
                theme.colors.foreground.secondary,
                px(10.0),
            ));

        let switcher = design::with_click_bounds(
            "gitspace_status_pill".into(),
            trigger,
            cx,
            |this, _, bounds, _, cx| {
                this.open_switcher(bounds, cx);
            },
        );

        let mut strip = div()
            .flex()
            .items_center()
            .gap(px(6.0))
            .pl(px(4.0))
            .child(
                div()
                    .w(px(1.0))
                    .h(px(12.0))
                    .bg(theme.colors.stroke.subtle.opacity(0.7)),
            )
            .child(switcher);

        if let Some(ctx_label) = active_context {
            let ctx_icon = if is_root_context {
                "icons/folder.svg"
            } else {
                "icons/git_branch.svg"
            };
            let ctx_tip = if is_root_context {
                "当前位于聚合工作区根目录 — 点击浏览根目录文件、打开终端或切换子仓"
            } else {
                "当前位于子仓库标签 — 点击返回聚合根目录或切换其他子仓"
            };
            let ctx_chip = div()
                .id("gitspace_status_root_ctx")
                .max_w(px(340.0))
                .h(px(20.0))
                .px(px(6.0))
                .rounded(px(4.0))
                .hover_style(move |s| s.bg(theme.hover_overlay()))
                .cursor_pointer()
                .flex()
                .items_center()
                .gap(px(4.5))
                .text_size(theme.ui_text(11.0))
                .text_color(if is_root_context {
                    theme.colors.foreground.primary
                } else {
                    theme.colors.foreground.secondary
                })
                .gitcomet_tooltip(theme, ctx_tip.into())
                .child(svg_icon(
                    ctx_icon,
                    if is_root_context {
                        theme.colors.accent.foreground
                    } else {
                        theme.colors.foreground.secondary
                    },
                    px(11.5),
                ))
                .child(
                    div()
                        .min_w_0()
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .text_ellipsis()
                        .child(ctx_label),
                );
            let ctx_btn = design::with_click_bounds(
                "gitspace_status_root_ctx".into(),
                ctx_chip,
                cx,
                |this, _, bounds, _, cx| {
                    this.open_root_context_menu(bounds, cx);
                },
            );
            strip = strip
                .child(
                    div()
                        .w(px(1.0))
                        .h(px(11.0))
                        .bg(theme.colors.stroke.subtle.opacity(0.55)),
                )
                .child(ctx_btn);
        }

        strip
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
            .pr(px(6.0))
            .py(px(2.0))
            .flex()
            .items_center()
            .gap(px(6.0))
            .text_size(theme.ui_text(12.0))
            .child(
                img("brand/mark.svg")
                    .size(px(18.0))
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
                    .bg(theme.colors.stroke.subtle.opacity(0.75)),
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

        // Keep explicit_workspace_root in sync when clicking between side-by-side Workspace Root Tabs!
        let ws_meta = gitcomet_ui_kit::workspace_chrome::lookup_workspace_tab_raw(&canon_wd);
        let detected_root = ws_meta
            .as_ref()
            .map(|m| m.workspace_root.clone())
            .or_else(|| model.read(cx).find_workspace_root(&canon_wd));
        if let Some(ref root) = detected_root {
            // Auto-register Workspace Root Tab metadata on session restore when opening a workspace's
            // root directory (if it has its own `.git`, e.g. `aotu`) OR its first anchor sub-repo.
            if ws_meta.is_none() {
                if let Ok(ws_cfg) = gitspace_workspace::WorkspaceConfig::load_from_dir(root) {
                    let canon_root = std::fs::canonicalize(root).unwrap_or_else(|_| root.clone());
                    let repos = ws_cfg.existing_repo_paths();
                    if canon_wd == canon_root {
                        gitcomet_ui_kit::workspace_chrome::register_workspace_tab(
                            &canon_wd,
                            gitcomet_ui_kit::workspace_chrome::WorkspaceTabMeta {
                                workspace_id: ws_cfg.id.clone(),
                                workspace_name: ws_cfg.name.clone(),
                                workspace_root: canon_root,
                                repo_count: repos.len(),
                            },
                        );
                    } else if repos.first().is_some_and(|first| {
                        std::fs::canonicalize(first).unwrap_or_else(|_| first.clone()) == canon_wd
                    }) {
                        crate::state::register_workspace_tab_from_config(&ws_cfg);
                    }
                }
            }
            let needs_root_sync = model.read(cx).explicit_workspace_root.as_ref() != Some(root);
            if needs_root_sync {
                model.update(cx, |s, cx| {
                    s.explicit_workspace_root = Some(root.clone());
                    s.invalidate_host_slots();
                    cx.notify();
                });
            }
        }

        let (needs_load, pending_view, default_view) = {
            let s = model.read(cx);
            let load = s.workspace_for_path(&wd).is_none()
                && s.find_workspace_root(&wd)
                    .is_some_and(|r| !s.loading_roots.contains(&r));
            let pending = s.pending_view_after_switch.as_ref().and_then(|(root, view)| {
                canon_wd.starts_with(root).then(|| view.clone())
            });
            let def_view = s.settings.workspace_default_view;
            (load, pending, def_view)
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
            // Open any additional aggregate workspaces passed via CLI as side-by-side root tabs.
            let extra_anchors = crate::state::take_initial_extra_workspace_anchors();
            if !extra_anchors.is_empty() {
                let _ = host.open_workspace(extra_anchors, cx);
                // Re-focus the primary workspace tab so the first CLI arg stays active.
                let _ = host.open_workspace(vec![canon_wd.clone()], cx);
            }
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
                Some("review") => {
                    if let Ok(cid) = extension_id().contribution(AI_REVIEW_VIEW) {
                        let _ = host.navigate(&repo, gitcomet_extension_api::ViewTarget::Extension(cid), cx);
                    }
                }
                _ => {
                    let view_id = match default_view {
                        gitspace_workspace::WorkspaceDefaultView::AiReview => AI_REVIEW_VIEW,
                        gitspace_workspace::WorkspaceDefaultView::WorkspaceHub => WORKSPACE_HUB_VIEW,
                        gitspace_workspace::WorkspaceDefaultView::AiWorkspace => AI_WORKSPACE_VIEW,
                    };
                    if let Ok(cid) = extension_id().contribution(view_id) {
                        let _ = host.navigate(&repo, gitcomet_extension_api::ViewTarget::Extension(cid), cx);
                    }
                }
            }
            if std::env::var("GITSPACE_OPEN_TURNS").ok().as_deref() == Some("1") {
                if let Ok(tcid) = extension_id().contribution(AI_TURNS_PANEL) {
                    let _ = host.open_bottom_panel(&repo, &tcid, cx);
                }
            }
            if let Ok(target) = std::env::var("GITSPACE_OPEN_SETTINGS") {
                let page_id: Option<&'static str> = match target.trim() {
                    "" | "0" => None,
                    "1" | "gitspace-appearance" => Some(SETTINGS_APPEARANCE_PAGE),
                    "gitspace-settings" => Some(SETTINGS_PAGE),
                    "gitspace-workflow" => Some(SETTINGS_WORKFLOW_PAGE),
                    "gitspace-review" => Some(SETTINGS_REVIEW_PAGE),
                    "gitspace-commands" => Some(SETTINGS_COMMANDS_PAGE),
                    "gitspace-governance" => Some(SETTINGS_GOVERNANCE_PAGE),
                    "gitspace-plugins-mcp" => Some(SETTINGS_PLUGINS_MCP_PAGE),
                    _ => Some(SETTINGS_PAGE),
                };
                if let Some(page_id) = page_id {
                    if let Ok(scid) = extension_id().contribution(page_id) {
                        let _ = host.open_settings_at(SettingsTarget::Extension(scid), cx);
                    }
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
                AI_WORKSPACE_VIEW,
                RepositoryViewDescriptor::new("AI 工作区", ICON_WORKSPACE_PATH, |context, _, cx| {
                    cx.new(|cx| AiWorkspaceView::new(context, cx)).into()
                }),
            )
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
                SETTINGS_APPEARANCE_PAGE,
                SettingsPageDescriptor::new(
                    "外观与布局",
                    "icons/palette.svg",
                    |context, _, cx| {
                        cx.new(|cx| {
                            GitSpaceSettingsView::new_section(
                                GitSpaceSettingsSection::BackdropLayout,
                                context,
                                cx,
                            )
                        })
                        .into()
                    },
                )
                .with_keywords(
                    "背景 背景图片 壁纸 透明 磨砂 高斯模糊 布局 侧边栏 密度 宽度 backdrop wallpaper blur frost sidebar layout",
                ),
            )
            .settings_page(
                SETTINGS_PAGE,
                SettingsPageDescriptor::new(
                    "工作区与应用",
                    "icons/folder_check.svg",
                    |context, _, cx| {
                        cx.new(|cx| {
                            GitSpaceSettingsView::new_section(
                                GitSpaceSettingsSection::WorkspaceApps,
                                context,
                                cx,
                            )
                        })
                        .into()
                    },
                )
                .with_keywords(
                    "gitspace workspace 聚合工作区 本机软件 默认编辑器 备选编辑器 外部终端 git路径 标签页 窗口 winc idea fork cmux",
                ),
            )
            .settings_page(
                SETTINGS_WORKFLOW_PAGE,
                SettingsPageDescriptor::new(
                    "需求与工作树",
                    "icons/git_worktree.svg",
                    |context, _, cx| {
                        cx.new(|cx| {
                            GitSpaceSettingsView::new_section(
                                GitSpaceSettingsSection::WorkflowAggregation,
                                context,
                                cx,
                            )
                        })
                        .into()
                    },
                )
                .with_keywords(
                    "praxis 需求 聚合 规则 工作树 工作流 前缀 分隔符 worktree workflow aggregation req",
                ),
            )
            .settings_page(
                SETTINGS_REVIEW_PAGE,
                SettingsPageDescriptor::new(
                    "审阅与 Agent",
                    "icons/eye.svg",
                    |context, _, cx| {
                        cx.new(|cx| {
                            GitSpaceSettingsView::new_section(
                                GitSpaceSettingsSection::ReviewAi,
                                context,
                                cx,
                            )
                        })
                        .into()
                    },
                )
                .with_keywords(
                    "智能审阅 代码阅读 树形目录 压缩空目录 语义对比 高危关键字 提交说明 提交模板 review ai agent codex claude dsh opencode antigravity cli diff tree difftastic",
                ),
            )
            .settings_page(
                SETTINGS_COMMANDS_PAGE,
                SettingsPageDescriptor::new(
                    "命令与联调",
                    "icons/terminal.svg",
                    |context, _, cx| {
                        cx.new(|cx| {
                            GitSpaceSettingsView::new_section(
                                GitSpaceSettingsSection::CommandsCompound,
                                context,
                                cx,
                            )
                        })
                        .into()
                    },
                )
                .with_keywords(
                    "命令 预设 终端 联调 编排 maven pnpm cmux command preset compound run",
                ),
            )
            .settings_page(
                SETTINGS_GOVERNANCE_PAGE,
                SettingsPageDescriptor::new(
                    "分支治理",
                    "icons/git_branch.svg",
                    |context, _, cx| {
                        cx.new(|cx| {
                            GitSpaceSettingsView::new_section(
                                GitSpaceSettingsSection::BranchGovernance,
                                context,
                                cx,
                            )
                        })
                        .into()
                    },
                )
                .with_keywords(
                    "分支 治理 清理 拉取 远端 过滤 受保护分支 pull cleanup branch remote governance",
                ),
            )
            .settings_page(
                SETTINGS_PLUGINS_MCP_PAGE,
                SettingsPageDescriptor::new(
                    "插件与 MCP",
                    "icons/box.svg",
                    |context, _, cx| {
                        cx.new(|cx| {
                            GitSpaceSettingsView::new_section(
                                GitSpaceSettingsSection::PluginsMcp,
                                context,
                                cx,
                            )
                        })
                        .into()
                    },
                )
                .with_keywords(
                    "插件 扩展 mcp 协议 账本 知识库 代码图谱 plugin extension ledger sqlite",
                ),
            )
            .status_item(
                "gitspace-status",
                StatusItemDescriptor::new(|window, _, cx| {
                    cx.new(|cx| StatusStrip::new(window, cx)).into()
                })
                .with_location(BarItemLocation::StatusBarStart),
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
        assert_eq!(registry.settings_pages().len(), 7);
        assert_eq!(registry.status_items().len(), 1);
        assert_eq!(registry.sidebar_providers().len(), 1);
        assert_eq!(registry.sidebar_decorators().len(), 1);
        assert_eq!(registry.commands().len(), 14);
    }
}
