//! 运维视图按本区已确认研发需求分组。预览、执行和日志定位都保留原任务树身份。
mod remote;
pub(super) mod services;
use super::*;
use gitspace_application::{
    editor::{self, EditorPort},
    jobs::{self, Board, Location, Plan, Report},
    work::WorkStore,
};
use gitspace_domain::{
    documents::Workflow,
    jobs::{Kind, State},
};
use gitspace_workspace::VaultStatus;
use gpui_kit::component::input::{Editor, EditorState};

/// 一条需求下的图和最近执行记录。
struct Group {
    pipelines: Vec<gitspace_application::remote::Row>,
    remote_issues: Vec<String>,
    board: Board,
    result: Report,
}

/// 三个视图共用同一需求过滤与返回位置。
#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Jobs,
    Services,
    Pipelines,
}

/// 本区任务和当前选择。展开日志不影响左侧筛选。
pub(super) struct Ops {
    live: Vec<gitspace_application::services::View>,
    mode: Mode,
    key: WorkspaceKey,
    groups: Vec<Group>,
    manual: bool,
    current: usize,
    all: bool,
    selected: Option<(usize, String)>,
    pub(super) running: Option<LocalWorkspace>,
}

/// 定位返回只读文本，关闭浮层即可回到原筛选与滚动位置。
pub(super) enum Reply {
    Provider(Box<gitspace_workspace::Invocation>),
    Preview(Box<gitspace_application::services::Launch>),
    Sent(String),

    Loaded(Ops),
    Finished(usize, Report),
    Reload,
    File(String, String, usize),
}

impl Reply {
    /// 后台执行仍由共享请求号负责隔离。
    fn outcome(self) -> Outcome {
        Outcome::Ops(Box::new(self))
    }
}
impl Ops {
    /// 只从已确认的本区文档读取分工。未绑定的区展示真实空态。
    fn load(
        db: LocalRegistry,
        catalog: gitspace_application::Catalog,
        key: WorkspaceKey,
        id: Option<String>,
        all: bool,
    ) -> io::Result<Outcome> {
        let manual = db.manual(key)?;
        let mut groups = vec![];
        if let VaultStatus::Ready(vault) = db.inspect_vault(catalog.find(key)?)? {
            let port = LocalWorkspace::new(db.clone(), catalog);
            let shelf = vault.refresh(None, false)?;
            for page in shelf.library.pages.values() {
                if !page
                    .document
                    .project
                    .as_ref()
                    .is_some_and(|p| p.workflow == Workflow::Development)
                    || page.document.state.as_deref() == Some("done")
                    || !vault.approved(page)?
                {
                    continue;
                }
                let board = Board::load(&port, page.clone(), manual)?;
                let mut result = Report::default();
                for (name, job) in &board.graph {
                    let root = &board.roots[&job.repo];
                    if let Some(r) = db.job_record(root, name)? {
                        result.records.insert(name.clone(), r);
                    }
                }
                let mut pipelines = vec![];
                let mut remote_issues = vec![];
                if let Some(project) = &page.document.project {
                    for assignment in &project.repositories {
                        if board
                            .roots
                            .get(&assignment.repo)
                            .is_some_and(|root| !root.has_pipelines)
                        {
                            continue;
                        }
                        match port.pipelines(page.clone(), &assignment.repo) {
                            Ok(rows) => pipelines.extend(rows),
                            Err(e) => remote_issues.push(format!("{} · {e}", assignment.repo)),
                        }
                    }
                }
                groups.push(Group {
                    board,
                    result,
                    pipelines,
                    remote_issues,
                });
            }
        }
        let current = groups
            .iter()
            .position(|g| Some(&g.board.page.document.key.id) == id.as_ref())
            .unwrap_or_default();
        Ok(Reply::Loaded(Ops {
            key,
            live: db.services(key)?,
            mode: Mode::Jobs,
            groups,
            manual,
            current,
            all,
            selected: None,
            running: None,
        })
        .outcome())
    }
    /// 只在确有执行记录时展示结果。
    pub(super) fn status(&self) -> String {
        format!(
            "{} 条研发需求   ·   {}   ·   运行结果不代签验收",
            self.groups.len(),
            if self.manual {
                "人工验收保护中，仅允许最小编译"
            } else {
                "本机重任务串行"
            }
        )
    }
}
impl WorkspacePreview {
    /// 导航和刷新共用同一读取。没有任务时不自动建库、建树或补命令。
    pub(super) fn open_ops(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let Some(key) = self.session.catalog.active else {
            return;
        };
        let id = self
            .ops
            .as_ref()
            .and_then(|o| o.groups.get(o.current))
            .map(|g| g.board.page.document.key.id.clone())
            .or_else(|| {
                self.board
                    .as_ref()?
                    .page()
                    .map(|p| p.document.key.id.clone())
            });
        let all = self.ops.as_ref().is_some_and(|o| o.all);
        let catalog = self.session.catalog.clone();
        self.run("核对运维任务与当前输入", None, w, cx, move |db| {
            Ops::load(db, catalog, key, id, all)
        });
    }

