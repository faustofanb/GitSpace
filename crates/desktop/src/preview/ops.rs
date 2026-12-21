//! 运维视图按本区已确认研发需求分组。预览、执行和日志定位都保留原任务树身份。
mod cicd;
mod cicd_extra;
mod remote;
pub(super) mod repo_ops;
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
use gpui_kit::component::{
    input::{Editor, EditorState},
    resizable::{h_resizable, resizable_panel},
};

/// 一条需求下的图和最近执行记录。
pub(in crate::preview) struct Group {
    pipelines: Vec<gitspace_application::remote::Row>,
    remote_issues: Vec<String>,
    board: Board,
    result: Report,
}

/// 四个视图共用同一需求过滤与返回位置。
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Mode {
    Repos,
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
    repo_ops: repo_ops::RepoOpsState,
    cicd: cicd::CicdState,
}

/// 定位返回只读文本，关闭浮层即可回到原筛选与滚动位置。
pub(super) enum Reply {
    Provider(Box<gitspace_workspace::Invocation>),
    Preview(Box<gitspace_application::services::Launch>),
    Sent(String),

    Loaded {
        key: WorkspaceKey,
        live: Vec<gitspace_application::services::View>,
        groups: Vec<Group>,
        manual: bool,
        current: usize,
        all: bool,
        repos: Vec<repo_ops::RepoOpsEntry>,
        active_repo: usize,
        preferred_mode: Option<Mode>,
        cicd_cfg: Box<gitspace_workspace::CicdWorkspaceConfig>,
        cicd_choices: std::collections::BTreeMap<String, cicd::RepoSourceChoices>,
        cicd_runs: Vec<gitspace_workspace::CicdRunRecord>,
        cicd_scripts: Vec<gitspace_workspace::ParsedBashScript>,
    },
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
    /// 只从已确认的本区文档读取分工，并同步扫描已登记仓库的运维命令与工作树。
    #[allow(clippy::too_many_arguments)]
    fn load(
        db: LocalRegistry,
        catalog: gitspace_application::Catalog,
        key: WorkspaceKey,
        id: Option<String>,
        all: bool,
        preferred_repo: Option<String>,
        preferred_checkout: Option<PathBuf>,
        preferred_mode: Option<Mode>,
    ) -> io::Result<Outcome> {
        let manual = db.manual(key)?;
        let (repos, active_repo) = repo_ops::RepoOpsState::scan(
            &db,
            &catalog,
            key,
            preferred_repo.as_deref(),
            preferred_checkout.as_deref(),
        )?;
        let (cicd_cfg, cicd_choices, cicd_runs, cicd_scripts) =
            cicd::CicdState::scan(&db, &catalog, key)?;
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
        Ok(Reply::Loaded {
            key,
            live: db.services(key)?,
            groups,
            manual,
            current,
            all,
            repos,
            active_repo,
            preferred_mode,
            cicd_cfg: Box::new(cicd_cfg),
            cicd_choices,
            cicd_runs,
            cicd_scripts,
        }
        .outcome())
    }
    /// 统计当前工作区由本机托管且仍在运行的服务与终端数，供关闭标签前提示。
    pub(super) fn owned_count(&self) -> usize {
        self.live.iter().filter(|v| v.owned).count()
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
    /// 打开运维视图并切至指定子模式（如 CI/CD）。
    pub(super) fn open_ops_with_mode(
        &mut self,
        target: Mode,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_ops_with_mode_opt(Some(target), None, None, w, cx);
    }

    /// 从需求页或 Git 页定向打开运维「仓库命令」，精准定位到指定仓库与工作树目录。
    pub(super) fn open_ops_for_checkout(
        &mut self,
        repo_rel: String,
        checkout_path: PathBuf,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(ops) = &mut self.ops {
            ops.mode = Mode::Repos;
            if let Some(idx) = ops.repo_ops.repos.iter().position(|r| r.rel == repo_rel) {
                ops.repo_ops.active_repo = idx;
                let canon_want = checkout_path.canonicalize().ok();
                if let Some(co_idx) = ops.repo_ops.repos[idx].checkouts.iter().position(|(_, p)| {
                    p == &checkout_path
                        || canon_want.is_some() && p.canonicalize().ok() == canon_want
                }) {
                    ops.repo_ops.repos[idx].active_co = co_idx;
                }
            }
        }
        self.set_active_view(PrimaryView::Ops, cx);
        self.open_ops_with_mode_opt(
            Some(Mode::Repos),
            Some(repo_rel),
            Some(checkout_path),
            w,
            cx,
        );
    }

    /// 导航和刷新共用同一读取。没有任务时不自动建库、建树或补命令。
    pub(super) fn open_ops(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        self.open_ops_with_mode_opt(None, None, None, w, cx);
    }

    /// 内部统一读取入口。
    fn open_ops_with_mode_opt(
        &mut self,
        target_mode: Option<Mode>,
        explicit_repo: Option<String>,
        explicit_checkout: Option<PathBuf>,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(m) = target_mode
            && let Some(ops) = &mut self.ops
        {
            ops.mode = m;
        }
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
        let preferred_repo = explicit_repo
            .or_else(|| {
                self.ops
                    .as_ref()
                    .and_then(|o| o.repo_ops.repos.get(o.repo_ops.active_repo))
                    .map(|r| r.rel.clone())
            })
            .or_else(|| {
                self.git
                    .as_ref()
                    .map(|g| g.query.checkout.repo.common.path.clone())
                    .and_then(|common| {
                        self.session.profile.as_ref().and_then(|p| {
                            p.repositories
                                .iter()
                                .find(|r| r.repo.common.path == common)
                                .map(|r| r.relative_path.display().to_string())
                        })
                    })
            });
        let preferred_checkout = explicit_checkout.or_else(|| {
            let (g, prof) = (self.git.as_ref()?, self.session.profile.as_ref()?);
            Some(
                prof.workspace
                    .root
                    .path
                    .join(&g.query.checkout.relative_path),
            )
        });
        let catalog = self.session.catalog.clone();
        self.run_read(
            Lane::Ops,
            "核对运维任务与当前输入",
            Some(format!("{}:{all}", key.0)),
            w,
            cx,
            move |db, _| {
                Ops::load(
                    db,
                    catalog,
                    key,
                    id,
                    all,
                    preferred_repo,
                    preferred_checkout,
                    target_mode,
                )
            },
        );
    }

    /// 运行期间禁止跨区提交，取消仍等到后台回收子进程后再开放操作。
    pub(super) fn show_ops(&mut self, response: Reply, w: &mut Window, cx: &mut Context<Self>) {
        match response {
            Reply::Provider(call) => self.ask_remote(*call, w, cx),
            Reply::Preview(plan) => self.confirm_launch(*plan, w, cx),
            Reply::Sent(id) => {
                self.console.clear(&id, w, cx);
            }
            Reply::Loaded {
                key,
                live,
                groups,
                manual,
                current,
                all,
                repos,
                active_repo,
                preferred_mode,
                cicd_cfg,
                cicd_choices,
                cicd_runs,
                cicd_scripts,
            } => {
                let (mode, selected, repo_selected, prev_run, log_scroll, panes, sizing, mut cicd_state) =
                    if let Some(old) = self.ops.take().filter(|o| o.key == key) {
                        let sel = old.selected.filter(|(i, id)| {
                            groups.get(*i).is_some_and(|g| {
                                g.board.graph.contains_key(id)
                                    && old.groups.get(*i).is_some_and(|a| {
                                        a.board.page.document.key == g.board.page.document.key
                                    })
                            })
                        });
                        (
                            preferred_mode.unwrap_or(old.mode),
                            sel,
                            old.repo_ops.selected_key,
                            old.repo_ops.run,
                            old.repo_ops.log_scroll,
                            old.repo_ops.panes,
                            old.repo_ops._sizing,
                            Some(old.cicd),
                        )
                    } else {
                        let panes =
                            cx.new(|_| gpui_kit::component::resizable::ResizableState::default());
                        let sizing = cx.observe(&panes, |_, _, cx| cx.notify());
                        let default_mode = preferred_mode.unwrap_or(if groups.is_empty() {
                            Mode::Repos
                        } else {
                            Mode::Jobs
                        });
                        (
                            default_mode,
                            None,
                            None,
                            None,
                            ScrollHandle::new(),
                            panes,
                            sizing,
                            None,
                        )
                    };
                let cicd = if let Some(mut st) = cicd_state.take() {
                    st.merge_refresh(*cicd_cfg, cicd_choices, cicd_runs, cicd_scripts);
                    st
                } else {
                    cicd::CicdState::new(*cicd_cfg, cicd_choices, cicd_runs, cicd_scripts, cx)
                };
                let selected_key = repo_selected
                    .filter(|k| {
                        repos
                            .get(active_repo)
                            .is_some_and(|r| r.commands.iter().any(|c| &c.key == k))
                    })
                    .or_else(|| {
                        repos
                            .get(active_repo)
                            .and_then(|r| r.commands.first().map(|c| c.key.clone()))
                    });
                let ops = Ops {
                    live,
                    mode,
                    key,
                    groups,
                    manual,
                    current,
                    all,
                    selected,
                    running: None,
                    repo_ops: repo_ops::RepoOpsState {
                        repos,
                        active_repo,
                        selected_key,
                        running: false,
                        cancel: None,
                        run: prev_run,
                        log_scroll,
                        panes,
                        _sizing: sizing,
                    },
                    cicd,
                };
                self.console.bind(&ops, w, cx);
                self.ops = Some(ops);
                self.set_active_view(PrimaryView::Ops, cx);
                self.focus_if_active(w, cx);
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
        let mut nodes = vec![];
        for key in plan.order() {
            let job = &board.graph[key];
            let root = &board.roots[&job.repo];
            let (label, tone) = if plan.reuse().contains_key(key) {
                ("复用成功收据", shell::Tone::Success)
            } else if job.kind == Kind::Install && root.ready {
                ("复用已有安装", shell::Tone::Success)
            } else if !job.permitted {
                ("未授权", shell::Tone::Danger)
            } else if board.manual && job.kind != Kind::Compile {
                ("受验收保护", shell::Tone::Warning)
            } else {
                ("申请运行", shell::Tone::Primary)
            };
            let short_input: String = root.input.0.chars().take(10).collect();
            nodes.push((
                key.clone(),
                label,
                tone,
                root.binding.branch.clone(),
                root.cwd.display().to_string(),
                job.args.join(" "),
                job.trace.join(" · "),
                short_input,
            ));
        }
        let title = format!(
            "{} · 核准 {} 个节点",
            board.page.document.key.id,
            nodes.len()
        );
        w.open_alert_dialog(cx, move |dialog, _, cx| {
            let (owner, p) = (owner.clone(), plan.clone());
            let t = cx.theme();
            let mut list = v_flex().w_full().gap_2();
            for (idx, (key, label, tone, branch, cwd, cmd, trace, short_in)) in
                nodes.iter().enumerate()
            {
                list = list.child(
                    v_flex()
                        .id(("job-node", idx))
                        .w_full()
                        .rounded_md()
                        .border_1()
                        .border_color(t.border.opacity(0.75))
                        .bg(t.muted.opacity(0.16))
                        .p_2p5()
                        .gap_1()
                        .child(
                            h_flex()
                                .w_full()
                                .items_center()
                                .gap_2()
                                .child(
                                    div()
                                        .text_xs()
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(t.foreground)
                                        .child(key.clone()),
                                )
                                .child(shell::badge(*label, *tone, cx))
                                .child(shell::badge(branch.clone(), shell::Tone::Neutral, cx))
                                .child(div().flex_1())
                                .child(
                                    div()
                                        .font_family(t.mono_font_family.clone())
                                        .text_xs()
                                        .text_color(t.muted_foreground)
                                        .child(short_in.clone()),
                                ),
                        )
                        .child(
                            div()
                                .text_xs()
                                .font_family(t.mono_font_family.clone())
                                .text_color(t.muted_foreground)
                                .whitespace_normal()
                                .child(cwd.clone()),
                        )
                        .child(
                            div()
                                .px_2()
                                .py_1()
                                .rounded(px(5.))
                                .bg(t.background)
                                .border_1()
                                .border_color(t.border.opacity(0.55))
                                .font_family(t.mono_font_family.clone())
                                .text_xs()
                                .whitespace_normal()
                                .child(cmd.clone()),
                        )
                        .when(!trace.is_empty(), |el| {
                            el.child(
                                div()
                                    .text_xs()
                                    .text_color(t.muted_foreground)
                                    .whitespace_normal()
                                    .child(trace.clone()),
                            )
                        }),
                );
            }
            dialog
                .title(title.clone())
                .width(px(690.))
                .child(
                    v_flex()
                        .w_full()
                        .gap_3()
                        .child(shell::dialog_scroll_card("job-preview", px(350.), list, cx))
                        .child(shell::dialog_notice(
                            "triangle-alert",
                            "受信程序可以修改文件、运行项目脚本和访问网络，无法自动撤销。只执行本次授权范围。失败只阻断依赖项。",
                            shell::Tone::Warning,
                            cx,
                        )),
                )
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
                shell::section_header(
                    format!("{} · {}", doc.key.id, doc.title),
                    Some(g.board.graph.len()),
                    cx,
                )
                .when(!g.board.graph.is_empty(), |bar| {
                    bar.child(
                        Button::new(("run-all", i))
                            .xsmall()
                            .outline()
                            .label("预览本需求")
                            .disabled(busy)
                            .on_click(cx.listener(move |v, _, w, cx| v.ask_jobs(i, None, w, cx))),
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
                    h_flex()
                        .px_3()
                        .py_1p5()
                        .gap_2()
                        .items_center()
                        .child(
                            div()
                                .flex_1()
                                .text_xs()
                                .text_color(cx.theme().muted_foreground)
                                .child("无已装配任务，可前往设置快速应用 Rust / Maven / pnpm / Go 任务模板。"),
                        )
                        .child(
                            Button::new(("ops-go-set", i))
                                .xsmall()
                                .outline()
                                .icon(shell::icon("settings").size(px(12.)))
                                .label("配置任务")
                                .on_click(cx.listener(|v, _, w, cx| {
                                    v.open_settings_section(
                                        crate::preview::settings::SettingsSection::Automation,
                                        w,
                                        cx,
                                    );
                                })),
                        ),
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
                let tone = if status.contains("通过") || status.contains("复用") {
                    shell::Tone::Success
                } else if status.contains("失败")
                    || status.contains("拒绝")
                    || status.contains("未授权")
                    || status.contains("冲突")
                {
                    shell::Tone::Danger
                } else if status.contains("保护")
                    || status.contains("过期")
                    || status.contains("待核")
                {
                    shell::Tone::Warning
                } else {
                    shell::Tone::Neutral
                };
                list = list.child(
                    shell::row(item.clone(), active, false, cx)
                        .child(
                            shell::icon("terminal")
                                .size(px(15.))
                                .text_color(cx.theme().muted_foreground),
                        )
                        .child(shell::text(
                            SharedString::from(format!("title-{item}")),
                            id.clone(),
                        ))
                        .when(!time.is_empty(), |row| {
                            row.child(
                                div()
                                    .flex_shrink_0()
                                    .font_family(cx.theme().mono_font_family.clone())
                                    .text_xs()
                                    .text_color(cx.theme().muted_foreground)
                                    .child(time),
                            )
                        })
                        .child(shell::badge(status, tone, cx))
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
        let mode_bar = shell::segmented_wrap(cx).children(
            [
                ("repos-mode", "仓库命令", Mode::Repos),
                ("jobs-mode", "需求任务", Mode::Jobs),
                ("services-mode", "服务与终端", Mode::Services),
                ("remote-mode", "CI/CD", Mode::Pipelines),
            ]
            .into_iter()
            .map(|(id, label, mode)| {
                shell::segmented_item(id, ops.mode == mode, cx)
                    .child(label)
                    .when(!busy && ops.mode != mode, |el| {
                        el.on_click(cx.listener(move |v, _, _, cx| {
                            if let Some(p) = &mut v.ops {
                                p.mode = mode;
                                cx.notify()
                            }
                        }))
                    })
            }),
        );
        let top_bar = shell::toolbar(cx)
            .child(mode_bar)
            .child(div().flex_1())
            .when(ops.running.is_some(), |bar| {
                bar.child(
                    Button::new("stop-job")
                        .small()
                        .outline()
                        .label("中止本次")
                        .on_click(cx.listener(|v, _, _, _| {
                            if let Some(port) = v.ops.as_ref().and_then(|o| o.running.as_ref()) {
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
                            v.run("切换本区人工验收保护", None, w, cx, move |db| {
                                db.protect_acceptance(key, manual)?;
                                Ok(Reply::Reload.outcome())
                            });
                        }
                    })),
            )
            .child(
                shell::tool("reload-ops", "refresh-cw", "复核仓库命令、输入和收据")
                    .disabled(busy)
                    .on_click(cx.listener(|v, _, w, cx| v.open_ops(w, cx))),
            );
        if ops.mode == Mode::Repos {
            return self.repo_ops_body(ops, top_bar, cx);
        }
        if ops.mode == Mode::Pipelines {
            return self.cicd_body(ops, top_bar, filter, cx);
        }
        let mut main = shell::pane(cx).child(top_bar).child(filter);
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
        let docked = self.docked(w);
        let group = h_resizable("ops-columns")
            .with_state(&self.ops_panes)
            .child(
                resizable_panel()
                    .size_range(px(360.)..Pixels::MAX)
                    .child(main),
            )
            .child(
                resizable_panel()
                    .visible(docked)
                    .size(px(360.))
                    .flex_grow_0()
                    .size_range(px(260.)..px(560.))
                    .child(self.job_details(ops, cx)),
            );
        shell::panel(cx)
            .flex_1()
            .w_full()
            .child(group)
            .into_any_element()
    }

    /// 命令参数只给当前操作人预览，结果只引用本仓的运行标识。
    fn job_details(&self, ops: &Ops, cx: &Context<Self>) -> Div {
        let panel = shell::pane(cx);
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
                .child(shell::section_header("本次输出 · 已过滤并截断", None, cx))
                .child(
                    div()
                        .rounded(px(6.))
                        .bg(cx.theme().muted.opacity(0.42))
                        .border_1()
                        .border_color(cx.theme().border)
                        .p_2()
                        .font_family(cx.theme().mono_font_family.clone())
                        .text_xs()
                        .line_height(px(18.))
                        .child(lines.join("\n")),
                );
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
