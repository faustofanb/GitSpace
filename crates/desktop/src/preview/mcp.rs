//! MCP 视图。工作区控制自己的授权，离开页面不会将旧连接改绑到新需求。
use super::*;
use gitspace_workspace::mcp::Event;
use gitspace_workspace::mcp::{Server, Target};
use gpui_kit::component::{
    input::{Input, InputState},
    resizable::{h_resizable, resizable_panel},
};
mod approval;

/// 只保留当前区的分工选择，切区丢弃。
pub(super) struct Panel {
    key: WorkspaceKey,
    list: Vec<Target>,
    selected: Option<Target>,
    replies: bool,
    issue: Option<String>,
    coverage: Option<String>,
    audit: Vec<Event>,
    debug: Entity<InputState>,
    output: Option<String>,
    _monitor: Task<()>,
}
/// 新建监听和刷新列表均从同一后台调度返回。
pub(super) enum Reply {
    List(
        WorkspaceKey,
        io::Result<Vec<Target>>,
        io::Result<Vec<Event>>,
    ),
    Decision(String),
    Debug(String),
    Started(Server),
    Coverage(Target, String),
}

impl WorkspacePreview {
    /// 文档根离线也要允许用户停止原授权。
    pub(super) fn open_mcp(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let Some(p) = &self.session.profile else {
            return;
        };
        let entry = p.workspace.clone();
        self.run_read(
            Lane::Mcp,
            "核对本区分工",
            Some(entry.key.0.to_string()),
            w,
            cx,
            move |db, _| {
                Ok(Outcome::Mcp(Box::new(Reply::List(
                    entry.key,
                    db.targets(&entry),
                    db.mcp_history(entry.key),
                ))))
            },
        );
    }
    /// 同一区可开启不同仓，切换视图不改变已签发的范围。
    pub(super) fn show_mcp(&mut self, reply: Reply, w: &mut Window, cx: &mut Context<Self>) {
        match reply {
            Reply::List(key, result, audit) if self.session.catalog.active == Some(key) => {
                let selected = self.mcp.take().and_then(|p| p.selected);
                let (list, issue) = match result {
                    Ok(items) => (items, None),
                    Err(e) => (vec![], Some(e.to_string())),
                };
                self.mcp = Some(Panel {
                    audit: audit.unwrap_or_else(|e| {
                        self.error = Some(e.to_string());
                        vec![]
                    }),
                    debug: cx.new(|cx| {
                        InputState::new(w, cx).placeholder(r#"工具请求 JSON · {"name":"review"}"#)
                    }),
                    output: None,
                    _monitor: Self::watch_mcp(key, cx),
                    key,
                    selected: selected.filter(|t| list.contains(t)),
                    list,
                    replies: false,
                    issue,
                    coverage: None,
                });
                self.set_active_view(PrimaryView::Mcp, cx);
                self.focus_if_active(w, cx);
            }
            Reply::Started(s) if self.session.catalog.active == Some(s.scope().workspace) => {
                self.servers.push(s)
            }
            Reply::Decision(msg) => self.receipt = Some(msg),
            Reply::Debug(out) => {
                if let Some(p) = &mut self.mcp {
                    p.output = Some(out)
                }
            }
            Reply::Coverage(t, s) => {
                if let Some(p) = &mut self.mcp
                    && p.selected.as_ref() == Some(&t)
                {
                    p.coverage = Some(s)
                }
            }
            _ => {}
        }
        cx.notify()
    }
    /// 最终开放范围写明仓、轮次与写入类型。没有默认确认键。
    fn ask_mcp(&self, w: &mut Window, cx: &mut Context<Self>) {
        let Some(panel) = &self.mcp else {
            return;
        };
        let Some(target) = panel.selected.clone() else {
            return;
        };
        self.confirm_mcp(target, panel.replies, w, cx)
    }
    /// 需求内的目标和集中管理页使用同一份批准提示及启动命令。
    fn confirm_mcp(&self, target: Target, replies: bool, w: &mut Window, cx: &mut Context<Self>) {
        let Some(profile) = &self.session.profile else {
            return;
        };
        let entry = profile.workspace.clone();
        let desc = format!(
            "{} · 第 {} 轮 · {}\n{}\n持有配置者可读取本轮正文、规则来源、批注及允许的差异。{}有效期一小时，切换页面后仍然生效。",
            target.id,
            target.round,
            target.repo,
            entry.root.path.display(),
            if replies {
                "同时允许回应开放批注，并可按策略申请替换批注所在行。每次改文件均须本人批准。"
            } else {
                "仅限读取。"
            }
        );
        let owner = cx.weak_entity();
        w.open_alert_dialog(cx, move |dialog, _, _| {
            let (owner, target, entry) = (owner.clone(), target.clone(), entry.clone());
            dialog
                .title("开放本机 MCP")
                .description(desc.clone())
                .footer(
                    DialogFooter::new()
                        .child(
                            Button::new("mcp-cancel")
                                .small()
                                .label("取消")
                                .on_click(|_, w, cx| w.close_dialog(cx)),
                        )
                        .child(
                            Button::new("mcp-enable")
                                .small()
                                .primary()
                                .label("确认开放")
                                .on_click(move |_, w, cx| {
                                    w.close_dialog(cx);
                                    let (target, entry) = (target.clone(), entry.clone());
                                    let _ = owner.update(cx, |v, cx| {
                                        v.run("复核权限和检出", None, w, cx, move |db| {
                                            Ok(Outcome::Mcp(Box::new(Reply::Started(
                                                Server::start(db, entry, target, replies)?,
                                            ))))
                                        })
                                    });
                                }),
                        ),
                )
        });
    }
    /// 状态、配置和关停必须从本区的真实服务读取。
    pub(super) fn mcp_body(&self, p: &Panel, w: &Window, cx: &Context<Self>) -> AnyElement {
        let local = self
            .servers
            .iter()
            .enumerate()
            .filter(|(_, s)| s.scope().workspace == p.key)
            .collect::<Vec<_>>();
        let duplicate = local.iter().any(|(_, s)| {
            p.selected.as_ref().is_some_and(|t| {
                t.repo == s.scope().repo && t.id == s.scope().request && t.round == s.scope().round
            })
        });
        let mut head =
            shell::toolbar(cx).child(shell::title(format!("本机授权   ·   {}", local.len())));
        if !local.is_empty() {
            let key = p.key;
            head = head.child(
                Button::new("mcp-off")
                    .small()
                    .ghost()
                    .label("关闭本区全部")
                    .on_click(cx.listener(move |v, _, _, cx| {
                        v.servers.retain(|s| s.scope().workspace != key);
                        cx.notify()
                    })),
            )
        }
        head = head
            .child(
                shell::pill("allow-reply", "允许协作".into(), p.replies).on_click(cx.listener(
                    |v, _, _, cx| {
                        if let Some(p) = &mut v.mcp {
                            p.replies = !p.replies;
                            cx.notify()
                        }
                    },
                )),
            )
            .child(
                Button::new("mcp-start")
                    .small()
                    .primary()
                    .label("开放所选仓")
                    .disabled(self.busy() || p.selected.is_none() || duplicate)
                    .on_click(cx.listener(|v, _, w, cx| v.ask_mcp(w, cx))),
            );
        let mut list = v_flex()
            .id("mcp-list")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .children(self.pending_rows(p.key, None, cx));
        let has_local = !local.is_empty();
        if has_local {
            list = list.child(shell::section_header("已开放连接", Some(local.len()), cx));
        }
        for (i, s) in local {
            let q = s.scope();

            let op = s.operator();
            list = list.child(
                h_flex()
                    .px_3()
                    .py_1()
                    .gap_2()
                    .items_center()
                    .border_b_1()
                    .border_color(cx.theme().border.opacity(0.5))
                    .child(shell::pulse_dot(("mcp-live", i), cx.theme().success))
                    .child(shell::icon("plug").size(px(15.)))
                    .child(shell::text(
                        ("active", i),
                        format!("{} / {} · {} · {}", q.request, q.round, q.repo, s.status()),
                    ))
                    .child(
                        Button::new(("debug", i))
                            .small()
                            .ghost()
                            .label("调试")
                            .disabled(self.busy())
                            .on_click(cx.listener(move |v, _, w, cx| {
                                let Some(p) = v.mcp.as_mut() else { return };
                                let raw = p.debug.read(cx).value().to_string();
                                let op = op.clone();
                                p.output = None;
                                v.run("按连接权限调试", None, w, cx, move |_| {
                                    Ok(Outcome::Mcp(Box::new(Reply::Debug(op.debug(&raw)?))))
                                })
                            })),
                    )
                    .child(self.access_buttons(i, s, cx)),
            );
        }
        if self.servers.iter().any(|s| s.scope().workspace == p.key) {
            list = list.child(
                div()
                    .px_2()
                    .child(Input::new(&p.debug).small().disabled(self.busy())),
            );
            if let Some(out) = &p.output {
                list = list.child(shell::field(6, "调试结果 · 脱敏", out.clone(), cx))
            }
        }
        if let Some(target) = &p.selected {
            let target = target.clone();
            list = list.child(
                h_flex()
                    .px_2()
                    .py_1()
                    .gap_2()
                    .child(
                        Button::new("graph-coverage")
                            .small()
                            .ghost()
                            .label("核对独立索引")
                            .disabled(self.busy())
                            .on_click(cx.listener(move |v, _, w, cx| {
                                let Some(profile) = &v.session.profile else {
                                    return;
                                };
                                let entry = profile.workspace.clone();
                                let target = target.clone();
                                if let Some(p) = &mut v.mcp {
                                    p.coverage = None
                                }
                                v.run("核对任务树索引", None, w, cx, move |db| {
                                    let summary = db.coverage(&entry, &target)?;
                                    Ok(Outcome::Mcp(Box::new(Reply::Coverage(target, summary))))
                                })
                            })),
                    )
                    .child(shell::text(
                        "graph-current",
                        p.coverage
                            .clone()
                            .unwrap_or_else(|| "仅查本树，不构建或同步索引".into()),
                    )),
            );
        }
        if let Some(issue) = &p.issue {
            list = list.child(shell::feedback(issue.clone(), true, cx))
        } else if p.list.is_empty() {
            list = list.child(shell::empty(
                "plug",
                "暂无可选分工",
                "先在需求中立项并完成任务树初始化",
                cx,
            ))
        }
        if !p.list.is_empty() {
            list = list.child(shell::section_header("可选分工", Some(p.list.len()), cx));
        }
        for (i, t) in p.list.iter().enumerate() {
            list = list.child(
                shell::row(("mcp-target", i), p.selected.as_ref() == Some(t), false, cx)
                    .child(
                        shell::icon("git-branch")
                            .size(px(15.))
                            .text_color(cx.theme().muted_foreground),
                    )
                    .child(shell::text(("scope", i), t.id.clone()))
                    .child(shell::badge(
                        format!("第 {} 轮", t.round),
                        shell::Tone::Neutral,
                        cx,
                    ))
                    .child(shell::badge(t.repo.clone(), shell::Tone::Primary, cx))
                    .on_click(cx.listener(move |v, _, _, cx| {
                        if let Some(p) = &mut v.mcp {
                            p.selected = p.list.get(i).cloned();
                            p.coverage = None;
                            p.replies = false;
                            cx.notify()
                        }
                    })),
            )
        }
        list = list.children(self.audit_rows(p, cx));
        let docked = self.docked(w);
        let group = h_resizable("mcp-columns")
            .with_state(&self.mcp_panes)
            .child(
                resizable_panel()
                    .size_range(px(380.)..Pixels::MAX)
                    .child(shell::pane(cx).child(head).child(list)),
            )
            .child(
                resizable_panel()
                    .visible(docked)
                    .size(px(300.))
                    .flex_grow_0()
                    .size_range(px(230.)..px(480.))
                    .child(
                        shell::pane(cx)
                            .child(shell::toolbar(cx).child(shell::title("作用域")))
                            .child(
                                v_flex()
                                    .id("mcp-scope-details")
                                    .flex_1()
                                    .min_h_0()
                                    .overflow_y_scroll()
                                    .py_1()
                                    .child(shell::field(0, "工作区", p.key.0.to_string(), cx))
                                    .child(shell::field(
                                        1,
                                        "选定目标",
                                        p.selected
                                            .as_ref()
                                            .map(|t| format!("{} / {} · {}", t.id, t.round, t.repo))
                                            .unwrap_or_else(|| "尚未选择".into()),
                                        cx,
                                    ))
                                    .child(shell::field(
                                        2,
                                        "绑定顺序",
                                        "scope → bind → request / review / diff / policy".into(),
                                        cx,
                                    ))
                                    .child(shell::field(
                                        3,
                                        "限制",
                                        "不开放提交、暂存、核销、终端代输或签验".into(),
                                        cx,
                                    ))
                                    .child(
                                        div().p_3().child(
                                            Button::new("mcp-open-settings")
                                                .small()
                                                .outline()
                                                .w_full()
                                                .icon(shell::icon("settings").size(px(13.)))
                                                .label("配置 MCP 工具与权限")
                                                .on_click(cx.listener(|v, _, w, cx| {
                                                    v.open_settings_section(
                                                        crate::preview::settings::SettingsSection::Mcp,
                                                        w,
                                                        cx,
                                                    );
                                                })),
                                        ),
                                    ),
                            ),
                    ),
            );
        let ws_card = h_flex()
            .flex_shrink_0()
            .w_full()
            .px_3()
            .py_2()
            .gap_3()
            .items_center()
            .rounded(px(9.))
            .border_1()
            .border_color(cx.theme().border)
            .bg(cx.theme().muted.opacity(0.28))
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .gap_0p5()
                    .child(
                        h_flex()
                            .gap_2()
                            .items_center()
                            .child(shell::title("工作区级常驻 MCP"))
                            .child(shell::badge(
                                format!(
                                    "常驻工作区模式 · {} 个工具",
                                    gitspace_application::mcp::workspace::tool_names().len()
                                ),
                                shell::Tone::Primary,
                                cx,
                            )),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child("支持 AI 客户端直接通过 GitSpace 管理需求、状态流转、会话子文档与脚本文档及隔离工作树（含全量审计，不开放自动提交/推送）。"),
                    ),
            )
            .child(
                Button::new("copy-ws-mcp")
                    .small()
                    .outline()
                    .icon(shell::icon("copy").size(px(12.)))
                    .label("复制常驻配置")
                    .tooltip("复制 --mcp-workspace 模式配置 JSON（无需临时令牌）")
                    .on_click(cx.listener(|v, _, _, cx| {
                        match gitspace_workspace::mcp::workspace_mcp_config() {
                            Ok(cfg) => {
                                cx.write_to_clipboard(ClipboardItem::new_string(cfg));
                                v.error = None;
                                v.receipt = Some(
                                    "已复制工作区级常驻 MCP 配置，粘贴到客户端即可接入".into(),
                                );
                            }
                            Err(e) => v.error = Some(format!("生成常驻 MCP 配置失败 · {e}")),
                        }
                        cx.notify();
                    })),
            )
            .child(
                Button::new("sync-ws-mcp")
                    .small()
                    .primary()
                    .icon(shell::icon("terminal").size(px(12.)))
                    .label("一键接入客户端")
                    .tooltip("将 --mcp-workspace 常驻配置写入本机 Antigravity / Claude Code / Codex")
                    .on_click(cx.listener(|v, _, _, cx| {
                        match gitspace_workspace::mcp::sync_workspace_client_configs() {
                            Ok(list) => {
                                v.error = None;
                                v.receipt = Some(format!(
                                    "已将工作区级常驻 MCP 写入：{}（重载客户端即可生效）",
                                    list.join("、")
                                ));
                            }
                            Err(e) => v.error = Some(format!("接入客户端失败 · {e}")),
                        }
                        cx.notify();
                    })),
            );
        v_flex()
            .flex_1()
            .min_w_0()
            .h_full()
            .gap_2()
            .child(ws_card)
            .child(shell::panel(cx).flex_1().w_full().child(group))
            .into_any_element()
    }
}

