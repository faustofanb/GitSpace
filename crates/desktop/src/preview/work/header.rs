//! 固定需求头部：编号/轮次/治理徽标、唯一主动作 CTA、可点击五层语义进度条、条件提醒横幅与五页签栏。

use super::*;
use gitspace_domain::documents::{DriftSeverity, StageStatus};

impl WorkspacePreview {
    /// 渲染需求详情中栏顶部固定区域（在全部 5 个页签间保持稳定上下文锚点）。
    pub(super) fn work_header(&self, b: &Board, cx: &Context<Self>) -> Div {
        let busy = self.busy();
        let req_id_opt = b.active_req_id();
        let summary_opt = req_id_opt.as_deref().and_then(|id| b.summary(id));
        let page_opt = b.page();
        let draft_opt = b.draft();
        let wt_req_opt = b.worktree_req();

        let (title_text, id_text, round_text) = if let Some(d) = draft_opt {
            (
                format!("{} · {}", d.action.label(), d.title),
                d.id.clone(),
                "草稿".to_owned(),
            )
        } else if let Some(p) = page_opt {
            (
                p.document.title.clone(),
                p.document.key.id.clone(),
                format!("R{}", p.document.round.unwrap_or(1)),
            )
        } else if let Some(r) = wt_req_opt {
            (r.title.clone(), r.id.clone(), "未建档".to_owned())
        } else {
            return shell::toolbar(cx).child(shell::title("需求工作台"));
        };

        let id_copy = id_text.clone();
        let mut top = h_flex()
            .w_full()
            .min_h(px(44.))
            .px_3()
            .py_2()
            .gap_2()
            .items_center()
            .border_b_1()
            .border_color(cx.theme().border.opacity(0.65))
            .child(
                Button::new("work-hdr-id-copy")
                    .xsmall()
                    .ghost()
                    .icon(shell::icon("copy").size(px(12.)))
                    .label(id_text.clone())
                    .tooltip("复制需求编号")
                    .on_click(cx.listener(move |v, _, _, cx| {
                        cx.write_to_clipboard(gpui::ClipboardItem::new_string(id_copy.clone()));
                        v.receipt = Some(format!("已复制编号 {id_copy}"));
                        cx.notify();
                    })),
            )
            .child(shell::badge(round_text, shell::Tone::Neutral, cx))
            .when_some(
                req_id_opt
                    .as_deref()
                    .and_then(|id| b.cached_spec_versions(id)),
                |row, sv| {
                    row.child(shell::badge(
                        format!("v{}", sv.current_version),
                        shell::Tone::Primary,
                        cx,
                    ))
                },
            )
            .child(
                div()
                    .id("work-hdr-title")
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_sm()
                    .font_weight(FontWeight::SEMIBOLD)
                    .tooltip({
                        let full = title_text.clone();
                        move |w, cx| Tooltip::new(full.clone()).build(w, cx)
                    })
                    .child(title_text),
            );

        if let Some(s) = summary_opt {
            let gov_tone = match s.governance {
                GovernanceMode::Triage => shell::Tone::Warning,
                GovernanceMode::Investigation => shell::Tone::Neutral,
                GovernanceMode::ManagedDelivery => shell::Tone::Primary,
                GovernanceMode::Lightweight => shell::Tone::Neutral,
            };
            top = top.child(if let Some(draft) = &s.plan_draft {
                let missing = draft.workflow == Workflow::Development && draft.repo_count == 0;
                shell::badge(
                    if missing {
                        "待补充分工"
                    } else {
                        "待审核立项"
                    },
                    shell::Tone::Warning,
                    cx,
                )
            } else {
                shell::badge(s.governance.label(), gov_tone, cx)
            });
            let st_tone = match s.state.as_str() {
                "done" => shell::Tone::Success,
                "review" => shell::Tone::Warning,
                "active" | "in_progress" => shell::Tone::Primary,
                _ => shell::Tone::Neutral,
            };
            // 轻量需求支持状态下拉切换；受管需求状态严格由交付流程推进。
            if let Some(page) = page_opt
                && page.document.project.is_none()
            {
                let cur_raw = page.document.state.clone();
                let doc_id_state = page.document.key.id.clone();
                let o_st = cx.weak_entity();
                let state_label = s.state_label.clone();
                top = top.child(
                    Button::new("req-state-picker")
                        .xsmall()
                        .outline()
                        .disabled(busy)
                        .label(format!("{state_label} ▾"))
                        .tooltip("变更轻量需求状态（受管交付须经门禁流转）")
                        .dropdown_menu(move |mut menu, _, _| {
                            for (code, label) in [
                                ("new", "新建"),
                                ("active", "进行中"),
                                ("review", "验收中"),
                                ("done", "已完成"),
                            ] {
                                let same = cur_raw.as_deref() == Some(code);
                                let o = o_st.clone();
                                let id_sel = doc_id_state.clone();
                                let prefix = if same { "● " } else { "    " };
                                menu = menu.item(
                                    PopupMenuItem::new(format!("{prefix}{label}")).on_click(
                                        move |_, w, cx| {
                                            if same {
                                                return;
                                            }
                                            let _ = o.update(cx, |v, cx| {
                                                v.confirm_change_req_state(
                                                    id_sel.clone(),
                                                    code,
                                                    w,
                                                    cx,
                                                );
                                            });
                                        },
                                    ),
                                );
                            }
                            menu
                        }),
                );
            } else {
                top = top.child(shell::badge(
                    if matches!(
                        s.governance,
                        GovernanceMode::ManagedDelivery | GovernanceMode::Investigation
                    ) && s.state == "new"
                        && s.worktrees.is_empty()
                    {
                        "已立项".to_owned()
                    } else {
                        s.state_label.clone()
                    },
                    st_tone,
                    cx,
                ));
            }
            if let Some(proj) = page_opt.and_then(|p| p.document.project.as_ref()) {
                let appr = proj.approval.unwrap_or(ProjectApproval::Human);
                top = top.child(shell::badge(
                    appr.label(),
                    match appr {
                        ProjectApproval::Human => shell::Tone::Success,
                        ProjectApproval::AutoPolicy => shell::Tone::Primary,
                    },
                    cx,
                ));
            }
        }

        // 右侧唯一主动作 CTA（由 DoDChecklist 推导，草稿/未建档均走明确人工入口）。
        if draft_opt.is_some() {
            top = top.child(
                Button::new("hdr-edit-draft")
                    .small()
                    .primary()
                    .disabled(busy)
                    .label("继续编辑")
                    .on_click(cx.listener(|v, _, w, cx| v.edit_current(w, cx))),
            );
        } else if let Some(req) = wt_req_opt {
            let req_id = req.id.clone();
            let req_title = req.title.clone();
            let req_repos: Vec<String> = req.worktrees.iter().map(|w| w.repo.clone()).collect();
            let ws_key = b.data.book.workspace;
            top = top.child(
                Button::new("create-doc-from-wt")
                    .small()
                    .primary()
                    .disabled(busy)
                    .icon(shell::icon("plus").size(px(12.)))
                    .label("补建需求文档")
                    .on_click(cx.listener(move |v, _, w, cx| {
                        let mut draft = Proposal::new(ws_key);
                        draft.id = req_id.clone();
                        draft.title = req_title.clone();
                        if let Some(profile) = &v.session.profile {
                            for co in &profile.repositories {
                                let name = co.relative_path.display().to_string();
                                if req_repos.contains(&name)
                                    && let Ok(input) = TaskInput::for_checkout(co)
                                {
                                    draft.tasks.insert(name, input);
                                }
                            }
                        }
                        v.edit_proposal(draft, w, cx);
                    })),
            );
        } else if let Some(s) = summary_opt
            && let Some(action) = s.dod.primary_action.clone()
        {
            let lbl = action.button_label();
            top = top.child(
                Button::new("hdr-primary-cta")
                    .small()
                    .primary()
                    .disabled(busy)
                    .label(lbl)
                    .on_click(cx.listener(move |v, _, w, cx| {
                        v.run_suggested_action(action.clone(), w, cx)
                    })),
            );
        }

        // 收起/展开左侧队列快捷按钮（宽 Diff / 审阅实用）。
        top = top.child(
            shell::tool(
                "work-toggle-left",
                "panel-left",
                if b.sidebar_collapsed {
                    "展开需求队列   ⌘B"
                } else {
                    "收起需求队列   ⌘B"
                },
            )
            .on_click(cx.listener(|v, _, w, cx| v.toggle_sidebar(w, cx))),
        );

        let mut wrap = v_flex().w_full().flex_shrink_0().child(top);

        // 标签行（仅在已建档需求下展示；支持点击筛选或编辑写入 Frontmatter）。
        if let Some(page) = page_opt {
            let doc = &page.document;
            let is_sealed_managed = doc
                .project
                .as_ref()
                .is_some_and(|proj| doc.state.as_deref() == Some("done") || proj.closure.is_some());
            let mut tag_row = h_flex()
                .w_full()
                .flex_wrap()
                .items_center()
                .gap_1p5()
                .px_3()
                .py_1()
                .border_b_1()
                .border_color(cx.theme().border.opacity(0.45));
            for (ti, tag) in doc.tags.iter().enumerate() {
                let norm = tag.to_lowercase();
                let t_label = tag.clone();
                tag_row = tag_row.child(
                    Button::new(("hdr-tag-chip", ti))
                        .xsmall()
                        .ghost()
                        .label(format!("#{t_label}"))
                        .tooltip("按此标签筛选左侧队列")
                        .on_click(cx.listener(move |v, _, _, cx| {
                            if let Some(b) = &mut v.board {
                                if !b.query.tags.remove(&norm) {
                                    b.query.tags.insert(norm.clone());
                                }
                                b.update(cx);
                                cx.notify();
                            }
                        })),
                );
            }
            if !is_sealed_managed {
                let edit_id = doc.key.id.clone();
                tag_row = tag_row.child(
                    Button::new("edit-req-tags-btn")
                        .xsmall()
                        .ghost()
                        .disabled(busy)
                        .icon(shell::icon("tag").size(px(11.)))
                        .label(if doc.tags.is_empty() {
                            "添加标签"
                        } else {
                            "编辑标签"
                        })
                        .on_click(cx.listener(move |v, _, w, cx| {
                            v.edit_requirement_tags_dialog(edit_id.clone(), w, cx);
                        })),
                );
            }
            if doc.project.is_some() && b.data.approved.contains(&doc.key.id) {
                tag_row = tag_row.child(div().flex_1()).child(
                    Button::new("hdr-policy-btn")
                        .xsmall()
                        .ghost()
                        .disabled(busy)
                        .label("需求策略")
                        .on_click(cx.listener(|v, _, w, cx| v.review_work(w, cx))),
                );
            }
            wrap = wrap.child(tag_row);
        }

        // 五层语义进度条（点击任一节点切换至对应工作面页签）。
        if let Some(s) = summary_opt {
            let mut bar = h_flex()
                .w_full()
                .flex_wrap()
                .items_center()
                .gap_1()
                .px_3()
                .py_1p5()
                .bg(cx.theme().muted.opacity(0.18))
                .border_b_1()
                .border_color(cx.theme().border.opacity(0.45));
            for (idx, node) in s.ledger.stages.iter().enumerate() {
                if idx > 0 {
                    bar = bar.child(
                        div()
                            .text_size(crate::themes::type_scale(cx).micro)
                            .text_color(cx.theme().muted_foreground)
                            .child("→"),
                    );
                }
                let tone = match node.status {
                    StageStatus::Pending => shell::Tone::Neutral,
                    StageStatus::Done => shell::Tone::Success,
                    StageStatus::Active => shell::Tone::Primary,
                    StageStatus::WaitingHuman => shell::Tone::Warning,
                    StageStatus::Blocked => shell::Tone::Danger,
                    StageStatus::NotApplicable => shell::Tone::Neutral,
                };
                let target_tab = WorkTab::from_stage(node.kind);
                let label = format!("{} · {}", node.kind.label(), node.status.label());
                let summary_tip = node.summary.clone();
                bar = bar.child(
                    div()
                        .id(("stage-node", idx))
                        .cursor_pointer()
                        .tooltip(move |w, cx| {
                            gpui_kit::component::tooltip::Tooltip::new(summary_tip.clone())
                                .build(w, cx)
                        })
                        .child(shell::status_pill(
                            label,
                            tone,
                            node.kind == s.ledger.current,
                            cx,
                        ))
                        .on_click(cx.listener(move |v, _, w, cx| {
                            v.switch_work_tab(target_tab, w, cx);
                        })),
                );
            }
            wrap = wrap.child(bar);
        }

        // 条件提醒横幅（仅在待审草案、历史未流转异常或漂移阻断时显示，保持日常平静）。
        if let Some(s) = summary_opt {
            if let Some(pd) = &s.plan_draft {
                let manual_required = b.data.require_manual_approval;
                let draft_token = pd.token;
                let req_id_for_auto = s.id.clone();
                let banner_text = if manual_required {
                    format!(
                        "存在待人工确认的{}（{} 个仓）· 当前策略（{}）要求人工审核立项",
                        pd.source.label(),
                        pd.repo_count,
                        b.data.approval_policy_source
                    )
                } else {
                    format!(
                        "存在历史待审{}（{} 个仓）· 当前策略（{}）已关闭强制人工审核",
                        pd.source.label(),
                        pd.repo_count,
                        b.data.approval_policy_source
                    )
                };
                wrap = wrap.child(
                    h_flex()
                        .w_full()
                        .px_3()
                        .py_1p5()
                        .gap_2()
                        .items_center()
                        .bg(cx.theme().warning.opacity(0.11))
                        .border_b_1()
                        .border_color(cx.theme().warning.opacity(0.35))
                        .child(shell::icon("sparkles").size(px(13.)))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_xs()
                                .child(banner_text),
                        )
                        .when(
                            !manual_required
                                && !(pd.workflow == Workflow::Development && pd.repo_count == 0),
                            |row| {
                                row.child(
                                    Button::new("banner-auto-approve-draft")
                                        .xsmall()
                                        .outline()
                                        .disabled(busy)
                                        .label("按当前策略自动立项")
                                        .on_click(cx.listener(move |v, _, w, cx| {
                                            v.auto_approve_pending_draft(
                                                req_id_for_auto.clone(),
                                                draft_token,
                                                w,
                                                cx,
                                            );
                                        })),
                                )
                            },
                        )
                        .child(
                            Button::new("banner-review-draft")
                                .xsmall()
                                .primary()
                                .label("审核立项草案")
                                .on_click(cx.listener(|v, _, w, cx| v.edit_current(w, cx))),
                        ),
                );
            } else if s.governance == GovernanceMode::ManagedDelivery
                && s.state == "new"
                && s.worktrees.iter().any(|w| w.is_managed)
            {
                let ready_cnt = s.worktrees.iter().filter(|w| w.is_managed).count();
                let req_id_start = s.id.clone();
                wrap = wrap.child(
                    h_flex()
                        .w_full()
                        .px_3()
                        .py_1p5()
                        .gap_2()
                        .items_center()
                        .bg(cx.theme().primary.opacity(0.09))
                        .border_b_1()
                        .border_color(cx.theme().primary.opacity(0.3))
                        .child(shell::icon("git-branch").size(px(13.)))
                        .child(div().flex_1().min_w_0().truncate().text_xs().child(format!(
                            "受管工作树已就绪（{ready_cnt} 个仓），但主状态仍为「新建」"
                        )))
                        .child(
                            Button::new("banner-sync-start")
                                .xsmall()
                                .primary()
                                .disabled(busy)
                                .label("预览并进入进行中")
                                .on_click(cx.listener(move |v, _, w, cx| {
                                    v.preview_and_start_managed_req(req_id_start.clone(), w, cx);
                                })),
                        ),
                );
            } else if s.state != "done"
                && s.governance == GovernanceMode::ManagedDelivery
                && let Some((issue_cnt, first_issue)) = {
                    let issues: Vec<&RepoRecoveryInfo> = b
                        .recovery_for(&s.id)
                        .iter()
                        .filter(|r| {
                            matches!(
                                r.health,
                                RepoTreeHealth::StaleBinding { .. }
                                    | RepoTreeHealth::ExistingBranchNoBinding { .. }
                            )
                        })
                        .collect();
                    issues.first().map(|f| (issues.len(), *f))
                }
            {
                let msg = match &first_issue.health {
                    RepoTreeHealth::StaleBinding { .. } => format!(
                        "{} 的受管工作树绑定已失效（目录已删），共 {issue_cnt} 个仓待恢复或结案",
                        first_issue.repo
                    ),
                    RepoTreeHealth::ExistingBranchNoBinding { branch, .. } => format!(
                        "{} 已存在未挂载的同名分支 {branch}，共 {issue_cnt} 个仓待挂载或结案",
                        first_issue.repo
                    ),
                    _ => unreachable!(),
                };
                wrap = wrap.child(
                    h_flex()
                        .w_full()
                        .px_3()
                        .py_1p5()
                        .gap_2()
                        .items_center()
                        .bg(cx.theme().warning.opacity(0.11))
                        .border_b_1()
                        .border_color(cx.theme().warning.opacity(0.35))
                        .child(shell::icon("triangle-alert").size(px(13.)))
                        .child(div().flex_1().min_w_0().truncate().text_xs().child(msg))
                        .child(
                            Button::new("banner-go-recovery")
                                .xsmall()
                                .primary()
                                .disabled(busy)
                                .label("前往恢复 / 结案")
                                .on_click(cx.listener(|v, _, _, cx| {
                                    if let Some(b) = &mut v.board {
                                        b.review = None;
                                        b.delivery_error = None;
                                        b.active_tab = WorkTab::Delivery;
                                        cx.notify();
                                    }
                                })),
                        ),
                );
            } else if let Some(first_warn) = s.drift_warnings.first() {
                let is_block = first_warn.severity == DriftSeverity::Block;
                let bg = if is_block {
                    cx.theme().danger.opacity(0.10)
                } else {
                    cx.theme().warning.opacity(0.10)
                };
                let border = if is_block {
                    cx.theme().danger.opacity(0.35)
                } else {
                    cx.theme().warning.opacity(0.35)
                };
                wrap = wrap.child(
                    h_flex()
                        .w_full()
                        .px_3()
                        .py_1p5()
                        .gap_2()
                        .items_center()
                        .bg(bg)
                        .border_b_1()
                        .border_color(border)
                        .child(
                            shell::icon(if is_block {
                                "shield-alert"
                            } else {
                                "triangle-alert"
                            })
                            .size(px(13.)),
                        )
                        .child(div().flex_1().min_w_0().truncate().text_xs().child(format!(
                            "{}（共 {} 项提醒）",
                            first_warn.message,
                            s.drift_warnings.len()
                        ))),
                );
            }
        }

