//! 证据中心（严格分离机器自动核验与人工验收）、双轨提交与多目标交付矩阵视图。

use super::*;
use gitspace_application::delivery::Row as Release;
use gitspace_domain::{delivery::GateStatus, history::Side};

/// 输入表单按钮。
fn ask(
    id: impl Into<ElementId>,
    label: &'static str,
    prompt: Prompt,
    busy: bool,
    cx: &Context<WorkspacePreview>,
) -> Button {
    Button::new(id)
        .small()
        .outline()
        .disabled(busy)
        .label(label)
        .on_click(cx.listener(move |v, _, w, cx| v.prompt_delivery(prompt.clone(), w, cx)))
}

/// 不需要额外输入的动作仍须打开审批。
fn act(
    id: impl Into<ElementId>,
    label: &'static str,
    event: Event,
    busy: bool,
    cx: &Context<WorkspacePreview>,
) -> Button {
    Button::new(id)
        .small()
        .outline()
        .disabled(busy)
        .label(label)
        .on_click(cx.listener(move |v, _, w, cx| v.plan_delivery(event.clone(), w, cx)))
}

impl WorkspacePreview {
    /// 内嵌在三栏工作台中栏的证据中心与交付清理面板（保留左侧队列，支持 `⌘B` 宽视图）。
    pub(in crate::preview::work) fn delivery_body(&self, p: &Panel, cx: &Context<Self>) -> Div {
        let busy = self.busy();
        let repo = p.repo.clone();
        let head = shell::toolbar(cx)
            .child(shell::title(if p.tab == Tab::Validation {
                "证据中心"
            } else {
                "交付与清理"
            }))
            .when(self.verification.is_some(), |bar| {
                bar.child(
                    Button::new("cancel-validation")
                        .small()
                        .outline()
                        .label("中止")
                        .on_click(cx.listener(|v, _, _, _| {
                            if let Some(port) = &v.verification {
                                port.cancel()
                            }
                        })),
                )
            })
            .child(
                shell::tool("refresh-flow", "refresh-cw", "重新核对工作树和目标")
                    .disabled(busy)
                    .on_click(cx.listener(move |v, _, w, cx| v.open_delivery(repo.clone(), w, cx))),
            )
            .child(
                Button::new("close-flow")
                    .small()
                    .ghost()
                    .disabled(busy)
                    .label("返回")
                    .on_click(cx.listener(|v, _, w, cx| v.cancel(w, cx))),
            );

        let mut body = v_flex()
            .id("flow-scroll")
            .flex_1()
            .min_h_0()
            .p_3()
            .gap_3()
            .overflow_y_scroll();
        match &p.data {
            Data::Resume(id) => {
                let id = *id;
                shell::panel(cx)
                    .flex_1()
                    .child(head)
                    .child(shell::field(
                        0,
                        "待补写",
                        format!("操作 {id} 已回读。本次只补写同一主记录。"),
                        cx,
                    ))
                    .child(
                        Button::new("resume-flow")
                            .small()
                            .primary()
                            .disabled(busy)
                            .label("确认仅补写记录")
                            .on_click(cx.listener(move |v, _, w, cx| {
                                v.apply_delivery(Apply::Resume(id), w, cx)
                            })),
                    )
            }
            Data::Ready(board) => {
                // 紧凑单行分仓切换条，避免再次吞噬水平宽度。
                let mut repo_tabs = h_flex()
                    .w_full()
                    .flex_wrap()
                    .items_center()
                    .gap_1()
                    .px_3()
                    .py_1p5()
                    .border_b_1()
                    .border_color(cx.theme().border.opacity(0.55));
                for (i, (name, r)) in board.rows.iter().enumerate() {
                    let active = name == &p.repo;
                    let hint = if let Some(done) = &r.ledger.finish {
                        if done.removed {
                            "已移除"
                        } else {
                            "已保留"
                        }
                    } else if r.passed() {
                        "已通过"
                    } else if !r.blockers.is_empty() {
                        "需复审"
                    } else if r.valid() {
                        "验收中"
                    } else {
                        "待送验"
                    };
                    let repo_pick = name.clone();
                    repo_tabs = repo_tabs.child(
                        Button::new(("release-row", i))
                            .xsmall()
                            .when(active, |btn| btn.primary())
                            .when(!active, |btn| btn.outline())
                            .disabled(busy)
                            .label(format!("{name} · {hint}"))
                            .on_click(cx.listener(move |v, _, w, cx| {
                                if let Some(Review::Delivery(p)) =
                                    v.board.as_mut().and_then(|b| b.review.as_mut())
                                {
                                    p.repo = repo_pick.clone();
                                    p.execution.clear();
                                    p.filter = None;
                                    cx.notify();
                                }
                                w.focus(&v.focus, cx);
                            })),
                    );
                }

                let Some(r) = board.rows.get(&p.repo) else {
                    return shell::panel(cx).flex_1().child(head).child(repo_tabs);
                };

                let mut sub_bar = h_flex()
                    .w_full()
                    .items_center()
                    .gap_1()
                    .px_3()
                    .py_1p5()
                    .border_b_1()
                    .border_color(cx.theme().border.opacity(0.55));
                for (id, label, tab) in [
                    ("proof", "证据中心", Tab::Validation),
                    ("tracks", "分轨提交", Tab::Commit),
                    ("targets", "多目标矩阵与清理", Tab::Targets),
                ] {
                    sub_bar = sub_bar.child(
                        shell::pill(id, label.into(), p.tab == tab)
                            .disabled(busy)
                            .on_click(cx.listener(move |v, _, _, cx| {
                                if let Some(b) = &mut v.board {
                                    b.active_tab = if tab == Tab::Validation {
                                        WorkTab::Evidence
                                    } else {
                                        WorkTab::Delivery
                                    };
                                    if let Some(Review::Delivery(p)) = &mut b.review {
                                        p.tab = tab;
                                        p.filter = None;
                                    }
                                    cx.notify();
                                }
                            })),
                    );
                }
                if r.ledger.finish.is_none() {
                    let repo_rev = p.repo.clone();
                    sub_bar = sub_bar.child(div().flex_1()).child(
                        Button::new("flow-review")
                            .xsmall()
                            .ghost()
                            .disabled(busy)
                            .label("审阅变更")
                            .on_click(cx.listener(move |v, _, w, cx| {
                                v.open_changes(repo_rev.clone(), None, None, w, cx)
                            })),
                    );
                }

                body = body.child(
                    h_flex()
                        .w_full()
                        .flex_wrap()
                        .gap_2()
                        .items_center()
                        .px_2p5()
                        .py_1p5()
                        .rounded(px(7.))
                        .border_1()
                        .border_color(cx.theme().border.opacity(0.7))
                        .bg(shell::elevated_bg(cx))
                        .child(shell::badge(
                            r.tree.branch.clone(),
                            shell::Tone::Primary,
                            cx,
                        ))
                        .child(
                            div()
                                .text_xs()
                                .font_family(cx.theme().mono_font_family.clone())
                                .text_color(cx.theme().muted_foreground)
                                .child(format!(
                                    "{} → {}",
                                    r.tree.base.short(),
                                    r.actual.head.short()
                                )),
                        ),
                );
                if let Some(done) = &r.ledger.finish {
                    body = body.child(shell::field(1, "清理结果", done.reason.clone(), cx));
                }
                for block in &r.blockers {
                    body = body.child(shell::feedback(format!("阻因：{}", block), true, cx));
                }
                if !p.execution.is_empty() {
                    body = body.child(shell::field(45, "本次执行", p.execution.join(" · "), cx));
                }
                let read_only = busy || r.ledger.finish.is_some();
                let show_dod = self.board.as_ref().is_some_and(|b| b.show_dod_details);
                let summary = self.board.as_ref().and_then(|b| b.summary(&board.key.id));
                let vault = self.board.as_ref().map(|b| b.vault().clone());

                body = body.child(match p.tab {
                    Tab::Validation => {
                        evidence_center(board, &p.repo, r, summary, vault, show_dod, read_only, cx)
                    }
                    Tab::Commit => commits(r, read_only, cx),
                    Tab::Targets => matrix(p, r, read_only, cx),
                });

                v_flex()
                    .flex_1()
                    .min_w_0()
                    .min_h_0()
                    .h_full()
                    .child(head)
                    .child(repo_tabs)
                    .child(sub_bar)
                    .child(body)
            }
        }
    }
}

