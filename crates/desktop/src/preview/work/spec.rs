//! L1/L2 规格与工作树页：交付雷达条、待审 AI 计划草案卡片、多仓实况工作树矩阵、三层文档阅读与内联轻编辑。

use super::*;
use gpui_kit::component::input::{Input, Textarea};

impl WorkspacePreview {
    /// 渲染 Tab 1（规格与工作树）主内容区。
    pub(super) fn work_spec_body(
        &self,
        b: &Board,
        docked: bool,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        let busy = self.busy();
        let mut body = v_flex()
            .id("work-content")
            .min_h_0()
            .flex_1()
            .overflow_y_scroll()
            .p_3()
            .gap_3();

        if let Some(draft) = b.draft() {
            return body
                .child(shell::badge(draft.source.label(), shell::Tone::Warning, cx))
                .child(div().text_sm().child(draft.body.clone()))
                .when(!draft.conclusion.is_empty(), |d| {
                    d.child(div().text_xs().child(draft.conclusion.clone()))
                })
                .children(
                    draft
                        .tasks
                        .iter()
                        .enumerate()
                        .map(|(i, (name, input))| shell::field(i, name, input.item.clone(), cx)),
                );
        }

        if let Some(req) = b.worktree_req() {
            let summary = b.summary(&req.id);
            body = body
                .child(
                    h_flex()
                        .flex_wrap()
                        .gap_1p5()
                        .items_center()
                        .child(shell::badge("工作树自动识别 · 尚未建档", shell::Tone::Warning, cx))
                        .child(shell::badge(
                            format!("{} 个关联工作树", req.worktrees.len()),
                            shell::Tone::Neutral,
                            cx,
                        )),
                )
                .child(self.render_repo_matrix(b, &req.id, summary, Some(&req.worktrees), false, false, cx))
                .child(
                    div()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child("该需求已存在本地活跃工作树，但文档库中尚未创建对应 需求.md。可直接进入 Git、运维或终端，也可点击顶部「补建需求文档」纳入完整交付工作流。"),
                );
            return body;
        }

        let Some(page) = b.page() else {
            return body.child(shell::empty(
                "inbox",
                "尚未选择需求",
                "从左侧队列选择需求，或按 n 新建。",
                cx,
            ));
        };

        let doc = &page.document;
        let id = &doc.key.id;
        let summary = b.summary(id);
        let approved = b.data.approved.contains(id);
        let is_managed = doc.project.is_some();
        let is_investigation = doc
            .project
            .as_ref()
            .is_some_and(|p| p.workflow == Workflow::Investigation);

        // 36px 交付雷达条（只读高信噪比摘要）。
        if let Some(s) = summary {
            let cicd_label = match s.latest_cicd.first() {
                Some(c) if c.cancelled => "CI 已取消".to_owned(),
                Some(c) if c.passed => format!("CI 通过 · {}", c.env_name),
                Some(c) => format!("CI 失败 · {}", c.env_name),
                None => "暂无关联 CI".to_owned(),
            };
            let cicd_tone = match s.latest_cicd.first() {
                Some(c) if c.passed => shell::Tone::Success,
                Some(c) if !c.cancelled => shell::Tone::Danger,
                _ => shell::Tone::Neutral,
            };
            let radar = h_flex()
                .w_full()
                .min_h(px(36.))
                .flex_wrap()
                .px_3()
                .py_1p5()
                .gap_2()
                .items_center()
                .rounded(px(8.))
                .border_1()
                .border_color(crate::themes::elevated_border(cx))
                .bg(shell::elevated_bg(cx))
                .child(shell::badge(
                    format!("分工仓 {}", s.assigned_repos.len()),
                    shell::Tone::Neutral,
                    cx,
                ))
                .child(shell::badge(
                    format!("工作树 {}", s.worktrees.len()),
                    if s.worktrees.is_empty() {
                        shell::Tone::Neutral
                    } else {
                        shell::Tone::Primary
                    },
                    cx,
                ))
                .when(s.idle_worktree_count > 0, |r| {
                    r.child(shell::badge(
                        format!("零改动闲置 {}", s.idle_worktree_count),
                        shell::Tone::Warning,
                        cx,
                    ))
                })
                .child(shell::badge(cicd_label, cicd_tone, cx))
                .child(shell::badge(
                    if s.artifacts.has_handoff {
                        format!("Handoff {}/120 行", s.artifacts.handoff_lines)
                    } else {
                        "无 Handoff".into()
                    },
                    shell::Tone::Neutral,
                    cx,
                ))
                .when(!s.drift_warnings.is_empty(), |r| {
                    r.child(shell::badge(
                        format!("预警 {}", s.drift_warnings.len()),
                        if s.block_drift_count > 0 {
                            shell::Tone::Danger
                        } else {
                            shell::Tone::Warning
                        },
                        cx,
                    ))
                });
            body = body.child(radar);
        }

        // 受管声明与收据异常提示
        if is_managed && !approved {
            body = body.child(shell::feedback(
                "声明与独立立项收据不符 · 已暂停受管流转，请核对 YAML Frontmatter 或重新立项。"
                    .into(),
                true,
                cx,
            ));
        }

        // 外部 AI / 本地待审立项草案结构化卡片（严禁自批）。
        if let Some(draft) = b.adopt_draft(id) {
            body = body.child(self.render_plan_draft_card(draft, busy, cx));
        }

        // 只读调查结案结论卡片
        if let Some(work) = &doc.project
            && let Some(c) = &work.closure
        {
            let card = v_flex()
                .w_full()
                .flex_shrink_0()
                .rounded(px(8.))
                .border_1()
                .border_color(crate::themes::elevated_border(cx))
                .bg(shell::elevated_bg(cx))
                .overflow_hidden()
                .child(shell::section_header("调查结案结论", None, cx))
                .child(shell::field(1, "结论", c.conclusion.clone(), cx))
                .child(shell::field(2, "证据", c.evidence.clone(), cx))
                .child(shell::field(3, "未验证项", c.remaining.clone(), cx));
            body = body.child(card);
        }

        // 多仓实况工作树矩阵（只读调查隐藏工作树矩阵；轻量需求若有关联树也直接显示）。
        let linked_wts = b.data.worktree_reqs.get(id).map(|r| r.worktrees.as_slice());
        if !is_investigation && (is_managed || linked_wts.is_some_and(|w| !w.is_empty())) {
            body = body.child(self.render_repo_matrix(
                b,
                id,
                summary,
                linked_wts,
                is_managed && approved,
                doc.state.as_deref() == Some("done"),
                cx,
            ));
        }

        if !docked && !b.template_worktrees().is_empty() {
            body = body.child(self.render_template_worktrees_card(b.template_worktrees(), cx));
        }

        // 三层产物阅读与内联轻编辑区。
        body = body.child(self.render_spec_docs_section(b, page, cx));
        body
    }

