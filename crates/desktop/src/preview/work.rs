//! 需求首页。编辑、预览、确认和恢复都在当前工作区内完成，切区不携带输入实体。

mod changes;
mod delivery;
mod rounds;
mod trees;
mod view;
use super::*;
use gitspace_application::{
    documents::{Page, SaveError},
    work::{
        Action, Focus, Notebook, Proposal, TaskInput, WorkPlan, WorkStore, confirm_work,
        prepare_work, project_policy,
    },
};
use gitspace_domain::documents::{Kind, Workflow};
use gitspace_workspace::{LocalVault, Shelf, VaultPlan, VaultStatus};
use gpui_kit::component::input::{InputEvent, InputState, TextareaState};
use std::{collections::BTreeMap, sync::Arc};

/// 后台快照，不含其他区的任务、搜索词或凭据。
pub(super) struct Snapshot {
    vault: LocalVault,
    shelf: Arc<Shelf>,
    approved: BTreeSet<String>,
    book: Notebook,
}

/// 首页只读取已绑定的主记录。通过独立凭据核实已声明状态，无需访问 Git。
pub(super) fn load(vault: LocalVault, new: bool) -> io::Result<Outcome> {
    Ok(Response::Loaded(snapshot(vault)?, new).outcome())
}

/// 流转后同一窗口重新核准主记录与立项凭据，再恢复需求选择。
fn snapshot(vault: LocalVault) -> io::Result<Snapshot> {
    let book = vault.notebook()?;
    let shelf = Arc::new(vault.refresh(None, false)?);
    let mut approved = BTreeSet::new();
    for (id, page) in &shelf.library.pages {
        if page.document.project.is_some() && vault.approved(page)? {
            approved.insert(id.clone());
        }
    }
    Ok(Snapshot {
        vault,
        shelf,
        approved,
        book,
    })
}

/// 应用结果须先通过窗口序号核对。已写入后的刷新失败不能当作可重复提交的失败。
pub(super) enum Response {
    Verify(Box<gitspace_application::jobs::Plan>),
    NoVault,
    Ask(VaultPlan, PathBuf),
    Loaded(Snapshot, bool),
    Changed(Notebook, bool),
    Review(Review),
    Changes(Box<changes::Loaded>),
    DeliveryPlan(Box<gitspace_application::delivery::Plan>),
    Reopen(Box<gitspace_application::rounds::Reopen>),
    Prior(Arc<Page>),
    Delivered(Snapshot, Option<Box<delivery::Panel>>, String),
    Published(String, Option<String>),
}

impl Response {
    /// 统一走窗口已存在的串行调度。
    fn outcome(self) -> Outcome {
        Outcome::Work(Box::new(self))
    }
}

/// 只读配置核对与可消费的业务确认计划严格分开。
pub(super) enum Review {
    Inspect(Box<PolicyPlan>),
    Decide(Box<WorkPlan>),
    Trees(Box<trees::Panel>),
    Delivery(Box<delivery::Panel>),
}

/// 同一仓被取消再勾选时恢复分工输入；身份失效的旧仓保留提示供显式移出。
struct Row {
    name: String,
    checked: bool,
    chosen: TaskInput,
    current: Option<TaskInput>,
    item: Entity<InputState>,
    overrides: Entity<InputState>,
}

/// 只承载可编辑内容。立项不开放工作流状态或手工审批字段。
struct Form {
    draft: Proposal,
    id: Entity<InputState>,
    title: Entity<InputState>,
    body: Entity<TextareaState>,
    evidence: Entity<InputState>,
    remaining: Entity<InputState>,
    rows: Vec<Row>,
}