    /// 运行期间禁止跨区提交，取消仍等到后台回收子进程后再开放操作。
    pub(super) fn show_ops(&mut self, response: Reply, w: &mut Window, cx: &mut Context<Self>) {
        match response {
            Reply::Provider(call) => self.ask_remote(*call, w, cx),
            Reply::Preview(plan) => self.confirm_launch(*plan, w, cx),
            Reply::Sent(id) => {
                self.console.clear(&id, w, cx);
            }
            Reply::Loaded(mut ops) => {
                if let Some(old) = &self.ops
                    && old.key == ops.key
                {
                    ops.mode = old.mode;
                    ops.selected = old.selected.clone().filter(|(i, id)| {
                        ops.groups.get(*i).is_some_and(|g| {
                            g.board.graph.contains_key(id)
                                && old.groups.get(*i).is_some_and(|a| {
                                    a.board.page.document.key == g.board.page.document.key
                                })
                        })
                    });
                }
                self.board = None;
                self.desk = None;
                self.git = None;
                self.console.bind(&ops, w, cx);
                self.mcp = None;
                self.ops = Some(ops);
                w.focus(&self.focus, cx);
            }
            Reply::Finished(i, result) => {
                if let Some(ops) = &mut self.ops {
                    ops.running = None;
                    if let Some(group) = ops.groups.get_mut(i) {
                        group.result.records.extend(result.records);
                        group.result.states = result.states;
                        group.result.output = result.output;
                    }
                }
            }
            Reply::Reload => self.open_ops(w, cx),
            Reply::File(title, text, offset) => {
                let input = cx.new(|cx| {
                    EditorState::new(w, cx)
                        .line_number(true)
                        .searchable(true)
                        .soft_wrap(false)
                        .default_value(text)
                });
                input.update(cx, |s, cx| {
                    s.set_selections(vec![(offset..offset, false)], cx);
                });
                w.open_dialog(cx, move |dialog, _, _| {
                    dialog
                        .w(px(760.))
                        .title(title.clone())
                        .child(Editor::new(&input).readonly(true).h(px(380.)))
                });
            }
        }
        cx.notify();
    }

    /// 只允许用同一收据、同一输入打开日志位置。不使用仓根拼接或相似文件回退。
    fn diagnostic(
        &mut self,
        i: usize,
        id: &str,
        location: Location,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(group) = self.ops.as_ref().and_then(|p| p.groups.get(i)) else {
            return;
        };
        let Some(rec) = group.result.records.get(id).cloned() else {
            return;
        };
        let page = group.board.page.clone();
        let repo = group.board.graph[id].repo.clone();
        let catalog = self.session.catalog.clone();
        self.run("复核日志位置", None, w, cx, move |db| {
            let port = LocalWorkspace::new(db, catalog);
            let (root, _) = jobs::inspect(&port, page.clone(), &repo)?;
            if root.input != rec.input || root.binding.receipt != rec.tree {
                return Err(io::Error::other("输入或任务树已变，请重新定位"));
            }
            let scope = editor::scope(&port, page, &repo)?;
            if scope.tree != root.binding {
                return Err(io::Error::other("原任务树已改变"));
            }
            let file = port.file(&scope, &location.path)?;
            let text = file.raw.replace("\r\n", "\n");
            let offset = location
                .offset(&text)
                .ok_or_else(|| io::Error::other("行列超出文件范围"))?;
            let title = format!(
                "{} · {} · {}:{}:{}",
                scope.page.document.key.id,
                scope.tree.checkout.relative_path.display(),
                file.path.display(),
                location.line,
                location.column
            );
            Ok(Reply::File(title, text, offset).outcome())
        });
    }