impl WorkspacePreview {
    /// 按原区和建树收据寻址，关闭另一授权造成列表移动时不误操作。
    fn access_buttons(&self, i: usize, s: &Server, cx: &Context<Self>) -> Div {
        let key = s.scope().workspace;
        let checkout = s.scope().checkout;
        h_flex()
            .gap_1()
            .child(
                Button::new(("config", i))
                    .small()
                    .ghost()
                    .label("复制含凭据配置")
                    .on_click(cx.listener(move |v, _, _, cx| {
                        if let Some(s) = v.servers.get(i).filter(|s| {
                            s.scope().workspace == key && s.scope().checkout == checkout
                        }) {
                            match s.config() {
                                Ok(c) => {
                                    cx.write_to_clipboard(ClipboardItem::new_string(c));
                                    v.receipt =
                                        Some("已复制临时配置，请只交给受信任的本机客户端".into())
                                }
                                Err(e) => v.error = Some(e.to_string()),
                            }
                            cx.notify()
                        }
                    })),
            )
            .child(
                Button::new(("sync-mcp", i))
                    .small()
                    .outline()
                    .label("同步客户端")
                    .tooltip("将本次临时 MCP 凭据写入本机 Antigravity / Claude Code / Codex 配置")
                    .on_click(cx.listener(move |v, _, _, cx| {
                        if let Some(s) = v.servers.get(i).filter(|s| {
                            s.scope().workspace == key && s.scope().checkout == checkout
                        }) {
                            match s.sync_client_configs() {
                                Ok(list) => {
                                    v.error = None;
                                    v.receipt = Some(format!(
                                        "已同步 MCP 配置至：{}（在客户端重载或重连即可生效）",
                                        list.join("、")
                                    ));
                                }
                                Err(e) => v.error = Some(format!("同步 MCP 配置失败 · {e}")),
                            }
                            cx.notify()
                        }
                    })),
            )
            .child(
                Button::new(("close", i))
                    .small()
                    .ghost()
                    .label("关闭")
                    .on_click(cx.listener(move |v, _, _, cx| {
                        if v.servers.get(i).is_some_and(|s| {
                            s.scope().workspace == key && s.scope().checkout == checkout
                        }) {
                            v.servers.remove(i);
                            cx.notify()
                        }
                    })),
            )
    }
    /// 从打回行直接进入原仓审批。其他需求即使仓名和文件完全相同也不展示。
    pub(super) fn inline_collaboration(
        &self,
        r: &gitspace_application::review::Review,
        repo: &str,
        cx: &Context<Self>,
    ) -> Vec<Div> {
        let key = r.task.key.workspace;
        let mut rows = self.pending_rows(key, Some(r.tree.receipt), cx);
        if let Some((i, s)) = self
            .servers
            .iter()
            .enumerate()
            .find(|(_, s)| s.scope().workspace == key && s.scope().checkout == r.tree.receipt)
        {
            rows.push(
                v_flex()
                    .flex_shrink_0()
                    .child(shell::text("review-mcp", s.status()))
                    .child(self.access_buttons(i, s, cx)),
            );
        } else if r
            .comments()
            .any(|n| n.state == gitspace_domain::review::NoteState::Open)
            && let Some(page) = self.board.as_ref().and_then(work::Board::page)
            && let Some(t) = Target::reviewed(page, repo, r.tree.receipt)
        {
            rows.push(
                h_flex().child(
                    Button::new("review-connect")
                        .small()
                        .ghost()
                        .label("开放本仓协作")
                        .disabled(self.busy())
                        .on_click(
                            cx.listener(move |v, _, w, cx| v.confirm_mcp(t.clone(), true, w, cx)),
                        ),
                ),
            );
        }
        rows
    }
}
