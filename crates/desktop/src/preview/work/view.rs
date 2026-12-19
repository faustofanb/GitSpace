//! 需求首页的可滚动列表、分工输入与就地复核。所有主操作均有可执行命令。

use super::*;
use gpui_kit::component::{
    checkbox::Checkbox,
    input::{Input, Textarea},
};

/// 单行或多行输入统一使用紧凑标签。
fn field(label: &'static str, control: impl IntoElement, cx: &App) -> Div {
    v_flex()
        .flex_shrink_0()
        .gap_1()
        .child(
            div()
                .text_xs()
                .text_color(cx.theme().muted_foreground)
                .child(label),
        )
        .child(control)
}

impl WorkspacePreview {
    /// 只构造可见行，详情伸缩时复用滚动位置。
    fn work_list(&self, b: &Board, cx: &Context<Self>) -> Div {
        let busy = self.busy() || self.editing_work();
        let mut pills = h_flex().gap_1().px_2().pb_2();
        for (id, label, kind) in [
            ("all-work", "全部", Filter::All),
            ("pending", "进行中", Filter::Pending),
            ("drafts", "草稿", Filter::Drafts),
            ("done", "完成", Filter::Closed),
        ] {
            pills = pills.child(
                shell::pill(id, label.into(), b.filter == kind)
                    .disabled(busy)
                    .on_click(cx.listener(move |v, _, _, cx| {
                        if let Some(b) = &mut v.board {
                            b.filter = kind;
                            b.update(cx);
                            cx.notify()
                        }
                    })),
            );
        }
        let mut panel = shell::panel(cx)
            .w(px(260.))
            .flex_shrink_0()
            .child(
                shell::toolbar(cx)
                    .child(shell::title(format!("需求  {}", b.entries.len())))
                    .child(
                        shell::tool("refresh-work", "refresh-cw", "从磁盘核对本区主记录   ⌘R")
                            .disabled(busy)
                            .on_click(cx.listener(|v, _, w, cx| v.read_work(false, w, cx))),
                    )
                    .child(
                        Button::new("new-work")
                            .small()
                            .outline()
                            .disabled(busy)
                            .label("新建")
                            .on_click(cx.listener(|v, _, w, cx| {
                                if let Some(profile) = &v.session.profile {
                                    v.edit_proposal(Proposal::new(profile.workspace.key), w, cx)
                                }
                            })),
                    ),
            )
            .child(
                div().p_2().child(
                    Input::new(&b.search)
                        .small()
                        .prefix(shell::icon("search"))
                        .cleanable(true)
                        .disabled(busy),
                ),
            )
            .child(pills);
        if b.entries.is_empty() {
            panel = panel.child(shell::empty(
                "inbox",
                "无匹配项",
                "检查筛选条件或新建需求。",
                cx,
            ));
        } else {
            panel = panel.child(
                uniform_list(
                    "work-items",
                    b.entries.len(),
                    cx.processor(move |view, range: std::ops::Range<usize>, w, cx| {
                        let Some(b) = &view.board else {
                            return Vec::new();
                        };
                        range
                            .filter_map(|i| {
                                let entry = b.entries.get(i)?;
                                let target = entry.focus.clone();
                                let selected = b.current.as_ref() == Some(&target);
                                Some(
                                    shell::row(
                                        ("work", i),
                                        selected,
                                        selected && view.focus.is_focused(w),
                                        cx,
                                    )
                                    .child(shell::text(("work-title", i), entry.title.clone()))
                                    .child(
                                        div()
                                            .text_xs()
                                            .text_color(if entry.state == "待核实" {
                                                cx.theme().danger
                                            } else {
                                                cx.theme().muted_foreground
                                            })
                                            .child(entry.state),
                                    )
                                    .when(busy, |row| row.cursor_default().opacity(0.7))
                                    .when(!busy, |row| {
                                        row.on_click(cx.listener(move |v, _, w, cx| {
                                            v.pick_work(target.clone(), w, cx)
                                        }))
                                    }),
                                )
                            })
                            .collect()
                    }),
                )
                .track_scroll(&b.scroll)
                .mx_1()
                .min_h_0()
                .flex_1(),
            );
        }
        panel.child(
            shell::toolbar(cx)
                .child(
                    Button::new("policy")
                        .small()
                        .ghost()
                        .disabled(busy)
                        .label("配置预览")
                        .on_click(cx.listener(|v, _, w, cx| v.load_policy(Source::Active, w, cx))),
                )
                .child(div().flex_1())
                .child(
                    Button::new("rescan")
                        .small()
                        .ghost()
                        .disabled(busy)
                        .label("核对登记")
                        .on_click(cx.listener(|v, _, w, cx| {
                            if let Some(p) = &v.session.profile {
                                v.scan(p.workspace.root.path.clone(), w, cx)
                            }
                        })),
                ),
        )
    }

