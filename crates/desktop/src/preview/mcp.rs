//! MCP 视图。工作区控制自己的授权，离开页面不会将旧连接改绑到新需求。
use super::*;
use gitspace_workspace::mcp::Event;
use gitspace_workspace::mcp::{Server, Target};
use gpui_kit::component::{
    input::{Input, InputState},
    resizable::{h_resizable, resizable_panel},
};
mod approval;

/// 左侧工作台主标签，拆分审计日志与单仓临时授权，避免空状态与长列表互相挤压。
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum McpTab {
    /// 全量脱敏调用审计日志。
    Audit,
    /// 单仓临时协作授权与待审替换申请。
    LocalAuth,
}

/// 审计日志结果筛选条件。
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum AuditFilter {
    /// 全部记录。
    All,
    /// 仅成功记录。
    Ok,
    /// 仅失败或拒绝记录。
    Failed,
}

/// 只保留当前区的分工选择与视图状态，切区丢弃。
pub(super) struct Panel {
    key: WorkspaceKey,
    tab: McpTab,
    audit_filter: AuditFilter,
    selected_audit: Option<gitspace_application::review::Uuid>,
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
                let previous = self.mcp.take().filter(|p| p.key == key);
                let (list, issue) = match result {
                    Ok(items) => (items, None),
                    Err(e) => (vec![], Some(e.to_string())),
                };
                let events = audit.unwrap_or_else(|e| {
                    self.error = Some(e.to_string());
                    vec![]
                });
                let has_local_or_pending = self.servers.iter().any(|s| s.scope().workspace == key);
                let (tab, audit_filter, selected_audit, selected) = match previous {
                    Some(prev) => (
                        prev.tab,
                        prev.audit_filter,
                        prev.selected_audit
                            .filter(|id| events.iter().any(|e| e.operation == *id)),
                        prev.selected.filter(|t| list.contains(t)),
                    ),
                    None => (
                        if has_local_or_pending || events.is_empty() {
                            McpTab::LocalAuth
                        } else {
                            McpTab::Audit
                        },
                        AuditFilter::All,
                        events.first().map(|e| e.operation),
                        None,
                    ),
                };
                self.mcp = Some(Panel {
                    audit: events,
                    debug: cx.new(|cx| {
                        InputState::new(w, cx).placeholder(r#"工具请求 JSON · {"name":"review"}"#)
                    }),
                    output: None,
                    _monitor: Self::watch_mcp(key, cx),
                    key,
                    tab,
                    audit_filter,
                    selected_audit,
                    selected,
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
        let root_path = entry.root.path.display().to_string();
        let owner = cx.weak_entity();
        w.open_alert_dialog(cx, move |dialog, _, cx| {
            let (owner, target, entry) = (owner.clone(), target.clone(), entry.clone());
            let perm_text = if replies {
                "允许回应开放批注，并可按策略申请替换批注所在行（每次改文件均须本人批准）"
            } else {
                "仅限读取本轮正文、规则来源、批注及允许的差异"
            };
            let body = v_flex()
                .w_full()
                .gap_3()
                .child(shell::dialog_kv_card(
                    &[
                        (
                            "需求与轮次",
                            format!("{} · 第 {} 轮", target.id, target.round),
                        ),
                        ("目标仓库", target.repo.clone()),
                        ("工作区路径", root_path.clone()),
                        ("写入权限", perm_text.to_owned()),
                        ("有效时长", "1 小时（切换页面后仍然生效）".to_owned()),
                    ],
                    false,
                    cx,
                ))
                .child(shell::dialog_notice(
                    "info",
                    "持有配置者仅可访问上述授权范围，不开放自动提交、暂存、核销、终端代输或签验。",
                    if replies {
                        shell::Tone::Warning
                    } else {
                        shell::Tone::Neutral
                    },
                    cx,
                ));
            dialog
                .title("开放本机 MCP")
                .width(px(580.))
                .child(body)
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

    /// 统计当前工作区待本人审批的返工申请数量。
    fn pending_count(&self, key: WorkspaceKey) -> usize {
        self.servers
            .iter()
            .filter(|s| s.scope().workspace == key)
            .map(|s| s.pending().len())
            .sum()
    }

    /// 顶部工作区级常驻 MCP 引导卡片。
    fn workspace_mcp_card(&self, cx: &Context<Self>) -> Div {
        let tool_count = gitspace_application::mcp::workspace::tool_names().len();
        h_flex()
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
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .text_sm()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(cx.theme().foreground)
                                    .child("工作区级常驻 MCP"),
                            )
                            .child(shell::badge(
                                format!("常驻工作区模式 · {tool_count} 个工具"),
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
                    .flex_shrink_0()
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
                    .flex_shrink_0()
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
            )
    }

    /// 左侧工作台顶部工具栏：分段切换「审计日志 / 单仓临时授权」及动态操作。
    fn mcp_toolbar(
        &self,
        p: &Panel,
        local_count: usize,
        pending_count: usize,
        duplicate: bool,
        cx: &Context<Self>,
    ) -> Div {
        let tabs = shell::segmented_wrap(cx)
            .child(
                shell::segmented_item("mcp-tab-audit", p.tab == McpTab::Audit, cx)
                    .child("审计日志")
                    .child(
                        div()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child(p.audit.len().to_string()),
                    )
                    .on_click(cx.listener(|v, _, _, cx| {
                        if let Some(p) = &mut v.mcp {
                            p.tab = McpTab::Audit;
                            cx.notify();
                        }
                    })),
            )
            .child(
                shell::segmented_item("mcp-tab-local", p.tab == McpTab::LocalAuth, cx)
                    .child("单仓临时授权")
                    .child(
                        div()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child(local_count.to_string()),
                    )
                    .when(pending_count > 0, |el| {
                        el.child(shell::badge(
                            format!("待审 {pending_count}"),
                            shell::Tone::Warning,
                            cx,
                        ))
                    })
                    .on_click(cx.listener(|v, _, _, cx| {
                        if let Some(p) = &mut v.mcp {
                            p.tab = McpTab::LocalAuth;
                            cx.notify();
                        }
                    })),
            );
        if p.tab == McpTab::Audit {
            let mut failed_count = 0usize;
            let mut ok_count = 0usize;
            for e in &p.audit {
                if approval::audit_is_ok(&e.state) {
                    ok_count += 1;
                } else if approval::audit_is_failed(&e.state) {
                    failed_count += 1;
                }
            }
            let bar = shell::toolbar(cx)
                .child(tabs)
                .child(div().flex_1())
                .child(
                    h_flex()
                        .flex_shrink_0()
                        .gap_1()
                        .items_center()
                        .child(
                            shell::pill(
                                "audit-filter-all",
                                format!("全部 {}", p.audit.len()),
                                p.audit_filter == AuditFilter::All,
                            )
                            .on_click(cx.listener(|v, _, _, cx| {
                                if let Some(p) = &mut v.mcp {
                                    p.audit_filter = AuditFilter::All;
                                    cx.notify();
                                }
                            })),
                        )
                        .child(
                            shell::pill(
                                "audit-filter-ok",
                                format!("成功 {ok_count}"),
                                p.audit_filter == AuditFilter::Ok,
                            )
                            .on_click(cx.listener(|v, _, _, cx| {
                                if let Some(p) = &mut v.mcp {
                                    p.audit_filter = AuditFilter::Ok;
                                    cx.notify();
                                }
                            })),
                        )
                        .child(
                            shell::pill(
                                "audit-filter-fail",
                                format!("失败 {failed_count}"),
                                p.audit_filter == AuditFilter::Failed,
                            )
                            .on_click(cx.listener(|v, _, _, cx| {
                                if let Some(p) = &mut v.mcp {
                                    p.audit_filter = AuditFilter::Failed;
                                    cx.notify();
                                }
                            })),
                        ),
                )
                .child(
                    Button::new("mcp-refresh")
                        .small()
                        .ghost()
                        .icon(shell::icon("refresh-cw").size(px(13.)))
                        .tooltip("刷新审计日志与可选分工")
                        .disabled(self.busy())
                        .on_click(cx.listener(|v, _, w, cx| v.open_mcp(w, cx))),
                );
            return bar;
        }
        // 单仓临时授权工具栏
        let mut bar = shell::toolbar(cx).child(tabs).child(div().flex_1());
        if local_count > 0 {
            let key = p.key;
            bar = bar.child(
                Button::new("mcp-off")
                    .small()
                    .ghost()
                    .label("关闭本区全部")
                    .on_click(cx.listener(move |v, _, _, cx| {
                        v.servers.retain(|s| s.scope().workspace != key);
                        cx.notify()
                    })),
            );
        }
        bar.child(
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
        )
    }

    /// 渲染「单仓临时授权」标签页内容（外层普通块滚动容器，空状态绝不挤压截断）。
    fn local_auth_panel(
        &self,
        p: &Panel,
        local: Vec<(usize, &Server)>,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        let mut inner = v_flex().w_full().p_3().gap_3();
        let has_local = !local.is_empty();

        if has_local {
            let mut card = v_flex()
                .w_full()
                .flex_shrink_0()
                .rounded_md()
                .border_1()
                .border_color(cx.theme().border)
                .bg(shell::elevated_bg(cx))
                .overflow_hidden()
                .child(shell::section_header("已开放连接", Some(local.len()), cx));
            for (row_idx, (i, s)) in local.into_iter().enumerate() {
                let q = s.scope();
                let op = s.operator();
                card = card.child(
                    h_flex()
                        .w_full()
                        .flex_shrink_0()
                        .px_3()
                        .py_2()
                        .gap_2()
                        .items_center()
                        .when(row_idx > 0, |el| {
                            el.border_t_1()
                                .border_color(cx.theme().border.opacity(0.55))
                        })
                        .child(shell::pulse_dot(("mcp-live", i), cx.theme().success))
                        .child(
                            shell::icon("plug")
                                .size(px(14.))
                                .flex_shrink_0()
                                .text_color(cx.theme().muted_foreground),
                        )
                        .child(
                            v_flex().flex_1().min_w_0().gap_0p5().child(
                                h_flex()
                                    .gap_1p5()
                                    .items_center()
                                    .child(
                                        div()
                                            .text_xs()
                                            .font_weight(FontWeight::MEDIUM)
                                            .truncate()
                                            .child(format!("{} · 第 {} 轮", q.request, q.round)),
                                    )
                                    .child(shell::badge(q.repo.clone(), shell::Tone::Primary, cx))
                                    .child(shell::badge(s.status(), shell::Tone::Success, cx)),
                            ),
                        )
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
            card = card.child(
                v_flex()
                    .w_full()
                    .px_3()
                    .py_2()
                    .gap_2()
                    .border_t_1()
                    .border_color(cx.theme().border.opacity(0.55))
                    .bg(cx.theme().muted.opacity(0.18))
                    .child(Input::new(&p.debug).small().disabled(self.busy()))
                    .when_some(p.output.clone(), |el, out| {
                        el.child(
                            div()
                                .w_full()
                                .p_2()
                                .rounded_md()
                                .border_1()
                                .border_color(cx.theme().border)
                                .bg(shell::elevated_bg(cx))
                                .font_family(cx.theme().mono_font_family.clone())
                                .text_xs()
                                .whitespace_normal()
                                .child(out),
                        )
                    }),
            );
            inner = inner.child(card);
        }

        if let Some(target) = &p.selected {
            let target = target.clone();
            inner = inner.child(
                h_flex()
                    .w_full()
                    .flex_shrink_0()
                    .px_3()
                    .py_2()
                    .gap_2()
                    .items_center()
                    .rounded_md()
                    .border_1()
                    .border_color(cx.theme().border)
                    .bg(cx.theme().muted.opacity(0.2))
                    .child(
                        Button::new("graph-coverage")
                            .small()
                            .outline()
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
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child(
                                p.coverage
                                    .clone()
                                    .unwrap_or_else(|| "仅查本树，不构建或同步索引".into()),
                            ),
                    ),
            );
        }

        if let Some(issue) = &p.issue {
            inner = inner.child(shell::dialog_notice(
                "circle-alert",
                issue.clone(),
                shell::Tone::Danger,
                cx,
            ));
        } else if p.list.is_empty() {
            inner = inner.child(
                v_flex()
                    .w_full()
                    .flex_shrink_0()
                    .py_10()
                    .px_6()
                    .gap_2p5()
                    .items_center()
                    .justify_center()
                    .rounded_md()
                    .border_1()
                    .border_color(cx.theme().border.opacity(0.8))
                    .bg(cx.theme().muted.opacity(0.14))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_center()
                            .size(px(40.))
                            .rounded_full()
                            .bg(cx.theme().muted.opacity(0.65))
                            .border_1()
                            .border_color(cx.theme().border.opacity(0.6))
                            .child(
                                shell::icon("plug")
                                    .size(px(18.))
                                    .text_color(cx.theme().muted_foreground),
                            ),
                    )
                    .child(
                        div()
                            .text_sm()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(cx.theme().foreground)
                            .child("暂无可选分工"),
                    )
                    .child(
                        div()
                            .max_w(px(360.))
                            .text_xs()
                            .text_center()
                            .text_color(cx.theme().muted_foreground)
                            .child(
                                "先在需求中立项并完成任务树初始化，再回到此处按单仓开放临时协作。",
                            ),
                    )
                    .child(
                        div().pt_1().child(
                            Button::new("mcp-goto-work")
                                .small()
                                .outline()
                                .icon(shell::icon("list-checks").size(px(13.)))
                                .label("前往需求视图")
                                .on_click(cx.listener(|v, _, w, cx| {
                                    v.read_work(false, w, cx);
                                })),
                        ),
                    ),
            );
        } else {
            let mut targets_card = v_flex()
                .w_full()
                .flex_shrink_0()
                .rounded_md()
                .border_1()
                .border_color(cx.theme().border)
                .bg(shell::elevated_bg(cx))
                .overflow_hidden()
                .child(shell::section_header("可选分工", Some(p.list.len()), cx));
            for (i, t) in p.list.iter().enumerate() {
                targets_card = targets_card.child(
                    shell::row(("mcp-target", i), p.selected.as_ref() == Some(t), false, cx)
                        .when(i > 0, |el| {
                            el.border_t_1().border_color(cx.theme().border.opacity(0.5))
                        })
                        .child(
                            shell::icon("git-branch")
                                .size(px(14.))
                                .flex_shrink_0()
                                .text_color(cx.theme().muted_foreground),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_xs()
                                .font_weight(FontWeight::MEDIUM)
                                .child(t.id.clone()),
                        )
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
                );
            }
            inner = inner.child(targets_card);
        }

        div()
            .id("mcp-local-scroll")
            .flex_1()
            .min_h_0()
            .w_full()
            .overflow_y_scroll()
            .child(inner)
    }

    /// 右侧检查器：选中审计记录时展示完整调用详情，并保留作用域与安全边界说明。
    fn mcp_inspector(&self, p: &Panel, cx: &Context<Self>) -> Div {
        let selected_event = if p.tab == McpTab::Audit {
            p.selected_audit
                .and_then(|id| p.audit.iter().find(|e| e.operation == id))
        } else {
            None
        };
        let inspector_title = if selected_event.is_some() {
            "调用详情"
        } else {
            "作用域与规则"
        };
        let mut content = v_flex().w_full().p_3().gap_3();

        if let Some(event) = selected_event {
            let (tone, state_label) = approval::audit_state_meta(&event.state);
            let op_id = event.operation.to_string();
            let event_for_dialog = event.clone();
            let op_for_copy = op_id.clone();
            let source_label = if event.source == "mcp-workspace" {
                "工作区常驻 (mcp-workspace)".to_owned()
            } else {
                event.source.clone()
            };
            content = content
                .child(
                    v_flex()
                        .w_full()
                        .flex_shrink_0()
                        .gap_1p5()
                        .p_2p5()
                        .rounded_md()
                        .border_1()
                        .border_color(cx.theme().border)
                        .bg(cx.theme().muted.opacity(0.2))
                        .child(
                            h_flex()
                                .gap_2()
                                .items_center()
                                .child(shell::badge(state_label, tone, cx))
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .truncate()
                                        .font_family(cx.theme().mono_font_family.clone())
                                        .text_xs()
                                        .font_weight(FontWeight::MEDIUM)
                                        .child(event.command.clone()),
                                ),
                        )
                        .child(
                            div()
                                .text_xs()
                                .text_color(cx.theme().muted_foreground)
                                .child(approval::tool_cn_label(&event.command)),
                        ),
                )
                .child(shell::dialog_kv_card(
                    &[
                        ("工具", event.command.clone()),
                        ("用途", approval::tool_cn_label(&event.command).to_owned()),
                        ("来源", source_label),
                        ("状态码", event.state.clone()),
                        ("耗时", approval::format_duration(event.millis)),
                        ("时间", approval::format_relative_time(event.at)),
                        ("操作号", op_id),
                        ("客户端", event.client.to_string()),
                        ("作用域摘要", event.scope.0.clone()),
                    ],
                    true,
                    cx,
                ))
                .child(
                    h_flex()
                        .w_full()
                        .flex_shrink_0()
                        .gap_2()
                        .child(
                            Button::new("mcp-copy-op")
                                .small()
                                .outline()
                                .flex_1()
                                .icon(shell::icon("copy").size(px(12.)))
                                .label("复制操作号")
                                .on_click(cx.listener(move |v, _, _, cx| {
                                    cx.write_to_clipboard(ClipboardItem::new_string(
                                        op_for_copy.clone(),
                                    ));
                                    v.receipt = Some("已复制审计操作号".into());
                                    cx.notify();
                                })),
                        )
                        .child(
                            Button::new("mcp-view-detail")
                                .small()
                                .outline()
                                .flex_1()
                                .icon(shell::icon("file-text").size(px(12.)))
                                .label("脱敏 JSON")
                                .on_click(move |_, w, cx| {
                                    approval::open_audit_detail_dialog(
                                        event_for_dialog.clone(),
                                        w,
                                        cx,
                                    );
                                }),
                        ),
                );
        }

        let tool_count = gitspace_application::mcp::workspace::tool_names().len();
        let ws_id = p.key.0.to_string();
        let ws_copy = ws_id.clone();
        content = content
            .child(
                div()
                    .pt_1()
                    .text_xs()
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(cx.theme().muted_foreground)
                    .child("作用域与边界"),
            )
            .child(shell::dialog_kv_card(
                &[
                    ("工作区", ws_id),
                    ("常驻工具", format!("{tool_count} 项")),
                    (
                        "选定目标",
                        p.selected
                            .as_ref()
                            .map(|t| format!("{} / {} · {}", t.id, t.round, t.repo))
                            .unwrap_or_else(|| "尚未选择".into()),
                    ),
                    (
                        "绑定顺序",
                        "scope → bind → request / review / diff / policy".into(),
                    ),
                ],
                false,
                cx,
            ))
            .child(shell::dialog_notice(
                "info",
                "不开放提交、暂存、核销、终端代输或签验。仅受信任客户端可按范围调用并留存脱敏审计。",
                shell::Tone::Neutral,
                cx,
            ))
            .child(
                Button::new("mcp-copy-ws")
                    .small()
                    .outline()
                    .w_full()
                    .icon(shell::icon("copy").size(px(12.)))
                    .label("复制工作区 ID")
                    .on_click(cx.listener(move |v, _, _, cx| {
                        cx.write_to_clipboard(ClipboardItem::new_string(ws_copy.clone()));
                        v.receipt = Some("已复制工作区 ID".into());
                        cx.notify();
                    })),
            )
            .child(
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
            );

        shell::pane(cx)
            .child(shell::toolbar(cx).child(shell::title(inspector_title)))
            .child(
                div()
                    .id("mcp-scope-details")
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .overflow_y_scroll()
                    .child(content),
            )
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
        let pending_count = self.pending_count(p.key);
        let head = self.mcp_toolbar(p, local.len(), pending_count, duplicate, cx);
        let pending = self.pending_rows(p.key, None, cx);

        let mut left_pane = shell::pane(cx).child(head);
        if !pending.is_empty() {
            left_pane = left_pane.child(
                v_flex()
                    .w_full()
                    .flex_shrink_0()
                    .border_b_1()
                    .border_color(cx.theme().warning.opacity(0.35))
                    .bg(cx.theme().warning.opacity(0.08))
                    .children(pending),
            );
        }
        left_pane = match p.tab {
            McpTab::Audit => left_pane.child(self.audit_panel(p, cx).into_any_element()),
            McpTab::LocalAuth => {
                left_pane.child(self.local_auth_panel(p, local, cx).into_any_element())
            }
        };

        let docked = self.docked(w);
        let group = h_resizable("mcp-columns")
            .with_state(&self.mcp_panes)
            .child(
                resizable_panel()
                    .size_range(px(460.)..Pixels::MAX)
                    .child(left_pane),
            )
            .child(
                resizable_panel()
                    .visible(docked)
                    .size(px(320.))
                    .flex_grow_0()
                    .size_range(px(260.)..px(500.))
                    .child(self.mcp_inspector(p, cx)),
            );

        v_flex()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .h_full()
            .overflow_hidden()
            .gap_2()
            .child(self.workspace_mcp_card(cx))
            .child(
                shell::panel(cx)
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .overflow_hidden()
                    .child(group),
            )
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
            .flex_shrink_0()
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