/// 严格两栏证据中心：左栏机器自动核验 + 未覆盖范围警示；右栏人工验收签认 + 保护；底部可折 DoD 清单。
#[allow(clippy::too_many_arguments)]
fn evidence_center(
    board: &flow::Board,
    repo_name: &str,
    r: &Release,
    summary: Option<&RequirementSummary>,
    vault: Option<LocalVault>,
    show_dod: bool,
    locked: bool,
    cx: &Context<WorkspacePreview>,
) -> Div {
    let mut wrap = v_flex().w_full().gap_3().flex_shrink_0();
    let rule = match r.rules.validation.as_str() {
        "human" => "仅需人工验收",
        "tests" => "仅需正数测试通过",
        "both" => "正数测试通过 + 人工验收（二者缺一不可）",
        _ => "未配置有效规则，已暂停",
    };
    let disabled = locked || !r.valid();

    // 显性语义护栏与状态动作条
    let top_actions = match board.state.as_str() {
        "new" => h_flex()
            .gap_2()
            .flex_wrap()
            .child(act("begin", "确认各仓准备完毕", Event::Start, locked, cx).primary()),
        "active" => h_flex()
            .gap_2()
            .flex_wrap()
            .child(act("submit", "核对各仓并送验", Event::Submit, locked, cx).primary()),
        _ => h_flex().gap_2().flex_wrap().child(
            div()
                .text_xs()
                .text_color(cx.theme().muted_foreground)
                .child(format!("验收策略：{rule}  ·  输入快照：{}", r.input)),
        ),
    };
    wrap = wrap.child(top_actions);
    if board.state == "review" && !r.valid() {
        wrap = wrap.child(shell::feedback(
            "代码、输入或审阅已变化，既有证据已失效，请打回本仓并重新送验。".into(),
            true,
            cx,
        ));
    }

    // ---- 左栏：机器自动核验 ----
    let mut machine = v_flex()
        .flex_1()
        .min_w(px(280.))
        .rounded(px(8.))
        .border_1()
        .border_color(crate::themes::elevated_border(cx))
        .bg(shell::elevated_bg(cx))
        .overflow_hidden()
        .child(shell::section_header(
            "机器自动核验（编译 / 测试 / CI）",
            None,
            cx,
        ));

    let mut m_body = v_flex().p_3().gap_2();
    if board.state == "review" {
        m_body = m_body.child(
            h_flex()
                .gap_1p5()
                .flex_wrap()
                .child(ask(
                    "tests-ok",
                    "录入测试结果",
                    ResultKind::Tests(0).into(),
                    disabled,
                    cx,
                ))
                .child(ask(
                    "built",
                    "仅编译通过",
                    ResultKind::Built.into(),
                    disabled,
                    cx,
                ))
                .child(ask(
                    "skip",
                    "标记未运行",
                    ResultKind::Skipped.into(),
                    disabled,
                    cx,
                )),
        );
    }

    // `job.*` 检查项
    if r.validation.checks.is_empty() {
        m_body = m_body.child(
            div()
                .text_xs()
                .text_color(cx.theme().muted_foreground)
                .child("当前策略未绑定 job.* 自动核验检查项。"),
        );
    } else {
        for (i, (key, check)) in r.validation.checks.iter().enumerate() {
            let mut row = h_flex()
                .gap_1p5()
                .flex_wrap()
                .items_center()
                .child(shell::badge(key.clone(), shell::Tone::Neutral, cx))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_xs()
                        .child(check.description.clone()),
                );
            if let Some(name) = key.strip_prefix("job.")
                && board.state == "review"
            {
                let name = name.to_string();
                row = row.child(
                    Button::new(("run-verify", i))
                        .xsmall()
                        .outline()
                        .label("预览运行")
                        .disabled(disabled)
                        .on_click(
                            cx.listener(move |v, _, w, cx| v.preview_verification(&name, w, cx)),
                        ),
                );
                if let Some((id, _)) = check.execution {
                    let used = r.ledger.evidence.iter().any(|e| {
                        e.execution
                            .as_ref()
                            .is_some_and(|(k, u)| k == key && *u == id)
                    });
                    row = row.child(act(
                        ("adopt", i),
                        if used { "已采用" } else { "采用收据" },
                        Event::Adopt(key.clone(), id),
                        disabled || used,
                        cx,
                    ));
                }
            }
            m_body = m_body.child(row);
        }
    }

    // 关联 CI/CD 运行结果
    if let Some(s) = summary {
        let repo_cicd: Vec<&CicdLinkSummary> = s
            .latest_cicd
            .iter()
            .filter(|c| c.repo_rel == repo_name)
            .collect();
        if !repo_cicd.is_empty() {
            m_body = m_body.child(
                v_flex()
                    .gap_1()
                    .pt_2()
                    .border_t_1()
                    .border_color(cx.theme().border.opacity(0.5))
                    .child(
                        div()
                            .text_xs()
                            .font_weight(FontWeight::MEDIUM)
                            .child("关联 CI/CD 记录"),
                    )
                    .children(repo_cicd.into_iter().map(|c| {
                        h_flex()
                            .gap_1p5()
                            .items_center()
                            .child(shell::badge(
                                if c.passed {
                                    "通过"
                                } else if c.cancelled {
                                    "取消"
                                } else {
                                    "失败"
                                },
                                if c.passed {
                                    shell::Tone::Success
                                } else if c.cancelled {
                                    shell::Tone::Neutral
                                } else {
                                    shell::Tone::Danger
                                },
                                cx,
                            ))
                            .child(
                                div()
                                    .text_xs()
                                    .child(format!("{} · {}", c.env_name, c.branch)),
                            )
                    })),
            );
        }
    }

    // 显性「未覆盖范围」警示框（杜绝编译通过误当验收通过）
    let mut uncovered: Vec<String> = Vec::new();
    for remote in [false, true] {
        let missing = r.validation.missing(&r.rules, remote);
        if !missing.is_empty() {
            uncovered.push(format!(
                "{}：{}",
                if remote {
                    "结案前待核实"
                } else {
                    "验收前待核实"
                },
                missing.join("、")
            ));
        }
    }
    for suite in &r.validation.history {
        uncovered.push(format!(
            "第 {} 轮历史测试需重验（{}）",
            suite.round,
            suite.issue.as_deref().unwrap_or("历史不可代替本轮")
        ));
    }
    for e in r.ledger.evidence.iter().rev() {
        if matches!(
            e.kind,
            ResultKind::Built | ResultKind::Skipped | ResultKind::Tests(0)
        ) {
            uncovered.push(format!("{}：{}", e.kind.label(), e.detail));
        }
    }
    if uncovered.is_empty() && !r.passed() {
        uncovered.push("尚未记录有效正数测试通过或人工独立验收签认。".into());
    }
    if !uncovered.is_empty() {
        m_body = m_body.child(
            v_flex()
                .w_full()
                .p_2p5()
                .gap_1()
                .rounded(px(6.))
                .border_1()
                .border_color(cx.theme().warning.opacity(0.45))
                .bg(cx.theme().warning.opacity(0.08))
                .child(
                    div()
                        .text_xs()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(cx.theme().warning)
                        .child("未覆盖范围警示（不可放行项）"),
                )
                .children(uncovered.into_iter().take(6).map(|line| {
                    div()
                        .text_xs()
                        .whitespace_normal()
                        .child(format!("· {line}"))
                })),
        );
    }
    machine = machine.child(m_body);

    // ---- 右栏：人工验收与保护 ----
    let mut human = v_flex()
        .flex_1()
        .min_w(px(280.))
        .rounded(px(8.))
        .border_1()
        .border_color(crate::themes::elevated_border(cx))
        .bg(shell::elevated_bg(cx))
        .overflow_hidden()
        .child(shell::section_header(
            "人工验收与保护（独立于机器核验）",
            None,
            cx,
        ));

    let mut h_body = v_flex()
        .p_3()
        .gap_2p5()
        .child(shell::dialog_notice(
            "shield-check",
            "编译通过、静态检查通过或测试绿灯绝不等同人工验收通过；结案须由人工独立核实并签认。",
            shell::Tone::Neutral,
            cx,
        ))
        .child(shell::field(110, "生效验证策略", rule.into(), cx));
    if !r.rules.environment.is_empty() {
        h_body = h_body.child(shell::field(
            112,
            "环境标识",
            r.rules.environment.clone(),
            cx,
        ));
    }
    if board.state == "review" {
        h_body = h_body.child(
            h_flex()
                .gap_1p5()
                .flex_wrap()
                .child(
                    ask(
                        "human-ok",
                        "人工验收通过",
                        Prompt::Evidence(ResultKind::Human),
                        disabled,
                        cx,
                    )
                    .primary(),
                )
                .child(ask(
                    "failed",
                    "打回返工",
                    Prompt::Evidence(ResultKind::Failed),
                    locked,
                    cx,
                )),
        );
    }
    if let Some(vault_ok) = vault {
        let rid = board.key.id.clone();
        h_body = h_body.child(
            Button::new("ev-attach-screenshot")
                .xsmall()
                .outline()
                .icon(shell::icon("image").size(px(12.)))
                .label("附加截图 / 验收附件")
                .on_click(cx.listener(move |v, _, w, cx| {
                    v.open_attach_original_dialog(vault_ok.clone(), rid.clone(), w, cx);
                })),
        );
    }
    human = human.child(h_body);

    wrap = wrap.child(
        h_flex()
            .w_full()
            .flex_wrap()
            .items_start()
            .gap_3()
            .child(machine)
            .child(human),
    );

    // ---- 底部可折叠 DoD 门禁清单与历史证据哈希 ----
    let dod_section = v_flex()
        .w_full()
        .rounded(px(8.))
        .border_1()
        .border_color(crate::themes::elevated_border(cx))
        .bg(shell::elevated_bg(cx))
        .overflow_hidden()
        .child(
            h_flex()
                .id("dod-details-toggle")
                .w_full()
                .px_3()
                .py_2()
                .items_center()
                .justify_between()
                .cursor_pointer()
                .child(
                    div()
                        .text_xs()
                        .font_weight(FontWeight::MEDIUM)
                        .child(format!(
                            "DoD 门禁清单与历史证据明细（{} 条证据）",
                            r.ledger.evidence.len()
                        )),
                )
                .child(
                    shell::icon(if show_dod {
                        "chevron-down"
                    } else {
                        "chevron-right"
                    })
                    .size(px(12.)),
                )
                .on_click(cx.listener(|v, _, _, cx| {
                    if let Some(b) = &mut v.board {
                        b.show_dod_details = !b.show_dod_details;
                        cx.notify();
                    }
                })),
        );
    let mut dod_box = dod_section;
    if show_dod {
        let mut details = v_flex().p_3().gap_1p5();
        if let Some(s) = summary {
            for item in &s.dod.items {
                let tone = match item.status {
                    GateStatus::Pass => shell::Tone::Success,
                    GateStatus::Block => shell::Tone::Danger,
                    GateStatus::Warn => shell::Tone::Warning,
                    GateStatus::Unknown | GateStatus::NotApplicable => shell::Tone::Neutral,
                };
                details = details.child(
                    h_flex()
                        .gap_2()
                        .items_center()
                        .child(shell::badge(item.status.label(), tone, cx))
                        .child(
                            div()
                                .text_xs()
                                .font_weight(FontWeight::MEDIUM)
                                .child(item.label.clone()),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .text_xs()
                                .text_color(cx.theme().muted_foreground)
                                .child(item.detail.clone()),
                        ),
                );
            }
        }
        for (i, e) in r.ledger.evidence.iter().rev().enumerate() {
            let current = r.valid()
                && Some(e.attempt) == r.ledger.attempt
                && e.input == r.input
                && e.execution
                    .as_ref()
                    .is_none_or(|(key, id)| r.validation.import(key, *id).is_ok());
            details = details.child(shell::field(
                120 + i,
                if current {
                    "当前证据"
                } else {
                    "历史证据"
                },
                format!("{} · {} · {}", e.kind.label(), e.detail, e.input),
                cx,
            ));
        }
        dod_box = dod_box.child(details);
    }
    wrap.child(dod_box)
}

