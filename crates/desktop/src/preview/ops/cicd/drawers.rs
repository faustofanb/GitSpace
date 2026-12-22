//! CI/CD 右侧滑出抽屉视图：运行历史、服务器详情与远端运维工作台。

use super::*;

impl WorkspacePreview {
    /// 构建右侧「CI/CD 运行历史」抽屉内容，点击任意记录即可加载回看。
    pub(in crate::preview) fn build_cicd_history_drawer_body(
        &self,
        owner: WeakEntity<Self>,
        cx: &App,
    ) -> (String, f32, AnyElement) {
        let t = cx.theme();
        let runs = self
            .ops
            .as_ref()
            .map(|o| o.cicd.runs.clone())
            .unwrap_or_default();
        let mut body = v_flex().w_full().gap_2();
        if runs.is_empty() {
            body = body.child(
                div()
                    .py_6()
                    .text_center()
                    .text_xs()
                    .text_color(t.muted_foreground)
                    .child("暂无运行历史记录"),
            );
        } else {
            for (hidx, rec) in runs.iter().enumerate() {
                let rec_clone = rec.clone();
                let o = owner.clone();
                let failed_name = rec
                    .targets
                    .iter()
                    .find(|x| x.stage == TargetStage::Failed)
                    .map(|x| x.label.clone());
                body = body.child(
                    v_flex()
                        .id(("cicd-drawer-hist", hidx))
                        .w_full()
                        .p_2p5()
                        .gap_1()
                        .rounded(px(8.))
                        .border_1()
                        .border_color(if !rec.passed && !rec.cancelled {
                            t.danger.opacity(0.32)
                        } else {
                            t.border
                        })
                        .bg(t.muted.opacity(0.14))
                        .cursor_pointer()
                        .hover(|s| s.border_color(t.primary.opacity(0.5)))
                        .on_click(move |_, _, cx| {
                            let rc = rec_clone.clone();
                            let _ = o.update(cx, |v, cx| {
                                if let Some(o) = &mut v.ops {
                                    o.cicd.active_run = Some(rc.clone());
                                    o.cicd.live_targets = rc.targets.clone();
                                    let auto_open_failed = (!rc.passed && !rc.cancelled)
                                        .then(|| {
                                            rc.targets
                                                .iter()
                                                .find(|t| t.stage == TargetStage::Failed)
                                                .and_then(|failed| {
                                                    failed_log_stage_for(failed)
                                                        .map(|(stage, _)| (failed.id.clone(), stage))
                                                })
                                        })
                                        .flatten();
                                    let header = Some(CicdLogView::format_run_header(&rc));
                                    let log_view = o.cicd.log_view.clone();
                                    log_view.update(cx, |lv, cx| {
                                        lv.load_history_run(
                                            rc.targets.clone(),
                                            rc.log_tail.clone(),
                                            header,
                                            auto_open_failed,
                                            cx,
                                        );
                                    });
                                    cx.notify();
                                }
                            });
                        })
                        .child(
                            h_flex()
                                .gap_2()
                                .items_center()
                                .child(shell::badge(
                                    if rec.passed {
                                        "通过"
                                    } else if rec.cancelled {
                                        "中止"
                                    } else {
                                        "失败"
                                    },
                                    if rec.passed {
                                        shell::Tone::Success
                                    } else if rec.cancelled {
                                        shell::Tone::Warning
                                    } else {
                                        shell::Tone::Danger
                                    },
                                    cx,
                                ))
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .truncate()
                                        .text_xs()
                                        .font_weight(FontWeight::MEDIUM)
                                        .child(format!("{} · {}", rec.env_name, rec.mode.label())),
                                )
                                .child(
                                    div()
                                        .flex_shrink_0()
                                        .text_size(crate::themes::type_scale(cx).caption)
                                        .text_color(t.muted_foreground)
                                        .child(format!("{} 仓", rec.targets.len())),
                                ),
                        )
                        .child(
                            div()
                                .text_size(crate::themes::type_scale(cx).caption)
                                .font_family(t.mono_font_family.clone())
                                .text_color(t.muted_foreground)
                                .child(rec.started_at.clone()),
                        )
                        .when_some(failed_name, |v, fnm| {
                            v.child(
                                div()
                                    .text_size(crate::themes::type_scale(cx).caption)
                                    .text_color(t.danger)
                                    .child(format!("失败目标：{fnm}")),
                            )
                        }),
                );
            }
        }
        (
            format!("CI/CD 运行历史 ({})", runs.len()),
            420.0,
            body.into_any_element(),
        )
    }

    /// 构建右侧「部署服务器详情」抽屉内容，集中展示 SSH/SCP 配置与路径。
    pub(in crate::preview) fn build_cicd_server_drawer_body(
        &self,
        owner: WeakEntity<Self>,
        cx: &App,
    ) -> (String, f32, AnyElement) {
        let t = cx.theme();
        let (env_name, pv, local_script, busy) = match self.ops.as_ref() {
            Some(ops) => (
                ops.cicd
                    .current_env()
                    .map(|e| e.name.clone())
                    .unwrap_or_else(|| "当前环境".into()),
                ops.cicd.current_env_preview().cloned(),
                ops.cicd
                    .current_env()
                    .and_then(|e| e.deploy_script.clone())
                    .filter(|s| !s.trim().is_empty()),
                ops.cicd.running,
            ),
            None => ("当前环境".into(), None, None, false),
        };
        let o_edit = owner.clone();
        let o_script = owner.clone();
        let o_ops = owner;
        let mut body = v_flex().w_full().gap_3();
        if let Some(pv) = &pv {
            let s = &pv.server;
            let fields = vec![
                (
                    0,
                    "连接地址",
                    format!("{}@{}:{}", s.user.trim(), s.host.trim(), s.port),
                ),
                (
                    1,
                    "认证方式",
                    format!(
                        "{}{}",
                        s.auth_mode.label(),
                        if s.use_sudo { " + sudo" } else { "" }
                    ),
                ),
                (2, "上传目录", s.remote_upload_dir.clone()),
                (3, "应用目录", s.remote_app_dir.clone()),
                (4, "远端脚本", s.remote_script.clone()),
            ];
            body = body.child(
                v_flex()
                    .w_full()
                    .rounded(px(8.))
                    .border_1()
                    .border_color(t.border)
                    .overflow_hidden()
                    .children(
                        fields
                            .into_iter()
                            .map(|(i, k, v)| shell::field(i, k, v, cx)),
                    ),
            );
            body = body.child(
                h_flex()
                    .gap_1p5()
                    .flex_wrap()
                    .child(shell::badge(
                        if pv.from_conf_fallback {
                            "识别自 .conf"
                        } else {
                            "原生 SSH/SCP"
                        },
                        if pv.from_conf_fallback {
                            shell::Tone::Warning
                        } else {
                            shell::Tone::Primary
                        },
                        cx,
                    ))
                    .when(pv.conf_exists, |r| {
                        r.child(shell::badge(
                            if pv.conf_is_0600 { "0600" } else { "非 0600" },
                            if pv.conf_is_0600 {
                                shell::Tone::Success
                            } else {
                                shell::Tone::Danger
                            },
                            cx,
                        ))
                    })
                    .when(pv.has_ssh_password, |r| {
                        r.child(shell::badge("SSH 密码已配", shell::Tone::Success, cx))
                    }),
            );
        } else {
            body = body.child(shell::dialog_notice(
                "circle-alert",
                "当前环境尚未配置原生 SSH/SCP 服务器信息。",
                shell::Tone::Warning,
                cx,
            ));
        }
        if let Some(ls) = local_script {
            body = body.child(
                v_flex()
                    .w_full()
                    .p_3()
                    .gap_1p5()
                    .rounded(px(8.))
                    .border_1()
                    .border_color(t.border)
                    .bg(t.muted.opacity(0.18))
                    .child(
                        div()
                            .text_xs()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child("关联本地发布脚本"),
                    )
                    .child(
                        div()
                            .text_xs()
                            .font_family(t.mono_font_family.clone())
                            .text_color(t.muted_foreground)
                            .whitespace_normal()
                            .child(ls.clone()),
                    )
                    .child(
                        Button::new("drawer-srv-open-script")
                            .xsmall()
                            .outline()
                            .label("查看脚本")
                            .on_click(move |_, w, cx| {
                                let _ = o_script.update(cx, |v, cx| {
                                    v.open_bash_script_editor(PathBuf::from(&ls), w, cx);
                                });
                            }),
                    ),
            );
        }
        body = body.child(
            h_flex()
                .w_full()
                .gap_2()
                .child(
                    Button::new("drawer-srv-ops")
                        .small()
                        .outline()
                        .label("打开运维台")
                        .disabled(pv.is_none())
                        .on_click(move |_, _, cx| {
                            let _ = o_ops.update(cx, |_, cx| {
                                cx.emit(WorkspaceEvent::OpenRightDrawer(
                                    spatial::DrawerKind::RemoteOps,
                                ));
                            });
                        }),
                )
                .child(
                    Button::new("drawer-srv-edit")
                        .small()
                        .primary()
                        .flex_1()
                        .disabled(busy)
                        .label("编辑服务器与环境配置")
                        .on_click(move |_, w, cx| {
                            let _ = o_edit.update(cx, |v, cx| v.edit_cicd_env(w, cx));
                        }),
                ),
        );
        (
            format!("部署环境详情 · {env_name}"),
            420.0,
            body.into_any_element(),
        )
    }

    /// 构建右侧「服务器运维台」抽屉内容，支持按模块查看状态、备份回滚、日志及快捷启停。
    pub(in crate::preview) fn build_remote_ops_drawer_body(
        &self,
        owner: WeakEntity<Self>,
        cx: &App,
    ) -> (String, f32, AnyElement) {
        let t = cx.theme();
        let Some(ops) = self.ops.as_ref() else {
            return (
                "服务器运维台".into(),
                480.0,
                div()
                    .text_xs()
                    .text_color(t.muted_foreground)
                    .child("尚未载入工作区运维状态")
                    .into_any_element(),
            );
        };
        let state = &ops.cicd;
        let env_name = state
            .current_env()
            .map(|e| e.name.clone())
            .unwrap_or_else(|| "当前环境".into());
        let pv = state.current_env_preview().cloned();
        let manual_lock = ops.manual;
        let busy = state.running || state.remote_console.read(cx).is_busy();
        let active_tab = state.remote_ops_tab;
        let active_mod = state.remote_ops_module.clone();
        let target_arg = state.remote_ops_target.clone();
        let target_suggestions: Vec<String> = if active_mod == "service" {
            vec!["app".into(), "nginx".into()]
        } else {
            state
                .config
                .targets
                .iter()
                .map(|tg| tg.id.clone())
                .take(8)
                .collect()
        };

        let mut body = v_flex().w_full().gap_3();
        if let Some(pv) = &pv {
            body = body.child(
                h_flex()
                    .w_full()
                    .p_2p5()
                    .gap_2()
                    .items_center()
                    .rounded(px(8.))
                    .border_1()
                    .border_color(t.border)
                    .bg(t.muted.opacity(0.22))
                    .child(shell::icon("server").size(px(14.)).text_color(t.primary))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_xs()
                            .font_family(t.mono_font_family.clone())
                            .child(format!(
                                "{}@{}:{}",
                                pv.server.user.trim(),
                                pv.server.host.trim(),
                                pv.server.port
                            )),
                    )
                    .child(shell::badge(
                        if pv.conf_is_0600 {
                            "0600"
                        } else {
                            "待核权限"
                        },
                        if pv.conf_is_0600 {
                            shell::Tone::Success
                        } else {
                            shell::Tone::Warning
                        },
                        cx,
                    )),
            );
        } else {
            body = body.child(shell::dialog_notice(
                "circle-alert",
                "当前环境未识别到原生 SSH/SCP 配置，请先编辑服务器配置。",
                shell::Tone::Warning,
                cx,
            ));
        }

        // 顶部 4 分类标签
        body = body.child({
            let o = owner.clone();
            shell::segmented_bar(
                "rops-tab-seg",
                &["服务状态", "备份与回滚", "服务日志", "快捷启停"],
                usize::from(active_tab),
                move |ix, _, cx| {
                    let tab_i = ix as u8;
                    let _ = o.update(cx, |v, cx| {
                        if let Some(ops) = &mut v.ops {
                            ops.cicd.remote_ops_tab = tab_i;
                            cx.notify();
                        }
                    });
                },
            )
        });

        // 模块选择：jar / frontend / service
        body = body.child(
            h_flex()
                .w_full()
                .gap_2()
                .items_center()
                .child(div().text_xs().text_color(t.muted_foreground).child("模块"))
                .child({
                    let mods = ["jar", "frontend", "service"];
                    let mod_idx = mods
                        .iter()
                        .position(|&m| m == active_mod.as_str())
                        .unwrap_or(0);
                    let o = owner.clone();
                    shell::segmented_bar(
                        "rops-mod-seg",
                        &["JAR", "前端", "服务"],
                        mod_idx,
                        move |ix, _, cx| {
                            let m = mods[ix].to_owned();
                            let _ = o.update(cx, |v, cx| {
                                if let Some(ops) = &mut v.ops {
                                    ops.cicd.remote_ops_module = m.clone();
                                    cx.notify();
                                }
                            });
                        },
                    )
                }),
        );

        // 快捷目标选择（供 frontend/rollback 等带目标参数的命令复用）
        if !target_suggestions.is_empty() {
            body = body.child(
                v_flex()
                    .w_full()
                    .gap_1()
                    .child(
                        h_flex()
                            .gap_2()
                            .items_center()
                            .child(
                                div()
                                    .text_size(crate::themes::type_scale(cx).caption)
                                    .text_color(t.muted_foreground)
                                    .child(if target_arg.is_empty() {
                                        "目标参数：默认全部（点选下方目标可限定）".to_owned()
                                    } else {
                                        format!("目标参数：{target_arg}")
                                    }),
                            )
                            .when(!target_arg.is_empty(), |r| {
                                let o_clr = owner.clone();
                                r.child(
                                    Button::new("rops-clear-target")
                                        .xsmall()
                                        .ghost()
                                        .label("清除")
                                        .on_click(move |_, _, cx| {
                                            let _ = o_clr.update(cx, |v, cx| {
                                                if let Some(ops) = &mut v.ops {
                                                    ops.cicd.remote_ops_target.clear();
                                                    cx.notify();
                                                }
                                            });
                                        }),
                                )
                            }),
                    )
                    .child(h_flex().w_full().gap_1().flex_wrap().children(
                        target_suggestions.into_iter().enumerate().map(|(ti, tid)| {
                            let selected = target_arg == tid;
                            let o = owner.clone();
                            let tid_set = tid.clone();
                            Button::new(("rops-tgt", ti))
                                .xsmall()
                                .when(selected, |b| b.primary())
                                .when(!selected, |b| b.outline())
                                .label(tid)
                                .on_click(move |_, _, cx| {
                                    let _ = o.update(cx, |v, cx| {
                                        if let Some(ops) = &mut v.ops {
                                            ops.cicd.remote_ops_target = tid_set.clone();
                                            cx.notify();
                                        }
                                    });
                                })
                        }),
                    )),
            );
        }

        // 动作按钮区
        let mk_cmd = |id: &'static str,
                      label: &'static str,
                      icon_name: &'static str,
                      primary: bool,
                      danger: bool,
                      disabled: bool,
                      op: RemoteOpKind| {
            let o = owner.clone();
            Button::new(id)
                .small()
                .when(primary && !danger, |b| b.primary())
                .when(danger, |b| b.danger())
                .when(!primary && !danger, |b| b.outline())
                .icon(shell::icon(icon_name).size(px(12.)))
                .label(label)
                .disabled(disabled || busy || pv.is_none())
                .on_click(move |_, w, cx| {
                    let op_c = op.clone();
                    let _ = o.update(cx, |v, cx| v.run_remote_quick_op(op_c, w, cx));
                })
        };
        let opt_target = (!target_arg.trim().is_empty()).then(|| target_arg.trim().to_owned());
        let mod_name = active_mod.clone();
        let action_row = match active_tab {
            0 => h_flex()
                .gap_2()
                .flex_wrap()
                .child(mk_cmd(
                    "rops-status",
                    "查询总状态",
                    "activity",
                    true,
                    false,
                    false,
                    RemoteOpKind::Status,
                ))
                .child(mk_cmd(
                    "rops-mod-status",
                    "模块状态",
                    "server",
                    false,
                    false,
                    false,
                    RemoteOpKind::ModuleCommand {
                        module: mod_name,
                        action: "status".into(),
                        target: opt_target,
                        extra: None,
                    },
                )),
            1 => {
                let o_rb = owner.clone();
                let o_mrb = owner.clone();
                let mrb_mod = mod_name.clone();
                let mrb_tgt = opt_target.clone();
                h_flex()
                    .gap_2()
                    .flex_wrap()
                    .child(mk_cmd(
                        "rops-backups",
                        "列出全部备份",
                        "clock",
                        true,
                        false,
                        false,
                        RemoteOpKind::ListBackups,
                    ))
                    .child(mk_cmd(
                        "rops-mod-backups",
                        "模块备份列表",
                        "layers",
                        false,
                        false,
                        false,
                        RemoteOpKind::ModuleCommand {
                            module: mod_name,
                            action: "list-backups".into(),
                            target: opt_target,
                            extra: None,
                        },
                    ))
                    .child(
                        Button::new("rops-mod-rollback-dlg")
                            .small()
                            .outline()
                            .icon(shell::icon("rotate-ccw").size(px(12.)))
                            .label("模块回滚…")
                            .disabled(manual_lock || busy || pv.is_none())
                            .on_click(move |_, w, cx| {
                                let m = mrb_mod.clone();
                                let t = mrb_tgt.clone();
                                let _ = o_mrb.update(cx, |v, cx| {
                                    v.open_module_rollback_dialog(m, t, w, cx);
                                });
                            }),
                    )
                    .child(
                        Button::new("rops-rollback-dlg")
                            .small()
                            .danger()
                            .icon(shell::icon("rotate-ccw").size(px(12.)))
                            .label("回滚指定版本…")
                            .disabled(manual_lock || busy || pv.is_none())
                            .on_click(move |_, w, cx| {
                                let _ = o_rb.update(cx, |v, cx| v.open_rollback_dialog(w, cx));
                            }),
                    )
            }
            2 => h_flex()
                .gap_2()
                .flex_wrap()
                .child(mk_cmd(
                    "rops-logs",
                    "查看近期服务日志",
                    "file-text",
                    true,
                    false,
                    false,
                    RemoteOpKind::ServiceLogs,
                ))
                .child(mk_cmd(
                    "rops-mod-logs",
                    "模块日志",
                    "square-terminal",
                    false,
                    false,
                    false,
                    RemoteOpKind::ModuleCommand {
                        module: mod_name,
                        action: "logs".into(),
                        target: opt_target,
                        extra: None,
                    },
                )),
            _ => h_flex()
                .gap_2()
                .flex_wrap()
                .child(mk_cmd(
                    "rops-start",
                    "启动",
                    "play",
                    false,
                    false,
                    manual_lock,
                    RemoteOpKind::ModuleCommand {
                        module: mod_name.clone(),
                        action: "start".into(),
                        target: opt_target.clone(),
                        extra: None,
                    },
                ))
                .child(mk_cmd(
                    "rops-restart",
                    "重启",
                    "refresh-cw",
                    true,
                    false,
                    manual_lock,
                    RemoteOpKind::ModuleCommand {
                        module: mod_name.clone(),
                        action: "restart".into(),
                        target: opt_target.clone(),
                        extra: None,
                    },
                ))
                .child(mk_cmd(
                    "rops-stop",
                    "停止",
                    "square",
                    false,
                    true,
                    manual_lock,
                    RemoteOpKind::ModuleCommand {
                        module: mod_name,
                        action: "stop".into(),
                        target: opt_target,
                        extra: None,
                    },
                )),
        };
        body = body.child(action_row);

        if manual_lock && matches!(active_tab, 1 | 3) {
            body = body.child(shell::dialog_notice(
                "shield",
                "当前处于人工验收保护期，回滚与启停操作已拦截。",
                shell::Tone::Warning,
                cx,
            ));
        }

        // ANSI 净化输出窗口（独立 GPUI 实体）
        let _ = owner;
        body = body.child(state.remote_console.clone());

        (
            format!("服务器运维台 · {env_name}"),
            480.0,
            body.into_any_element(),
        )
    }
}
