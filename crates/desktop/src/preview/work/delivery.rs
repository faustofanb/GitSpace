//! 需求内的验收和本地交付。确认前显示实际文件、版本、目标与审批风险。
mod view;
use super::*;
use gitspace_application::{
    delivery::{self as flow, DeliveryPort, Event, Plan},
    review::Uuid,
};
use gitspace_domain::{
    delivery::{Choice, ResultKind, Status, Track},
    history::Oid,
};
use gpui_kit::component::input::{Input, Textarea};

/// 本区主记录没有完成补写时，不开放后续计划。
enum Data {
    Ready(Arc<flow::Board>),
    Resume(Uuid),
}

/// 小屏和宽屏使用同一行选择和目标筛选。
pub(in crate::preview) struct Panel {
    data: Data,
    execution: Vec<String>,
    repo: String,
    tab: Tab,
    filter: Option<(String, Status)>,
}

/// 供外层五层页签直达交付子区域。
#[derive(Clone, Copy, PartialEq, Eq)]
pub(in crate::preview::work) enum DeliveryViewTab {
    Validation,
    Targets,
}

/// 只提供已经有真实用例的三个区域。
#[derive(Clone, Copy, PartialEq, Eq)]
enum Tab {
    Validation,
    Commit,
    Targets,
}

impl From<DeliveryViewTab> for Tab {
    fn from(value: DeliveryViewTab) -> Self {
        match value {
            DeliveryViewTab::Validation => Self::Validation,
            DeliveryViewTab::Targets => Self::Targets,
        }
    }
}

impl Panel {
    /// 由外部五层页签切换交付内部区域。
    pub(in crate::preview::work) fn set_view_tab(&mut self, tab: DeliveryViewTab) {
        self.tab = tab.into();
        self.filter = None;
    }
    /// 先检查上次核销结果，删树后也可以恢复未落盘的主记录。
    fn read(port: &LocalWorkspace, page: Arc<Page>, repo: String, tab: Tab) -> io::Result<Self> {
        let data = match port.pending_delivery(&page)? {
            Some(id) => Data::Resume(id),
            None => Data::Ready(Arc::new(flow::inspect(port, page)?)),
        };
        Ok(Self {
            data,
            execution: vec![],
            repo,
            tab,
            filter: None,
        })
    }
    /// 提醒用户本地交付与远端状态的边界。
    pub(super) fn status(&self) -> String {
        match &self.data {
            Data::Resume(id) => format!("待补写 · {id} · 不会重做 Git 动作"),
            Data::Ready(b) => format!(
                "{} · {} · {} 仓 · 本地验证与远端结果分层核对",
                b.key.id,
                self.repo,
                b.rows.len()
            ),
        }
    }
}

