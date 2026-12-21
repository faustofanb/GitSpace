//! 本区待审申请优先，完整行仅在本人打开确认框时展示。
use super::*;
use gitspace_application::mcp::approval::Ticket;
use gitspace_workspace::mcp::Operator;
use std::time::Duration;

impl WorkspacePreview {
    /// 离开页面时自动释放监听任务。面板只拉取原区审计，不触发扫描或索引。
    pub(super) fn watch_mcp(key: WorkspaceKey, cx: &mut Context<Self>) -> Task<()> {
        cx.spawn(async move |owner, cx| {
            loop {
                cx.background_executor().timer(Duration::from_secs(2)).await;
                let Ok(db_opt) = owner.update(cx, |v, _| {
                    if !v.is_active_view(PrimaryView::Mcp) {
                        return None;
                    }
                    v.workspace_db()
                        .ok()
                        .filter(|_| v.session.catalog.active == Some(key))
                }) else {
                    break;
                };
                let Some(db) = db_opt else {
                    continue;
                };
                let result = cx
                    .background_spawn(async move { db.mcp_history(key) })
                    .await;
                if owner
                    .update(cx, |v, cx| {
                        if let Some(p) = &mut v.mcp
                            && p.key == key
                        {
                            match result {
                                Ok(history) => p.audit = history,
                                Err(e) => v.error = Some(e.to_string()),
                            }
                            cx.notify()
                        }
                    })
                    .is_err()
                {
                    break;
                }
            }
        })
    }
    /// UI 不能改写计划或目标，确认命令携原操作号与摘要回到后端。
    fn decide_mcp(
        &mut self,
        op: Operator,
        t: Ticket,
        approve: bool,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.run("复核批注和批准版本", None, w, cx, move |_| {
            Ok(Outcome::Mcp(Box::new(Reply::Decision(
                op.decide(t.id, &t.digest, approve)?,
            ))))
        })
    }
    /// 逐项展示连接、仓、轮次、原行、目标及批准摘要。
    fn ask_edit(
        &self,
        label: String,
        t: Ticket,
        op: Operator,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let owner = cx.weak_entity();
        let show_tech = cx.new(|_| false);
        w.open_alert_dialog(cx, move |dialog, _, cx| {
            let (op, t, owner) = (op.clone(), t.clone(), owner.clone());
            let theme = cx.theme();
            let diff_box = v_flex()
                .w_full()
                .rounded_md()
                .border_1()
                .border_color(theme.border)
                .overflow_hidden()
                .font_family(theme.mono_font_family.clone())
                .text_xs()
                .child(
                    div()
                        .w_full()
                        .px_3()
                        .py_1p5()
                        .bg(theme.danger.opacity(0.1))
                        .text_color(theme.danger)
                        .whitespace_normal()
                        .child(format!("- {}", t.before.trim_end_matches('\n'))),
                )
                .child(
                    div()
                        .w_full()
                        .px_3()
                        .py_1p5()
                        .border_t_1()
                        .border_color(theme.border.opacity(0.5))
                        .bg(theme.success.opacity(0.1))
                        .text_color(theme.success)
                        .whitespace_normal()
                        .child(format!("+ {}", t.after.trim_end_matches('\n'))),
                );
            let data = div()
                .id("mcp-edit")
                .w_full()
                .max_h(px(420.))
                .overflow_y_scroll()
                .child(
                    v_flex()
                        .w_full()
                        .gap_3()
                        .child(shell::dialog_kv_card(
                            &[
                                ("任务与连接", label.clone()),
                                (
                                    "目标位置",
                                    format!("{} · 第 {} 行", t.path.display(), t.line),
                                ),
                            ],
                            true,
                            cx,
                        ))
                        .child(diff_box.flex_shrink_0())
                        .child(shell::dialog_fingerprint_toggle(
                            "mcp-approve-tech",
                            "技术核对与审计指纹",
                            show_tech.clone(),
                            vec![(2, "审批摘要", t.digest.0.clone())],
                            vec![],
                            cx,
                        ))
                        .child(shell::dialog_notice(
                            "info",
                            "仅保存所示替换。版本变化即失效，不核销批注、不暂存。",
                            shell::Tone::Neutral,
                            cx,
                        )),
                );
            dialog
                .title("批准一次源码返工")
                .width(px(680.))
                .child(data)
                .footer(
                    DialogFooter::new()
                        .child(
                            Button::new("edit-back")
                                .small()
                                .label("返回")
                                .on_click(|_, w, cx| w.close_dialog(cx)),
                        )
                        .child(
                            Button::new("edit-ok")
                                .small()
                                .primary()
                                .label("批准并写入这一行")
                                .disabled(!t.current())
                                .on_click(move |_, w, cx| {
                                    w.close_dialog(cx);
                                    let _ = owner.update(cx, |v, cx| {
                                        v.decide_mcp(op.clone(), t.clone(), true, w, cx)
                                    });
                                }),
                        ),
                )
        });
    }
    /// 无待审时不占据列表高度。
    pub(super) fn pending_rows(
        &self,
        key: WorkspaceKey,
        checkout: Option<gitspace_application::review::Uuid>,
        cx: &Context<Self>,
    ) -> Vec<Div> {
        let mut rows = vec![];
        for server in self.servers.iter().filter(|s| {
            s.scope().workspace == key && checkout.is_none_or(|id| id == s.scope().checkout)
        }) {
            let scope = server.scope();
            for t in server.pending() {
                let label = format!(
                    "{} / {} · {} · {}",
                    scope.request, scope.round, scope.repo, t.client
                );
                let (op, deny, copy) = (server.operator(), server.operator(), t.clone());
                rows.push(
                    h_flex()
                        .flex_shrink_0()
                        .px_2()
                        .gap_2()
                        .py_1()
                        .child(shell::text(
                            ("review-edit", rows.len()),
                            format!(
                                "待审 {}s · {} · {} #{}",
                                t.remaining(),
                                label,
                                t.path.display(),
                                t.line
                            ),
                        ))
                        .child(
                            Button::new(("deny", rows.len()))
                                .small()
                                .ghost()
                                .label("拒绝")
                                .disabled(self.busy())
                                .on_click(cx.listener(move |v, _, w, cx| {
                                    v.decide_mcp(deny.clone(), copy.clone(), false, w, cx)
                                })),
                        )
                        .child(
                            Button::new(("ask", rows.len()))
                                .small()
                                .primary()
                                .label("核对替换")
                                .disabled(self.busy())
                                .on_click(cx.listener(move |v, _, w, cx| {
                                    v.ask_edit(label.clone(), t.clone(), op.clone(), w, cx)
                                })),
                        ),
                );
            }
        }
        rows
    }
    /// 仅显示脱敏事件。调试与真实调用有独立身份和来源。
    pub(super) fn audit_rows(&self, p: &Panel, cx: &Context<Self>) -> Vec<AnyElement> {
        let mut rows = vec![
            shell::toolbar(cx)
                .child(shell::title(format!("审计   ·   {}", p.audit.len())))
                .into_any_element(),
        ];
        for (i, e) in p.audit.iter().enumerate() {
            let text = format!(
                "{} · {} · {}   {} ms   ·   {}",
                e.source, e.command, e.state, e.millis, e.operation
            );
            let event = e.clone();
            rows.push(
                shell::row(("audit", i), false, false, cx)
                    .child(shell::text(("event", i), text))
                    .on_click(move |_, w, cx| {
                        if let Ok(detail) = event.details() {
                            w.open_dialog(cx, move |d, _, _| {
                                d.title("调用详情 · 脱敏")
                                    .width(px(650.))
                                    .child(div().text_sm().child(detail.clone()))
                            });
                        }
                    })
                    .into_any_element(),
            );
        }
        rows
    }
}
