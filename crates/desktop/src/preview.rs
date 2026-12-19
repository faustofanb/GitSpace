//! 原有工作区窗口。选择、预览、确认、恢复和切换共用一个带请求序号的后台入口。

mod documents;
mod git;
mod mcp;
mod ops;
mod policy;
mod work;
use gitspace_application::policy::{Audit, PolicyPlan, Source};
use gitspace_application::{
    RegistrationPlan, Session, confirm_registration, prepare_registration, preview_rule,
    preview_workspace, reconcile_candidates, restore, switch_workspace,
};
use gitspace_domain::{Preview, WorkspaceKey};
use gitspace_workspace::{LocalRegistry, LocalWorkspace};
use gpui_kit::{
    component::{
        ActiveTheme, Disableable, Sizable, Theme, ThemeMode, TitleBar, WindowExt,
        button::{Button, ButtonVariants},
        dialog::DialogFooter,
        h_flex,
        menu::{DropdownMenu, PopupMenuItem},
        v_flex,
    },
    prelude::FluentBuilder,
    *,
};
use std::{
    cell::RefCell,
    collections::BTreeSet,
    io,
    path::{Path, PathBuf},
    rc::Rc,
};

use crate::{repositories::Selection, shell};

gpui_kit::actions!(
    gitspace,
    [
        /// 选择客户目录并只读预览。
        ChooseRoot,
        /// 根据当前上下文重新读取。
        RefreshWorkspace,
        /// 收起或停靠详情栏。
        ToggleDetails,
        /// 定位本次扫描的搜索框。
        FindRepository,
        /// 切换明暗主题。
        ChangeTheme
    ]
);

/// 命令和按钮使用同一状态入口。确认写入不注册默认回车快捷键。
pub(super) fn register_actions(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new("cmd-o", ChooseRoot, Some("GitSpace")),
        KeyBinding::new("cmd-r", RefreshWorkspace, Some("GitSpace")),
        KeyBinding::new("cmd-shift-d", ToggleDetails, Some("GitSpace")),
        KeyBinding::new("cmd-f", FindRepository, Some("GitSpace")),
        KeyBinding::new("cmd-shift-l", ChangeTheme, Some("GitSpace")),
    ]);
}

/// 后台任务只能返回对应的会话、预览或待确认计划。
enum Outcome {
    Mcp(Box<mcp::Reply>),
    Ops(Box<ops::Reply>),
    Git(Box<git::Response>),
    Work(Box<work::Response>),
    Documents(Box<documents::Response>),
    Active(Session),
    Policy(Box<PolicyPlan>),
    Applied(Box<Audit>),
    Preview(Preview, BTreeSet<PathBuf>),
    Review(Box<RegistrationPlan>),
    Rule(usize, PathBuf, String),
}

/// 显式保存可取消扫描的句柄。已批准的持久化不允许通过切换 UI 静默取消。
struct Pending {
    message: &'static str,
    scan: Option<LocalWorkspace>,
}

/// 同一窗口仅保留一个工作区的业务状态。
pub(super) struct WorkspacePreview {
    registry: Result<LocalRegistry, String>,
    session: Session,
    board: Option<work::Board>,
    ops: Option<ops::Ops>,
    mcp: Option<mcp::Panel>,
    servers: Vec<gitspace_workspace::mcp::Server>,
    console: ops::services::Console,
    verification: Option<LocalWorkspace>,
    desk: Option<documents::Desk>,
    git: Option<git::GitPage>,
    policy: Option<policy::PolicyPage>,
    receipt: Option<String>,
    pub(super) selection: Option<Selection>,
    pub(super) focus: FocusHandle,
    pub(super) pinned: Option<bool>,
    busy: Option<Pending>,
    error: Option<String>,
    ticket: u64,
    loaded: bool,
}

