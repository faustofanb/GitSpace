//! 本区文档会话。监听、检索和编辑器与视图同寿命，所有磁盘操作都在后台。

mod code;
mod drafts;
mod markup;
pub(in crate::preview) mod view;
pub(in crate::preview) use view::render_markdown_preview;

use super::*;
use gitspace_application::{
    documents::{Conflict, DocumentStore, Page, SaveError, create_document, save_raw},
    editor::{self as editing, Drafts},
};
use gitspace_domain::documents::{Changes, Draft, Kind};
use gitspace_workspace::{DocumentWatch, LocalVault, Shelf, VaultPlan, VaultStatus};
use gpui_kit::component::{
    input::{Editor as CodeEditor, EditorState, InputEvent, InputState, TextareaState},
    resizable::{ResizableState, h_resizable, resizable_panel},
};
use std::{
    sync::Arc,
    time::{Duration, Instant},
};

/// 只有已确认的新文档根能启动监听。监听不可用时保留定时校对和明确的提示。
pub(super) struct Opened {
    drafts: Box<Drafts>,
    vault: LocalVault,
    shelf: Arc<Shelf>,
    watcher: Option<Arc<DocumentWatch>>,
    warning: Option<String>,
}

/// 后台只返回磁盘事实。保存成功后刷新失败也要区分，避免用户重复建立文档。
pub(super) enum Response {
    Code(Box<code::Reply>),
    Draft(Box<drafts::Reply>),
    Archive(Box<editing::Archive>),
    Ask(VaultPlan, PathBuf),
    Open(Opened),
    Updated(io::Result<Arc<Shelf>>, Option<String>),
    Conflict(Conflict),
    Original(String, Arc<str>),
}

impl Response {
    /// 复用登记窗口的请求序号，在同一窗口串行发布结果。
    fn outcome(self) -> Outcome {
        Outcome::Documents(Box::new(self))
    }

    /// 先订阅再读取，覆盖首次枚举期间发生的外部修改。
    fn open(vault: LocalVault) -> io::Result<Outcome> {
        let (watcher, warning) = match vault.watch() {
            Ok(watch) => (Some(Arc::new(watch)), None),
            Err(e) => (None, Some(format!("监听不可用，定时校对 · {e}"))),
        };
        let shelf = Arc::new(vault.refresh(None, false)?);
        Ok(Self::Open(Opened {
            drafts: Box::new(vault.editor_drafts()?),
            vault,
            shelf,
            watcher,
            warning,
        })
        .outcome())
    }
}

/// 编辑时锁住打开版。表单和 YAML 共享一份原文，草稿不覆盖磁盘。
struct Editor {
    before: Option<Arc<Page>>,
    kind: Kind,
    id: Entity<InputState>,
    title: Entity<InputState>,
    body: Entity<TextareaState>,
    raw: Entity<EditorState>,
    yaml: bool,
    conflict: Option<Conflict>,
}

/// 每个文档视图独占搜索、后台任务与停靠选择。
pub(super) struct Desk {
    code: Option<code::Pane>,
    opened: Opened,
    search: Entity<InputState>,
    visible: Vec<String>,
    selected: Option<String>,
    scroll: UniformListScrollHandle,
    panes: Entity<ResizableState>,
    _sizing: Subscription,
    fallback: bool,
    frozen: Option<String>,
    editor: Option<Editor>,
    _events: Subscription,
    _timer: Task<()>,
    query: Option<Task<()>>,
}

impl Desk {
    /// 只返回本区本次快照内的唯一文档。
    fn page(&self) -> Option<&Arc<Page>> {
        self.opened.shelf.library.pages.get(self.selected.as_ref()?)
    }

    /// 由共享查找命令聚焦，编辑期间保留编辑器焦点。
    pub(super) fn focus_search(&self, window: &mut Window, cx: &mut App) {
        if let Some(p) = &self.code {
            p.focus(window, cx)
        } else if self.editor.is_none() {
            self.search.read(cx).focus_handle(cx).focus(window, cx);
        }
    }

