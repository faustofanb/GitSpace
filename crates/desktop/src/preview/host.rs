//! 窗口级多工作区标签页宿主。统一管理标题栏、工作区 TAB 生命周期、延迟恢复、拖拽排序与关闭保护。

use super::*;
use gitspace_application::restore;
use gitspace_workspace::WindowTabs;
use gpui_kit::component::{
    TitleBar,
    hover_card::HoverCard,
    menu::{ContextMenuExt, PopupMenuItem},
    spinner::Spinner,
};
use std::sync::{
    Mutex,
    atomic::{AtomicU64, Ordering},
};
use std::time::Duration;

/// 拖拽工作区标签页时的载荷，仅携带原下标与显示简称。
#[derive(Clone)]
struct DragTab {
    index: usize,
    label: String,
}

/// 拖拽期间跟随指针的轻量标签预览。
struct DragTabPreview {
    label: String,
}

impl Render for DragTabPreview {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        h_flex()
            .px_2()
            .h(px(26.))
            .gap_1()
            .rounded(px(6.))
            .border_1()
            .border_color(cx.theme().border)
            .bg(cx.theme().background)
            .text_size(crate::themes::type_scale(cx).compact)
            .text_color(cx.theme().foreground)
            .child(shell::icon("layers").size(px(13.)))
            .child(self.label.clone())
    }
}

/// 按当前主题的 `surface` 与 `indicator` 样式装点激活中的工作区标签页。
fn style_active_ws_tab(el: Stateful<Div>, cx: &App) -> Stateful<Div> {
    let t = cx.theme();
    let dark = t.is_dark();
    let style = crate::themes::active_style(cx);
    let tab_bg = shell::elevated_tab_bg(cx);
    let primary = t.primary;
    let base = match style.indicator {
        crate::themes::ThemeIndicatorStyle::Bar => {
            let bg: Background = if style.surface == crate::themes::ThemeSurfaceStyle::Lacquer {
                linear_gradient(
                    180.,
                    linear_color_stop(
                        shell::mix_hsla(tab_bg, primary, if dark { 0.14 } else { 0.07 }),
                        0.0,
                    ),
                    linear_color_stop(tab_bg, 1.0),
                )
            } else {
                tab_bg.into()
            };
            el.bg(bg)
                .border_color(crate::themes::elevated_border(cx))
                .when(
                    style.shadow && style.surface != crate::themes::ThemeSurfaceStyle::Engraved,
                    |e| {
                        e.shadow(vec![
                            BoxShadow::new(
                                px(0.),
                                px(1.),
                                crate::themes::surface_inset_highlight(cx, false),
                            )
                            .inset(),
                            BoxShadow::new(
                                px(0.),
                                px(1.),
                                crate::themes::drop_shadow_ink(cx).opacity(if dark {
                                    0.28
                                } else {
                                    0.05
                                }),
                            )
                            .blur_radius(px(4.)),
                        ])
                    },
                )
        }
        crate::themes::ThemeIndicatorStyle::Seal => el
            .bg(primary.opacity(if dark { 0.20 } else { 0.11 }))
            .border_color(primary.opacity(if dark { 0.72 } else { 0.62 })),
        crate::themes::ThemeIndicatorStyle::Glow => el
            .bg(linear_gradient(
                180.,
                linear_color_stop(
                    shell::mix_hsla(tab_bg, primary, if dark { 0.26 } else { 0.14 }),
                    0.0,
                ),
                linear_color_stop(
                    shell::mix_hsla(tab_bg, primary, if dark { 0.10 } else { 0.05 }),
                    1.0,
                ),
            ))
            .border_color(primary.opacity(if dark { 0.48 } else { 0.34 }))
            .when(style.shadow, |e| {
                e.shadow(vec![
                    BoxShadow::new(
                        px(0.),
                        px(0.),
                        primary.opacity(if dark { 0.32 } else { 0.20 }),
                    )
                    .blur_radius(px(8.)),
                ])
            }),
        crate::themes::ThemeIndicatorStyle::Underline => el
            .bg(tab_bg.opacity(0.45))
            .border_color(transparent_black())
            .child(
                div()
                    .absolute()
                    .bottom_0()
                    .left(px(8.))
                    .right(px(8.))
                    .h(px(2.))
                    .rounded_full()
                    .bg(primary),
            ),
    };
    base.text_color(t.foreground)
        .font_weight(FontWeight::MEDIUM)
}

/// 单个工作区标签的加载生命周期。非活动标签启动时保持 `Dormant`，点击时才核验目录与恢复视图。
enum TabState {
    Dormant,
    Loading(u64, CancelToken),
    Active(Entity<WorkspacePreview>),
    Unavailable { reason: String, offline: bool },
}

/// 窗口中已打开的工作区标签项。
struct WorkspaceTab {
    entry: WorkspaceRef,
    state: TabState,
    _sub: Option<Subscription>,
}

/// 当前窗口聚焦的标签对象。
#[derive(Clone, Copy, PartialEq, Eq)]
enum ActiveTab {
    Workspace(WorkspaceKey),
    Onboarding,
}

/// 窗口顶层互斥浮层状态（单源真相，确保任何入口开关浮层均统一经过焦点捕获与回收）。
enum ActiveOverlay {
    None,
    CommandCenter(spatial::CommandCenter),
    Notifications,
    RightDrawer(spatial::DrawerKind),
}

/// 单窗口多工作区壳层。每个工作区会话彼此隔离，切换标签不触发全仓重扫。
pub(crate) struct AppShell {
    registry: Result<LocalRegistry, String>,
    catalog: Catalog,
    loaded: bool,
    loading_catalog: bool,
    limiter: Arc<ReadLimiter>,
    tabs: Vec<WorkspaceTab>,
    onboarding: Option<(Entity<WorkspacePreview>, Subscription, String)>,
    active: Option<ActiveTab>,
    tab_scroll: ScrollHandle,
    focus: FocusHandle,
    error: Option<String>,
    closing_window: bool,
    allow_window_close: bool,
    skip_quit_snapshot: bool,
    pending_window_saves: BTreeSet<WorkspaceKey>,
    tabs_seq: Arc<AtomicU64>,
    tabs_lock: Arc<Mutex<()>>,
    ui_state_seq: Arc<Mutex<BTreeMap<WorkspaceKey, u64>>>,
    ui_state_lock: Arc<Mutex<()>>,
    active_overlay: ActiveOverlay,
    /// 仅用于右侧抽屉退场动画期间继续绘制原抽屉内容，动画结束即清空。
    last_drawer: Option<spatial::DrawerKind>,
    pub(super) notifications: spatial::NotificationHub,
    prev_focus: Option<FocusHandle>,
    prev_tab_idx: Option<usize>,
    ticket: u64,
    _quit_sub: Subscription,
    _themes_watcher: Option<Arc<gitspace_workspace::DirChangeWatcher>>,
    _themes_watch_task: Option<Task<()>>,
}