    /// 原始诉求、分工与调查结果互不混用。仓外事项只进入正文。
    fn work_editor(&self, form: &Form, cx: &Context<Self>) -> Div {
        let busy = self.busy();
        let draft = &form.draft;
        let close = draft.action == Action::Conclude;
        let mut body = v_flex()
            .id("work-input")
            .min_h_0()
            .flex_1()
            .overflow_y_scroll()
            .p_3()
            .gap_3();
        if close {
            body = body
                .child(shell::title(draft.title.clone()))
                .child(field(
                    "调查结论",
                    Textarea::new(&form.body).h(px(130.)).disabled(busy),
                    cx,
                ))
                .child(field(
                    "证据",
                    Input::new(&form.evidence).small().disabled(busy),
                    cx,
                ))
                .child(field(
                    "未验证项",
                    Input::new(&form.remaining).small().disabled(busy),
                    cx,
                ));
        } else {
            let mut modes = h_flex().gap_2().flex_shrink_0();
            for (id, kind) in [
                ("dev", Workflow::Development),
                ("investigation", Workflow::Investigation),
            ] {
                modes = modes.child(
                    shell::pill(id, kind.label().into(), draft.workflow == kind)
                        .disabled(busy)
                        .on_click(cx.listener(move |v, _, _, cx| {
                            if let Some(form) = v.board.as_mut().and_then(|b| b.form.as_mut()) {
                                form.draft.workflow = kind;
                                cx.notify()
                            }
                        })),
                );
            }
            body = body.child(modes);
            if draft.action == Action::Create {
                body = body
                    .child(
                        h_flex()
                            .gap_2()
                            .flex_shrink_0()
                            .child(
                                field("需求编号", Input::new(&form.id).small().disabled(busy), cx)
                                    .w(px(164.)),
                            )
                            .child(
                                field("标题", Input::new(&form.title).small().disabled(busy), cx)
                                    .flex_1()
                                    .min_w_0(),
                            ),
                    )
                    .child(field(
                        "原始诉求 · 可用 Markdown，标题由上方生成",
                        Textarea::new(&form.body).h(px(114.)).disabled(busy),
                        cx,
                    ));
            } else {
                body = body.child(shell::title(format!("采用原文   ·   {}", draft.title)));
            }
            body = body.child(
                div()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child(if draft.workflow == Workflow::Development {
                        "勾选研发仓并填写各仓分工"
                    } else {
                        "调查范围可选 · 不创建工作树"
                    }),
            );
            for (i, row) in form.rows.iter().enumerate() {
                let stale = row
                    .current
                    .as_ref()
                    .is_none_or(|item| item.checkout != row.chosen.checkout);
                if row.current.is_none() && !row.checked {
                    continue;
                }
                let mut line = v_flex().gap_1().flex_shrink_0().child(
                    h_flex()
                        .gap_2()
                        .h(px(28.))
                        .child(
                            Checkbox::new(("task", i))
                                .small()
                                .checked(row.checked)
                                .accessibility_label(format!("选仓 {}", row.name))
                                .disabled(busy)
                                .on_change(cx.listener(move |v, on: &bool, _, cx| {
                                    if let Some(r) = v
                                        .board
                                        .as_mut()
                                        .and_then(|b| b.form.as_mut())
                                        .and_then(|f| f.rows.get_mut(i))
                                    {
                                        r.checked = *on;
                                        if *on && let Some(current) = &r.current {
                                            r.chosen = current.clone()
                                        }
                                        cx.notify();
                                    }
                                })),
                        )
                        .child(shell::text(("task-name", i), row.name.clone()))
                        .when(stale, |bar| {
                            bar.child(div().text_xs().text_color(cx.theme().danger).child(
                                if row.current.is_none() {
                                    "已移出登记，请取消勾选"
                                } else {
                                    "仓身份变化，须明确重新勾选"
                                },
                            ))
                        }),
                );
                if row.checked {
                    line = line
                        .child(Input::new(&row.item).small().disabled(busy))
                        .child(Input::new(&row.overrides).small().disabled(busy));
                }
                body = body.child(line);
            }
        }
        shell::panel(cx)
            .flex_1()
            .child(
                shell::toolbar(cx)
                    .child(shell::title(if close {
                        "调查结案"
                    } else {
                        "需求立项"
                    }))
                    .child(
                        Button::new("discard-work")
                            .small()
                            .ghost()
                            .disabled(busy)
                            .label("放弃草稿")
                            .on_click(cx.listener(|v, _, w, cx| v.discard_work(w, cx))),
                    )
                    .child(
                        Button::new("save-work")
                            .small()
                            .outline()
                            .disabled(busy)
                            .label("暂存并返回")
                            .on_click(cx.listener(|v, _, w, cx| v.save_work_draft(false, w, cx))),
                    )
                    .child(
                        Button::new("review-work")
                            .small()
                            .primary()
                            .disabled(busy)
                            .label("核对计划")
                            .on_click(cx.listener(|v, _, w, cx| v.review_work(w, cx))),
                    ),
            )
            .child(body)
    }

