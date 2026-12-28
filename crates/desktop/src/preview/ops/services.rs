//! 服务与终端共享运维筛选。不同实例的输入框、输出流和控制按钮永不互换。
use super::*;
use gitspace_application::services::{Launch, Stop, View};
use gitspace_domain::services::{Instance, Spec};
use gpui_kit::component::{
    input::{Input, InputState},
    resizable::{h_resizable, resizable_panel},
    tooltip::Tooltip,
};
use std::{collections::BTreeMap, time::Duration};

/// 只保留在原窗口里的输入和左右分屏关系，重启不回放。
#[derive(Default)]
pub(in crate::preview) struct Console {
    inputs: BTreeMap<String, Entity<InputState>>,
    tabs: BTreeMap<String, [Option<String>; 2]>,
    scrolls: BTreeMap<String, ScrollHandle>,
    follow: BTreeMap<String, bool>,
    /// 缓存已拼接的实例日志文本，避免渲染帧每帧 `v.lines.join("\n")`。
    joined_cache: std::cell::RefCell<BTreeMap<String, (Vec<String>, SharedString)>>,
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
        self.scrolls
            .retain(|id, _| ops.live.iter().any(|v| v.instance.id.to_string() == *id));
        self.follow
            .retain(|id, _| ops.live.iter().any(|v| v.instance.id.to_string() == *id));
        self.joined_cache
            .borrow_mut()
            .retain(|id, _| ops.live.iter().any(|v| v.instance.id.to_string() == *id));
        for v in &ops.live {
            let sid = v.instance.id.to_string();
            self.scrolls.entry(sid.clone()).or_default();
            self.follow.entry(sid.clone()).or_insert(true);
            if v.instance.terminal && v.owned {
                self.inputs.entry(sid).or_insert_with(|| {
                    cx.new(|cx| InputState::new(w, cx).placeholder("本终端单行输入 · 勿输入凭据"))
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
                        if !v.tab_active || !v.is_active_view(PrimaryView::Ops) {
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
                                        let sid = it.id.to_string();
                                        let should_follow =
                                            v.console.follow.get(&sid).copied().unwrap_or(true);
                                        if should_follow
                                            && let Some(sh) = v.console.scrolls.get(&sid)
                                        {
                                            if shell::is_scroll_near_bottom(sh) {
                                                sh.scroll_to_bottom();
                                            } else {
                                                v.console.follow.insert(sid.clone(), false);
                                            }
                                        }
                                        old.lines = lines;
                                        v.console.joined_cache.borrow_mut().remove(&sid);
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
    /// 统一托管快捷命令/交互终端后台会话与受管需求服务，采用左列表 + 右实时终端分栏。
    pub(super) fn service_body(&self, ops: &Ops, top_bar: Div, cx: &Context<Self>) -> AnyElement {
        let [left, right] = self.console.visible(ops);
        let ws_root = self.workspace_root_path().map(Path::to_path_buf);
        let short_co_label = |label: &str, cwd: &Path| -> String {
            if let Some(root) = &ws_root
                && let Ok(rel) = cwd.strip_prefix(root)
            {
                let s = rel.display().to_string();
                if let Some(tail) = s.split("__").last()
                    && !tail.is_empty()
                {
                    return tail.to_owned();
                }
                if !s.is_empty() {
                    return s;
                }
            }
            label
                .split("__")
                .last()
                .filter(|s| !s.is_empty())
                .unwrap_or(label)
                .to_owned()
        };

        // 整理后台快捷命令与终端会话（活跃命令置顶，其次就绪终端，同组按新到旧）。
        struct BgRunItem {
            id: u64,
            title: String,
            short_repo: String,
            cmd_txt: String,
            cwd_full: String,
            is_shell: bool,
            is_active_cmd: bool,
            is_run: bool,
            is_cancel: bool,
            exit_code: Option<i32>,
            ms: u64,
        }
        let mut bg_items: Vec<BgRunItem> = self
            .bg_runs
            .iter()
            .map(|r| BgRunItem {
                id: r.id,
                title: r.title.clone(),
                short_repo: short_co_label(&r.checkout_label, &r.cwd),
                cmd_txt: if r.is_shell {
                    String::new()
                } else {
                    r.display_cmd.clone()
                },
                cwd_full: r.cwd.display().to_string(),
                is_shell: r.is_shell,
                is_active_cmd: r.is_active_command(),
                is_run: r.is_running(),
                is_cancel: r.is_cancelled(cx),
                exit_code: r.exit_code(cx),
                ms: r.elapsed_ms(cx),
            })
            .collect();
        bg_items.sort_by(|a, b| {
            b.is_active_cmd
                .cmp(&a.is_active_cmd)
                .then_with(|| b.is_run.cmp(&a.is_run))
                .then_with(|| b.id.cmp(&a.id))
        });
        let has_finished_bg = bg_items.iter().any(|it| !it.is_run);

        // 判断右侧优先展示哪个 bg_run（未选中受管实例时自动选中首条运行中或最新会话）。
        let managed_selected = left.is_some() || right.is_some();
        let active_bg_id = ops
            .selected_bg_run
            .filter(|id| self.bg_runs.iter().any(|r| r.id == *id))
            .or_else(|| {
                if !managed_selected {
                    bg_items.first().map(|it| it.id)
                } else {
                    None
                }
            });

        // 左栏：分区 1（快捷命令与终端会话）+ 分区 2（受管需求服务启动器与运行实例）
        let mut left_scroll = v_flex()
            .id("svc-left-scroll")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll();

        let bg_header = shell::section_header("快捷命令与终端会话", Some(bg_items.len()), cx).when(
            has_finished_bg,
            |hdr| {
                hdr.child(
                    Button::new("svc-clear-finished-bg")
                        .xsmall()
                        .ghost()
                        .label("清理已结束")
                        .on_click(cx.listener(|v, _, _, cx| {
                            v.clear_finished_bg_runs(cx);
                        })),
                )
            },
        );
        left_scroll = left_scroll.child(bg_header);

        let saved_sessions = &self.ui_state.saved_bg_sessions;
        if !saved_sessions.is_empty() {
            let mut rec_card = v_flex()
                .mx_2()
                .mt_2()
                .p_2p5()
                .gap_2()
                .rounded(px(7.))
                .border_1()
                .border_color(cx.theme().primary.opacity(0.32))
                .bg(cx.theme().primary.opacity(0.06))
                .child(
                    h_flex()
                        .w_full()
                        .gap_1p5()
                        .items_center()
                        .child(
                            shell::icon("rotate-ccw")
                                .size(px(12.))
                                .text_color(cx.theme().primary),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_xs()
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(cx.theme().foreground)
                                .child(format!("上次退出前运行中（{}）", saved_sessions.len())),
                        )
                        .child(
                            Button::new("svc-restore-all-left")
                                .xsmall()
                                .primary()
                                .label("一键恢复")
                                .on_click(cx.listener(|v, _, w, cx| {
                                    v.restore_all_saved_bg_sessions(w, cx);
                                })),
                        )
                        .child(
                            Button::new("svc-restore-clear-left")
                                .xsmall()
                                .ghost()
                                .label("清空")
                                .on_click(cx.listener(|v, _, _, cx| {
                                    v.clear_saved_bg_sessions(cx);
                                })),
                        ),
                );
            for (idx, item) in saved_sessions.iter().enumerate() {
                let short_dir = short_co_label(&item.checkout_rel, Path::new(&item.cwd));
                rec_card = rec_card.child(
                    h_flex()
                        .w_full()
                        .px_2()
                        .py_1p5()
                        .gap_1p5()
                        .items_center()
                        .rounded(px(5.))
                        .border_1()
                        .border_color(cx.theme().border.opacity(0.7))
                        .bg(cx.theme().background.opacity(0.85))
                        .child(
                            v_flex()
                                .flex_1()
                                .min_w_0()
                                .gap(px(1.))
                                .child(
                                    h_flex()
                                        .gap_1()
                                        .items_center()
                                        .child(
                                            shell::icon(if item.is_shell {
                                                "terminal"
                                            } else {
                                                "play"
                                            })
                                            .size(px(11.))
                                            .text_color(cx.theme().muted_foreground),
                                        )
                                        .child(
                                            div()
                                                .truncate()
                                                .text_xs()
                                                .font_weight(FontWeight::MEDIUM)
                                                .child(item.title.clone()),
                                        ),
                                )
                                .child(
                                    div()
                                        .truncate()
                                        .font_family(cx.theme().mono_font_family.clone())
                                        .text_size(crate::themes::type_scale(cx).caption)
                                        .text_color(cx.theme().muted_foreground)
                                        .child(if item.is_shell {
                                            short_dir
                                        } else {
                                            format!("{short_dir} · {}", item.display_cmd)
                                        }),
                                ),
                        )
                        .child(
                            Button::new(("svc-restore-one", idx))
                                .xsmall()
                                .outline()
                                .label("启动")
                                .on_click(cx.listener(move |v, _, w, cx| {
                                    v.restore_saved_bg_session(idx, w, cx);
                                })),
                        )
                        .child(
                            Button::new(("svc-restore-drop", idx))
                                .xsmall()
                                .ghost()
                                .icon(shell::icon("x").size(px(11.)))
                                .on_click(cx.listener(move |v, _, _, cx| {
                                    v.dismiss_saved_bg_session(idx, cx);
                                })),
                        ),
                );
            }
            left_scroll = left_scroll.child(rec_card);
        }

        if !bg_items.is_empty() {
            let mut bg_list = v_flex().p_2().gap_1p5();
            for BgRunItem {
                id,
                title,
                short_repo,
                cmd_txt,
                cwd_full,
                is_shell,
                is_active_cmd,
                is_run,
                is_cancel,
                exit_code,
                ms,
            } in &bg_items
            {
                let rid = *id;
                let selected = active_bg_id == Some(rid);
                let dot: AnyElement = if *is_active_cmd {
                    shell::pulse_dot(("svc-bg-dot", rid as usize), cx.theme().success)
                        .into_any_element()
                } else if *is_shell && *is_run {
                    div()
                        .size(px(7.))
                        .flex_shrink_0()
                        .rounded_full()
                        .bg(cx.theme().success.opacity(0.65))
                        .into_any_element()
                } else if *is_cancel {
                    div()
                        .size(px(7.))
                        .flex_shrink_0()
                        .rounded_full()
                        .bg(cx.theme().warning)
                        .into_any_element()
                } else {
                    div()
                        .size(px(7.))
                        .flex_shrink_0()
                        .rounded_full()
                        .bg(match exit_code {
                            Some(0) => cx.theme().success,
                            Some(_) => cx.theme().danger,
                            None => cx.theme().muted_foreground.opacity(0.6),
                        })
                        .into_any_element()
                };
                let status_txt = if *is_active_cmd {
                    format!("运行中 {}", crate::preview::bg_jobs::format_bg_elapsed(*ms))
                } else if *is_shell && *is_run {
                    "终端就绪".into()
                } else if *is_cancel {
                    "已中止".into()
                } else {
                    match exit_code {
                        Some(0) => format!(
                            "退出 0 · {}",
                            crate::preview::bg_jobs::format_bg_elapsed(*ms)
                        ),
                        Some(c) => format!("退出 {c}"),
                        None => "已结束".into(),
                    }
                };
                let status_tone = if *is_active_cmd {
                    shell::Tone::Primary
                } else if *is_shell && *is_run {
                    shell::Tone::Neutral
                } else if *is_cancel {
                    shell::Tone::Warning
                } else if *exit_code == Some(0) {
                    shell::Tone::Success
                } else if exit_code.is_some() {
                    shell::Tone::Danger
                } else {
                    shell::Tone::Neutral
                };
                let tip_cwd = cwd_full.clone();
                let is_running_card = *is_active_cmd;
                bg_list = bg_list.child(
                    v_flex()
                        .id(("svc-bg-card", rid as usize))
                        .w_full()
                        .px_2p5()
                        .py_2()
                        .gap_1()
                        .rounded(px(7.))
                        .border_1()
                        .border_color(if selected {
                            cx.theme().primary.opacity(0.5)
                        } else {
                            cx.theme().border
                        })
                        .bg(if selected {
                            cx.theme().list_active
                        } else {
                            cx.theme().background
                        })
                        .when(!selected, |e| e.hover(|s| s.bg(cx.theme().list_hover)))
                        .cursor_pointer()
                        .tooltip(move |w, cx| Tooltip::new(tip_cwd.clone()).build(w, cx))
                        .on_click(cx.listener(move |v, _, _, cx| {
                            if let Some(o) = &mut v.ops {
                                o.selected_bg_run = Some(rid);
                                cx.notify();
                            }
                        }))
                        .child(
                            h_flex()
                                .w_full()
                                .gap_1p5()
                                .items_center()
                                .child(dot)
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .truncate()
                                        .text_xs()
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .child(title.clone()),
                                )
                                .child(shell::badge(status_txt, status_tone, cx)),
                        )
                        .child(
                            h_flex()
                                .w_full()
                                .gap_1()
                                .items_center()
                                .child(
                                    shell::icon("folder-git-2")
                                        .size(px(11.))
                                        .flex_shrink_0()
                                        .text_color(cx.theme().muted_foreground),
                                )
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .truncate()
                                        .text_size(crate::themes::type_scale(cx).caption)
                                        .text_color(cx.theme().muted_foreground)
                                        .child(short_repo.clone()),
                                ),
                        )
                        .when(!cmd_txt.is_empty(), |col| {
                            col.child(
                                div()
                                    .w_full()
                                    .truncate()
                                    .font_family(cx.theme().mono_font_family.clone())
                                    .text_size(crate::themes::type_scale(cx).caption)
                                    .text_color(cx.theme().muted_foreground.opacity(0.85))
                                    .child(format!("$ {cmd_txt}")),
                            )
                        })
                        .child(
                            h_flex()
                                .w_full()
                                .pt_0p5()
                                .gap_1()
                                .justify_end()
                                .child(
                                    Button::new(("svc-bg-git", rid as usize))
                                        .xsmall()
                                        .ghost()
                                        .label("在 Git 打开")
                                        .on_click(cx.listener(move |v, _, w, cx| {
                                            cx.stop_propagation();
                                            v.focus_bg_run(rid, w, cx);
                                        })),
                                )
                                .child(
                                    Button::new(("svc-bg-restart", rid as usize))
                                        .xsmall()
                                        .ghost()
                                        .label("重启")
                                        .on_click(cx.listener(move |v, _, w, cx| {
                                            cx.stop_propagation();
                                            v.restart_background_run(rid, w, cx);
                                        })),
                                )
                                .child(if is_running_card {
                                    Button::new(("svc-bg-stop", rid as usize))
                                        .xsmall()
                                        .outline()
                                        .label("停止")
                                        .on_click(cx.listener(move |v, _, _, cx| {
                                            cx.stop_propagation();
                                            v.stop_background_run(rid, cx);
                                        }))
                                        .into_any_element()
                                } else {
                                    Button::new(("svc-bg-close", rid as usize))
                                        .xsmall()
                                        .ghost()
                                        .label("关闭")
                                        .on_click(cx.listener(move |v, _, _, cx| {
                                            cx.stop_propagation();
                                            v.close_background_run(rid, cx);
                                        }))
                                        .into_any_element()
                                }),
                        ),
                );
            }
            left_scroll = left_scroll.child(bg_list);
        } else {
            left_scroll = left_scroll.child(
                div()
                    .px_3()
                    .py_3()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .whitespace_normal()
                    .child("暂无后台快捷命令或终端会话。在 Git 页执行快捷命令或打开内置终端后，会统一出现在这里。"),
            );
        }

        // 分区 2：受管需求服务与终端（仅在有内容时展开详情列表）
        let mut lines = v_flex().p_2().gap_1();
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
                            .py_1()
                            .gap_2()
                            .rounded(px(6.))
                            .border_1()
                            .border_color(cx.theme().border.opacity(0.6))
                            .items_center()
                            .child(shell::text(
                                ("launch-label", id),
                                format!(
                                    "{} · {} · {}",
                                    g.board.page.document.key.id, s.repo, s.name
                                ),
                            ))
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(cx.theme().muted_foreground)
                                    .child(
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
                                    .xsmall()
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
        let managed_live: Vec<_> = ops
            .live
            .iter()
            .enumerate()
            .filter(|(_, v)| ops.includes(v))
            .collect();
        if count > 0 || !managed_live.is_empty() {
            left_scroll = left_scroll.child(shell::section_header(
                "受管需求服务与终端",
                Some(managed_live.len()),
                cx,
            ));
            if count > 0 {
                left_scroll = left_scroll.child(lines);
            }
            if !managed_live.is_empty() {
                let mut tabs = v_flex().p_2().gap_1();
                for (i, v) in managed_live {
                    let it = &v.instance;
                    let active = active_bg_id.is_none()
                        && [left, right]
                            .iter()
                            .flatten()
                            .any(|x| x.instance.id == it.id);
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
                        h_flex()
                            .gap_1()
                            .items_center()
                            .child(
                                Button::new(("session", i))
                                    .xsmall()
                                    .ghost()
                                    .label(label)
                                    .when(active, |b| b.outline())
                                    .on_click(cx.listener(move |v, _, _, cx| {
                                        if let Some(o) = &mut v.ops {
                                            o.selected_bg_run = None;
                                        }
                                        v.console
                                            .tabs
                                            .insert(context.clone(), [Some(id.clone()), None]);
                                        cx.notify();
                                    })),
                            )
                            .when(
                                primary.is_some() && primary.as_ref() != Some(&other),
                                |row| {
                                    row.child(
                                        Button::new(("split-session", i))
                                            .xsmall()
                                            .ghost()
                                            .label("分屏")
                                            .on_click(cx.listener(move |v, _, _, cx| {
                                                if let Some(o) = &mut v.ops {
                                                    o.selected_bg_run = None;
                                                }
                                                v.console.tabs.insert(
                                                    scope.clone(),
                                                    [primary.clone(), Some(other.clone())],
                                                );
                                                cx.notify();
                                            })),
                                    )
                                },
                            ),
                    );
                }
                left_scroll = left_scroll.child(tabs);
            }
        }

        let left_pane = shell::pane(cx)
            .bg(cx.theme().sidebar.opacity(0.45))
            .child(left_scroll);

        // 右栏：优先展示当前选中的后台快捷命令/终端会话，其次受管需求实例
        let right_pane: Div = if let Some(run) = active_bg_id.and_then(|id| self.bg_run_by_id(id)) {
            let rid = run.id;
            let is_run = run.is_running();
            let is_cancel = run.is_cancelled(cx);
            let exit_code = run.exit_code(cx);
            let ms = run.elapsed_ms(cx);
            let term = run.terminal.clone();
            let copy_term = term.clone();
            let cwd_full = run.cwd.display().to_string();
            let cwd_short = ws_root
                .as_ref()
                .and_then(|root| run.cwd.strip_prefix(root).ok())
                .map(|rel| {
                    let s = rel.display().to_string();
                    if s.is_empty() { ".".to_owned() } else { s }
                })
                .unwrap_or_else(|| cwd_full.clone());
            let badge_txt = if is_run {
                format!(
                    "运行中 · {}",
                    crate::preview::bg_jobs::format_bg_elapsed(ms)
                )
            } else if is_cancel {
                "已中止".into()
            } else {
                match exit_code {
                    Some(0) => format!(
                        "退出 0 · {}",
                        crate::preview::bg_jobs::format_bg_elapsed(ms)
                    ),
                    Some(c) => format!("退出 {c}"),
                    None => "已结束".into(),
                }
            };
            let badge_tone = if is_run {
                shell::Tone::Primary
            } else if is_cancel {
                shell::Tone::Warning
            } else if exit_code == Some(0) {
                shell::Tone::Success
            } else if exit_code.is_some() {
                shell::Tone::Danger
            } else {
                shell::Tone::Neutral
            };
            let cwd_copy = cwd_full.clone();
            let cwd_tip = cwd_full.clone();
            let cmd_label = (!run.is_shell && !run.display_cmd.trim().is_empty())
                .then(|| run.display_cmd.clone());
            shell::pane(cx)
                .child(
                    shell::toolbar(cx)
                        .px_3()
                        .gap_1p5()
                        .child(shell::icon("terminal").size(px(14.)))
                        .child(shell::title(run.title.clone()))
                        .child(shell::badge(badge_txt, badge_tone, cx))
                        .when(is_run, |b| b.child(Spinner::new().xsmall()))
                        .child(div().flex_1())
                        .child(
                            Button::new("svc-rt-git")
                                .xsmall()
                                .ghost()
                                .icon(shell::icon("git-branch").size(px(12.)))
                                .label("跳转到 Git 终端")
                                .on_click(cx.listener(move |v, _, w, cx| {
                                    v.focus_bg_run(rid, w, cx);
                                })),
                        )
                        .child(
                            shell::tool("svc-rt-restart", "rotate-ccw", "重启此会话")
                                .xsmall()
                                .on_click(cx.listener(move |v, _, w, cx| {
                                    v.restart_background_run(rid, w, cx);
                                })),
                        )
                        .child(
                            shell::tool(
                                "svc-rt-nowrap",
                                if self.ui_state.terminal_nowrap {
                                    "move-horizontal"
                                } else {
                                    "text-wrap"
                                },
                                if self.ui_state.terminal_nowrap {
                                    "当前不换行（点击切换自动换行）"
                                } else {
                                    "切换终端不换行水平滚动（触控板左右滑或 Shift+滚轮）"
                                },
                            )
                            .xsmall()
                            .when(self.ui_state.terminal_nowrap, Button::primary)
                            .on_click(cx.listener(|v, _, _, cx| {
                                v.toggle_terminal_nowrap(cx);
                            })),
                        )
                        .child(
                            shell::tool("svc-rt-copy", "copy", "复制选区或当前终端屏幕内容")
                                .xsmall()
                                .on_click(cx.listener(move |v, _, _, cx| {
                                    let text = copy_term.read(cx).copy_selection_or_screen();
                                    if !text.is_empty() {
                                        v.copy_with_receipt(text, "已复制终端内容", cx);
                                    }
                                })),
                        )
                        .child(
                            shell::tool("svc-rt-clear", "trash", "清空终端画面与回滚缓冲")
                                .xsmall()
                                .on_click(cx.listener(move |v, _, _, cx| {
                                    v.clear_bg_run_lines(rid, cx);
                                })),
                        )
                        .when(is_run, |b| {
                            b.child(
                                Button::new("svc-rt-stop")
                                    .xsmall()
                                    .outline()
                                    .icon(shell::icon("x").size(px(11.)))
                                    .label("中止")
                                    .on_click(cx.listener(move |v, _, _, cx| {
                                        v.stop_background_run(rid, cx);
                                    })),
                            )
                        }),
                )
                .child(
                    h_flex()
                        .h(px(24.))
                        .flex_shrink_0()
                        .px_3()
                        .gap_2()
                        .items_center()
                        .border_b_1()
                        .border_color(cx.theme().border.opacity(0.5))
                        .bg(cx.theme().muted.opacity(0.16))
                        .child(
                            h_flex()
                                .id("svc-rt-cwd")
                                .flex_1()
                                .min_w_0()
                                .gap_1()
                                .items_center()
                                .cursor_pointer()
                                .text_size(crate::themes::type_scale(cx).caption)
                                .text_color(cx.theme().muted_foreground)
                                .hover(|s| s.text_color(cx.theme().foreground))
                                .tooltip(move |w, cx| {
                                    Tooltip::new(format!("{cwd_tip}\n点击复制完整路径"))
                                        .build(w, cx)
                                })
                                .on_click(cx.listener(move |v, _, _, cx| {
                                    v.copy_with_receipt(cwd_copy.clone(), "已复制终端工作目录", cx);
                                }))
                                .child(shell::icon("folder-open").size(px(11.)).flex_shrink_0())
                                .child(
                                    div()
                                        .font_family(cx.theme().mono_font_family.clone())
                                        .truncate()
                                        .child(cwd_short),
                                ),
                        )
                        .when_some(cmd_label, |row, cmd_txt| {
                            let tip = cmd_txt.clone();
                            row.child(
                                div()
                                    .id("svc-rt-cmd")
                                    .flex_shrink_0()
                                    .max_w(px(380.))
                                    .h(px(17.))
                                    .px_1p5()
                                    .rounded(px(4.))
                                    .bg(cx.theme().muted.opacity(0.75))
                                    .font_family(cx.theme().mono_font_family.clone())
                                    .text_size(crate::themes::type_scale(cx).caption)
                                    .line_height(px(17.))
                                    .text_color(cx.theme().foreground.opacity(0.82))
                                    .truncate()
                                    .tooltip(move |w, cx| Tooltip::new(tip.clone()).build(w, cx))
                                    .child(format!("$ {cmd_txt}")),
                            )
                        }),
                )
                .child(
                    div()
                        .flex_1()
                        .min_h_0()
                        .w_full()
                        .overflow_hidden()
                        .child(term),
                )
        } else if left.is_some() || right.is_some() {
            let mut panels = h_flex().min_h_0().flex_1().gap_2();
            for (i, v) in [left, right].into_iter().enumerate() {
                if let Some(v) = v {
                    panels = panels.child(self.process_panel(i, v, ops, cx));
                }
            }
            shell::pane(cx).child(panels)
        } else if !self.ui_state.saved_bg_sessions.is_empty() {
            let saved_sessions = &self.ui_state.saved_bg_sessions;
            let mut list_box = v_flex()
                .w_full()
                .max_w(px(520.))
                .rounded(px(8.))
                .border_1()
                .border_color(cx.theme().border)
                .bg(cx.theme().background.opacity(0.9))
                .overflow_hidden();
            for (i, item) in saved_sessions.iter().enumerate() {
                let short_dir = short_co_label(&item.checkout_rel, Path::new(&item.cwd));
                list_box = list_box.child(
                    h_flex()
                        .w_full()
                        .px_3()
                        .py_2()
                        .gap_2()
                        .items_center()
                        .when(i > 0, |r| {
                            r.border_t_1().border_color(cx.theme().border.opacity(0.6))
                        })
                        .child(
                            shell::icon(if item.is_shell { "terminal" } else { "play" })
                                .size(px(13.))
                                .text_color(cx.theme().primary),
                        )
                        .child(
                            v_flex()
                                .flex_1()
                                .min_w_0()
                                .gap(px(1.))
                                .child(
                                    div()
                                        .text_xs()
                                        .font_weight(FontWeight::MEDIUM)
                                        .truncate()
                                        .child(format!("{} · {short_dir}", item.title)),
                                )
                                .child(
                                    div()
                                        .text_size(crate::themes::type_scale(cx).caption)
                                        .font_family(cx.theme().mono_font_family.clone())
                                        .text_color(cx.theme().muted_foreground)
                                        .truncate()
                                        .child(if item.is_shell {
                                            "交互式终端会话".into()
                                        } else {
                                            format!("$ {}", item.display_cmd)
                                        }),
                                ),
                        )
                        .child(
                            Button::new(("svc-empty-restore-one", i))
                                .xsmall()
                                .outline()
                                .label("启动")
                                .on_click(cx.listener(move |v, _, w, cx| {
                                    v.restore_saved_bg_session(i, w, cx);
                                })),
                        ),
                );
            }
            shell::pane(cx).child(
                v_flex()
                    .flex_1()
                    .items_center()
                    .justify_center()
                    .gap_3()
                    .px_6()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_center()
                            .size(px(40.))
                            .rounded_full()
                            .bg(cx.theme().primary.opacity(0.12))
                            .child(
                                shell::icon("rotate-ccw")
                                    .size(px(18.))
                                    .text_color(cx.theme().primary),
                            ),
                    )
                    .child(
                        div()
                            .text_sm()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(format!(
                                "上次退出前有 {} 项服务或终端正在运行",
                                saved_sessions.len()
                            )),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .whitespace_normal()
                            .max_w(px(500.))
                            .child("内置终端运行在 GitSpace 进程内，重启后无法接管旧进程，但可按原工作目录与命令一键重新拉起。"),
                    )
                    .child(list_box)
                    .child(
                        h_flex()
                            .gap_2()
                            .child(
                                Button::new("svc-empty-restore-all")
                                    .small()
                                    .primary()
                                    .icon(shell::icon("rotate-ccw").size(px(13.)))
                                    .label(format!(
                                        "一键恢复全部 {} 项服务与终端",
                                        saved_sessions.len()
                                    ))
                                    .on_click(cx.listener(|v, _, w, cx| {
                                        v.restore_all_saved_bg_sessions(w, cx);
                                    })),
                            )
                            .child(
                                Button::new("svc-empty-restore-clear")
                                    .small()
                                    .outline()
                                    .label("忽略并清空")
                                    .on_click(cx.listener(|v, _, _, cx| {
                                        v.clear_saved_bg_sessions(cx);
                                    })),
                            ),
                    ),
            )
        } else {
            shell::pane(cx).child(
                v_flex()
                    .flex_1()
                    .items_center()
                    .justify_center()
                    .gap_2()
                    .child(shell::empty(
                        "terminal",
                        "暂无活跃服务或终端会话",
                        "这里统一托管两类进程：① 从运维「仓库命令」、Git 快捷命令或内置终端启动的后台会话；② 受管研发需求任务树下的常驻服务（service.*）与交互 PTY（terminal.*）。",
                        cx,
                    )),
            )
        };

        let group = h_resizable("ops-svc-columns")
            .with_state(&ops.svc_panes)
            .child(
                resizable_panel()
                    .size(px(330.))
                    .flex_grow_0()
                    .size_range(px(240.)..px(520.))
                    .child(left_pane),
            )
            .child(
                resizable_panel()
                    .size_range(px(360.)..Pixels::MAX)
                    .child(right_pane),
            );

        shell::panel(cx)
            .flex_1()
            .w_full()
            .child(top_bar)
            .child(div().flex_1().min_h_0().w_full().child(group))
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
        let sid = it.id.to_string();
        let scroll_handle = self.console.scrolls.get(&sid).cloned().unwrap_or_default();
        let sid_jump = sid.clone();
        let sid_wheel = sid.clone();
        let scroll_jump = scroll_handle.clone();
        let scroll_wheel = scroll_handle.clone();
        let joined_text = {
            let mut cache = self.console.joined_cache.borrow_mut();
            if let Some((prev_lines, text)) = cache.get(&sid)
                && *prev_lines == v.lines
            {
                text.clone()
            } else {
                let text = SharedString::from(v.lines.join("\n"));
                cache.insert(sid.clone(), (v.lines.clone(), text.clone()));
                text
            }
        };
        let log_div = div()
            .id(SharedString::from(format!("log-{}", it.id)))
            .size_full()
            .overflow_y_scroll()
            .track_scroll(&scroll_handle)
            .on_scroll(cx.listener(move |v, ev: &ScrollEvent, _, cx| {
                let dy = ev.delta.pixel_delta(px(18.)).y;
                if dy > px(0.) {
                    if v.console.follow.get(&sid_wheel).copied().unwrap_or(true) {
                        v.console.follow.insert(sid_wheel.clone(), false);
                        cx.notify();
                    }
                } else if dy < px(0.)
                    && !v.console.follow.get(&sid_wheel).copied().unwrap_or(true)
                    && shell::is_scroll_near_bottom(&scroll_wheel)
                {
                    v.console.follow.insert(sid_wheel.clone(), true);
                    cx.notify();
                }
            }))
            .p_2()
            .pr(px(16.))
            .text_sm()
            .whitespace_normal()
            .child(joined_text);
        let mut panel = v_flex()
            .flex_1()
            .min_w_0()
            .h_full()
            .p_1()
            .gap_1()
            .child(
                shell::toolbar(cx)
                    .child(shell::title(format!("{label} · {}", it.name)))
                    .child(
                        Button::new(("svc-log-latest", i))
                            .small()
                            .ghost()
                            .icon(shell::icon("arrow-down").size(px(12.)))
                            .label("最新")
                            .tooltip("跳转到最新日志并恢复自动跟随")
                            .on_click(cx.listener(move |v, _, _, cx| {
                                v.console.follow.insert(sid_jump.clone(), true);
                                scroll_jump.scroll_to_bottom();
                                cx.notify();
                            })),
                    )
                    .when_some(it.port, |bar, port| {
                        bar.child(
                            Button::new(("svc-open-url", i))
                                .small()
                                .ghost()
                                .icon(shell::icon("globe").size(px(12.)))
                                .label(format!(":{port}"))
                                .tooltip("在浏览器打开本地服务地址")
                                .on_click(move |_, _, cx| {
                                    cx.open_url(&format!("http://127.0.0.1:{port}"));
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
            .child(shell::log_scroll_box(
                SharedString::from(format!("svc-log-vbar-{}", it.id)),
                &scroll_handle,
                log_div,
            ));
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
