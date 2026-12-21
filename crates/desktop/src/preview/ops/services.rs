//! 服务与终端共享运维筛选。不同实例的输入框、输出流和控制按钮永不互换。
use super::*;
use gitspace_application::services::{Launch, Stop, View};
use gitspace_domain::services::{Instance, Spec};
use gpui_kit::component::input::{Input, InputState};
use std::{collections::BTreeMap, time::Duration};

/// 只保留在原窗口里的输入和左右分屏关系，重启不回放。
#[derive(Default)]
pub(in crate::preview) struct Console {
    inputs: BTreeMap<String, Entity<InputState>>,
    tabs: BTreeMap<String, [Option<String>; 2]>,
    monitor: Option<Task<()>>,
}
impl Console {
    /// 使用每次启动的真实会话 ID，不能由标签名称复用输入。
    pub(super) fn bind(&mut self, ops: &Ops, w: &mut Window, cx: &mut Context<WorkspacePreview>) {
        self.monitor = None;
        self.inputs.retain(|id, _| {
            ops.live
                .iter()
                .any(|v| v.instance.id.to_string() == *id && v.owned)
        });
        for v in &ops.live {
            if v.instance.terminal && v.owned {
                self.inputs
                    .entry(v.instance.id.to_string())
                    .or_insert_with(|| {
                        cx.new(|cx| {
                            InputState::new(w, cx).placeholder("本终端单行输入 · 勿输入凭据")
                        })
                    });
            }
        }
        if ops.live.iter().any(|v| v.owned) {
            self.monitor = Some(cx.spawn(async move |owner, cx| {
                loop {
                    cx.background_executor()
                        .timer(Duration::from_millis(850))
                        .await;
                    let Ok(work) = owner.update(cx, |v, _| {
                        if !v.is_active_view(PrimaryView::Ops) {
                            return None;
                        }
                        let p = v.ops.as_ref()?;
                        if p.mode != Mode::Services || v.busy() {
                            return None;
                        }
                        let db = v.workspace_db().ok()?;
                        let items = v
                            .console
                            .visible(p)
                            .into_iter()
                            .flatten()
                            .filter(|it| it.owned)
                            .map(|v| v.instance.clone())
                            .collect::<Vec<_>>();
                        Some((db, items))
                    }) else {
                        break;
                    };
                    let Some((db, items)) = work else { continue };
                    let result = cx
                        .background_spawn(async move {
                            items
                                .into_iter()
                                .filter_map(|it| {
                                    db.process_lines(&it).ok().map(|lines| (it, lines))
                                })
                                .collect::<Vec<_>>()
                        })
                        .await;
                    if owner
                        .update(cx, |v, cx| {
                            if let Some(p) = &mut v.ops {
                                for (it, lines) in result {
                                    if let Some(old) = p.live.iter_mut().find(|v| v.instance == it)
                                        && old.lines != lines
                                    {
                                        old.lines = lines;
                                        cx.notify();
                                    }
                                }
                            }
                        })
                        .is_err()
                    {
                        break;
                    }
                }
            }));
        }
    }
    /// 输入已经成功写入后才清空当前标签。
    pub(super) fn clear(&self, id: &str, w: &mut Window, cx: &mut Context<WorkspacePreview>) {
        if let Some(s) = self.inputs.get(id) {
            s.update(cx, |s, cx| s.set_value("", w, cx))
        }
    }

    /// 过滤维度与同一工作区、需求和轮次绑定。
    fn context(ops: &Ops) -> String {
        if !ops.all
            && let Some(g) = ops.groups.get(ops.current)
        {
            let d = &g.board.page.document;
            return format!("{:?}/{:?}", d.key, d.round);
        }
        format!("{:?}/all", ops.key)
    }

    /// 关闭一侧后保留另一侧，旧标签不能成为新进程的别名。
    fn visible<'a>(&self, ops: &'a Ops) -> [Option<&'a View>; 2] {
        let choices = self.tabs.get(&Self::context(ops));
        let get = |i: usize| {
            choices.and_then(|c| c[i].as_ref()).and_then(|id| {
                ops.live
                    .iter()
                    .find(|v| ops.includes(v) && v.instance.id.to_string() == *id)
            })
        };
        let left = get(0).or_else(|| ops.live.iter().find(|v| ops.includes(v) && v.owned));
        let right = get(1).filter(|v| left.is_none_or(|l| l.instance.id != v.instance.id));
        [left, right]
    }
}
impl Ops {
    /// 已离开首页的实例仍可在本区范围核查，但不能从另一条需求发送输入。
    fn includes(&self, v: &View) -> bool {
        self.all
            || self.groups.get(self.current).is_none_or(|g| {
                let d = &g.board.page.document;
                d.key == v.instance.owner.key && d.round == Some(v.instance.owner.round)
            })
    }
}

