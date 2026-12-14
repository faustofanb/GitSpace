//! Native, high-readability, operable & inline-editable GitSpace left sidebar tab (`工作区`).
//!
//! Replaces the rigid flat list limitation of generic extension sidebar rows with a bespoke,
//! responsive GPUI workspace navigator featuring:
//! - Instant client-side search + smart status filter pills (`全部`/`有改`/`置顶`/`待验`)
//! - Title-first or ID-first requirement cards (configurable) with crisp tabular badges
//! - 1-click inline actions on active cards: Pin, Inline Edit (rename title & status),
//!   Terminal (`内置终端` / `cmux`), Default Editor (`winc`), and full saved-command menus
//! - Collapsible, pinnable sub-repositories with direct terminal/editor buttons
//! - Quick workspace switcher & in-place `[⚙]` sidebar customization popover.

use std::collections::BTreeMap;
use std::path::PathBuf;

use gitcomet_extension_api::{
    HostedAction, HostedMenuItem, RepositoryViewContext, SettingsTarget, ViewTarget,
};
use gitcomet_ui_kit::TextInputChanged;
use gitcomet_ui_kit::components::{TextInput, TextInputOptions};
use gitcomet_ui_kit::gpui::prelude::*;
use gitcomet_ui_kit::gpui::{
    AsyncApp, Bounds, ClipboardItem, ColorExt, Context, Entity, FontWeight, KeyDownEvent,
    MouseButton, MouseDownEvent, Pixels, Point, Subscription, WeakEntity, Window, div, px,
};
use gitcomet_ui_kit::icons::svg_icon;
use gitcomet_ui_kit::tooltip::GitCometTooltipExt as _;
use gitspace_workflow::{
    CreateRequirementInput, UpdateRequirementInput, WorkflowStore, default_workflow_db_path,
};
use gitspace_workspace::{
    CommandRunTarget, GitSpaceSettings, SidebarDensity, SidebarReqTitleMode, TaskGroup,
    app_display_name, batch_fetch_workspace, praxis_status_label_zh, resolve_editor_for_repo_kind,
    sync_local_templates,
};

use crate::design;
use crate::state::{
    CachedWorkspace, GitSpaceState, apply_backdrop_from_settings, build_open_with_app_items,
    build_terminal_and_command_items_for_repo, build_workspace_switch_menu_items,
    execute_worktree_command, gitspace_state, notify_gitspace_changed, open_in_external_app,
    prompt_and_switch_workspace, prompt_pick_backdrop_image, refresh_workspace_for,
    switch_to_workspace,
};
use crate::{
    AI_REVIEW_VIEW, AI_WORKSPACE_VIEW, ICON_MATRIX_PATH, ICON_REVIEW_PATH, ICON_WORKSPACE_PATH,
    SETTINGS_APPEARANCE_PAGE, SETTINGS_PAGE, WORKSPACE_HUB_VIEW, extension_id,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ReqFilterMode {
    All,
    Dirty,
    Pinned,
    PendingAcceptance,
}

impl ReqFilterMode {
    fn label_zh(self) -> &'static str {
        match self {
            Self::All => "全部",
            Self::Dirty => "有改",
            Self::Pinned => "置顶",
            Self::PendingAcceptance => "待验",
        }
    }
}

#[derive(Clone, Debug)]
struct NativeReqOverlay {
    title: String,
    status: String,
    acceptance_status: String,
}

/// Dedicated high-readability GitSpace `工作区` sidebar tab.
pub struct WorkspaceSidebarView {
    context: RepositoryViewContext,
    state: Entity<GitSpaceState>,
    search_input: Entity<TextInput>,
    edit_title_input: Entity<TextInput>,
    filter_mode: ReqFilterMode,
    reqs_expanded: bool,
    repos_expanded: bool,
    workspaces_expanded: bool,
    /// Currently inline-edited REQ ID (if any).
    editing_req_id: Option<String>,
    /// Draft status chosen inside inline REQ editor.
    editing_status: String,
    /// Lightweight overlay from GitSpace v2 SQLite workflow store (`req_id -> meta`).
    native_overlay: BTreeMap<String, NativeReqOverlay>,
    loaded_overlay_ws: Option<String>,
    _subs: Vec<Subscription>,
}

impl WorkspaceSidebarView {
    pub fn new(context: RepositoryViewContext, cx: &mut Context<Self>) -> Self {
        let state = gitspace_state(cx);
        let search_input = cx.new(|cx| {
            TextInput::new_inert(
                TextInputOptions {
                    placeholder: "搜索需求、子仓或分支…".into(),
                    ..Default::default()
                },
                cx,
            )
        });
        let edit_title_input = cx.new(|cx| {
            TextInput::new_inert(
                TextInputOptions {
                    placeholder: "输入新的需求标题…".into(),
                    ..Default::default()
                },
                cx,
            )
        });

        let mut subs = Vec::new();
        subs.push(cx.observe(&state, |this, _, cx| {
            this.maybe_reload_overlay(cx);
            cx.notify();
        }));
        subs.push(cx.subscribe(
            &search_input,
            |_, _, _: &TextInputChanged, cx| cx.notify(),
        ));
        subs.push(cx.subscribe(
            &edit_title_input,
            |_, _, _: &TextInputChanged, cx| cx.notify(),
        ));

        let mut view = Self {
            context,
            state,
            search_input,
            edit_title_input,
            filter_mode: ReqFilterMode::All,
            reqs_expanded: true,
            repos_expanded: true,
            workspaces_expanded: false,
            editing_req_id: None,
            editing_status: "in_progress".to_string(),
            native_overlay: BTreeMap::new(),
            loaded_overlay_ws: None,
            _subs: subs,
        };
        view.maybe_reload_overlay(cx);
        view
    }

    fn current_workspace(&self, cx: &Context<Self>) -> Option<CachedWorkspace> {
        let wd = self.context.repository.workdir();
        self.state.read(cx).workspace_for_path(wd).cloned()
    }

    fn maybe_reload_overlay(&mut self, cx: &mut Context<Self>) {
        let Some(ws) = self.current_workspace(cx) else {
            return;
        };
        if self.loaded_overlay_ws.as_deref() == Some(ws.config.id.as_str()) {
            return;
        }
        self.reload_native_overlay(ws.config.id, ws.config.root_dir, cx);
    }

    fn reload_native_overlay(
        &mut self,
        ws_id: String,
        ws_root: PathBuf,
        cx: &mut Context<Self>,
    ) {
        self.loaded_overlay_ws = Some(ws_id.clone());
        cx.spawn(async move |view: WeakEntity<Self>, cx: &mut AsyncApp| {
            let map = cx
                .background_executor()
                .spawn(async move {
                    let db_path = default_workflow_db_path(&ws_id, &ws_root);
                    if !db_path.is_file() {
                        return BTreeMap::new();
                    }
                    let Ok(store) = WorkflowStore::open(&db_path) else {
                        return BTreeMap::new();
                    };
                    let Ok(reqs) = store.list_native_requirements(&ws_id) else {
                        return BTreeMap::new();
                    };
                    let mut out = BTreeMap::new();
                    for r in reqs {
                        out.insert(
                            r.req_id,
                            NativeReqOverlay {
                                title: r.title,
                                status: r.status,
                                acceptance_status: r.acceptance_status,
                            },
                        );
                    }
                    out
                })
                .await;
            let _ = view.update(cx, |this, cx| {
                this.native_overlay = map;
                cx.notify();
            });
        })
        .detach();
    }

    /// Short human-friendly REQ ID badge (`REQ-20261212-002` -> `1212-002`) for compact subtitle display.
    fn compact_req_code(req_id: &str) -> String {
        if let Some(rest) = req_id.strip_prefix("REQ-") {
            if rest.len() > 4 && rest.as_bytes()[0..4].iter().all(|b| b.is_ascii_digit()) {
                return rest[4..].to_string();
            }
            return rest.to_string();
        }
        req_id.to_string()
    }