    /// 失联与索引降级不会显示成成功。
    pub(super) fn status(&self) -> String {
        if let Some(code) = &self.code {
            return code.status();
        }
        if let Some(e) = &self.frozen {
            return format!("已冻结上次快照 · {e} · ⌘R 重新核对");
        }
        if let Some(editor) = &self.editor {
            return if editor.conflict.is_some() {
                "磁盘内容已改变 · 可核对三版并载入合并建议，原文尚未替换".into()
            } else {
                "本地草稿 · 正文需有一个一级标题 · 保存时重新核对磁盘版".into()
            };
        }
        let shelf = &self.opened.shelf;
        let mode = shelf
            .warning
            .as_deref()
            .or(self.opened.warning.as_deref())
            .unwrap_or(if self.fallback {
                "原文查询 · 可重建索引"
            } else {
                "本区文档"
            });
        format!(
            "{} / {} 篇   ·   {mode}   ·   {}",
            self.visible.len(),
            shelf.library.pages.len(),
            self.opened.vault.root().display()
        )
    }

    /// 搜索只改变可见集合，外部更新后优先保留同一 ID 的选择。
    fn display(&mut self, rows: Vec<String>, fallback: bool) {
        self.visible = rows;
        self.fallback = fallback;
        if !self
            .selected
            .as_ref()
            .is_some_and(|id| self.visible.contains(id))
        {
            self.selected = self.visible.first().cloned();
            self.scroll.scroll_to_item(0, ScrollStrategy::Nearest);
        }
    }

    /// 搜索与监听可交错，旧查询由任务句柄取消，结果再核对快照和输入。
    fn filter(&mut self, cx: &mut Context<WorkspacePreview>) {
        self.query = None;
        let query = self.search.read(cx).value();
        let shelf = self.opened.shelf.clone();
        if query.trim().is_empty() {
            self.display(shelf.library.pages.keys().cloned().collect(), false);
            cx.notify();
            return;
        }
        // 新快照已经排除删除或重号项，检索返回前也不能保留失效的列表行。
        self.visible
            .retain(|id| shelf.library.pages.contains_key(id));
        let vault = self.opened.vault.clone();
        self.query = Some(cx.spawn(async move |owner, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(180))
                .await;
            let needle = query.trim().to_owned();
            let snapshot = shelf.clone();
            let found = cx
                .background_spawn(async move { vault.search(&snapshot, &needle) })
                .await;
            let _ = owner.update(cx, |view, cx| {
                let Some(desk) = &mut view.desk else { return };
                if !Arc::ptr_eq(&desk.opened.shelf, &shelf) || desk.search.read(cx).value() != query
                {
                    return;
                }
                match found {
                    Ok((rows, fallback)) => desk.display(rows, fallback),
                    Err(e) => desk.frozen = Some(e.to_string()),
                }
                cx.notify();
            });
        }));
    }
}

impl WorkspacePreview {
    /// 拦截切区、刷新、关闭等可能丢失草稿的入口。
    pub(super) fn editing(&self) -> bool {
        self.desk
            .as_ref()
            .is_some_and(|d| d.editor.is_some() || d.code.is_some())
            || self.editing_work()
    }

    /// 登记、策略预览和保存各自独占窗口。
    pub(super) fn may_switch_view(&self) -> bool {
        self.session.profile.is_some()
            && self.selection.is_none()
            && self.policy.is_none()
            && !self.busy()
            && !self.editing()
    }

    /// 从其他视图跳转至「文档」页并定位到指定文档 ID。
    pub(super) fn open_document_by_id(
        &mut self,
        id: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(desk) = &mut self.desk {
            if desk.opened.shelf.library.pages.contains_key(&id) {
                desk.selected = Some(id.clone());
                desk.search
                    .update(cx, |input, cx| input.set_value("", window, cx));
                desk.display(
                    desk.opened.shelf.library.pages.keys().cloned().collect(),
                    false,
                );
                if let Some(pos) = desk.visible.iter().position(|x| x == &id) {
                    desk.scroll.scroll_to_item(pos, ScrollStrategy::Nearest);
                }
                self.set_active_view(PrimaryView::Documents, cx);
                self.focus_if_active(window, cx);
                cx.notify();
                return;
            }
        }
        self.pending_doc_id = Some(id);
        self.open_documents(window, cx);
    }

