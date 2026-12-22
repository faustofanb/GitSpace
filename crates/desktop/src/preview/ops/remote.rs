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
        let fields = vec![
            (
                "需求与仓库",
                format!("{} · {}", row.page.document.key.id, row.repo),
            ),
            (
                "项目与流水线",
                format!("{} / {}", request.project, request.flow),
            ),
            ("分支", request.branch.clone()),
            ("提交号", request.commit.as_str().to_owned()),
            (
                "适配器命令",
                format!("{} --gitspace-json", call.program().display()),
            ),
            ("工作目录", row.cwd.display().to_string()),
            ("请求编号", request.request.to_string()),
            (
                "运行编号",
                request.run.as_deref().unwrap_or("待提供方返回").to_owned(),
            ),
            ("配置来源", row.adapter.trace.join(" · ")),
        ];
        let owner = cx.weak_entity();
        w.open_alert_dialog(cx, move |dialog, _, cx| {
            let (owner, call) = (owner.clone(), call.clone());
            let mut body = v_flex()
                .w_full()
                .rounded(px(7.))
                .border_1()
                .border_color(cx.theme().border)
                .overflow_hidden();
            for (idx, (k, v)) in fields.iter().enumerate() {
                body = body.child(
                    h_flex()
                        .w_full()
                        .px_3()
                        .py_1p5()
                        .gap_3()
                        .items_start()
                        .when(idx > 0, |r| {
                            r.border_t_1().border_color(cx.theme().border.opacity(0.6))
                        })
                        .child(
                            div()
                                .w(px(88.))
                                .flex_shrink_0()
                                .text_xs()
                                .text_color(cx.theme().muted_foreground)
                                .child(*k),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .text_xs()
                                .font_family(cx.theme().mono_font_family.clone())
                                .whitespace_normal()
                                .child(v.clone()),
                        ),
                );
            }
            dialog
                .title(label)
                .description(warning)
                .width(px(640.))
                .child(body)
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
            .gap_3()
            .p_3();

        // 原生 SSH/SCP 服务器 CD 部署环境卡片（自动识别本区已配置的部署服务器）。
        if !ops.cicd.config.environments.is_empty() {
            let t = cx.theme();
            let mut srv_section = v_flex().w_full().gap_2().child(
                h_flex()
                    .gap_2()
                    .items_center()
                    .child(shell::icon("server").size(px(14.)).text_color(t.primary))
                    .child(
                        div()
                            .text_xs()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(format!(
                                "远端服务器 CD 部署环境 ({})",
                                ops.cicd.config.environments.len()
                            )),
                    ),
            );
            for (eidx, env) in ops.cicd.config.environments.iter().enumerate() {
                let pv = ops.cicd.env_previews.get(eidx).and_then(|o| o.as_ref());
                let host_line = pv
                    .map(|p| {
                        format!(
                            "{}@{}:{} · {}",
                            p.server.user.trim(),
                            p.server.host.trim(),
                            p.server.port,
                            p.server.remote_app_dir.trim()
                        )
                    })
                    .unwrap_or_else(|| "尚未配置 SSH/SCP 服务器信息".to_owned());
                srv_section =
                    srv_section.child(
                        h_flex()
                            .id(("remote-cd-env-card", eidx))
                            .w_full()
                            .p_3()
                            .gap_3()
                            .items_center()
                            .rounded(px(10.))
                            .border_1()
                            .border_color(if env.production {
                                t.warning.opacity(0.4)
                            } else {
                                t.border
                            })
                            .bg(shell::elevated_bg(cx))
                            .shadow_xs()
                            .child(
                                v_flex()
                                    .flex_1()
                                    .min_w_0()
                                    .gap_1()
                                    .child(
                                        h_flex()
                                            .gap_1p5()
                                            .items_center()
                                            .child(
                                                div()
                                                    .text_sm()
                                                    .font_weight(FontWeight::SEMIBOLD)
                                                    .child(env.name.clone()),
                                            )
                                            .when(env.production, |r| {
                                                r.child(shell::badge(
                                                    "正式环境",
                                                    shell::Tone::Warning,
                                                    cx,
                                                ))
                                            })
                                            .when_some(pv, |r, p| {
                                                r.child(shell::badge(
                                                    if p.from_conf_fallback {
                                                        ".conf 识别"
                                                    } else {
                                                        "原生 SSH/SCP"
                                                    },
                                                    if p.from_conf_fallback {
                                                        shell::Tone::Warning
                                                    } else {
                                                        shell::Tone::Primary
                                                    },
                                                    cx,
                                                ))
                                                .when(p.conf_exists, |r| {
                                                    r.child(shell::badge(
                                                        if p.conf_is_0600 {
                                                            "0600"
                                                        } else {
                                                            "非 0600"
                                                        },
                                                        if p.conf_is_0600 {
                                                            shell::Tone::Success
                                                        } else {
                                                            shell::Tone::Danger
                                                        },
                                                        cx,
                                                    ))
                                                })
                                            }),
                                    )
                                    .child(
                                        div()
                                            .text_xs()
                                            .font_family(t.mono_font_family.clone())
                                            .text_color(t.muted_foreground)
                                            .truncate()
                                            .child(host_line),
                                    ),
                            )
                            .child(
                                h_flex()
                                    .flex_shrink_0()
                                    .gap_1p5()
                                    .child(
                                        Button::new(("rcd-ops", eidx))
                                            .xsmall()
                                            .outline()
                                            .icon(shell::icon("globe").size(px(12.)))
                                            .label("服务器运维台")
                                            .on_click(cx.listener(move |v, _, _, cx| {
                                                if let Some(o) = &mut v.ops {
                                                    o.cicd.active_env = eidx;
                                                }
                                                cx.emit(WorkspaceEvent::OpenRightDrawer(
                                                    crate::preview::spatial::DrawerKind::RemoteOps,
                                                ));
                                            })),
                                    )
                                    .child(
                                        Button::new(("rcd-local", eidx))
                                            .xsmall()
                                            .primary()
                                            .icon(shell::icon("rocket").size(px(12.)))
                                            .label("构建并发布")
                                            .on_click(cx.listener(move |v, _, _, cx| {
                                                if let Some(o) = &mut v.ops {
                                                    o.cicd.active_env = eidx;
                                                    o.cicd.tab = super::cicd::CicdTab::Local;
                                                    cx.notify();
                                                }
                                            })),
                                    ),
                            ),
                    );
            }
            list = list.child(srv_section);
        }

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
            list = list.child(
                v_flex()
                    .flex_1()
                    .items_center()
                    .justify_center()
                    .gap_3()
                    .child(shell::empty(
                        "server",
                        "无可用流水线",
                        "在「设置 → 运维与 CI/CD」配置 pipeline 适配器后即可查询与触发。",
                        cx,
                    ))
                    .child(
                        Button::new("pipe-go-set")
                            .small()
                            .primary()
                            .icon(shell::icon("settings").size(px(14.)))
                            .label("前往配置 CI/CD 流水线")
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
        shell::panel(cx)
            .flex_1()
            .w_full()
            .child(main.child(list))
            .into_any_element()
    }
}