    fn resolve_req_display<'a>(
        &'a self,
        task: &'a TaskGroup,
    ) -> (String, Option<String>, Option<String>, bool) {
        let derive_status = |raw: Option<String>, label: Option<String>| {
            if task.repos.is_empty() {
                if raw.as_deref() != Some("cancelled") {
                    return (
                        Some("completed".to_string()),
                        Some(praxis_status_label_zh("completed").to_string()),
                    );
                }
            } else if task.total_ahead_commits > 0
                && !matches!(raw.as_deref(), Some("completed" | "cancelled"))
            {
                return (
                    Some("verifying".to_string()),
                    Some(praxis_status_label_zh("verifying").to_string()),
                );
            }
            (raw, label)
        };

        if let Some(ov) = self.native_overlay.get(&task.req_id) {
            let title = if ov.title.trim().is_empty() {
                task.title.clone()
            } else {
                ov.title.clone()
            };
            let (st_raw, st_label) = derive_status(
                Some(ov.status.clone()),
                Some(praxis_status_label_zh(&ov.status).to_string()),
            );
            let pending_acc = ov.acceptance_status == "pending"
                || ov.acceptance_status == "pending_acceptance"
                || st_raw.as_deref() == Some("verifying");
            return (title, st_raw, st_label, pending_acc);
        }
        let title = if task.title.trim().is_empty() {
            task.req_id.clone()
        } else {
            task.title.clone()
        };
        if let Some(ref p) = task.praxis {
            let (st_raw, st_label) = derive_status(
                Some(p.status.clone()),
                Some(p.status_label_zh.clone()),
            );
            let pending_acc = p
                .acceptance_label_zh
                .as_deref()
                .is_some_and(|a| a.contains("待"))
                || st_raw.as_deref() == Some("verifying");
            (title, st_raw, st_label, pending_acc)
        } else {
            let (st_raw, st_label) = derive_status(
                Some("in_progress".to_string()),
                Some(praxis_status_label_zh("in_progress").to_string()),
            );
            let pending_acc = st_raw.as_deref() == Some("verifying");
            (title, st_raw, st_label, pending_acc)
        }
    }

    fn start_inline_edit(
        &mut self,
        req_id: String,
        current_title: String,
        current_status: String,
        cx: &mut Context<Self>,
    ) {
        self.editing_req_id = Some(req_id);
        self.editing_status = if current_status.is_empty() {
            "in_progress".to_string()
        } else {
            current_status
        };
        self.edit_title_input
            .update(cx, |inp, cx| inp.set_text(current_title, cx));
        cx.notify();
    }

    fn save_inline_edit(&mut self, task: TaskGroup, cx: &mut Context<Self>) {
        let Some(ws) = self.current_workspace(cx) else {
            return;
        };
        let new_title = self.edit_title_input.read(cx).text().trim().to_string();
        if new_title.is_empty() {
            let _ = self.context.window.notify("需求标题不能为空", cx);
            return;
        }
        let new_status = self.editing_status.clone();
        let ws_id = ws.config.id.clone();
        let ws_root = ws.config.root_dir.clone();
        let req_id = task.req_id.clone();
        let short_name = task.title.clone();
        let win = self.context.window.clone();
        let workdir = self.context.repository.workdir().to_path_buf();
        let (ext_dirs, enabled_plugins) = {
            let s = self.state.read(cx);
            (
                s.settings.external_plugin_dirs.clone(),
                s.settings.enabled_plugins.clone(),
            )
        };

        self.editing_req_id = None;
        cx.notify();

        cx.spawn(async move |view: WeakEntity<Self>, cx: &mut AsyncApp| {
            let res: Result<NativeReqOverlay, String> = cx
                .background_executor()
                .spawn(async move {
                    let db_path = default_workflow_db_path(&ws_id, &ws_root);
                    let store = WorkflowStore::open(&db_path).map_err(|e| e.to_string())?;
                    if store
                        .get_native_requirement(&req_id)
                        .map_err(|e| e.to_string())?
                        .is_none()
                    {
                        // Auto-create native overlay record without touching legacy .praxis DB.
                        let empty_legacy = std::collections::BTreeSet::new();
                        let _ = store
                            .create_requirement(
                                &ws_id,
                                &gitspace_workspace::WorkflowConfigRule::default(),
                                &empty_legacy,
                                CreateRequirementInput {
                                    req_id: Some(req_id.clone()),
                                    short_name: if short_name.trim().is_empty() {
                                        new_title.clone()
                                    } else {
                                        short_name
                                    },
                                    title: Some(new_title.clone()),
                                    description: String::new(),
                                    status: Some(new_status.clone()),
                                    ..Default::default()
                                },
                            )
                            .map_err(|e| e.to_string())?;
                    }
                    let updated = store
                        .update_requirement(UpdateRequirementInput {
                            req_id: req_id.clone(),
                            title: Some(new_title),
                            status: Some(new_status),
                            event_note: Some("侧边栏原地快捷编辑".to_string()),
                            ..Default::default()
                        })
                        .map_err(|e| e.to_string())?;
                    let ext_plugins = gitspace_plugin_api::discover_external_plugins(
                        Some(&ws_root),
                        &ext_dirs,
                        &enabled_plugins,
                    );
                    let _ = gitspace_plugin_api::dispatch_lifecycle_hook(
                        &ext_plugins,
                        gitspace_plugin_api::LifecycleHookEvent::RequirementUpdated,
                        &serde_json::json!({
                            "workspace_id": ws_id,
                            "req_id": updated.req_id,
                            "title": updated.title,
                            "status": updated.status,
                        }),
                    );
                    Ok(NativeReqOverlay {
                        title: updated.title,
                        status: updated.status,
                        acceptance_status: updated.acceptance_status,
                    })
                })
                .await;

            let _ = view.update(cx, |this, cx| match res {
                Ok(ov) => {
                    this.native_overlay.insert(task.req_id.clone(), ov);
                    let _ = win.notify(format!("已更新需求 {}", task.req_id), cx);
                    notify_gitspace_changed(cx);
                    refresh_workspace_for(&workdir, None, cx);
                    cx.notify();
                }
                Err(e) => {
                    let _ = win.notify(format!("保存需求失败：{e}"), cx);
                }
            });
        })
        .detach();
    }

    fn open_customization_menu(&mut self, bounds: Bounds<Pixels>, cx: &mut Context<Self>) {
        let layout = self.state.read(cx).settings.layout.clone();
        let state_e = self.state.clone();
        let win = self.context.window.clone();
        let repo = self.context.repository.clone();
        let workdir = repo.workdir().to_path_buf();

        let toggle_flag = |label: String,
                           checked: bool,
                           st: Entity<GitSpaceState>,
                           mutator: fn(&mut GitSpaceSettings)| {
            HostedMenuItem::action(HostedAction::new(label, move |cx| {
                st.update(cx, |s, cx| {
                    mutator(&mut s.settings);
                    let _ = s.save_settings();
                    cx.notify();
                });
                notify_gitspace_changed(cx);
            }))
            .with_icon(if checked {
                "icons/check.svg"
            } else {
                "icons/minus.svg"
            })
        };

        let mut items = vec![
            HostedMenuItem::Header("侧边栏显示风格".into()),
            toggle_flag(
                format!("行距密度：{}（点击切换）", layout.sidebar_density.label_zh()),
                layout.sidebar_density == SidebarDensity::Comfortable,
                state_e.clone(),
                |cfg| cfg.layout.sidebar_density = cfg.layout.sidebar_density.toggle(),
            ),
            toggle_flag(
                format!("需求排版：{}（点击切换）", layout.sidebar_req_title_mode.label_zh()),
                layout.sidebar_req_title_mode == SidebarReqTitleMode::TitleFirst,
                state_e.clone(),
                |cfg| cfg.layout.sidebar_req_title_mode = cfg.layout.sidebar_req_title_mode.toggle(),
            ),
            toggle_flag(
                "启动时默认打开「工作区」侧栏".to_string(),
                layout.sidebar_default_workspace_tab,
                state_e.clone(),
                |cfg| cfg.layout.sidebar_default_workspace_tab = !cfg.layout.sidebar_default_workspace_tab,
            ),
            HostedMenuItem::Separator,
            HostedMenuItem::Header("自定义侧栏模块".into()),
            toggle_flag(
                "显示顶部快捷视图切换".to_string(),
                layout.sidebar_show_quick_nav,
                state_e.clone(),
                |cfg| cfg.layout.sidebar_show_quick_nav = !cfg.layout.sidebar_show_quick_nav,
            ),
            toggle_flag(
                "显示活跃跨仓需求".to_string(),
                layout.sidebar_show_active_reqs,
                state_e.clone(),
                |cfg| cfg.layout.sidebar_show_active_reqs = !cfg.layout.sidebar_show_active_reqs,
            ),
            toggle_flag(
                "显示聚合子仓列表".to_string(),
                layout.sidebar_show_repos,
                state_e.clone(),
                |cfg| cfg.layout.sidebar_show_repos = !cfg.layout.sidebar_show_repos,
            ),
            toggle_flag(
                "显示快速切换工作区".to_string(),
                layout.sidebar_show_workspaces,
                state_e.clone(),
                |cfg| cfg.layout.sidebar_show_workspaces = !cfg.layout.sidebar_show_workspaces,
            ),
            toggle_flag(
                "AI 工作区默认收起重复需求列（单列宽屏模式）".to_string(),
                layout.workflow_list_collapsed,
                state_e.clone(),
                |cfg| cfg.layout.workflow_list_collapsed = !cfg.layout.workflow_list_collapsed,
            ),
            toggle_flag(
                "在「分支」页内联保留 GitSpace 摘要".to_string(),
                layout.sidebar_inline_summary_in_branches,
                state_e.clone(),
                |cfg| {
                    cfg.layout.sidebar_inline_summary_in_branches =
                        !cfg.layout.sidebar_inline_summary_in_branches
                },
            ),
            HostedMenuItem::Separator,
            HostedMenuItem::Header("全工作区快捷操作".into()),
        ];

        // Batch fetch + sync templates + reset all widths + open settings.
        let win_fetch = win.clone();
        let st_fetch = state_e.clone();
        let wd_fetch = workdir.clone();
        items.push(
            HostedMenuItem::action(HostedAction::new("全仓 Fetch 拉取远端", move |cx| {
                let Some(ws) = st_fetch.read(cx).workspace_for_path(&wd_fetch).cloned() else {
                    return;
                };
                let win_c = win_fetch.clone();
                let wd_c = wd_fetch.clone();
                let _ = win_c.notify("正在后台执行全仓 Fetch…", cx);
                cx.spawn(async move |cx: &mut AsyncApp| {
                    let outcomes = cx
                        .background_executor()
                        .spawn(async move { batch_fetch_workspace(&ws.config) })
                        .await;
                    let ok = outcomes.iter().filter(|o| o.ok).count();
                    let total = outcomes.len();
                    let _ = cx.update(|cx| {
                        let _ = win_c.notify(format!("全仓 Fetch 完成：{ok}/{total} 仓成功"), cx);
                        refresh_workspace_for(&wd_c, None, cx);
                    });
                })
                .detach();
            }))
            .with_icon("icons/arrow_down.svg"),
        );

        let win_sync = win.clone();
        let st_sync = state_e.clone();
        let wd_sync = workdir.clone();
        items.push(
            HostedMenuItem::action(HostedAction::new("同步上游模板 → 本地模板", move |cx| {
                let Some(ws) = st_sync.read(cx).workspace_for_path(&wd_sync).cloned() else {
                    return;
                };
                let win_c = win_sync.clone();
                let wd_c = wd_sync.clone();
                let _ = win_c.notify("正在同步上游模板 → 本地模板…", cx);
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
                            let _ = win_c.notify(
                                format!("模板同步完成：{updated}/{} 仓已更新", list.len()),
                                cx,
                            );
                            refresh_workspace_for(&wd_c, None, cx);
                        }
                        Err(e) => {
                            let _ = win_c.notify(format!("模板同步失败：{e}"), cx);
                        }
                    });
                })
                .detach();
            }))
            .with_icon("icons/swap.svg"),
        );

        let st_reset = state_e.clone();
        let win_reset = win.clone();
        items.push(HostedMenuItem::Separator);

        // Quick translucent background image controls.
        let bd_snap = state_e.read(cx).settings.backdrop.clone();
        items.push(HostedMenuItem::Header("透明背景图片".into()));
        let st_bd_toggle = state_e.clone();
        let win_bd_toggle = win.clone();
        let bd_toggle_label = if bd_snap.enabled {
            format!("✓ 透明背景图片：已开启（{}%）", bd_snap.opacity_percent())
        } else {
            "○ 启用透明背景图片".to_string()
        };
        items.push(
            HostedMenuItem::action(HostedAction::new(bd_toggle_label, move |cx| {
                let enabled_now = st_bd_toggle.update(cx, |s, cx| {
                    s.settings.backdrop.enabled = !s.settings.backdrop.enabled;
                    if s.settings.backdrop.enabled && !s.settings.backdrop.has_source() {
                        s.settings.backdrop.use_builtin_artwork = true;
                    }
                    let _ = s.save_settings();
                    cx.notify();
                    s.settings.backdrop.enabled
                });
                let is_dark = gitcomet_ui_kit::theme::AppTheme::current(cx).is_dark;
                apply_backdrop_from_settings(is_dark, cx);
                notify_gitspace_changed(cx);
                let _ = win_bd_toggle.notify(
                    if enabled_now {
                        "已开启透明背景图片"
                    } else {
                        "已关闭透明背景图片"
                    },
                    cx,
                );
            }))
            .with_icon("icons/palette.svg"),
        );

        let win_bd_pick = win.clone();
        items.push(
            HostedMenuItem::action(HostedAction::new("选择本地背景图片…", move |cx| {
                prompt_pick_backdrop_image(Some(win_bd_pick.clone()), cx, |_, _| {});
            }))
            .with_icon("icons/folder_plus.svg"),
        );

        if bd_snap.enabled {
            let st_bd_op = state_e.clone();
            let win_bd_op = win.clone();
            let next_op: f32 = match bd_snap.opacity_percent() {
                0..=18 => 0.26,
                19..=32 => 0.42,
                33..=52 => 0.60,
                _ => 0.14,
            };
            items.push(
                HostedMenuItem::action(HostedAction::new(
                    format!(
                        "切换背景可见度：当前 {}% → {}%",
                        bd_snap.opacity_percent(),
                        (next_op * 100.0).round() as u32
                    ),
                    move |cx| {
                        st_bd_op.update(cx, |s, cx| {
                            s.settings.backdrop.opacity = next_op;
                            let _ = s.save_settings();
                            cx.notify();
                        });
                        let is_dark = gitcomet_ui_kit::theme::AppTheme::current(cx).is_dark;
                        apply_backdrop_from_settings(is_dark, cx);
                        notify_gitspace_changed(cx);
                        let _ = win_bd_op.notify(
                            format!("背景可见度已调至 {}%", (next_op * 100.0).round() as u32),
                            cx,
                        );
                    },
                ))
                .with_icon("icons/eye.svg"),
            );

            let st_bd_frost = state_e.clone();
            let win_bd_frost = win.clone();
            let next_frost = bd_snap.frost.next();
            items.push(
                HostedMenuItem::action(HostedAction::new(
                    format!(
                        "切换面板磨砂：{} → {}",
                        bd_snap.frost.label_zh(),
                        next_frost.label_zh()
                    ),
                    move |cx| {
                        st_bd_frost.update(cx, |s, cx| {
                            s.settings.backdrop.frost = next_frost;
                            let _ = s.save_settings();
                            cx.notify();
                        });
                        let is_dark = gitcomet_ui_kit::theme::AppTheme::current(cx).is_dark;
                        apply_backdrop_from_settings(is_dark, cx);
                        notify_gitspace_changed(cx);
                        let _ = win_bd_frost
                            .notify(format!("面板磨砂已切换为：{}", next_frost.label_zh()), cx);
                    },
                ))
                .with_icon("icons/side_panel_left.svg"),
            );
        }

        let win_bd_cfg = win.clone();
        items.push(
            HostedMenuItem::action(HostedAction::new("背景与界面布局设置…", move |cx| {
                if let Ok(scid) = extension_id().contribution(SETTINGS_APPEARANCE_PAGE) {
                    let _ = win_bd_cfg.open_settings_at(SettingsTarget::Extension(scid), cx);
                }
            }))
            .with_icon("icons/palette.svg"),
        );

        items.push(HostedMenuItem::Separator);
        items.push(
            HostedMenuItem::action(HostedAction::new("恢复全部面板默认宽度与展开态", move |cx| {
                st_reset.update(cx, |s, cx| {
                    s.settings.layout.reset_all_pane_widths();
                    let _ = s.save_settings();
                    cx.notify();
                });
                notify_gitspace_changed(cx);
                let _ = win_reset.notify("已恢复全部面板默认宽度", cx);
            }))
            .with_icon("icons/refresh.svg"),
        );

        let win_cfg = win.clone();
        items.push(
            HostedMenuItem::action(HostedAction::new("聚合工作区与软件设置…", move |cx| {
                if let Ok(scid) = extension_id().contribution(SETTINGS_PAGE) {
                    let _ = win_cfg.open_settings_at(SettingsTarget::Extension(scid), cx);
                }
            }))
            .with_icon("icons/cog.svg"),
        );

        let _ = self
            .context
            .window
            .open_menu(design::anchor_below(bounds), items, cx);
    }

    fn build_req_context_menu(
        &self,
        ws: &CachedWorkspace,
        task: &TaskGroup,
        settings: &GitSpaceSettings,
        cur_title: String,
        cur_status: String,
        view_weak: WeakEntity<Self>,
    ) -> Vec<HostedMenuItem> {
        let target_dir = task
            .repos
            .first()
            .map(|r| r.worktree_path.clone())
            .unwrap_or_else(|| task.task_dir.clone());
        let first_repo_id = task.repos.first().map(|r| r.repo_id.clone());
        let first_repo_kind = task
            .repos
            .first()
            .map(|r| r.repo_kind.clone())
            .unwrap_or_else(|| "default".to_string());
        let first_repo_cfg = first_repo_id
            .as_deref()
            .and_then(|id| ws.config.find_repo(id));
        let tcmds = first_repo_cfg
            .map(|r| r.typecheck_commands.clone())
            .unwrap_or_default();
        let scmds = first_repo_cfg
            .map(|r| r.worktree_setup_commands.clone())
            .unwrap_or_default();
        let pref_editor = resolve_editor_for_repo_kind(settings, &first_repo_kind);

        let is_pinned = settings.layout.is_req_pinned(&ws.config.id, &task.req_id);
        let ws_id = ws.config.id.clone();
        let req_id_pin = task.req_id.clone();
        let req_id_edit = task.req_id.clone();
        let req_id_ai = task.req_id.clone();
        let req_id_rev = task.req_id.clone();
        let req_id_copy = task.req_id.clone();
        let win = self.context.window.clone();
        let repo = self.context.repository.clone();
        let state_e = self.state.clone();

        let mut items = vec![HostedMenuItem::Header(format!("需求 · {}", task.req_id).into())];

        let st_ai = state_e.clone();
        let ws_ai = ws_id.clone();
        let win_ai = win.clone();
        let repo_ai = repo.clone();
        items.push(
            HostedMenuItem::action(HostedAction::new("在 AI 工作区中打开（中心视图）", move |cx| {
                st_ai.update(cx, |s, cx| {
                    s.selected_req.insert(ws_ai.clone(), req_id_ai.clone());
                    s.pending_workspace_tab = Some("workflow");
                    cx.notify();
                });
                notify_gitspace_changed(cx);
                if let Ok(cid) = extension_id().contribution(AI_WORKSPACE_VIEW) {
                    let _ = win_ai.navigate(&repo_ai, ViewTarget::Extension(cid), cx);
                }
            }))
            .with_icon(ICON_WORKSPACE_PATH),
        );

        let st_rev = state_e.clone();
        let ws_rev = ws_id.clone();
        let win_rev = win.clone();
        let repo_rev = repo.clone();
        items.push(
            HostedMenuItem::action(HostedAction::new("进入跨仓智能审阅", move |cx| {
                st_rev.update(cx, |s, cx| {
                    s.selected_req.insert(ws_rev.clone(), req_id_rev.clone());
                    cx.notify();
                });
                notify_gitspace_changed(cx);
                if let Ok(cid) = extension_id().contribution(AI_REVIEW_VIEW) {
                    let _ = win_rev.navigate(&repo_rev, ViewTarget::Extension(cid), cx);
                }
            }))
            .with_icon(ICON_REVIEW_PATH),
        );

        let vw_edit = view_weak;
        items.push(
            HostedMenuItem::action(HostedAction::new("原地编辑标题与状态", move |cx| {
                let _ = vw_edit.update(cx, |this, cx| {
                    this.start_inline_edit(
                        req_id_edit.clone(),
                        cur_title.clone(),
                        cur_status.clone(),
                        cx,
                    );
                });
            }))
            .with_icon("icons/pencil.svg"),
        );

        let st_pin = state_e;
        let ws_pin = ws_id.clone();
        items.push(
            HostedMenuItem::action(HostedAction::new(
                if is_pinned { "取消置顶此需求" } else { "置顶此需求" },
                move |cx| {
                    st_pin.update(cx, |s, cx| {
                        s.settings.layout.toggle_req_pin(&ws_pin, &req_id_pin);
                        let _ = s.save_settings();
                        cx.notify();
                    });
                },
            ))
            .with_icon("icons/pin.svg"),
        );

        items.push(HostedMenuItem::Separator);
        items.push(HostedMenuItem::Header("终端与快捷命令".into()));
        items.extend(build_terminal_and_command_items_for_repo(
            target_dir.clone(),
            Some(&ws_id),
            first_repo_id.as_deref(),
            &first_repo_kind,
            &tcmds,
            &scmds,
            settings,
            Some(win.clone()),
            5,
        ));

        items.push(HostedMenuItem::Separator);
        items.push(HostedMenuItem::Header("打开工作树".into()));
        items.extend(build_open_with_app_items(
            target_dir,
            Some(&pref_editor),
            Some(&settings.backup_editor_app),
            Some(&settings.external_git_app),
            Some(win.clone()),
        ));

        let win_cp = win;
        items.push(HostedMenuItem::Separator);
        items.push(
            HostedMenuItem::action(HostedAction::new("复制需求 ID", move |cx| {
                cx.write_to_clipboard(ClipboardItem::new_string(req_id_copy.clone()));
                let _ = win_cp.notify("已复制需求 ID", cx);
            }))
            .with_icon("icons/copy.svg"),
        );
        items
    }

    fn open_menu_at(&self, pos: Point<Pixels>, items: Vec<HostedMenuItem>, cx: &mut Context<Self>) {
        if !items.is_empty() {
            let _ = self.context.window.open_menu(pos, items, cx);
        }
    }
}

