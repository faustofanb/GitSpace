//! 单仓 Git。原生页面持有不可变快照，后台查询只使用已登记身份和完整对象。

mod view;
use super::*;
use crate::repositories::head;
use gitspace_application::history::HistoryReader;
use gitspace_domain::{
    CheckoutIdentity,
    history::{Change, GitAction, History, Intent, Lane, Oid, lanes},
};
use gitspace_workspace::ActionPlan;
use gpui_kit::component::input::{Input, InputEvent, InputState};
use std::sync::Arc;
pub(super) use view::change_text;

/// 同一提交可由多条引用指向。刷新时同时校验来源和对象。
#[derive(Clone, Debug, PartialEq, Eq)]
struct Anchor {
    name: String,
    oid: Oid,
}

/// 换仓清空过滤与分页，翻页坚持原引用。
#[derive(Clone)]
pub(super) struct Query {
    checkout: CheckoutIdentity,
    anchor: Option<Anchor>,
    limit: usize,
}

impl Query {
    /// 首屏只取最近一页完整拓扑。
    fn new(checkout: CheckoutIdentity) -> Self {
        Self {
            checkout,
            anchor: None,
            limit: 200,
        }
    }

    /// 切换分支或日志必须由本次读取的事实支持。
    fn validate(&self, h: &History) -> io::Result<()> {
        if let Some(a) = &self.anchor
            && !h
                .refs
                .iter()
                .any(|r| r.name == a.name && r.commit.as_ref() == Some(&a.oid))
            && !h
                .reflog
                .iter()
                .chain(&h.stashes)
                .any(|r| r.selector == a.name && r.oid == a.oid)
        {
            return Err(io::Error::other("引用位置已变，请从「所有引用」刷新"));
        }
        Ok(())
    }
}

/// 侧栏内容由真实引用、占用和恢复点构成。无提交对象的行只显示事实。
pub(super) struct TreeRow {
    label: String,
    hint: String,
    target: Option<Anchor>,
    heading: bool,
}

/// 固定分组顺序，避免每次重绘扫描全部引用。
fn tree(h: &History) -> Vec<TreeRow> {
    let mut rows = vec![];
    let group = |label: &str, count: usize| TreeRow {
        label: format!("{label}   {count}"),
        hint: String::new(),
        target: None,
        heading: true,
    };
    for name in ["本地", "远端", "标签"] {
        let refs = h.refs.iter().filter(|r| r.group() == name);
        rows.push(group(name, refs.clone().count()));
        for r in refs {
            let suffix = r
                .symbolic
                .as_ref()
                .or(r.upstream.as_ref())
                .map_or(String::new(), |up| format!("    → {up}"));
            rows.push(TreeRow {
                label: r.short().into(),
                hint: format!("{}   {}{suffix}", r.name, r.oid.as_str()),
                target: r.commit.clone().map(|oid| Anchor {
                    name: r.name.clone(),
                    oid,
                }),
                heading: false,
            });
        }
    }
    rows.push(group("其他检出位置", h.occupied.len()));
    for t in &h.occupied {
        let state = if t.prunable {
            "待核实"
        } else if t.locked {
            "锁定"
        } else {
            "占用"
        };
        rows.push(TreeRow {
            label: format!(
                "{} · {state}",
                t.head
                    .as_ref()
                    .map(head)
                    .unwrap_or_else(|| "未知引用".into())
            ),
            hint: t.path.display().to_string(),
            target: None,
            heading: false,
        });
    }
    for (label, logs) in [("Stash", &h.stashes), ("Reflog", &h.reflog)] {
        rows.push(group(label, logs.len()));
        for r in logs {
            rows.push(TreeRow {
                label: format!("{}   {}", r.selector, r.subject),
                hint: format!("{}   {}   {}", r.oid.as_str(), r.time, r.subject),
                target: Some(Anchor {
                    name: r.selector.clone(),
                    oid: r.oid.clone(),
                }),
                heading: false,
            });
        }
    }
    rows
}

/// 单个文件读取失败不抹去提交与文件清单。长行可悬停，列表按需加载。
#[derive(Default)]
pub(super) struct Patch {
    lines: Vec<String>,
    warning: Option<String>,
}