impl WorkspacePreview {
    /// 仅读取启动信息和试占端口，交给用户核对最终命令。
    fn preview_process(&mut self, i: usize, s: Spec, w: &mut Window, cx: &mut Context<Self>) {
        let Some(g) = self.ops.as_ref().and_then(|p| p.groups.get(i)) else {
            return;
        };
        let page = g.board.page.clone();
        let catalog = self.session.catalog.clone();
        self.run("核对检出与端口", None, w, cx, move |db| {
            let plan = LocalWorkspace::new(db, catalog).preview_instance(page, s)?;
            Ok(Reply::Preview(Box::new(plan)).outcome())
        });
    }

    /// 端口隔离与数据隔离分开表述，未批准不启动程序。
    pub(super) fn confirm_launch(&self, p: Launch, w: &mut Window, cx: &mut Context<Self>) {
        let owner = cx.weak_entity();
        let it = p.instance();
        let title = format!("{} · {} · {}", it.owner.key.id, it.owner.repo, it.name);
        let label = if it.terminal {
            "打开交互 PTY"
        } else {
            "启动服务"
        };
        let cwd_str = p.cwd().display().to_string();
        let cmd_str = p.args().join(" ");
        let port_str = it
            .port
            .map(|port| port.to_string())
            .unwrap_or_else(|| "无".into());
        let deps_str = if it.dependencies.is_empty() {
            "无".into()
        } else {
            it.dependencies
                .iter()
                .map(|(name, (_, port))| format!("{name} (:{port})"))
                .collect::<Vec<_>>()
                .join("、")
        };
        let probe_str = it.probe.clone();
        let trace_lines = p.spec().trace.clone();
        let show_tech = cx.new(|_| false);
        w.open_alert_dialog(cx, move |dialog, _, cx| {
            let (owner, p) = (owner.clone(), p.clone());
            let body = v_flex()
                .w_full()
                .gap_3()
                .child(shell::dialog_kv_card(
                    &[
                        ("工作目录", cwd_str.clone()),
                        ("执行命令", cmd_str.clone()),
                        ("本机端口", port_str.clone()),
                        ("探针地址", probe_str.clone()),
                        ("依赖服务", deps_str.clone()),
                    ],
                    true,
                    cx,
                ))
                .child(shell::dialog_fingerprint_toggle(
                    "svc-start-tech",
                    "配置来源与核对信息",
                    show_tech.clone(),
                    vec![],
                    trace_lines.clone(),
                    cx,
                ))
                .child(shell::dialog_notice(
                    "triangle-alert",
                    "仅运行已信任的前台程序。数据库、租户、缓存和设备隔离未经验证。端口隔离不能证明数据安全。请勿在终端输入凭据。",
                    shell::Tone::Warning,
                    cx,
                ));
            dialog
                .width(px(620.))
                .title(title.clone())
                .child(body)
                .footer(DialogFooter::new()
                    .child(Button::new("abort-process").small().label("取消").on_click(|_,w,cx|w.close_dialog(cx)))
                    .child(Button::new("launch").small().primary().label(label).on_click(move|_,w,cx|{
                        w.close_dialog(cx);
                        let p=p.clone();
                        let _=owner.update(cx,|v,cx|{
                            let catalog=v.session.catalog.clone();
                            if let Some(ops)=&v.ops{
                                v.console.tabs.insert(Console::context(ops),[Some(p.instance().id.to_string()),None]);
                            }
                            v.run("启动并核实归属",None,w,cx,move|db|{
                                LocalWorkspace::new(db,catalog).start_instance(&p)?;
                                Ok(Reply::Reload.outcome())
                            });
                        });
                    })))
        });
    }