    /// 预览展开后的完整闭包，不因按钮名为编译而隐去前置命令。
    fn ask_jobs(&mut self, i: usize, id: Option<&str>, w: &mut Window, cx: &mut Context<Self>) {
        let Some(group) = self.ops.as_ref().and_then(|p| p.groups.get(i)) else {
            return;
        };
        let targets = id
            .map(|s| BTreeSet::from([s.to_owned()]))
            .unwrap_or_else(|| group.board.graph.keys().cloned().collect());
        let plan = match group.board.plan(targets) {
            Ok(p) => p,
            Err(e) => {
                self.error = Some(e.to_string());
                cx.notify();
                return;
            }
        };
        self.confirm_jobs(Some(i), plan.retry(&group.result.records), w, cx);
    }

    /// 需求内送验与运维使用相同命令核准入口。
    pub(super) fn confirm_jobs(
        &self,
        i: Option<usize>,
        plan: Plan,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let owner = cx.weak_entity();
        let board = plan.board();
        let mut lines = vec![];
        for key in plan.order() {
            let job = &board.graph[key];
            let root = &board.roots[&job.repo];
            let label = if plan.reuse().contains_key(key) {
                "复用成功收据"
            } else if job.kind == Kind::Install && root.ready {
                "复用已有安装"
            } else if !job.permitted {
                "未授权"
            } else if board.manual && job.kind != Kind::Compile {
                "受验收保护"
            } else {
                "申请运行"
            };
            lines.push(format!(
                "{key} · {label}\n{} · {} · {}\n{:?}\n{}",
                root.cwd.display(),
                root.binding.branch,
                root.input.0,
                job.args,
                job.trace.join(" · ")
            ));
        }
        let title = format!(
            "{} · 核准 {} 个节点",
            board.page.document.key.id,
            lines.len()
        );
        w.open_alert_dialog(cx,move|dialog,_,_|{
            let (owner,p)=(owner.clone(),plan.clone());
            dialog.title(title.clone()).width(px(690.)).description("受信程序可以修改文件、运行项目脚本和访问网络，无法自动撤销。只执行本次授权范围。失败只阻断依赖项。")
                .child(div().id("job-preview").overflow_y_scroll().max_h(px(340.)).text_sm().child(lines.join("\n\n")))
                .footer(DialogFooter::new().child(Button::new("back").small().label("取消").on_click(|_,w,cx|w.close_dialog(cx)))
                    .child(Button::new("run").small().primary().label("批准本次执行").on_click(move|_,w,cx|{
                        w.close_dialog(cx);
                        let _=owner.update(cx,|v,cx|if let Some(index)=i{v.run_jobs(index,p.clone(),w,cx)}else{v.run_verification(p.clone(),w,cx)});
                    })))
        });
    }

    /// 保留执行器直到后台确认中止或完成。
    fn run_jobs(&mut self, i: usize, plan: Plan, w: &mut Window, cx: &mut Context<Self>) {
        if self.busy() {
            return;
        }
        let (Ok(db), Some(ops)) = (&self.registry, &mut self.ops) else {
            return;
        };
        let port = LocalWorkspace::new(db.clone(), self.session.catalog.clone());
        ops.running = Some(port.clone());
        self.run("运行已批准任务", None, w, cx, move |_| {
            Ok(Reply::Finished(i, port.execute_jobs(&plan)?).outcome())
        });
    }
}