impl Patch {
    /// 补丁原始内容不得反向解析为写入命令。
    fn read(reader: &LocalWorkspace, checkout: &CheckoutIdentity, change: &Change) -> Self {
        match reader.diff(checkout, change) {
            Ok(data) => Self {
                lines: String::from_utf8_lossy(&data)
                    .lines()
                    .map(String::from)
                    .collect(),
                warning: None,
            },
            Err(error) => Self {
                warning: Some(error.to_string()),
                ..Self::default()
            },
        }
    }
}

/// 关联选择，切换提交或父对象时一次更换路径和补丁。
#[derive(Default)]
pub(super) struct Details {
    commit: Option<usize>,
    parent: usize,
    files: Vec<Change>,
    row: Option<usize>,
    patch: Patch,
}

impl Details {
    /// 单仓状态使用快照里的索引和工作区，提交模式按父对象查询。
    fn load(
        reader: &LocalWorkspace,
        h: &History,
        commit: Option<usize>,
        parent: usize,
    ) -> io::Result<Self> {
        let files = match commit {
            Some(i) => reader.changed(
                &h.checkout,
                h.commits
                    .get(i)
                    .ok_or_else(|| io::Error::other("提交已变化"))?,
                parent,
            )?,
            None => h.status.changes.clone(),
        };
        let patch = files
            .first()
            .map(|change| Patch::read(reader, &h.checkout, change))
            .unwrap_or_default();
        Ok(Self {
            commit,
            parent,
            row: (!files.is_empty()).then_some(0),
            files,
            patch,
        })
    }
}

/// 前台视图。筛选不修改图的拓扑关系。
pub(super) struct GitPage {
    pub(super) query: Query,
    snapshot: Arc<History>,
    tree: Vec<TreeRow>,
    graph: Vec<Lane>,
    history: bool,
    search: Entity<InputState>,
    _events: Subscription,
    visible: Vec<usize>,
    detail: Details,
    scroll: UniformListScrollHandle,
    files_scroll: UniformListScrollHandle,
    patch_scroll: UniformListScrollHandle,
    action: GitAction,
    parameter: Entity<InputState>,
}

impl GitPage {
    /// 明示检出身份、分支和 HEAD。
    pub(super) fn title(&self) -> String {
        let h = &self.snapshot;
        format!(
            "Git   /   {}   /   {}   ·   {}",
            h.checkout.relative_path.display(),
            head(&h.head),
            h.oid.as_ref().map_or("无提交", Oid::short)
        )
    }

    /// 领先数只代表本地跟踪引用。
    pub(super) fn status(&self) -> String {
        let h = &self.snapshot;
        let up = h.status.upstream.as_deref().unwrap_or("无上游");
        let diff = h
            .status
            .ahead_behind
            .map_or(String::new(), |(a, b)| format!(" · 领先 {a}   落后 {b}"));
        let operation = h
            .status
            .operation
            .as_ref()
            .map_or(String::new(), |op| format!(" · {op}中"));
        format!(
            "本地跟踪 {up}{diff}{operation} · {} 条变更 · 已载入 {} 个提交 · 受管树只读",
            h.status.changes.len(),
            h.commits.len()
        )
    }

    /// 搜索主题、作者和完整对象，隐藏中间节点时不画错误连线。
    fn filter(&mut self, cx: &App) {
        let q = self.search.read(cx).value().trim().to_lowercase();
        self.visible = self
            .snapshot
            .commits
            .iter()
            .enumerate()
            .filter(|(_, c)| {
                q.is_empty()
                    || c.subject.to_lowercase().contains(&q)
                    || c.author.to_lowercase().contains(&q)
                    || c.oid.as_str().contains(&q)
            })
            .map(|(i, _)| i)
            .collect();
        if self.history
            && self
                .detail
                .commit
                .is_some_and(|i| !self.visible.contains(&i))
        {
            self.detail = Details::default();
        }
    }

    /// 统一的查找命令，输入焦点不触发列表跳转。
    pub(super) fn focus_search(&self, window: &mut Window, cx: &mut App) {
        self.search.read(cx).focus_handle(cx).focus(window, cx);
    }