/// 最小必要输入，提交正文与归属依据分开收集。
#[derive(Clone)]
enum Prompt {
    Evidence(ResultKind),
    Commit(Track),
    Account(Oid, Track),
    Target(bool),
    Verify(String, Oid),
    Local,
    Finish(bool),
}
impl Prompt {
    /// 标题、可选单行参数和说明。
    fn labels(&self) -> (&'static str, Option<&'static str>, &'static str) {
        match self {
            Self::Evidence(ResultKind::Tests(_)) => (
                "记录实际通过用例数",
                Some("通过数量 · 0 仅记录，不放行"),
                "验证范围、命令、证据和未验项",
            ),
            Self::Evidence(ResultKind::Failed) => ("打回实施", None, "失败依据、影响和返工范围"),
            Self::Evidence(ResultKind::Human) => {
                ("人工验收通过", None, "人工验收范围、结果、证据和未覆盖项")
            }
            Self::Evidence(_) => ("记录未完成验证", None, "未运行原因或编译范围"),
            Self::Commit(Track::Tests) => (
                "提交纯测试",
                Some("单行测试摘要"),
                "多行正文，须包含本仓规定的测试说明",
            ),
            Self::Commit(_) => ("提交业务", Some("单行业务摘要"), "变更说明、验证结果与限制"),
            Self::Account(_, Track::Tests) => {
                ("确认外部纯测试", None, "核对来源、纯测试依据及排除理由")
            }
            Self::Account(_, Track::Foreign) => {
                ("确认非本轮提交", None, "请说明来源、排除依据和依赖核对结果")
            }
            Self::Account(..) => ("确认外部业务提交", None, "请说明本轮归属依据"),
            Self::Target(false) => ("增加已有目标", None, "本地目标分支短名"),
            Self::Target(true) => (
                "从干净起点建发布线",
                Some("新分支短名"),
                "已核实的完整起点 OID，须属于原基线历史",
            ),
            Self::Verify(..) => ("确认目标现有内容", None, "请输入核对依据，确认结果未被回退"),
            Self::Local => ("仅本地交付", None, "请说明本轮不需要任何目标线的原因"),
            Self::Finish(false) => ("保留工作树", None, "分支与材料保留安排，服务和终端处置结果"),
            Self::Finish(true) => (
                "移除干净任务树，保留本地分支",
                None,
                "请确认服务、终端均已停止，本地材料已妥善处置",
            ),
        }
    }
    /// 所有输入都转换为类型化的交付意图，随后仍须预览。
    fn event(&self, arg: &str, text: &str) -> Result<Event, &'static str> {
        let value = text.trim().to_owned();
        if value.is_empty() && !matches!(self, Self::Commit(_)) {
            return Err("请填写必要依据或参数");
        }
        Ok(match self {
            Self::Evidence(ResultKind::Tests(_)) => Event::Record(
                ResultKind::Tests(arg.trim().parse().map_err(|_| "请填非负整数")?),
                value,
            ),
            Self::Evidence(kind) => Event::Record(*kind, value),
            Self::Commit(track) => Event::Commit(*track, arg.trim().to_string(), value),
            Self::Account(id, track) => Event::Account(id.clone(), *track, value),
            Self::Target(false) => Event::Target(value, None),
            Self::Target(true) => Event::Target(
                arg.trim().into(),
                Some(Oid::parse(&value).ok_or("请填完整起点 OID")?),
            ),
            Self::Verify(name, id) => Event::Verify(name.clone(), id.clone(), value),
            Self::Local => Event::Local(value),
            Self::Finish(remove) => Event::Finish(*remove, value),
        })
    }
}

/// 执行与补写互斥，单个按钮不可能触发两条写入链路。
enum Apply {
    Approved(Box<Plan>),
    Resume(Uuid),
}

impl WorkspacePreview {
    /// 重入时从需求原文装配，过滤器只存在于本次打开的仓。
    pub(in crate::preview) fn open_delivery(
        &mut self,
        repo: String,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let tab = match self.board.as_ref().and_then(|b| b.review.as_ref()) {
            Some(Review::Delivery(p)) => p.tab,
            _ => Tab::Validation,
        };
        self.open_delivery_with_tab(repo, tab, w, cx);
    }

    /// 打开交付面板并定位到指定子页签（证据中心 / 交付与清理）。
    pub(in crate::preview::work) fn open_delivery_tab(
        &mut self,
        repo: String,
        tab: DeliveryViewTab,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_delivery_with_tab(repo, tab.into(), w, cx);
    }