impl Form {
    /// 当前登记与旧草稿取并集，原仓消失必须由用户明确处理。
    fn new(
        draft: Proposal,
        profile: &gitspace_application::Registration,
        window: &mut Window,
        cx: &mut Context<WorkspacePreview>,
    ) -> io::Result<Self> {
        let mut known = BTreeMap::new();
        for checkout in &profile.repositories {
            let name = checkout
                .relative_path
                .to_str()
                .ok_or_else(|| io::Error::other("仓路径不可表示"))?;
            known.insert(name.to_owned(), TaskInput::for_checkout(checkout)?);
        }
        let mut input = |value: &str, hint: &'static str| {
            cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder(hint)
                    .default_value(value.to_owned())
            })
        };
        let id = input(&draft.id, "业务编号或默认 ID");
        let title = input(&draft.title, "需求标题");
        let evidence = input(&draft.evidence, "材料、文件位置或复现依据");
        let remaining = input(&draft.remaining, "明确未验证项，若已核实全部请填写「无」");
        let mut rows = vec![];
        if draft.action != Action::Conclude {
            let names = known
                .keys()
                .chain(draft.tasks.keys())
                .cloned()
                .collect::<BTreeSet<_>>();
            for name in names {
                let current = known.remove(&name);
                let saved = draft.tasks.get(&name);
                let chosen = saved
                    .or(current.as_ref())
                    .ok_or_else(|| io::Error::other("仓信息缺失"))?
                    .clone();
                rows.push(Row {
                    name,
                    current,
                    checked: saved.is_some(),
                    item: input(&chosen.item, "本仓的子项、预期结果或调查范围"),
                    overrides: input(&chosen.overrides, "可选需求差量 JSON · 留空继承"),
                    chosen,
                });
            }
        }
        let text = if draft.action == Action::Conclude {
            &draft.conclusion
        } else {
            &draft.body
        };
        let body = cx.new(|cx| {
            TextareaState::new(window, cx)
                .rows(4)
                .default_value(text.clone())
        });
        Ok(Self {
            draft,
            id,
            title,
            body,
            evidence,
            remaining,
            rows,
        })
    }

    /// 点击时捕获全部输入，隐藏行不会误入计划。
    fn capture(&self, cx: &App) -> Proposal {
        let mut draft = self.draft.clone();
        if draft.action == Action::Conclude {
            draft.conclusion = self.body.read(cx).value().to_string();
            draft.evidence = self.evidence.read(cx).value().to_string();
            draft.remaining = self.remaining.read(cx).value().to_string();
        } else {
            if draft.action == Action::Create {
                draft.title = self.title.read(cx).value().to_string();
                draft.id = self.id.read(cx).value().trim().to_owned();
                draft.body = self.body.read(cx).value().to_string();
            }
            draft.tasks.clear();
            for row in self.rows.iter().filter(|r| r.checked) {
                let mut task = row.chosen.clone();
                task.item = row.item.read(cx).value().to_string();
                task.overrides = row.overrides.read(cx).value().to_string();
                draft.tasks.insert(row.name.clone(), task);
            }
        }
        draft
    }
}

/// 列表展示真实文档、业务状态和多份未发布的草稿。
struct Entry {
    focus: Focus,
    title: String,
    id: String,
    state: &'static str,
}

/// 当前需求列表的过滤方式。
#[derive(Clone, Copy, PartialEq, Eq)]
enum Filter {
    All,
    Pending,
    Drafts,
    Closed,
}

/// 内嵌工作台。状态仅对所属工作区和本次快照有效。
pub(super) struct Board {
    data: Snapshot,
    search: Entity<InputState>,
    _changes: Subscription,
    scroll: UniformListScrollHandle,
    filter: Filter,
    entries: Vec<Entry>,
    current: Option<Focus>,
    form: Option<Form>,
    pub(super) review: Option<Review>,
    pub(super) changes: Option<changes::Panel>,
    repo: usize,
}

impl Board {
    /// 只读策略核对不持有未保存的表单。
    pub(super) fn has_form(&self) -> bool {
        self.form.is_some()
    }

    /// 搜索与状态过滤共用同一可见集合。重开页面时只有相同轮次才会恢复。
    fn update(&mut self, cx: &App) {
        let key = self.search.read(cx).value().to_lowercase();
        let mut rows = vec![];
        for draft in self.data.book.drafts.values() {
            rows.push(Entry {
                focus: Focus::Draft(draft.token),
                title: if draft.title.trim().is_empty() {
                    "未命名草稿".into()
                } else {
                    draft.title.clone()
                },
                id: draft.id.clone(),
                state: "草稿",
            });
        }
        for (id, p) in &self.data.shelf.library.pages {
            let d = &p.document;
            if d.kind != Kind::Requirement {
                continue;
            }
            let state =
                if d.project.is_none() && d.state.as_deref() == Some("new") && d.round == Some(1) {
                    "待立项"
                } else if !self.data.approved.contains(id) {
                    "待核实"
                } else {
                    match d.state.as_deref() {
                        Some("new") => "新建",
                        Some("active") => "实施中",
                        Some("done") => "完成",
                        Some("review") => "验收中",
                        _ => "待核实",
                    }
                };
            rows.push(Entry {
                focus: Focus::Page(id.clone(), d.round.unwrap_or_default()),
                title: d.title.clone(),
                id: id.clone(),
                state,
            });
        }
        rows.retain(|e| {
            (key.is_empty()
                || e.title.to_lowercase().contains(&key)
                || e.id.to_lowercase().contains(&key))
                && match self.filter {
                    Filter::All => true,
                    Filter::Pending => !matches!(e.state, "完成" | "草稿"),
                    Filter::Drafts => e.state == "草稿",
                    Filter::Closed => e.state == "完成",
                }
        });
        if !rows.iter().any(|r| Some(&r.focus) == self.current.as_ref()) {
            self.current = rows.first().map(|r| r.focus.clone());
        }
        self.entries = rows;
        self.locate();
    }