    /// 渲染待人工确认的 AI/本地立项计划草案卡片（含依据、待核实不确定项与分工）。
    fn render_plan_draft_card(&self, draft: &Proposal, busy: bool, cx: &Context<Self>) -> Div {
        let reject_token = draft.token;
        let mut card = v_flex()
            .w_full()
            .flex_shrink_0()
            .rounded(px(8.))
            .border_1()
            .border_color(cx.theme().warning.opacity(0.55))
            .bg(cx.theme().warning.opacity(0.06))
            .overflow_hidden()
            .child(
                h_flex()
                    .w_full()
                    .px_3()
                    .py_2()
                    .gap_2()
                    .items_center()
                    .border_b_1()
                    .border_color(cx.theme().warning.opacity(0.3))
                    .child(shell::icon("sparkles").size(px(14.)))
                    .child(
                        div()
                            .flex_1()
                            .text_xs()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(format!(
                                "待人工确认的{} · {}",
                                draft.source.label(),
                                draft.workflow.label()
                            )),
                    )
                    .child(
                        Button::new("draft-card-review")
                            .xsmall()
                            .primary()
                            .disabled(busy)
                            .label("核对策略并立项")
                            .on_click(cx.listener(|v, _, w, cx| v.edit_current(w, cx))),
                    )
                    .child(
                        Button::new("draft-card-reject")
                            .xsmall()
                            .ghost()
                            .disabled(busy)
                            .label("驳回草案")
                            .on_click(cx.listener(move |v, _, w, cx| {
                                v.reject_adopt_draft(reject_token, w, cx);
                            })),
                    ),
            );
        let mut inner = v_flex().p_3().gap_2();
        if !draft.rationale.trim().is_empty() {
            inner = inner.child(shell::field(10, "计划依据", draft.rationale.clone(), cx));
        }
        if !draft.uncertainties.is_empty() {
            inner = inner.child(shell::field(
                11,
                "待人工核实不确定项",
                draft.uncertainties.join("；"),
                cx,
            ));
        }
        if !draft.tasks.is_empty() {
            let mut repos = v_flex().gap_1();
            for (repo, task) in &draft.tasks {
                repos = repos.child(
                    h_flex()
                        .gap_2()
                        .items_center()
                        .child(shell::badge(repo.clone(), shell::Tone::Primary, cx))
                        .child(div().flex_1().min_w_0().text_xs().child(task.item.clone())),
                );
            }
            inner = inner.child(repos);
        }
        card = card.child(inner);
        card
    }