    /// 只替用户填入唯一已知的名称，多个远端时等待用户指定。
    fn input(
        h: &History,
        q: &Query,
        action: GitAction,
        w: &mut Window,
        cx: &mut Context<WorkspacePreview>,
    ) -> Entity<InputState> {
        use GitAction::*;
        let anchor = q.anchor.as_ref().map_or("", |a| a.name.as_str());
        let value = match action {
            Fetch | Push | Pull if h.remotes.len() == 1 => &h.remotes[0],
            Switch | DeleteBranch => anchor.strip_prefix("refs/heads/").unwrap_or(""),
            DeleteTag => anchor.strip_prefix("refs/tags/").unwrap_or(""),
            ApplyStash | DropStash | PopStash if h.stashes.iter().any(|s| s.selector == anchor) => {
                anchor
            }
            _ => "",
        };
        cx.new(|cx| {
            InputState::new(w, cx)
                .placeholder(action.parameter().unwrap_or(""))
                .default_value(value.to_owned())
        })
    }
}

/// 只接受窗口原请求的结果，不在 GUI 线程执行 Git。
pub(super) enum Response {
    Choices(Vec<CheckoutIdentity>),
    Loaded(
        Box<Query>,
        Arc<History>,
        Vec<Lane>,
        Vec<TreeRow>,
        Details,
        bool,
    ),
    Details(Details, bool),
    Patch(usize, Patch),
    Impact(Box<ActionPlan>),
    Executed(Result<String, String>),
}

impl Response {
    /// 与现有后台调度共用同一个请求票据。
    fn outcome(self) -> Outcome {
        Outcome::Git(Box::new(self))
    }
}

impl WorkspacePreview {
    /// 导轨分派前统一检查未保存表单和模态框。
    pub(super) fn navigate_view(&mut self, index: usize, w: &mut Window, cx: &mut Context<Self>) {
        if !self.may_switch_view() || w.has_active_dialog(cx) {
            return;
        }
        match index {
            0 => self.cancel(w, cx),
            1 => self.pick_checkout(w, cx),
            2 => self.open_ops(w, cx),
            3 => self.switch_view(w, cx),
            4 => self.open_mcp(w, cx),
            _ => {}
        }
    }

    /// 初次进入有多个仓时先选仓，离线仓不能妨碍打开其他已登记仓。
    fn pick_checkout(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let Some(profile) = &self.session.profile else {
            return;
        };
        let primaries = profile.repositories.clone();
        let catalog = self.session.catalog.clone();
        self.run("核对受管检出", None, w, cx, move |db| {
            let reader = LocalWorkspace::new(db, catalog);
            let mut items = vec![];
            for primary in primaries {
                items.push(primary.clone());
                if let Ok(scope) = reader.managed(&primary) {
                    items.extend(scope.into_iter().map(|b| b.checkout))
                }
            }
            Ok(Response::Choices(items).outcome())
        })
    }

    /// 选择范围限原窗口内可用的登记和受管挂载。
    fn show_choices(
        &mut self,
        checkouts: Vec<CheckoutIdentity>,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let [only] = checkouts.as_slice() {
            self.open_git(Query::new(only.clone()), w, cx);
            return;
        }
        let owner = cx.weak_entity();
        let ticket = self.ticket;
        w.open_dialog(cx, move |dialog, _, cx| {
            let mut list = v_flex()
                .id("pick-checkout")
                .max_h(px(410.))
                .overflow_y_scroll();
            for (i, item) in checkouts.iter().enumerate() {
                let chosen = item.clone();
                let owner = owner.clone();
                list = list.child(
                    shell::row(("pick", i), false, false, cx)
                        .child(shell::icon("git-branch"))
                        .child(shell::text(
                            ("path", i),
                            item.relative_path.display().to_string(),
                        ))
                        .on_click(move |_, w, cx| {
                            w.close_dialog(cx);
                            let _ = owner.update(cx, |view, cx| {
                                if ticket == view.ticket && view.may_switch_view() {
                                    view.open_git(Query::new(chosen.clone()), w, cx)
                                }
                            });
                        }),
                );
            }
            dialog.title("选择已登记的检出位置").child(list)
        });
    }