impl From<ResultKind> for Prompt {
    fn from(kind: ResultKind) -> Self {
        Self::Evidence(kind)
    }
}

/// 业务和测试按路径预分组，外部对象与本应用创建的来源逐笔展示。
fn commits(r: &Release, locked: bool, cx: &Context<WorkspacePreview>) -> Div {
    let mut content = v_flex().flex_shrink_0().gap_2();
    let disabled = locked || !r.passed();
    let files = r
        .changes
        .iter()
        .filter(|f| f.side == Side::Index)
        .collect::<Vec<_>>();
    for (i, file) in files.iter().enumerate() {
        let label = r.rules.track(&file.path).map_or("待分离", Track::label);
        content = content.child(shell::field(
            i + 200,
            label,
            crate::preview::git::change_text(file),
            cx,
        ));
    }
    if !files.is_empty() {
        let mut bar = h_flex().gap_2();
        for (id, label, track) in [
            ("business-commit", "提交业务", Track::Business),
            ("test-commit", "提交测试", Track::Tests),
        ] {
            if files.iter().any(|c| r.rules.track(&c.path) == Some(track)) {
                bar = bar.child(ask(
                    id,
                    label,
                    Prompt::Commit(track),
                    disabled || !r.rules.commit,
                    cx,
                ));
            }
        }
        content = content.child(bar).child(shell::field(
            190,
            "测试校验",
            format!(
                "{}(范围) · 正文须含「{}」",
                r.rules.test_type, r.rules.test_body
            ),
            cx,
        ));
    }
    if files.is_empty() && r.actual.sources.is_empty() {
        return content.child(shell::empty(
            "inbox",
            "暂无来源",
            "按需审阅并暂存当前需求的改动。",
            cx,
        ));
    }
    for (i, c) in r.actual.sources.iter().enumerate() {
        let source = r.ledger.source(&c.oid);
        let label = source.map_or("待对账", |s| s.track.label());
        content = content.child(shell::field(
            500 + i,
            label,
            format!("{} · {}\n{:?}", c.oid.as_str(), c.message, c.paths),
            cx,
        ));
        if let Some(source) = source {
            content = content.child(div().text_xs().child(source.reason.clone()));
            if c.oid == r.actual.head && source.owned {
                content = content.child(act(
                    ("undo", i),
                    "软撤回未共享提交",
                    Event::Undo(c.oid.clone()),
                    disabled || r.actual.shared || !files.is_empty(),
                    cx,
                ));
            }
        } else {
            let mut bar = h_flex().gap_2();
            match r.rules.classify(&c.paths, &c.message) {
                Ok(track) => {
                    bar = bar.child(ask(
                        ("account", i),
                        track.label(),
                        Prompt::Account(c.oid.clone(), track),
                        disabled,
                        cx,
                    ))
                }
                Err(reason) => {
                    content =
                        content.child(div().text_xs().text_color(cx.theme().danger).child(reason))
                }
            }
            content = content.child(bar.child(ask(
                ("exclude", i),
                "核对非本轮来源",
                Prompt::Account(c.oid.clone(), Track::Foreign),
                disabled,
                cx,
            )));
        }
    }
    content
}

