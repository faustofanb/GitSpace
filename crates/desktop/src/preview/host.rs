//! 窗口级多工作区标签页宿主。统一管理标题栏、工作区 TAB 生命周期、延迟恢复、拖拽排序与关闭保护。

use super::*;
use gitspace_application::restore;
use gitspace_workspace::WindowTabs;
use std::sync::{
    Mutex,
    atomic::{AtomicU64, Ordering},
};
use gpui_kit::component::{
    TitleBar,
    animation::ease_out_cubic,
    command::{Command, CommandItem, CommandState},
    menu::{ContextMenuExt, PopupMenuItem},
    spinner::Spinner,
    tooltip::Tooltip,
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
            .text_size(px(12.))
            .text_color(cx.theme().foreground)
            .child(shell::icon("layers").size(px(13.)))
            .child(self.label.clone())
    }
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
    pending_window_saves: BTreeSet<WorkspaceKey>,
    tabs_seq: Arc<AtomicU64>,
    tabs_lock: Arc<Mutex<()>>,
    ticket: u64,
}

impl AppShell {
    /// 启动窗口时仅读取全局登记索引和标签顺序，仅对最后活动标签执行按需核验与恢复。
    pub(crate) fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        WorkspacePreview::reapply_persisted_appearance(Some(window), cx);
        let focus = cx.focus_handle();
        window.focus(&focus, cx);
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
            pending_window_saves: BTreeSet::new(),
            tabs_seq: Arc::new(AtomicU64::new(0)),
            tabs_lock: Arc::new(Mutex::new(())),
            ticket: 0,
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
                                let Some(entry) =
                                    this.catalog.workspaces.iter().find(|w| w.key == *key).cloned()
                                else {
                                    continue;
                                };
                                if let Some(pos) =
                                    existing.iter().position(|t| t.entry.key == *key)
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
                            if let Some(active_key) = saved_tabs.active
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
            if tabs_seq.load(Ordering::Acquire) == seq {
                let _ = db.save_window_tabs(&state);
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
                    this.save_workspace_ui_state(*key, state.clone(), cx);
                }
                WorkspaceEvent::DraftSavedForClose {
                    workspace,
                    close_window,
                } => {
                    this.handle_draft_saved(*workspace, *close_window, window, cx);
                }
                WorkspaceEvent::ChromeChanged => {
                    cx.notify();
                }
            },
        )
    }

    /// 后台持久化单个工作区的非敏感 UI 布局状态。
    fn save_workspace_ui_state(
        &self,
        key: WorkspaceKey,
        state: WorkspaceUiState,
        cx: &App,
    ) {
        let Ok(db) = &self.registry else { return };
        let db = db.clone();
        cx.background_spawn(async move {
            let _ = db.save_ui_state(key, &state);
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
        self.active = Some(ActiveTab::Workspace(key));
        self.sync_window_title(window);
        self.persist_tabs(cx);
        cx.notify();
    }

    /// 取消新建登记引导标签并回退至最近有效的工作区标签。
    fn close_onboarding(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.onboarding = None;
        if matches!(self.active, Some(ActiveTab::Onboarding)) {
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
        for tab in &self.tabs {
            if let TabState::Active(entity) = &tab.state {
                let is_target = tab.entry.key == key;
                entity.update(cx, |v, cx| v.set_tab_active(is_target, window, cx));
            }
        }
        if let Some((entity, _, _)) = &self.onboarding {
            entity.update(cx, |v, cx| v.set_tab_active(false, window, cx));
        }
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
            let _permit = limiter.acquire(high_priority, &bg_cancel)?;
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
                        Ok(Err(e)) => this.error = Some(format!("无法选择目录 · {e}")),
                        Err(_) => this.error = Some("目录选择器已关闭".into()),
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
        let entity = cx.new(|cx| {
            WorkspacePreview::for_onboarding(db, catalog, limiter, root, window, cx)
        });
        let sub = self.subscribe_entity(&entity, window, cx);
        self.onboarding = Some((entity, sub, label));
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
            window.open_alert_dialog(cx, move |dialog, _, _| {
                dialog
                    .title("暂不能关闭工作区标签")
                    .description(reason.clone())
                    .footer(
                        DialogFooter::new().child(
                            Button::new("tab-block-ok")
                                .small()
                                .primary()
                                .label("知道了")
                                .on_click(|_, w, cx| w.close_dialog(cx)),
                        ),
                    )
            });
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
            lines.push(format!("有 {} 条待人工审批的返工请求", guards.pending_approvals));
        }
        if guards.owned_services > 0 {
            lines.push(format!(
                "有 {} 个已启动的服务或终端（关闭标签不会强制终止进程）",
                guards.owned_services
            ));
        }
        let has_drafts = guards.unsaved_work || guards.unsaved_docs;
        let desc = format!(
            "关闭标签仅从当前窗口移除视图，不会删除登记或业务数据。\n{}",
            lines.join(" · ")
        );
        window.open_alert_dialog(cx, move |dialog, _, _| {
            let owner_keep = owner.clone();
            let owner_save = owner.clone();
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
            if has_drafts {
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
            }
            footer = footer.child(
                Button::new("tab-force-close")
                    .small()
                    .when(!has_drafts, ButtonVariants::primary)
                    .label("关闭此标签")
                    .on_click(move |_, w, cx| {
                        w.close_dialog(cx);
                        let _ = owner_close.update(cx, |this, cx| {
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
    fn finish_close_tab(
        &mut self,
        key: WorkspaceKey,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(pos) = self.tabs.iter().position(|t| t.entry.key == key) else {
            return;
        };
        let was_active = self.active == Some(ActiveTab::Workspace(key));
        self.tabs.remove(pos);
        if was_active {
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
        let targets: Vec<WorkspaceKey> = self.tabs[pos + 1..]
            .iter()
            .map(|t| t.entry.key)
            .collect();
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
            self.error = Some(format!(
                "已保留 {blocked} 个含未保存编辑、任务或协作连接的工作区标签"
            ));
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
                window.remove_window();
            }
            return;
        }
        self.finish_close_tab(key, window, cx);
    }

    /// 关闭整个窗口前检查所有已打开工作区的写入与草稿，确保无数据丢失。
    fn handle_window_close(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.closing_window && self.pending_window_saves.is_empty() {
            return true;
        }
        for tab in &self.tabs {
            if let TabState::Active(entity) = &tab.state {
                let guards = entity.read(cx).close_guards();
                if guards.has_hard_block() {
                    self.error = Some(format!(
                        "「{}」正在执行操作或任务，请稍候再关闭窗口",
                        short_name(&tab.entry.root.path)
                    ));
                    cx.notify();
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

    /// `Cmd+T` 打开快速切换/新建工作区标签面板。
    fn open_launcher(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if window.has_active_dialog(cx) {
            return;
        }
        #[derive(Clone)]
        enum Launch {
            Workspace(WorkspaceKey),
            ChooseDir,
            Reload,
        }
        let mut items: Vec<(Launch, String, &'static str, String)> = vec![];
        for ws in &self.catalog.workspaces {
            let opened = self.tabs.iter().any(|t| t.entry.key == ws.key);
            let name = short_name(&ws.root.path);
            let suffix = if opened { " · 已打开" } else { "" };
            items.push((
                Launch::Workspace(ws.key),
                format!("{name}{suffix}   {}", ws.root.path.display()),
                if opened { "layers" } else { "folder-git-2" },
                format!("{name} {}", ws.root.path.display()),
            ));
        }
        items.push((
            Launch::ChooseDir,
            "打开或登记目录…   ⌘O".into(),
            "folder-plus",
            "open register new workspace".into(),
        ));
        items.push((
            Launch::Reload,
            "重新加载工作区列表".into(),
            "refresh-cw",
            "reload refresh catalog".into(),
        ));
        let choices = Rc::new(items);
        let owner = cx.weak_entity();
        let state = cx.new(|cx| CommandState::new(window, cx));
        let focus_state = state.clone();
        window.open_dialog(cx, move |dialog, _, _| {
            let owner = owner.clone();
            let list = choices.clone();
            let palette = Command::new(&state)
                .placeholder("按工作区名称或路径搜索")
                .highlight_matches(true)
                .items(choices.iter().map(|(_, label, icon, kw)| {
                    CommandItem::new()
                        .label(label.clone())
                        .icon(shell::icon(icon))
                        .keywords([kw.clone()])
                }))
                .on_confirm(move |index, window, cx| {
                    let Some((action, ..)) = list.get(index.row).cloned() else {
                        return;
                    };
                    window.close_dialog(cx);
                    let _ = owner.update(cx, |this, cx| match action {
                        Launch::Workspace(key) => this.activate_workspace(key, window, cx),
                        Launch::ChooseDir => this.choose_root(window, cx),
                        Launch::Reload => this.reload_catalog(window, cx),
                    });
                });
            dialog
                .w(px(560.))
                .title("切换或打开工作区")
                .child(palette)
        });
        window.on_next_frame(move |window, cx| {
            if window.has_active_dialog(cx) {
                focus_state.read(cx).focus_handle(cx).focus(window, cx);
            }
        });
    }

    /// 渲染统一顶栏：窗口控制区预留 + 工作区标签页 + 新建 `+` 菜单 + 拖拽空白 + 右侧工具按钮。
    fn header(&self, window: &Window, cx: &Context<Self>) -> TitleBar {
        let dark = cx.theme().is_dark();
        let owner = cx.weak_entity();
        let active_entity = self.active_entity();
        let can_cancel = active_entity.is_some_and(|e| e.read(cx).can_cancel_overlay());
        let is_scanning = active_entity.is_some_and(|e| e.read(cx).is_scanning());
        let has_details = active_entity.is_some_and(|e| e.read(cx).has_details_panel());
        let docked = active_entity.is_some_and(|e| e.read(cx).docked(window));
        let approvals = active_entity.map_or(0, |e| e.read(cx).pending_approvals_count());

        let mut tab_row = h_flex()
            .id("workspace-tabs")
            .min_w_0()
            .h_full()
            .items_end()
            .gap(px(2.))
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
                TabState::Unavailable { reason, .. } => {
                    (TabBadge::default(), true, reason.clone())
                }
                TabState::Dormant => (
                    TabBadge::default(),
                    false,
                    "延迟恢复 · 点击加载".into(),
                ),
            };
            let tip = if status_hint.is_empty() {
                full_path.clone()
            } else {
                format!("{full_path}\n{status_hint}")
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

            let mut item = h_flex()
                .id(("ws-tab", i))
                .relative()
                .h(px(29.))
                .max_w(px(208.))
                .min_w(px(92.))
                .px_2()
                .gap(px(6.))
                .flex_shrink_0()
                .items_center()
                .rounded_t(px(7.))
                .border_t_1()
                .border_l_1()
                .border_r_1()
                .text_size(px(12.))
                .cursor_pointer()
                .when(is_active, |e| {
                    e.bg(cx.theme().background)
                        .border_color(cx.theme().border)
                        .text_color(cx.theme().foreground)
                        .font_weight(FontWeight::MEDIUM)
                        .child(
                            div()
                                .absolute()
                                .top_0()
                                .left(px(8.))
                                .right(px(8.))
                                .h(px(2.))
                                .rounded_b(px(2.))
                                .bg(cx.theme().primary)
                                .with_animation(
                                    ("ws-tab-top", i),
                                    Animation::new(Duration::from_millis(140))
                                        .with_easing(ease_out_cubic),
                                    |el, t| el.opacity(t),
                                ),
                        )
                })
                .when(!is_active, |e| {
                    e.border_color(transparent_black())
                        .text_color(cx.theme().muted_foreground)
                        .hover(|s| s.bg(cx.theme().list_hover))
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
                .tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx))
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
                                .icon(shell::icon("layers"))
                                .on_click(move |_, w, cx| {
                                    let _ = o1.update(cx, |this, cx| {
                                        this.activate_workspace(key, w, cx);
                                    });
                                }),
                        )
                        .item(
                            PopupMenuItem::new("重新核对目录与登记")
                                .icon(shell::icon("refresh-cw"))
                                .on_click(move |_, w, cx| {
                                    let _ = o2.update(cx, |this, cx| {
                                        this.ensure_tab_loaded(key, w, cx);
                                    });
                                }),
                        )
                        .item(
                            PopupMenuItem::new("向左移动")
                                .disabled(i == 0)
                                .icon(shell::icon("arrow-left"))
                                .on_click(move |_, _, cx| {
                                    let _ = o3.update(cx, |this, cx| {
                                        this.move_tab(i, -1, cx);
                                    });
                                }),
                        )
                        .item(
                            PopupMenuItem::new("向右移动")
                                .disabled(i + 1 >= total)
                                .icon(shell::icon("arrow-right"))
                                .on_click(move |_, _, cx| {
                                    let _ = o4.update(cx, |this, cx| {
                                        this.move_tab(i, 1, cx);
                                    });
                                }),
                        )
                        .item(
                            PopupMenuItem::new("复制目录路径")
                                .icon(shell::icon("copy"))
                                .on_click(move |_, _, cx| {
                                    cx.write_to_clipboard(ClipboardItem::new_string(p.clone()));
                                }),
                        )
                        .separator()
                        .item(
                            PopupMenuItem::new("关闭此标签")
                                .icon(shell::icon("x"))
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
                            cx.theme().foreground
                        } else {
                            cx.theme().muted_foreground
                        }),
                );
            }

            item = item.child(div().flex_1().min_w_0().truncate().child(name));

            if badge.pending_approvals > 0 {
                item = item.child(shell::pulse_dot(("ws-tab-pulse", i), cx.theme().danger));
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
                Button::new(("ws-tab-close", i))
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
                            .h(px(14.))
                            .mb(px(7.))
                            .flex_shrink_0()
                            .bg(cx.theme().border.opacity(0.7)),
                    );
                }
            }
            tab_row = tab_row.child(item);
        }

        if let Some((_, _, label)) = &self.onboarding {
            let is_active = self.active == Some(ActiveTab::Onboarding);
            let owner_click = owner.clone();
            let owner_close = owner.clone();
            tab_row = tab_row.child(
                h_flex()
                    .id("ws-tab-onboarding")
                    .h(px(29.))
                    .max_w(px(208.))
                    .px_2()
                    .gap(px(6.))
                    .flex_shrink_0()
                    .items_center()
                    .rounded_t(px(7.))
                    .border_t_1()
                    .border_l_1()
                    .border_r_1()
                    .text_size(px(12.))
                    .cursor_pointer()
                    .when(is_active, |e| {
                        e.bg(cx.theme().background)
                            .border_color(cx.theme().border)
                            .text_color(cx.theme().foreground)
                            .font_weight(FontWeight::MEDIUM)
                    })
                    .when(!is_active, |e| {
                        e.border_color(transparent_black())
                            .text_color(cx.theme().muted_foreground)
                            .hover(|s| s.bg(cx.theme().list_hover))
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
                    .child(shell::icon("folder-plus").size(px(13.)))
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
        let add_btn = div()
            .flex_shrink_0()
            .pb(px(1.))
            .on_mouse_down(MouseButton::Left, |_, window, cx| {
                window.prevent_default();
                cx.stop_propagation();
            })
            .child(
                Button::new("add-workspace-tab")
                    .xsmall()
                    .ghost()
                    .icon(shell::icon("plus").size(px(14.)))
                    .tooltip("新建或切换工作区   ⌘T / ⌘O")
                    .on_click(move |_, w, cx| {
                        cx.stop_propagation();
                        let _ = owner_add.update(cx, |this, cx| this.open_launcher(w, cx));
                    }),
            );

        let owner_cancel = owner.clone();
        let owner_mcp = owner.clone();
        let owner_dock = owner.clone();
        let owner_search = owner.clone();

        TitleBar::new().h(px(38.)).bg(cx.theme().sidebar).child(
            h_flex()
                .flex_1()
                .min_w_0()
                .h_full()
                .pr_2()
                .gap_1()
                .items_center()
                .child(tab_row)
                .child(add_btn)
                .child(div().flex_1().min_w(px(24.)).h_full())
                .when(can_cancel, |bar| {
                    bar.child(
                        Button::new("header-cancel")
                            .xsmall()
                            .ghost()
                            .label(if is_scanning { "取消扫描" } else { "取消预览" })
                            .on_click(move |_, window, cx| {
                                let _ = owner_cancel.update(cx, |this, cx| {
                                    if let Some(entity) = this.active_entity().cloned() {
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
                                    if let Some(entity) = this.active_entity().cloned() {
                                        entity.update(cx, |v, cx| v.open_mcp_view(window, cx));
                                    }
                                });
                            }),
                    )
                })
                .child(
                    shell::tool("header-launcher", "search", "切换或打开工作区   ⌘T")
                        .xsmall()
                        .on_click(move |_, window, cx| {
                            let _ = owner_search.update(cx, |this, cx| {
                                this.open_launcher(window, cx);
                            });
                        }),
                )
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
                        .on_click(move |_, window, cx| {
                            let _ = owner_dock.update(cx, |this, cx| {
                                if let Some(entity) = this.active_entity().cloned() {
                                    entity.update(cx, |v, cx| v.toggle_panel(window, cx));
                                }
                            });
                        }),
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
                            .child(
                                shell::toolbar(cx)
                                    .child(Spinner::new().xsmall())
                                    .child(shell::title(format!(
                                        "正在恢复「{}」…",
                                        short_name(&tab.entry.root.path)
                                    ))),
                            )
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
                                                        .child(shell::field(0, "原登记路径", path, cx)),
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
                                                                    let _ = owner_retry.update(cx, |this, cx| {
                                                                        this.ensure_tab_loaded(key, w, cx);
                                                                    });
                                                                }),
                                                        )
                                                        .child(
                                                            Button::new("close-unavailable-ws")
                                                                .small()
                                                                .outline()
                                                                .label("关闭此标签")
                                                                .on_click(move |_, w, cx| {
                                                                    let _ = owner_close.update(cx, |this, cx| {
                                                                        this.request_close_tab(key, w, cx);
                                                                    });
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
            empty = empty.child(
                div()
                    .mt_1()
                    .text_xs()
                    .text_color(cx.theme().danger)
                    .child(err.clone()),
            );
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
        v_flex()
            .size_full()
            .key_context("GitSpace")
            .track_focus(&self.focus)
            .bg(cx.theme().sidebar)
            .text_color(cx.theme().foreground)
            .font_family(cx.theme().font_family.clone())
            .text_size(cx.theme().font_size)
            .font_weight(WorkspacePreview::current_ui_font_weight())
            .on_action(cx.listener(|this, _: &ChooseRoot, w, cx| this.choose_root(w, cx)))
            .on_action(cx.listener(|this, _: &NewWorkspaceTab, w, cx| this.open_launcher(w, cx)))
            .on_action(cx.listener(|this, _: &CloseWorkspaceTab, w, cx| match this.active {
                Some(ActiveTab::Workspace(key)) => this.request_close_tab(key, w, cx),
                Some(ActiveTab::Onboarding) => this.close_onboarding(w, cx),
                None => {}
            }))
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
                    entity.update(cx, |v, cx| v.navigate_view(5, w, cx));
                }
            }))
            .on_action(|_: &ChangeTheme, window, cx| WorkspacePreview::theme(window, cx))
            .child(self.header(window, cx))
            .child({
                let stage_id = match self.active {
                    Some(ActiveTab::Workspace(key)) => key.0.as_u128() as u64,
                    Some(ActiveTab::Onboarding) => u64::MAX - 1,
                    None => u64::MAX,
                };
                shell::enter_fade(
                    ("ws-stage", stage_id),
                    h_flex().flex_1().min_h_0().w_full().child(self.body(cx)),
                )
            })
    }
}