    /// 保留同一对象在列表中的位置。
    fn locate(&self) {
        if let Some(i) = self
            .entries
            .iter()
            .position(|r| Some(&r.focus) == self.current.as_ref())
        {
            self.scroll.scroll_to_item(i, ScrollStrategy::Nearest);
        }
    }

    /// 原文只从本次单区集合取得。
    pub(super) fn page(&self) -> Option<&Arc<Page>> {
        let Focus::Page(id, round) = self.current.as_ref()? else {
            return None;
        };
        self.data
            .shelf
            .library
            .pages
            .get(id)
            .filter(|p| p.document.round == Some(*round))
    }

    /// 当前选择的草稿。
    fn draft(&self) -> Option<&Proposal> {
        let Focus::Draft(token) = self.current.as_ref()? else {
            return None;
        };
        self.data.book.drafts.get(token)
    }

    /// 首页搜索不抢占正在输入的正文。
    pub(super) fn focus_search(&self, window: &mut Window, cx: &mut App) {
        if self.form.is_none() && self.review.is_none() && self.changes.is_none() {
            self.search.read(cx).focus_handle(cx).focus(window, cx)
        }
    }

    /// 底部明确区分草稿、计划和已确认的需求。
    pub(super) fn status(&self) -> String {
        if let Some(p) = &self.changes {
            return p.status();
        }
        if let Some(Review::Trees(page)) = &self.review {
            return page.status();
        }
        if let Some(Review::Delivery(page)) = &self.review {
            return page.status();
        }
        if let Some(Review::Decide(plan)) = &self.review {
            return if plan.allowed() {
                "待确认 · 仅更新本区主记录及收据，不执行 Git 或安装".into()
            } else {
                "配置冲突 · 请核对选中仓的差量和来源".into()
            };
        }
        if self.form.is_some() {
            return "正在编辑 · 暂存后可切换需求，正常关窗时保存草稿".into();
        }
        if let Some(message) = &self.data.shelf.warning {
            return format!("{message} · 请在文档页核对");
        }
        format!(
            "{} 条可见  ·  {} 份草稿  ·  {}",
            self.entries.len(),
            self.data.book.drafts.len(),
            self.data.vault.root().display()
        )
    }
}

impl WorkspacePreview {
    /// 草稿保护覆盖系统关窗、选择目录和切换客户。
    pub(super) fn editing_work(&self) -> bool {
        self.board
            .as_ref()
            .is_some_and(|b| b.form.is_some() || b.review.is_some() || b.changes.is_some())
    }

    /// 已有绑定恢复真实需求，无绑定只在点击新建时复用文档根确认窗口。
    pub(super) fn read_work(&mut self, new: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(profile) = &self.session.profile else {
            return;
        };
        if self.editing_work() {
            return;
        }
        let entry = profile.workspace.clone();
        self.run("读取需求", None, window, cx, move |db| {
            match db.inspect_vault(&entry)? {
                VaultStatus::Ready(vault) => load(vault, new),
                VaultStatus::Proposed(plan) if new => {
                    Ok(Response::Ask(plan, db.document_settings(entry.key)).outcome())
                }
                VaultStatus::Proposed(_) => Ok(Response::NoVault.outcome()),
            }
        });
    }

