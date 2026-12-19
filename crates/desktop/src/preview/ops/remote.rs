//! 流水线视图只显示当前登记所能证明的事实，执行前核对目标和外部程序。
use super::*;
use gitspace_application::remote::Row;
use gitspace_domain::remote::Action;
use gitspace_workspace::Invocation;

impl WorkspacePreview {
    /// 本地载入后仍须明确请求，刷新任务列表不会触发外部查询。
    fn preview_remote(&mut self, row: Row, action: Action, w: &mut Window, cx: &mut Context<Self>) {
        let catalog = self.session.catalog.clone();
        self.run("核对提供方及远端目标", None, w, cx, move |db| {
            let call = LocalWorkspace::new(db, catalog).prepare_pipeline(&row, action)?;
            Ok(Reply::Provider(Box::new(call)).outcome())
        });
    }

    /// 状态与触发分别确认，重试只查询原 ID。
    pub(super) fn ask_remote(&self, call: Invocation, w: &mut Window, cx: &mut Context<Self>) {
        let row = call.plan().row();
        let request = &call.plan().record().input;
        let write = request.action == Action::Trigger;
        let label = if write {
            "确认触发"
        } else {
            "确认查询"
        };
        let warning = if write {
            "触发可能构建或部署远端版本，无法由本地回滚。仅授权本次请求，不推送分支。"
        } else {
            "外部程序将查询远端状态。仅使用已信任且支持只读协议的适配器。"
        };
        let desc = format!(
            "{} · {} · {} / {}\n{} · {}\n{} --gitspace-json\n{}\n请求 {} · 运行 {}\n{}",
            row.page.document.key.id,
            row.repo,
            request.project,
            request.flow,
            request.branch,
            request.commit.as_str(),
            call.program().display(),
            row.cwd.display(),
            request.request,
            request.run.as_deref().unwrap_or("待提供方返回"),
            row.adapter.trace.join(" · ")
        );
        let owner = cx.weak_entity();
        w.open_alert_dialog(cx, move |dialog, _, _| {
            let (owner, call) = (owner.clone(), call.clone());
            dialog
                .title(label)
                .description(warning)
                .width(px(650.))
                .child(div().text_sm().child(desc.clone()))
                .footer(
                    DialogFooter::new()
                        .child(
                            Button::new("remote-back")
                                .small()
                                .label("取消")
                                .on_click(|_, w, cx| w.close_dialog(cx)),
                        )
                        .child(
                            Button::new("remote-send")
                                .small()
                                .primary()
                                .label(label)
                                .on_click(move |_, w, cx| {
                                    let call = call.clone();
                                    w.close_dialog(cx);
                                    let _ = owner.update(cx, |v, cx| {
                                        let catalog = v.session.catalog.clone();
                                        v.run("等待远端响应", None, w, cx, move |db| {
                                            LocalWorkspace::new(db, catalog)
                                                .execute_pipeline(&call)?;
                                            Ok(Reply::Reload.outcome())
                                        });
                                    });
                                }),
                        ),
                )
        });
    }

    /// 旧结果保留版本标识，绝不替当前提交报喜。
    pub(super) fn pipeline_body(&self, ops: &Ops, main: Div, cx: &Context<Self>) -> AnyElement {
        let mut list = v_flex()
            .id("pipelines")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .gap_1()
            .p_2();
        let mut n = 0usize;
        for (i, g) in ops.groups.iter().enumerate() {
            if !ops.all && i != ops.current {
                continue;
            }
            for issue in &g.remote_issues {
                list = list.child(shell::feedback(issue.clone(), true, cx))
            }
            for row in &g.pipelines {
                n += 1;
                let adapter = &row.adapter;
                let prior = row.prior.as_ref();
                let result = prior.and_then(|r| r.result.as_ref());
                let pending = prior.is_some_and(|r| r.pending);
                let old = prior.is_some_and(|r| {
                    r.result.is_some() && !r.current(&row.tree, adapter, &row.commit)
                });
                let name = format!(
                    "{} · {} · {} / {}",
                    row.page.document.key.id, row.repo, adapter.project, adapter.flow
                );
                let (read, trigger) = (row.clone(), row.clone());
                let mut header = shell::toolbar(cx).child(shell::title(name)).child(
                    Button::new(("query", n))
                        .small()
                        .outline()
                        .label(if pending {
                            "按原请求对账"
                        } else {
                            "查询状态"
                        })
                        .disabled(self.busy() || !adapter.readable)
                        .on_click(cx.listener(move |v, _, w, cx| {
                            v.preview_remote(read.clone(), Action::Status, w, cx)
                        })),
                );
                if adapter.trigger {
                    header = header.child(
                        Button::new(("trigger", n))
                            .small()
                            .primary()
                            .label("预览触发")
                            .disabled(self.busy() || row.dirty || ops.manual || pending)
                            .on_click(cx.listener(move |v, _, w, cx| {
                                v.preview_remote(trigger.clone(), Action::Trigger, w, cx)
                            })),
                    );
                }
                let state = if !adapter.readable {
                    "查询未授权"
                } else if old {
                    "历史结果 · 当前目标已变"
                } else if let Some(issue) = prior.and_then(|r| r.issue.as_deref()) {
                    issue
                } else if pending {
                    "运行尚未核实结束"
                } else if result.is_some() {
                    "已取得运行记录"
                } else {
                    "尚未连接"
                };
                list = list.child(header).child(shell::text(
                    ("target", n),
                    format!(
                        "{} · {} · {state}{}",
                        row.tree.branch,
                        row.commit.as_str(),
                        if row.dirty {
                            " · 本地变更未计入，禁止触发"
                        } else {
                            ""
                        }
                    ),
                ));
                if let Some(r) = prior {
                    list = list.child(shell::text(
                        ("execution", n),
                        format!(
                            "请求 {} · 运行 {} · {}",
                            r.input.request,
                            r.input.run.as_deref().unwrap_or("未知"),
                            r.input.commit.as_str()
                        ),
                    ));
                }
                let mut stages = h_flex().gap_2().px_2().py_1().text_sm();
                for (label, value) in [
                    ("流水线", result.map(|r| r.pipeline)),
                    ("产物", result.map(|r| r.artifact)),
                    ("部署", result.map(|r| r.deployment)),
                    ("健康", result.map(|r| r.health)),
                ] {
                    stages = stages.child(
                        div()
                            .flex_1()
                            .child(format!("{label} · {}", value.unwrap_or_default().label())),
                    );
                }
                list = list.child(stages);
                if let Some(env) = result.and_then(|r| r.environment.clone()) {
                    list = list.child(shell::text(("env", n), format!("环境 · {env}")))
                }
            }
        }
        if n == 0 {
            list = list.child(shell::empty(
                "server",
                "无可用流水线",
                "在需求页的配置预览中核对 pipeline 规则、适配器和受管任务树。",
                cx,
            ))
        }
        main.child(list).into_any_element()
    }
}