    /// 范围动作仅覆盖同一轮次，弹窗列出逐实例 PID 与排除项。
    fn confirm_stop(&self, it: &Instance, all: bool, w: &mut Window, cx: &mut Context<Self>) {
        let Some(ops) = &self.ops else { return };
        let plan = Stop::plan(&ops.live, it, all, ops.manual);
        let key = ops.key;
        let mut rows = vec![];
        for (verb, tone, group) in [
            ("停止", shell::Tone::Danger, plan.selected()),
            ("排除", shell::Tone::Neutral, plan.excluded()),
        ] {
            for v in group {
                let pid = v
                    .process
                    .as_ref()
                    .map(|p| format!("PID {}", p.pid))
                    .unwrap_or_else(|| "无 PID".into());
                let port = v
                    .port
                    .map(|pt| format!(":{pt}"))
                    .unwrap_or_else(|| "无端口".into());
                rows.push((
                    verb,
                    tone,
                    format!(
                        "{} 第 {} 轮 · {}/{}",
                        v.owner.key.id, v.owner.round, v.owner.repo, v.name
                    ),
                    format!("{pid} · {port}"),
                ));
            }
        }
        let owner = cx.weak_entity();
        w.open_alert_dialog(cx, move |dialog, _, cx| {
            let (owner, plan) = (owner.clone(), plan.clone());
            let mut list = v_flex().w_full().gap_1();
            for (idx, (verb, tone, label, meta)) in rows.iter().enumerate() {
                list = list.child(
                    h_flex()
                        .id(("stop-row", idx))
                        .w_full()
                        .px_2()
                        .py_1p5()
                        .gap_2()
                        .items_center()
                        .when(idx > 0, |r| {
                            r.border_t_1().border_color(cx.theme().border.opacity(0.45))
                        })
                        .child(shell::badge(*verb, *tone, cx))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_xs()
                                .font_weight(FontWeight::MEDIUM)
                                .child(label.clone()),
                        )
                        .child(
                            div()
                                .flex_shrink_0()
                                .font_family(cx.theme().mono_font_family.clone())
                                .text_xs()
                                .text_color(cx.theme().muted_foreground)
                                .child(meta.clone()),
                        ),
                );
            }
            dialog
                .width(px(600.))
                .title("核对范围与归属")
                .child(
                    v_flex()
                        .w_full()
                        .gap_3()
                        .child(shell::dialog_scroll_card("stop-list", px(300.), list, cx))
                        .child(shell::dialog_notice(
                            "info",
                            "仅向可确认归属的进程组发送终止信号。保留项、被依赖项和失联实例均排除。",
                            shell::Tone::Neutral,
                            cx,
                        )),
                )
                .footer(
                    DialogFooter::new()
                        .child(
                            Button::new("abort-stop")
                                .small()
                                .label("取消")
                                .on_click(|_, w, cx| w.close_dialog(cx)),
                        )
                        .child(
                            Button::new("confirm-stop")
                                .small()
                                .label("确认停止")
                                .disabled(plan.selected().is_empty())
                                .on_click(move |_, w, cx| {
                                    w.close_dialog(cx);
                                    let plan = plan.clone();
                                    let _ = owner.update(cx, |v, cx| {
                                        v.run("复核并停止原进程", None, w, cx, move |db| {
                                            db.stop_instances(key, &plan)?;
                                            Ok(Reply::Reload.outcome())
                                        })
                                    });
                                }),
                        ),
                )
        });
    }

    /// 以原标签捕获实例，不使用最后聚焦对象代替审批上下文。
    fn send_line(&mut self, it: Instance, w: &mut Window, cx: &mut Context<Self>) {
        let id = it.id.to_string();
        let Some(input) = self.console.inputs.get(&id) else {
            return;
        };
        let Some(ops) = &self.ops else { return };
        let Some(g) = ops.groups.iter().find(|g| {
            g.board.page.document.key == it.owner.key
                && g.board.page.document.round == Some(it.owner.round)
        }) else {
            return;
        };
        let page = g.board.page.clone();
        let line = input.read(cx).value().to_string();
        let catalog = self.session.catalog.clone();
        self.run("核对并写入本终端", None, w, cx, move |db| {
            LocalWorkspace::new(db, catalog).terminal_line(&page, &it, &line)?;
            Ok(Reply::Sent(id).outcome())
        });
    }
}

