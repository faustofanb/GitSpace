//! 本区待审申请优先，完整行仅在本人打开确认框时展示；审计列表采用结构化表格式视图。
use super::*;
use gitspace_application::mcp::approval::Ticket;
use gitspace_workspace::mcp::Operator;
use std::time::{Duration, SystemTime};

/// 将工具标识映射为简短中文用途标签（覆盖工作区常驻工具与单仓协作工具）。
pub(super) fn tool_cn_label(command: &str) -> &'static str {
    match command {
        // 工作区级常驻 MCP 工具
        "workflow_guide_get" => "读取内置工作流指引",
        "workspace_list" => "列出已登记工作区",
        "workspace_overview" => "查看工作区概况",
        "workspace_refresh" => "触发工作区刷新",
        "requirement_list" => "列出需求",
        "requirement_get" => "查看需求详情",
        "requirement_create" => "新建需求",
        "requirement_set_state" => "更新需求状态",
        "requirement_set_tags" => "更新需求标签",
        "requirement_plan_draft" => "提交需求立项草案",
        "requirement_doc_list" => "列出需求子文档",
        "requirement_doc_upsert" => "写入需求子文档",
        "requirement_handoff_get" => "读取需求交接上下文",
        "requirement_handoff_compact" => "压缩更新需求交接",
        "requirement_asset_attach" => "追加原始需求与附件",
        "requirement_version_history" => "查看需求版本与差异",
        "requirement_version_record" => "记录需求变更版本",
        "checkpoint_create" => "创建 AI 编码检查点",
        "checkpoint_list" => "列出编码检查点",
        "checkpoint_diff" => "比较检查点差异",
        "doc_config_get" => "读取文档配置",
        "doc_search" => "检索文档",
        "doc_read" => "读取文档内容",
        "doc_upsert" => "写入文档",
        "worktree_list" => "列出隔离工作树",
        "worktree_create" => "创建隔离工作树",
        "repo_status" => "查询仓库状态",
        "git_sync_status" => "查看多仓同步态势",
        "git_diff_summary" => "查看差异统计",
        "git_log_recent" => "查看近期提交",
        "ops_command_list" => "列出运维命令",
        "ops_command_upsert" => "保存运维命令",
        "ops_command_set_state" => "切换运维命令状态",
        "ops_command_run" => "执行运维命令",
        "cicd_status" => "查看流水线状态",
        "cicd_run_logs" => "查看流水线日志",
        "cicd_run_get" => "查看流水线运行详情",
        "cicd_resume_plan" => "查看流水线恢复计划",
        "cicd_execution_plan" => "预览流水线执行计划",
        "cicd_change_plan" => "预览流水线配置变更",
        "cicd_change_apply" => "应用流水线配置变更",
        // 单仓临时协作 MCP 工具
        "scope" => "查看授权范围",
        "bind" => "绑定会话摘要",
        "request" => "读取本轮需求",
        "review" => "查看变更与批注",
        "diff" => "读取文本差异",
        "policy" => "读取规则来源",
        "reply" => "回应开放批注",
        "propose" => "申请行级返工",
        "proposal_status" => "查询返工状态",
        "cancel" => "撤销待审返工",
        "codegraph" => "检索代码图谱（已停用）",
        // 协议事件
        "initialize" => "协议握手初始化",
        "tools/list" => "拉取工具列表",
        "ping" => "连接心跳探测",
        "protocol" => "协议控制消息",
        "denied" => "未授权或非法调用",
        _ => "MCP 调用",
    }
}

/// 判定审计状态是否成功。
pub(super) fn audit_is_ok(state: &str) -> bool {
    state == "ok"
}

/// 判定审计状态是否失败或被拒绝。
pub(super) fn audit_is_failed(state: &str) -> bool {
    state != "ok" && state != "started"
}

/// 将审计结果状态码映射为语义色调与简洁中文标签。
pub(super) fn audit_state_meta(state: &str) -> (shell::Tone, &'static str) {
    match state {
        "ok" => (shell::Tone::Success, "成功"),
        "started" => (shell::Tone::Neutral, "进行中"),
        "protocol_error" => (shell::Tone::Danger, "协议错"),
        "denied" => (shell::Tone::Danger, "已拒绝"),
        "STALE_CONTEXT" => (shell::Tone::Warning, "已过期"),
        _ => (shell::Tone::Danger, "失败"),
    }
}