impl AppShell {
    /// 启动窗口时仅读取全局登记索引和标签顺序，仅对最后活动标签执行按需核验与恢复。
    pub(crate) fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        crate::themes::reload_theme_catalog(cx);
        WorkspacePreview::reapply_persisted_appearance(Some(window), cx);
        // `gpui_kit::open_window` 在本闭包返回后才挂载 `base::Root`，延迟一帧再次同步透明根背景。
        window.defer(cx, |w, cx| {
            WorkspacePreview::reapply_persisted_appearance(Some(w), cx);
        });
        let themes_watcher = LocalRegistry::for_user()
            .and_then(|db| db.ensure_themes_dir())
            .and_then(|dir| {
                gitspace_workspace::DirChangeWatcher::start(
                    &dir,
                    &["json", "webp", "png", "jpg", "jpeg"],
                )
            })
            .ok()
            .map(Arc::new);
        let themes_watch_task = themes_watcher.clone().map(|watcher| {
            cx.spawn_in(window, async move |owner, cx| {
                loop {
                    cx.background_executor()
                        .timer(Duration::from_millis(500))
                        .await;
                    if !watcher.take_if_ready(Duration::from_millis(250)) {
                        continue;
                    }
                    let alive = owner.update_in(cx, |_this, window, cx| {
                        crate::themes::reload_theme_catalog(cx);
                        WorkspacePreview::reapply_persisted_appearance(Some(window), cx);
                        cx.notify();
                    });
                    if alive.is_err() {
                        break;
                    }
                }
            })
        });
        let focus = cx.focus_handle();
        window.focus(&focus, cx);
        let quit_sub = cx.on_app_quit(|this, cx| {
            let save = !this.skip_quit_snapshot;
            let mut tasks: Vec<Box<dyn FnOnce() + Send>> = Vec::new();
            for tab in &this.tabs {
                if let TabState::Active(entity) = &tab.state {
                    entity.update(cx, |v, cx| {
                        if save && !v.active_exit_sessions().is_empty() {
                            v.persist_saved_bg_sessions_sync(true);
                        }
                        tasks.extend(v.take_all_exit_terminate_tasks(cx));
                    });
                }
            }
            async move {
                if tasks.is_empty() {
                    return;
                }
                let handles: Vec<_> = tasks.into_iter().map(std::thread::spawn).collect();
                for h in handles {
                    let _ = h.join();
                }
            }
        });
        let mut shell = Self {
            registry: LocalRegistry::for_user().map_err(|e| e.to_string()),
            catalog: Catalog::default(),
            loaded: false,
            loading_catalog: false,
            limiter: Arc::new(ReadLimiter::new(3)),
            tabs: vec![],
            onboarding: None,
            active: None,
            tab_scroll: ScrollHandle::new(),
            focus,
            error: None,
            closing_window: false,
            allow_window_close: false,
            skip_quit_snapshot: false,
            pending_window_saves: BTreeSet::new(),
            tabs_seq: Arc::new(AtomicU64::new(0)),
            tabs_lock: Arc::new(Mutex::new(())),
            ui_state_seq: Arc::new(Mutex::new(BTreeMap::new())),
            ui_state_lock: Arc::new(Mutex::new(())),
            active_overlay: ActiveOverlay::None,
            last_drawer: None,
            notifications: spatial::NotificationHub::default(),
            prev_focus: None,
            prev_tab_idx: None,
            ticket: 0,
            _quit_sub: quit_sub,
            _themes_watcher: themes_watcher,
            _themes_watch_task: themes_watch_task,
        };
        let owner = cx.weak_entity();
        window.on_window_should_close(cx, move |window, cx| {
            owner
                .update(cx, |this, cx| this.handle_window_close(window, cx))
                .unwrap_or(true)
        });
        shell.reload_catalog(window, cx);
        shell
    }

    /// 异步加载全局目录与 `tabs.json`。不启动 Git，不读取非活动工作区的业务资料。
    fn reload_catalog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.loading_catalog {
            return;
        }
        if self.registry.is_err() {
            self.registry = LocalRegistry::for_user().map_err(|e| e.to_string());
        }
        let db = match &self.registry {
            Ok(db) => db.clone(),
            Err(err) => {
                self.error = Some(err.clone());
                self.loaded = true;
                cx.notify();
                return;
            }
        };
        self.loading_catalog = true;
        self.error = None;
        self.ticket += 1;
        let request = self.ticket;
        cx.notify();
        let task = cx.background_spawn(async move {
            let session = restore(&db)?;
            let tabs = db.load_window_tabs(&session.catalog)?;
            Ok::<_, io::Error>((session.catalog, tabs))
        });
        cx.spawn_in(window, async move |owner, cx| {
            let result = task.await;
            let _ = cx.update(|window, cx| {
                owner.update(cx, |this, cx| {
                    if this.ticket != request {
                        return;
                    }
                    this.loading_catalog = false;
                    this.loaded = true;
                    match result {
                        Ok((catalog, saved_tabs)) => {
                            this.catalog = catalog;
                            let mut existing: Vec<WorkspaceTab> = std::mem::take(&mut this.tabs);
                            for key in &saved_tabs.tabs {
                                let Some(entry) = this
                                    .catalog
                                    .workspaces
                                    .iter()
                                    .find(|w| w.key == *key)
                                    .cloned()
                                else {
                                    continue;
                                };
                                if let Some(pos) = existing.iter().position(|t| t.entry.key == *key)
                                {
                                    let mut tab = existing.remove(pos);
                                    if tab.entry != entry {
                                        tab.entry = entry;
                                        tab.state = TabState::Dormant;
                                        tab._sub = None;
                                    } else if let TabState::Active(entity) = &tab.state {
                                        let cat = this.catalog.clone();
                                        entity.update(cx, |v, _| v.sync_catalog(cat));
                                    }
                                    this.tabs.push(tab);
                                } else {
                                    this.tabs.push(WorkspaceTab {
                                        entry,
                                        state: TabState::Dormant,
                                        _sub: None,
                                    });
                                }
                            }
                            if let Some(active_key) = saved_tabs
                                .active
                                .or_else(|| this.tabs.first().map(|t| t.entry.key))
                            {
                                this.activate_workspace(active_key, window, cx);
                            } else {
                                this.active = None;
                                window.set_window_title("GitSpace");
                            }
                        }
                        Err(e) => {
                            this.error = Some(format!("读取工作区登记失败 · {e}"));
                        }
                    }
                    cx.notify();
                })
            });
        })
        .detach();
    }

    /// 获取当前可见的工作区实体（含新建登记引导页签）。
    fn active_entity(&self) -> Option<&Entity<WorkspacePreview>> {
        match self.active {
            Some(ActiveTab::Onboarding) => self.onboarding.as_ref().map(|(e, _, _)| e),
            Some(ActiveTab::Workspace(key)) => self
                .tabs
                .iter()
                .find(|t| t.entry.key == key)
                .and_then(|t| match &t.state {
                    TabState::Active(entity) => Some(entity),
                    _ => None,
                }),
            None => None,
        }
    }

    /// 更新窗口标题以清晰呈现当前活动工作区。
    fn sync_window_title(&self, window: &mut Window) {
        let title = match self.active {
            Some(ActiveTab::Onboarding) => self
                .onboarding
                .as_ref()
                .map(|(_, _, label)| format!("GitSpace — {label}"))
                .unwrap_or_else(|| "GitSpace — 新工作区".into()),
            Some(ActiveTab::Workspace(key)) => self
                .tabs
                .iter()
                .find(|t| t.entry.key == key)
                .map(|t| format!("GitSpace — {}", short_name(&t.entry.root.path)))
                .unwrap_or_else(|| "GitSpace".into()),
            None => "GitSpace".into(),
        };
        window.set_window_title(&title);
    }

    /// 持久化标签顺序与最后活动标签至 `tabs.json`。不改写全局 `index.json`，避免多处并发 CAS 竞争。
    fn persist_tabs(&self, cx: &App) {
        let Ok(db) = &self.registry else { return };
        let active = match self.active {
            Some(ActiveTab::Workspace(key)) => Some(key),
            _ => self.tabs.first().map(|t| t.entry.key),
        };
        let state = WindowTabs {
            schema_version: 1,
            tabs: self.tabs.iter().map(|t| t.entry.key).collect(),
            active,
        };
        let db = db.clone();
        let seq = self.tabs_seq.fetch_add(1, Ordering::AcqRel) + 1;
        let tabs_seq = self.tabs_seq.clone();
        let tabs_lock = self.tabs_lock.clone();
        cx.background_spawn(async move {
            let _guard = tabs_lock
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if tabs_seq.load(Ordering::Acquire) == seq
                && let Err(e) = db.save_window_tabs(&state)
            {
                eprintln!("[gitspace] 保存窗口页签失败 · {e}");
            }
        })
        .detach();
    }

    /// 订阅工作区会话发出的协调事件。
    fn subscribe_entity(
        &self,
        entity: &Entity<WorkspacePreview>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Subscription {
        cx.subscribe_in(
            entity,
            window,
            |this, emitter, event: &WorkspaceEvent, window, cx| match event {
                WorkspaceEvent::Registered(session) => {
                    this.handle_registered(emitter.clone(), session.clone(), window, cx);
                }
                WorkspaceEvent::CancelOnboarding => {
                    this.close_onboarding(window, cx);
                }
                WorkspaceEvent::UiStateChanged(key, state) => {
                    this.save_workspace_ui_state(*key, (**state).clone(), cx);
                }
                WorkspaceEvent::DraftSavedForClose {
                    workspace,
                    close_window,
                } => {
                    this.handle_draft_saved(*workspace, *close_window, window, cx);
                }
                WorkspaceEvent::DraftCloseCancelled => {
                    this.closing_window = false;
                    this.pending_window_saves.clear();
                    cx.notify();
                }
                WorkspaceEvent::ChromeChanged => {
                    cx.notify();
                }
                WorkspaceEvent::OpenRightDrawer(kind) => {
                    this.open_right_drawer(*kind, true, window, cx);
                }
                WorkspaceEvent::CloseOverlay => {
                    this.close_overlay(window, cx);
                }
                WorkspaceEvent::Notify {
                    level,
                    title,
                    message,
                    action,
                } => {
                    let src_ws = emitter.read(cx).workspace_key();
                    this.push_notification(
                        *level,
                        title.clone(),
                        message.clone(),
                        action.clone(),
                        src_ws,
                        window,
                        cx,
                    );
                }
                WorkspaceEvent::GlobalPolicyChanged => {
                    let source_id = emitter.entity_id();
                    let targets: Vec<_> = this
                        .tabs
                        .iter()
                        .filter_map(|t| match &t.state {
                            TabState::Active(e) if e.entity_id() != source_id => Some(e.clone()),
                            _ => None,
                        })
                        .collect();
                    for target in targets {
                        target.update(cx, |v, cx| v.sync_global_policy_from_disk(window, cx));
                    }
                }
                WorkspaceEvent::AppPrefsChanged => {
                    let source_id = emitter.entity_id();
                    let targets: Vec<_> = this
                        .tabs
                        .iter()
                        .filter_map(|t| match &t.state {
                            TabState::Active(e) if e.entity_id() != source_id => Some(e.clone()),
                            _ => None,
                        })
                        .collect();
                    for target in targets {
                        target.update(cx, |v, cx| v.sync_app_prefs_from_disk(window, cx));
                    }
                }
                WorkspaceEvent::AppearanceChanged => {
                    let source_id = emitter.entity_id();
                    let targets: Vec<_> = this
                        .tabs
                        .iter()
                        .filter_map(|t| match &t.state {
                            TabState::Active(e) if e.entity_id() != source_id => Some(e.clone()),
                            _ => None,
                        })
                        .collect();
                    for target in targets {
                        target.update(cx, |v, cx| v.sync_appearance_from_disk(window, cx));
                    }
                }
            },
        )
    }

    /// 若指定工作区页签存在则切换至该页签并返回其会话实体（供跨工作区通知跳转）。
    pub(super) fn activate_workspace_tab(
        &mut self,
        key: WorkspaceKey,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Entity<WorkspacePreview>> {
        let pos = self.tabs.iter().position(|t| t.entry.key == key)?;
        self.select_tab_index(pos, window, cx);
        self.tabs.get(pos).and_then(|t| match &t.state {
            TabState::Active(entity) => Some(entity.clone()),
            _ => None,
        })
    }

    /// 统一向右上角信息胶囊推入一条应用级通知并启动自动收起计时（零弹窗）。
    #[allow(clippy::too_many_arguments)]
    pub(super) fn push_notification(
        &mut self,
        level: spatial::NotifyLevel,
        title: String,
        message: String,
        action: spatial::NotifyAction,
        workspace: Option<WorkspaceKey>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let autohide_secs = shell::capsule_style(cx).duration_secs;
        let active_tab_ref = |t: &WorkspaceTab| match &t.state {
            TabState::Active(ent) => Some(ent.read(cx)),
            TabState::Dormant | TabState::Loading(..) | TabState::Unavailable { .. } => None,
        };
        let (use_local, max_items) = self
            .tabs
            .iter()
            .filter(|t| Some(t.entry.key) == workspace)
            .find_map(active_tab_ref)
            .or_else(|| {
                self.tabs
                    .iter()
                    .filter(|t| {
                        matches!(self.active, Some(ActiveTab::Workspace(k)) if k == t.entry.key)
                    })
                    .find_map(active_tab_ref)
            })
            .or_else(|| self.tabs.iter().find_map(active_tab_ref))
            .map(|v| {
                (
                    v.app_prefs.shell.notify_use_local_time,
                    v.app_prefs.shell.notify_max_items,
                )
            })
            .unwrap_or((true, 60));
        let (_id, generation, secs) = self.notifications.push_with_prefs(
            level,
            title,
            message,
            action,
            autohide_secs,
            workspace,
            use_local,
            max_items,
        );
        if secs > 0 {
            cx.spawn_in(window, async move |owner, cx| {
                cx.background_executor()
                    .timer(Duration::from_secs(u64::from(secs)))
                    .await;
                let _ = owner.update(cx, |this, cx| {
                    if this.notifications.clear_banner_if_gen(generation) {
                        cx.notify();
                    }
                });
            })
            .detach();
        }
        cx.notify();
    }

    /// 后台按工作区序号与互斥锁顺序持久化非敏感 UI 布局状态，防止连续操作乱序覆写。
    fn save_workspace_ui_state(&self, key: WorkspaceKey, state: WorkspaceUiState, cx: &App) {
        let Ok(db) = &self.registry else { return };
        let seq = {
            let mut map = self.ui_state_seq.lock().unwrap_or_else(|p| p.into_inner());
            let next = map.entry(key).or_insert(0);
            *next = next.wrapping_add(1);
            *next
        };
        let ui_state_seq = self.ui_state_seq.clone();
        let ui_state_lock = self.ui_state_lock.clone();
        let db = db.clone();
        let timer = cx
            .background_executor()
            .timer(std::time::Duration::from_millis(300));
        cx.background_spawn(async move {
            // 300ms 尾随防抖，合并连续页签切换/折叠/拖拽造成的密集落盘。
            timer.await;
            let _guard = ui_state_lock.lock().unwrap_or_else(|p| p.into_inner());
            let is_latest = ui_state_seq
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .get(&key)
                .copied()
                == Some(seq);
            if is_latest && let Err(e) = db.save_ui_state(key, &state) {
                eprintln!("[gitspace] 保存界面布局状态失败 · {e}");
            }
        })
        .detach();
    }

    /// 工作区确认登记或重登记后更新全局目录、广播给其他标签并聚焦对应标签。
    fn handle_registered(
        &mut self,
        emitter: Entity<WorkspacePreview>,
        session: Session,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.catalog = session.catalog.clone();
        for tab in &self.tabs {
            if let TabState::Active(entity) = &tab.state
                && entity != &emitter
            {
                let cat = self.catalog.clone();
                entity.update(cx, |v, _| v.sync_catalog(cat));
            }
        }
        let Some(profile) = session.profile else {
            cx.notify();
            return;
        };
        let key = profile.workspace.key;
        let from_onboarding = self
            .onboarding
            .as_ref()
            .is_some_and(|(entity, _, _)| entity == &emitter);
        if from_onboarding && let Some((entity, sub, _)) = self.onboarding.take() {
            if let Some(pos) = self.tabs.iter().position(|t| t.entry.key == key) {
                self.tabs[pos].entry = profile.workspace.clone();
                self.tabs[pos].state = TabState::Active(entity);
                self.tabs[pos]._sub = Some(sub);
            } else {
                self.tabs.push(WorkspaceTab {
                    entry: profile.workspace.clone(),
                    state: TabState::Active(entity),
                    _sub: Some(sub),
                });
            }
        } else if let Some(tab) = self.tabs.iter_mut().find(|t| t.entry.key == key) {
            tab.entry = profile.workspace.clone();
        }
        let next_pos = self.tabs.iter().position(|t| t.entry.key == key);
        self.prev_tab_idx = next_pos;
        self.reset_overlay_for_tab_switch(window, cx);
        self.active = Some(ActiveTab::Workspace(key));
        self.sync_window_title(window);
        self.persist_tabs(cx);
        cx.notify();
    }

    /// 取消新建登记引导标签并回退至最近有效的工作区标签。
    fn close_onboarding(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.onboarding = None;
        if matches!(self.active, Some(ActiveTab::Onboarding)) {
            self.reset_overlay_for_tab_switch(window, cx);
            self.active = self.tabs.last().map(|t| ActiveTab::Workspace(t.entry.key));
            self.sync_window_title(window);
        }
        cx.notify();
    }

    /// 切换或打开指定工作区标签。已打开时直接定位且绝不重扫。
    fn activate_workspace(
        &mut self,
        key: WorkspaceKey,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.tabs.iter().any(|t| t.entry.key == key) {
            let Some(entry) = self
                .catalog
                .workspaces
                .iter()
                .find(|w| w.key == key)
                .cloned()
            else {
                return;
            };
            self.tabs.push(WorkspaceTab {
                entry,
                state: TabState::Dormant,
                _sub: None,
            });
        }
        // 将其他活跃标签切至后台以暂停其轮询并降低后台读取优先级。
        let mut active_shortcuts: Option<BTreeMap<String, String>> = None;
        for tab in &self.tabs {
            if let TabState::Active(entity) = &tab.state {
                let is_target = tab.entry.key == key;
                entity.update(cx, |v, cx| {
                    v.set_tab_active(is_target, window, cx);
                    if is_target {
                        active_shortcuts = Some(v.ui_state.custom_shortcuts.clone());
                    } else {
                        v.trim_inactive_caches_if_stale(std::time::Duration::from_secs(180));
                    }
                });
            }
        }
        if let Some(sc) = active_shortcuts {
            shortcuts::apply_workspace_shortcuts(&sc, cx);
        }
        if let Some((entity, _, _)) = &self.onboarding {
            entity.update(cx, |v, cx| v.set_tab_active(false, window, cx));
        }
        let next_pos = self.tabs.iter().position(|t| t.entry.key == key);
        self.prev_tab_idx = next_pos;
        self.reset_overlay_for_tab_switch(window, cx);
        self.active = Some(ActiveTab::Workspace(key));
        self.sync_window_title(window);
        if let Some(pos) = self.tabs.iter().position(|t| t.entry.key == key)
            && matches!(self.tabs[pos].state, TabState::Dormant)
        {
            self.ensure_tab_loaded(key, window, cx);
        }
        self.persist_tabs(cx);
        cx.notify();
    }

    /// 聚焦临时的新建登记引导页签。
    fn activate_onboarding(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.onboarding.is_none() {
            return;
        }
        for tab in &self.tabs {
            if let TabState::Active(entity) = &tab.state {
                entity.update(cx, |v, cx| v.set_tab_active(false, window, cx));
            }
        }
        if let Some((entity, _, _)) = &self.onboarding {
            entity.update(cx, |v, cx| v.set_tab_active(true, window, cx));
        }
        self.reset_overlay_for_tab_switch(window, cx);
        self.active = Some(ActiveTab::Onboarding);
        self.sync_window_title(window);
        cx.notify();
    }

    /// 异步核验单个休眠工作区目录身份并加载其 `ui-state.json`，完成后按需构造会话实体。
    fn ensure_tab_loaded(
        &mut self,
        key: WorkspaceKey,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Ok(db) = self.registry.as_ref().cloned() else {
            return;
        };
        let Some(pos) = self.tabs.iter().position(|t| t.entry.key == key) else {
            return;
        };
        let entry = self.tabs[pos].entry.clone();
        if let TabState::Loading(_, old_cancel) = &self.tabs[pos].state {
            old_cancel.cancel();
        }
        self.ticket += 1;
        let epoch = self.ticket;
        let cancel = CancelToken::new();
        self.tabs[pos].state = TabState::Loading(epoch, cancel.clone());
        let scoped_db = db.scoped(entry.clone());
        let limiter = self.limiter.clone();
        let high_priority = self.active == Some(ActiveTab::Workspace(key));
        let bg_cancel = cancel.clone();
        let task = cx.background_spawn(async move {
            let _permit = limiter.acquire_async(high_priority, &bg_cancel).await?;
            let profile = scoped_db.verify_workspace(&entry)?;
            let ui_state = scoped_db.load_ui_state(entry.key)?;
            Ok::<_, io::Error>((profile, ui_state))
        });
        cx.notify();
        cx.spawn_in(window, async move |owner, cx| {
            let result = task.await;
            let _ = cx.update(|window, cx| {
                owner.update(cx, |this, cx| {
                    let Some(idx) = this.tabs.iter().position(|t| t.entry.key == key) else {
                        return;
                    };
                    if !matches!(&this.tabs[idx].state, TabState::Loading(current, _) if *current == epoch)
                    {
                        return;
                    }
                    match result {
                        Ok((profile, ui_state)) => {
                            let Ok(db) = this.registry.as_ref().cloned() else {
                                return;
                            };
                            let catalog = this.catalog.clone();
                            let limiter = this.limiter.clone();
                            let entity = cx.new(|cx| {
                                WorkspacePreview::for_workspace(
                                    db, catalog, profile, ui_state, limiter, window, cx,
                                )
                            });
                            let is_active = this.active == Some(ActiveTab::Workspace(key));
                            if !is_active {
                                entity.update(cx, |v, cx| v.set_tab_active(false, window, cx));
                            }
                            let sub = this.subscribe_entity(&entity, window, cx);
                            this.tabs[idx].state = TabState::Active(entity);
                            this.tabs[idx]._sub = Some(sub);
                            if is_active {
                                this.sync_window_title(window);
                            }
                        }
                        Err(e) if e.kind() == io::ErrorKind::Interrupted => {
                            this.tabs[idx].state = TabState::Dormant;
                        }
                        Err(e) => {
                            this.tabs[idx].state = TabState::Unavailable {
                                offline: e.kind() == io::ErrorKind::NotFound,
                                reason: e.to_string(),
                            };
                        }
                    }
                    cx.notify();
                })
            });
        })
        .detach();
    }

    /// 打开系统目录选择器并创建或定位工作区。已登记目录直接切换到对应标签并重新扫描。
    fn choose_root(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if window.has_active_dialog(cx) {
            return;
        }
        let picker = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("扫描此目录".into()),
        });
        cx.spawn_in(window, async move |owner, cx| {
            let result = picker.await;
            let _ = cx.update(|window, cx| {
                owner.update(cx, |this, cx| {
                    match result {
                        Ok(Ok(paths)) => {
                            if let Some(root) = paths.and_then(|p| p.into_iter().next()) {
                                this.open_directory(root, window, cx);
                            }
                        }
                        Ok(Err(e)) => {
                            let msg = format!("无法选择目录 · {e}");
                            this.error = Some(msg.clone());
                            this.push_notification(
                                spatial::NotifyLevel::Error,
                                "无法选择目录".into(),
                                msg,
                                spatial::NotifyAction::None,
                                None,
                                window,
                                cx,
                            );
                        }
                        Err(_) => {
                            this.push_notification(
                                spatial::NotifyLevel::Warning,
                                "目录选择器已关闭".into(),
                                "未选择新的工作区目录。".into(),
                                spatial::NotifyAction::None,
                                None,
                                window,
                                cx,
                            );
                        }
                    }
                    cx.notify();
                })
            });
        })
        .detach();
    }

    /// 若选中目录已登记则直接定位到已有标签且不重复扫描，否则开启新的临时登记引导页签。
    fn open_directory(&mut self, root: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        let canonical = root.canonicalize().unwrap_or_else(|_| root.clone());
        if let Some(existing) = self
            .catalog
            .workspaces
            .iter()
            .find(|w| w.root.path == root || w.root.path == canonical)
            .map(|w| w.key)
        {
            self.activate_workspace(existing, window, cx);
            return;
        }
        let Ok(db) = self.registry.as_ref().cloned() else {
            return;
        };
        let label = format!("登记 · {}", short_name(&root));
        let catalog = self.catalog.clone();
        let limiter = self.limiter.clone();
        for tab in &self.tabs {
            if let TabState::Active(entity) = &tab.state {
                entity.update(cx, |v, cx| v.set_tab_active(false, window, cx));
            }
        }
        let entity =
            cx.new(|cx| WorkspacePreview::for_onboarding(db, catalog, limiter, root, window, cx));
        let sub = self.subscribe_entity(&entity, window, cx);
        self.onboarding = Some((entity, sub, label));
        self.reset_overlay_for_tab_switch(window, cx);
        self.active = Some(ActiveTab::Onboarding);
        self.sync_window_title(window);
        cx.notify();
    }

    /// 拖拽或右键调整工作区标签页顺序，并持久化至 `tabs.json`。
    fn reorder_tab(&mut self, from: usize, to: usize, cx: &mut Context<Self>) {
        if from >= self.tabs.len() || to >= self.tabs.len() || from == to {
            return;
        }
        let tab = self.tabs.remove(from);
        self.tabs.insert(to, tab);
        self.persist_tabs(cx);
        cx.notify();
    }

    /// 相对移动指定标签页。
    fn move_tab(&mut self, index: usize, delta: isize, cx: &mut Context<Self>) {
        let target = index as isize + delta;
        if target >= 0 && (target as usize) < self.tabs.len() {
            self.reorder_tab(index, target as usize, cx);
        }
    }

    /// 关闭标签前检查未完成写入、运行任务、草稿及活跃协作。关闭标签绝不删除登记或业务数据。
    fn request_close_tab(
        &mut self,
        key: WorkspaceKey,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(pos) = self.tabs.iter().position(|t| t.entry.key == key) else {
            return;
        };
        let guards = match &self.tabs[pos].state {
            TabState::Active(entity) => entity.read(cx).close_guards(),
            TabState::Loading(_, cancel) => {
                cancel.cancel();
                self.finish_close_tab(key, window, cx);
                return;
            }
            TabState::Dormant | TabState::Unavailable { .. } => {
                self.finish_close_tab(key, window, cx);
                return;
            }
        };
        if guards.is_clean() {
            self.finish_close_tab(key, window, cx);
            return;
        }
        let name = short_name(&self.tabs[pos].entry.root.path);
        let owner = cx.weak_entity();
        if guards.has_hard_block() {
            let reason = if let Some(write) = guards.writing {
                format!("「{name}」正在执行「{write}」，请等待完成后再关闭标签。")
            } else {
                format!("「{name}」仍有运维任务在运行，请等待或中止后再关闭标签。")
            };
            self.push_notification(
                spatial::NotifyLevel::Warning,
                "暂不能关闭工作区标签".into(),
                reason,
                spatial::NotifyAction::None,
                None,
                window,
                cx,
            );
            return;
        }
        let mut lines = vec![];
        if guards.unsaved_work {
            lines.push("有未暂存的需求编辑表单".to_owned());
        }
        if guards.unsaved_docs {
            lines.push("有未暂存的文档或源码编辑内容".to_owned());
        }
        if guards.mcp_servers > 0 {
            lines.push(format!(
                "有 {} 个开放中的本机 MCP 授权（关闭标签将一并关闭）",
                guards.mcp_servers
            ));
        }
        if guards.pending_approvals > 0 {
            lines.push(format!(
                "有 {} 条待人工审批的返工请求",
                guards.pending_approvals
            ));
        }
        if guards.owned_services > 0 {
            lines.push(format!(
                "有 {} 个运行中的服务或后台命令（关闭标签将停止并断开连接）",
                guards.owned_services
            ));
        }
        if guards.open_shells > 0 {
            lines.push(format!(
                "有 {} 个存活的交互式终端（关闭标签将停止并断开连接）",
                guards.open_shells
            ));
        }
        let has_drafts = guards.unsaved_work || guards.unsaved_docs;
        let has_sessions = guards.owned_services + guards.open_shells > 0;
        let desc = format!(
            "关闭标签仅从当前窗口移除视图，不会删除登记或业务数据。\n{}",
            lines.join(" · ")
        );
        let owner_save_sess = owner.clone();
        window.open_alert_dialog(cx, move |dialog, _, _| {
            let owner_keep = owner.clone();
            let owner_save = owner.clone();
            let owner_save_sess = owner_save_sess.clone();
            let owner_close = owner.clone();
            let mut footer = DialogFooter::new().child(
                Button::new("tab-stay")
                    .small()
                    .label("返回工作区")
                    .on_click(move |_, w, cx| {
                        w.close_dialog(cx);
                        let _ = owner_keep.update(cx, |this, cx| {
                            this.activate_workspace(key, w, cx);
                        });
                    }),
            );
            if has_drafts && has_sessions {
                footer = footer.child(
                    Button::new("tab-save-both-close")
                        .small()
                        .primary()
                        .label("暂存草稿、保存会话并关闭")
                        .on_click(move |_, w, cx| {
                            w.close_dialog(cx);
                            let _ = owner_save.update(cx, |this, cx| {
                                if let Some(tab) = this.tabs.iter().find(|t| t.entry.key == key)
                                    && let TabState::Active(entity) = &tab.state
                                {
                                    entity.update(cx, |v, cx| {
                                        v.persist_saved_bg_sessions_sync(true);
                                        let tasks = v.take_all_exit_terminate_tasks(cx);
                                        if !tasks.is_empty() {
                                            std::thread::spawn(move || {
                                                for t in tasks {
                                                    t();
                                                }
                                            });
                                        }
                                        v.save_drafts_for_close(false, w, cx);
                                    });
                                }
                            });
                        }),
                );
            } else if has_drafts {
                footer = footer.child(
                    Button::new("tab-save-close")
                        .small()
                        .primary()
                        .label("暂存草稿并关闭")
                        .on_click(move |_, w, cx| {
                            w.close_dialog(cx);
                            let _ = owner_save.update(cx, |this, cx| {
                                if let Some(tab) = this.tabs.iter().find(|t| t.entry.key == key)
                                    && let TabState::Active(entity) = &tab.state
                                {
                                    entity.update(cx, |v, cx| {
                                        v.save_drafts_for_close(false, w, cx);
                                    });
                                }
                            });
                        }),
                );
            } else if has_sessions {
                footer = footer.child(
                    Button::new("tab-save-sess-close")
                        .small()
                        .primary()
                        .label("保存会话并关闭")
                        .on_click(move |_, w, cx| {
                            w.close_dialog(cx);
                            let _ = owner_save_sess.update(cx, |this, cx| {
                                if let Some(tab) = this.tabs.iter().find(|t| t.entry.key == key)
                                    && let TabState::Active(entity) = &tab.state
                                {
                                    entity.update(cx, |v, cx| {
                                        v.persist_saved_bg_sessions_sync(true);
                                        let tasks = v.take_all_exit_terminate_tasks(cx);
                                        if !tasks.is_empty() {
                                            std::thread::spawn(move || {
                                                for t in tasks {
                                                    t();
                                                }
                                            });
                                        }
                                    });
                                }
                                this.finish_close_tab(key, w, cx);
                            });
                        }),
                );
            }
            footer = footer.child(
                Button::new("tab-force-close")
                    .small()
                    .when(!has_drafts && !has_sessions, ButtonVariants::primary)
                    .label(if has_sessions {
                        "直接停止并关闭"
                    } else {
                        "关闭此标签"
                    })
                    .on_click(move |_, w, cx| {
                        w.close_dialog(cx);
                        let _ = owner_close.update(cx, |this, cx| {
                            if has_sessions
                                && let Some(tab) = this.tabs.iter().find(|t| t.entry.key == key)
                                && let TabState::Active(entity) = &tab.state
                            {
                                entity.update(cx, |v, cx| {
                                    v.persist_saved_bg_sessions_sync(false);
                                    let tasks = v.take_all_exit_terminate_tasks(cx);
                                    if !tasks.is_empty() {
                                        std::thread::spawn(move || {
                                            for t in tasks {
                                                t();
                                            }
                                        });
                                    }
                                });
                            }
                            this.finish_close_tab(key, w, cx);
                        });
                    }),
            );
            dialog
                .title(format!("关闭工作区「{name}」"))
                .description(desc.clone())
                .footer(footer)
        });
    }

    /// 实际移除标签实体并切换到相邻标签，保留登记文件与客户数据。
    fn finish_close_tab(&mut self, key: WorkspaceKey, window: &mut Window, cx: &mut Context<Self>) {
        let Some(pos) = self.tabs.iter().position(|t| t.entry.key == key) else {
            return;
        };
        let was_active = self.active == Some(ActiveTab::Workspace(key));
        if let TabState::Active(entity) = &self.tabs[pos].state {
            entity.update(cx, |v, _| v.cancel_cicd_if_running());
        }
        self.tabs.remove(pos);
        if was_active {
            self.reset_overlay_for_tab_switch(window, cx);
            let next = self
                .tabs
                .get(pos)
                .or_else(|| pos.checked_sub(1).and_then(|i| self.tabs.get(i)))
                .map(|t| t.entry.key);
            if let Some(next_key) = next {
                self.activate_workspace(next_key, window, cx);
            } else {
                self.active = self.onboarding.as_ref().map(|_| ActiveTab::Onboarding);
                self.sync_window_title(window);
                self.persist_tabs(cx);
            }
        } else {
            self.persist_tabs(cx);
        }
        cx.notify();
    }

    /// 关闭其他工作区标签（仅直接关闭无未保存/无阻塞的标签；遇保护则停止并提示）。
    fn close_other_tabs(
        &mut self,
        keep: WorkspaceKey,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let targets: Vec<WorkspaceKey> = self
            .tabs
            .iter()
            .filter(|t| t.entry.key != keep)
            .map(|t| t.entry.key)
            .collect();
        self.close_batch_tabs(targets, keep, window, cx);
    }

    /// 关闭指定标签右侧的所有标签。
    fn close_right_tabs(
        &mut self,
        anchor: WorkspaceKey,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(pos) = self.tabs.iter().position(|t| t.entry.key == anchor) else {
            return;
        };
        let targets: Vec<WorkspaceKey> = self.tabs[pos + 1..].iter().map(|t| t.entry.key).collect();
        self.close_batch_tabs(targets, anchor, window, cx);
    }

    /// 批量关闭标签时保留含未保存草稿、写作或运行任务的标签，不静默丢弃用户状态。
    fn close_batch_tabs(
        &mut self,
        targets: Vec<WorkspaceKey>,
        focus_key: WorkspaceKey,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let mut blocked = 0usize;
        for key in targets {
            let Some(pos) = self.tabs.iter().position(|t| t.entry.key == key) else {
                continue;
            };
            let clean = match &self.tabs[pos].state {
                TabState::Active(entity) => entity.read(cx).close_guards().is_clean(),
                TabState::Loading(_, cancel) => {
                    cancel.cancel();
                    true
                }
                TabState::Dormant | TabState::Unavailable { .. } => true,
            };
            if clean {
                self.tabs.remove(pos);
            } else {
                blocked += 1;
            }
        }
        if blocked > 0 {
            let msg = format!("已保留 {blocked} 个含未保存编辑、任务或协作连接的工作区标签");
            self.push_notification(
                spatial::NotifyLevel::Warning,
                "部分标签已保留".into(),
                msg,
                spatial::NotifyAction::None,
                None,
                window,
                cx,
            );
        }
        self.activate_workspace(focus_key, window, cx);
    }

    /// 处理草稿暂存完成后的关闭动作。
    fn handle_draft_saved(
        &mut self,
        workspace: Option<WorkspaceKey>,
        close_window: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(key) = workspace else { return };
        if close_window {
            self.pending_window_saves.remove(&key);
            if self.closing_window && self.pending_window_saves.is_empty() {
                self.allow_window_close = true;
                self.persist_tabs(cx);
                window.remove_window();
            }
            return;
        }
        self.finish_close_tab(key, window, cx);
    }

    /// 处理 `Cmd+Q` 与应用菜单「退出 GitSpace」，复用窗口关闭拦截流程。
    fn request_quit_app(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.handle_window_close(window, cx) {
            window.remove_window();
        }
    }

    /// 退出前展示运行中的服务与终端清单，供用户选择保存会话快照或直接停止退出。
    fn open_exit_services_dialog(
        &mut self,
        sessions: Vec<(String, Vec<bg_jobs::ExitSessionSummary>)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let total: usize = sessions.iter().map(|(_, items)| items.len()).sum();
        let owner = cx.weak_entity();
        window.open_alert_dialog(cx, move |dialog, _, cx| {
            let mut rows = v_flex()
                .id("exit-sessions-list")
                .w_full()
                .max_h(px(240.))
                .overflow_y_scroll()
                .rounded(px(7.))
                .border_1()
                .border_color(cx.theme().border)
                .bg(cx.theme().muted.opacity(0.28));
            let mut shown = 0usize;
            for (ws_name, items) in &sessions {
                for item in items {
                    if shown >= 8 {
                        break;
                    }
                    rows = rows.child(
                        h_flex()
                            .w_full()
                            .px_3()
                            .py_1p5()
                            .gap_2()
                            .items_center()
                            .when(shown > 0, |r| {
                                r.border_t_1().border_color(cx.theme().border.opacity(0.5))
                            })
                            .child(
                                shell::icon(if item.is_shell { "terminal" } else { "play" })
                                    .size(px(12.))
                                    .text_color(cx.theme().primary),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .text_xs()
                                    .child(format!(
                                        "{ws_name} / {} · {}",
                                        item.checkout_label, item.title
                                    )),
                            )
                            .child(
                                div()
                                    .max_w(px(200.))
                                    .truncate()
                                    .font_family(cx.theme().mono_font_family.clone())
                                    .text_size(crate::themes::type_scale(cx).caption)
                                    .text_color(cx.theme().muted_foreground)
                                    .child(if item.is_managed {
                                        item.display_cmd.clone()
                                    } else if item.is_shell {
                                        "交互终端".into()
                                    } else {
                                        format!("$ {}", item.display_cmd)
                                    }),
                            ),
                    );
                    shown += 1;
                }
            }
            if total > shown {
                rows = rows.child(
                    div()
                        .px_3()
                        .py_1p5()
                        .border_t_1()
                        .border_color(cx.theme().border.opacity(0.5))
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child(format!("…及其他 {} 项会话", total - shown)),
                );
            }
            let o_drop = owner.clone();
            let o_save = owner.clone();
            dialog
                .width(px(560.))
                .title(format!("仍有 {total} 项服务或终端正在运行"))
                .description(
                    "内置终端与服务运行在 GitSpace 进程内，直接退出会断开终端连接。你可以保存会话快照并优雅停止后退出（下次打开可在「运维 → 服务与终端」一键恢复），或直接停止后退出。",
                )
                .child(rows)
                .footer(
                    DialogFooter::new()
                        .child(
                            Button::new("exit-stay")
                                .small()
                                .label("留在 GitSpace")
                                .on_click(|_, w, cx| w.close_dialog(cx)),
                        )
                        .child(
                            Button::new("exit-stop-only")
                                .small()
                                .outline()
                                .label("直接停止并退出")
                                .on_click(move |_, w, cx| {
                                    w.close_dialog(cx);
                                    let _ = o_drop.update(cx, |this, cx| {
                                        this.finish_exit_with_sessions(false, w, cx);
                                    });
                                }),
                        )
                        .child(
                            Button::new("exit-save-stop")
                                .small()
                                .primary()
                                .label("保存会话并停止退出")
                                .on_click(move |_, w, cx| {
                                    w.close_dialog(cx);
                                    let _ = o_save.update(cx, |this, cx| {
                                        this.finish_exit_with_sessions(true, w, cx);
                                    });
                                }),
                        ),
                )
        });
    }

    /// 持久化或清空会话快照，在后台并行优雅终止全部 PTY 子进程树后再执行草稿暂存与关窗。
    fn finish_exit_with_sessions(
        &mut self,
        save_sessions: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.skip_quit_snapshot = true;
        let mut tasks = Vec::new();
        for tab in &self.tabs {
            if let TabState::Active(entity) = &tab.state {
                entity.update(cx, |v, cx| {
                    v.persist_saved_bg_sessions_sync(save_sessions);
                    tasks.extend(v.take_all_exit_terminate_tasks(cx));
                });
            }
        }
        let task_bg = cx.background_spawn(async move {
            let handles: Vec<_> = tasks.into_iter().map(std::thread::spawn).collect();
            for h in handles {
                let _ = h.join();
            }
        });
        cx.spawn_in(window, async move |owner, cx| {
            task_bg.await;
            let _ = cx.update(|window, cx| {
                let _ = owner.update(cx, |this, cx| {
                    let mut needs_save = vec![];
                    for tab in &this.tabs {
                        if let TabState::Active(entity) = &tab.state {
                            let g = entity.read(cx).close_guards();
                            if g.unsaved_work || g.unsaved_docs {
                                needs_save.push((tab.entry.key, entity.clone()));
                            }
                        }
                    }
                    if !needs_save.is_empty() {
                        this.closing_window = true;
                        this.pending_window_saves = needs_save.iter().map(|(k, _)| *k).collect();
                        for (_, entity) in needs_save {
                            entity.update(cx, |v, cx| v.save_drafts_for_close(true, window, cx));
                        }
                        return;
                    }
                    this.allow_window_close = true;
                    this.persist_tabs(cx);
                    window.remove_window();
                });
            });
        })
        .detach();
    }

    /// 关闭整个窗口前检查所有已打开工作区的写入、运行中服务/终端与草稿，确保无数据或连接静默丢失。
    fn handle_window_close(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.allow_window_close {
            return true;
        }
        if self.closing_window && self.pending_window_saves.is_empty() {
            return true;
        }
        for tab in &self.tabs {
            if let TabState::Active(entity) = &tab.state {
                let guards = entity.read(cx).close_guards();
                if guards.has_hard_block() {
                    let msg = format!(
                        "「{}」正在执行操作或任务，请稍候再关闭窗口",
                        short_name(&tab.entry.root.path)
                    );
                    self.push_notification(
                        spatial::NotifyLevel::Warning,
                        "暂不能关闭窗口".into(),
                        msg,
                        spatial::NotifyAction::None,
                        None,
                        window,
                        cx,
                    );
                    return false;
                }
            }
        }
        let mut active_sessions = Vec::new();
        for tab in &self.tabs {
            if let TabState::Active(entity) = &tab.state {
                let items = entity.read(cx).active_exit_sessions();
                if !items.is_empty() {
                    active_sessions.push((short_name(&tab.entry.root.path), items));
                }
            }
        }
        if !active_sessions.is_empty() {
            let quit_mode = self
                .registry
                .as_ref()
                .ok()
                .and_then(|db| db.load_app_prefs().ok())
                .map(|p| p.shell.quit_with_active_sessions)
                .unwrap_or_else(|| "ask".into());
            match quit_mode.as_str() {
                "save_and_stop" => {
                    self.finish_exit_with_sessions(true, window, cx);
                    return false;
                }
                "stop_only" => {
                    self.finish_exit_with_sessions(false, window, cx);
                    return false;
                }
                _ => {
                    if !window.has_active_dialog(cx) {
                        self.open_exit_services_dialog(active_sessions, window, cx);
                    }
                    return false;
                }
            }
        }
        let mut needs_save = vec![];
        for tab in &self.tabs {
            if let TabState::Active(entity) = &tab.state {
                let g = entity.read(cx).close_guards();
                if g.unsaved_work || g.unsaved_docs {
                    needs_save.push((tab.entry.key, entity.clone()));
                }
            }
        }
        if !needs_save.is_empty() {
            if !window.has_active_dialog(cx) {
                self.closing_window = true;
                self.pending_window_saves = needs_save.iter().map(|(k, _)| *k).collect();
                for (_, entity) in needs_save {
                    entity.update(cx, |v, cx| v.save_drafts_for_close(true, window, cx));
                }
            }
            return false;
        }
        self.persist_tabs(cx);
        true
    }

    /// 循环切换相邻工作区标签（`Ctrl+Tab` / `Ctrl+Shift+Tab`）。
    fn step_tab(&mut self, delta: isize, window: &mut Window, cx: &mut Context<Self>) {
        if self.tabs.len() < 2 {
            return;
        }
        let current = match self.active {
            Some(ActiveTab::Workspace(key)) => self
                .tabs
                .iter()
                .position(|t| t.entry.key == key)
                .unwrap_or(0),
            _ => 0,
        };
        let len = self.tabs.len() as isize;
        let next = (current as isize + delta).rem_euclid(len) as usize;
        let key = self.tabs[next].entry.key;
        self.activate_workspace(key, window, cx);
    }

    /// 通过 `Cmd+1..9` 快速跳转到对应序号的工作区标签。
    fn select_tab_index(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(key) = self.tabs.get(index).map(|t| t.entry.key) {
            self.activate_workspace(key, window, cx);
        }
    }

    /// 返回通知中心浮层当前是否处于打开状态。
    pub(super) fn is_notifications_open(&self) -> bool {
        matches!(self.active_overlay, ActiveOverlay::Notifications)
    }

    /// 在打开浮层前记录触发源焦点（仅在当前无其他浮层打开时捕获）。
    fn capture_focus_before_overlay(&mut self, window: &Window, cx: &App) {
        if matches!(self.active_overlay, ActiveOverlay::None) {
            self.prev_focus = window.focused(cx);
        }
    }

    /// 浮层关闭后精准将焦点归还触发源；触发源失活时回退到窗口主焦点句柄。
    fn restore_focus_after_overlay(&mut self, window: &mut Window, cx: &mut App) {
        let target = self.prev_focus.take().unwrap_or_else(|| self.focus.clone());
        window.focus(&target, cx);
    }

    /// 关闭当前激活的任意顶层浮层，并无条件归还打开前记录的焦点。
    pub(super) fn close_overlay(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !matches!(self.active_overlay, ActiveOverlay::None) {
            self.active_overlay = ActiveOverlay::None;
            self.restore_focus_after_overlay(window, cx);
            cx.notify();
        }
    }

    /// 切换或关闭工作区标签时清空顶层浮层与旧焦点记录，避免跨工作区透传或归还失活句柄。
    fn reset_overlay_for_tab_switch(&mut self, window: &mut Window, cx: &mut App) {
        let had_overlay = !matches!(self.active_overlay, ActiveOverlay::None);
        self.active_overlay = ActiveOverlay::None;
        self.last_drawer = None;
        self.prev_focus = None;
        if had_overlay {
            window.focus(&self.focus, cx);
        }
    }

    /// 打开或切换右侧悬浮抽屉（自动互斥收起其他浮层并管理焦点归还）。
    pub(super) fn open_right_drawer(
        &mut self,
        kind: spatial::DrawerKind,
        toggle_if_same: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if toggle_if_same
            && matches!(self.active_overlay, ActiveOverlay::RightDrawer(k) if k == kind)
        {
            self.close_overlay(window, cx);
            return;
        }
        self.capture_focus_before_overlay(window, cx);
        self.last_drawer = Some(kind);
        self.active_overlay = ActiveOverlay::RightDrawer(kind);
        cx.notify();
    }

    /// 切换右上角通知中心浮层开关（点击灵动岛时调用）。
    pub(super) fn toggle_notifications(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_notifications_open() {
            self.close_overlay(window, cx);
            return;
        }
        self.capture_focus_before_overlay(window, cx);
        self.active_overlay = ActiveOverlay::Notifications;
        if let Some(banner_id) = self.notifications.active_banner_id.take() {
            if let Some(item) = self
                .notifications
                .items
                .iter_mut()
                .find(|i| i.id == banner_id)
            {
                item.read = true;
            }
            self.notifications.expanded_item_id = Some(banner_id);
            self.notifications.active_tab = spatial::NotificationTab::Messages;
        }
        cx.notify();
    }

    /// `Cmd+K` / `Cmd+T` 打开 Raycast 风格全局悬浮命令中心（0ms 瞬时响应）。
    pub(super) fn open_command_center(
        &mut self,
        workspace_first: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if window.has_active_dialog(cx) {
            return;
        }
        self.capture_focus_before_overlay(window, cx);
        let center = spatial::CommandCenter::new(workspace_first, window, cx);
        center.focus(window, cx);
        self.active_overlay = ActiveOverlay::CommandCenter(center);
        cx.notify();
    }

    /// 关闭全局悬浮命令中心并归还焦点（薄封装转发至统一 `close_overlay`）。
    pub(super) fn close_command_center(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if matches!(self.active_overlay, ActiveOverlay::CommandCenter(_)) {
            self.close_overlay(window, cx);
        }
    }

    /// 输入过滤词变更时将命令中心选中项重置至首项。
    pub(super) fn reset_command_center_selection(&mut self, cx: &mut Context<Self>) {
        if let ActiveOverlay::CommandCenter(c) = &mut self.active_overlay {
            c.selected = 0;
            cx.notify();
        }
    }

    /// 鼠标悬停同步命令中心高亮行。
    pub(super) fn hover_command_center_index(&mut self, idx: usize, cx: &mut Context<Self>) {
        if let ActiveOverlay::CommandCenter(c) = &mut self.active_overlay
            && c.selected != idx
        {
            c.selected = idx;
            cx.notify();
        }
    }

    /// 键盘上下键移动命令中心高亮行并滚动到目标项。
    pub(super) fn step_command_center(
        &mut self,
        delta: isize,
        total: usize,
        scroll_child_idx: usize,
        cx: &mut Context<Self>,
    ) {
        if total == 0 {
            return;
        }
        if let ActiveOverlay::CommandCenter(c) = &mut self.active_overlay {
            let next = (c.selected as isize + delta).rem_euclid(total as isize) as usize;
            c.selected = next;
            c.scroll.scroll_to_item(scroll_child_idx);
            cx.notify();
        }
    }

    /// 汇总全局与当前工作区可用命令条目（支持 `⌘T` 工作区优先排序）。
    fn collect_command_entries(
        &self,
        workspace_first: bool,
        cx: &App,
    ) -> Vec<spatial::CommandEntry> {
        let mut ws_items = Vec::new();
        for ws in &self.catalog.workspaces {
            let opened = self.tabs.iter().any(|t| t.entry.key == ws.key);
            let name = short_name(&ws.root.path);
            let path = ws.root.path.display().to_string();
            ws_items.push(spatial::CommandEntry {
                group: "工作区切换",
                label: if opened {
                    format!("{name} · 已打开")
                } else {
                    name.clone()
                },
                subtitle: path.clone(),
                icon: if opened { "layers" } else { "folder-git-2" },
                shortcut: "",
                keywords: format!("workspace switch {name} {path}"),
                action: spatial::CommandAction::SwitchWorkspace(ws.key),
            });
        }
        ws_items.push(spatial::CommandEntry {
            group: "工作区切换",
            label: "打开或登记目录…".into(),
            subtitle: "扫描客户目录并登记仓库".into(),
            icon: "folder-plus",
            shortcut: "⌘O",
            keywords: "open register new workspace add".into(),
            action: spatial::CommandAction::ChooseWorkspaceDir,
        });
        ws_items.push(spatial::CommandEntry {
            group: "工作区切换",
            label: "重新加载工作区列表".into(),
            subtitle: "刷新本地工作区索引".into(),
            icon: "refresh-cw",
            shortcut: "",
            keywords: "reload refresh catalog".into(),
            action: spatial::CommandAction::ReloadCatalog,
        });

        let mut space_items = Vec::new();
        if let Some(entity) = self.active_entity() {
            for (label, subtitle, icon, shortcut, kw, action) in [
                (
                    "多仓空间总览",
                    "Bento 卡片墙聚合全部仓库状态",
                    "layout-grid",
                    "⌘0",
                    "overview bento space dashboard",
                    spatial::CommandAction::OpenView(PrimaryView::Overview),
                ),
                (
                    "需求工作流",
                    "跨仓需求立项、分工与验收",
                    "list-checks",
                    "",
                    "work requirement board",
                    spatial::CommandAction::OpenView(PrimaryView::Work),
                ),
                (
                    "Git 客户端",
                    "提交历史、工作区变更与差异审阅",
                    "git-branch",
                    "",
                    "git history diff changes",
                    spatial::CommandAction::OpenView(PrimaryView::Git),
                ),
                (
                    "运维工作台",
                    "仓库命令、需求任务与服务终端",
                    "server",
                    "",
                    "ops services terminal command",
                    spatial::CommandAction::OpenView(PrimaryView::Ops),
                ),
                (
                    "CI/CD 流水线",
                    "本地构建、制品校验与发布部署",
                    "rocket",
                    "",
                    "cicd deploy build pipeline",
                    spatial::CommandAction::OpenCicd(None),
                ),
                (
                    "文档库",
                    "知识与规范文档编辑检索",
                    "book-open",
                    "",
                    "docs documents markdown knowledge",
                    spatial::CommandAction::OpenView(PrimaryView::Documents),
                ),
                (
                    "MCP 授权",
                    "外部 AI 连接授权与审计审批",
                    "plug",
                    "",
                    "mcp approval ai audit",
                    spatial::CommandAction::OpenView(PrimaryView::Mcp),
                ),
                (
                    "设置",
                    "外观、毛玻璃、字体、策略与快捷键",
                    "settings",
                    "⌘,",
                    "settings preferences theme font vibrancy",
                    spatial::CommandAction::OpenView(PrimaryView::Settings),
                ),
            ] {
                space_items.push(spatial::CommandEntry {
                    group: "空间与一级视图",
                    label: label.into(),
                    subtitle: subtitle.into(),
                    icon,
                    shortcut,
                    keywords: kw.into(),
                    action,
                });
            }
            entity.read(cx).append_workspace_commands(&mut space_items);
        }

        let quick_items = vec![
            spatial::CommandEntry {
                group: "快捷操作",
                label: "打开空间活动中心".into(),
                subtitle: "查看 CI/CD 进度、后台会话、待审批与最近提示".into(),
                icon: "activity",
                shortcut: "",
                keywords: "activity island sheet notifications".into(),
                action: spatial::CommandAction::OpenActivitySheet,
            },
            spatial::CommandEntry {
                group: "快捷操作",
                label: "切换浅色 / 深色主题".into(),
                subtitle: "立即应用至所有工作区".into(),
                icon: if cx.theme().is_dark() { "sun" } else { "moon" },
                shortcut: "⌘⇧L",
                keywords: "theme light dark appearance".into(),
                action: spatial::CommandAction::ToggleTheme,
            },
            spatial::CommandEntry {
                group: "快捷操作",
                label: "切换主题与外观设置".into(),
                subtitle: {
                    let presets = crate::themes::all_presets(cx);
                    let custom_n = presets.iter().filter(|p| p.source.is_user()).count();
                    if custom_n > 0 {
                        format!(
                            "当前主题：{} · 共 {} 套（含 {} 套自定义）",
                            crate::themes::active_preset(cx).name,
                            presets.len(),
                            custom_n
                        )
                    } else {
                        format!(
                            "当前主题：{} · 内置 {} 套毛诗词主题",
                            crate::themes::active_preset(cx).name,
                            presets.len()
                        )
                    }
                },
                icon: "palette",
                shortcut: "⌘,",
                keywords: "theme palette appearance color preset light dark".into(),
                action: spatial::CommandAction::OpenAppearanceSettings,
            },
            spatial::CommandEntry {
                group: "快捷操作",
                label: "收起或展开侧边栏".into(),
                subtitle: "Git 引用树 / CI/CD 编排态与战情态".into(),
                icon: "panel-left",
                shortcut: "⌘B",
                keywords: "sidebar refs collapse war room".into(),
                action: spatial::CommandAction::ToggleSidebar,
            },
            spatial::CommandEntry {
                group: "快捷操作",
                label: "Git 命令面板".into(),
                subtitle: "检索当前仓库全部 Git 操作".into(),
                icon: "command",
                shortcut: "⌘⇧K",
                keywords: "git palette commands".into(),
                action: spatial::CommandAction::OpenGitPalette(false),
            },
            spatial::CommandEntry {
                group: "快捷操作",
                label: "Git 文件定位".into(),
                subtitle: "快速跳转当前变更或仓内文件".into(),
                icon: "search",
                shortcut: "⌘P",
                keywords: "git files find".into(),
                action: spatial::CommandAction::OpenGitPalette(true),
            },
            spatial::CommandEntry {
                group: "快捷操作",
                label: "Git 获取 (Fetch)".into(),
                subtitle: "同步当前仓库远端引用状态".into(),
                icon: "refresh-cw",
                shortcut: "",
                keywords: "git fetch remote".into(),
                action: spatial::CommandAction::TriggerGitAction(false),
            },
            spatial::CommandEntry {
                group: "快捷操作",
                label: "Git 拉取 (Pull)".into(),
                subtitle: "拉取当前仓库上游更新".into(),
                icon: "arrow-down-to-line",
                shortcut: "",
                keywords: "git pull update".into(),
                action: spatial::CommandAction::TriggerGitAction(true),
            },
        ];

        let mut all = Vec::new();
        if workspace_first {
            all.extend(ws_items);
            all.extend(space_items);
            all.extend(quick_items);
        } else {
            all.extend(space_items);
            all.extend(quick_items);
            all.extend(ws_items);
        }
        all
    }

    /// 执行悬浮命令中心选中的动作并自动收起浮层。
    pub(super) fn execute_command_action(
        &mut self,
        action: spatial::CommandAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.close_command_center(window, cx);
        match action {
            spatial::CommandAction::SwitchWorkspace(key) => {
                self.activate_workspace(key, window, cx);
            }
            spatial::CommandAction::ChooseWorkspaceDir => self.choose_root(window, cx),
            spatial::CommandAction::ReloadCatalog => self.reload_catalog(window, cx),
            spatial::CommandAction::OpenView(view) => {
                if let Some(entity) = self.active_entity().cloned() {
                    entity.update(cx, |v, cx| v.navigate_view(view.index(), window, cx));
                }
            }
            spatial::CommandAction::OpenRequirement(req_id) => {
                if let Some(entity) = self.active_entity().cloned() {
                    entity.update(cx, |v, cx| {
                        v.jump_to_work(
                            WorkJump {
                                req_id: Some(req_id),
                                repo: None,
                                kind: WorkJumpKind::View,
                            },
                            window,
                            cx,
                        );
                    });
                }
            }
            spatial::CommandAction::NewRequirement => {
                if let Some(entity) = self.active_entity().cloned() {
                    entity.update(cx, |v, cx| v.trigger_new_requirement(window, cx));
                }
            }
            spatial::CommandAction::OpenWorkTriage => {
                if let Some(entity) = self.active_entity().cloned() {
                    entity.update(cx, |v, cx| v.open_work_triage(window, cx));
                }
            }
            spatial::CommandAction::OpenCicd(env_idx) => {
                if let Some(entity) = self.active_entity().cloned() {
                    entity.update(cx, |v, cx| v.open_cicd_env(env_idx, window, cx));
                }
            }
            spatial::CommandAction::OpenRepoGit(co) => {
                if let Some(entity) = self.active_entity().cloned() {
                    entity.update(cx, |v, cx| {
                        let q = v.query_for_checkout(co);
                        v.open_git(q, window, cx);
                    });
                }
            }
            spatial::CommandAction::OpenRepoOps { rel, cwd } => {
                if let Some(entity) = self.active_entity().cloned() {
                    entity.update(cx, |v, cx| v.open_ops_for_checkout(rel, cwd, window, cx));
                }
            }
            spatial::CommandAction::TriggerGitAction(is_pull) => {
                if let Some(entity) = self.active_entity().cloned() {
                    entity.update(cx, |v, cx| {
                        let act = if is_pull {
                            gitspace_domain::history::GitAction::Pull
                        } else {
                            gitspace_domain::history::GitAction::Fetch
                        };
                        v.choose_action(act, None, None, window, cx);
                    });
                }
            }
            spatial::CommandAction::OpenGitPalette(files) => {
                if let Some(entity) = self.active_entity().cloned() {
                    entity.update(cx, |v, cx| v.trigger_git_palette(files, window, cx));
                }
            }
            spatial::CommandAction::ToggleTheme => WorkspacePreview::theme(window, cx),
            spatial::CommandAction::OpenAppearanceSettings => {
                if let Some(entity) = self.active_entity().cloned() {
                    entity.update(cx, |v, cx| {
                        v.open_settings_section(
                            crate::preview::settings::SettingsSection::Appearance,
                            window,
                            cx,
                        );
                    });
                }
            }
            spatial::CommandAction::ToggleSidebar => {
                if let Some(entity) = self.active_entity().cloned() {
                    entity.update(cx, |v, cx| v.toggle_sidebar(window, cx));
                }
            }
            spatial::CommandAction::OpenActivitySheet => {
                if let Some(entity) = self.active_entity().cloned() {
                    entity.update(cx, |v, cx| v.open_activity_sheet(window, cx));
                }
            }
        }
    }

    /// `Cmd+T` 打开快速切换/新建工作区标签面板。
    fn open_launcher(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.open_command_center(true, window, cx);
    }

    /// 渲染统一顶栏：窗口控制区预留 + 工作区标签页 + 新建 `+` 菜单 + 灵动状态胶囊 + 右侧工具按钮。
    fn header(&self, window: &mut Window, cx: &mut Context<Self>) -> TitleBar {
        let dark = cx.theme().is_dark();
        let owner = cx.weak_entity();
        let active_entity = self.active_entity();
        let can_cancel = active_entity.is_some_and(|e| e.read(cx).can_cancel_overlay());
        let is_scanning = active_entity.is_some_and(|e| e.read(cx).is_scanning());
        let has_details = active_entity.is_some_and(|e| e.read(cx).has_details_panel());
        let docked = active_entity.is_some_and(|e| e.read(cx).docked(window));
        let approvals = active_entity.map_or(0, |e| e.read(cx).pending_approvals_count());
        let island_snap = active_entity
            .map(|e| e.read(cx).island_snapshot(cx))
            .unwrap_or_default();

        let mut tab_row = h_flex()
            .id("ws-tabs-scroll")
            .min_w_0()
            .flex_shrink_1()
            .h_full()
            .items_center()
            .gap(px(4.))
            .overflow_x_scroll()
            .track_scroll(&self.tab_scroll);

        let total = self.tabs.len();
        for (i, tab) in self.tabs.iter().enumerate() {
            let key = tab.entry.key;
            let is_active = self.active == Some(ActiveTab::Workspace(key));
            let name = short_name(&tab.entry.root.path);
            let full_path = tab.entry.root.path.display().to_string();
            let (badge, is_unavailable, status_hint) = match &tab.state {
                TabState::Active(entity) => (entity.read(cx).tab_badge(), false, String::new()),
                TabState::Loading(..) => (
                    TabBadge {
                        loading: true,
                        ..Default::default()
                    },
                    false,
                    "正在核验目录…".into(),
                ),
                TabState::Unavailable { reason, .. } => (TabBadge::default(), true, reason.clone()),
                TabState::Dormant => (TabBadge::default(), false, "延迟恢复 · 点击加载".into()),
            };
            let drag = DragTab {
                index: i,
                label: name.clone(),
            };
            let path_copy = full_path.clone();
            let owner_menu = owner.clone();
            let owner_click = owner.clone();
            let owner_mid = owner.clone();
            let owner_close = owner.clone();
            let owner_drop = owner.clone();

            let tab_id = key.0.as_u128() as u64;
            let mut item = h_flex()
                .id(("ws-tab", tab_id))
                .relative()
                .h(px(26.))
                .max_w(px(196.))
                .min_w(px(84.))
                .pl(px(8.))
                .pr(px(4.))
                .gap(px(5.))
                .flex_shrink_0()
                .items_center()
                .rounded(px(8.))
                .border_1()
                .text_size(crate::themes::type_scale(cx).compact)
                .cursor_pointer()
                .when(is_active, |e| style_active_ws_tab(e, cx))
                .when(!is_active, |e| {
                    let t = cx.theme();
                    let hover_bg = t.list_hover;
                    let hover_fg = t.foreground;
                    let press_bg = t.secondary_active;
                    e.border_color(transparent_black())
                        .text_color(t.muted_foreground)
                        .hover(move |s| s.bg(hover_bg).text_color(hover_fg))
                        .active(move |s| s.bg(press_bg))
                })
                .on_drag(drag, |drag, _, _, cx| {
                    cx.stop_propagation();
                    cx.new(|_| DragTabPreview {
                        label: drag.label.clone(),
                    })
                })
                .on_mouse_down(MouseButton::Left, |_, window, cx| {
                    window.prevent_default();
                    cx.stop_propagation();
                })
                .on_click(move |_, window, cx| {
                    let _ = owner_click.update(cx, |this, cx| {
                        this.activate_workspace(key, window, cx);
                    });
                })
                .on_mouse_down(MouseButton::Middle, move |_, window, cx| {
                    cx.stop_propagation();
                    let _ = owner_mid.update(cx, |this, cx| {
                        this.request_close_tab(key, window, cx);
                    });
                })
                .drag_over::<DragTab>(|style, _, _, cx| {
                    style.border_l_2().border_color(cx.theme().primary)
                })
                .on_drop(move |drag: &DragTab, _, cx| {
                    let _ = owner_drop.update(cx, |this, cx| {
                        this.reorder_tab(drag.index, i, cx);
                    });
                })
                .context_menu(move |mut menu, _, _| {
                    let o1 = owner_menu.clone();
                    let o2 = owner_menu.clone();
                    let o3 = owner_menu.clone();
                    let o4 = owner_menu.clone();
                    let o5 = owner_menu.clone();
                    let o6 = owner_menu.clone();
                    let o7 = owner_menu.clone();
                    let p = path_copy.clone();
                    menu = menu
                        .item(
                            PopupMenuItem::new("切换至此工作区")
                                .icon(shell::menu_icon("layers"))
                                .on_click(move |_, w, cx| {
                                    let _ = o1.update(cx, |this, cx| {
                                        this.activate_workspace(key, w, cx);
                                    });
                                }),
                        )
                        .item(
                            PopupMenuItem::new("重新核对目录与登记")
                                .icon(shell::menu_icon("refresh-cw"))
                                .on_click(move |_, w, cx| {
                                    let _ = o2.update(cx, |this, cx| {
                                        this.ensure_tab_loaded(key, w, cx);
                                    });
                                }),
                        )
                        .item(
                            PopupMenuItem::new("向左移动")
                                .disabled(i == 0)
                                .icon(shell::menu_icon("arrow-left"))
                                .on_click(move |_, _, cx| {
                                    let _ = o3.update(cx, |this, cx| {
                                        this.move_tab(i, -1, cx);
                                    });
                                }),
                        )
                        .item(
                            PopupMenuItem::new("向右移动")
                                .disabled(i + 1 >= total)
                                .icon(shell::menu_icon("arrow-right"))
                                .on_click(move |_, _, cx| {
                                    let _ = o4.update(cx, |this, cx| {
                                        this.move_tab(i, 1, cx);
                                    });
                                }),
                        )
                        .item(
                            PopupMenuItem::new("复制目录路径")
                                .icon(shell::menu_icon("copy"))
                                .on_click(move |_, _, cx| {
                                    cx.write_to_clipboard(ClipboardItem::new_string(p.clone()));
                                }),
                        )
                        .separator()
                        .item(
                            PopupMenuItem::new("关闭此标签")
                                .icon(shell::menu_icon("x"))
                                .on_click(move |_, w, cx| {
                                    let _ = o5.update(cx, |this, cx| {
                                        this.request_close_tab(key, w, cx);
                                    });
                                }),
                        )
                        .item(
                            PopupMenuItem::new("关闭其他标签")
                                .disabled(total <= 1)
                                .on_click(move |_, w, cx| {
                                    let _ = o6.update(cx, |this, cx| {
                                        this.close_other_tabs(key, w, cx);
                                    });
                                }),
                        )
                        .item(
                            PopupMenuItem::new("关闭右侧标签")
                                .disabled(i + 1 >= total)
                                .on_click(move |_, w, cx| {
                                    let _ = o7.update(cx, |this, cx| {
                                        this.close_right_tabs(key, w, cx);
                                    });
                                }),
                        );
                    menu
                });

            if badge.loading || badge.writing {
                item = item.child(Spinner::new().xsmall());
            } else if is_unavailable {
                item = item.child(
                    shell::icon("circle-alert")
                        .size(px(13.))
                        .text_color(cx.theme().danger),
                );
            } else {
                item = item.child(
                    shell::icon("layers")
                        .size(px(13.))
                        .text_color(if is_active {
                            cx.theme().link
                        } else {
                            cx.theme().muted_foreground
                        }),
                );
            }

            item = item.child(div().flex_1().min_w_0().truncate().child(name.clone()));

            if badge.pending_approvals > 0 {
                item = item.child(shell::pulse_dot(
                    ("ws-tab-pulse", tab_id),
                    cx.theme().danger,
                ));
            } else if badge.dirty {
                item = item.child(
                    div()
                        .size(px(6.))
                        .flex_shrink_0()
                        .rounded_full()
                        .bg(cx.theme().primary),
                );
            }

            item = item.child(
                Button::new(("ws-tab-close", tab_id))
                    .xsmall()
                    .ghost()
                    .icon(shell::icon("x").size(px(11.)))
                    .tooltip("关闭工作区标签   ⌘W（不删除数据）")
                    .on_click(move |_, window, cx| {
                        cx.stop_propagation();
                        let _ = owner_close.update(cx, |this, cx| {
                            this.request_close_tab(key, window, cx);
                        });
                    }),
            );

            if i > 0 {
                let prev_active = self
                    .tabs
                    .get(i - 1)
                    .is_some_and(|prev| self.active == Some(ActiveTab::Workspace(prev.entry.key)));
                if !is_active && !prev_active {
                    tab_row = tab_row.child(
                        div()
                            .w(px(1.))
                            .h(px(12.))
                            .flex_shrink_0()
                            .bg(cx.theme().border.opacity(0.65)),
                    );
                }
            }
            let tip_card_name = name.clone();
            let tip_card_path = full_path.clone();
            let tip_card_hint = status_hint.clone();
            let tip_card_dirty = badge.dirty;
            let tip_card_approvals = badge.pending_approvals;
            let tab_el = HoverCard::new(("ws-tab-hc", tab_id))
                .anchor(Anchor::TopLeft)
                .open_delay(Duration::from_millis(320))
                .close_delay(Duration::from_millis(120))
                .trigger(item)
                .content(move |_, _, cx| {
                    let t = cx.theme();
                    v_flex()
                        .w(px(280.))
                        .p_2p5()
                        .gap_1p5()
                        .child(
                            h_flex()
                                .gap_1p5()
                                .items_center()
                                .child(shell::icon("layers").size(px(13.)).text_color(t.primary))
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .truncate()
                                        .text_xs()
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .child(tip_card_name.clone()),
                                )
                                .when(tip_card_dirty, |r| {
                                    r.child(shell::badge("有草稿", shell::Tone::Warning, cx))
                                })
                                .when(tip_card_approvals > 0, |r| {
                                    r.child(shell::badge(
                                        format!("待审批 {tip_card_approvals}"),
                                        shell::Tone::Danger,
                                        cx,
                                    ))
                                }),
                        )
                        .child(
                            div()
                                .w_full()
                                .text_xs()
                                .line_height(px(16.))
                                .font_family(t.mono_font_family.clone())
                                .text_color(t.muted_foreground)
                                .whitespace_normal()
                                .child(tip_card_path.clone()),
                        )
                        .when(!tip_card_hint.is_empty(), |v| {
                            v.child(
                                div()
                                    .text_xs()
                                    .text_color(t.muted_foreground)
                                    .child(tip_card_hint.clone()),
                            )
                        })
                });
            tab_row = tab_row.child(tab_el);
        }

        if let Some((_, _, label)) = &self.onboarding {
            let is_active = self.active == Some(ActiveTab::Onboarding);
            let owner_click = owner.clone();
            let owner_close = owner.clone();
            tab_row = tab_row.child(
                h_flex()
                    .id("ws-tab-onboarding")
                    .relative()
                    .h(px(26.))
                    .max_w(px(196.))
                    .pl(px(8.))
                    .pr(px(4.))
                    .gap(px(5.))
                    .flex_shrink_0()
                    .items_center()
                    .rounded(px(8.))
                    .border_1()
                    .text_size(crate::themes::type_scale(cx).compact)
                    .cursor_pointer()
                    .when(is_active, |e| style_active_ws_tab(e, cx))
                    .when(!is_active, |e| {
                        let t = cx.theme();
                        let hover_bg = t.list_hover;
                        let hover_fg = t.foreground;
                        let press_bg = t.secondary_active;
                        e.border_color(transparent_black())
                            .text_color(t.muted_foreground)
                            .hover(move |s| s.bg(hover_bg).text_color(hover_fg))
                            .active(move |s| s.bg(press_bg))
                    })
                    .on_mouse_down(MouseButton::Left, |_, window, cx| {
                        window.prevent_default();
                        cx.stop_propagation();
                    })
                    .on_click(move |_, window, cx| {
                        let _ = owner_click.update(cx, |this, cx| {
                            this.activate_onboarding(window, cx);
                        });
                    })
                    .child(
                        shell::icon("folder-plus")
                            .size(px(13.))
                            .text_color(if is_active {
                                cx.theme().link
                            } else {
                                cx.theme().muted_foreground
                            }),
                    )
                    .child(div().flex_1().min_w_0().truncate().child(label.clone()))
                    .child(
                        Button::new("ws-tab-onboarding-close")
                            .xsmall()
                            .ghost()
                            .icon(shell::icon("x").size(px(11.)))
                            .tooltip("取消登记预览")
                            .on_click(move |_, w, cx| {
                                cx.stop_propagation();
                                let _ = owner_close.update(cx, |this, cx| {
                                    this.close_onboarding(w, cx);
                                });
                            }),
                    ),
            );
        }

        let owner_add = owner.clone();
        let add_btn = h_flex()
            .flex_shrink_0()
            .h(px(26.))
            .items_center()
            .pl_0p5()
            .on_mouse_down(MouseButton::Left, |_, window, cx| {
                window.prevent_default();
                cx.stop_propagation();
            })
            .child(
                Button::new("add-workspace-tab")
                    .xsmall()
                    .ghost()
                    .icon(shell::icon("plus").size(px(13.)))
                    .tooltip("新建或切换工作区   ⌘T / ⌘O")
                    .on_click(move |_, w, cx| {
                        cx.stop_propagation();
                        let _ = owner_add.update(cx, |this, cx| this.open_launcher(w, cx));
                    }),
            );

        let owner_cancel = owner.clone();
        let owner_mcp = owner.clone();
        let owner_dock = owner.clone();
        let active_theme_name = crate::themes::active_preset(cx).name.clone();

        let owner_island = owner.clone();
        let active_banner = self.notifications.active_banner().cloned();
        let unread_count = self.notifications.unread_count();
        let popover_open = self.is_notifications_open();
        let island_el = spatial::render_dynamic_island(
            &island_snap,
            active_banner.as_ref(),
            unread_count,
            popover_open,
            window,
            cx,
            move |w, cx| {
                let _ = owner_island.update(cx, |this, cx| {
                    this.toggle_notifications(w, cx);
                });
            },
        );
        let theme_menu_btn = Button::new("header-theme-picker")
            .xsmall()
            .ghost()
            .icon(shell::icon("palette").size(px(13.)))
            .tooltip(format!("切换主题（当前：{active_theme_name}）"))
            .dropdown_menu(move |mut menu, _, cx| {
                let active_theme_id = crate::themes::active_preset_id(cx).to_owned();
                let presets: Vec<crate::themes::ThemePreset> =
                    crate::themes::all_presets(cx).to_vec();
                menu = menu.label("浅色主题");
                for preset in presets
                    .iter()
                    .filter(|p| crate::themes::preset_mode(p) == ThemeMode::Light)
                {
                    let pid = preset.id.clone();
                    let label = if preset.overrides_builtin {
                        format!("{} · 已覆写", preset.name)
                    } else if preset.source.is_user() {
                        format!("{} · 自定义", preset.name)
                    } else {
                        preset.name.clone()
                    };
                    menu = menu.item(
                        PopupMenuItem::new(label)
                            .checked(active_theme_id == pid)
                            .on_click(move |_, w, cx| {
                                WorkspacePreview::select_theme_preset(&pid, Some(w), cx);
                            }),
                    );
                }
                menu = menu.separator().label("深色主题");
                for preset in presets
                    .iter()
                    .filter(|p| crate::themes::preset_mode(p) == ThemeMode::Dark)
                {
                    let pid = preset.id.clone();
                    let label = if preset.overrides_builtin {
                        format!("{} · 已覆写", preset.name)
                    } else if preset.source.is_user() {
                        format!("{} · 自定义", preset.name)
                    } else {
                        preset.name.clone()
                    };
                    menu = menu.item(
                        PopupMenuItem::new(label)
                            .checked(active_theme_id == pid)
                            .on_click(move |_, w, cx| {
                                WorkspacePreview::select_theme_preset(&pid, Some(w), cx);
                            }),
                    );
                }
                menu = menu.separator().item(
                    PopupMenuItem::new("重新加载主题配置")
                        .icon(shell::menu_icon("refresh-cw"))
                        .on_click(|_, w, cx| {
                            crate::themes::reload_theme_catalog(cx);
                            WorkspacePreview::reapply_persisted_appearance(Some(w), cx);
                        }),
                );
                menu.scrollable(true).max_h(px(480.))
            });

        TitleBar::new()
            .h(px(38.))
            .border_b_1()
            .border_color(crate::themes::elevated_border(cx).opacity(0.75))
            .bg(shell::chrome_shell_bg(cx, false))
            .child(
                h_flex()
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .pr_2()
                    .gap_2()
                    .items_center()
                    // 左区：交通灯分隔线 + 垂直居中胶囊工作区标签页与 `+` 按钮，中间留白供拖拽窗口。
                    .child(
                        h_flex()
                            .flex_1()
                            .min_w_0()
                            .h_full()
                            .gap_1()
                            .items_center()
                            .overflow_hidden()
                            .child(
                                div()
                                    .w(px(1.))
                                    .h(px(14.))
                                    .mr_1()
                                    .flex_shrink_0()
                                    .bg(cx.theme().border.opacity(0.6)),
                            )
                            .child(tab_row)
                            .child(add_btn),
                    )
                    // 右区：状态通知胶囊 + 取消/审批 + 主题下拉 + 详情停靠 + 明暗切换。
                    .child(
                        h_flex()
                            .flex_1()
                            .min_w(px(16.))
                            .h_full()
                            .gap_1p5()
                            .items_center()
                            .justify_end()
                            .child(island_el)
                            .when(can_cancel, |bar| {
                                bar.child(
                                    Button::new("header-cancel")
                                        .xsmall()
                                        .outline()
                                        .icon(shell::icon("x").size(px(11.)))
                                        .label(if is_scanning {
                                            "取消扫描"
                                        } else {
                                            "取消预览"
                                        })
                                        .on_click(move |_, window, cx| {
                                            let _ = owner_cancel.update(cx, |this, cx| {
                                                if let Some(entity) = this.active_entity().cloned()
                                                {
                                                    entity.update(cx, |v, cx| v.cancel(window, cx));
                                                }
                                            });
                                        }),
                                )
                            })
                            .when(approvals > 0, |bar| {
                                bar.child(
                                    Button::new("header-approvals")
                                        .xsmall()
                                        .outline()
                                        .icon(
                                            shell::icon("circle-alert")
                                                .size(px(13.))
                                                .text_color(cx.theme().danger),
                                        )
                                        .label(format!("待审批 {approvals}"))
                                        .tooltip("前往当前工作区 MCP 审批")
                                        .on_click(move |_, window, cx| {
                                            let _ = owner_mcp.update(cx, |this, cx| {
                                                if let Some(entity) = this.active_entity().cloned()
                                                {
                                                    entity.update(cx, |v, cx| {
                                                        v.open_mcp_view(window, cx)
                                                    });
                                                }
                                            });
                                        }),
                                )
                            })
                            .child(
                                div()
                                    .w(px(1.))
                                    .h(px(14.))
                                    .mx(px(2.))
                                    .flex_shrink_0()
                                    .bg(cx.theme().border.opacity(0.5)),
                            )
                            .child(theme_menu_btn)
                            .when(has_details, |bar| {
                                bar.child(
                                    shell::tool(
                                        "dock",
                                        "panel-right",
                                        if docked {
                                            "收起详情   ⌘⇧D"
                                        } else {
                                            "停靠详情   ⌘⇧D"
                                        },
                                    )
                                    .xsmall()
                                    .on_click(
                                        move |_, window, cx| {
                                            let _ = owner_dock.update(cx, |this, cx| {
                                                if let Some(entity) = this.active_entity().cloned()
                                                {
                                                    entity.update(cx, |v, cx| {
                                                        v.toggle_panel(window, cx)
                                                    });
                                                }
                                            });
                                        },
                                    ),
                                )
                            })
                            .child(
                                shell::tool(
                                    "theme",
                                    if dark { "sun" } else { "moon" },
                                    if dark {
                                        "切换浅色   ⌘⇧L"
                                    } else {
                                        "切换深色   ⌘⇧L"
                                    },
                                )
                                .xsmall()
                                .on_click(|_, window, cx| WorkspacePreview::theme(window, cx)),
                            ),
                    ),
            )
    }

    /// 渲染当前活动工作区的内容区域（包括休眠、加载中、离线/身份异常与空态）。
    fn body(&self, cx: &Context<Self>) -> AnyElement {
        match self.active {
            Some(ActiveTab::Onboarding) => {
                if let Some((entity, _, _)) = &self.onboarding {
                    return entity.clone().into_any_element();
                }
            }
            Some(ActiveTab::Workspace(key)) => {
                if let Some(tab) = self.tabs.iter().find(|t| t.entry.key == key) {
                    return match &tab.state {
                        TabState::Active(entity) => entity.clone().into_any_element(),
                        TabState::Dormant | TabState::Loading(..) => shell::panel(cx)
                            .flex_1()
                            .mx_2()
                            .my_1()
                            .child(shell::toolbar(cx).child(Spinner::new().xsmall()).child(
                                shell::title(format!(
                                    "正在恢复「{}」…",
                                    short_name(&tab.entry.root.path)
                                )),
                            ))
                            .child(shell::skeleton_workbench(cx))
                            .into_any_element(),
                        TabState::Unavailable { reason, offline } => {
                            let title = if *offline {
                                "工作区目录离线或未挂载"
                            } else {
                                "工作区身份校验失败"
                            };
                            let owner_retry = cx.weak_entity();
                            let owner_close = cx.weak_entity();
                            let path = tab.entry.root.path.display().to_string();
                            shell::panel(cx)
                                .flex_1()
                                .mx_2()
                                .my_1()
                                .child(shell::toolbar(cx).child(shell::title(title)))
                                .child(
                                    v_flex()
                                        .flex_1()
                                        .items_center()
                                        .justify_center()
                                        .p_4()
                                        .child(
                                            v_flex()
                                                .w_full()
                                                .max_w(px(500.))
                                                .p_5()
                                                .gap_3()
                                                .items_center()
                                                .rounded(px(10.))
                                                .border_1()
                                                .border_color(cx.theme().border)
                                                .bg(cx.theme().muted.opacity(0.25))
                                                .child(
                                                    div()
                                                        .flex()
                                                        .items_center()
                                                        .justify_center()
                                                        .size(px(44.))
                                                        .rounded_full()
                                                        .bg(cx.theme().danger.opacity(0.12))
                                                        .child(
                                                            shell::icon("circle-alert")
                                                                .size(px(22.))
                                                                .text_color(cx.theme().danger),
                                                        ),
                                                )
                                                .child(
                                                    div()
                                                        .text_sm()
                                                        .font_weight(FontWeight::SEMIBOLD)
                                                        .child(title),
                                                )
                                                .child(
                                                    div()
                                                        .text_xs()
                                                        .text_center()
                                                        .text_color(cx.theme().muted_foreground)
                                                        .child(reason.clone()),
                                                )
                                                .child(
                                                    div()
                                                        .w_full()
                                                        .rounded(px(7.))
                                                        .border_1()
                                                        .border_color(cx.theme().border)
                                                        .bg(cx.theme().background)
                                                        .child(shell::field(
                                                            0,
                                                            "原登记路径",
                                                            path,
                                                            cx,
                                                        )),
                                                )
                                                .child(
                                                    h_flex()
                                                        .gap_2()
                                                        .pt_1()
                                                        .child(
                                                            Button::new("retry-ws")
                                                                .small()
                                                                .primary()
                                                                .icon(shell::icon("refresh-cw"))
                                                                .label("重新核对")
                                                                .on_click(move |_, w, cx| {
                                                                    let _ = owner_retry.update(
                                                                        cx,
                                                                        |this, cx| {
                                                                            this.ensure_tab_loaded(
                                                                                key, w, cx,
                                                                            );
                                                                        },
                                                                    );
                                                                }),
                                                        )
                                                        .child(
                                                            Button::new("close-unavailable-ws")
                                                                .small()
                                                                .outline()
                                                                .label("关闭此标签")
                                                                .on_click(move |_, w, cx| {
                                                                    let _ = owner_close.update(
                                                                        cx,
                                                                        |this, cx| {
                                                                            this.request_close_tab(
                                                                                key, w, cx,
                                                                            );
                                                                        },
                                                                    );
                                                                }),
                                                        ),
                                                ),
                                        ),
                                )
                                .into_any_element()
                        }
                    };
                }
            }
            None => {}
        }

        let mut empty = shell::empty(
            if self.loaded { "folder-open" } else { "layers" },
            if self.loaded {
                "打开或登记工作区"
            } else {
                "工作区登记"
            },
            if !self.loaded || self.loading_catalog {
                "正在读取工作区列表…"
            } else {
                "选择客户目录扫描仓库，或打开已登记的工作区。"
            },
            cx,
        );
        if let Some(err) = &self.error {
            let mut err_col = v_flex()
                .mt_1()
                .max_w(px(560.))
                .gap(px(2.))
                .text_xs()
                .text_color(cx.theme().danger);
            for line in err.split('\n') {
                err_col = err_col.child(div().w_full().min_w_0().whitespace_normal().child(
                    if line.is_empty() {
                        " ".to_owned()
                    } else {
                        line.to_owned()
                    },
                ));
            }
            empty = empty.child(err_col);
        }
        if self.loaded {
            let mut actions = h_flex().mt_2().gap_2();
            actions = actions.child(
                Button::new("shell-start-choose")
                    .small()
                    .primary()
                    .icon(shell::icon("folder-plus"))
                    .label("选择目录…")
                    .on_click(cx.listener(|this, _, w, cx| this.choose_root(w, cx))),
            );
            if !self.catalog.workspaces.is_empty() {
                actions = actions.child(
                    Button::new("shell-start-open")
                        .small()
                        .outline()
                        .icon(shell::icon("search"))
                        .label("打开已有工作区")
                        .on_click(cx.listener(|this, _, w, cx| this.open_launcher(w, cx))),
                );
            }
            empty = empty.child(actions);
            if !self.catalog.workspaces.is_empty() {
                let mut recent = v_flex()
                    .mt_3()
                    .w_full()
                    .max_w(px(480.))
                    .overflow_hidden()
                    .rounded(px(8.))
                    .border_1()
                    .border_color(cx.theme().border)
                    .bg(cx.theme().muted.opacity(0.18))
                    .child(shell::section_header(
                        "已登记工作区",
                        Some(self.catalog.workspaces.len()),
                        cx,
                    ));
                let owner_recent = cx.weak_entity();
                let mut items = v_flex().p_1().gap(px(2.));
                for (i, ws) in self.catalog.workspaces.iter().take(5).enumerate() {
                    let key = ws.key;
                    let name = short_name(&ws.root.path);
                    let path = ws.root.path.display().to_string();
                    let o = owner_recent.clone();
                    items = items.child(
                        shell::row(("welcome-ws", i), false, false, cx)
                            .child(shell::icon("folder-git-2").size(px(15.)))
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .text_xs()
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(cx.theme().foreground)
                                    .child(name),
                            )
                            .child(
                                shell::text(("welcome-ws-path", i), path)
                                    .text_xs()
                                    .text_color(cx.theme().muted_foreground),
                            )
                            .on_click(move |_, w, cx| {
                                let _ = o.update(cx, |this, cx| {
                                    this.activate_workspace(key, w, cx);
                                });
                            }),
                    );
                }
                recent = recent.child(items);
                empty = empty.child(recent);
            }
            empty = empty.child(
                h_flex()
                    .mt_3()
                    .gap_4()
                    .child(shell::kbd_hint("⌘O", "登记目录", cx))
                    .child(shell::kbd_hint("⌘T", "快速切换", cx)),
            );
        }
        shell::panel(cx)
            .flex_1()
            .mx_2()
            .my_1()
            .child(shell::toolbar(cx).child(shell::title("GitSpace")))
            .child(empty)
            .into_any_element()
    }
}