impl WorkspacePreview {
    /// 在原筛选器内列已配置动作和真实实例；左右两侧均保留各自输入框。
    pub(super) fn service_body(&self, ops: &Ops, main: Div, cx: &Context<Self>) -> AnyElement {
        let [left, right] = self.console.visible(ops);
        let mut lines = v_flex()
            .id("service-launchers")
            .max_h(px(164.))
            .flex_shrink_0()
            .overflow_y_scroll()
            .gap_1()
            .p_1();
        let mut count = 0usize;
        for (i, g) in ops.groups.iter().enumerate() {
            if !ops.all && ops.current != i {
                continue;
            }
            for root in g.board.roots.values() {
                for spec in &root.services {
                    let id = count;
                    count += 1;
                    let label = if spec.terminal {
                        "新终端"
                    } else {
                        "启动服务"
                    };
                    let s = spec.clone();
                    lines = lines.child(
                        h_flex()
                            .px_2()
                            .gap_2()
                            .flex_shrink_0()
                            .child(shell::text(
                                ("launch-label", id),
                                format!(
                                    "{} · {} · {}",
                                    g.board.page.document.key.id, s.repo, s.name
                                ),
                            ))
                            .child(
                                div().text_xs().child(
                                    if !s.permitted {
                                        "策略未授权"
                                    } else if !root.ready {
                                        "待安装"
                                    } else if s.terminal {
                                        "PTY"
                                    } else {
                                        &s.probe
                                    }
                                    .to_owned(),
                                ),
                            )
                            .child(
                                Button::new(("launch-spec", id))
                                    .small()
                                    .outline()
                                    .label(label)
                                    .disabled(
                                        !root.ready || ops.manual || !s.permitted || self.busy(),
                                    )
                                    .on_click(cx.listener(move |v, _, w, cx| {
                                        v.preview_process(i, s.clone(), w, cx)
                                    })),
                            ),
                    );
                }
            }
            for (repo, reason) in &g.board.issues {
                lines = lines.child(div().px_2().text_xs().child(format!("{repo} · {reason}")));
            }
        }
        if count == 0 {
            lines = lines.child(
                v_flex()
                    .w_full()
                    .p_3()
                    .gap_2()
                    .child(
                        div()
                            .text_xs()
                            .font_weight(FontWeight::MEDIUM)
                            .child("暂无已装配的长驻开发服务或交互终端"),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .whitespace_normal()
                            .child("「服务与终端」用于托管研发需求任务树下的常驻进程（如后端/前端 dev server）与交互 PTY 终端；需要在策略中配置 service.* 或 terminal.* 并创建研发需求任务树后自动装配。"),
                    )
                    .child(
                        h_flex()
                            .gap_2()
                            .pt_1()
                            .child(
                                Button::new("svc-goto-repos")
                                    .xsmall()
                                    .outline()
                                    .label("前往仓库命令")
                                    .on_click(cx.listener(|v, _, _, cx| {
                                        if let Some(o) = &mut v.ops {
                                            o.mode = Mode::Repos;
                                            cx.notify();
                                        }
                                    })),
                            )
                            .child(
                                Button::new("svc-goto-policy")
                                    .xsmall()
                                    .ghost()
                                    .label("前往策略设置")
                                    .on_click(cx.listener(|v, _, w, cx| {
                                        v.open_settings(w, cx);
                                    })),
                            ),
                    ),
            );
        }
        let mut tabs = h_flex()
            .id("instance-tabs")
            .gap_1()
            .p_1()
            .flex_shrink_0()
            .overflow_x_scroll();
        for (i, v) in ops.live.iter().enumerate().filter(|(_, v)| ops.includes(v)) {
            let it = &v.instance;
            let active = [left, right]
                .iter()
                .flatten()
                .any(|v| v.instance.id == it.id);
            let context = Console::context(ops);
            let id = it.id.to_string();
            let (scope, other) = (context.clone(), id.clone());
            let primary = left.map(|l| l.instance.id.to_string());
            let label = format!(
                "{} · {} / {} · {}",
                it.owner.key.id,
                it.owner.repo,
                it.name,
                it.process
                    .as_ref()
                    .map(|p| p.pid.to_string())
                    .unwrap_or_else(|| "待核".into())
            );
            tabs = tabs.child(
                Button::new(("session", i))
                    .small()
                    .ghost()
                    .label(label)
                    .when(active, |b| b.outline())
                    .on_click(cx.listener(move |v, _, _, cx| {
                        v.console
                            .tabs
                            .insert(context.clone(), [Some(id.clone()), None]);
                        cx.notify();
                    })),
            );
            if primary.is_some() && primary.as_ref() != Some(&other) {
                tabs = tabs.child(
                    Button::new(("split-session", i))
                        .small()
                        .ghost()
                        .label("分屏")
                        .on_click(cx.listener(move |v, _, _, cx| {
                            v.console
                                .tabs
                                .insert(scope.clone(), [primary.clone(), Some(other.clone())]);
                            cx.notify();
                        })),
                );
            }
        }
        let mut main = main.child(lines).child(tabs);
        if left.is_none() && right.is_none() {
            main = main.child(shell::empty(
                "terminal",
                "选择实例",
                "服务日志只读，PTY 接受本人单行输入。切走视图不会停止进程。",
                cx,
            ));
        } else {
            let mut panels = h_flex().min_h_0().flex_1().gap_2();
            for (i, v) in [left, right].into_iter().enumerate() {
                if let Some(v) = v {
                    panels = panels.child(self.process_panel(i, v, ops, cx));
                }
            }
            main = main.child(panels)
        }
        shell::panel(cx)
            .flex_1()
            .w_full()
            .child(main)
            .into_any_element()
    }