/// 格式化耗时：小于 1 秒显示毫秒，否则保留 1 位小数秒。
pub(super) fn format_duration(millis: u128) -> String {
    if millis < 1000 {
        format!("{millis} ms")
    } else {
        format!("{:.1} s", millis as f64 / 1000.0)
    }
}

/// 将本机时间戳格式化为简短相对时间。
pub(super) fn format_relative_time(at: SystemTime) -> String {
    let Ok(elapsed) = at.elapsed() else {
        return "刚刚".into();
    };
    let secs = elapsed.as_secs();
    if secs < 15 {
        "刚刚".into()
    } else if secs < 60 {
        format!("{secs} 秒前")
    } else if secs < 3600 {
        format!("{} 分钟前", secs / 60)
    } else if secs < 86400 {
        format!("{} 小时前", secs / 3600)
    } else {
        format!("{} 天前", secs / 86400)
    }
}

/// 打开统一的脱敏调用详情弹窗，支持内部滚动与一键复制 JSON。
pub(super) fn open_audit_detail_dialog(event: Event, w: &mut Window, cx: &mut App) {
    let Ok(detail) = event.details() else {
        return;
    };
    let (tone, state_label) = audit_state_meta(&event.state);
    let command = event.command.clone();
    let op_id = event.operation.to_string();
    let millis = event.millis;
    w.open_dialog(cx, move |d, _, cx| {
        let json_for_copy = detail.clone();
        let body = v_flex()
            .w_full()
            .gap_3()
            .child(
                h_flex()
                    .w_full()
                    .flex_shrink_0()
                    .gap_2()
                    .items_center()
                    .child(shell::badge(state_label, tone, cx))
                    .child(
                        div()
                            .font_family(cx.theme().mono_font_family.clone())
                            .text_xs()
                            .font_weight(FontWeight::MEDIUM)
                            .child(command.clone()),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child(tool_cn_label(&command)),
                    )
                    .child(
                        div()
                            .flex_shrink_0()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child(format_duration(millis)),
                    ),
            )
            .child(shell::dialog_kv_card(
                &[("操作号", op_id.clone())],
                true,
                cx,
            ))
            .child(shell::dialog_scroll_card(
                "mcp-audit-detail-scroll",
                px(360.),
                div()
                    .w_full()
                    .font_family(cx.theme().mono_font_family.clone())
                    .text_xs()
                    .line_height(px(18.))
                    .whitespace_normal()
                    .child(detail.clone()),
                cx,
            ));
        d.title("调用详情 · 脱敏")
            .width(px(640.))
            .child(body)
            .footer(
                DialogFooter::new()
                    .child(
                        Button::new("audit-detail-copy")
                            .small()
                            .outline()
                            .icon(shell::icon("copy").size(px(12.)))
                            .label("复制脱敏 JSON")
                            .on_click(move |_, _, cx| {
                                cx.write_to_clipboard(ClipboardItem::new_string(
                                    json_for_copy.clone(),
                                ));
                            }),
                    )
                    .child(
                        Button::new("audit-detail-close")
                            .small()
                            .primary()
                            .label("关闭")
                            .on_click(|_, w, cx| w.close_dialog(cx)),
                    ),
            )
    });
}

