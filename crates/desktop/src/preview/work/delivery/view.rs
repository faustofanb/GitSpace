//! 窄栏按仓切换，目标计数直接过滤下方逐笔明细。
use super::*;
use gitspace_application::delivery::Row as Release;
use gitspace_domain::history::Side;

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
    /// 交付仓和验证状态始终在左栏，切仓不改变当前阶段。
    pub(in crate::preview::work) fn delivery_body(&self, p: &Panel, cx: &Context<Self>) -> Div {
        let busy = self.busy();
        let repo = p.repo.clone();
        let head = shell::toolbar(cx)
            .child(shell::title("验收与交付"))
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
            .gap_2()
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
                let mut rows = v_flex()
                    .id("delivery-rows")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .p_1();
                for (i, (name, r)) in board.rows.iter().enumerate() {
                    let active = name == &p.repo;
                    let hint = if let Some(done) = &r.ledger.finish {
                        if done.removed {
                            "已移除"
                        } else {
                            "已保留"
                        }
                    } else if r.passed() {
                        "验收通过"
                    } else if !r.blockers.is_empty() {
                        "需复审"
                    } else if r.valid() {
                        "验收中"
                    } else {
                        "待送验"
                    };
                    let repo = name.clone();
                    rows = rows.child(
                        shell::row(("release-row", i), active, false, cx)
                            .flex_shrink_0()
                            .child(shell::text(("release-name", i), repo.clone()))
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(cx.theme().muted_foreground)
                                    .child(hint),
                            )
                            .when(!busy && !active, |row| {
                                row.on_click(cx.listener(move |v, _, w, cx| {
                                    if let Some(Review::Delivery(p)) =
                                        v.board.as_mut().and_then(|b| b.review.as_mut())
                                    {
                                        p.repo = repo.clone();
                                        p.execution.clear();
                                        p.filter = None;
                                        cx.notify()
                                    }
                                    w.focus(&v.focus, cx);
                                }))
                            }),
                    );
                }
                let nav = shell::panel(cx)
                    .w(px(226.))
                    .flex_shrink_0()
                    .child(head)
                    .child(rows);
                let Some(r) = board.rows.get(&p.repo) else {
                    return nav;
                };
                let mut bar = shell::toolbar(cx)
                    .child(shell::title(format!("{}  /  {}", board.key.id, p.repo)));
                for (id, label, tab) in [
                    ("proof", "验收", Tab::Validation),
                    ("tracks", "分轨提交", Tab::Commit),
                    ("targets", "目标与清理", Tab::Targets),
                ] {
                    bar = bar.child(
                        shell::pill(id, label.into(), p.tab == tab)
                            .disabled(busy)
                            .on_click(cx.listener(move |v, _, _, cx| {
                                if let Some(Review::Delivery(p)) =
                                    v.board.as_mut().and_then(|b| b.review.as_mut())
                                {
                                    p.tab = tab;
                                    p.filter = None;
                                    cx.notify();
                                }
                            })),
                    );
                }
                if r.ledger.finish.is_none() {
                    let repo = p.repo.clone();
                    bar = bar.child(
                        Button::new("flow-review")
                            .small()
                            .ghost()
                            .disabled(busy)
                            .label("审阅")
                            .on_click(cx.listener(move |v, _, w, cx| {
                                v.open_changes(repo.clone(), None, None, w, cx)
                            })),
                    );
                }
                body = body.child(shell::field(
                    0,
                    "本轮基线",
                    format!(
                        "{}   {} → {}",
                        r.tree.branch,
                        r.tree.base.as_str(),
                        r.actual.head.as_str()
                    ),
                    cx,
                ));
                if let Some(done) = &r.ledger.finish {
                    body = body.child(shell::field(1, "清理结果", done.reason.clone(), cx))
                }
                for (i, block) in r.blockers.iter().enumerate() {
                    body = body.child(shell::field(10 + i, "阻因", block.clone(), cx))
                }
                if !p.execution.is_empty() {
                    body = body.child(shell::field(45, "本次执行", p.execution.join(" · "), cx))
                }
                let read_only = busy || r.ledger.finish.is_some();
                body = body.child(match p.tab {
                    Tab::Validation => validation(board, r, read_only, cx),
                    Tab::Commit => commits(r, read_only, cx),
                    Tab::Targets => matrix(p, r, read_only, cx),
                });
                h_flex()
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .gap_2()
                    .child(nav)
                    .child(shell::panel(cx).flex_1().child(bar).child(body))
            }
        }
    }
}