    /// 展示原目录和归属，缺原身份时禁止代输或结束。
    fn process_panel(&self, i: usize, v: &View, ops: &Ops, cx: &Context<Self>) -> Div {
        let it = &v.instance;
        let (copy, stop, all) = (it.clone(), it.clone(), it.clone());
        let busy = self.busy();
        let label = if it.terminal {
            "终端"
        } else {
            "只读日志"
        };
        let group = ops.groups.iter().find(|g| {
            g.board.page.document.key == it.owner.key
                && g.board.page.document.round == Some(it.owner.round)
        });
        let cwd = group
            .and_then(|g| g.board.roots.get(&it.owner.repo))
            .filter(|r| r.binding.receipt == it.owner.receipt)
            .map(|r| r.cwd.display().to_string());
        let mut panel = v_flex()
            .flex_1()
            .min_w_0()
            .h_full()
            .p_1()
            .gap_1()
            .child(
                shell::toolbar(cx)
                    .child(shell::title(format!("{label} · {}", it.name)))
                    .when_some(it.port, |bar, port| {
                        bar.child(
                            Button::new(("svc-open-url", i))
                                .small()
                                .ghost()
                                .icon(shell::icon("globe").size(px(12.)))
                                .label(format!(":{port}"))
                                .tooltip("在浏览器打开本地服务地址")
                                .on_click(move |_, _, _| {
                                    let _ = std::process::Command::new("open")
                                        .arg(format!("http://127.0.0.1:{port}"))
                                        .spawn();
                                }),
                        )
                    })
                    .when_some(cwd.clone(), |bar, dir| {
                        let repo = it.owner.repo.clone();
                        bar.child(
                            Button::new(("svc-open-term", i))
                                .small()
                                .ghost()
                                .icon(shell::icon("square-terminal").size(px(12.)))
                                .tooltip("在默认终端打开此服务工作目录")
                                .on_click(cx.listener(move |v, _, _, cx| {
                                    v.open_path_in_external(
                                        PathBuf::from(&dir),
                                        &repo,
                                        None,
                                        None,
                                        true,
                                        cx,
                                    );
                                })),
                        )
                    })
                    .child(
                        Button::new(("keep", i))
                            .small()
                            .ghost()
                            .label(if it.keep { "解除保留" } else { "保留" })
                            .disabled(busy || it.ended || ops.manual && it.keep)
                            .on_click(cx.listener(move |v, _, w, cx| {
                                let it = copy.clone();
                                v.run("更新实例保留状态", None, w, cx, move |db| {
                                    db.retain_instance(&it)?;
                                    Ok(Reply::Reload.outcome())
                                });
                            })),
                    )
                    .child(
                        Button::new(("stop", i))
                            .small()
                            .outline()
                            .label("停止")
                            .disabled(busy || ops.manual || !v.owned || it.keep)
                            .on_click(
                                cx.listener(move |v, _, w, cx| v.confirm_stop(&stop, false, w, cx)),
                            ),
                    )
                    .child(
                        Button::new(("stop-round", i))
                            .small()
                            .outline()
                            .label("停止本轮")
                            .disabled(busy || ops.manual)
                            .on_click(
                                cx.listener(move |v, _, w, cx| v.confirm_stop(&all, true, w, cx)),
                            ),
                    ),
            )
            .child(div().px_2().text_xs().child(format!(
                "{} · {} · {} · {}",
                it.owner.key.id,
                it.owner.repo,
                v.note,
                it.port.map(|p| p.to_string()).unwrap_or_default()
            )))
            .child(shell::text(
                ("instance-dir", i),
                cwd.clone().unwrap_or_else(|| "原检出待核对".into()),
            ))
            .child(
                div()
                    .id(SharedString::from(format!("log-{}", it.id)))
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .p_2()
                    .text_sm()
                    .child(v.lines.join("\n")),
            );
        if let Some(input) = self.console.inputs.get(&it.id.to_string())
            && it.terminal
            && v.owned
        {
            let instance = it.clone();
            let blocked = busy || ops.manual || cwd.is_none();
            panel =
                panel.child(
                    h_flex()
                        .gap_1()
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .child(Input::new(input).small().disabled(blocked)),
                        )
                        .child(
                            Button::new(("send", i))
                                .small()
                                .primary()
                                .label("发送")
                                .disabled(blocked)
                                .on_click(cx.listener(move |v, _, w, cx| {
                                    v.send_line(instance.clone(), w, cx)
                                })),
                        ),
                );
        }
        panel
    }
}
