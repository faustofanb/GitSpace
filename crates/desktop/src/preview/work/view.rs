//! 需求工作台顶层布局路由（看板 vs 三栏工作台），以及立项表单与策略核对面板。
//! 进入审阅、证据中心或交付清理时保留左侧队列（支持 `⌘B` 折叠以给宽 Diff 留出空间）。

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
                        "简短概述 · 用于目录、工作树与分支 {slug}，留空按标题推导",
                        Input::new(&form.slug).small().disabled(busy),
                        cx,
                    ))
                    .child({
                        let mut tag_field = field(
                            "业务标签 · 逗号分隔（方便后续搜索与同业务需求关联）",
                            Input::new(&form.tags)
                                .small()
                                .cleanable(true)
                                .disabled(busy),
                            cx,
                        );
                        let existing_tags: Vec<(String, usize)> = self
                            .board
                            .as_ref()
                            .map(|b| b.available_tags().iter().take(12).cloned().collect())
                            .unwrap_or_default();
                        if !existing_tags.is_empty() {
                            let cur_val = form.tags.read(cx).value().to_string();
                            let mut chips = h_flex().flex_wrap().gap_1().pt_1();
                            for (ti, (tag, count)) in existing_tags.into_iter().enumerate() {
                                let active = cur_val
                                    .split([',', '，', ';', '；'])
                                    .any(|p| p.trim().eq_ignore_ascii_case(&tag));
                                let inp = form.tags.clone();
                                let t_toggle = tag.clone();
                                chips = chips.child(
                                    shell::pill(
                                        SharedString::from(format!("form-tag-chip-{ti}")),
                                        format!("{tag} {count}"),
                                        active,
                                    )
                                    .disabled(busy)
                                    .on_click(
                                        move |_, w, cx| {
                                            inp.update(cx, |state, cx| {
                                                let mut list =
                                                    gitspace_domain::documents::normalize_tags(
                                                        state
                                                            .value()
                                                            .split([',', '，', ';', '；'])
                                                            .map(str::to_owned),
                                                    );
                                                if let Some(pos) = list
                                                    .iter()
                                                    .position(|x| x.eq_ignore_ascii_case(&t_toggle))
                                                {
                                                    list.remove(pos);
                                                } else {
                                                    list.push(t_toggle.clone());
                                                }
                                                state.set_value(list.join(", "), w, cx);
                                            });
                                        },
                                    ),
                                );
                            }
                            tag_field = tag_field.child(chips);
                        }
                        tag_field
                    })
                    .child(field(
                        "原始诉求 · 可用 Markdown，标题由上方生成",
                        Textarea::new(&form.body).h(px(114.)).disabled(busy),
                        cx,
                    ));
            } else {
                body = body.child(shell::title(format!("采用原文   ·   {}", draft.title)));
            }
            if draft.source == ProposalSource::ExternalMcp {
                body = body.child(shell::badge(
                    "来源：外部 AI 草案（请人工核对后再确认立项）",
                    shell::Tone::Warning,
                    cx,
                ));
            }
            if !draft.rationale.trim().is_empty() {
                body = body.child(shell::field(90, "计划依据", draft.rationale.clone(), cx));
            }
            if !draft.uncertainties.is_empty() {
                body = body.child(shell::field(
                    91,
                    "待核实不确定项",
                    draft.uncertainties.join("；"),
                    cx,
                ));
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
        shell::pane(cx)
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
                        format!(
                            "{}  ·  {head}",
                            self.repo_display_name(&row.checkout.relative_path)
                        ),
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

    /// 渲染五层页签 2–5 的中栏内容（内嵌既有审阅/交付面板或轻量引导）。
    fn work_tab_center(&self, b: &Board, docked: bool, window: &Window, cx: &Context<Self>) -> Div {
        let header = self.work_header(b, cx);
        let body = match b.active_tab {
            WorkTab::Spec => self.work_spec_body(b, docked, cx).into_any_element(),
            WorkTab::Execution => {
                if let Some(p) = &b.changes {
                    self.changes_body(b, p, window, cx).into_any_element()
                } else if let Some(Review::Trees(p)) = &b.review {
                    self.trees_body(b, p, window, cx).into_any_element()
                } else {
                    self.execution_placeholder(b, cx).into_any_element()
                }
            }
            WorkTab::Evidence | WorkTab::Delivery => {
                if let Some(Review::Delivery(p)) = &b.review {
                    self.delivery_body(p, cx).into_any_element()
                } else {
                    self.delivery_placeholder(b, b.active_tab == WorkTab::Evidence, cx)
                        .into_any_element()
                }
            }
            WorkTab::Rounds => self.rounds_tab_body(b, cx).into_any_element(),
        };
        shell::pane(cx)
            .flex_1()
            .min_w_0()
            .h_full()
            .child(header)
            .child(body)
    }

    /// 渲染「执行与变更」页签在尚未打开具体工作树/审阅时的分工仓入口列表。
    fn execution_placeholder(&self, b: &Board, cx: &Context<Self>) -> Stateful<Div> {
        let mut wrap = v_flex()
            .id("work-exec-empty")
            .flex_1()
            .min_h_0()
            .p_4()
            .gap_3()
            .overflow_y_scroll();
        if let Some(page) = b.page()
            && let Some(proj) = &page.document.project
            && proj.workflow == Workflow::Development
            && !proj.repositories.is_empty()
        {
            wrap = wrap.child(
                div()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child("选择分工仓以核对/创建受管任务树或进入变更审阅（先只读调查，临近落笔再建树）："),
            );
            for (i, r) in proj.repositories.iter().enumerate() {
                let r1 = r.repo.clone();
                let r2 = r.repo.clone();
                wrap = wrap.child(
                    h_flex()
                        .gap_2()
                        .items_center()
                        .child(shell::badge(r.repo.clone(), shell::Tone::Primary, cx))
                        .child(div().flex_1().min_w_0().text_xs().child(r.item.clone()))
                        .child(
                            Button::new(("exec-tree-btn", i))
                                .small()
                                .outline()
                                .label("核对工作树")
                                .on_click(cx.listener(move |v, _, w, cx| {
                                    v.plan_tree(r1.clone(), false, None, w, cx);
                                })),
                        )
                        .child(
                            Button::new(("exec-chg-btn", i))
                                .small()
                                .primary()
                                .label("审阅变更")
                                .on_click(cx.listener(move |v, _, w, cx| {
                                    v.open_changes(r2.clone(), None, None, w, cx);
                                })),
                        ),
                );
            }
        } else {
            wrap = wrap.child(shell::empty(
                "git-branch",
                "当前需求尚未立项为受管研发交付",
                "轻量需求可在「规格与工作树」页直达活跃工作树的 Git/运维/终端，或补充立项以启用隔离工作树审阅。",
                cx,
            ));
        }
        wrap
    }

    /// 渲染「核验与证据 / 交付与清理」页签在尚未打开台账时的分工仓入口列表。
    fn delivery_placeholder(
        &self,
        b: &Board,
        is_evidence: bool,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        let mut wrap = v_flex()
            .id("work-deliv-empty")
            .flex_1()
            .min_h_0()
            .p_4()
            .gap_3()
            .overflow_y_scroll();
        if let Some(page) = b.page() {
            if let Some(proj) = &page.document.project
                && proj.workflow == Workflow::Development
                && let Some(first) = proj.repositories.first()
            {
                let repo = first.repo.clone();
                let tab = if is_evidence {
                    delivery::DeliveryViewTab::Validation
                } else {
                    delivery::DeliveryViewTab::Targets
                };
                wrap = wrap.child(
                    Button::new("open-deliv-panel")
                        .small()
                        .primary()
                        .label(if is_evidence {
                            "加载证据中心"
                        } else {
                            "加载交付与清理面板"
                        })
                        .on_click(cx.listener(move |v, _, w, cx| {
                            v.open_delivery_tab(repo.clone(), tab, w, cx);
                        })),
                );
            } else {
                wrap = wrap.child(shell::empty(
                    "shield-check",
                    if is_evidence {
                        "轻量需求未绑定受管自动核验收据"
                    } else {
                        "轻量需求未启用多目标交付矩阵"
                    },
                    "机器核验绿灯不能替代人工验收。如需受管门禁、双轨提交与收尾清理收据，请先补充立项。",
                    cx,
                ));
            }
        }
        wrap
    }

    /// 顶层需求工作台入口：支持 4 列状态看板与三栏工作台切换，审阅/交付期间保留左侧队列。
    pub(in crate::preview) fn work_body(
        &self,
        b: &Board,
        window: &Window,
        cx: &Context<Self>,
    ) -> AnyElement {
        if b.view_mode == WorkViewMode::Board {
            return self.work_kanban(b, cx).into_any_element();
        }
        let is_policy_or_decide = matches!(b.review, Some(Review::Inspect(_) | Review::Decide(_)));
        let docked = self.docked(window)
            && b.active_tab == WorkTab::Spec
            && b.form.is_none()
            && !is_policy_or_decide;

        let center = if is_policy_or_decide && let Some(review) = &b.review {
            self.work_review(b, review, window, cx)
        } else if let Some(form) = &b.form {
            self.work_editor(form, cx)
        } else {
            self.work_tab_center(b, docked, window, cx)
        };

        let mut group = h_resizable("work-columns").with_state(&b.panes);
        if !b.sidebar_collapsed {
            group = group.child(
                resizable_panel()
                    .size(px(278.))
                    .flex_grow_0()
                    .size_range(px(220.)..px(420.))
                    .child(self.work_list(b, cx)),
            );
        }
        group = group.child(
            resizable_panel()
                .size_range(px(360.)..Pixels::MAX)
                .child(center),
        );
        if docked {
            group = group.child(
                resizable_panel()
                    .size(px(304.))
                    .flex_grow_0()
                    .size_range(px(248.)..px(460.))
                    .child(self.work_inspector(b, cx)),
            );
        }
        shell::panel(cx)
            .flex_1()
            .w_full()
            .child(group)
            .into_any_element()
    }
}