        if let Some(stale) = req_id_opt
            .as_deref()
            .and_then(|id| b.cached_handoff_staleness(id))
            .filter(|st| st.stale)
        {
            let first = stale
                .reasons
                .first()
                .map(String::as_str)
                .unwrap_or("工作树或需求在交接后发生变动");
            wrap = wrap.child(
                h_flex()
                    .w_full()
                    .px_3()
                    .py_1p5()
                    .gap_2()
                    .items_center()
                    .bg(cx.theme().warning.opacity(0.10))
                    .border_b_1()
                    .border_color(cx.theme().warning.opacity(0.35))
                    .child(shell::icon("triangle-alert").size(px(13.)))
                    .child(div().flex_1().min_w_0().truncate().text_xs().child(format!(
                        "交接上下文可能已过期：{first}（共 {} 项变化）",
                        stale.reasons.len()
                    )))
                    .child(
                        Button::new("banner-refresh-handoff")
                            .xsmall()
                            .outline()
                            .label("查看 Handoff")
                            .on_click(cx.listener(|v, _, _, cx| {
                                if let Some(b) = &mut v.board {
                                    b.active_tab = WorkTab::Spec;
                                    b.spec_doc_tab = SpecDocTab::Handoff;
                                    cx.notify();
                                }
                            })),
                    ),
            );
        }

        // 五页签切换栏
        let mut tabs = h_flex()
            .w_full()
            .items_center()
            .gap_1()
            .px_3()
            .py_1()
            .border_b_1()
            .border_color(cx.theme().border.opacity(0.65));
        for (idx, tab) in WorkTab::ALL.into_iter().enumerate() {
            let active = b.active_tab == tab;
            tabs = tabs.child(
                Button::new(("work-main-tab", idx))
                    .xsmall()
                    .when(active, |btn| btn.primary())
                    .when(!active, |btn| btn.ghost())
                    .disabled(busy)
                    .label(format!("{} {}", idx + 1, tab.label()))
                    .on_click(cx.listener(move |v, _, w, cx| v.switch_work_tab(tab, w, cx))),
            );
        }
        wrap.child(tabs)
    }
}