impl WorkspacePreview {
    /// 离开页面时自动释放监听任务。面板只拉取原区审计，不触发扫描或索引。
    pub(super) fn watch_mcp(key: WorkspaceKey, cx: &mut Context<Self>) -> Task<()> {
        cx.spawn(async move |owner, cx| {
            loop {
                cx.background_executor().timer(Duration::from_secs(2)).await;
                let Ok(db_opt) = owner.update(cx, |v, _| {
                    if !v.tab_active || !v.is_active_view(PrimaryView::Mcp) {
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
                            let mut changed = false;
                            match result {
                                Ok(history) => {
                                    let next_sel = p
                                        .selected_audit
                                        .filter(|id| history.iter().any(|e| e.operation == *id));
                                    if p.audit != history || p.selected_audit != next_sel {
                                        p.selected_audit = next_sel;
                                        p.audit = history;
                                        changed = true;
                                    }
                                }
                                Err(e) => {
                                    let msg = e.to_string();
                                    if v.error.as_deref() != Some(msg.as_str()) {
                                        v.error = Some(msg);
                                        changed = true;
                                    }
                                }
                            }
                            if changed {
                                cx.notify();
                            }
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
                        .px_3()
                        .gap_2()
                        .py_1p5()
                        .items_center()
                        .child(shell::badge(
                            format!("待审 {}s", t.remaining()),
                            shell::Tone::Warning,
                            cx,
                        ))
                        .child(div().flex_1().min_w_0().truncate().text_xs().child(format!(
                            "{label} · {} #{}",
                            t.path.display(),
                            t.line
                        )))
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

    /// 结构化审计日志表格：固定表头 + 外层普通块滚动容器，不使用易遮挡右侧栏的长 Tooltip。
    pub(super) fn audit_panel(&self, p: &Panel, cx: &Context<Self>) -> Div {
        let filtered: Vec<&Event> = p
            .audit
            .iter()
            .filter(|e| match p.audit_filter {
                AuditFilter::All => true,
                AuditFilter::Ok => audit_is_ok(&e.state),
                AuditFilter::Failed => audit_is_failed(&e.state),
            })
            .collect();

        let header = h_flex()
            .w_full()
            .h(px(30.))
            .flex_shrink_0()
            .px_3()
            .gap_2()
            .items_center()
            .bg(cx.theme().muted.opacity(0.28))
            .border_b_1()
            .border_color(cx.theme().border)
            .text_xs()
            .font_weight(FontWeight::MEDIUM)
            .text_color(cx.theme().muted_foreground)
            .child(div().w(px(62.)).flex_shrink_0().child("状态"))
            .child(div().flex_1().min_w_0().child("工具与用途"))
            .child(div().w(px(86.)).flex_shrink_0().child("来源"))
            .child(div().w(px(68.)).flex_shrink_0().text_right().child("耗时"))
            .child(div().w(px(74.)).flex_shrink_0().text_right().child("时间"))
            .child(
                div()
                    .w(px(76.))
                    .flex_shrink_0()
                    .text_right()
                    .child("操作号"),
            )
            .child(div().w(px(46.)).flex_shrink_0().text_right().child("操作"));

        let content: AnyElement = if filtered.is_empty() {
            let (title, note) = if p.audit.is_empty() {
                (
                    "暂无审计记录",
                    "当 AI 客户端通过工作区常驻 MCP 或单仓临时授权调用工具时，脱敏记录将自动显示在此。",
                )
            } else {
                (
                    "当前筛选下无匹配记录",
                    "切换顶部「全部 / 成功 / 失败」筛选条件以查看其它记录。",
                )
            };
            v_flex()
                .w_full()
                .flex_shrink_0()
                .py_12()
                .px_6()
                .gap_2()
                .items_center()
                .justify_center()
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_center()
                        .size(px(38.))
                        .rounded_full()
                        .bg(cx.theme().muted.opacity(0.6))
                        .border_1()
                        .border_color(cx.theme().border.opacity(0.6))
                        .child(
                            shell::icon("file-text")
                                .size(px(16.))
                                .text_color(cx.theme().muted_foreground),
                        ),
                )
                .child(
                    div()
                        .text_sm()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(cx.theme().foreground)
                        .child(title),
                )
                .child(
                    div()
                        .max_w(px(360.))
                        .text_xs()
                        .text_center()
                        .text_color(cx.theme().muted_foreground)
                        .child(note),
                )
                .into_any_element()
        } else {
            let rows_data: Vec<_> = filtered.into_iter().cloned().collect();
            let row_count = rows_data.len();
            let selected_audit = p.selected_audit;
            uniform_list(
                "mcp-audit-uniform-list",
                row_count,
                cx.processor(move |_, range: std::ops::Range<usize>, _, cx| {
                    let mut out = Vec::with_capacity(range.len());
                    for i in range {
                        let Some(e) = rows_data.get(i) else {
                            continue;
                        };
                        let (tone, state_label) = audit_state_meta(&e.state);
                        let is_selected = selected_audit == Some(e.operation);
                        let is_workspace_src = e.source == "mcp-workspace";
                        let op_uuid = e.operation;
                        let op_short: String = op_uuid.to_string().chars().take(8).collect();
                        let slow = e.millis >= 5000;
                        let duration_color = if slow {
                            cx.theme().warning
                        } else {
                            cx.theme().muted_foreground
                        };
                        let event_for_detail = e.clone();

                        let row = h_flex()
                            .id(("audit-row", i))
                            .w_full()
                            .h(px(38.))
                            .flex_shrink_0()
                            .px_3()
                            .gap_2()
                            .items_center()
                            .cursor_pointer()
                            .border_b_1()
                            .border_color(cx.theme().border.opacity(0.45))
                            .when(is_selected, |el| el.bg(cx.theme().accent.opacity(0.65)))
                            .when(!is_selected, |el| {
                                el.hover(|s| s.bg(cx.theme().muted.opacity(0.35)))
                            })
                            .on_click(cx.listener(move |v, _, _, cx| {
                                if let Some(p) = &mut v.mcp {
                                    p.selected_audit = Some(op_uuid);
                                    cx.notify();
                                }
                            }))
                            .child(
                                div()
                                    .w(px(62.))
                                    .flex_shrink_0()
                                    .flex()
                                    .items_center()
                                    .child(shell::badge(state_label, tone, cx)),
                            )
                            .child(
                                h_flex()
                                    .flex_1()
                                    .min_w_0()
                                    .gap_2()
                                    .items_center()
                                    .child(
                                        div()
                                            .flex_shrink_0()
                                            .max_w(px(210.))
                                            .truncate()
                                            .font_family(cx.theme().mono_font_family.clone())
                                            .text_xs()
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(cx.theme().foreground)
                                            .child(e.command.clone()),
                                    )
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .truncate()
                                            .text_xs()
                                            .text_color(cx.theme().muted_foreground)
                                            .child(tool_cn_label(&e.command)),
                                    ),
                            )
                            .child(
                                div()
                                    .w(px(86.))
                                    .flex_shrink_0()
                                    .flex()
                                    .items_center()
                                    .child(shell::badge(
                                        if is_workspace_src {
                                            "工作区".to_owned()
                                        } else {
                                            e.source.clone()
                                        },
                                        if is_workspace_src {
                                            shell::Tone::Primary
                                        } else {
                                            shell::Tone::Neutral
                                        },
                                        cx,
                                    )),
                            )
                            .child(
                                div()
                                    .w(px(68.))
                                    .flex_shrink_0()
                                    .text_right()
                                    .font_family(cx.theme().mono_font_family.clone())
                                    .text_xs()
                                    .text_color(duration_color)
                                    .child(format_duration(e.millis)),
                            )
                            .child(
                                div()
                                    .w(px(74.))
                                    .flex_shrink_0()
                                    .text_right()
                                    .text_xs()
                                    .text_color(cx.theme().muted_foreground)
                                    .child(format_relative_time(e.at)),
                            )
                            .child(
                                div()
                                    .w(px(76.))
                                    .flex_shrink_0()
                                    .text_right()
                                    .font_family(cx.theme().mono_font_family.clone())
                                    .text_xs()
                                    .text_color(cx.theme().muted_foreground)
                                    .child(op_short),
                            )
                            .child(
                                h_flex()
                                    .w(px(46.))
                                    .flex_shrink_0()
                                    .justify_end()
                                    .items_center()
                                    .child(
                                        Button::new(("audit-detail-btn", i))
                                            .xsmall()
                                            .ghost()
                                            .label("详情")
                                            .on_click(move |_, w, cx| {
                                                cx.stop_propagation();
                                                open_audit_detail_dialog(
                                                    event_for_detail.clone(),
                                                    w,
                                                    cx,
                                                );
                                            }),
                                    ),
                            );
                        out.push(row);
                    }
                    out
                }),
            )
            .size_full()
            .into_any_element()
        };

        v_flex()
            .flex_1()
            .min_h_0()
            .w_full()
            .overflow_hidden()
            .child(header)
            .child(div().flex_1().min_h_0().w_full().child(content))
    }
}