    /// 切仓、切换引用、刷新与翻页使用同一查询用例。
    pub(super) fn open_git(&mut self, query: Query, w: &mut Window, cx: &mut Context<Self>) {
        if !self.may_switch_view() {
            return;
        }
        let catalog = self.session.catalog.clone();
        let prev = self
            .git
            .as_ref()
            .filter(|p| p.query.checkout == query.checkout && p.query.anchor == query.anchor);
        let history = prev.map_or(query.anchor.is_some(), |p| p.history);
        let selected =
            prev.and_then(|p| p.detail.commit.map(|i| p.snapshot.commits[i].oid.clone()));
        let parent = prev.map_or(0, |p| p.detail.parent);
        self.run("读取本地 Git", None, w, cx, move |db| {
            let reader = LocalWorkspace::new(db, catalog);
            let h = reader.history(
                &query.checkout,
                query.anchor.as_ref().map(|a| &a.oid),
                query.limit,
            )?;
            query.validate(&h)?;
            let index = if history && !h.commits.is_empty() {
                Some(
                    selected
                        .as_ref()
                        .and_then(|oid| h.commits.iter().position(|c| c.oid == *oid))
                        .unwrap_or(0),
                )
            } else {
                None
            };
            let parent = if index.is_some_and(|i| Some(&h.commits[i].oid) == selected.as_ref()) {
                parent
            } else {
                0
            };
            let detail = if history && index.is_none() {
                Details::default()
            } else {
                Details::load(&reader, &h, index, parent)?
            };
            let graph = lanes(&h.commits);
            let mut refs = tree(&h);
            let records = reader.action_records(&h.checkout)?;
            if !records.is_empty() {
                let pending = records.iter().filter(|r| r.pending).count();
                let mut group = vec![TreeRow {
                    label: format!("最近操作 {} · 待核 {pending}", records.len()),
                    hint: String::new(),
                    target: None,
                    heading: true,
                }];
                group.extend(records.into_iter().map(|r| TreeRow {
                    label: r.title,
                    hint: r.detail,
                    target: None,
                    heading: false,
                }));
                if pending > 0 {
                    group.append(&mut refs);
                    refs = group
                } else {
                    refs.extend(group)
                }
            }
            Ok(
                Response::Loaded(Box::new(query), Arc::new(h), graph, refs, detail, history)
                    .outcome(),
            )
        });
    }

    /// 将提交图及补丁原子替换，避免异步查询期间对错文件。
    pub(super) fn show_git(&mut self, response: Response, w: &mut Window, cx: &mut Context<Self>) {
        match response {
            Response::Choices(items) => self.show_choices(items, w, cx),
            Response::Loaded(query, snapshot, graph, tree, detail, history) => {
                let query = *query;
                let same = self.git.take().filter(|p| {
                    p.query.checkout == query.checkout && p.query.anchor == query.anchor
                });
                let (search, scroll) = same.map(|p| (p.search, p.scroll)).unwrap_or_else(|| {
                    (
                        cx.new(|cx| {
                            InputState::new(w, cx).placeholder("搜索历史 · 作者、主题、提交号")
                        }),
                        UniformListScrollHandle::new(),
                    )
                });
                let events = cx.subscribe(&search, |v, src, e: &InputEvent, cx| {
                    if let Some(p) = &mut v.git
                        && src == p.search
                        && matches!(e, InputEvent::Change)
                    {
                        if !p.history && !src.read(cx).value().is_empty() {
                            p.history = true;
                            p.detail = Details::default();
                        }
                        p.filter(cx);
                        cx.notify()
                    }
                });
                let action = GitAction::Fetch;
                let parameter = GitPage::input(&snapshot, &query, action, w, cx);
                let mut page = GitPage {
                    query,
                    snapshot,
                    tree,
                    graph,
                    history,
                    search,
                    _events: events,
                    visible: vec![],
                    detail,
                    scroll,
                    files_scroll: UniformListScrollHandle::new(),
                    patch_scroll: UniformListScrollHandle::new(),
                    action,
                    parameter,
                };
                page.filter(cx);
                self.board = None;
                self.desk = None;
                self.ops = None;
                self.mcp = None;
                self.git = Some(page);
                w.focus(&self.focus, cx);
            }
            Response::Details(detail, history) => {
                if let Some(p) = &mut self.git {
                    p.history = history;
                    p.detail = detail;
                    p.files_scroll = UniformListScrollHandle::new();
                    p.patch_scroll = UniformListScrollHandle::new();
                    if let Some(i) = p.visible.iter().position(|i| Some(*i) == p.detail.commit) {
                        p.scroll.scroll_to_item(i, ScrollStrategy::Nearest)
                    }
                    self.pinned = Some(true);
                    w.focus(&self.focus, cx);
                }
            }
            Response::Patch(row, patch) => {
                if let Some(p) = &mut self.git {
                    p.detail.row = Some(row);
                    p.detail.patch = patch;
                    p.patch_scroll = UniformListScrollHandle::new();
                    p.files_scroll.scroll_to_item(row, ScrollStrategy::Nearest);
                    self.pinned = Some(true);
                    w.focus(&self.focus, cx);
                }
            }
            Response::Impact(plan) => self.impact(*plan, w, cx),
            Response::Executed(result) => {
                if let Some(page) = &self.git {
                    self.open_git(Query::new(page.query.checkout.clone()), w, cx);
                }
                match result {
                    Ok(msg) => self.receipt = Some(msg),
                    Err(err) => self.error = Some(err),
                }
            }
        }
    }