/// 对齐的多目标交付矩阵表与安全清理区。
fn matrix(p: &Panel, r: &Release, locked: bool, cx: &Context<WorkspacePreview>) -> Div {
    let disabled = locked || !r.passed();
    let mut content = v_flex().flex_shrink_0().gap_3().child(
        h_flex()
            .gap_2()
            .flex_wrap()
            .child(ask(
                "add-existing",
                "增加已有目标",
                Prompt::Target(false),
                disabled,
                cx,
            ))
            .child(ask(
                "add-new",
                "从起点建发布线",
                Prompt::Target(true),
                disabled,
                cx,
            ))
            .when(
                r.ledger.targets.is_empty() && r.ledger.local_only.is_none(),
                |d| d.child(ask("local-only", "仅本地交付", Prompt::Local, disabled, cx)),
            ),
    );
    if let Some(reason) = &r.ledger.local_only {
        content = content.child(shell::field(290, "仅本地交付依据", reason.clone(), cx));
    }

    if !r.ledger.targets.is_empty() {
        // 表头行：目标分支 | 检出态 | 已核实 | 待合入 | 已排除 | 待判 | 冲突
        let mut table = v_flex()
            .w_full()
            .rounded(px(8.))
            .border_1()
            .border_color(crate::themes::elevated_border(cx))
            .bg(shell::elevated_bg(cx))
            .overflow_hidden()
            .child(
                h_flex()
                    .w_full()
                    .px_3()
                    .py_1p5()
                    .gap_2()
                    .items_center()
                    .bg(cx.theme().muted.opacity(0.28))
                    .border_b_1()
                    .border_color(cx.theme().border.opacity(0.6))
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(120.))
                            .text_xs()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child("目标分支"),
                    )
                    .child(
                        div()
                            .w(px(88.))
                            .text_xs()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child("检出态"),
                    )
                    .children(
                        ["已核实", "待合入", "已排除", "待判", "冲突"]
                            .into_iter()
                            .map(|h| {
                                div()
                                    .w(px(58.))
                                    .text_center()
                                    .text_xs()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child(h)
                            }),
                    ),
            );

        for (i, (name, _t)) in r.ledger.targets.iter().enumerate() {
            let Some(dest) = r.actual.destinations.get(name) else {
                continue;
            };
            let place = if dest.occupied {
                "他树占用"
            } else if dest.mounted {
                "主检出"
            } else {
                "未检出"
            };
            let tip = dest.tip.as_ref().map_or("未创建", Oid::short);
            let mut row = h_flex()
                .w_full()
                .px_3()
                .py_1p5()
                .gap_2()
                .items_center()
                .when(i > 0, |el| {
                    el.border_t_1()
                        .border_color(cx.theme().border.opacity(0.45))
                })
                .child(
                    div()
                        .flex_1()
                        .min_w(px(120.))
                        .truncate()
                        .text_xs()
                        .font_family(cx.theme().mono_font_family.clone())
                        .child(format!("{name} ({tip})")),
                )
                .child(div().w(px(88.)).child(shell::badge(
                    place,
                    if dest.mounted && !dest.occupied {
                        shell::Tone::Success
                    } else {
                        shell::Tone::Warning
                    },
                    cx,
                )));
            for (j, status) in [
                Status::Applied,
                Status::Pending,
                Status::Excluded,
                Status::Unknown,
                Status::Conflict,
            ]
            .into_iter()
            .enumerate()
            {
                let count = r
                    .actual
                    .sources
                    .iter()
                    .filter(|c| r.status(name, &c.oid) == status)
                    .count();
                let choice = (name.clone(), status);
                let active = p.filter.as_ref() == Some(&choice);
                row = row.child(
                    div().w(px(58.)).flex().justify_center().child(
                        Button::new(("target-count", i * 5 + j))
                            .xsmall()
                            .when(active, |b| b.primary())
                            .when(!active, |b| b.ghost())
                            .disabled(count == 0)
                            .label(format!("{count}"))
                            .on_click(cx.listener(move |v, _, _, cx| {
                                if let Some(Review::Delivery(p)) =
                                    v.board.as_mut().and_then(|b| b.review.as_mut())
                                {
                                    p.filter = (!active).then(|| choice.clone());
                                    cx.notify()
                                }
                            })),
                    ),
                );
            }
            table = table.child(row);
        }
        content = content.child(table);
    }

    // 目标展开明细与冲突三方
    for (i, (name, t)) in r.ledger.targets.iter().enumerate() {
        let Some(dest) = r.actual.destinations.get(name) else {
            continue;
        };
        if let Some((target, filter)) = &p.filter
            && target == name
        {
            for (j, c) in r
                .actual
                .sources
                .iter()
                .enumerate()
                .filter(|(_, c)| r.status(name, &c.oid) == *filter)
            {
                let info = t
                    .results
                    .iter()
                    .find(|m| m.source == c.oid)
                    .map(|m| {
                        format!(
                            "{} · {} · 复核 {}",
                            m.applied.as_ref().map_or("排除", Oid::as_str),
                            m.reason,
                            m.at
                        )
                    })
                    .or_else(|| r.ledger.source(&c.oid).map(|s| s.reason.clone()))
                    .unwrap_or_else(|| "请先对账".into());
                let identical = dest.exact.contains(&c.oid);
                let reachable = dest.contains.contains(&c.oid);
                content = content.child(shell::field(
                    1200 + j,
                    filter.label(),
                    format!(
                        "{} · {}\n{} · 可达 {} · 路径内容相同 {}",
                        c.oid.as_str(),
                        c.message,
                        info,
                        reachable,
                        identical
                    ),
                    cx,
                ));
                if *filter == Status::Pending && !identical && !reachable {
                    content = content.child(act(
                        ("pick", j),
                        "优选到此目标",
                        Event::Pick(name.clone(), c.oid.clone()),
                        disabled || !dest.mounted,
                        cx,
                    ))
                } else if matches!(filter, Status::Pending | Status::Unknown) && identical {
                    content = content.child(ask(
                        ("verify", j),
                        "核实现有内容",
                        Prompt::Verify(name.clone(), c.oid.clone()),
                        disabled,
                        cx,
                    ));
                }
            }
        }
        if let Some(conflict) = &t.conflict {
            content = content.child(shell::feedback(
                format!(
                    "优选 {} 暂停 · {}",
                    conflict.source.short(),
                    conflict.operation
                ),
                true,
                cx,
            ));
            for (j, file) in dest.conflicts.iter().enumerate() {
                content = content.child(div().text_sm().child(file.path.display().to_string()));
                let mut sides = h_flex().gap_2().items_start();
                for (k, side) in file.sides.iter().enumerate() {
                    let title = ["共同基线", "当前目标", "优选来源"][k];
                    let text = side.as_ref().map_or_else(
                        || "缺失侧".into(),
                        |(id, text)| format!("{}\n{text}", id.short()),
                    );
                    sides = sides.child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .child(shell::title(title))
                            .child(
                                div()
                                    .id(("merge-side", i * 100000 + j * 3 + k))
                                    .w_full()
                                    .min_w_0()
                                    .max_h(px(220.))
                                    .overflow_y_scroll()
                                    .overflow_x_hidden()
                                    .whitespace_normal()
                                    .text_xs()
                                    .font_family(cx.theme().mono_font_family.clone())
                                    .child(text),
                            ),
                    );
                }
                let mut bar = h_flex().gap_2();
                for (k, (label, choice)) in [
                    ("采用目标", Choice::Ours),
                    ("采用来源", Choice::Theirs),
                    ("暂存手工解决结果", Choice::Edited),
                ]
                .into_iter()
                .enumerate()
                {
                    bar = bar.child(act(
                        ("resolve", i * 100000 + j * 3 + k),
                        label,
                        Event::Resolve(name.clone(), file.path.clone(), choice),
                        locked,
                        cx,
                    ));
                }
                content = content.child(sides).child(bar);
            }
            content = content.child(
                h_flex()
                    .gap_2()
                    .child(act(
                        ("continue", i),
                        "继续优选",
                        Event::Continue(name.clone()),
                        disabled || !dest.conflicts.is_empty(),
                        cx,
                    ))
                    .child(act(
                        ("abort", i),
                        "中止本次",
                        Event::Abort(name.clone()),
                        locked,
                        cx,
                    )),
            );
        }
    }

    // 收尾安全清理区
    let mut cleanup = v_flex()
        .w_full()
        .p_3()
        .gap_2()
        .rounded(px(8.))
        .border_1()
        .border_color(crate::themes::elevated_border(cx))
        .bg(shell::elevated_bg(cx))
        .child(
            div()
                .text_xs()
                .font_weight(FontWeight::SEMIBOLD)
                .child("工作树安全收尾（保留本地分支与证据）"),
        );
    if r.actual.ignored {
        cleanup = cleanup.child(shell::feedback(
            "检测到被忽略的本地材料文件，已阻止删树；请先确认备份或选择保留工作树。".into(),
            true,
            cx,
        ));
    } else {
        cleanup = cleanup.child(
            div()
                .text_xs()
                .text_color(cx.theme().muted_foreground)
                .child("清理前会再次校验服务/终端已退出、无未提交改动及无忽略材料；删树绝不删除本地分支。"),
        );
    }
    cleanup = cleanup.child(
        h_flex()
            .gap_2()
            .when(
                matches!(r.rules.cleanup.as_str(), "retain" | "retain_or_remove"),
                |bar| {
                    bar.child(ask(
                        "keep-tree",
                        "保留工作树",
                        Prompt::Finish(false),
                        disabled,
                        cx,
                    ))
                },
            )
            .when(
                matches!(r.rules.cleanup.as_str(), "remove" | "retain_or_remove"),
                |bar| {
                    bar.child(ask(
                        "remove-tree",
                        "删树保分支",
                        Prompt::Finish(true),
                        disabled || r.actual.ignored,
                        cx,
                    ))
                },
            ),
    );
    content.child(cleanup)
}