    fn open_delivery_with_tab(
        &mut self,
        repo: String,
        tab: Tab,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(b) = &self.board else { return };
        let Some(page) = b.page().cloned() else {
            return;
        };
        let req_id = page.document.key.id.clone();
        let catalog = self.session.catalog.clone();
        self.run("核对验收与交付", None, w, cx, move |db| {
            let port = LocalWorkspace::new(db, catalog);
            match Panel::read(&port, page.clone(), repo, tab) {
                Ok(p) => Ok(Response::Review(Review::Delivery(Box::new(p))).outcome()),
                Err(e) => {
                    let recovery = port.inspect_requirement_recovery(&page);
                    Ok(Response::DeliveryBlocked(req_id, e.to_string(), recovery).outcome())
                }
            }
        })
    }
    /// 从正在显示的板面而非活动窗口全局仓号准备计划。
    fn plan_delivery(&mut self, event: Event, w: &mut Window, cx: &mut Context<Self>) {
        let Some(b) = &self.board else { return };
        let (Some(page), Some(Review::Delivery(p))) = (b.page().cloned(), &b.review) else {
            return;
        };
        let Data::Ready(shown) = &p.data else { return };
        let shown = shown.clone();
        let repo = p.repo.clone();
        let catalog = self.session.catalog.clone();
        self.run("复核交付门禁", None, w, cx, move |db| {
            let port = LocalWorkspace::new(db, catalog);
            let plan = flow::prepare(&port, page, &shown, &repo, event)?;
            Ok(Response::DeliveryPlan(Box::new(plan)).outcome())
        })
    }
    /// 用户确认后执行同一计划。交付已落盘但刷新失败时清空原审批，不自动再试。
    fn apply_delivery(&mut self, action: Apply, w: &mut Window, cx: &mut Context<Self>) {
        let Some(b) = &self.board else { return };
        let (Some(page), Some(Review::Delivery(p))) = (b.page().cloned(), &b.review) else {
            return;
        };
        let repo = p.repo.clone();
        let tab = p.tab;
        let vault = b.data.vault.clone();
        let catalog = self.session.catalog.clone();
        self.run("回读交付结果", None, w, cx, move |db| {
            let port = LocalWorkspace::new(db, catalog);
            let next = match action {
                Apply::Approved(plan) => port.deliver(&plan)?,
                Apply::Resume(id) => port.resume_delivery(page, id)?,
            };
            let done = next.document.state.as_deref() == Some("done");
            let data = match snapshot(vault) {
                Ok(data) => data,
                Err(e) => {
                    return Ok(Response::Published(
                        next.document.key.id.clone(),
                        Some(e.to_string()),
                    )
                    .outcome());
                }
            };
            let (panel, message) = if done {
                (None, "本轮已完成，已保留分支和交付证据".into())
            } else {
                match Panel::read(&port, next, repo, tab) {
                    Ok(p) => (
                        Some(Box::new(p)),
                        "主记录和本次操作已回读，请核对各目标结果".into(),
                    ),
                    Err(e) => (None, format!("记录已保存，视图刷新失败 · {e}")),
                }
            };
            Ok(Response::Delivered(data, panel, message).outcome())
        })
    }

    /// 输入弹窗只有预览按钮，确认 Git 副作用需要独立的下一次点击。
    fn prompt_delivery(&mut self, prompt: Prompt, w: &mut Window, cx: &mut Context<Self>) {
        let (title, hint, label) = prompt.labels();
        let arg = hint.map(|v| cx.new(|cx| InputState::new(w, cx).placeholder(v)));
        let text = cx.new(|cx| TextareaState::new(w, cx).rows(4));
        let err_state: Entity<Option<String>> = cx.new(|_| None);
        let owner = cx.weak_entity();
        let ticket = self.ticket;
        w.open_alert_dialog(cx, move |d, _, cx| {
            let owner = owner.clone();
            let body = text.clone();
            let arg = arg.clone();
            let prompt = prompt.clone();
            let err_read = err_state.read(cx).clone();
            let err_for_click = err_state.clone();
            let mut form = v_flex().w_full().gap_2p5();
            if let Some(a) = &arg {
                form = form.child(Input::new(a).small());
            }
            form = form
                .child(
                    div()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child(label),
                )
                .child(Textarea::new(&text).h(px(126.)))
                .when_some(err_read, |f, msg| {
                    f.child(
                        div()
                            .text_xs()
                            .text_color(cx.theme().danger)
                            .whitespace_normal()
                            .child(msg),
                    )
                });
            let preview = Button::new("delivery-preview")
                .small()
                .primary()
                .label("核对计划")
                .on_click(move |_, w, cx| {
                    let arg = arg
                        .as_ref()
                        .map_or_else(String::new, |f| f.read(cx).value().to_string());
                    let value = body.read(cx).value().to_string();
                    let event = match prompt.event(&arg, &value) {
                        Ok(ev) => ev,
                        Err(e) => {
                            err_for_click.update(cx, |s, cx| {
                                *s = Some(e.to_string());
                                cx.notify();
                            });
                            return;
                        }
                    };
                    err_for_click.update(cx, |s, cx| {
                        *s = None;
                        cx.notify();
                    });
                    w.close_dialog(cx);
                    let _ = owner.update(cx, |v, cx| {
                        if v.ticket != ticket || v.busy() {
                            return;
                        }
                        v.plan_delivery(event, w, cx);
                    });
                });
            d.title(title)
                .width(px(540.))
                .child(form)
                .footer(DialogFooter::new().child(cancel()).child(preview))
        });
    }