/// 人工录入不把未运行、零项和仅构建推导为通过。
fn validation(
    board: &flow::Board,
    r: &Release,
    locked: bool,
    cx: &Context<WorkspacePreview>,
) -> Div {
    let mut content = v_flex().gap_2().flex_shrink_0();
    let rule = match r.rules.validation.as_str() {
        "human" => "人工验收",
        "tests" => "正数测试通过",
        "both" => "正数测试通过和人工验收",
        _ => "未配置，暂停",
    };
    content = content
        .child(shell::field(110, "验收要求", rule.into(), cx))
        .child(shell::field(111, "验证输入", r.input.clone(), cx));
    let bar = h_flex().gap_2().flex_wrap();
    let actions = match board.state.as_str() {
        "new" => bar.child(act("begin", "确认各仓准备完毕", Event::Start, locked, cx).primary()),
        "active" => bar.child(act("submit", "核对各仓并送验", Event::Submit, locked, cx).primary()),
        _ => {
            let disabled = locked || !r.valid();
            if !r.valid() {
                content = content.child(shell::feedback(
                    "输入或审阅发生变化，请打回本仓重新送验。".into(),
                    true,
                    cx,
                ))
            }
            let mut bar = bar;
            for (id, label, kind) in [
                ("tests-ok", "测试结果", ResultKind::Tests(0)),
                ("human-ok", "人工通过", ResultKind::Human),
                ("built", "仅编译", ResultKind::Built),
                ("skip", "未运行", ResultKind::Skipped),
                ("failed", "打回实施", ResultKind::Failed),
            ] {
                bar = bar.child(ask(
                    id,
                    label,
                    Prompt::Evidence(kind),
                    if kind == ResultKind::Failed {
                        locked
                    } else {
                        disabled
                    },
                    cx,
                ));
            }
            bar
        }
    };
    content = content.child(actions);
    if !r.rules.environment.is_empty() {
        content = content.child(shell::field(
            112,
            "环境标识",
            r.rules.environment.clone(),
            cx,
        ));
    }
    for remote in [false, true] {
        let missing = r.validation.missing(&r.rules, remote);
        if !missing.is_empty() {
            content = content.child(shell::field(
                if remote { 114 } else { 113 },
                if remote {
                    "结案前待核实"
                } else {
                    "验收前待核实"
                },
                missing.join("、"),
                cx,
            ))
        }
    }
    for (i, (key, check)) in r.validation.checks.iter().enumerate() {
        let mut row = h_flex().gap_1().child(shell::text(
            ("result", i),
            format!("{key} · {}", check.description),
        ));
        if let Some(name) = key.strip_prefix("job.")
            && board.state == "review"
        {
            let name = name.to_string();
            row = row.child(
                Button::new(("run-verify", i))
                    .small()
                    .outline()
                    .label("预览运行")
                    .disabled(locked || !r.valid())
                    .on_click(cx.listener(move |v, _, w, cx| v.preview_verification(&name, w, cx))),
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
                    locked || !r.valid() || used,
                    cx,
                ));
            }
        }
        content = content.child(row);
    }
    for (i, suite) in r.validation.history.iter().enumerate() {
        let files = suite
            .paths
            .iter()
            .map(|p| p.display().to_string())
            .collect::<Vec<_>>()
            .join(" · ");
        let commits = suite
            .tests
            .iter()
            .map(|oid| {
                format!(
                    "{} {}",
                    oid.as_str(),
                    if suite.carried.contains(oid) {
                        "可达"
                    } else {
                        "本轮缺失"
                    }
                )
            })
            .collect::<Vec<_>>()
            .join(" · ");
        content = content.child(shell::field(
            3000 + i,
            "历史测试 · 须重验",
            format!(
                "第 {} 轮 · {commits} · {files} {}",
                suite.round,
                suite.issue.as_deref().unwrap_or_default()
            ),
            cx,
        ))
    }
    for (i, e) in r.ledger.evidence.iter().rev().enumerate() {
        let current = r.valid()
            && Some(e.attempt) == r.ledger.attempt
            && e.input == r.input
            && e.execution
                .as_ref()
                .is_none_or(|(key, id)| r.validation.import(key, *id).is_ok());
        content = content.child(shell::field(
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
    content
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

/// 每个目标独立累计五类数。点数字只过滤当前格，其他目标继续保留汇总。
fn matrix(p: &Panel, r: &Release, locked: bool, cx: &Context<WorkspacePreview>) -> Div {
    let disabled = locked || !r.passed();
    let mut content = v_flex().flex_shrink_0().gap_2().child(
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
        content = content.child(shell::field(290, "仅本地", reason.clone(), cx))
    }
    for (i, (name, t)) in r.ledger.targets.iter().enumerate() {
        let Some(dest) = r.actual.destinations.get(name) else {
            continue;
        };
        let tip = dest.tip.as_ref().map_or("未创建", Oid::as_str);
        let place = if dest.occupied {
            "其他检出占用"
        } else if dest.mounted {
            "主检出"
        } else {
            "请先在外部干净主目录检出目标"
        };
        content = content.child(shell::field(
            300 + i,
            "交付目标",
            format!("{name} · {tip} · {place}"),
            cx,
        ));
        let mut buttons = h_flex().gap_1().flex_wrap();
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
            buttons = buttons.child(
                Button::new(("target-count", i * 5 + j))
                    .small()
                    .ghost()
                    .when(active, |b| b.primary())
                    .disabled(count == 0)
                    .label(format!("{} {count}", status.label()))
                    .on_click(cx.listener(move |v, _, _, cx| {
                        if let Some(Review::Delivery(p)) =
                            v.board.as_mut().and_then(|b| b.review.as_mut())
                        {
                            p.filter = (!active).then(|| choice.clone());
                            cx.notify()
                        }
                    })),
            );
        }
        content = content.child(buttons);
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
                                    .max_h(px(220.))
                                    .overflow_y_scroll()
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
    if r.actual.ignored {
        content = content.child(shell::feedback(
            "有被忽略的本地材料，不能删树。".into(),
            true,
            cx,
        ))
    }
    content.child(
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
    )
}