    /// 进入时只读检查本区绑定。首次使用必须经过专门的确认按钮。
    pub(super) fn open_documents(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.may_switch_view() || window.has_active_dialog(cx) {
            return;
        }
        if let Some(profile) = &self.session.profile {
            let entry = profile.workspace.clone();
            self.run_read(
                Lane::Documents,
                "核对文档根",
                Some(entry.key.0.to_string()),
                window,
                cx,
                move |db, _| match db.inspect_vault(&entry)? {
                    VaultStatus::Proposed(plan) => {
                        Ok(Response::Ask(plan, db.document_settings(entry.key)).outcome())
                    }
                    VaultStatus::Ready(vault) => Response::open(vault),
                },
            );
        }
    }

    /// 只向用户展示已核对的新路径、布局与配置入口，回车不能确认写入。
    pub(super) fn ask_vault(
        &self,
        plan: VaultPlan,
        settings: PathBuf,
        new_work: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let _ = settings;
        let root = plan.path().display().to_string();
        let overrides = plan.overrides().join("、");
        let source = if overrides.is_empty() {
            "采用内置预设".to_owned()
        } else {
            format!("本区覆盖{overrides}，其余沿用内置预设")
        };
        let layout = plan.layout();
        let names = format!(
            "{} / {}   ·   {}",
            layout.requirements, layout.primary, layout.knowledge
        );
        let mapping = layout
            .fields
            .iter()
            .map(|(k, v)| format!("{k} → {v}"))
            .collect::<Vec<_>>()
            .join("，");
        let plan = Rc::new(RefCell::new(Some(plan)));
        let owner = cx.weak_entity();
        let ticket = self.ticket;
        window.open_alert_dialog(cx, move |dialog, _, cx| {
            let plan = plan.clone();
            let owner = owner.clone();
            let cancel = Button::new("vault-back")
                .small()
                .label("取消")
                .on_click(|_, window, cx| window.close_dialog(cx));
            let confirm = Button::new("vault-enable")
                .small()
                .primary()
                .label("确认创建")
                .on_click(move |_, window, cx| {
                    let Some(plan) = plan.borrow_mut().take() else {
                        return;
                    };
                    window.close_dialog(cx);
                    let _ = owner.update(cx, |view, cx| {
                        if view.ticket == ticket && view.may_switch_view() {
                            view.run("启用本区文档", None, window, cx, move |db| {
                                let vault = db.enable_vault(plan)?;
                                if new_work {
                                    work::load(vault, true)
                                } else {
                                    Response::open(vault)
                                }
                            });
                        }
                    });
                });
            dialog
                .width(px(520.))
                .title("初始化文档库")
                .description(format!("{source}，将创建空文档库与本地索引。"))
                .child(shell::field(0, "文档库位置", root.clone(), cx))
                .child(shell::field(1, "目录结构", names.clone(), cx))
                .child(shell::field(
                    2,
                    "属性映射",
                    if mapping.is_empty() {
                        "内置默认".into()
                    } else {
                        mapping.clone()
                    },
                    cx,
                ))
                .child(
                    div()
                        .px_3()
                        .pt_1()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child("如需自定义路径或目录名，请先前往「设置 → 文档库」。"),
                )
                .footer(DialogFooter::new().child(cancel).child(confirm))
        });
    }