impl WorkspacePreview {
    /// 同一列表切换单需求与工作区范围，执行按钮始终标明具体需求。
    pub(super) fn ops_body(&self, ops: &Ops, w: &Window, cx: &Context<Self>) -> AnyElement {
        let busy = self.busy();
        let mut list = v_flex()
            .id("jobs-list")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .gap_1();
        let mut filter = h_flex()
            .id("ops-context")
            .overflow_x_scroll()
            .flex_shrink_0()
            .gap_1()
            .p_2()
            .child(
                shell::pill("all-ops", "本区".into(), ops.all)
                    .disabled(busy)
                    .on_click(cx.listener(|v, _, _, cx| {
                        if let Some(p) = &mut v.ops {
                            p.all = true;
                            cx.notify()
                        }
                    })),
            );
        for (i, g) in ops.groups.iter().enumerate() {
            let doc = &g.board.page.document;
            filter = filter.child(
                Button::new(("filter", i))
                    .small()
                    .rounded(px(14.))
                    .label(doc.key.id.clone())
                    .disabled(busy)
                    .when(!ops.all && ops.current == i, |b| b.primary())
                    .on_click(cx.listener(move |v, _, _, cx| {
                        if let Some(p) = &mut v.ops {
                            p.current = i;
                            p.all = false;
                            p.selected = None;
                            cx.notify()
                        }
                    })),
            );
            if !ops.all && i != ops.current {
                continue;
            }
            list = list.child(
                shell::toolbar(cx)
                    .child(shell::title(format!("{} · {}", doc.key.id, doc.title)))
                    .when(!g.board.graph.is_empty(), |bar| {
                        bar.child(
                            Button::new(("run-all", i))
                                .small()
                                .outline()
                                .label("预览本需求")
                                .disabled(busy)
                                .on_click(
                                    cx.listener(move |v, _, w, cx| v.ask_jobs(i, None, w, cx)),
                                ),
                        )
                    }),
            );
            for (repo, reason) in &g.board.issues {
                list = list.child(
                    div()
                        .px_3()
                        .py_1()
                        .text_sm()
                        .child(format!("{repo} · {reason}")),
                );
            }
            if g.board.graph.is_empty() {
                list = list.child(
                    div()
                        .px_3()
                        .py_1()
                        .text_color(cx.theme().muted_foreground)
                        .child("无已装配任务，请核对任务树和生效配置。"),
                );
            }
            for (id, j) in &g.board.graph {
                let root = &g.board.roots[&j.repo];
                let rec = g.result.records.get(id);
                let status = if let Some(s) = g.result.states.get(id) {
                    s.label()
                } else if let Some(r) = rec {
                    if r.input == root.input {
                        r.state.label()
                    } else {
                        "历史输入已过期".into()
                    }
                } else if j.kind == Kind::Install && root.ready {
                    State::Reused.label()
                } else if !j.permitted {
                    State::Denied.label()
                } else if ops.manual && j.kind != Kind::Compile {
                    State::Protected.label()
                } else {
                    State::Planned.label()
                };
                let key = (i, id.clone());
                let active = ops.selected.as_ref() == Some(&key);
                let item = SharedString::from(format!("job-{i}-{id}"));
                let time = rec.map(|r| format!("{} ms", r.millis)).unwrap_or_default();
                list = list.child(
                    shell::row(item.clone(), active, false, cx)
                        .child(shell::icon("terminal"))
                        .child(shell::text(
                            SharedString::from(format!("title-{item}")),
                            id.clone(),
                        ))
                        .child(div().text_xs().child(time))
                        .child(div().max_w(px(270.)).truncate().child(status))
                        .on_click(cx.listener(move |v, _, _, cx| {
                            if let Some(p) = &mut v.ops {
                                p.current = i;
                                p.selected = Some(key.clone());
                                v.pinned = Some(true);
                                cx.notify()
                            }
                        })),
                );
            }
        }
        let mut main = shell::panel(cx)
            .flex_1()
            .child(
                shell::toolbar(cx)
                    .children(
                        [
                            ("jobs-mode", "任务", Mode::Jobs),
                            ("services-mode", "服务与终端", Mode::Services),
                            ("remote-mode", "流水线", Mode::Pipelines),
                        ]
                        .into_iter()
                        .map(|(id, label, mode)| {
                            shell::pill(id, label.into(), ops.mode == mode)
                                .disabled(busy)
                                .on_click(cx.listener(move |v, _, _, cx| {
                                    if let Some(p) = &mut v.ops {
                                        p.mode = mode;
                                        cx.notify()
                                    }
                                }))
                        }),
                    )
                    .child(div().flex_1())
                    .when(ops.running.is_some(), |bar| {
                        bar.child(
                            Button::new("stop-job")
                                .small()
                                .outline()
                                .label("中止本次")
                                .on_click(cx.listener(|v, _, _, _| {
                                    if let Some(port) =
                                        v.ops.as_ref().and_then(|o| o.running.as_ref())
                                    {
                                        port.cancel()
                                    }
                                })),
                        )
                    })
                    .child(
                        Button::new("manual")
                            .small()
                            .outline()
                            .disabled(busy)
                            .label(if ops.manual {
                                "结束验收保护"
                            } else {
                                "开始验收保护"
                            })
                            .on_click(cx.listener(|v, _, w, cx| {
                                if let Some(o) = &v.ops {
                                    let (key, manual) = (o.key, o.manual);
                                    v.run(
                                        "切换本区人工验收保护",
                                        None,
                                        w,
                                        cx,
                                        move |db| {
                                            db.protect_acceptance(key, manual)?;
                                            Ok(Reply::Reload.outcome())
                                        },
                                    );
                                }
                            })),
                    )
                    .child(
                        shell::tool("reload-ops", "refresh-cw", "复核输入和收据")
                            .disabled(busy)
                            .on_click(cx.listener(|v, _, w, cx| v.open_ops(w, cx))),
                    ),
            )
            .child(filter);
        if ops.mode == Mode::Pipelines {
            return self.pipeline_body(ops, main, cx);
        }
        if ops.mode == Mode::Services {
            return self.service_body(ops, main, cx);
        }
        main = if ops.groups.is_empty() {
            main.child(shell::empty(
                "server",
                "暂无已立项的研发需求",
                "请先从需求页确认分工并准备任务树。",
                cx,
            ))
        } else {
            main.child(list)
        };
        h_flex()
            .h_full()
            .flex_1()
            .min_w_0()
            .gap_2()
            .child(main)
            .when(self.docked(w), |body| body.child(self.job_details(ops, cx)))
            .into_any_element()
    }