impl Render for AppShell {
    /// 统一承载顶栏、工作区标签快捷键上下文与当前激活工作区视图。
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let cmd_overlay = match &self.active_overlay {
            ActiveOverlay::CommandCenter(center) => {
                let entries = self.collect_command_entries(center.workspace_first, cx);
                Some(spatial::render_command_center_overlay(
                    center, entries, window, cx,
                ))
            }
            _ => None,
        };
        let drawer_open = matches!(self.active_overlay, ActiveOverlay::RightDrawer(_));
        let drawer_kind = match self.active_overlay {
            ActiveOverlay::RightDrawer(kind) => Some(kind),
            _ => self.last_drawer,
        };
        let drawer_pres = shell::presence_normal("right-drawer-pres", drawer_open, window, cx);
        let drawer_el = if drawer_pres.should_render() {
            if let (Some(kind), Some(entity)) = (drawer_kind, self.active_entity().cloned()) {
                let (title, width, body) = match kind {
                    spatial::DrawerKind::Activity => entity
                        .read(cx)
                        .build_activity_drawer_body(entity.downgrade(), cx),
                    spatial::DrawerKind::CicdHistory => entity
                        .read(cx)
                        .build_cicd_history_drawer_body(entity.downgrade(), cx),
                    spatial::DrawerKind::RemoteOps => entity
                        .read(cx)
                        .build_remote_ops_drawer_body(entity.downgrade(), cx),
                };
                let close_owner = cx.weak_entity();
                Some(shell::right_drawer(
                    title,
                    width,
                    drawer_pres.progress,
                    body,
                    move |w, cx| {
                        let _ = close_owner.update(cx, |this, cx| {
                            this.close_overlay(w, cx);
                        });
                    },
                    cx,
                ))
            } else {
                None
            }
        } else {
            if !drawer_open && self.last_drawer.is_some() {
                self.last_drawer = None;
            }
            None
        };
        let notify_pres = shell::presence_fast(
            "notify-popover-pres",
            self.is_notifications_open(),
            window,
            cx,
        );
        let notify_overlay = if notify_pres.should_render() {
            let active_ent = self.active_entity().cloned();
            let (snap, bg_items, latest_run) = if let Some(entity) = &active_ent {
                let v = entity.read(cx);
                let s = v.island_snapshot(cx);
                let items = v
                    .bg_runs
                    .iter()
                    .map(|r| {
                        (
                            r.id,
                            r.checkout_label.clone(),
                            r.title.clone(),
                            r.is_running(),
                            r.is_shell,
                        )
                    })
                    .collect::<Vec<_>>();
                let run = v.ops.as_ref().and_then(|o| o.cicd.runs.first().cloned());
                (s, items, run)
            } else {
                (spatial::IslandSnapshot::default(), vec![], None)
            };
            Some(spatial::render_notification_popover(
                &self.notifications,
                &snap,
                &bg_items,
                latest_run.as_ref(),
                notify_pres.progress,
                active_ent.map(|e| e.downgrade()),
                cx.weak_entity(),
                cx,
            ))
        } else {
            None
        };
        let root_backdrop = shell::backdrop_layer_for_preset(
            crate::themes::active_preset(cx),
            crate::ui::prefs::backdrop_intensity(cx) * 1.45,
            cx.theme().sidebar,
            0.22,
            0.0,
        );
        v_flex()
            .relative()
            .size_full()
            .key_context("GitSpace")
            .track_focus(&self.focus)
            .bg(shell::chrome_shell_bg(cx, true))
            .text_color(cx.theme().foreground)
            .font_family(cx.theme().font_family.clone())
            .text_size(cx.theme().font_size)
            .font_weight(WorkspacePreview::current_ui_font_weight(cx))
            .when_some(root_backdrop, |root, art| root.child(art))
            .capture_key_down(cx.listener(|this, ev: &KeyDownEvent, window, cx| {
                if ev.keystroke.key == "escape"
                    && !window.has_active_dialog(cx)
                    && !matches!(this.active_overlay, ActiveOverlay::None)
                {
                    cx.stop_propagation();
                    this.close_overlay(window, cx);
                }
            }))
            .on_action(cx.listener(|this, _: &ChooseRoot, w, cx| this.choose_root(w, cx)))
            .on_action(cx.listener(|this, _: &QuitApp, w, cx| this.request_quit_app(w, cx)))
            .on_action(cx.listener(|this, _: &OpenCommandCenter, w, cx| {
                this.open_command_center(false, w, cx)
            }))
            .on_action(cx.listener(|this, _: &ToggleOverview, w, cx| {
                if let Some(entity) = this.active_entity().cloned() {
                    entity.update(cx, |v, cx| v.toggle_overview(w, cx));
                }
            }))
            .on_action(cx.listener(|this, _: &ToggleSidebar, w, cx| {
                if let Some(entity) = this.active_entity().cloned() {
                    entity.update(cx, |v, cx| v.toggle_sidebar(w, cx));
                }
            }))
            .on_action(cx.listener(|this, _: &NewWorkspaceTab, w, cx| this.open_launcher(w, cx)))
            .on_action(
                cx.listener(|this, _: &CloseWorkspaceTab, w, cx| match this.active {
                    Some(ActiveTab::Workspace(key)) => this.request_close_tab(key, w, cx),
                    Some(ActiveTab::Onboarding) => this.close_onboarding(w, cx),
                    None => {}
                }),
            )
            .on_action(cx.listener(|this, _: &NextWorkspaceTab, w, cx| this.step_tab(1, w, cx)))
            .on_action(cx.listener(|this, _: &PrevWorkspaceTab, w, cx| this.step_tab(-1, w, cx)))
            .on_action(cx.listener(|this, _: &SelectTab1, w, cx| this.select_tab_index(0, w, cx)))
            .on_action(cx.listener(|this, _: &SelectTab2, w, cx| this.select_tab_index(1, w, cx)))
            .on_action(cx.listener(|this, _: &SelectTab3, w, cx| this.select_tab_index(2, w, cx)))
            .on_action(cx.listener(|this, _: &SelectTab4, w, cx| this.select_tab_index(3, w, cx)))
            .on_action(cx.listener(|this, _: &SelectTab5, w, cx| this.select_tab_index(4, w, cx)))
            .on_action(cx.listener(|this, _: &SelectTab6, w, cx| this.select_tab_index(5, w, cx)))
            .on_action(cx.listener(|this, _: &SelectTab7, w, cx| this.select_tab_index(6, w, cx)))
            .on_action(cx.listener(|this, _: &SelectTab8, w, cx| this.select_tab_index(7, w, cx)))
            .on_action(cx.listener(|this, _: &SelectTab9, w, cx| this.select_tab_index(8, w, cx)))
            .on_action(cx.listener(|this, _: &RefreshWorkspace, w, cx| {
                if let Some(entity) = this.active_entity().cloned() {
                    entity.update(cx, |v, cx| v.refresh(w, cx));
                } else {
                    this.reload_catalog(w, cx);
                }
            }))
            .on_action(cx.listener(|this, _: &ToggleDetails, w, cx| {
                if let Some(entity) = this.active_entity().cloned() {
                    entity.update(cx, |v, cx| v.toggle_panel(w, cx));
                }
            }))
            .on_action(cx.listener(|this, _: &GitCommands, w, cx| {
                if let Some(entity) = this.active_entity().cloned() {
                    entity.update(cx, |v, cx| v.trigger_git_palette(false, w, cx));
                }
            }))
            .on_action(cx.listener(|this, _: &GitFiles, w, cx| {
                if let Some(entity) = this.active_entity().cloned() {
                    entity.update(cx, |v, cx| v.trigger_git_palette(true, w, cx));
                }
            }))
            .on_action(cx.listener(|this, _: &FindRepository, w, cx| {
                if let Some(entity) = this.active_entity().cloned() {
                    entity.update(cx, |v, cx| v.focus_current_search(w, cx));
                }
            }))
            .on_action(cx.listener(|this, _: &OpenSettings, w, cx| {
                if let Some(entity) = this.active_entity().cloned() {
                    entity.update(cx, |v, cx| {
                        v.navigate_view(PrimaryView::Settings.index(), w, cx)
                    });
                }
            }))
            .on_action(cx.listener(|this, _: &DocToggleSplit, w, cx| {
                if let Some(entity) = this.active_entity().cloned() {
                    entity.update(cx, |v, cx| v.doc_toggle_split(w, cx));
                }
            }))
            .on_action(cx.listener(|this, _: &DocCycleMode, w, cx| {
                if let Some(entity) = this.active_entity().cloned() {
                    entity.update(cx, |v, cx| v.doc_cycle_mode(w, cx));
                }
            }))
            .on_action(cx.listener(|this, _: &DocSave, w, cx| {
                if let Some(entity) = this.active_entity().cloned() {
                    entity.update(cx, |v, cx| v.doc_save_active(w, cx));
                }
            }))
            .on_action(cx.listener(|this, _: &DocNew, w, cx| {
                if let Some(entity) = this.active_entity().cloned() {
                    entity.update(cx, |v, cx| v.doc_new_knowledge(w, cx));
                }
            }))
            .on_action(cx.listener(|this, _: &DocNavBack, w, cx| {
                if let Some(entity) = this.active_entity().cloned() {
                    entity.update(cx, |v, cx| v.doc_nav_back(w, cx));
                }
            }))
            .on_action(cx.listener(|this, _: &DocNavForward, w, cx| {
                if let Some(entity) = this.active_entity().cloned() {
                    entity.update(cx, |v, cx| v.doc_nav_forward(w, cx));
                }
            }))
            .on_action(|_: &ChangeTheme, window, cx| WorkspacePreview::theme(window, cx))
            .on_action(|_: &UnboundShortcut, _, _| {})
            .child(self.header(window, cx))
            .child(h_flex().flex_1().min_h_0().w_full().child(self.body(cx)))
            .when_some(drawer_el, |root, dr| root.child(dr))
            .when_some(notify_overlay, |root, no| root.child(no))
            .when_some(cmd_overlay, |root, ov| root.child(ov))
    }
}