    /// 合并短时事件。长时间无消息也核对一次，兼顾唤醒和无系统监听的环境。
    fn monitor(window: &mut Window, cx: &mut Context<Self>) -> Task<()> {
        cx.spawn_in(window, async move |owner, cx| {
            let mut last = Instant::now();
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(600))
                    .await;
                let result = cx.update(|window, cx| {
                    owner.update(cx, |view, cx| {
                        if !view.is_active_view(PrimaryView::Documents) {
                            return;
                        }
                        let Some(desk) = &view.desk else { return };
                        if view.busy() || view.editing() || window.has_active_dialog(cx) {
                            return;
                        }
                        let full = last.elapsed() >= Duration::from_secs(60);
                        let pending = desk.opened.watcher.as_ref().is_some_and(|w| w.pending());
                        if full || (pending && desk.frozen.is_none()) {
                            if full {
                                last = Instant::now();
                            }
                            view.refresh_documents(full, false, window, cx);
                        }
                    })
                });
                if !matches!(result, Ok(Ok(()))) {
                    break;
                }
            }
        })
    }

    /// 保存和索引更新分开报告，索引不可用时仍能浏览已核验的原文。
    pub(super) fn show_documents(
        &mut self,
        response: Response,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match response {
            Response::Code(reply) => self.show_code(*reply, window, cx),
            Response::Draft(reply) => self.show_draft(*reply, window, cx),
            Response::Archive(plan) => self.confirm_archive(*plan, window, cx),
            Response::Ask(plan, settings) => self.ask_vault(plan, settings, false, window, cx),
            Response::Open(opened) => {
                let search = cx.new(|cx| InputState::new(window, cx).placeholder("搜索本区全文"));
                let events = cx.subscribe(&search, |view, source, event: &InputEvent, cx| {
                    if let Some(desk) = &mut view.desk
                        && desk.search == source
                        && matches!(event, InputEvent::Change)
                    {
                        desk.filter(cx);
                    }
                });
                let panes = cx.new(|_| ResizableState::default());
                let sizing = cx.observe(&panes, |_, _, cx| cx.notify());
                let mut desk = Desk {
                    code: None,
                    opened,
                    search,
                    visible: vec![],
                    selected: None,
                    scroll: UniformListScrollHandle::new(),
                    panes,
                    _sizing: sizing,
                    fallback: false,
                    frozen: None,
                    editor: None,
                    _events: events,
                    _timer: Self::monitor(window, cx),
                    query: None,
                };
                desk.filter(cx);
                if let Some(target_id) = self.pending_doc_id.take()
                    && desk.opened.shelf.library.pages.contains_key(&target_id)
                {
                    desk.selected = Some(target_id.clone());
                    if let Some(pos) = desk.visible.iter().position(|x| x == &target_id) {
                        desk.scroll.scroll_to_item(pos, ScrollStrategy::Nearest);
                    }
                }
                self.desk = Some(desk);
                self.set_active_view(PrimaryView::Documents, cx);
                self.focus_if_active(window, cx);
            }
            Response::Updated(result, saved) => {
                let Some(desk) = &mut self.desk else { return };
                if let Some(id) = saved {
                    desk.editor = None;
                    desk.selected = Some(id);
                    desk.search
                        .update(cx, |input, cx| input.set_value("", window, cx));
                    window.focus(&self.focus, cx);
                }
                match result {
                    Ok(shelf) => {
                        desk.opened.shelf = shelf;
                        if let Some(code) = &mut desk.code
                            && let Some(page) = desk
                                .opened
                                .shelf
                                .library
                                .find(&code.scope.page.document.key)
                        {
                            code.scope.page = page.clone();
                        }
                        desk.frozen = None;
                        desk.filter(cx);
                        if let Some(row) = desk
                            .visible
                            .iter()
                            .position(|id| Some(id) == desk.selected.as_ref())
                        {
                            desk.scroll.scroll_to_item(row, ScrollStrategy::Nearest);
                        }
                    }
                    Err(error) => desk.frozen = Some(error.to_string()),
                }
            }
            Response::Conflict(conflict) => {
                if let Some(editor) = self.desk.as_mut().and_then(|d| d.editor.as_mut()) {
                    editor.conflict = Some(conflict);
                    self.show_conflict(window, cx);
                }
            }
            Response::Original(name, raw) => Self::show_raw(name, raw, window, cx),
        }
    }

    /// 使用同一读取入口处理手动刷新、外部事件、定期复核和强制重建。
    pub(super) fn refresh_documents(
        &mut self,
        full: bool,
        rebuild: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(desk) = &self.desk else { return };
        if self.editing() {
            return;
        }
        let vault = desk.opened.vault.clone();
        let watch = desk.opened.watcher.clone();
        let shelf = desk.opened.shelf.clone();
        let message = if rebuild {
            "重建索引"
        } else {
            "核对文档"
        };
        let dedup = Some(format!("{full}:{rebuild}"));
        self.run_read(Lane::Documents, message, dedup, window, cx, move |_, _| {
            let result = match watch {
                Some(watch) if !rebuild => watch.refresh(&shelf, full),
                _ => vault.refresh(Some(&shelf), rebuild),
            };
            Ok(Response::Updated(result.map(Arc::new), None).outcome())
        });
    }

    /// 新文档用户可填业务 ID，已有文档锁定 ID、工作区和状态。
    fn start_editor(&mut self, new: Option<Kind>, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy()
            || self
                .desk
                .as_ref()
                .is_some_and(|d| d.editor.is_some() || d.code.is_some() && new.is_some())
        {
            return;
        }
        let Some(desk) = &mut self.desk else { return };
        if desk.frozen.is_some() {
            return;
        }
        let before = desk.page().filter(|_| new.is_none()).cloned();
        let Some(kind) = new.or_else(|| before.as_ref().map(|p| p.document.kind)) else {
            return;
        };
        let id = before
            .as_ref()
            .map(|p| p.document.key.id.clone())
            .unwrap_or_else(Draft::suggested_id);
        let title = before
            .as_ref()
            .map(|p| p.document.title.clone())
            .unwrap_or_default();
        let body = before
            .as_ref()
            .map(|p| p.body().replace("\r\n", "\n"))
            .unwrap_or_default();
        let editor = Editor {
            raw: cx.new(|cx| {
                EditorState::new(window, cx)
                    .line_number(true)
                    .searchable(true)
                    .default_value(
                        before
                            .as_ref()
                            .map(|p| p.raw.to_string())
                            .unwrap_or_default(),
                    )
            }),
            yaml: false,
            before,
            kind,
            id: cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder("唯一文档 ID")
                    .default_value(id)
            }),
            title: cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder("文档标题")
                    .default_value(title)
            }),
            body: cx.new(|cx| {
                TextareaState::new(window, cx)
                    .rows(12)
                    .placeholder("Markdown 正文 · 用 # 加空格写一级标题，可插入同区双链")
                    .default_value(body)
            }),
            conflict: None,
        };
        editor.title.read(cx).focus_handle(cx).focus(window, cx);
        desk.editor = Some(editor);
        self.error = None;
        cx.notify();
    }

    /// 仅由保存按钮发起持久化。用户核对的打开版传至锁内，冲突不替换编辑器。
    fn save_editor(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(desk) = &self.desk else { return };
        let Some(editor) = &desk.editor else { return };
        let before = editor.before.clone();
        let text = if before.is_some() {
            match editor.local(desk, cx) {
                Ok(t) => Some(t),
                Err(e) => {
                    self.error = Some(e);
                    cx.notify();
                    return;
                }
            }
        } else {
            None
        };
        let draft = Draft {
            id: editor.id.read(cx).value().trim().into(),
            title: editor.title.read(cx).value().to_string(),
            body: editor.body.read(cx).value().to_string(),
            kind: editor.kind,
        };
        let vault = desk.opened.vault.clone();
        let shelf = desk.opened.shelf.clone();
        self.run("保存文档", None, window, cx, move |_| {
            let result = match before {
                Some(before) => save_raw(
                    &vault,
                    before,
                    text.ok_or_else(|| io::Error::other("编辑原文缺失"))?,
                ),
                None => create_document(&vault, &draft),
            };
            let response = match result {
                Ok(page) => {
                    let current = vault
                        .refresh(Some(&shelf), false)
                        .map(Arc::new)
                        .map_err(|e| io::Error::other(format!("原文已保存，刷新失败 · {e}")));
                    Response::Updated(current, Some(page.document.key.id.clone()))
                }
                Err(SaveError::Conflict(conflict)) => Response::Conflict(conflict),
                Err(SaveError::Refused(error)) => return Err(error),
            };
            Ok(response.outcome())
        });
    }

    /// 明确放弃后读取最新磁盘版本，不再基于冲突前的旧记录继续编辑。
    fn discard_editor(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy() {
            return;
        }
        if let Some(desk) = &mut self.desk {
            desk.editor = None;
            window.focus(&self.focus, cx);
            self.refresh_documents(true, false, window, cx);
        }
    }

    /// 只从当前核验失败的路径中读取，原文没有任何保存入口。
    fn inspect_issue(&mut self, path: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        let Some(desk) = &self.desk else { return };
        if !desk.opened.shelf.library.issues.contains_key(&path) {
            return;
        }
        let vault = desk.opened.vault.clone();
        self.run("读取待核对原文", None, window, cx, move |_| {
            Ok(
                Response::Original(path.display().to_string(), vault.read_original(&path)?)
                    .outcome(),
            )
        });
    }
}