    /// 命令参数只给当前操作人预览，结果只引用本仓的运行标识。
    fn job_details(&self, ops: &Ops, cx: &Context<Self>) -> Div {
        let panel = shell::panel(cx).w(px(362.)).flex_shrink_0();
        let Some((i, id)) = ops.selected.clone() else {
            return panel.child(shell::empty(
                "server",
                "任务详情",
                "选择任务查看依赖、来源与日志。",
                cx,
            ));
        };
        let g = &ops.groups[i];
        let job = &g.board.graph[&id];
        let root = &g.board.roots[&job.repo];
        let mut detail = v_flex()
            .id("job-info")
            .gap_2()
            .p_2()
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .child(shell::field(
                0,
                "任务树",
                root.cwd.display().to_string(),
                cx,
            ))
            .child(shell::field(1, "参数", format!("{:?}", job.args), cx))
            .child(shell::field(
                2,
                "前置",
                job.needs.iter().cloned().collect::<Vec<_>>().join(" · "),
                cx,
            ))
            .child(shell::field(3, "来源", job.trace.join(" · "), cx));
        if let Some(rec) = g.result.records.get(&id) {
            if job.kind == Kind::Test {
                detail = detail.child(shell::field(
                    5,
                    "用例统计",
                    rec.tests
                        .map(|c| c.label())
                        .unwrap_or_else(|| "未解析".into()),
                    cx,
                ));
            }
            detail = detail.child(shell::field(
                4,
                "最近执行",
                format!("{} · {}", rec.operation, rec.state.label()),
                cx,
            ));
            if matches!(rec.state, State::Unknown(_) | State::Running) {
                let (record, board) = (rec.clone(), g.board.clone());
                detail = detail.child(
                    Button::new("dismiss")
                        .small()
                        .outline()
                        .disabled(self.busy())
                        .label("已核对现场，记为未通过")
                        .on_click(cx.listener(move |v, _, w, cx| {
                            let (record, board) = (record.clone(), board.clone());
                            v.run("核对中断记录", None, w, cx, move |db| {
                                db.dismiss_job(&board, &record)?;
                                Ok(Reply::Reload.outcome())
                            });
                        })),
                );
            }
            for (n, l) in rec.locations.iter().enumerate() {
                let (name, location) = (id.clone(), l.clone());
                detail = detail.child(
                    Button::new(("location", n))
                        .small()
                        .ghost()
                        .disabled(self.busy() || rec.input != root.input)
                        .label(format!("{}:{}:{}", l.path.display(), l.line, l.column))
                        .on_click(cx.listener(move |v, _, w, cx| {
                            v.diagnostic(i, &name, location.clone(), w, cx)
                        })),
                );
            }
        }
        if let Some(lines) = g.result.output.get(&id) {
            detail = detail
                .child(div().text_xs().child("本次输出 · 已过滤并截断"))
                .child(div().text_sm().child(lines.join("\n")));
        }
        panel
            .child(
                shell::toolbar(cx).child(shell::title(id.clone())).child(
                    Button::new("preview-job")
                        .small()
                        .primary()
                        .label("预览依赖与执行")
                        .disabled(
                            self.busy()
                                || !job.permitted
                                || job.kind == Kind::Install && root.ready,
                        )
                        .on_click(cx.listener(move |v, _, w, cx| v.ask_jobs(i, Some(&id), w, cx))),
                ),
            )
            .child(detail)
    }
}