    /// 渲染多仓实况工作树矩阵（支持按需建树、认领观测树、审阅、Git/运维/终端直达与安全清理闲置树）。
    #[allow(clippy::too_many_arguments)]
    fn render_repo_matrix(
        &self,
        b: &Board,
        req_id: &str,
        summary: Option<&RequirementSummary>,
        fallback_links: Option<&[WorktreeLink]>,
        is_managed_approved: bool,
        is_done: bool,
        cx: &Context<Self>,
    ) -> Div {
        let busy = self.busy();
        let page = b.page();
        let assigned_items: Vec<(String, String)> = page
            .and_then(|p| p.document.project.as_ref())
            .map(|proj| {
                proj.repositories
                    .iter()
                    .map(|r| (r.repo.clone(), r.item.clone()))
                    .collect()
            })
            .unwrap_or_default();

        let live_wts: Vec<WorktreeLiveStatus> =
            summary.map(|s| s.worktrees.clone()).unwrap_or_default();
        let mut repos_order: Vec<String> = assigned_items.iter().map(|(r, _)| r.clone()).collect();
        for wt in &live_wts {
            if !repos_order.contains(&wt.repo) {
                repos_order.push(wt.repo.clone());
            }
        }
        if let Some(links) = fallback_links {
            for lk in links {
                if !repos_order.contains(&lk.repo) {
                    repos_order.push(lk.repo.clone());
                }
            }
        }

        let assigned_set: BTreeSet<&str> = assigned_items.iter().map(|(r, _)| r.as_str()).collect();
        let has_unassigned = self.session.profile.as_ref().is_some_and(|p| {
            p.repositories.iter().any(|co| {
                let rel = co.relative_path.display().to_string();
                !assigned_set.contains(rel.as_str())
            })
        });
        let mut header = shell::section_header(
            format!("多仓工作树矩阵 · {req_id}"),
            Some(repos_order.len()),
            cx,
        );
        if is_managed_approved && !is_done && has_unassigned {
            let req_id_btn = req_id.to_owned();
            header = header.child(
                Button::new("mx-append-repo")
                    .xsmall()
                    .outline()
                    .disabled(busy)
                    .icon(shell::icon("plus").size(px(12.)))
                    .label("追加分工仓")
                    .on_click(cx.listener(move |v, _, w, cx| {
                        v.open_append_repo_dialog(req_id_btn.clone(), w, cx);
                    })),
            );
        }
        let rec_infos = b.recovery_for(req_id);
        let mut card = v_flex()
            .w_full()
            .flex_shrink_0()
            .rounded(px(8.))
            .border_1()
            .border_color(crate::themes::elevated_border(cx))
            .bg(shell::elevated_bg(cx))
            .overflow_hidden()
            .child(header);

        if repos_order.is_empty() {
            return card.child(
                div()
                    .px_3()
                    .py_2p5()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child("尚未关联仓库或活跃工作树（先只读调查，临近落笔再按需建树）。"),
            );
        }

        for (idx, repo) in repos_order.into_iter().enumerate() {
            let item_desc = assigned_items
                .iter()
                .find(|(r, _)| r == &repo)
                .map(|(_, desc)| desc.clone())
                .unwrap_or_default();
            let is_assigned = assigned_items.iter().any(|(r, _)| r == &repo);
            let live = live_wts.iter().find(|w| w.repo == repo);
            let fb = fallback_links.and_then(|ls| ls.iter().find(|w| w.repo == repo));

            let mut row = v_flex()
                .w_full()
                .px_3()
                .py_2()
                .gap_1p5()
                .when(idx > 0, |r| {
                    r.border_t_1().border_color(cx.theme().border.opacity(0.55))
                });

            let mut top = h_flex().w_full().flex_wrap().gap_1p5().items_center();
            top = top.child(shell::badge(repo.clone(), shell::Tone::Primary, cx));

            if let Some(w_live) = live {
                let kind_badge = if w_live.is_managed {
                    if w_live.is_claimed {
                        ("受管·已认领", shell::Tone::Success)
                    } else {
                        ("受管就绪", shell::Tone::Success)
                    }
                } else {
                    ("观测树", shell::Tone::Warning)
                };
                top = top.child(shell::badge(kind_badge.0, kind_badge.1, cx));
                if w_live.is_idle_zero_diff && !w_live.has_finish {
                    top = top.child(shell::badge("零改动闲置", shell::Tone::Warning, cx));
                }
                if w_live.ahead > 0 || w_live.behind > 0 {
                    top = top.child(shell::badge(
                        format!("+{} -{}", w_live.ahead, w_live.behind),
                        shell::Tone::Neutral,
                        cx,
                    ));
                }
                if w_live.dirty_count > 0 || w_live.untracked_count > 0 {
                    top = top.child(shell::badge(
                        format!(
                            "脏 {} · 未跟踪 {}",
                            w_live.dirty_count, w_live.untracked_count
                        ),
                        shell::Tone::Warning,
                        cx,
                    ));
                }
                top = top.child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_xs()
                        .font_family(cx.theme().mono_font_family.clone())
                        .text_color(cx.theme().muted_foreground)
                        .child(w_live.branch.clone()),
                );
            } else if let Some(lk) = fb {
                top = top
                    .child(shell::badge("观测树", shell::Tone::Warning, cx))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_xs()
                            .font_family(cx.theme().mono_font_family.clone())
                            .text_color(cx.theme().muted_foreground)
                            .child(lk.branch.clone()),
                    );
            } else if let Some(rec_health) =
                rec_infos.iter().find(|r| r.repo == repo).map(|r| &r.health)
            {
                match rec_health {
                    RepoTreeHealth::StaleBinding {
                        branch,
                        has_equivalent_in_primary,
                        ..
                    } => {
                        top = top.child(shell::badge(
                            "绑定失效（目录已删）",
                            shell::Tone::Danger,
                            cx,
                        ));
                        if *has_equivalent_in_primary {
                            top = top.child(shell::badge(
                                "主仓已检出等价提交",
                                shell::Tone::Success,
                                cx,
                            ));
                        }
                        top = top.child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_xs()
                                .font_family(cx.theme().mono_font_family.clone())
                                .text_color(cx.theme().muted_foreground)
                                .child(branch.clone()),
                        );
                    }
                    RepoTreeHealth::ExistingBranchNoBinding {
                        branch,
                        branch_head,
                        has_equivalent_in_primary,
                        ..
                    } => {
                        top = top.child(shell::badge(
                            "已有同名分支（未挂载）",
                            shell::Tone::Warning,
                            cx,
                        ));
                        if *has_equivalent_in_primary {
                            top = top.child(shell::badge(
                                "主仓已检出等价提交",
                                shell::Tone::Success,
                                cx,
                            ));
                        }
                        top = top.child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_xs()
                                .font_family(cx.theme().mono_font_family.clone())
                                .text_color(cx.theme().muted_foreground)
                                .child(format!("{branch} ({})", branch_head.short())),
                        );
                    }
                    _ => {
                        top = top
                            .child(shell::badge("按需待建", shell::Tone::Neutral, cx))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .text_xs()
                                    .text_color(cx.theme().muted_foreground)
                                    .child(if item_desc.is_empty() {
                                        "尚未创建工作树（临近落笔再建）".to_owned()
                                    } else {
                                        item_desc.clone()
                                    }),
                            );
                    }
                }
            } else {
                top = top
                    .child(shell::badge("按需待建", shell::Tone::Neutral, cx))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child(if item_desc.is_empty() {
                                "尚未创建工作树（临近落笔再建）".to_owned()
                            } else {
                                item_desc.clone()
                            }),
                    );
            }
            if let Some(cp) = b.latest_checkpoint_for(req_id, &repo) {
                let cp_tip = format!(
                    "CP #{} ({}) · {}\n{}",
                    cp.coding_round,
                    cp.source.label(),
                    cp.summary,
                    cp.created_at
                );
                top = top.child(
                    div()
                        .id(("mx-cp-badge", idx))
                        .tooltip(move |w, cx| {
                            gpui_kit::component::tooltip::Tooltip::new(cp_tip.clone()).build(w, cx)
                        })
                        .child(shell::badge(
                            format!("CP #{}", cp.coding_round),
                            if cp.is_initial {
                                shell::Tone::Primary
                            } else {
                                shell::Tone::Neutral
                            },
                            cx,
                        )),
                );
            }
            if let Some(cicd) =
                summary.and_then(|s| s.latest_cicd.iter().find(|c| c.repo_rel == repo))
            {
                top = top.child(shell::badge(
                    if cicd.passed {
                        format!("CI ✓ {}", cicd.env_name)
                    } else if cicd.cancelled {
                        "CI 取消".into()
                    } else {
                        format!("CI ✗ {}", cicd.env_name)
                    },
                    if cicd.passed {
                        shell::Tone::Success
                    } else if cicd.cancelled {
                        shell::Tone::Neutral
                    } else {
                        shell::Tone::Danger
                    },
                    cx,
                ));
            }
            row = row.child(top);

            if let Some(w_live) = live
                && let Some(subj) = &w_live.latest_commit_subject
            {
                let short = w_live.latest_commit_short.as_deref().unwrap_or("");
                row = row.child(
                    div()
                        .text_size(crate::themes::type_scale(cx).caption)
                        .text_color(cx.theme().muted_foreground)
                        .truncate()
                        .child(format!("最近提交：{short} {subj}")),
                );
            } else if !item_desc.is_empty() && live.is_some() {
                row = row.child(
                    div()
                        .text_size(crate::themes::type_scale(cx).caption)
                        .text_color(cx.theme().muted_foreground)
                        .truncate()
                        .child(format!("分工：{item_desc}")),
                );
            }

            // 动作条
            let mut actions = h_flex().w_full().flex_wrap().gap_1().items_center();
            let rec_health = rec_infos.iter().find(|r| r.repo == repo).map(|r| &r.health);
            if is_managed_approved && is_assigned && live.is_none() && !is_done {
                match rec_health {
                    Some(RepoTreeHealth::StaleBinding { branch_exists, .. }) => {
                        if *branch_exists {
                            let r_re = repo.clone();
                            actions = actions.child(
                                Button::new(("mx-reattach", idx))
                                    .xsmall()
                                    .primary()
                                    .disabled(busy)
                                    .label("重新挂载分支")
                                    .on_click(cx.listener(move |v, _, w, cx| {
                                        v.preview_reattach_branch_ui(r_re.clone(), w, cx);
                                    })),
                            );
                        }
                        let r_rel = repo.clone();
                        actions = actions.child(
                            Button::new(("mx-release-stale", idx))
                                .xsmall()
                                .outline()
                                .disabled(busy)
                                .label("解除失效绑定")
                                .on_click(cx.listener(move |v, _, w, cx| {
                                    v.preview_release_stale_binding_ui(r_rel.clone(), w, cx);
                                })),
                        );
                    }
                    Some(RepoTreeHealth::ExistingBranchNoBinding { .. }) => {
                        let r_re = repo.clone();
                        actions = actions.child(
                            Button::new(("mx-mount-existing", idx))
                                .xsmall()
                                .primary()
                                .disabled(busy)
                                .label("挂载已有分支")
                                .on_click(cx.listener(move |v, _, w, cx| {
                                    v.preview_reattach_branch_ui(r_re.clone(), w, cx);
                                })),
                        );
                    }
                    _ => {
                        let r_create = repo.clone();
                        actions = actions.child(
                            Button::new(("mx-create", idx))
                                .xsmall()
                                .primary()
                                .disabled(busy)
                                .label("按需建树")
                                .on_click(cx.listener(move |v, _, w, cx| {
                                    if v.switch_work_tab_only(WorkTab::Execution, cx) {
                                        v.plan_tree(r_create.clone(), false, None, w, cx);
                                    }
                                })),
                        );
                    }
                }
            }
            if is_managed_approved
                && is_assigned
                && let Some(w_live) = live
                && !w_live.is_managed
                && !is_done
            {
                let (rc, pc, bc) = (
                    w_live.repo.clone(),
                    PathBuf::from(&w_live.path),
                    w_live.branch.clone(),
                );
                actions = actions.child(
                    Button::new(("mx-claim", idx))
                        .xsmall()
                        .primary()
                        .disabled(busy || self.editing_work())
                        .label("预览认领")
                        .on_click(cx.listener(move |v, _, w, cx| {
                            v.preview_claim_observed_tree(
                                rc.clone(),
                                pc.clone(),
                                bc.clone(),
                                w,
                                cx,
                            );
                        })),
                );
            }
            if is_managed_approved && is_assigned && live.is_some_and(|w| w.is_managed) && !is_done
            {
                let r_rev = repo.clone();
                actions = actions.child(
                    Button::new(("mx-review", idx))
                        .xsmall()
                        .outline()
                        .disabled(busy)
                        .label("审阅变更")
                        .on_click(cx.listener(move |v, _, w, cx| {
                            v.open_changes(r_rev.clone(), None, None, w, cx);
                        })),
                );
            }
            if let Some(lk) = fb {
                let co_git = lk.checkout.clone();
                let repo_ops = lk.repo.clone();
                let path_ops = lk.path.clone();
                let path_term = lk.path.clone();
                let repo_term = lk.repo.clone();
                let br_term = lk.branch.clone();
                actions = actions
                    .child(
                        Button::new(("mx-git", idx))
                            .xsmall()
                            .outline()
                            .disabled(busy)
                            .icon(shell::icon("git-branch").size(px(11.)))
                            .label("Git")
                            .on_click(cx.listener(move |v, _, w, cx| {
                                let q = v.query_for_checkout(co_git.clone());
                                v.open_git(q, w, cx);
                            })),
                    )
                    .child(
                        Button::new(("mx-ops", idx))
                            .xsmall()
                            .outline()
                            .disabled(busy)
                            .icon(shell::icon("cpu").size(px(11.)))
                            .label("运维")
                            .on_click(cx.listener(move |v, _, w, cx| {
                                v.open_ops_for_checkout(repo_ops.clone(), path_ops.clone(), w, cx);
                            })),
                    )
                    .child(
                        Button::new(("mx-term", idx))
                            .xsmall()
                            .ghost()
                            .icon(shell::icon("square-terminal").size(px(11.)))
                            .label("终端")
                            .on_click(cx.listener(move |v, _, _, cx| {
                                v.open_path_in_external(
                                    path_term.clone(),
                                    &repo_term,
                                    Some(&br_term),
                                    None,
                                    true,
                                    cx,
                                );
                            })),
                    );
            }
            if let Some(w_live) = live
                && !w_live.is_managed
                && !w_live.has_finish
            {
                let (rc, pc, bc) = (
                    w_live.repo.clone(),
                    PathBuf::from(&w_live.path),
                    w_live.branch.clone(),
                );
                actions = actions.child(
                    Button::new(("mx-cleanup", idx))
                        .xsmall()
                        .ghost()
                        .disabled(busy || self.editing_work())
                        .label(if w_live.is_idle_zero_diff {
                            "安全清理闲置树"
                        } else {
                            "清理预检"
                        })
                        .on_click(cx.listener(move |v, _, w, cx| {
                            v.preview_cleanup_observed_tree(
                                rc.clone(),
                                pc.clone(),
                                bc.clone(),
                                w,
                                cx,
                            );
                        })),
                );
            }
            row = row.child(actions);
            card = card.child(row);
        }
        if is_managed_approved && !is_done {
            card = card.child(
                h_flex()
                    .w_full()
                    .px_3()
                    .py_2()
                    .gap_2()
                    .items_center()
                    .border_t_1()
                    .border_color(cx.theme().border.opacity(0.55))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child("如已通过外部路径交付或需求取消，可人工核对后受控结案。"),
                    )
                    .child(
                        Button::new("mx-external-settle")
                            .xsmall()
                            .outline()
                            .disabled(busy)
                            .label("外部交付结案 / 终止关闭")
                            .on_click(cx.listener(|v, _, w, cx| {
                                v.preview_external_settle_ui(w, cx);
                            })),
                    ),
            );
        }
        card
    }

    /// 渲染三层产物子页签阅读器与轻量内联编辑器（`需求.md` / `handoff.md` / `原始需求.md & assets/` / 会话子文档）。
    fn render_spec_docs_section(&self, b: &Board, page: &Page, cx: &Context<Self>) -> Div {
        let busy = self.busy();
        let inline_saving = b.inline_saving;
        let doc = &page.document;
        let id = &doc.key.id;
        let artifacts = b.cached_artifacts(id);
        let is_frozen = doc.project.is_some() && doc.state.as_deref() == Some("done");

        let mut tab_bar = h_flex()
            .w_full()
            .items_center()
            .gap_1()
            .pb_2()
            .border_b_1()
            .border_color(cx.theme().border.opacity(0.6));
        for (idx, sub) in [
            SpecDocTab::Primary,
            SpecDocTab::Handoff,
            SpecDocTab::OriginalAndAssets,
            SpecDocTab::SessionDocs,
        ]
        .into_iter()
        .enumerate()
        {
            let active = b.spec_doc_tab == sub;
            let extra = match sub {
                SpecDocTab::Handoff => artifacts
                    .filter(|a| a.has_handoff)
                    .map(|a| format!(" ({}/120)", a.handoff_lines))
                    .unwrap_or_default(),
                SpecDocTab::OriginalAndAssets => artifacts
                    .map(|a| match (a.has_original, a.assets.len()) {
                        (false, 0) => "（待归档）".to_owned(),
                        (true, 0) => "（有正文）".to_owned(),
                        (true, n) => format!("（正文 · {n} 图）"),
                        (false, n) => format!("（仅 {n} 图）"),
                    })
                    .unwrap_or_default(),
                SpecDocTab::SessionDocs => {
                    format!(" ({})", b.library().requirement_docs(id).len())
                }
                SpecDocTab::Primary => String::new(),
            };
            tab_bar = tab_bar.child(
                Button::new(("spec-doc-tab", idx))
                    .xsmall()
                    .when(active, |btn| btn.primary())
                    .when(!active, |btn| btn.ghost())
                    .label(format!("{}{extra}", sub.label()))
                    .on_click(cx.listener(move |v, _, _, cx| {
                        if let Some(b) = &mut v.board {
                            if b.inline_editor.is_some() && b.spec_doc_tab != sub {
                                v.receipt = Some("请先保存或取消当前内联编辑".into());
                                cx.notify();
                                return;
                            }
                            b.spec_doc_tab = sub;
                            cx.notify();
                        }
                    })),
            );
        }

        let owner_md = cx.weak_entity();
        let from_id_md = id.clone();
        let link_handler: crate::preview::documents::LinkHandler =
            std::rc::Rc::new(move |link, w, cx| {
                let from = from_id_md.clone();
                let _ = owner_md.update(cx, |v, cx| {
                    v.follow_markdown_link(link, Some(from), true, w, cx);
                });
            });

        let mut content = v_flex().w_full().gap_2p5().child(tab_bar);

        match b.spec_doc_tab {
            SpecDocTab::Primary => {
                if let Some(InlineBodyEditor::PrimaryBody { editor, .. }) = &b.inline_editor {
                    content = content
                        .child(
                            h_flex()
                                .gap_2()
                                .items_center()
                                .child(
                                    div()
                                        .flex_1()
                                        .text_xs()
                                        .text_color(cx.theme().muted_foreground)
                                        .child("轻量正文编辑（YAML Frontmatter 完整编辑请在「文档」视图打开）"),
                                )
                                .child(
                                    Button::new("inline-body-cancel")
                                        .xsmall()
                                        .ghost()
                                        .label("取消")
                                        .on_click(cx.listener(|v, _, w, cx| {
                                            if let Some(b) = &mut v.board {
                                                b.inline_editor = None;
                                            }
                                            v.flush_pending_refreshes(w, cx);
                                            cx.notify();
                                        })),
                                )
                                .child(
                                    Button::new("inline-body-save")
                                        .xsmall()
                                        .primary()
                                        .disabled(busy || inline_saving)
                                        .label("保存正文")
                                        .on_click(cx.listener(|v, _, w, cx| {
                                            v.save_inline_primary_body(w, cx);
                                        })),
                                ),
                        )
                        .child(Textarea::new(editor).h(px(320.)));
                } else {
                    let doc_id_open = id.clone();
                    let rid_sv = id.clone();
                    let sv_ledger_opt = b.cached_spec_versions(id);
                    let sv_label = sv_ledger_opt
                        .map(|l| format!("变更与版本 (v{})", l.current_version))
                        .unwrap_or_else(|| "变更与版本".into());
                    let show_sv = b.show_spec_versions;
                    content = content.child(
                        h_flex()
                            .gap_1p5()
                            .justify_end()
                            .child(
                                Button::new("toggle-spec-versions")
                                    .xsmall()
                                    .when(show_sv, |btn| btn.primary())
                                    .when(!show_sv, |btn| btn.outline())
                                    .icon(shell::icon("git-compare").size(px(11.)))
                                    .label(sv_label)
                                    .on_click(cx.listener(|v, _, _, cx| {
                                        if let Some(b) = &mut v.board {
                                            b.show_spec_versions = !b.show_spec_versions;
                                            cx.notify();
                                        }
                                    })),
                            )
                            .child(
                                Button::new("record-spec-version")
                                    .xsmall()
                                    .outline()
                                    .disabled(busy)
                                    .label("记录变更")
                                    .on_click(cx.listener(move |v, _, w, cx| {
                                        v.start_record_spec_version(rid_sv.clone(), w, cx);
                                    })),
                            )
                            .when(!is_frozen, |r| {
                                r.child(
                                    Button::new("inline-body-edit")
                                        .xsmall()
                                        .outline()
                                        .disabled(busy)
                                        .icon(shell::icon("file-text").size(px(11.)))
                                        .label("编辑正文")
                                        .on_click(cx.listener(|v, _, w, cx| {
                                            v.start_edit_primary_body(w, cx);
                                        })),
                                )
                            })
                            .child(
                                Button::new("open-req-in-docs")
                                    .xsmall()
                                    .ghost()
                                    .disabled(busy)
                                    .icon(shell::icon("book-open").size(px(11.)))
                                    .label("在文档视图打开")
                                    .on_click(cx.listener(move |v, _, w, cx| {
                                        v.open_document_by_id(doc_id_open.clone(), w, cx);
                                    })),
                            ),
                    );
                    if show_sv {
                        let mut sv_box = v_flex()
                            .w_full()
                            .p_2p5()
                            .gap_2()
                            .rounded(px(8.))
                            .border_1()
                            .border_color(cx.theme().border)
                            .bg(cx.theme().muted.opacity(0.18));
                        if let Some(form) = &b.spec_ver_editor {
                            let cur_kind = form.item_kind;
                            let mut kind_bar = h_flex().gap_1().flex_wrap();
                            for (ki, (k, kl)) in [
                                (gitspace_domain::spec_versions::ChangeKind::Added, "新增"),
                                (gitspace_domain::spec_versions::ChangeKind::Modified, "修改"),
                                (
                                    gitspace_domain::spec_versions::ChangeKind::Cancelled,
                                    "取消",
                                ),
                                (
                                    gitspace_domain::spec_versions::ChangeKind::RejectedOption,
                                    "否决方案",
                                ),
                            ]
                            .into_iter()
                            .enumerate()
                            {
                                kind_bar = kind_bar.child(
                                    Button::new(("sv-kind", ki))
                                        .xsmall()
                                        .when(cur_kind == k, |btn| btn.primary())
                                        .when(cur_kind != k, |btn| btn.ghost())
                                        .label(kl)
                                        .on_click(cx.listener(move |v, _, _, cx| {
                                            if let Some(b) = &mut v.board
                                                && let Some(f) = &mut b.spec_ver_editor
                                            {
                                                f.item_kind = k;
                                                cx.notify();
                                            }
                                        })),
                                );
                            }
                            sv_box = sv_box.child(
                                v_flex()
                                    .p_2()
                                    .gap_1p5()
                                    .rounded(px(6.))
                                    .border_1()
                                    .border_color(cx.theme().primary.opacity(0.4))
                                    .bg(shell::elevated_bg(cx))
                                    .child(shell::title("记录需求业务变更（不影响原始需求存档）"))
                                    .child(Input::new(&form.summary).small())
                                    .child(Input::new(&form.reason).small())
                                    .child(kind_bar)
                                    .child(Input::new(&form.item_summary).small())
                                    .child(
                                        h_flex()
                                            .gap_1p5()
                                            .justify_end()
                                            .child(
                                                Button::new("sv-cancel")
                                                    .xsmall()
                                                    .ghost()
                                                    .label("取消")
                                                    .on_click(cx.listener(|v, _, _, cx| {
                                                        if let Some(b) = &mut v.board {
                                                            b.spec_ver_editor = None;
                                                            cx.notify();
                                                        }
                                                    })),
                                            )
                                            .child(
                                                Button::new("sv-save")
                                                    .xsmall()
                                                    .primary()
                                                    .disabled(busy)
                                                    .label("保存新版本")
                                                    .on_click(cx.listener(|v, _, w, cx| {
                                                        v.save_record_spec_version(w, cx);
                                                    })),
                                            ),
                                    ),
                            );
                        }
                        if let Some(ledger) = sv_ledger_opt {
                            let eff = ledger.effective_view();
                            sv_box = sv_box.child(
                                h_flex()
                                    .gap_1p5()
                                    .flex_wrap()
                                    .child(shell::badge(
                                        format!("有效 {}", eff.active_items.len()),
                                        shell::Tone::Success,
                                        cx,
                                    ))
                                    .child(shell::badge(
                                        format!("待确认 {}", eff.pending_confirm_items.len()),
                                        shell::Tone::Warning,
                                        cx,
                                    ))
                                    .child(shell::badge(
                                        format!("已失效 {}", eff.obsolete_items.len()),
                                        shell::Tone::Neutral,
                                        cx,
                                    ))
                                    .child(shell::badge(
                                        format!("已否决 {}", eff.rejected_options.len()),
                                        shell::Tone::Danger,
                                        cx,
                                    )),
                            );
                            for item in eff
                                .active_items
                                .iter()
                                .chain(eff.pending_confirm_items.iter())
                                .chain(eff.rejected_options.iter())
                                .take(12)
                            {
                                let tone = match item.status {
                                    gitspace_domain::spec_versions::RequirementItemStatus::Active => shell::Tone::Success,
                                    gitspace_domain::spec_versions::RequirementItemStatus::PendingConfirm => shell::Tone::Warning,
                                    gitspace_domain::spec_versions::RequirementItemStatus::Rejected => shell::Tone::Danger,
                                    _ => shell::Tone::Neutral,
                                };
                                sv_box = sv_box.child(
                                    h_flex()
                                        .gap_1p5()
                                        .items_center()
                                        .child(shell::badge(
                                            item.item_id.clone(),
                                            shell::Tone::Neutral,
                                            cx,
                                        ))
                                        .child(shell::badge(item.status.label(), tone, cx))
                                        .child(
                                            div()
                                                .flex_1()
                                                .min_w_0()
                                                .text_xs()
                                                .child(item.summary.clone()),
                                        ),
                                );
                            }
                            if ledger.versions.len() >= 2 {
                                let pair = b.spec_diff_pair.unwrap_or((
                                    ledger.versions[ledger.versions.len() - 2].spec_version,
                                    ledger.current_version,
                                ));
                                let first_v = ledger.versions[0].spec_version;
                                let last_v = ledger.current_version;
                                sv_box = sv_box.child(
                                    h_flex()
                                        .gap_1p5()
                                        .items_center()
                                        .child(
                                            div()
                                                .text_xs()
                                                .font_weight(FontWeight::SEMIBOLD)
                                                .child(format!(
                                                    "版本差异 v{} → v{}",
                                                    pair.0, pair.1
                                                )),
                                        )
                                        .child(
                                            Button::new("sv-diff-init")
                                                .xsmall()
                                                .ghost()
                                                .label("对比首版与最新")
                                                .on_click(cx.listener(move |v, _, _, cx| {
                                                    if let Some(b) = &mut v.board {
                                                        b.spec_diff_pair = Some((first_v, last_v));
                                                        cx.notify();
                                                    }
                                                })),
                                        ),
                                );
                                if let Some(diff) = ledger.diff_versions(pair.0, pair.1) {
                                    let preview: String = diff
                                        .body_diff_lines
                                        .iter()
                                        .take(40)
                                        .cloned()
                                        .collect::<Vec<_>>()
                                        .join("\n");
                                    if !preview.is_empty() {
                                        sv_box = sv_box.child(
                                            div()
                                                .p_2()
                                                .rounded(px(4.))
                                                .bg(shell::elevated_bg(cx))
                                                .border_1()
                                                .border_color(cx.theme().border.opacity(0.5))
                                                .font_family(cx.theme().mono_font_family.clone())
                                                .text_xs()
                                                .whitespace_normal()
                                                .child(preview),
                                        );
                                    }
                                }
                            }
                        } else {
                            sv_box = sv_box.child(
                                div()
                                    .text_xs()
                                    .text_color(cx.theme().muted_foreground)
                                    .child("尚未记录业务版本变更；点击「记录变更」即可在不改动原始需求的前提下建立版本历史。"),
                            );
                        }
                        content = content.child(sv_box);
                    }
                    let md_key = format!("work-md-{id}");
                    let compiled = b.compiled_markdown(&md_key, page.body(), cx.theme().is_dark());
                    let img_res = b.image_resolver();
                    content = content.child(div().w_full().max_w(px(780.)).child(
                        crate::preview::documents::render_compiled_markdown_with_images(
                            &md_key,
                            &compiled,
                            link_handler,
                            Some(&img_res),
                            cx,
                        ),
                    ));
                }
            }
            SpecDocTab::Handoff => {
                if let Some(InlineBodyEditor::HandoffForm {
                    goal,
                    completed,
                    decisions,
                    blockers,
                    next_actions,
                    evidence_refs,
                    ..
                }) = &b.inline_editor
                {
                    content = content
                        .child(
                            h_flex()
                                .gap_2()
                                .items_center()
                                .child(
                                    div()
                                        .flex_1()
                                        .text_xs()
                                        .text_color(cx.theme().muted_foreground)
                                        .child("五段滚动交接摘要（覆盖压缩写入 handoff.md，硬上限 120 行）"),
                                )
                                .child(
                                    Button::new("handoff-cancel")
                                        .xsmall()
                                        .ghost()
                                        .label("取消")
                                        .on_click(cx.listener(|v, _, w, cx| {
                                            if let Some(b) = &mut v.board {
                                                b.inline_editor = None;
                                            }
                                            v.flush_pending_refreshes(w, cx);
                                            cx.notify();
                                        })),
                                )
                                .child(
                                    Button::new("handoff-save")
                                        .xsmall()
                                        .primary()
                                        .disabled(busy || inline_saving)
                                        .label("压缩写入")
                                        .on_click(cx.listener(|v, _, w, cx| {
                                            v.save_inline_handoff(w, cx);
                                        })),
                                ),
                        )
                        .child(shell::title("目标与范围"))
                        .child(Input::new(goal).small())
                        .child(shell::title("已完成（每行一条）"))
                        .child(Textarea::new(completed).h(px(72.)))
                        .child(shell::title("关键决策（每行一条）"))
                        .child(Textarea::new(decisions).h(px(58.)))
                        .child(shell::title("阻塞与风险（每行一条）"))
                        .child(Textarea::new(blockers).h(px(58.)))
                        .child(shell::title("下一步（每行一条）"))
                        .child(Textarea::new(next_actions).h(px(58.)))
                        .child(shell::title("证据引用（每行一条）"))
                        .child(Textarea::new(evidence_refs).h(px(58.)));
                } else {
                    let rid = id.clone();
                    let rid_prefill = id.clone();
                    let stale_opt = b.cached_handoff_staleness(id);
                    let is_stale = stale_opt.is_some_and(|st| st.stale);
                    let state_opt = b.cached_handoff_state(id);
                    let show_l2 = b.show_handoff_l2;
                    let lines_badge = artifacts
                        .filter(|a| a.has_handoff)
                        .map(|a| format!("{}/120 行", a.handoff_lines))
                        .unwrap_or_else(|| "未生成".into());
                    content = content.child(
                        h_flex()
                            .gap_2()
                            .items_center()
                            .child(shell::badge(lines_badge, shell::Tone::Neutral, cx))
                            .when(is_stale, |r| {
                                r.child(shell::badge("已过期", shell::Tone::Warning, cx))
                            })
                            .when(state_opt.is_some() && !is_stale, |r| {
                                r.child(shell::badge("已同步锚点", shell::Tone::Success, cx))
                            })
                            .child(div().flex_1())
                            .when(state_opt.is_some(), |r| {
                                r.child(
                                    Button::new("handoff-l2-toggle")
                                        .xsmall()
                                        .ghost()
                                        .label(if show_l2 {
                                            "收起 L2 详情"
                                        } else {
                                            "展开 L2 详情"
                                        })
                                        .on_click(cx.listener(|v, _, _, cx| {
                                            if let Some(b) = &mut v.board {
                                                b.show_handoff_l2 = !b.show_handoff_l2;
                                                cx.notify();
                                            }
                                        })),
                                )
                            })
                            .child(
                                Button::new("handoff-prefill-btn")
                                    .xsmall()
                                    .outline()
                                    .disabled(busy)
                                    .label("从工作树自动填充")
                                    .on_click(cx.listener(move |v, _, w, cx| {
                                        v.prefill_inline_handoff(rid_prefill.clone(), w, cx);
                                    })),
                            )
                            .child(
                                Button::new("handoff-edit-btn")
                                    .xsmall()
                                    .outline()
                                    .disabled(busy)
                                    .icon(shell::icon("file-text").size(px(11.)))
                                    .label("编辑五段摘要")
                                    .on_click(cx.listener(move |v, _, w, cx| {
                                        v.start_edit_handoff(rid.clone(), w, cx);
                                    })),
                            ),
                    );
                    if let Some(st) = stale_opt.filter(|s| s.stale) {
                        content = content.child(shell::dialog_notice(
                            "triangle-alert",
                            format!(
                                "交接上下文可能已过期：{}。{}",
                                st.reasons.join("；"),
                                st.guidance.as_deref().unwrap_or("")
                            ),
                            shell::Tone::Warning,
                            cx,
                        ));
                    }
                    if show_l2 && let Some(hs) = state_opt {
                        let mut l2 = v_flex()
                            .w_full()
                            .p_2p5()
                            .gap_1p5()
                            .rounded(px(8.))
                            .border_1()
                            .border_color(cx.theme().border)
                            .bg(cx.theme().muted.opacity(0.16));
                        l2 = l2.child(shell::title("第二层结构化交接锚点"));
                        if !hs.effective_rules.is_empty() {
                            l2 = l2.child(shell::field(
                                0,
                                "有效规则",
                                hs.effective_rules.join("；"),
                                cx,
                            ));
                        }
                        if !hs.rejected_options.is_empty() {
                            l2 = l2.child(shell::field(
                                1,
                                "已否决方案",
                                hs.rejected_options.join("；"),
                                cx,
                            ));
                        }
                        if !hs.verified_results.is_empty() {
                            l2 = l2.child(shell::field(
                                2,
                                "已验证",
                                hs.verified_results.join("；"),
                                cx,
                            ));
                        }
                        if !hs.unverified_items.is_empty() {
                            l2 = l2.child(shell::field(
                                3,
                                "未验证",
                                hs.unverified_items.join("；"),
                                cx,
                            ));
                        }
                        if !hs.human_decisions_needed.is_empty() {
                            l2 = l2.child(shell::field(
                                4,
                                "待人工决定",
                                hs.human_decisions_needed.join("；"),
                                cx,
                            ));
                        }
                        for anchor in &hs.repos {
                            let cp_txt = anchor
                                .coding_round
                                .map(|r| format!("CP #{r}"))
                                .unwrap_or_else(|| "无检查点".into());
                            let head_txt = anchor
                                .head_oid
                                .as_ref()
                                .map(|o| o.short().to_owned())
                                .unwrap_or_else(|| "无提交".into());
                            l2 = l2.child(shell::field(
                                5,
                                &format!("仓 {}", anchor.repo),
                                format!(
                                    "{} · HEAD {head_txt} · {cp_txt}",
                                    anchor.branch.as_deref().unwrap_or("游离HEAD")
                                ),
                                cx,
                            ));
                        }
                        content = content.child(l2);
                    }
                    if let Some(raw) = b.cached_handoff(id) {
                        let md_key = format!("work-handoff-{id}");
                        let compiled = b.compiled_markdown(&md_key, raw, cx.theme().is_dark());
                        let img_res = b.image_resolver();
                        content = content.child(div().w_full().max_w(px(780.)).child(
                            crate::preview::documents::render_compiled_markdown_with_images(
                                &md_key,
                                &compiled,
                                link_handler,
                                Some(&img_res),
                                cx,
                            ),
                        ));
                    } else {
                        content = content.child(shell::empty(
                            "file-text",
                            "尚未生成 handoff.md",
                            "点击「编辑五段摘要」或在外部 AI 会话收尾时调用 requirement_handoff_compact。",
                            cx,
                        ));
                    }
                }
            }
            SpecDocTab::OriginalAndAssets => {
                let vault = b.vault().clone();
                let rid = id.clone();
                content = content.child(
                    h_flex().gap_2().justify_end().child(
                        Button::new("work-attach-orig")
                            .xsmall()
                            .outline()
                            .disabled(busy)
                            .icon(shell::icon("paperclip").size(px(11.)))
                            .label("追加原始需求 / 图片")
                            .on_click(cx.listener(move |v, _, w, cx| {
                                v.open_attach_original_dialog(vault.clone(), rid.clone(), w, cx);
                            })),
                    ),
                );
                if let Some(orig) = b.cached_original(id) {
                    let md_key = format!("work-orig-{id}");
                    let compiled = b.compiled_markdown(&md_key, orig, cx.theme().is_dark());
                    let img_res = b.image_resolver();
                    content = content.child(div().w_full().max_w(px(780.)).child(
                        crate::preview::documents::render_compiled_markdown_with_images(
                            &md_key,
                            &compiled,
                            link_handler,
                            Some(&img_res),
                            cx,
                        ),
                    ));
                } else {
                    content = content.child(
                        div()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child("暂无 原始需求.md（可通过上方按钮只追加归档原始诉求）。"),
                    );
                }
                if let Some(art) = artifacts
                    && !art.assets.is_empty()
                {
                    let mut list = v_flex()
                        .w_full()
                        .rounded(px(8.))
                        .border_1()
                        .border_color(cx.theme().border)
                        .overflow_hidden()
                        .child(shell::section_header(
                            "图片附件 assets/",
                            Some(art.assets.len()),
                            cx,
                        ));
                    for (ai, asset) in art.assets.iter().enumerate() {
                        let open_path = art.req_dir.join("assets").join(asset);
                        let thumb_path = b.selected_images.get(&format!("assets/{asset}")).cloned();
                        list = list.child(
                            h_flex()
                                .px_3()
                                .py_1p5()
                                .gap_2()
                                .items_center()
                                .when(ai > 0, |r| {
                                    r.border_t_1().border_color(cx.theme().border.opacity(0.45))
                                })
                                .child(if let Some(tp) = thumb_path {
                                    div()
                                        .w(px(48.))
                                        .h(px(36.))
                                        .flex_shrink_0()
                                        .rounded(px(4.))
                                        .border_1()
                                        .border_color(cx.theme().border)
                                        .bg(cx.theme().background)
                                        .overflow_hidden()
                                        .child(
                                            img(tp)
                                                .w_full()
                                                .h_full()
                                                .object_fit(ObjectFit::Contain),
                                        )
                                        .into_any_element()
                                } else {
                                    shell::icon("image").size(px(13.)).into_any_element()
                                })
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .truncate()
                                        .text_xs()
                                        .child(asset.clone()),
                                )
                                .child(
                                    Button::new(("open-asset", ai))
                                        .xsmall()
                                        .ghost()
                                        .label("打开")
                                        .on_click(cx.listener(move |v, _, _, cx| {
                                            v.open_path_in_external(
                                                open_path.clone(),
                                                ".",
                                                None,
                                                None,
                                                false,
                                                cx,
                                            );
                                        })),
                                ),
                        );
                    }
                    content = content.child(list);
                }
            }
            SpecDocTab::SessionDocs => {
                if let Some(card) = self.render_session_docs_card(b, page, cx) {
                    content = content.child(card);
                }
            }
        }
        content
    }

    /// 渲染「会话目录文档」卡片（单行截断列表，不含 `assets/` 图片附件）。
    pub(super) fn render_session_docs_card(
        &self,
        b: &Board,
        page: &Page,
        cx: &Context<Self>,
    ) -> Option<Div> {
        let doc = &page.document;
        let req_dir = page.path.parent().map(Path::to_path_buf)?;
        let session_docs = b.library().requirement_docs(&doc.key.id);
        let req_id_md = doc.key.id.clone();
        let req_dir_md = req_dir.clone();
        let req_id_sql = doc.key.id.clone();
        let req_dir_sql = req_dir;
        let busy = self.busy();
        let mut card = v_flex()
            .w_full()
            .min_w_0()
            .overflow_hidden()
            .flex_shrink_0()
            .gap_1p5()
            .p_2p5()
            .rounded(px(8.))
            .border_1()
            .border_color(cx.theme().border)
            .bg(cx.theme().muted.opacity(0.22))
            .child(
                h_flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(
                        h_flex()
                            .items_center()
                            .gap_1p5()
                            .min_w_0()
                            .child(shell::icon("folder-open").size(px(13.)).flex_shrink_0())
                            .child(
                                div()
                                    .text_xs()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .truncate()
                                    .child("会话目录文档"),
                            )
                            .child(shell::count_badge(session_docs.len(), cx)),
                    )
                    .child(
                        h_flex()
                            .flex_shrink_0()
                            .gap_1()
                            .child(
                                Button::new("work-add-subdoc")
                                    .xsmall()
                                    .ghost()
                                    .icon(shell::icon("file-plus").size(px(12.)))
                                    .label("+ 子文档")
                                    .disabled(busy)
                                    .on_click(cx.listener(move |v, _, w, cx| {
                                        v.open_new_session_doc_from_work(
                                            crate::preview::documents::EditorMode::Markdown,
                                            req_id_md.clone(),
                                            req_dir_md.clone(),
                                            "md",
                                            w,
                                            cx,
                                        );
                                    })),
                            )
                            .child(
                                Button::new("work-add-script")
                                    .xsmall()
                                    .ghost()
                                    .icon(shell::icon("file-code").size(px(12.)))
                                    .label("+ 脚本")
                                    .disabled(busy)
                                    .on_click(cx.listener(move |v, _, w, cx| {
                                        v.open_new_session_doc_from_work(
                                            crate::preview::documents::EditorMode::Script,
                                            req_id_sql.clone(),
                                            req_dir_sql.clone(),
                                            "sql",
                                            w,
                                            cx,
                                        );
                                    })),
                            ),
                    ),
            );
        if session_docs.is_empty() {
            card = card.child(
                div()
                    .w_full()
                    .min_w_0()
                    .py_2()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child("暂无会话文档，可点击右上角新建子文档或脚本。"),
            );
        } else {
            let t = cx.theme();
            let hover_bg = t.list_hover;
            let mut list = v_flex().w_full().min_w_0().gap_1();
            for (idx, sub_page) in session_docs.iter().enumerate() {
                let open_id = sub_page.document.key.id.clone();
                let fname = sub_page
                    .path
                    .file_name()
                    .and_then(|s| s.to_str())
                    .unwrap_or(&sub_page.document.title)
                    .to_owned();
                let badge = if sub_page.document.format.is_markdown() {
                    if sub_page.document.kind == Kind::Requirement {
                        "主".to_owned()
                    } else {
                        "MD".to_owned()
                    }
                } else {
                    sub_page.document.format.badge_label()
                };
                let is_primary = open_id == doc.key.id;
                let tip = format!("{fname} · {}", sub_page.path.display());
                list = list.child(
                    h_flex()
                        .id(("work-session-doc", idx))
                        .w_full()
                        .min_w_0()
                        .h(px(28.))
                        .px_2()
                        .gap_2()
                        .items_center()
                        .rounded(px(6.))
                        .border_1()
                        .border_color(if is_primary {
                            t.primary.opacity(0.45)
                        } else {
                            t.border.opacity(0.65)
                        })
                        .bg(if is_primary {
                            t.primary.opacity(0.08)
                        } else {
                            t.background
                        })
                        .when(!busy, |el| {
                            el.cursor_pointer().hover(move |s| s.bg(hover_bg))
                        })
                        .when(busy, |el| el.opacity(0.55))
                        .child(
                            shell::icon(shell::file_icon(&sub_page.path))
                                .size(px(12.))
                                .flex_shrink_0()
                                .text_color(if is_primary {
                                    t.primary
                                } else {
                                    t.muted_foreground
                                }),
                        )
                        .child(shell::badge(
                            badge,
                            if is_primary {
                                shell::Tone::Primary
                            } else {
                                shell::Tone::Neutral
                            },
                            cx,
                        ))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_xs()
                                .when(is_primary, |el| el.font_weight(FontWeight::MEDIUM))
                                .text_color(t.foreground)
                                .child(fname),
                        )
                        .tooltip(move |w, cx| {
                            gpui_kit::component::tooltip::Tooltip::new(tip.clone()).build(w, cx)
                        })
                        .when(!busy, |el| {
                            el.on_click(cx.listener(move |v, _, w, cx| {
                                v.open_document_by_id(open_id.clone(), w, cx);
                            }))
                        }),
                );
            }
            card = card.child(list);
        }
        Some(card)
    }
}