impl WorkspacePreview {
    /// 启动时恢复当前登记和已绑定的本区资料，不自动触碰 Git。
    pub(super) fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let focus = cx.focus_handle();
        window.focus(&focus, cx);
        let mut view = Self {
            registry: LocalRegistry::for_user().map_err(|e| e.to_string()),
            session: Session::default(),
            board: None,
            ops: None,
            mcp: None,
            servers: vec![],
            console: Default::default(),
            verification: None,
            desk: None,
            git: None,
            policy: None,
            receipt: None,
            selection: None,
            focus,
            pinned: None,
            busy: None,
            error: None,
            ticket: 0,
            loaded: false,
        };
        let owner = cx.weak_entity();
        window.on_window_should_close(cx, move |window, cx| {
            owner
                .update(cx, |view, cx| {
                    if view.busy()
                        && (view.board.as_ref().is_some_and(|b| b.review.is_some())
                            || view.ops.is_some()
                            || view.git.is_some()
                            || view.mcp.is_some())
                    {
                        view.error = Some("正在复核操作结果，请稍候再关闭".into());
                        cx.notify();
                        return false;
                    }
                    if view.editing_work() && view.board.as_ref().is_some_and(|b| b.has_form()) {
                        if !view.busy() && !window.has_active_dialog(cx) {
                            view.save_work_draft(true, window, cx);
                        }
                        return false;
                    }
                    if view.desk.is_some() && view.editing() {
                        if !view.busy() && !window.has_active_dialog(cx) {
                            view.keep_drafts(true, window, cx);
                        }
                        return false;
                    }
                    true
                })
                .unwrap_or(true)
        });
        view.reload(window, cx);
        view
    }

    /// 串行启动本窗口命令。取消或关闭后，旧结果只会被丢弃。
    fn run(
        &mut self,
        message: &'static str,
        scan: Option<LocalWorkspace>,
        window: &mut Window,
        cx: &mut Context<Self>,
        work: impl FnOnce(LocalRegistry) -> io::Result<Outcome> + Send + 'static,
    ) {
        if self.busy.is_some() {
            return;
        }
        let db = match &self.registry {
            Ok(db) => db.clone(),
            Err(message) => {
                self.error = Some(message.clone());
                cx.notify();
                return;
            }
        };
        self.ticket += 1;
        let request = self.ticket;
        self.busy = Some(Pending { message, scan });
        self.error = None;
        self.receipt = None;
        cx.notify();
        let task = cx.background_spawn(async move { work(db) });
        cx.spawn_in(window, async move |view, cx| {
            let result = task.await;
            // 首次渲染前实体可能尚未记录所属窗口，直接更新发起任务的原窗口。
            let _ = cx.update(|window, cx| {
                view.update(cx, |view, cx| {
                    if request != view.ticket {
                        return;
                    }
                    view.busy = None;
                    view.verification = None;
                    if let Some(p) = &mut view.ops {
                        p.running = None;
                    }
                    match result {
                        Ok(Outcome::Mcp(reply)) => view.show_mcp(*reply, window, cx),
                        Ok(Outcome::Ops(response)) => view.show_ops(*response, window, cx),
                        Ok(Outcome::Git(response)) => view.show_git(*response, window, cx),
                        Ok(Outcome::Work(response)) => view.show_work(*response, window, cx),
                        Ok(Outcome::Documents(response)) => {
                            view.show_documents(*response, window, cx)
                        }
                        Ok(Outcome::Active(session)) => {
                            view.mcp = None;
                            view.git = None;
                            view.ops = None;
                            view.desk = None;
                            view.board = None;
                            view.loaded = true;
                            view.session = session;
                            view.selection = None;
                            view.policy = None;
                            view.pinned = None;
                            window.focus(&view.focus, cx);
                            view.read_work(false, window, cx);
                        }
                        Ok(Outcome::Preview(snapshot, previous)) => {
                            view.mcp = None;
                            view.git = None;
                            view.ops = None;
                            view.desk = None;
                            view.policy = None;
                            view.selection = Some(Selection::new(snapshot, previous, window, cx));
                            view.pinned = None;
                            window.focus(&view.focus, cx);
                        }
                        Ok(Outcome::Policy(plan)) => {
                            view.show_policy(*plan, window, cx);
                        }
                        Ok(Outcome::Applied(audit)) => {
                            view.policy = None;
                            view.pinned = None;
                            view.receipt = Some(format!(
                                "策略已启用 · 影响 {} 仓 · 审计 {} · 未执行 Git 或安装",
                                audit.affected, audit.operation
                            ));
                            window.focus(&view.focus, cx);
                        }
                        Ok(Outcome::Review(plan)) => view.review(*plan, window, cx),
                        Ok(Outcome::Rule(row, path, text)) => {
                            if view
                                .selection
                                .as_ref()
                                .is_some_and(|s| s.current == Some(row))
                            {
                                let text = SharedString::from(text);
                                window.open_dialog(cx, move |dialog, _, cx| {
                                    dialog
                                        .w(px(690.))
                                        .title("规则原文 · 只读")
                                        .child(shell::field(
                                            0,
                                            "来源",
                                            path.display().to_string(),
                                            cx,
                                        ))
                                        .child(
                                            div()
                                                .id("rule-text")
                                                .max_h(px(290.))
                                                .overflow_y_scroll()
                                                .text_sm()
                                                .child(text.clone()),
                                        )
                                });
                            }
                        }
                        Err(e) => view.error = Some(format!("{message}失败 · {e}")),
                    }
                    cx.notify();
                })
            });
        })
        .detach();
    }

    /// 仅加载新版注册表，失败保留明确的重试入口。
    fn reload(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.editing() {
            return;
        }
        if self.registry.is_err() {
            self.registry = LocalRegistry::for_user().map_err(|e| e.to_string());
        }
        self.run("读取登记", None, window, cx, |db| {
            restore(&db).map(Outcome::Active)
        });
    }

    /// 只允许本窗口当前目录列表中的身份参与切换。
    fn switch(&mut self, key: WorkspaceKey, window: &mut Window, cx: &mut Context<Self>) {
        if self.editing() {
            return;
        }
        let catalog = self.session.catalog.clone();
        self.run("切换工作区", None, window, cx, move |db| {
            switch_workspace(&db, &catalog, key).map(Outcome::Active)
        });
    }

    /// 目录选择器取消时不改先前的预览或勾选。
    fn choose(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.loaded || self.busy.is_some() || self.editing() || window.has_active_dialog(cx) {
            return;
        }
        self.ticket += 1;
        let request = self.ticket;
        self.busy = Some(Pending {
            message: "选择客户目录",
            scan: None,
        });
        let picker = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("扫描此目录".into()),
        });
        cx.notify();
        cx.spawn_in(window, async move |view, cx| {
            let result = picker.await;
            let _ = cx.update(|window, cx| {
                view.update(cx, |view, cx| {
                    if view.ticket != request {
                        return;
                    }
                    view.busy = None;
                    match result {
                        Ok(Ok(paths)) => {
                            if let Some(root) = paths.and_then(|p| p.into_iter().next()) {
                                view.scan(root, window, cx);
                            }
                        }
                        Ok(Err(e)) => view.error = Some(format!("无法选择目录 · {e}")),
                        Err(_) => view.error = Some("目录选择器已关闭".into()),
                    }
                    cx.notify();
                })
            });
        })
        .detach();
    }

    /// 首次扫描全不勾选，原区仅恢复与磁盘身份完全符合的仓。
    fn scan(&mut self, root: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        let Ok(db) = &self.registry else { return };
        let catalog = self.session.catalog.clone();
        let reader = LocalWorkspace::new(db.clone(), catalog.clone());
        self.run("扫描目录", Some(reader.clone()), window, cx, move |db| {
            let mut snapshot = preview_workspace(&reader, &root)
                .map_err(|e| io::Error::new(e.kind(), format!("{} · {e}", root.display())))?;
            let previous = reconcile_candidates(&db, &catalog, &mut snapshot)?;
            Ok(Outcome::Preview(snapshot, previous))
        });
    }

    /// 同一命令既用于首页核对登记，也用于重新取得失败后的新快照。
    pub(super) fn refresh(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.busy() && !window.has_active_dialog(cx) && self.change_panel().is_some() {
            return self.reload_changes(window, cx);
        }
        if self.busy.is_some() || self.editing_work() || window.has_active_dialog(cx) {
            return;
        }
        if self.mcp.is_some() {
            self.open_mcp(window, cx)
        } else if self.ops.is_some() {
            self.open_ops(window, cx)
        } else if let Some(page) = &self.git {
            self.open_git(page.query.clone(), window, cx);
        } else if self.desk.is_some() {
            self.refresh_documents(true, false, window, cx);
        } else if let Some(page) = &self.policy {
            self.load_policy(page.plan.source(), window, cx);
        } else if let Some(selection) = &self.selection {
            self.scan(selection.snapshot.root.path.clone(), window, cx);
        } else if self.board.is_some() {
            self.read_work(false, window, cx);
        } else if let Some(profile) = &self.session.profile {
            self.scan(profile.workspace.root.path.clone(), window, cx);
        } else {
            self.reload(window, cx);
        }
    }

    /// 白名单原文按用户操作读取，切换行后不展示旧内容。
    pub(super) fn show_rule(
        &mut self,
        row: usize,
        rule: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(selection) = &self.selection else {
            return;
        };
        let snapshot = selection.snapshot.clone();
        let catalog = self.session.catalog.clone();
        self.run("读取规则", None, window, cx, move |db| {
            let reader = LocalWorkspace::new(db, catalog);
            let (path, text) = preview_rule(&reader, &snapshot, row, rule)?;
            Ok(Outcome::Rule(row, path, text))
        });
    }

    /// 只读生成待确认清单；跨区冲突在用户确认前显示。
    pub(super) fn prepare(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(selection) = &self.selection else {
            return;
        };
        let snapshot = selection.snapshot.clone();
        let selected = selection.checked.clone();
        let catalog = self.session.catalog.clone();
        self.run("核对登记范围", None, window, cx, move |db| {
            prepare_registration(&db, &catalog, &snapshot, &selected)
                .map(|p| Outcome::Review(Box::new(p)))
        });
    }

    /// 原生组件弹窗只接受明确点击；关闭、取消和重复事件都不会发布。
    fn review(&self, plan: RegistrationPlan, window: &mut Window, cx: &mut Context<Self>) {
        let Some(selection) = &self.selection else {
            return;
        };
        let target = plan.proposed();
        let root = target.workspace.root.path.display().to_string();
        let paths = target.paths();
        let mut lines: Vec<_> = paths
            .iter()
            .map(|p| format!("登记   {}", p.display()))
            .collect();
        lines.extend(
            selection
                .previous
                .difference(&paths)
                .map(|p| format!("移出登记   {}", p.display())),
        );
        let count = paths.len();
        let directory = self
            .registry
            .as_ref()
            .map(|db| db.directory().display().to_string())
            .unwrap_or_default();
        let pending = Rc::new(RefCell::new(Some(plan)));
        let view = cx.weak_entity();
        let request = self.ticket;
        window.open_alert_dialog(cx, move |dialog, _, cx| {
            let view = view.clone();
            let pending = pending.clone();
            let back = Button::new("edit-selection")
                .small()
                .label("返回核对")
                .on_click(|_, window, cx| window.close_dialog(cx));
            // Kit 的默认 Confirm 动作也可由回车触发。只有专门的按钮持有一次性计划。
            let save = Button::new("confirm-registration")
                .small()
                .primary()
                .label(format!("确认登记 {count} 仓"))
                .on_click(move |_, window, cx| {
                    let Some(plan) = pending.borrow_mut().take() else {
                        return;
                    };
                    window.close_dialog(cx);
                    let _ = view.update(cx, |this, cx| {
                        if this.ticket == request {
                            this.confirm(plan, window, cx);
                        }
                    });
                });
            let path_list = v_flex()
                .id("confirmed-paths")
                .max_h(px(215.))
                .overflow_y_scroll()
                .gap_1()
                .text_sm()
                .children(lines.iter().cloned().map(|s| div().child(s)));
            let note =
                format!("仅更新 {directory} 的登记与当前选择。不会修改 Git、运行脚本或删除仓库。");
            dialog
                .width(px(520.))
                .title("确认保存工作区")
                .description(root.clone())
                .child(path_list)
                .child(
                    div()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child(note),
                )
                .footer(DialogFooter::new().child(back).child(save))
        });
    }

    /// 唯一登记写入口，复用原始扫描用例复核用户批准的内容。
    fn confirm(&mut self, plan: RegistrationPlan, window: &mut Window, cx: &mut Context<Self>) {
        let Ok(db) = &self.registry else { return };
        let reader = LocalWorkspace::new(db.clone(), self.session.catalog.clone());
        self.run("复核并保存登记", None, window, cx, move |db| {
            confirm_registration(&db, &reader, plan).map(Outcome::Active)
        });
    }

    /// 取消扫描会使旧请求失效，退出预览会释放该区的搜索、详情和选项。
    fn cancel(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy.is_none()
            && let Some(board) = &mut self.board
            && (board.changes.take().is_some() || board.review.take().is_some())
        {
            self.error = None;
            window.focus(&self.focus, cx);
            cx.notify();
            return;
        }
        if self.editing() {
            return;
        }
        let return_home = self.mcp.is_some()
            || self.ops.is_some()
            || self.git.is_some()
            || self.desk.is_some()
            || (self.selection.is_some() && self.board.is_none());
        if let Some(pending) = &self.busy {
            let Some(reader) = &pending.scan else { return };
            reader.cancel();
            self.busy = None;
        } else {
            self.selection = None;
            self.mcp = None;
            self.desk = None;
            self.git = None;
            self.ops = None;
            self.policy = None;
            self.pinned = None;
        }
        self.ticket += 1;
        self.error = None;
        window.focus(&self.focus, cx);
        if return_home {
            self.read_work(false, window, cx);
        }
        cx.notify();
    }

    /// 窄屏优先收起详情。用户明确停靠时保留列表实体。
    pub(super) fn docked(&self, window: &Window) -> bool {
        self.pinned
            .unwrap_or_else(|| window.viewport_size().width >= px(1100.))
    }

    /// 按钮和键盘统一切换详情，不改变筛选与滚动位置。
    fn toggle_panel(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.pinned = Some(!self.docked(window));
        cx.notify();
    }

    /// 所有控件读取 Kit 主题，切换不重建工作区。
    fn theme(window: &mut Window, cx: &mut App) {
        let next = if cx.theme().is_dark() {
            ThemeMode::Light
        } else {
            ThemeMode::Dark
        };
        Theme::change(next, Some(window), cx);
    }

    /// 仅暴露活动请求的锁定状态，避免 UI 对正在准备的计划继续勾选。
    pub(super) fn busy(&self) -> bool {
        self.busy.is_some()
    }

    /// 顶栏客户选择器只列工作区身份。重名时全路径可辨。
    fn switcher(&self, cx: &Context<Self>) -> AnyElement {
        let Some(profile) = &self.session.profile else {
            return div()
                .font_weight(FontWeight::SEMIBOLD)
                .child("GitSpace")
                .into_any_element();
        };
        let catalog = self.session.catalog.clone();
        let active = profile.workspace.key;
        let switch = cx.weak_entity();
        let choose = cx.listener(|view, _, window, cx| view.choose(window, cx));
        let choose = Rc::new(choose);
        Button::new("workspace")
            .small()
            .ghost()
            .disabled(self.busy() || self.editing())
            .icon(shell::icon("layers"))
            .label(short_name(&profile.workspace.root.path))
            .tooltip(profile.workspace.root.path.display().to_string())
            .child(shell::icon("chevron-down"))
            .dropdown_menu(move |mut menu, _, _| {
                for item in &catalog.workspaces {
                    let key = item.key;
                    let view = switch.clone();
                    menu = menu.item(
                        PopupMenuItem::new(item.root.path.display().to_string())
                            .checked(key == active)
                            .disabled(key == active)
                            .on_click(move |_, window, cx| {
                                let _ = view.update(cx, |view, cx| view.switch(key, window, cx));
                            }),
                    );
                }
                let choose = choose.clone();
                let reload = switch.clone();
                menu.max_w(px(620.))
                    .scrollable(true)
                    .separator()
                    .item(
                        PopupMenuItem::new("重新加载登记")
                            .icon(shell::icon("refresh-cw"))
                            .on_click(move |_, window, cx| {
                                let _ = reload.update(cx, |view, cx| view.reload(window, cx));
                            }),
                    )
                    .item(
                        PopupMenuItem::new("添加工作区…")
                            .icon(shell::icon("folder-plus"))
                            .on_click(move |event, window, cx| choose(event, window, cx)),
                    )
            })
            .into_any_element()
    }

    /// 共享标题栏同时保留当前客户、预览根和取消入口。
    fn header(&self, window: &Window, cx: &Context<Self>) -> TitleBar {
        let dark = cx.theme().is_dark();
        let scanning = self.busy.as_ref().is_some_and(|job| job.scan.is_some());
        let has_details = self.selection.is_some() || self.session.profile.is_some();
        TitleBar::new().bg(cx.theme().sidebar).child(
            h_flex()
                .flex_1()
                .min_w_0()
                .pr_2()
                .gap_2()
                .child(self.switcher(cx))
                .child(div().text_color(cx.theme().muted_foreground).child("/"))
                .child(shell::text(
                    "context",
                    self.selection
                        .as_ref()
                        .map(|s| format!("仓库登记   ·   {}", s.snapshot.root.path.display()))
                        .or_else(|| self.mcp.as_ref().map(|_| "MCP".into()))
                        .or_else(|| self.ops.as_ref().map(|_| "运维".into()))
                        .or_else(|| self.git.as_ref().map(|page| page.title()))
                        .or_else(|| self.desk.as_ref().map(|_| "文档".into()))
                        .or_else(|| self.policy.as_ref().map(|_| "需求   /   策略预览".into()))
                        .unwrap_or_else(|| "需求".into()),
                ))
                .when(
                    scanning
                        || ((self.selection.is_some() || self.policy.is_some()) && !self.busy()),
                    |bar| {
                        bar.child(
                            Button::new("back")
                                .small()
                                .ghost()
                                .label(if scanning {
                                    "取消扫描"
                                } else {
                                    "取消预览"
                                })
                                .on_click(
                                    cx.listener(|view, _, window, cx| view.cancel(window, cx)),
                                ),
                        )
                    },
                )
                .when(has_details, |bar| {
                    bar.child(
                        shell::tool(
                            "dock",
                            "panel-right",
                            if self.docked(window) {
                                "收起详情   ⌘⇧D"
                            } else {
                                "停靠详情   ⌘⇧D"
                            },
                        )
                        .on_click(cx.listener(|view, _, window, cx| view.toggle_panel(window, cx))),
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
                    .on_click(|_, window, cx| Self::theme(window, cx)),
                ),
        )
    }

    /// 未登记时引导选区，已登记时只显示本区真实需求及草稿。
    fn home(&self, window: &Window, cx: &Context<Self>) -> AnyElement {
        let Some(profile) = &self.session.profile else {
            let mut empty = if !self.loaded {
                shell::empty("layers", "工作区登记", "启动时仅读取本机新版索引。", cx)
            } else {
                shell::empty(
                    "folder-open",
                    "选择客户目录",
                    "只读扫描根目录和直属子目录，勾选后再确认登记。",
                    cx,
                )
            };
            if !self.busy() {
                empty = empty.child(
                    div().mt_2().child(
                        Button::new("start")
                            .small()
                            .primary()
                            .label(if self.loaded {
                                "选择目录…"
                            } else {
                                "重新读取"
                            })
                            .on_click(cx.listener(|view, _, window, cx| {
                                if view.loaded {
                                    view.choose(window, cx);
                                } else {
                                    view.reload(window, cx);
                                }
                            })),
                    ),
                );
            }
            return shell::panel(cx)
                .flex_1()
                .child(shell::toolbar(cx).child(shell::title("需求工作流")))
                .child(empty)
                .into_any_element();
        };
        if let Some(board) = &self.board {
            return self.work_body(board, window, cx);
        }
        let root = &profile.workspace.root.path;
        let count = profile.repositories.len();
        let mut body = h_flex()
            .flex_1()
            .min_w_0()
            .h_full()
            .gap_2()
            .child(
                shell::panel(cx)
                    .w(px(232.))
                    .flex_shrink_0()
                    .child(
                        shell::toolbar(cx).child(shell::title("需求")).child(
                            Button::new("first-work")
                                .small()
                                .primary()
                                .label("新建")
                                .disabled(self.busy())
                                .on_click(cx.listener(|view, _, window, cx| {
                                    view.read_work(true, window, cx)
                                })),
                        ),
                    )
                    .child(div().p_3().text_color(cx.theme().muted_foreground).child(
                        if self.busy() {
                            "正在核对本区需求…"
                        } else if self.error.is_some() {
                            "请核对底部提示"
                        } else {
                            "尚未启用本区文档"
                        },
                    )),
            )
            .child(
                shell::panel(cx)
                    .flex_1()
                    .child(
                        shell::toolbar(cx)
                            .child(shell::title(short_name(root)))
                            .child(
                                Button::new("policy")
                                    .small()
                                    .ghost()
                                    .disabled(self.busy())
                                    .label("配置预览")
                                    .tooltip("查看登记仓的挂载、同步、安装器与权限")
                                    .on_click(cx.listener(|view, _, window, cx| {
                                        view.load_policy(Source::Active, window, cx)
                                    })),
                            )
                            .child(
                                Button::new("rescan")
                                    .small()
                                    .outline()
                                    .disabled(self.busy())
                                    .icon(shell::icon("refresh-cw"))
                                    .label("核对登记")
                                    .tooltip("重新扫描本区，核对仓、规则与占用   ⌘R")
                                    .on_click(
                                        cx.listener(|view, _, window, cx| view.refresh(window, cx)),
                                    ),
                            ),
                    )
                    .child(shell::empty(
                        "inbox",
                        "需求工作流",
                        "从左侧新建立项。首次使用前将核对本区文档根。",
                        cx,
                    )),
            );
        if self.docked(window) {
            let mut info = v_flex()
                .id("registered")
                .flex_1()
                .min_h_0()
                .overflow_y_scroll()
                .child(shell::field(0, "客户目录", root.display().to_string(), cx));
            if let Ok(db) = &self.registry {
                info = info.child(shell::field(
                    1,
                    "可选发现配置",
                    db.settings_path(profile.workspace.key)
                        .display()
                        .to_string(),
                    cx,
                ));
            }
            let paths: Vec<_> = profile
                .repositories
                .iter()
                .map(|item| item.relative_path.clone())
                .collect();
            let list = uniform_list("saved-checkouts", paths.len(), move |range, _, _| {
                range
                    .map(|i| {
                        let label = if paths[i] == Path::new(".") {
                            "根仓  ·  .".into()
                        } else {
                            paths[i].display().to_string()
                        };
                        h_flex()
                            .px_3()
                            .gap_2()
                            .h(px(32.))
                            .child(shell::icon("git-branch"))
                            .child(shell::text(("repo", i), label))
                    })
                    .collect()
            })
            .flex_1()
            .min_h_0();
            body = body.child(
                shell::panel(cx)
                    .w(px(294.))
                    .flex_shrink_0()
                    .child(
                        shell::toolbar(cx).child(shell::title(format!("已登记仓库   ·   {count}"))),
                    )
                    .child(list)
                    .child(info.flex_none().max_h(px(150.))),
            );
        }
        body.into_any_element()
    }

    /// 读取中、出错和零结果都保持各自独立的状态。
    fn status(&self) -> String {
        if let Some(job) = &self.busy {
            return format!("{}…", job.message);
        }
        if let Some(error) = &self.error {
            return error.clone();
        }
        if let Some(receipt) = &self.receipt {
            return receipt.clone();
        }
        if self.mcp.is_some() {
            return "仅本区 · 本机 stdio · 配置含短期凭据，请勿转发或提交".into();
        }
        if let Some(page) = &self.git {
            return page.status();
        }
        if let Some(ops) = &self.ops {
            return ops.status();
        }
        if let Some(desk) = &self.desk {
            return desk.status();
        }
        if let Some(page) = &self.policy {
            return page.status();
        }
        if let Some(selection) = &self.selection {
            return selection.status();
        }
        if let Some(board) = &self.board {
            return board.status();
        }
        self.session
            .profile
            .as_ref()
            .map(|p| {
                format!(
                    "{}   ·   已登记 {} 仓   ·   Git 实况待核对",
                    p.workspace.root.path.display(),
                    p.repositories.len()
                )
            })
            .unwrap_or_else(|| "工作区未选择   ·   ⌘O 选择目录".into())
    }
}

/// 超长客户名在顶栏截短，菜单和详情保留完整路径。
fn short_name(path: &Path) -> String {
    let name = path
        .file_name()
        .unwrap_or(path.as_os_str())
        .to_string_lossy();
    if name.chars().count() > 24 {
        format!("{}…", name.chars().take(23).collect::<String>())
    } else {
        name.into_owned()
    }
}

impl Render for WorkspacePreview {
    /// 原生壳层统一分配导航、工作区、详情和底部状态。
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let owner = cx.weak_entity();
        let body = if let Some(panel) = &self.mcp {
            self.mcp_body(panel, window, cx)
        } else if let Some(ops) = &self.ops {
            self.ops_body(ops, window, cx)
        } else if let Some(page) = &self.git {
            self.git_body(page, window, cx)
        } else if let Some(desk) = &self.desk {
            self.document_body(desk, window, cx)
        } else if let Some(page) = &self.policy {
            self.policy_body(page, window, cx)
        } else if self.selection.is_some() {
            self.repositories(window, cx)
        } else {
            self.home(window, cx)
        };
        v_flex()
            .size_full()
            .key_context("GitSpace")
            .track_focus(&self.focus)
            .on_action(cx.listener(|view, _: &ChooseRoot, window, cx| view.choose(window, cx)))
            .on_action(
                cx.listener(|view, _: &RefreshWorkspace, window, cx| view.refresh(window, cx)),
            )
            .on_action(
                cx.listener(|view, _: &ToggleDetails, window, cx| view.toggle_panel(window, cx)),
            )
            .on_action(cx.listener(|view, _: &FindRepository, window, cx| {
                if let Some(page) = &view.git {
                    page.focus_search(window, cx);
                } else if let Some(desk) = &view.desk {
                    desk.focus_search(window, cx);
                } else if let Some(board) = &view.board
                    && view.selection.is_none()
                    && view.policy.is_none()
                {
                    board.focus_search(window, cx);
                } else {
                    view.focus_search(window, cx);
                }
            }))
            .on_action(|_: &ChangeTheme, window, cx| Self::theme(window, cx))
            .on_key_down(cx.listener(|view, event: &KeyDownEvent, window, cx| {
                if event.keystroke.key == "escape" && !window.has_active_dialog(cx) {
                    view.cancel(window, cx);
                } else if view.focus.is_focused(window) && view.git.is_some() {
                    view.navigate_git(&event.keystroke.key, window, cx);
                } else if view.focus.is_focused(window) && view.desk.is_some() {
                    view.navigate_documents(&event.keystroke.key, window, cx);
                } else if view.focus.is_focused(window) && view.policy.is_some() {
                    view.navigate_policy(&event.keystroke.key, window, cx);
                } else if view.focus.is_focused(window)
                    && view.board.is_some()
                    && view.selection.is_none()
                {
                    view.navigate_work(&event.keystroke.key, window, cx);
                } else if view.focus.is_focused(window) {
                    view.navigate(&event.keystroke.key, window, cx);
                }
            }))
            .bg(cx.theme().sidebar)
            .text_color(cx.theme().foreground)
            .text_size(px(13.))
            .child(self.header(window, cx))
            .child(
                h_flex()
                    .flex_1()
                    .min_h_0()
                    .items_start()
                    .pt_1()
                    .pr_2()
                    .child(shell::rail(
                        if self.mcp.is_some() {
                            4
                        } else if self.ops.is_some() {
                            2
                        } else if self.git.is_some() {
                            1
                        } else if self.desk.is_some() {
                            3
                        } else {
                            0
                        },
                        self.may_switch_view(),
                        move |index, window, cx| {
                            let _ =
                                owner.update(cx, |view, cx| view.navigate_view(index, window, cx));
                        },
                        cx,
                    ))
                    .child(body),
            )
            .child(shell::feedback(self.status(), self.error.is_some(), cx))
    }
}