    /// 工作区结果统一还原焦点与列表。成功发布后先清掉旧确认计划再重新取主记录。
    pub(super) fn show_work(
        &mut self,
        response: Response,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match response {
            Response::Reopen(plan) => self.confirm_round(*plan, window, cx),
            Response::Prior(page) => self.prior_detail(&page, window, cx),
            Response::NoVault => self.board = None,
            Response::Ask(plan, path) => self.ask_vault(plan, path, true, window, cx),
            Response::Loaded(data, new) => {
                let workspace = data.book.workspace;
                if self.session.catalog.active != Some(workspace) {
                    return;
                }
                let mut b = if let Some(mut b) = self
                    .board
                    .take()
                    .filter(|b| b.data.book.workspace == workspace)
                {
                    b.current = b.current.or_else(|| data.book.selected.clone());
                    b.data = data;
                    b
                } else {
                    let search = cx.new(|cx| InputState::new(window, cx).placeholder("标题或编号"));
                    let events = cx.subscribe(&search, |view, source, event: &InputEvent, cx| {
                        if let Some(board) = &mut view.board
                            && board.search == source
                            && matches!(event, InputEvent::Change)
                        {
                            board.update(cx);
                            cx.notify();
                        }
                    });
                    Board {
                        current: data.book.selected.clone(),
                        data,
                        search,
                        _changes: events,
                        scroll: UniformListScrollHandle::new(),
                        filter: Filter::All,
                        entries: vec![],
                        form: None,
                        review: None,
                        changes: None,
                        repo: 0,
                    }
                };
                b.update(cx);
                self.board = Some(b);
                if new {
                    self.edit_proposal(Proposal::new(workspace), window, cx)
                }
            }
            Response::Changed(book, close) => {
                if let Some(b) = &mut self.board {
                    let changed = b.form.is_some();
                    b.form = None;
                    b.review = None;
                    b.current = book.selected.clone();
                    b.data.book = book;
                    if changed {
                        b.filter = Filter::All;
                        b.search
                            .update(cx, |input, cx| input.set_value("", window, cx));
                    }
                    b.update(cx);
                }
                if close {
                    window.remove_window()
                } else {
                    window.focus(&self.focus, cx)
                }
            }
            Response::Verify(plan) => self.confirm_jobs(None, *plan, window, cx),
            Response::DeliveryPlan(plan) => self.confirm_delivery(*plan, window, cx),
            Response::Delivered(snapshot, panel, message) => {
                if let Some(b) = &mut self.board {
                    if b.data.book.workspace != snapshot.book.workspace {
                        return;
                    }
                    b.data = snapshot;
                    b.review = panel.map(Review::Delivery);
                    b.update(cx);
                }
                self.receipt = Some(message);
                window.focus(&self.focus, cx)
            }
            Response::Changes(result) => {
                if let Some(b) = &mut self.board {
                    b.changes = Some(changes::Panel::new(*result, window, cx));
                }
                window.focus(&self.focus, cx);
            }
            Response::Review(plan) => {
                if let Some(b) = &mut self.board {
                    b.review = Some(plan);
                    b.repo = 0;
                }
                window.focus(&self.focus, cx);
            }
            Response::Published(id, warning) => {
                self.board = None;
                window.focus(&self.focus, cx);
                self.read_work(false, window, cx);
                let message = warning.map_or_else(
                    || format!("需求 {id} 已保存"),
                    |e| format!("需求 {id} 已保存，草稿列表未更新 · {e}"),
                );
                self.receipt = Some(message);
            }
        }
    }

    /// 仅经过登记的工作区能建立编辑会话。
    fn edit_proposal(&mut self, draft: Proposal, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy() || self.editing_work() {
            return;
        }
        let (Some(b), Some(profile)) = (&mut self.board, &self.session.profile) else {
            return;
        };
        if draft.workspace != profile.workspace.key {
            return;
        }
        match Form::new(draft, profile, window, cx) {
            Ok(form) => {
                if form.draft.action == Action::Create {
                    form.title.read(cx).focus_handle(cx).focus(window, cx)
                } else if form.draft.action == Action::Conclude {
                    form.body.read(cx).focus_handle(cx).focus(window, cx)
                } else {
                    window.focus(&self.focus, cx)
                }
                b.form = Some(form);
                self.error = None;
                self.receipt = None;
            }
            Err(e) => self.error = Some(e.to_string()),
        }
        cx.notify();
    }

    /// 对已有主记录只能采用原文或提交有证据的只读结案。
    fn edit_current(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(b) = &self.board else { return };
        let draft = if let Some(draft) = b.draft() {
            Ok(draft.clone())
        } else if let Some(page) = b.page() {
            Proposal::from_page(page)
        } else {
            return;
        };
        match draft {
            Ok(draft) => self.edit_proposal(draft, window, cx),
            Err(e) => {
                self.error = Some(e.to_string());
                cx.notify()
            }
        }
    }

    /// 保存选择和草稿均采用相同用户数据版本。关窗请求等待回读成功才真正关闭。
    fn change_book(
        &mut self,
        book: Notebook,
        close: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(b) = &self.board else { return };
        let vault = b.data.vault.clone();
        self.run("保存草稿与位置", None, window, cx, move |_| {
            Ok(Response::Changed(vault.save_notebook(book)?, close).outcome())
        });
    }

    /// 草稿可包含尚未写完的差量，不会在恢复时自动确认。
    pub(super) fn save_work_draft(
        &mut self,
        close: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(b) = &self.board else { return };
        let Some(form) = &b.form else {
            if close {
                window.remove_window()
            }
            return;
        };
        let mut book = b.data.book.clone();
        book.keep(form.capture(cx));
        self.change_book(book, close, window, cx);
    }