    /// 只读声明须先核对凭据，不能单凭 YAML 已写 done 显示业务完成。
    fn work_reader(&self, b: &Board, cx: &Context<Self>) -> Div {
        let panel = shell::panel(cx).flex_1();
        let mut bar = shell::toolbar(cx);
        let mut body = v_flex()
            .id("work-content")
            .min_h_0()
            .flex_1()
            .overflow_y_scroll()
            .p_3()
            .gap_3();
        let mut action = None;
        if let Some(draft) = b.draft() {
            bar = bar.child(shell::title(format!(
                "{}   ·   {}",
                draft.action.label(),
                draft.title
            )));
            body = body
                .child(draft.body.clone())
                .child(draft.conclusion.clone());
            for (name, input) in &draft.tasks {
                body = body.child(format!("{name}   ·   {}", input.item))
            }
            action = Some("继续编辑");
        } else if let Some(page) = b.page() {
            let doc = &page.document;
            bar = bar.child(shell::title(doc.title.clone()));
            let approved = b.data.approved.contains(&doc.key.id);
            if let Some(work) = &doc.project
                && approved
            {
                bar = bar.child(
                    Button::new("project-policy")
                        .small()
                        .outline()
                        .disabled(self.busy())
                        .label("需求策略")
                        .on_click(cx.listener(|v, _, w, cx| v.review_work(w, cx))),
                );
                body = body.child(
                    div()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child(format!(
                            "{}   ·   第 {} 轮   ·   {} 仓",
                            work.workflow.label(),
                            doc.round.unwrap_or_default(),
                            work.repositories.len()
                        )),
                );
                if let Some(c) = &work.closure {
                    for (name, value) in [
                        ("调查结论", &c.conclusion),
                        ("证据", &c.evidence),
                        ("未验证项", &c.remaining),
                    ] {
                        body = body.child(field(name, div().child(value.clone()), cx));
                    }
                } else if work.workflow == Workflow::Investigation {
                    action = Some("填写结论")
                } else if doc.state.as_deref() != Some("done")
                    && let Some(first) = work.repositories.first()
                {
                    let repo = first.repo.clone();
                    let release = repo.clone();
                    let new = doc.state.as_deref() == Some("new");
                    bar = bar
                        .child(
                            Button::new("task-tree")
                                .when(new, |b| b.primary())
                                .small()
                                .label("工作树")
                                .disabled(self.busy())
                                .on_click(cx.listener(move |v, _, w, cx| {
                                    v.plan_tree(repo.clone(), false, None, w, cx)
                                })),
                        )
                        .child(
                            Button::new("workflow-delivery")
                                .small()
                                .when(!new, |b| b.primary())
                                .label("验收与交付")
                                .disabled(self.busy())
                                .on_click(cx.listener(move |v, _, w, cx| {
                                    v.open_delivery(release.clone(), w, cx)
                                })),
                        );
                }
                if doc.state.as_deref() == Some("done")
                    && work.delivery.is_some()
                    && let Some(first) = work.repositories.first()
                {
                    let repo = first.repo.clone();
                    bar = bar.child(
                        Button::new("preview-round")
                            .small()
                            .primary()
                            .label("预览重开")
                            .disabled(self.busy())
                            .on_click(cx.listener(move |v, _, w, cx| {
                                v.plan_tree(repo.clone(), false, None, w, cx)
                            })),
                    );
                }
                for (i, round) in work.history.iter().enumerate() {
                    let record = round.clone();
                    body = body.child(
                        Button::new(("previous-round", i))
                            .small()
                            .outline()
                            .disabled(self.busy())
                            .label(format!("第 {} 轮 · 查看冻结原文与交付结果", record.round))
                            .on_click(
                                cx.listener(move |v, _, w, cx| v.open_prior(record.clone(), w, cx)),
                            ),
                    );
                }
                if let Some(flow) = &work.delivery {
                    for note in flow.log.iter().rev().take(12) {
                        body = body.child(div().text_xs().child(note.clone()))
                    }
                    for (repo, data) in &flow.repos {
                        if let Some(done) = &data.finish {
                            body = body.child(field(
                                "交付保留点",
                                div().child(format!(
                                    "{repo} · {} · {} · {}",
                                    done.branch,
                                    done.head.as_str(),
                                    done.reason
                                )),
                                cx,
                            ))
                        }
                    }
                }
                for item in &work.repositories {
                    body = body.child(field(
                        "仓库分工",
                        div().child(format!("{}   ·   {}", item.repo, item.item)),
                        cx,
                    ));
                }
            } else if doc.project.is_none()
                && doc.state.as_deref() == Some("new")
                && doc.round == Some(1)
            {
                action = Some("补充立项")
            } else {
                body = body.child(
                    div()
                        .text_color(cx.theme().danger)
                        .child("声明与证据不符 · 请核对主记录及确认收据"),
                );
            }
            body = body.child(self.relations(b, page, cx));
            body = body.child(
                div()
                    .border_t_1()
                    .border_color(cx.theme().border)
                    .pt_3()
                    .child(page.body().to_owned()),
            );
        } else {
            return panel
                .child(bar.child(shell::title("需求工作流")))
                .child(shell::empty(
                    "inbox",
                    "尚未选择需求",
                    "从左侧选择本区需求或新建。",
                    cx,
                ));
        }
        if let Some(label) = action {
            bar = bar.child(
                Button::new("current-work")
                    .small()
                    .primary()
                    .label(label)
                    .disabled(self.busy())
                    .on_click(cx.listener(|v, _, w, cx| v.edit_current(w, cx))),
            );
        }
        panel.child(bar).child(body)
    }