    /// 单次确认使用原始计划。关窗、切区或其他命令改变序号后不可重用。
    pub(super) fn confirm_delivery(&self, plan: Plan, w: &mut Window, cx: &mut Context<Self>) {
        let owner = cx.weak_entity();
        let ticket = self.ticket;
        let details = plan.summary();
        let plan = Arc::new(plan);
        w.open_alert_dialog(cx, move |d, _, cx| {
            let view = owner.clone();
            let action = plan.clone();
            let label = action.event().label();
            let btn = Button::new("confirm-delivery")
                .small()
                .primary()
                .label(format!("确认{label}"))
                .on_click(move |_, w, cx| {
                    w.close_dialog(cx);
                    let _ = view.update(cx, |v, cx| {
                        if v.ticket == ticket && !v.busy() {
                            v.apply_delivery(Apply::Approved(Box::new((*action).clone())), w, cx)
                        }
                    });
                });
            let mut card = v_flex().w_full().gap_1p5();
            for (idx, line) in details.lines().filter(|l| !l.trim().is_empty()).enumerate() {
                card = card.child(
                    div()
                        .w_full()
                        .when(idx > 0, |el| {
                            el.pt_1()
                                .border_t_1()
                                .border_color(cx.theme().border.opacity(0.4))
                        })
                        .text_xs()
                        .line_height(px(18.))
                        .whitespace_normal()
                        .child(line.to_owned()),
                );
            }
            d.width(px(640.))
                .title(label)
                .child(
                    v_flex()
                        .w_full()
                        .gap_3()
                        .child(shell::dialog_scroll_card(
                            "approval-text",
                            px(320.),
                            card,
                            cx,
                        ))
                        .child(shell::dialog_notice(
                            "info",
                            "单次确认仅绑定当前计划，切区或状态变化后自动失效。",
                            shell::Tone::Neutral,
                            cx,
                        )),
                )
                .footer(DialogFooter::new().child(cancel()).child(btn))
        });
    }
}

/// 两种弹窗都允许不执行而返回。
fn cancel() -> Button {
    Button::new("cancel-delivery")
        .small()
        .label("返回")
        .on_click(|_, w, cx| w.close_dialog(cx))
}

impl WorkspacePreview {
    /// 由当前分工和所选任务直接构建依赖闭包，不切换一级页面。
    fn preview_verification(&mut self, name: &str, w: &mut Window, cx: &mut Context<Self>) {
        let Some(board) = &self.board else { return };
        let (Some(page), Some(Review::Delivery(panel))) = (board.page().cloned(), &board.review)
        else {
            return;
        };
        let repo = panel.repo.clone();
        let id = format!("{repo}::{name}");
        let catalog = self.session.catalog.clone();
        self.run("读取本轮验证输入", None, w, cx, move |db| {
            let port = LocalWorkspace::new(db.clone(), catalog);
            let manual = db.manual(page.document.key.workspace)?;
            let graph = gitspace_application::jobs::Board::load(&port, page, manual)?;
            if graph
                .roots
                .get(&repo)
                .and_then(|r| r.proof.as_ref())
                .is_none()
            {
                return Err(io::Error::other("当前送验批次已失效或有审阅阻因"));
            }
            let plan = graph.plan(BTreeSet::from([id]))?;
            let mut prior = BTreeMap::new();
            for id in plan.order() {
                let root = &graph.roots[&graph.graph[id].repo];
                if let Some(r) = db.job_record(root, id)? {
                    prior.insert(id.clone(), r);
                }
            }
            Ok(Response::Verify(Box::new(plan.retry(&prior))).outcome())
        });
    }

    /// 取得命令结果后重建交付面板，用户仍需明确采用本轮收据。
    pub(in crate::preview) fn run_verification(
        &mut self,
        plan: gitspace_application::jobs::Plan,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.busy() {
            return;
        }
        let (Ok(db), Some(Review::Delivery(panel))) = (
            self.workspace_db(),
            self.board.as_ref().and_then(|b| b.review.as_ref()),
        ) else {
            return;
        };
        let repo = panel.repo.clone();
        let port = LocalWorkspace::new(db, self.session.catalog.clone());
        self.verification = Some(port.clone());
        self.run("验证当前送验版本", None, w, cx, move |_| {
            let result = port.execute_jobs(&plan)?;
            let mut p = Panel::read(&port, plan.board().page.clone(), repo, Tab::Validation)?;
            p.execution = result
                .states
                .iter()
                .map(|(name, state)| format!("{name} · {}", state.label()))
                .collect();
            Ok(Response::Review(Review::Delivery(Box::new(p))).outcome())
        });
    }
}