    /// 文件列表和第一个文件的补丁一起返回。
    fn git_detail(
        &mut self,
        commit: Option<usize>,
        parent: usize,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(p) = &self.git else { return };
        let h = p.snapshot.clone();
        let catalog = self.session.catalog.clone();
        self.run("读取变更", None, w, cx, move |db| {
            let detail = Details::load(&LocalWorkspace::new(db, catalog), &h, commit, parent)?;
            Ok(Response::Details(detail, commit.is_some()).outcome())
        });
    }

    /// 点击具体文件只重新请求该文件的差异。
    fn git_patch(&mut self, row: usize, w: &mut Window, cx: &mut Context<Self>) {
        let Some(p) = &self.git else { return };
        let Some(change) = p.detail.files.get(row).cloned() else {
            return;
        };
        let checkout = p.query.checkout.clone();
        let catalog = self.session.catalog.clone();
        self.run("读取文件差异", None, w, cx, move |db| {
            Ok(Response::Patch(
                row,
                Patch::read(&LocalWorkspace::new(db, catalog), &checkout, &change),
            )
            .outcome())
        })
    }

    /// 键盘移动和单击使用相同的文件及提交选择逻辑。
    pub(super) fn navigate_git(&mut self, key: &str, w: &mut Window, cx: &mut Context<Self>) {
        let Some(p) = &self.git else { return };
        let (current, len) = if p.history {
            (
                p.visible.iter().position(|i| Some(*i) == p.detail.commit),
                p.visible.len(),
            )
        } else {
            (p.detail.row, p.detail.files.len())
        };
        if len == 0 || self.busy() {
            return;
        }
        let next = match key {
            "up" => current.unwrap_or(0).saturating_sub(1),
            "down" => current.map_or(0, |i| (i + 1).min(len - 1)),
            _ => return,
        };
        if p.history {
            self.git_detail(Some(p.visible[next]), 0, w, cx)
        } else {
            self.git_patch(next, w, cx)
        }
    }

    /// 只传送已选对象和参数。预览核验后不隐式执行任何动作。
    fn preview_action(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let Some(p) = &self.git else { return };
        let h = p.snapshot.clone();
        let q = p.query.clone();
        let catalog = self.session.catalog.clone();
        let intent = Intent {
            action: p.action,
            parameter: p.parameter.read(cx).value().to_string(),
            commit: p.detail.commit.map(|i| h.commits[i].oid.clone()),
        };
        self.run("复核引用和权限", None, w, cx, move |db| {
            let reader = LocalWorkspace::new(db, catalog);
            let plan = reader.prepare_action(h, q.anchor.map(|a| a.oid), q.limit, intent)?;
            Ok(Response::Impact(Box::new(plan)).outcome())
        });
    }

    /// 原计划消费一次，成功、失败均刷新真实引用，不再沿用旧 Reflog 选择。
    fn run_action(&mut self, plan: ActionPlan, w: &mut Window, cx: &mut Context<Self>) {
        let catalog = self.session.catalog.clone();
        self.run("持锁复核并执行 Git", None, w, cx, move |db| {
            Ok(Response::Executed(
                LocalWorkspace::new(db, catalog)
                    .execute_action(&plan)
                    .map_err(|e| e.to_string()),
            )
            .outcome())
        })
    }
}