    /// 确认前显示目标、原文和实际仓策略。任何冲突都会使唯一写按钮失效。
    fn work_review(&self, b: &Board, review: &Review, window: &Window, cx: &Context<Self>) -> Div {
        let plan = match review {
            Review::Delivery(page) => return self.delivery_body(page, cx),
            Review::Trees(page) => return self.trees_body(b, page, window, cx),
            Review::Inspect(plan) => plan,
            Review::Decide(plan) => plan.policy(),
        };
        let mut bar = shell::toolbar(cx)
            .child(shell::title("本需求生效策略"))
            .child(
                Button::new("review-back")
                    .small()
                    .ghost()
                    .label("返回")
                    .disabled(self.busy())
                    .on_click(cx.listener(|v, _, w, cx| v.cancel(w, cx))),
            );
        let mut data = v_flex()
            .id("verify-work")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .p_2()
            .gap_2();
        if let Review::Decide(work) = review {
            let label = work.draft().action.label();
            bar = bar.child(
                Button::new("apply-work")
                    .primary()
                    .small()
                    .label(format!("确认{label}"))
                    .disabled(self.busy() || !work.allowed())
                    .on_click(cx.listener(|v, _, w, cx| v.publish_work(w, cx))),
            );
            let page = work.result();
            if let Some(project) = &page.document.project {
                data = data.child(div().px_2().child(format!(
                    "{}   ·   {}   ·   {} 仓",
                    page.document.title,
                    project.workflow.label(),
                    project.repositories.len()
                )));
                if let Some(c) = &project.closure {
                    data = data
                        .child(shell::field(8001, "结论", c.conclusion.clone(), cx))
                        .child(shell::field(8002, "证据", c.evidence.clone(), cx))
                        .child(shell::field(8003, "未验证项", c.remaining.clone(), cx));
                }
                for (i, assignment) in project.repositories.iter().enumerate() {
                    data = data.child(shell::field(
                        8100 + i,
                        &assignment.repo,
                        assignment.item.clone(),
                        cx,
                    ));
                }
            }
            data = data
                .child(shell::field(
                    8004,
                    "即将保存",
                    b.data.vault.root().join(&page.path).display().to_string(),
                    cx,
                ))
                .child(div().px_2().text_xs().child(page.body().to_owned()));
        }
        if plan.repositories().is_empty() {
            data = data.child(div().px_2().child("未选择仓库 · 只保存本区主记录"));
        }
        for (i, row) in plan.repositories().iter().enumerate() {
            let head = match &row.head {
                gitspace_domain::Head::Branch(s) => s.clone(),
                gitspace_domain::Head::Detached(s) => format!("游离 {s}"),
            };
            data = data.child(
                shell::row(("scope", i), b.repo == i, false, cx)
                    .flex_shrink_0()
                    .child(shell::text(
                        ("scope-repo", i),
                        format!("{}  ·  {head}", row.checkout.relative_path.display()),
                    ))
                    .child(shell::text(("scope-summary", i), policy::summary(row)))
                    .when(row.proposed.conflicted(), |r| {
                        r.child(div().text_color(cx.theme().danger).child("冲突"))
                    })
                    .on_click(cx.listener(move |v, _, _, cx| {
                        if let Some(b) = &mut v.board {
                            b.repo = i;
                            v.pinned = Some(true);
                            cx.notify()
                        }
                    })),
            );
        }
        let mut body = h_flex()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .h_full()
            .gap_2()
            .child(shell::panel(cx).flex_1().child(bar).child(data));
        if let Some(row) = plan.repositories().get(b.repo)
            && self.docked(window)
        {
            body = body.child(
                shell::panel(cx)
                    .w(px(282.))
                    .flex_shrink_0()
                    .child(shell::toolbar(cx).child(shell::title("配置来源")))
                    .child(policy::details(plan, b.repo, row, cx)),
            );
        }
        body
    }