impl Render for WorkspaceSidebarView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = self.context.window.theme(cx);
        let workdir = self.context.repository.workdir().to_path_buf();
        let (ws_opt, is_loading, settings, selected_req_id, known_workspaces) = {
            let s = self.state.read(cx);
            let root = s.find_workspace_root(&workdir);
            let loading = root.as_ref().is_some_and(|r| s.loading_roots.contains(r));
            let ws = s.workspace_for_path(&workdir).cloned();
            let sel = ws.as_ref().and_then(|w| s.active_req_id(w));
            (ws, loading, s.settings.clone(), sel, s.known_workspaces.clone())
        };
        let layout = &settings.layout;
        let compact = layout.sidebar_density == SidebarDensity::Compact;
        let card_pad_y = if compact { px(5.0) } else { px(7.0) };

        let Some(ws) = ws_opt else {
            return div()
                .size_full()
                .when(!theme.has_translucent_backdrop(), |d| {
                    d.bg(theme.colors.surface.chrome)
                })
                .p_3()
                .flex()
                .flex_col()
                .gap_2()
                .child(
                    div()
                        .text_size(theme.ui_text(12.5))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(theme.colors.foreground.emphasis)
                        .child(if is_loading {
                            "正在扫描聚合工作空间…"
                        } else {
                            "当前仓库不在聚合工作空间内"
                        }),
                )
                .child(
                    div()
                        .text_size(theme.ui_text(11.0))
                        .text_color(theme.colors.foreground.secondary)
                        .child("点击下方按钮可快速切换至已发现的聚合工作区目录。"),
                )
                .child(design::compact_action(
                    "gs_sb_pick_ws_empty",
                    Some("icons/folder_plus.svg"),
                    "选择聚合工作区目录…",
                    true,
                    false,
                    false,
                    None,
                    theme,
                    cx,
                    |this, _, _, cx| {
                        prompt_and_switch_workspace(this.context.window.clone(), None, cx);
                    },
                ));
        };

        let ws_id = ws.config.id.clone();
        let query = self.search_input.read(cx).text().trim().to_lowercase();
        let view_weak = cx.weak_entity();

        // 1. Top Workspace Switcher + Action Header.
        let ws_chip_label = format!("{} · {}仓", ws.config.id, ws.overview.repositories.len());
        let ws_switcher = design::dropdown_trigger(
            "gs_sb_ws_switcher",
            Some(ICON_WORKSPACE_PATH),
            ws_chip_label,
            if ws.overview.total_dirty_files > 0 {
                Some((
                    format!("{}改", ws.overview.total_dirty_files).into(),
                    theme.colors.status.warning,
                ))
            } else {
                None
            },
            true,
            format!("当前工作区：{}（点击快速切换）", ws.config.name),
            theme,
            cx,
            |this, _, bounds, _, cx| {
                let items = build_workspace_switch_menu_items(&this.context.window, None, false, cx);
                let _ = this
                    .context
                    .window
                    .open_menu(design::anchor_below(bounds), items, cx);
            },
        );

        let top_bar = div()
            .px_2()
            .pt_2()
            .pb_1()
            .flex()
            .items_center()
            .justify_between()
            .gap(px(4.0))
            .child(div().min_w_0().flex_shrink_1().child(ws_switcher))
            .child(
                div()
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .gap(px(2.0))
                    .child(design::icon_toolbar_btn(
                        "gs_sb_new_req",
                        "icons/plus.svg",
                        "新建跨仓需求与工作树",
                        false,
                        theme,
                        cx,
                        |this, _, _, cx| {
                            this.state.update(cx, |s, cx| {
                                s.pending_open_new_req = true;
                                s.pending_workspace_tab = Some("workflow");
                                cx.notify();
                            });
                            if let Ok(cid) = extension_id().contribution(AI_WORKSPACE_VIEW) {
                                let _ = this.context.window.navigate(
                                    &this.context.repository,
                                    ViewTarget::Extension(cid),
                                    cx,
                                );
                            }
                        },
                    ))
                    .child(design::icon_toolbar_btn(
                        "gs_sb_refresh",
                        "icons/refresh.svg",
                        "刷新聚合工作区与工作树状态",
                        is_loading,
                        theme,
                        cx,
                        |this, _, _, cx| {
                            this.loaded_overlay_ws = None;
                            this.maybe_reload_overlay(cx);
                            refresh_workspace_for(
                                this.context.repository.workdir(),
                                Some(&this.context.window),
                                cx,
                            );
                        },
                    ))
                    .child(design::icon_menu_btn(
                        "gs_sb_customize",
                        "icons/cog.svg",
                        "自定义侧栏风格、模块与布局",
                        theme,
                        cx,
                        |this, _, bounds, _, cx| {
                            this.open_customization_menu(bounds, cx);
                        },
                    )),
            );

        // 2. Optional Quick Navigation Bar (`智能审阅 | AI 工作区 | 聚合工作台`).
        let quick_nav_bar = if layout.sidebar_show_quick_nav {
            let nav_btn = |id: &'static str,
                           icon: &'static str,
                           label: &'static str,
                           target_view: &'static str,
                           cx: &mut Context<Self>| {
                div()
                    .id(id)
                    .flex_1()
                    .min_w_0()
                    .h(px(24.0))
                    .px(px(5.0))
                    .rounded(px(5.0))
                    .border_1()
                    .border_color(theme.colors.stroke.subtle.opacity(0.8))
                    .bg(theme.colors.surface.panel)
                    .hover_style(move |s| {
                        s.bg(theme.colors.surface.raised)
                            .border_color(theme.colors.accent.foreground.opacity(0.4))
                    })
                    .cursor_pointer()
                    .flex()
                    .items_center()
                    .justify_center()
                    .gap(px(4.0))
                    .text_size(theme.ui_text(11.0))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(theme.colors.foreground.primary)
                    .child(svg_icon(icon, theme.colors.accent.foreground, px(11.5)))
                    .child(
                        div()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis()
                            .child(label),
                    )
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if let Ok(cid) = extension_id().contribution(target_view) {
                            let _ = this.context.window.navigate(
                                &this.context.repository,
                                ViewTarget::Extension(cid),
                                cx,
                            );
                        }
                    }))
            };

            Some(
                div()
                    .px_2()
                    .pb_1()
                    .flex()
                    .items_center()
                    .gap(px(4.0))
                    .child(nav_btn(
                        "gs_sb_nav_aiws",
                        ICON_WORKSPACE_PATH,
                        "AI工作区",
                        AI_WORKSPACE_VIEW,
                        cx,
                    ))
                    .child(nav_btn(
                        "gs_sb_nav_review",
                        ICON_REVIEW_PATH,
                        "审阅",
                        AI_REVIEW_VIEW,
                        cx,
                    ))
                    .child(nav_btn(
                        "gs_sb_nav_hub",
                        ICON_MATRIX_PATH,
                        "工作台",
                        WORKSPACE_HUB_VIEW,
                        cx,
                    )),
            )
        } else {
            None
        };

        // 3. Instant Search Input + Smart Filter Chips.
        let total_reqs = ws.overview.active_tasks.len();
        let dirty_reqs = ws
            .overview
            .active_tasks
            .iter()
            .filter(|t| t.total_dirty_files > 0)
            .count();
        let pinned_reqs = ws
            .overview
            .active_tasks
            .iter()
            .filter(|t| layout.is_req_pinned(&ws_id, &t.req_id))
            .count();
        let pending_acc_reqs = ws
            .overview
            .active_tasks
            .iter()
            .filter(|t| self.resolve_req_display(t).3)
            .count();

        let filter_chip = |mode: ReqFilterMode, count: usize, active: bool, cx: &mut Context<Self>| {
            div()
                .id(format!("gs_sb_flt_{mode:?}"))
                .h(px(20.0))
                .px(px(6.0))
                .rounded(px(999.0))
                .cursor_pointer()
                .flex()
                .items_center()
                .gap(px(3.0))
                .bg(if active {
                    theme.colors.accent.subtle_background
                } else {
                    theme.colors.surface.canvas.opacity(0.0)
                })
                .border_1()
                .border_color(if active {
                    theme.colors.accent.foreground.opacity(0.4)
                } else {
                    theme.colors.stroke.subtle.opacity(0.6)
                })
                .hover_style(move |s| s.bg(theme.hover_overlay()))
                .text_size(theme.ui_text(10.5))
                .font_weight(if active {
                    FontWeight::MEDIUM
                } else {
                    FontWeight::NORMAL
                })
                .text_color(if active {
                    theme.colors.accent.foreground
                } else {
                    theme.colors.foreground.secondary
                })
                .child(mode.label_zh())
                .when(count > 0, |d| {
                    d.child(
                        div()
                            .text_size(theme.ui_text(9.5))
                            .text_color(if active {
                                theme.colors.accent.foreground
                            } else {
                                theme.colors.foreground.secondary.opacity(0.8)
                            })
                            .child(count.to_string()),
                    )
                })
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.filter_mode = mode;
                    cx.notify();
                }))
        };

        let search_block = div()
            .px_2()
            .pb(px(7.0))
            .border_b_1()
            .border_color(theme.colors.stroke.subtle)
            .flex()
            .flex_col()
            .gap(px(5.0))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(4.0))
                    .child(div().flex_1().min_w_0().child(self.search_input.clone()))
                    .when(!query.is_empty(), |d| {
                        d.child(design::icon_toolbar_btn(
                            "gs_sb_clear_search",
                            "icons/close.svg",
                            "清空筛选",
                            false,
                            theme,
                            cx,
                            |this, _, _, cx| {
                                this.search_input
                                    .update(cx, |inp, cx| inp.set_text(String::new(), cx));
                                cx.notify();
                            },
                        ))
                    }),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .flex_wrap()
                    .gap(px(4.0))
                    .child(filter_chip(
                        ReqFilterMode::All,
                        total_reqs,
                        self.filter_mode == ReqFilterMode::All,
                        cx,
                    ))
                    .child(filter_chip(
                        ReqFilterMode::Dirty,
                        dirty_reqs,
                        self.filter_mode == ReqFilterMode::Dirty,
                        cx,
                    ))
                    .child(filter_chip(
                        ReqFilterMode::Pinned,
                        pinned_reqs,
                        self.filter_mode == ReqFilterMode::Pinned,
                        cx,
                    ))
                    .child(filter_chip(
                        ReqFilterMode::PendingAcceptance,
                        pending_acc_reqs,
                        self.filter_mode == ReqFilterMode::PendingAcceptance,
                        cx,
                    )),
            );

        // 4. Scrollable Workspace Body.
        let mut body = div()
            .id("gs_sb_body_scroll")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .px_2()
            .py_2()
            .flex()
            .flex_col()
            .gap(px(10.0));

        // 4A. Active Cross-Repo Requirements Cards (Title-First + Operable + Inline Editable).
        if layout.sidebar_show_active_reqs {
            let mut tasks: Vec<&TaskGroup> = ws
                .overview
                .active_tasks
                .iter()
                .filter(|t| {
                    let (disp_title, _, st_zh, pending_acc) = self.resolve_req_display(t);
                    let pinned = layout.is_req_pinned(&ws_id, &t.req_id);
                    let matches_filter = match self.filter_mode {
                        ReqFilterMode::All => true,
                        ReqFilterMode::Dirty => t.total_dirty_files > 0,
                        ReqFilterMode::Pinned => pinned,
                        ReqFilterMode::PendingAcceptance => pending_acc,
                    };
                    if !matches_filter {
                        return false;
                    }
                    if query.is_empty() {
                        return true;
                    }
                    t.req_id.to_lowercase().contains(&query)
                        || disp_title.to_lowercase().contains(&query)
                        || st_zh
                            .as_deref()
                            .is_some_and(|s| s.to_lowercase().contains(&query))
                        || t.repos.iter().any(|r| {
                            r.repo_id.to_lowercase().contains(&query)
                                || r.branch
                                    .as_deref()
                                    .is_some_and(|b| b.to_lowercase().contains(&query))
                        })
                })
                .collect();

            // Pinned requirements float cleanly to top while preserving recency order.
            tasks.sort_by_key(|t| !layout.is_req_pinned(&ws_id, &t.req_id));

            let req_sec_header = div()
                .flex()
                .items_center()
                .justify_between()
                .px(px(2.0))
                .child(
                    div()
                        .id("gs_sb_toggle_reqs")
                        .cursor_pointer()
                        .flex()
                        .items_center()
                        .gap(px(4.0))
                        .text_size(theme.ui_text(11.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme.colors.foreground.secondary)
                        .child(svg_icon(
                            if self.reqs_expanded {
                                "icons/chevron_down.svg"
                            } else {
                                "icons/chevron_right.svg"
                            },
                            theme.colors.foreground.secondary,
                            px(10.0),
                        ))
                        .child(format!("活跃需求 ({})", tasks.len()))
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.reqs_expanded = !this.reqs_expanded;
                            cx.notify();
                        })),
                )
                .child(
                    div()
                        .id("gs_sb_toggle_title_mode")
                        .px(px(5.0))
                        .py(px(1.0))
                        .rounded(px(4.0))
                        .cursor_pointer()
                        .hover_style(move |s| s.bg(theme.hover_overlay()))
                        .text_size(theme.ui_text(10.0))
                        .text_color(theme.colors.foreground.secondary)
                        .gitcomet_tooltip(theme, "一键切换「标题优先 / 编号优先」排版".into())
                        .child(match layout.sidebar_req_title_mode {
                            SidebarReqTitleMode::TitleFirst => "标题优先 ⇄",
                            SidebarReqTitleMode::IdFirst => "编号优先 ⇄",
                        })
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.state.update(cx, |s, cx| {
                                s.settings.layout.sidebar_req_title_mode =
                                    s.settings.layout.sidebar_req_title_mode.toggle();
                                let _ = s.save_settings();
                                cx.notify();
                            });
                        })),
                );

            let mut req_sec = div().flex().flex_col().gap(px(5.0)).child(req_sec_header);

            if self.reqs_expanded {
                if tasks.is_empty() {
                    req_sec = req_sec.child(
                        div()
                            .px_2()
                            .py_2()
                            .rounded(px(6.0))
                            .border_1()
                            .border_color(theme.colors.stroke.subtle.opacity(0.6))
                            .text_size(theme.ui_text(11.0))
                            .text_color(theme.colors.foreground.secondary)
                            .child("无匹配需求（可清空筛选或点击顶部 + 新建）"),
                    );
                } else {
                    for (idx, task) in tasks.into_iter().enumerate() {
                        let is_selected = selected_req_id.as_deref() == Some(task.req_id.as_str());
                        let is_pinned = layout.is_req_pinned(&ws_id, &task.req_id);
                        let is_editing = self.editing_req_id.as_deref() == Some(task.req_id.as_str());
                        let (disp_title, status_raw, status_zh, _) = self.resolve_req_display(task);
                        let short_code = Self::compact_req_code(&task.req_id);
                        let primary_text = match layout.sidebar_req_title_mode {
                            SidebarReqTitleMode::TitleFirst => disp_title.clone(),
                            SidebarReqTitleMode::IdFirst => {
                                if disp_title == task.req_id {
                                    task.req_id.clone()
                                } else {
                                    format!("{} · {}", task.req_id, disp_title)
                                }
                            }
                        };
                        let status_dot_color = if task.has_detached {
                            theme.colors.status.danger.foreground
                        } else if task.total_dirty_files > 0 {
                            theme.colors.status.warning.foreground
                        } else {
                            theme.colors.status.success.foreground
                        };
                        let repo_tags: String = task
                            .repos
                            .iter()
                            .map(|r| r.repo_id.as_str())
                            .collect::<Vec<_>>()
                            .join(" · ");

                        let target_dir = task
                            .repos
                            .first()
                            .map(|r| r.worktree_path.clone())
                            .unwrap_or_else(|| task.task_dir.clone());
                        let first_repo_kind = task
                            .repos
                            .first()
                            .map(|r| r.repo_kind.clone())
                            .unwrap_or_else(|| "default".to_string());
                        let pref_editor = resolve_editor_for_repo_kind(&settings, &first_repo_kind);
                        let pref_editor_disp = app_display_name(&pref_editor);
                        let ext_term = settings.external_terminal_app.clone();

                        let req_id_click = task.req_id.clone();
                        let ws_id_click = ws_id.clone();
                        let menu_items_rc = self.build_req_context_menu(
                            &ws,
                            task,
                            &settings,
                            disp_title.clone(),
                            status_raw.clone().unwrap_or_else(|| "in_progress".to_string()),
                            view_weak.clone(),
                        );
                        let menu_items_btn = self.build_req_context_menu(
                            &ws,
                            task,
                            &settings,
                            disp_title.clone(),
                            status_raw.clone().unwrap_or_else(|| "in_progress".to_string()),
                            view_weak.clone(),
                        );

                        let mut card_inner = div()
                            .flex_1()
                            .min_w_0()
                            .px(px(8.0))
                            .py(card_pad_y)
                            .flex()
                            .flex_col()
                            .gap(if compact { px(2.0) } else { px(3.5) });

                        // Line 1: Crisp title + optional pin + dirty delta badge + subtle `⋯` trigger.
                        let line1 = div()
                            .flex()
                            .items_center()
                            .gap(px(5.0))
                            .min_w_0()
                            .child(design::status_dot(
                                if is_selected {
                                    theme.colors.accent.solid
                                } else {
                                    status_dot_color
                                },
                                6.5,
                            ))
                            .when(is_pinned, |d| {
                                d.child(svg_icon(
                                    "icons/pin.svg",
                                    theme.colors.accent.foreground,
                                    px(10.5),
                                ))
                            })
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .text_size(theme.ui_text(if compact { 12.0 } else { 12.5 }))
                                    .font_weight(if is_selected {
                                        FontWeight::SEMIBOLD
                                    } else {
                                        FontWeight::MEDIUM
                                    })
                                    .text_color(if is_selected {
                                        theme.colors.foreground.emphasis
                                    } else {
                                        theme.colors.foreground.primary
                                    })
                                    .overflow_hidden()
                                    .whitespace_nowrap()
                                    .text_ellipsis()
                                    .child(primary_text),
                            )
                            .when(task.total_ahead_commits > 0, |d| {
                                d.child(design::semantic_pill(
                                    format!("↑{}", task.total_ahead_commits),
                                    theme.colors.status.info,
                                    theme,
                                ))
                            })
                            .when(task.total_dirty_files > 0, |d| {
                                d.child(design::semantic_pill(
                                    format!("{}改", task.total_dirty_files),
                                    theme.colors.status.warning,
                                    theme,
                                ))
                            })
                            .child(
                                design::icon_menu_btn(
                                    format!("gs_sb_req_more_{idx}"),
                                    "icons/more_vertical.svg",
                                    "快捷命令、打开工作树或编辑需求",
                                    theme,
                                    cx,
                                    move |this, _, bounds, _, cx| {
                                        this.open_menu_at(
                                            design::anchor_below(bounds),
                                            menu_items_btn.clone(),
                                            cx,
                                        );
                                    },
                                )
                                .w(px(18.0))
                                .h(px(20.0)),
                            );

                        // Line 2: Compact ID + status chip + repos summary.
                        let mut line2 = div()
                            .pl(px(11.5))
                            .flex()
                            .items_center()
                            .gap(px(5.0))
                            .min_w_0()
                            .text_size(theme.ui_text(10.5))
                            .text_color(theme.colors.foreground.secondary);

                        if layout.sidebar_req_title_mode == SidebarReqTitleMode::TitleFirst {
                            line2 = line2.child(
                                div()
                                    .flex_shrink_0()
                                    .px(px(4.5))
                                    .py(px(0.5))
                                    .rounded(px(4.0))
                                    .bg(if theme.has_translucent_backdrop() {
                                        theme.colors.surface.panel
                                    } else if theme.is_dark {
                                        theme.colors.surface.canvas
                                    } else {
                                        theme.colors.surface.chrome
                                    })
                                    .border_1()
                                    .border_color(theme.colors.stroke.subtle.opacity(if theme.is_dark { 0.75 } else { 0.45 }))
                                    .text_size(theme.ui_text(10.0))
                                    .text_color(theme.colors.foreground.secondary)
                                    .child(short_code),
                            );
                        }
                        if let Some(ref st_label) = status_zh {
                            line2 = line2.child(
                                div()
                                    .flex_shrink_0()
                                    .text_color(if st_label.contains("开发") {
                                        theme.colors.accent.foreground
                                    } else {
                                        theme.colors.foreground.secondary
                                    })
                                    .child(st_label.clone()),
                            );
                        }
                        line2 = line2.child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .overflow_hidden()
                                .whitespace_nowrap()
                                .text_ellipsis()
                                .child(format!("{}仓 · {}", task.repos.len(), repo_tags)),
                        );

                        card_inner = card_inner.child(line1).child(line2);

                        // Active Card Inline Quick Action Strip (Direct Operability & Editability!).
                        if is_selected && !is_editing {
                            let ws_pin = ws_id.clone();
                            let req_pin = task.req_id.clone();
                            let req_ed = task.req_id.clone();
                            let title_ed = disp_title.clone();
                            let status_ed =
                                status_raw.clone().unwrap_or_else(|| "in_progress".to_string());
                            let dir_term = target_dir.clone();
                            let ext_t = ext_term.clone();
                            let dir_open = target_dir.clone();
                            let ed_app = pref_editor.clone();
                            let req_ai = task.req_id.clone();
                            let ws_ai = ws_id.clone();

                            let quick_strip = div()
                                .mt(px(3.0))
                                .pt(px(4.0))
                                .border_t_1()
                                .border_color(theme.colors.stroke.subtle.opacity(0.7))
                                .flex()
                                .items_center()
                                .justify_between()
                                .gap(px(2.0))
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap(px(2.0))
                                        .child(design::icon_toolbar_btn(
                                            format!("gs_sb_req_pin_{idx}"),
                                            "icons/pin.svg",
                                            if is_pinned { "取消置顶" } else { "置顶此需求" },
                                            is_pinned,
                                            theme,
                                            cx,
                                            move |this, _, _, cx| {
                                                this.state.update(cx, |s, cx| {
                                                    s.settings.layout.toggle_req_pin(&ws_pin, &req_pin);
                                                    let _ = s.save_settings();
                                                    cx.notify();
                                                });
                                            },
                                        ))
                                        .child(design::icon_toolbar_btn(
                                            format!("gs_sb_req_edit_{idx}"),
                                            "icons/pencil.svg",
                                            "原地编辑需求标题与状态",
                                            false,
                                            theme,
                                            cx,
                                            move |this, _, _, cx| {
                                                this.start_inline_edit(
                                                    req_ed.clone(),
                                                    title_ed.clone(),
                                                    status_ed.clone(),
                                                    cx,
                                                );
                                            },
                                        ))
                                        .child(design::icon_toolbar_btn(
                                            format!("gs_sb_req_term_{idx}"),
                                            "icons/terminal.svg",
                                            "在内置终端打开此工作树",
                                            false,
                                            theme,
                                            cx,
                                            move |this, _, _, cx| {
                                                execute_worktree_command(
                                                    &dir_term,
                                                    None,
                                                    None,
                                                    CommandRunTarget::Embedded,
                                                    &ext_t,
                                                    &this.context.window,
                                                    cx,
                                                );
                                            },
                                        ))
                                        .child(design::icon_toolbar_btn(
                                            format!("gs_sb_req_editor_{idx}"),
                                            "icons/open_external.svg",
                                            format!("用默认编辑器 ({pref_editor_disp}) 打开"),
                                            false,
                                            theme,
                                            cx,
                                            move |this, _, _, cx| {
                                                if let Err(e) =
                                                    open_in_external_app(&ed_app, &dir_open)
                                                {
                                                    let _ = this.context.window.notify(
                                                        format!("打开失败：{e}"),
                                                        cx,
                                                    );
                                                }
                                            },
                                        )),
                                )
                                .child(
                                    div()
                                        .id(format!("gs_sb_req_to_rev_{idx}"))
                                        .px(px(6.0))
                                        .h(px(20.0))
                                        .rounded(px(4.0))
                                        .bg(theme.colors.accent.subtle_background)
                                        .hover_style(move |s| {
                                            s.bg(theme.colors.accent.foreground.opacity(0.22))
                                        })
                                        .cursor_pointer()
                                        .flex()
                                        .items_center()
                                        .gap(px(3.0))
                                        .text_size(theme.ui_text(10.5))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(theme.colors.accent.foreground)
                                        .child("审阅 ↗")
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            this.state.update(cx, |s, cx| {
                                                s.selected_req
                                                    .insert(ws_ai.clone(), req_ai.clone());
                                                cx.notify();
                                            });
                                            notify_gitspace_changed(cx);
                                            if let Ok(cid) =
                                                extension_id().contribution(AI_REVIEW_VIEW)
                                            {
                                                let _ = this.context.window.navigate(
                                                    &this.context.repository,
                                                    ViewTarget::Extension(cid),
                                                    cx,
                                                );
                                            }
                                        })),
                                );

                            card_inner = card_inner.child(quick_strip);
                        }

                        // Inline Edit Drawer inside the REQ card!
                        if is_editing {
                            let task_save = task.clone();
                            let status_pill = |code: &'static str, label: &'static str, cx: &mut Context<Self>| {
                                let act = self.editing_status == code;
                                div()
                                    .id(format!("gs_sb_edit_st_{code}"))
                                    .px(px(6.0))
                                    .py(px(2.0))
                                    .rounded(px(4.0))
                                    .cursor_pointer()
                                    .border_1()
                                    .border_color(if act {
                                        theme.colors.accent.foreground
                                    } else {
                                        theme.colors.stroke.subtle
                                    })
                                    .bg(if act {
                                        theme.colors.accent.subtle_background
                                    } else {
                                        theme.colors.surface.canvas.opacity(0.0)
                                    })
                                    .text_size(theme.ui_text(10.5))
                                    .text_color(if act {
                                        theme.colors.accent.foreground
                                    } else {
                                        theme.colors.foreground.secondary
                                    })
                                    .child(label)
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.editing_status = code.to_string();
                                        cx.notify();
                                    }))
                            };

                            let task_enter = task.clone();
                            let editor_box = div()
                                .mt(px(4.0))
                                .pt(px(6.0))
                                .border_t_1()
                                .border_color(theme.colors.accent.foreground.opacity(0.3))
                                .flex()
                                .flex_col()
                                .gap(px(5.0))
                                .capture_key_down(cx.listener(move |this, e: &KeyDownEvent, _, cx| {
                                    if e.keystroke.key == "escape" {
                                        cx.stop_propagation();
                                        this.editing_req_id = None;
                                        cx.notify();
                                    } else if e.keystroke.key == "enter" {
                                        cx.stop_propagation();
                                        this.save_inline_edit(task_enter.clone(), cx);
                                    }
                                }))
                                .child(self.edit_title_input.clone())
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap(px(4.0))
                                        .child(status_pill("in_progress", "开发中", cx))
                                        .child(status_pill("implemented", "已实现", cx))
                                        .child(status_pill("done", "已完成", cx)),
                                )
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .justify_end()
                                        .gap(px(4.0))
                                        .child(design::compact_action(
                                            format!("gs_sb_edit_cancel_{idx}"),
                                            None,
                                            "取消",
                                            false,
                                            false,
                                            false,
                                            None,
                                            theme,
                                            cx,
                                            |this, _, _, cx| {
                                                this.editing_req_id = None;
                                                cx.notify();
                                            },
                                        ))
                                        .child(design::compact_action(
                                            format!("gs_sb_edit_save_{idx}"),
                                            Some("icons/check.svg"),
                                            "保存",
                                            true,
                                            false,
                                            false,
                                            None,
                                            theme,
                                            cx,
                                            move |this, _, _, cx| {
                                                this.save_inline_edit(task_save.clone(), cx);
                                            },
                                        )),
                                );

                            card_inner = card_inner.child(editor_box);
                        }

                        let card = div()
                            .id(format!("gs_sb_req_card_{idx}"))
                            .rounded(px(7.0))
                            .border_1()
                            .border_color(if is_selected {
                                theme.colors.accent.foreground.opacity(if theme.is_dark { 0.62 } else { 0.45 })
                            } else {
                                theme.colors.stroke.subtle.opacity(if theme.is_dark { 0.92 } else { 0.70 })
                            })
                            .bg(if is_selected {
                                theme.colors.surface.raised
                            } else {
                                theme.colors.surface.panel
                            })
                            .hover_style(move |s| {
                                s.bg(theme.colors.surface.raised)
                                    .border_color(theme.colors.stroke.default)
                            })
                            .cursor_pointer()
                            .overflow_hidden()
                            .flex()
                            .gitcomet_tooltip(
                                theme,
                                format!("{} · {}\n单击在 AI 工作区展开 · 点「审阅 ↗」直接审阅 · 右键运行命令", task.req_id, disp_title).into(),
                            )
                            .when(is_selected, |d| {
                                d.child(
                                    div()
                                        .w(px(3.0))
                                        .flex_shrink_0()
                                        .bg(theme.colors.accent.solid),
                                )
                            })
                            .child(card_inner)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                if this.editing_req_id.as_deref() == Some(req_id_click.as_str()) {
                                    return;
                                }
                                this.state.update(cx, |s, cx| {
                                    s.selected_req
                                        .insert(ws_id_click.clone(), req_id_click.clone());
                                    s.pending_workspace_tab = Some("workflow");
                                    cx.notify();
                                });
                                notify_gitspace_changed(cx);
                                if let Ok(cid) = extension_id().contribution(AI_WORKSPACE_VIEW) {
                                    let _ = this.context.window.navigate(
                                        &this.context.repository,
                                        ViewTarget::Extension(cid),
                                        cx,
                                    );
                                }
                            }))
                            .on_mouse_down(
                                MouseButton::Right,
                                cx.listener(move |this, e: &MouseDownEvent, _, cx| {
                                    cx.stop_propagation();
                                    this.open_menu_at(e.position, menu_items_rc.clone(), cx);
                                }),
                            );

                        req_sec = req_sec.child(card);
                    }
                }
            }

            body = body.child(req_sec);
        }

        // 4B. Collapsible Aggregate Sub-Repositories Section (Operable & Pinnable!).
        if layout.sidebar_show_repos {
            let mut repos: Vec<_> = ws
                .overview
                .repositories
                .iter()
                .filter(|r| {
                    if !r.exists {
                        return false;
                    }
                    if query.is_empty() {
                        return true;
                    }
                    let head_br = r
                        .worktrees
                        .first()
                        .and_then(|w| w.branch.as_deref())
                        .unwrap_or("");
                    r.repo_id.to_lowercase().contains(&query)
                        || r.name.to_lowercase().contains(&query)
                        || head_br.to_lowercase().contains(&query)
                })
                .collect();
            repos.sort_by_key(|r| !layout.is_repo_pinned(&ws_id, &r.repo_id));

            let repo_sec_header = div()
                .flex()
                .items_center()
                .justify_between()
                .px(px(2.0))
                .child(
                    div()
                        .id("gs_sb_toggle_repos")
                        .cursor_pointer()
                        .flex()
                        .items_center()
                        .gap(px(4.0))
                        .text_size(theme.ui_text(11.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme.colors.foreground.secondary)
                        .child(svg_icon(
                            if self.repos_expanded {
                                "icons/chevron_down.svg"
                            } else {
                                "icons/chevron_right.svg"
                            },
                            theme.colors.foreground.secondary,
                            px(10.0),
                        ))
                        .child(format!("聚合子仓 ({})", repos.len()))
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.repos_expanded = !this.repos_expanded;
                            cx.notify();
                        })),
                )
                .child(design::icon_toolbar_btn(
                    "gs_sb_manage_repos",
                    "icons/plus.svg",
                    "在聚合工作台管理 / 添加子仓",
                    false,
                    theme,
                    cx,
                    |this, _, _, cx| {
                        if let Ok(cid) = extension_id().contribution(WORKSPACE_HUB_VIEW) {
                            let _ = this.context.window.navigate(
                                &this.context.repository,
                                ViewTarget::Extension(cid),
                                cx,
                            );
                        }
                    },
                ));

            let mut repo_sec = div().flex().flex_col().gap(px(4.0)).child(repo_sec_header);

            if self.repos_expanded {
                // Row #0: First-class Aggregate Workspace Root Directory card (`haomei/`, `aotu/`, etc.).
                let ws_root_path = ws.config.root_dir.clone();
                let ws_root_browse = ws_root_path.clone();
                let ws_root_term = ws_root_path.clone();
                let ws_root_ed = ws_root_path.clone();
                let ws_root_finder = ws_root_path.clone();
                let ws_cfg_root = ws.config.clone();
                let anchor_repo_path = ws.config.existing_repo_paths().into_iter().next();
                let ext_term_root = settings.external_terminal_app.clone();
                let pref_ed_root = settings.external_editor_app.clone();
                let pref_ed_root_disp = app_display_name(&pref_ed_root);
                let is_on_root_tab = gitcomet_ui_kit::workspace_chrome::is_workspace_root_tab(
                    self.context.repository.workdir(),
                );
                let root_row = div()
                    .id("gs_sb_ws_root_dir_card")
                    .px(px(7.0))
                    .py(px(5.0))
                    .rounded(px(6.0))
                    .border_1()
                    .border_color(if is_on_root_tab {
                        theme.colors.accent.foreground.opacity(if theme.is_dark { 0.45 } else { 0.35 })
                    } else {
                        theme.colors.stroke.subtle.opacity(0.85)
                    })
                    .bg(if is_on_root_tab {
                        theme.colors.accent.subtle_background
                    } else {
                        theme.colors.surface.panel
                    })
                    .hover_style(move |s| {
                        s.bg(theme.colors.surface.raised)
                            .border_color(theme.colors.accent.foreground.opacity(0.45))
                    })
                    .cursor_pointer()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(4.0))
                    .gitcomet_tooltip(
                        theme,
                        format!(
                            "聚合根目录：{}\n点击切换到「文件」侧栏浏览整个工作区根目录",
                            ws_root_path.display()
                        )
                        .into(),
                    )
                    .on_click(cx.listener(move |this, _, _, cx| {
                        crate::state::register_workspace_tab_from_config(&ws_cfg_root);
                        gitcomet_ui_kit::workspace_chrome::request_open_workspace_root_files(
                            ws_root_browse.clone(),
                        );
                        if !is_on_root_tab {
                            if let Some(ref anchor) = anchor_repo_path {
                                let _ = this.context.window.open_workspace(vec![anchor.clone()], cx);
                            }
                        }
                        this.context
                            .window
                            .notifier()
                            .notify(gitcomet_extension_api::Slot::Sidebar);
                        this.state.update(cx, |s, cx| {
                            s.invalidate_host_slots();
                            cx.notify();
                        });
                    }))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .items_center()
                            .gap(px(6.0))
                            .child(svg_icon(
                                "icons/folder.svg",
                                theme.colors.accent.foreground,
                                px(13.0),
                            ))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .flex()
                                    .flex_col()
                                    .child(
                                        div()
                                            .overflow_hidden()
                                            .whitespace_nowrap()
                                            .text_ellipsis()
                                            .text_size(theme.ui_text(11.5))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(theme.colors.foreground.emphasis)
                                            .child(format!("聚合根目录 · {}/", ws.config.id)),
                                    )
                                    .child(
                                        div()
                                            .overflow_hidden()
                                            .whitespace_nowrap()
                                            .text_ellipsis()
                                            .text_size(theme.ui_text(10.0))
                                            .text_color(theme.colors.foreground.secondary)
                                            .child("浏览全部根目录文档与子仓"),
                                    ),
                            ),
                    )
                    .child(
                        div()
                            .flex_shrink_0()
                            .flex()
                            .items_center()
                            .gap(px(1.5))
                            .child(design::icon_toolbar_btn(
                                "gs_sb_ws_root_term",
                                "icons/terminal.svg",
                                "在聚合根目录打开内置终端",
                                false,
                                theme,
                                cx,
                                move |this, _, _, cx| {
                                    cx.stop_propagation();
                                    execute_worktree_command(
                                        &ws_root_term,
                                        None,
                                        None,
                                        CommandRunTarget::Embedded,
                                        &ext_term_root,
                                        &this.context.window,
                                        cx,
                                    );
                                },
                            ))
                            .child(design::icon_toolbar_btn(
                                "gs_sb_ws_root_editor",
                                "icons/open_external.svg",
                                format!("用默认编辑器 ({pref_ed_root_disp}) 打开根目录"),
                                false,
                                theme,
                                cx,
                                move |this, _, _, cx| {
                                    cx.stop_propagation();
                                    if let Err(e) = open_in_external_app(&pref_ed_root, &ws_root_ed) {
                                        let _ = this.context.window.notify(
                                            format!("打开聚合根目录失败：{e}"),
                                            cx,
                                        );
                                    }
                                },
                            ))
                            .child(design::icon_toolbar_btn(
                                "gs_sb_ws_root_finder",
                                "icons/folder.svg",
                                "在访达中显示聚合根目录",
                                false,
                                theme,
                                cx,
                                move |_this, _, _, cx| {
                                    cx.stop_propagation();
                                    let _ = open_in_external_app("Finder", &ws_root_finder);
                                },
                            )),
                    );
                repo_sec = repo_sec.child(root_row);

                for (r_idx, repo) in repos.into_iter().enumerate() {
                    let is_pinned = layout.is_repo_pinned(&ws_id, &repo.repo_id);
                    let head_br = repo
                        .worktrees
                        .first()
                        .and_then(|w| w.branch.as_deref())
                        .unwrap_or("-");
                    let dirty_cnt: usize = repo.worktrees.iter().map(|w| w.dirty_files).sum();
                    let rp_open = repo.abs_path.clone();
                    let rp_term = repo.abs_path.clone();
                    let rp_ed = repo.abs_path.clone();
                    let ext_term = settings.external_terminal_app.clone();
                    let pref_editor = resolve_editor_for_repo_kind(&settings, &repo.kind);
                    let pref_editor_disp = app_display_name(&pref_editor);
                    let repo_cfg_opt = ws.config.find_repo(&repo.repo_id);
                    let tcmds = repo_cfg_opt
                        .map(|r| r.typecheck_commands.clone())
                        .unwrap_or_default();
                    let scmds = repo_cfg_opt
                        .map(|r| r.worktree_setup_commands.clone())
                        .unwrap_or_default();

                    let build_repo_menu = |win: gitcomet_extension_api::WindowHost| {
                        let mut items = vec![HostedMenuItem::Header(
                            format!("{} · {}", repo.repo_id, repo.name).into(),
                        )];
                        let st_pin = self.state.clone();
                        let ws_p = ws_id.clone();
                        let rid_p = repo.repo_id.clone();
                        items.push(
                            HostedMenuItem::action(HostedAction::new(
                                if is_pinned { "取消置顶此子仓" } else { "置顶此子仓" },
                                move |cx| {
                                    st_pin.update(cx, |s, cx| {
                                        s.settings.layout.toggle_repo_pin(&ws_p, &rid_p);
                                        let _ = s.save_settings();
                                        cx.notify();
                                    });
                                },
                            ))
                            .with_icon("icons/pin.svg"),
                        );
                        items.push(HostedMenuItem::Separator);
                        items.push(HostedMenuItem::Header("终端与快捷命令".into()));
                        items.extend(build_terminal_and_command_items_for_repo(
                            repo.abs_path.clone(),
                            Some(&ws_id),
                            Some(&repo.repo_id),
                            &repo.kind,
                            &tcmds,
                            &scmds,
                            &settings,
                            Some(win.clone()),
                            5,
                        ));
                        items.push(HostedMenuItem::Separator);
                        items.push(HostedMenuItem::Header("打开仓库".into()));
                        items.extend(build_open_with_app_items(
                            repo.abs_path.clone(),
                            Some(&pref_editor),
                            Some(&settings.backup_editor_app),
                            Some(&settings.external_git_app),
                            Some(win),
                        ));
                        items
                    };
                    let menu_rc = build_repo_menu(self.context.window.clone());
                    let menu_btn = build_repo_menu(self.context.window.clone());

                    let repo_row = div()
                        .id(format!("gs_sb_repo_{r_idx}"))
                        .px(px(7.0))
                        .py(if compact { px(4.0) } else { px(5.5) })
                        .rounded(px(6.0))
                        .border_1()
                        .border_color(theme.colors.stroke.subtle.opacity(0.55))
                        .bg(theme.colors.surface.panel)
                        .hover_style(move |s| {
                            s.bg(theme.colors.surface.raised)
                                .border_color(theme.colors.stroke.default)
                        })
                        .cursor_pointer()
                        .flex()
                        .flex_col()
                        .gap(px(2.5))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(5.0))
                                .min_w_0()
                                .when(is_pinned, |d| {
                                    d.child(svg_icon(
                                        "icons/pin.svg",
                                        theme.colors.accent.foreground,
                                        px(10.0),
                                    ))
                                })
                                .child(
                                    div()
                                        .flex_shrink_0()
                                        .px(px(5.0))
                                        .py(px(0.5))
                                        .rounded(px(4.0))
                                        .bg(theme.colors.accent.subtle_background)
                                        .text_size(theme.ui_text(10.5))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(theme.colors.accent.foreground)
                                        .child(repo.repo_id.clone()),
                                )
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .text_size(theme.ui_text(11.5))
                                        .text_color(theme.colors.foreground.primary)
                                        .overflow_hidden()
                                        .whitespace_nowrap()
                                        .text_ellipsis()
                                        .child(repo.name.clone()),
                                )
                                .when(dirty_cnt > 0, |d| {
                                    d.child(design::semantic_pill(
                                        format!("+{dirty_cnt}"),
                                        theme.colors.status.warning,
                                        theme,
                                    ))
                                }),
                        )
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .justify_between()
                                .gap(px(4.0))
                                .min_w_0()
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .flex()
                                        .items_center()
                                        .gap(px(4.0))
                                        .child(svg_icon(
                                            "icons/git_branch.svg",
                                            theme.colors.foreground.secondary,
                                            px(10.5),
                                        ))
                                        .child(
                                            div()
                                                .flex_1()
                                                .min_w_0()
                                                .text_size(theme.ui_text(10.5))
                                                .text_color(theme.colors.foreground.secondary)
                                                .overflow_hidden()
                                                .whitespace_nowrap()
                                                .text_ellipsis()
                                                .child(head_br.to_string()),
                                        ),
                                )
                                .child(
                                    div()
                                        .flex_shrink_0()
                                        .flex()
                                        .items_center()
                                        .gap(px(1.0))
                                        .child(design::icon_toolbar_btn(
                                            format!("gs_sb_repo_term_{r_idx}"),
                                            "icons/terminal.svg",
                                            "在内置终端打开此仓库",
                                            false,
                                            theme,
                                            cx,
                                            move |this, _, _, cx| {
                                                execute_worktree_command(
                                                    &rp_term,
                                                    None,
                                                    None,
                                                    CommandRunTarget::Embedded,
                                                    &ext_term,
                                                    &this.context.window,
                                                    cx,
                                                );
                                            },
                                        ))
                                        .child(design::icon_toolbar_btn(
                                            format!("gs_sb_repo_ed_{r_idx}"),
                                            "icons/open_external.svg",
                                            format!("用 {pref_editor_disp} 打开此仓库"),
                                            false,
                                            theme,
                                            cx,
                                            move |this, _, _, cx| {
                                                if let Err(e) =
                                                    open_in_external_app(&pref_editor, &rp_ed)
                                                {
                                                    let _ = this.context.window.notify(
                                                        format!("打开失败：{e}"),
                                                        cx,
                                                    );
                                                }
                                            },
                                        ))
                                        .child(design::icon_menu_btn(
                                            format!("gs_sb_repo_more_{r_idx}"),
                                            "icons/more_vertical.svg",
                                            "快捷命令与更多操作",
                                            theme,
                                            cx,
                                            move |this, _, bounds, _, cx| {
                                                this.open_menu_at(
                                                    design::anchor_below(bounds),
                                                    menu_btn.clone(),
                                                    cx,
                                                );
                                            },
                                        )),
                                ),
                        )
                        .on_click(cx.listener(move |this, _, _, cx| {
                            let _ = this
                                .context
                                .window
                                .open_workspace(vec![rp_open.clone()], cx);
                        }))
                        .on_mouse_down(
                            MouseButton::Right,
                            cx.listener(move |this, e: &MouseDownEvent, _, cx| {
                                cx.stop_propagation();
                                this.open_menu_at(e.position, menu_rc.clone(), cx);
                            }),
                        );

                    repo_sec = repo_sec.child(repo_row);
                }
            }
            body = body.child(repo_sec);
        }

        // 4C. Collapsible Quick Workspace Switcher Section.
        if layout.sidebar_show_workspaces && !known_workspaces.is_empty() {
            let cur_root =
                std::fs::canonicalize(&ws.config.root_dir).unwrap_or_else(|_| ws.config.root_dir.clone());
            let ws_sec_header = div()
                .flex()
                .items_center()
                .justify_between()
                .px(px(2.0))
                .child(
                    div()
                        .id("gs_sb_toggle_wss")
                        .cursor_pointer()
                        .flex()
                        .items_center()
                        .gap(px(4.0))
                        .text_size(theme.ui_text(11.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme.colors.foreground.secondary)
                        .child(svg_icon(
                            if self.workspaces_expanded {
                                "icons/chevron_down.svg"
                            } else {
                                "icons/chevron_right.svg"
                            },
                            theme.colors.foreground.secondary,
                            px(10.0),
                        ))
                        .child(format!("切换工作区 ({})", known_workspaces.len()))
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.workspaces_expanded = !this.workspaces_expanded;
                            cx.notify();
                        })),
                )
                .child(design::icon_toolbar_btn(
                    "gs_sb_add_ws",
                    "icons/folder_plus.svg",
                    "选择其他聚合工作区目录…",
                    false,
                    theme,
                    cx,
                    |this, _, _, cx| {
                        prompt_and_switch_workspace(this.context.window.clone(), None, cx);
                    },
                ));

            let mut ws_sec = div().flex().flex_col().gap(px(4.0)).child(ws_sec_header);
            if self.workspaces_expanded {
                for (w_idx, kw) in known_workspaces.iter().enumerate() {
                    let is_cur = kw.root_dir == cur_root;
                    let dir_c = kw.root_dir.clone();
                    ws_sec = ws_sec.child(
                        div()
                            .id(format!("gs_sb_ws_item_{w_idx}"))
                            .px(px(8.0))
                            .py(px(5.0))
                            .rounded(px(6.0))
                            .border_1()
                            .border_color(if is_cur {
                                theme.colors.accent.foreground.opacity(0.45)
                            } else {
                                theme.colors.stroke.subtle.opacity(0.55)
                            })
                            .bg(if is_cur {
                                theme.colors.surface.raised
                            } else {
                                theme.colors.surface.panel
                            })
                            .hover_style(move |s| s.bg(theme.colors.surface.raised))
                            .cursor_pointer()
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap(px(6.0))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .flex()
                                    .items_center()
                                    .gap(px(5.0))
                                    .child(svg_icon(
                                        if is_cur {
                                            "icons/check.svg"
                                        } else {
                                            "icons/folder.svg"
                                        },
                                        if is_cur {
                                            theme.colors.accent.foreground
                                        } else {
                                            theme.colors.foreground.secondary
                                        },
                                        px(12.0),
                                    ))
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .text_size(theme.ui_text(11.5))
                                            .font_weight(if is_cur {
                                                FontWeight::SEMIBOLD
                                            } else {
                                                FontWeight::NORMAL
                                            })
                                            .text_color(if is_cur {
                                                theme.colors.foreground.emphasis
                                            } else {
                                                theme.colors.foreground.primary
                                            })
                                            .overflow_hidden()
                                            .whitespace_nowrap()
                                            .text_ellipsis()
                                            .child(format!("{} · {}", kw.id, kw.name)),
                                    ),
                            )
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .text_size(theme.ui_text(10.5))
                                    .text_color(theme.colors.foreground.secondary)
                                    .child(format!("{}仓", kw.repo_count)),
                            )
                            .on_click(cx.listener(move |this, _, _, cx| {
                                let _ = switch_to_workspace(
                                    dir_c.clone(),
                                    &this.context.window,
                                    None,
                                    cx,
                                );
                            })),
                    );
                }
            }
            body = body.child(ws_sec);
        }

        let mut root = div()
            .size_full()
            .when(!theme.has_translucent_backdrop(), |d| {
                d.bg(theme.colors.surface.chrome)
            })
            .flex()
            .flex_col()
            .min_h_0()
            .child(top_bar);
        if let Some(nav) = quick_nav_bar {
            root = root.child(nav);
        }
        root.child(search_block).child(body)
    }
}