    /// 放弃动作只移除该份用户草稿，原始需求和其他草稿不受影响。
    fn discard_work(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(b) = &self.board else { return };
        let Some(form) = &b.form else { return };
        let mut book = b.data.book.clone();
        book.drafts.remove(&form.draft.token);
        if book.selected == Some(Focus::Draft(form.draft.token)) {
            book.selected = None;
        }
        self.change_book(book, false, window, cx);
    }

    /// 切换需求写入 ID 和轮次，绝不保存列表下标。
    fn pick_work(&mut self, entry: Focus, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy() || self.editing_work() {
            return;
        }
        let Some(b) = &self.board else { return };
        let mut book = b.data.book.clone();
        book.selected = Some(entry);
        self.change_book(book, false, window, cx);
    }

    /// 方向键同鼠标选行，回车仅进入编辑，不能发布。
    pub(super) fn navigate_work(&mut self, key: &str, window: &mut Window, cx: &mut Context<Self>) {
        if self.change_panel().is_some() && !self.busy() && !window.has_active_dialog(cx) {
            return self.navigate_changes(key, window, cx);
        }
        if self.busy() || self.editing_work() {
            return;
        }
        let Some(b) = &self.board else { return };
        let Some(pos) = b
            .entries
            .iter()
            .position(|r| Some(&r.focus) == b.current.as_ref())
        else {
            return;
        };
        let next = match key {
            "up" => pos.saturating_sub(1),
            "down" => pos + 1,
            "enter" => return self.edit_current(window, cx),
            _ => return,
        };
        if let Some(entry) = b.entries.get(next) {
            self.pick_work(entry.focus.clone(), window, cx)
        }
    }

    /// 真实重扫与需求级策略预览。未选仓的只读流程仅校验当前登记和规则版本。
    fn review_work(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (Some(b), Ok(db)) = (&self.board, &self.registry) else {
            return;
        };
        let vault = b.data.vault.clone();
        let page = b.page().cloned();
        let draft = b.form.as_ref().map(|f| f.capture(cx));
        let catalog = self.session.catalog.clone();
        let reader = LocalWorkspace::new(db.clone(), catalog.clone());
        self.run("核对需求和仓库", None, window, cx, move |db| {
            let shelf = vault.refresh(None, false)?;
            let review = if let Some(draft) = draft {
                Review::Decide(Box::new(prepare_work(
                    &db,
                    &reader,
                    &vault,
                    &catalog,
                    &shelf.library,
                    draft,
                )?))
            } else {
                let page = page.ok_or_else(|| io::Error::other("请选择需求"))?;
                if !shelf
                    .library
                    .find(&page.document.key)
                    .is_some_and(|p| p.version == page.version)
                    || !vault.approved(&page)?
                {
                    return Err(io::Error::other("需求原文已变化或无确认记录，请重新核对"));
                }
                let work = page
                    .document
                    .project
                    .as_ref()
                    .ok_or_else(|| io::Error::other("请先立项"))?;
                Review::Inspect(Box::new(project_policy(&db, &reader, &catalog, work)?))
            };
            Ok(Response::Review(review).outcome())
        });
    }

    /// 只有确认按钮可以消费预览。主记录已写入而偏好保存失败时单独报告。
    fn publish_work(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy() {
            return;
        }
        let (Some(b), Ok(db)) = (&mut self.board, &self.registry) else {
            return;
        };
        let Some(Review::Decide(plan)) = b.review.take() else {
            return;
        };
        let mut book = b.data.book.clone();
        let vault = b.data.vault.clone();
        let catalog = self.session.catalog.clone();
        let reader = LocalWorkspace::new(db.clone(), catalog.clone());
        self.run("复核并保存需求", None, window, cx, move |db| {
            let shelf = vault.refresh(None, false)?;
            let token = plan.draft().token;
            let page = confirm_work(&db, &reader, &vault, &catalog, &shelf.library, *plan)
                .map_err(|e| match e {
                    SaveError::Refused(e) => e,
                    SaveError::Conflict(_) => {
                        io::Error::other("磁盘原文已变化，保留草稿，请核对后重新预览")
                    }
                })?;
            let id = page.document.key.id.clone();
            book.drafts.remove(&token);
            book.selected = Some(Focus::Page(
                id.clone(),
                page.document.round.unwrap_or_default(),
            ));
            let warning = vault.save_notebook(book).err().map(|e| e.to_string());
            Ok(Response::Published(id, warning).outcome())
        });
    }
}