    /// 与登记首页共用工作区快捷操作。进入分工时收起低频详情给窄屏正文留出空间。
    pub(in crate::preview) fn work_body(
        &self,
        b: &Board,
        window: &Window,
        cx: &Context<Self>,
    ) -> AnyElement {
        if let Some(p) = &b.changes {
            return self.changes_body(b, p, window, cx).into_any_element();
        }
        if let Some(Review::Delivery(p)) = &b.review {
            return self.delivery_body(p, cx).into_any_element();
        }
        let mut body = h_flex()
            .flex_1()
            .min_w_0()
            .h_full()
            .gap_2()
            .child(self.work_list(b, cx));
        if let Some(review) = &b.review {
            body = body.child(self.work_review(b, review, window, cx));
        } else if let Some(form) = &b.form {
            body = body.child(self.work_editor(form, cx));
        } else {
            body = body.child(self.work_reader(b, cx));
            if self.docked(window) {
                let mut details = v_flex()
                    .id("work-details")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .child(shell::field(
                        0,
                        "文档根",
                        b.data.vault.root().display().to_string(),
                        cx,
                    ));
                if let Some(page) = b.page() {
                    details = details
                        .child(shell::field(1, "需求 ID", page.document.key.id.clone(), cx))
                        .child(shell::field(
                            2,
                            "主记录",
                            page.path.display().to_string(),
                            cx,
                        ))
                        .child(shell::field(3, "Obsidian 双链", page.wiki(), cx));
                }
                if let Some(profile) = &self.session.profile {
                    details = details.child(shell::field(
                        4,
                        "客户目录",
                        profile.workspace.root.path.display().to_string(),
                        cx,
                    ));
                    if let Ok(db) = &self.registry {
                        details = details.child(shell::field(
                            5,
                            "可选发现配置",
                            db.settings_path(profile.workspace.key)
                                .display()
                                .to_string(),
                            cx,
                        ));
                    }
                    for (i, row) in profile.repositories.iter().enumerate() {
                        details = details.child(shell::field(
                            6 + i,
                            "已登记仓",
                            row.relative_path.display().to_string(),
                            cx,
                        ));
                    }
                }
                body = body.child(
                    shell::panel(cx)
                        .w(px(264.))
                        .flex_shrink_0()
                        .child(shell::toolbar(cx).child(shell::title("详情")))
                        .child(details),
                );
            }
        }
        body.into_any_element()
    }
}
