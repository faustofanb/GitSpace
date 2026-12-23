//! Git 高风险动作影响预览弹窗与脏工作区拉取对话框。

use super::*;

impl WorkspacePreview {
    /// 展示计划指纹、IDEA 风格文件清单、阻断卡片与可折叠审计指纹。
    pub(in crate::preview::git) fn impact(&self, action: ActionPlan, w: &mut Window, cx: &mut Context<Self>) {
        let owner = cx.weak_entity();
        let plan = action.preview().clone();
        let Some(p) = &self.git else { return };
        let has_conflict = p
            .snapshot
            .status
            .changes
            .iter()
            .any(|c| c.side == Side::Conflict);
        let active_op = p.snapshot.status.operation.clone();
        let total_changes = p.snapshot.status.changes.len();
        let is_dirty_only_pull = plan.intent.action == GitAction::Pull
            && !p.snapshot.status.changes.is_empty()
            && active_op.is_none()
            && !has_conflict
            && plan.reasons.len() == 1
            && plan.reasons[0] == gitspace_domain::history::DIRTY_WORKTREE_REASON;
        if is_dirty_only_pull {
            self.open_dirty_pull_dialog(action, w, cx);
            return;
        }
        let full_repo_title = p.title_with_root(self.workspace_root_path());
        let repo_name_only = match self.workspace_root_path() {
            Some(root) => super::format_repo_display(root, &p.snapshot.checkout.relative_path),
            None => p.snapshot.checkout.relative_path.display().to_string(),
        };
        let head_short = p
            .snapshot
            .oid
            .as_ref()
            .map_or("无提交", Oid::short)
            .to_owned();
        let is_linked_wt = p.snapshot.checkout.git_dir != p.snapshot.checkout.repo.common.path;
        let branch_label = head(&p.snapshot.head);
        let staged_n = p
            .snapshot
            .status
            .changes
            .iter()
            .filter(|c| c.side == Side::Index)
            .count();
        let unstaged_n = p
            .snapshot
            .status
            .changes
            .iter()
            .filter(|c| matches!(c.side, Side::Working | Side::New))
            .count();
        let occupied_n = p.snapshot.occupied.len();
        let counts = if staged_n > 0 || unstaged_n > 0 {
            format!("已暂存 {staged_n} · 未暂存 {unstaged_n} · {occupied_n} 处其他检出")
        } else {
            format!(
                "{} 条变更 · {occupied_n} 处其他检出",
                p.snapshot.status.changes.len()
            )
        };
        let is_commit_op = matches!(
            plan.intent.action,
            GitAction::CommitIndex | GitAction::AmendCommit
        );
        let is_drop_commit = plan.intent.action == GitAction::DropCommit;
        let is_push = plan.intent.action == GitAction::Push;
        let cur_push_options = action.push_options();
        let is_dirty_wt_remove =
            plan.intent.action == GitAction::WorktreeRemove && !action.worktree_dirty().is_empty();
        let is_destructive = is_dirty_wt_remove
            || matches!(
                plan.intent.action,
                GitAction::ResetHard
                    | GitAction::DeleteBranch
                    | GitAction::DeleteTag
                    | GitAction::DropStash
                    | GitAction::DropCommit
                    | GitAction::Rebase
                    | GitAction::DiscardFile
            )
            || (is_push && cur_push_options.force_with_lease);
        let running_cmd_warnings: Vec<String> = if matches!(
            plan.intent.action,
            GitAction::Switch
                | GitAction::ResetHard
                | GitAction::Rebase
                | GitAction::DropCommit
                | GitAction::WorktreeRemove
        ) {
            let target_wt_path = (plan.intent.action == GitAction::WorktreeRemove)
                .then(|| PathBuf::from(plan.intent.parameter.trim()));
            let cur_co = &p.snapshot.checkout;
            self.bg_runs
                .iter()
                .filter(|r| {
                    r.is_running()
                        && !r.is_shell
                        && if let Some(tp) = &target_wt_path {
                            &r.cwd == tp || r.cwd.starts_with(tp)
                        } else {
                            &r.checkout == cur_co
                        }
                })
                .map(|r| r.title.clone())
                .collect()
        } else {
            Vec::new()
        };
        let ticket = self.ticket;
        let wt_dirty_rows: Vec<Change> = if is_dirty_wt_remove {
            action.worktree_dirty().to_vec()
        } else {
            vec![]
        };
        let show_file_list = is_dirty_wt_remove
            || matches!(
                plan.intent.action,
                GitAction::CommitIndex
                    | GitAction::AmendCommit
                    | GitAction::StageAll
                    | GitAction::UnstageAll
            );
        let parameter = plan.intent.parameter.clone();
        let target_oid = plan.target.as_ref().map(|o| o.as_str().to_owned());
        let target_short = plan
            .target
            .as_ref()
            .map(|o| o.short().to_owned())
            .unwrap_or_else(|| "无本地目标".into());
        let file_rows: Vec<Change> = if is_dirty_wt_remove {
            wt_dirty_rows
        } else if show_file_list {
            action
                .shown()
                .status
                .changes
                .iter()
                .filter(|c| {
                    if plan.intent.action == GitAction::StageAll {
                        matches!(c.side, Side::Working | Side::New)
                    } else {
                        c.side == Side::Index
                    }
                })
                .cloned()
                .collect()
        } else {
            vec![]
        };
        let list_title = if is_dirty_wt_remove {
            format!("待丢弃的工作树变更 · {}", file_rows.len())
        } else if plan.intent.action == GitAction::StageAll {
            format!("待暂存文件 · {}", file_rows.len())
        } else if plan.intent.action == GitAction::UnstageAll {
            format!("待取消暂存文件 · {}", file_rows.len())
        } else {
            format!("待提交文件 · {}", file_rows.len())
        };
        // 过滤掉已结构化渲染的文件裸行与 40 位指纹行，常规区域仅留可读提示。
        let mut readable_details = Vec::new();
        let mut tech_lines = plan.trace.clone();
        for line in action.detail() {
            let is_raw_file = show_file_list
                && line.contains("   ")
                && line
                    .chars()
                    .next()
                    .is_some_and(|ch| matches!(ch, 'M' | 'A' | 'D' | 'R' | 'C' | '?' | 'U' | 'T'));
            let is_raw_hash_line =
                line.starts_with("HEAD ") && (line.contains("索引 ") || line.contains("工作区 "));
            if is_raw_file {
                continue;
            } else if is_raw_hash_line {
                tech_lines.push(line.clone());
            } else {
                readable_details.push(line.clone());
            }
        }
        let is_pull = plan.intent.action == GitAction::Pull;
        let is_fetch_or_pull = matches!(plan.intent.action, GitAction::Fetch | GitAction::Pull);
        let cur_fetch_scope = action.fetch_scope();
        let cur_pull_strategy = action.pull_strategy();
        let show_tech = cx.new(|_| false);
        w.open_dialog(cx, move |dialog, _, cx| {
            let owner = owner.clone();
            let action = action.clone();
            let expanded = *show_tech.read(cx);
            let t = cx.theme();

            // 1. 顶部概览卡片
            let tip_full_title = full_repo_title.clone();
            let mut summary = v_flex()
                .w_full()
                .min_w_0()
                .flex_shrink_0()
                .overflow_hidden()
                .rounded_md()
                .border_1()
                .border_color(t.border)
                .bg(t.muted.opacity(0.22))
                .p_3()
                .gap_2()
                .child(
                    h_flex()
                        .w_full()
                        .min_w_0()
                        .items_center()
                        .gap_2()
                        .child(
                            div()
                                .flex_shrink_0()
                                .text_xs()
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(t.muted_foreground)
                                .child("Git"),
                        )
                        .child(
                            div()
                                .id("impact-repo-path")
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_sm()
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(t.foreground)
                                .child(repo_name_only.clone())
                                .tooltip(move |w, cx| {
                                    Tooltip::new(tip_full_title.clone()).build(w, cx)
                                }),
                        )
                        .when(is_linked_wt, |r| {
                            r.child(shell::badge("工作树", shell::Tone::Neutral, cx))
                        })
                        .child(shell::badge(head_short.clone(), shell::Tone::Neutral, cx)),
                )
                .child(
                    h_flex()
                        .w_full()
                        .min_w_0()
                        .items_center()
                        .gap_2()
                        .child(
                            div()
                                .max_w(px(340.))
                                .min_w_0()
                                .truncate()
                                .h(px(19.))
                                .px(px(6.))
                                .rounded(px(5.))
                                .bg(t.link.opacity(0.12))
                                .text_color(t.link)
                                .text_size(px(11.))
                                .line_height(px(19.))
                                .font_weight(FontWeight::MEDIUM)
                                .child(branch_label.clone()),
                        )
                        .child(div().flex_1())
                        .child(
                            div()
                                .flex_shrink_0()
                                .text_xs()
                                .text_color(t.muted_foreground)
                                .child(counts.clone()),
                        ),
                );
            if is_commit_op {
                let msg_trimmed = parameter.trim();
                let mut lines = msg_trimmed.lines();
                let title_line = lines.next().unwrap_or("").trim().to_owned();
                let body_text: String = lines.collect::<Vec<_>>().join("\n").trim().to_owned();
                let copy_msg = msg_trimmed.to_owned();
                summary = summary.child(
                    v_flex()
                        .w_full()
                        .min_w_0()
                        .overflow_hidden()
                        .rounded_md()
                        .border_1()
                        .border_color(t.border.opacity(0.8))
                        .bg(shell::elevated_bg(cx))
                        .px_3()
                        .py_2()
                        .gap_1()
                        .child(
                            h_flex()
                                .w_full()
                                .min_w_0()
                                .items_start()
                                .gap_2()
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .whitespace_normal()
                                        .text_sm()
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(if title_line.is_empty() {
                                            t.muted_foreground
                                        } else {
                                            t.foreground
                                        })
                                        .child(if title_line.is_empty() {
                                            "（沿用原提交说明）".to_owned()
                                        } else {
                                            title_line
                                        }),
                                )
                                .when(!copy_msg.is_empty(), |r| {
                                    r.child(
                                        Button::new("impact-copy-msg")
                                            .xsmall()
                                            .ghost()
                                            .icon(shell::icon("copy").size(px(12.)))
                                            .tooltip("复制完整提交说明")
                                            .on_click(move |_, _, cx| {
                                                cx.write_to_clipboard(ClipboardItem::new_string(
                                                    copy_msg.clone(),
                                                ));
                                            }),
                                    )
                                }),
                        )
                        .when(!body_text.is_empty(), |b| {
                            b.child(
                                div()
                                    .w_full()
                                    .pt_1()
                                    .border_t_1()
                                    .border_color(t.border.opacity(0.5))
                                    .text_xs()
                                    .line_height(px(18.))
                                    .text_color(t.muted_foreground)
                                    .whitespace_normal()
                                    .child(body_text),
                            )
                        }),
                );
            } else {
                let copy_target = target_oid.clone().unwrap_or_else(|| parameter.clone());
                summary = summary.child(
                    h_flex()
                        .w_full()
                        .items_center()
                        .gap_2()
                        .child(
                            div()
                                .text_xs()
                                .text_color(t.muted_foreground)
                                .flex_shrink_0()
                                .child("目标"),
                        )
                        .when(!parameter.trim().is_empty(), |r| {
                            r.child(
                                div()
                                    .min_w_0()
                                    .truncate()
                                    .text_xs()
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(t.foreground)
                                    .child(parameter.clone()),
                            )
                        })
                        .child(shell::badge(target_short.clone(), shell::Tone::Neutral, cx))
                        .child(div().flex_1())
                        .when(!copy_target.is_empty(), |r| {
                            r.child(
                                Button::new("impact-copy-target")
                                    .xsmall()
                                    .ghost()
                                    .icon(shell::icon("copy").size(px(12.)))
                                    .tooltip("复制完整目标标识")
                                    .on_click(move |_, _, cx| {
                                        cx.write_to_clipboard(ClipboardItem::new_string(
                                            copy_target.clone(),
                                        ));
                                    }),
                            )
                        }),
                );
            }

            let mut data = v_flex()
                .w_full()
                .min_w_0()
                .overflow_hidden()
                .px_1()
                .py_1()
                .gap_3()
                .child(summary);

            if is_fetch_or_pull {
                let all_on = cur_fetch_scope
                    == gitspace_domain::history::FetchScope::AllRemoteBranches;
                let rebase_on = cur_pull_strategy
                    == gitspace_domain::history::PullStrategy::Rebase;
                let owner_cur = owner.clone();
                let owner_all = owner.clone();
                let owner_rebase = owner.clone();
                let owner_merge = owner.clone();
                let mut opts_card = v_flex()
                    .w_full()
                    .px_3()
                    .py_2()
                    .gap_2()
                    .rounded_md()
                    .border_1()
                    .border_color(t.border)
                    .bg(t.muted.opacity(0.18));
                if is_pull {
                    opts_card = opts_card.child(
                        h_flex()
                            .w_full()
                            .gap_2()
                            .items_center()
                            .justify_between()
                            .child(
                                div()
                                    .text_xs()
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(t.foreground)
                                    .child("拉取整合方式"),
                            )
                            .child(
                                shell::segmented_wrap(cx)
                                    .child(
                                        shell::segmented_item("impact-pull-rebase", rebase_on, cx)
                                            .child("变基拉取")
                                            .when(!rebase_on, |el| {
                                                el.on_click(move |_, w, cx| {
                                                    w.close_dialog(cx);
                                                    let _ = owner_rebase.update(cx, |v, cx| {
                                                        if v.ticket != ticket {
                                                            return;
                                                        }
                                                        v.ui_state.git_pull_strategy =
                                                            gitspace_domain::history::PullStrategy::Rebase;
                                                        v.persist_ui_state(cx);
                                                        v.preview_action(w, cx);
                                                    });
                                                })
                                            }),
                                    )
                                    .child(
                                        shell::segmented_item("impact-pull-merge", !rebase_on, cx)
                                            .child("合并拉取")
                                            .when(rebase_on, |el| {
                                                el.on_click(move |_, w, cx| {
                                                    w.close_dialog(cx);
                                                    let _ = owner_merge.update(cx, |v, cx| {
                                                        if v.ticket != ticket {
                                                            return;
                                                        }
                                                        v.ui_state.git_pull_strategy =
                                                            gitspace_domain::history::PullStrategy::Merge;
                                                        v.persist_ui_state(cx);
                                                        v.preview_action(w, cx);
                                                    });
                                                })
                                            }),
                                    ),
                            ),
                    );
                }
                opts_card = opts_card.child(
                    h_flex()
                        .w_full()
                        .gap_2()
                        .items_center()
                        .justify_between()
                        .child(
                            div()
                                .text_xs()
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(t.foreground)
                                .child("同步分支范围"),
                        )
                        .child(
                            shell::segmented_wrap(cx)
                                .child(
                                    shell::segmented_item("impact-scope-current", !all_on, cx)
                                        .child("仅当前分支")
                                        .when(all_on, |el| {
                                            el.on_click(move |_, w, cx| {
                                                w.close_dialog(cx);
                                                let _ = owner_cur.update(cx, |v, cx| {
                                                    if v.ticket != ticket {
                                                        return;
                                                    }
                                                    v.ui_state.git_pull_all_branches = false;
                                                    v.persist_ui_state(cx);
                                                    v.preview_action(w, cx);
                                                });
                                            })
                                        }),
                                )
                                .child(
                                    shell::segmented_item("impact-scope-all", all_on, cx)
                                        .child("全部远端分支")
                                        .when(!all_on, |el| {
                                            el.on_click(move |_, w, cx| {
                                                w.close_dialog(cx);
                                                let _ = owner_all.update(cx, |v, cx| {
                                                    if v.ticket != ticket {
                                                        return;
                                                    }
                                                    v.ui_state.git_pull_all_branches = true;
                                                    v.persist_ui_state(cx);
                                                    v.preview_action(w, cx);
                                                });
                                            })
                                        }),
                                ),
                        ),
                );
                data = data.child(opts_card);
            }

            if is_push {
                let o_u = owner.clone();
                let o_fwl = owner.clone();
                let p_param = plan.intent.parameter.clone();
                let p_param2 = plan.intent.parameter.clone();
                let set_u = cur_push_options.set_upstream;
                let fwl = cur_push_options.force_with_lease;
                let push_opts_card = v_flex()
                    .w_full()
                    .flex_shrink_0()
                    .rounded_md()
                    .border_1()
                    .border_color(if fwl {
                        t.danger.opacity(0.4)
                    } else {
                        t.border
                    })
                    .bg(t.muted.opacity(0.18))
                    .p_2p5()
                    .gap_2()
                    .child(
                        h_flex()
                            .w_full()
                            .items_center()
                            .justify_between()
                            .child(
                                div()
                                    .text_xs()
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(t.foreground)
                                    .child("设置上游跟踪 (-u)"),
                            )
                            .child(
                                Button::new("push-opt-upstream")
                                    .xsmall()
                                    .when(set_u, |b| b.primary())
                                    .when(!set_u, |b| b.outline())
                                    .label(if set_u { "已开启" } else { "关闭" })
                                    .on_click(move |_, w, cx| {
                                        w.close_dialog(cx);
                                        let param = p_param.clone();
                                        let _ = o_u.update(cx, |v, cx| {
                                            if v.ticket == ticket {
                                                if let Some(p) = &mut v.git {
                                                    p.action_modal.push_options.set_upstream = !set_u;
                                                }
                                                v.repreview_push_action(param, w, cx);
                                            }
                                        });
                                    }),
                            ),
                    )
                    .child(
                        h_flex()
                            .w_full()
                            .items_center()
                            .justify_between()
                            .child(
                                div()
                                    .text_xs()
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(if fwl { t.danger } else { t.foreground })
                                    .child("租约安全强推 (--force-with-lease)"),
                            )
                            .child(
                                Button::new("push-opt-fwl")
                                    .xsmall()
                                    .when(fwl, |b| b.danger())
                                    .when(!fwl, |b| b.outline())
                                    .label(if fwl { "已开启" } else { "关闭" })
                                    .on_click(move |_, w, cx| {
                                        w.close_dialog(cx);
                                        let param = p_param2.clone();
                                        let _ = o_fwl.update(cx, |v, cx| {
                                            if v.ticket == ticket {
                                                if let Some(p) = &mut v.git {
                                                    p.action_modal.push_options.force_with_lease = !fwl;
                                                }
                                                v.repreview_push_action(param, w, cx);
                                            }
                                        });
                                    }),
                            ),
                    );
                data = data.child(push_opts_card);
            }

            if !running_cmd_warnings.is_empty() {
                data = data.child(shell::dialog_notice(
                    "triangle-alert",
                    format!(
                        "当前检出仍有运行中的终端命令（{}），切换、重置或移除工作树可能中断任务，请先确认。",
                        running_cmd_warnings.join("、")
                    ),
                    shell::Tone::Warning,
                    cx,
                ));
            }

            if is_dirty_wt_remove {
                data = data.child(shell::dialog_notice(
                    "triangle-alert",
                    format!(
                        "该工作树包含 {} 项未提交或未跟踪变更。选择「丢弃变更并强制移除」将永久丢弃这些变更并移除工作树（保留分支）；如需保留请点击取消。",
                        file_rows.len()
                    ),
                    shell::Tone::Danger,
                    cx,
                ));
            } else if is_drop_commit && plan.reasons.is_empty() {
                data = data.child(shell::dialog_notice(
                    "triangle-alert",
                    "将改写当前本地分支历史并永久移除选中提交（仅限未推送提交）。若后续提交依赖该提交，可能触发冲突并中止保留现场。",
                    shell::Tone::Danger,
                    cx,
                ));
            }

            // 2. 阻断警告卡片
            if !plan.reasons.is_empty() {
                let mut warn = v_flex()
                    .w_full()
                    .flex_shrink_0()
                    .rounded_md()
                    .border_1()
                    .border_color(t.danger.opacity(0.35))
                    .bg(t.danger.opacity(0.08))
                    .p_3()
                    .gap_1p5();
                for msg in &plan.reasons {
                    warn = warn.child(
                        h_flex()
                            .w_full()
                            .items_start()
                            .gap_2()
                            .child(
                                shell::icon("triangle-alert")
                                    .size(px(14.))
                                    .mt(px(2.))
                                    .flex_shrink_0()
                                    .text_color(t.danger),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .text_xs()
                                    .line_height(px(18.))
                                    .text_color(t.danger)
                                    .whitespace_normal()
                                    .child(msg.clone()),
                            ),
                    );
                }
                data = data.child(warn);
            }

            // 2b. 进行中 Git 操作快捷恢复卡片（直接在阻断弹窗内解决卡住状态）
            if !plan.reasons.is_empty()
                && let Some(op) = active_op.clone()
            {
                let caps = gitspace_workspace::operation_capabilities(&op);
                let hint = if has_conflict {
                    "当前存在未解决的代码冲突：可前往「工作区变更」解决冲突后再继续，或直接中止本次操作恢复现场。"
                        .to_owned()
                } else if op == "索引被锁定" {
                    "仓库存在 index.lock 锁文件，请确认没有其他 Git 进程在运行，本工具不会自动删除归属不明的锁文件。"
                        .to_owned()
                } else if op == "二分定位" {
                    "排查完成后可点击「退出二分」回到原分支。".to_owned()
                } else if total_changes == 0 {
                    if caps.can_skip {
                        "当前无待提交变更，常见于空提交、改动已合入或残留状态，可直接跳过、中止或清理状态。"
                            .to_owned()
                    } else {
                        format!("当前无待提交变更，可直接继续完成{op}、中止或清理状态。")
                    }
                } else {
                    "当前已无冲突标记，可直接继续完成、跳过或中止该操作。".to_owned()
                };
                let mut rec_card = v_flex()
                    .w_full()
                    .flex_shrink_0()
                    .rounded_md()
                    .border_1()
                    .border_color(t.warning.opacity(0.4))
                    .bg(t.warning.opacity(0.08))
                    .p_3()
                    .gap_2()
                    .child(
                        div()
                            .text_xs()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(t.warning)
                            .child(format!("处理进行中的「{op}」")),
                    )
                    .child(
                        div()
                            .text_xs()
                            .line_height(px(17.))
                            .text_color(t.foreground.opacity(0.88))
                            .whitespace_normal()
                            .child(hint),
                    );
                if caps.can_continue || caps.can_skip || caps.can_abort || caps.can_quit {
                    let mut row = h_flex().w_full().gap_2().flex_wrap().items_center();
                    if caps.can_continue
                        && !has_conflict
                        && (total_changes > 0 || !caps.can_skip)
                    {
                        let o_c = owner.clone();
                        let op_c = op.clone();
                        row = row.child(
                            Button::new("impact-op-continue")
                                .small()
                                .primary()
                                .label(format!("继续{op}"))
                                .on_click(move |_, w, cx| {
                                    w.close_dialog(cx);
                                    let op_c = op_c.clone();
                                    let _ = o_c.update(cx, |v, cx| {
                                        if v.ticket != ticket {
                                            return;
                                        }
                                        v.control_git_operation(
                                            op_c,
                                            gitspace_workspace::OperationAction::Continue,
                                            w,
                                            cx,
                                        );
                                    });
                                }),
                        );
                    }
                    if caps.can_skip && !has_conflict {
                        let o_s = owner.clone();
                        let op_s = op.clone();
                        let btn = Button::new("impact-op-skip").small().label("跳过提交");
                        let btn = if total_changes == 0 {
                            btn.primary()
                        } else {
                            btn.outline()
                        };
                        row = row.child(btn.on_click(move |_, w, cx| {
                            w.close_dialog(cx);
                            let op_s = op_s.clone();
                            let _ = o_s.update(cx, |v, cx| {
                                if v.ticket != ticket {
                                    return;
                                }
                                v.control_git_operation(
                                    op_s,
                                    gitspace_workspace::OperationAction::Skip,
                                    w,
                                    cx,
                                );
                            });
                        }));
                    }
                    if caps.can_abort {
                        let o_a = owner.clone();
                        let op_a = op.clone();
                        let abort_label = if op == "二分定位" {
                            "退出二分".to_owned()
                        } else {
                            format!("中止{op}")
                        };
                        row = row.child(
                            Button::new("impact-op-abort")
                                .small()
                                .danger()
                                .label(abort_label)
                                .on_click(move |_, w, cx| {
                                    w.close_dialog(cx);
                                    let op_a = op_a.clone();
                                    let _ = o_a.update(cx, |v, cx| {
                                        if v.ticket != ticket {
                                            return;
                                        }
                                        v.control_git_operation(
                                            op_a,
                                            gitspace_workspace::OperationAction::Abort,
                                            w,
                                            cx,
                                        );
                                    });
                                }),
                        );
                    }
                    if caps.can_quit {
                        let o_q = owner.clone();
                        let op_q = op.clone();
                        row = row.child(
                            Button::new("impact-op-quit")
                                .small()
                                .ghost()
                                .label("清理状态")
                                .tooltip("仅移除 Git 操作状态标记，保留当前提交与工作区改动")
                                .on_click(move |_, w, cx| {
                                    w.close_dialog(cx);
                                    let op_q = op_q.clone();
                                    let _ = o_q.update(cx, |v, cx| {
                                        if v.ticket != ticket {
                                            return;
                                        }
                                        v.control_git_operation(
                                            op_q,
                                            gitspace_workspace::OperationAction::Quit,
                                            w,
                                            cx,
                                        );
                                    });
                                }),
                        );
                    }
                    rec_card = rec_card.child(row);
                }
                data = data.child(rec_card);
            }

            // 3. 影响说明条
            let mut info_box = v_flex()
                .w_full()
                .min_w_0()
                .overflow_hidden()
                .flex_shrink_0()
                .rounded_md()
                .border_1()
                .border_color(t.border.opacity(0.75))
                .bg(t.muted.opacity(0.16))
                .px_3()
                .py_2()
                .gap_1()
                .child(
                    h_flex()
                        .w_full()
                        .items_start()
                        .gap_2()
                        .child(
                            shell::icon("info")
                                .size(px(13.))
                                .mt(px(2.))
                                .flex_shrink_0()
                                .text_color(t.muted_foreground),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .text_xs()
                                .line_height(px(17.))
                                .text_color(t.foreground)
                                .whitespace_normal()
                                .child(if is_pull {
                                    cur_pull_strategy.effect()
                                } else {
                                    plan.intent.action.effect()
                                }),
                        ),
                );
            for line in &readable_details {
                info_box = info_box.child(
                    div()
                        .w_full()
                        .min_w_0()
                        .pl(px(21.))
                        .text_xs()
                        .line_height(px(17.))
                        .text_color(t.muted_foreground)
                        .whitespace_normal()
                        .child(line.clone()),
                );
            }
            data = data.child(info_box);

            // 4. IDEA 风格文件变更列表
            if show_file_list && !file_rows.is_empty() {
                let mut list = v_flex().w_full();
                for (i, file) in file_rows.iter().enumerate() {
                    let name_color = match file.code {
                        'A' | '?' => t.success,
                        'D' => t.danger,
                        'M' => t.link,
                        'R' | 'C' => t.info,
                        _ => t.foreground,
                    };
                    let tone = match file.code {
                        'A' | '?' => shell::Tone::Success,
                        'D' => shell::Tone::Danger,
                        'M' => shell::Tone::Primary,
                        'R' | 'C' => shell::Tone::Warning,
                        _ => shell::Tone::Neutral,
                    };
                    let fname = file
                        .path
                        .file_name()
                        .map(|s| s.to_string_lossy().into_owned())
                        .unwrap_or_else(|| file.path.display().to_string());
                    let display_name = match &file.previous {
                        Some(prev) => {
                            let old_name = prev
                                .file_name()
                                .map(|s| s.to_string_lossy().into_owned())
                                .unwrap_or_else(|| prev.display().to_string());
                            format!("{old_name} → {fname}")
                        }
                        None => fname,
                    };
                    let dir_label = file
                        .path
                        .parent()
                        .filter(|p| !p.as_os_str().is_empty())
                        .map(|p| p.display().to_string())
                        .unwrap_or_default();
                    let has_dir = !dir_label.is_empty();
                    let row = h_flex()
                        .id(("impact-f", i))
                        .w_full()
                        .h(px(28.))
                        .px_2p5()
                        .gap_2()
                        .items_center()
                        .when(i > 0, |r| {
                            r.border_t_1().border_color(t.border.opacity(0.45))
                        })
                        .hover(|s| s.bg(t.list_hover))
                        .child(
                            shell::icon(shell::file_icon(&file.path))
                                .size(px(14.))
                                .flex_shrink_0(),
                        )
                        .child(
                            div()
                                .flex_shrink_0()
                                .max_w(px(260.))
                                .truncate()
                                .text_xs()
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(name_color)
                                .child(display_name),
                        )
                        .when(has_dir, |r| {
                            r.child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .text_xs()
                                    .text_color(t.muted_foreground)
                                    .child(dir_label),
                            )
                        })
                        .when(!has_dir, |r| r.child(div().flex_1()))
                        .child(div().flex_shrink_0().child(shell::badge(
                            file.code.to_string(),
                            tone,
                            cx,
                        )));
                    list = list.child(row);
                }
                data = data.child(
                    v_flex()
                        .w_full()
                        .flex_shrink_0()
                        .gap_1p5()
                        .child(
                            div()
                                .px_0p5()
                                .text_xs()
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(t.muted_foreground)
                                .child(list_title.clone()),
                        )
                        .child(
                            div()
                                .id(if is_dirty_wt_remove {
                                    "impact-wt-dirty"
                                } else {
                                    "impact-file-list"
                                })
                                .w_full()
                                .max_h(px(if is_dirty_wt_remove { 220. } else { 210. }))
                                .overflow_y_scroll()
                                .rounded_md()
                                .border_1()
                                .border_color(t.border)
                                .bg(shell::elevated_bg(cx))
                                .child(list),
                        ),
                );
            }

            // 5. 默认折叠的技术核对与审计指纹区
            let show_tech_btn = show_tech.clone();
            let mut tech_card = v_flex()
                .w_full()
                .min_w_0()
                .flex_shrink_0()
                .rounded_md()
                .border_1()
                .border_color(t.border.opacity(0.7))
                .overflow_hidden()
                .child(
                    h_flex()
                        .id("impact-tech-toggle")
                        .w_full()
                        .h(px(30.))
                        .px_3()
                        .gap_1p5()
                        .items_center()
                        .bg(t.muted.opacity(0.2))
                        .cursor_pointer()
                        .hover(|s| s.bg(t.muted.opacity(0.35)))
                        .on_click(move |_, w, cx| {
                            show_tech_btn.update(cx, |open, cx| {
                                *open = !*open;
                                cx.notify();
                            });
                            w.refresh();
                        })
                        .child(
                            shell::icon(if expanded {
                                "chevron-down"
                            } else {
                                "chevron-right"
                            })
                            .size(px(12.))
                            .text_color(t.muted_foreground),
                        )
                        .child(
                            div()
                                .text_xs()
                                .text_color(t.muted_foreground)
                                .child("技术核对与审计指纹"),
                        ),
                );
            if expanded {
                let mut body = v_flex()
                    .w_full()
                    .p_2()
                    .gap_1()
                    .border_t_1()
                    .border_color(t.border.opacity(0.6))
                    .bg(shell::elevated_bg(cx));
                for line in &tech_lines {
                    body = body.child(
                        div()
                            .px_2()
                            .text_xs()
                            .font_family(t.mono_font_family.clone())
                            .text_color(t.muted_foreground)
                            .whitespace_normal()
                            .child(line.clone()),
                    );
                }
                body = body
                    .child(shell::field(3, "快照摘要", plan.before.0.clone(), cx))
                    .child(shell::field(4, "生效配置", plan.config.0.clone(), cx))
                    .child(shell::field(5, "预览摘要", plan.digest.0.clone(), cx));
                tech_card = tech_card.child(body);
            }
            data = data.child(tech_card);

            dialog
                .title(format!("{} · 核对影响", plan.intent.action.label()))
                .w(px(640.))
                .child(
                    div()
                        .id("git-impact")
                        .w_full()
                        .max_h(px(460.))
                        .overflow_y_scroll()
                        .child(data),
                )
                .child(
                    div()
                        .pt_2()
                        .text_xs()
                        .text_color(t.muted_foreground)
                        .child("批准仅本次有效，五分钟内复核现场。冲突或远端状态不明时保留原状。"),
                )
                .footer(
                    DialogFooter::new()
                        .child({
                            let owner_cancel = owner.clone();
                            Button::new("git-back")
                                .small()
                                .label("取消")
                                .on_click(move |_, w, cx| {
                                    w.close_dialog(cx);
                                    let _ = owner_cancel.update(cx, |v, _| {
                                        if let Some(p) = &mut v.git {
                                            p.action_modal.push_options =
                                                gitspace_domain::history::PushOptions::default();
                                        }
                                    });
                                })
                        })
                        .when(
                            (plan.intent.action == GitAction::Pull
                                || active_op.is_some()
                                || has_conflict)
                                && !plan.reasons.is_empty(),
                            |f| {
                                let owner_go = owner.clone();
                                f.child(
                                    Button::new("git-pull-goto-changes")
                                        .small()
                                        .outline()
                                        .label("前往工作区变更")
                                        .on_click(move |_, w, cx| {
                                            w.close_dialog(cx);
                                            let _ = owner_go.update(cx, |v, cx| {
                                                if v.ticket != ticket {
                                                    return;
                                                }
                                                v.switch_git_mode(GitMode::Changes, w, cx);
                                            });
                                        }),
                                )
                            },
                        )
                        .when(plan.reasons.is_empty(), |f| {
                            let btn = Button::new("git-approved").small();
                            let btn = if is_dirty_wt_remove {
                                btn.danger().label("丢弃变更并强制移除")
                            } else if is_drop_commit {
                                btn.danger().label("本人确认删除提交")
                            } else if is_push && cur_push_options.force_with_lease {
                                btn.danger().label("本人确认安全强推")
                            } else if is_destructive {
                                btn.danger()
                                    .label(format!("本人确认{}", plan.intent.action.label()))
                            } else if is_pull {
                                btn.primary()
                                    .label(format!("本人确认{}拉取", cur_pull_strategy.label()))
                            } else {
                                btn.primary()
                                    .label(format!("本人确认{}", plan.intent.action.label()))
                            };
                            f.child(btn.on_click(move |_, w, cx| {
                                w.close_dialog(cx);
                                let _ = owner.update(cx, |v, cx| {
                                    if v.ticket == ticket {
                                        v.run_action(action.clone(), w, cx);
                                    }
                                });
                            }))
                        }),
                )
        });
    }

    /// 仅因本地存在未提交变更阻断拉取时，直接提供「前往工作区变更」与「丢弃并拉取」选项。
    pub(super) fn open_dirty_pull_dialog(&self, action: ActionPlan, w: &mut Window, cx: &mut Context<Self>) {
        use gitspace_application::policy::{PolicyStore, Source};
        let Some(p) = &self.git else { return };
        let plan = action.preview();
        let remote = plan.intent.parameter.clone();
        let changes = p.snapshot.status.changes.clone();
        let full_repo_title = p.title_with_root(self.workspace_root_path());
        let repo_name_only = match self.workspace_root_path() {
            Some(root) => super::format_repo_display(root, &p.snapshot.checkout.relative_path),
            None => p.snapshot.checkout.relative_path.display().to_string(),
        };
        let branch_label = head(&p.snapshot.head);
        let staged_n = changes.iter().filter(|c| c.side == Side::Index).count();
        let unstaged_n = changes.iter().filter(|c| c.side == Side::Working).count();
        let untracked_n = changes.iter().filter(|c| c.side == Side::New).count();

        let discard_block_reason: Option<String> = (|| {
            let db = self.workspace_db().ok()?;
            let ws_key = p.query.checkout.repo.workspace;
            if db.manual(ws_key).unwrap_or(false) {
                return Some("当前工作区处于人工验收保护期，已禁止自动丢弃变更".into());
            }
            let profile = self.session.profile.as_ref()?;
            let primary_name = profile
                .repositories
                .iter()
                .find(|r| r.repo == p.query.checkout.repo)
                .and_then(|r| r.relative_path.to_str())?;
            let inputs = db.inputs(ws_key, Source::Active).ok()?;
            inputs
                .active
                .allows_git_action(primary_name, GitAction::DiscardFile)
                .err()
                .map(|e| format!("策略不允许丢弃变更：{e}"))
        })();

        let auto_stash_block_reason: Option<String> = (|| {
            let db = self.workspace_db().ok()?;
            let ws_key = p.query.checkout.repo.workspace;
            if db.manual(ws_key).unwrap_or(false) {
                return Some("当前工作区处于人工验收保护期，已禁止自动储藏并拉取".into());
            }
            let profile = self.session.profile.as_ref()?;
            let primary_name = profile
                .repositories
                .iter()
                .find(|r| r.repo == p.query.checkout.repo)
                .and_then(|r| r.relative_path.to_str())?;
            let inputs = db.inputs(ws_key, Source::Active).ok()?;
            if let Err(e) = inputs.active.allows_git_action(primary_name, GitAction::SaveStash) {
                return Some(format!("策略不允许创建储藏：{e}"));
            }
            if let Err(e) = inputs.active.allows_git_action(primary_name, GitAction::PopStash) {
                return Some(format!("策略不允许弹出储藏：{e}"));
            }
            None
        })();
        let ticket = self.ticket;
        let all_branches_state = cx.new(|_| self.ui_state.git_pull_all_branches);
        let pull_strategy_state = cx.new(|_| self.ui_state.git_pull_strategy);
        let owner = cx.weak_entity();
        w.open_dialog(cx, move |dialog, _, cx| {
            let t = cx.theme();
            let owner_go = owner.clone();
            let owner_stash = owner.clone();
            let owner_discard = owner.clone();
            let owner_scope_cur = owner.clone();
            let owner_scope_all = owner.clone();
            let owner_st_rebase = owner.clone();
            let owner_st_merge = owner.clone();
            let st_cur = all_branches_state.clone();
            let st_all = all_branches_state.clone();
            let ps_rebase = pull_strategy_state.clone();
            let ps_merge = pull_strategy_state.clone();
            let all_on = *all_branches_state.read(cx);
            let cur_strategy = *pull_strategy_state.read(cx);
            let rebase_on = cur_strategy == gitspace_domain::history::PullStrategy::Rebase;
            let remote_for_pull = remote.clone();
            let remote_for_stash = remote.clone();
            let tip_full_title = full_repo_title.clone();
            let block_tip = discard_block_reason.clone();
            let stash_block_tip = auto_stash_block_reason.clone();
            let summary = h_flex()
                .w_full()
                .min_w_0()
                .items_center()
                .gap_2()
                .rounded_md()
                .border_1()
                .border_color(t.border)
                .bg(t.muted.opacity(0.22))
                .px_3()
                .py_2()
                .child(
                    div()
                        .id("dirty-pull-repo")
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_sm()
                        .font_weight(FontWeight::SEMIBOLD)
                        .tooltip(move |w, cx| Tooltip::new(tip_full_title.clone()).build(w, cx))
                        .child(repo_name_only.clone()),
                )
                .child(shell::badge(branch_label.clone(), shell::Tone::Primary, cx))
                .child(shell::badge(
                    format!("远程 {remote}"),
                    shell::Tone::Neutral,
                    cx,
                ));

            let mut list = v_flex().w_full();
            for (i, file) in changes.iter().enumerate() {
                let (badge_color, name_color, _) = git_change_style(file.code, cx);
                let side_label = match file.side {
                    Side::Index => "已暂存",
                    Side::Working => "未暂存",
                    Side::New => "未跟踪",
                    Side::Conflict => "冲突",
                    Side::Commit { .. } => "已提交",
                };
                let fname = file
                    .path
                    .file_name()
                    .map(|s| s.to_string_lossy().into_owned())
                    .unwrap_or_else(|| file.path.display().to_string());
                let dir_label = file
                    .path
                    .parent()
                    .filter(|dir| !dir.as_os_str().is_empty())
                    .map(|dir| dir.display().to_string())
                    .unwrap_or_default();
                let has_dir = !dir_label.is_empty();
                list = list.child(
                    h_flex()
                        .id(("dirty-pull-f", i))
                        .w_full()
                        .h(px(28.))
                        .px_2p5()
                        .gap_2()
                        .items_center()
                        .when(i > 0, |r| {
                            r.border_t_1().border_color(t.border.opacity(0.45))
                        })
                        .hover(|s| s.bg(t.list_hover))
                        .child(
                            shell::icon(shell::file_icon(&file.path))
                                .size(px(14.))
                                .flex_shrink_0(),
                        )
                        .child(
                            div()
                                .flex_shrink_0()
                                .max_w(px(240.))
                                .truncate()
                                .text_xs()
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(name_color)
                                .child(fname),
                        )
                        .when(has_dir, |r| {
                            r.child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .text_xs()
                                    .text_color(t.muted_foreground)
                                    .child(dir_label),
                            )
                        })
                        .when(!has_dir, |r| r.child(div().flex_1()))
                        .child(
                            div()
                                .flex_shrink_0()
                                .text_xs()
                                .text_color(t.muted_foreground)
                                .child(side_label),
                        )
                        .child(
                            div()
                                .flex_shrink_0()
                                .px_1p5()
                                .rounded(px(4.))
                                .bg(badge_color.opacity(0.14))
                                .text_color(badge_color)
                                .text_xs()
                                .font_weight(FontWeight::MEDIUM)
                                .child(file.code.to_string()),
                        ),
                );
            }

            let mut auto_stash_btn = Button::new("dirty-pull-autostash")
                .small()
                .primary()
                .label(format!("自动储藏并{}拉取 (推荐)", cur_strategy.label()))
                .disabled(auto_stash_block_reason.is_some());
            if let Some(reason) = stash_block_tip {
                auto_stash_btn = auto_stash_btn.tooltip(reason);
            } else {
                auto_stash_btn = auto_stash_btn.on_click(move |_, w, cx| {
                    w.close_dialog(cx);
                    let remote = remote_for_stash.clone();
                    let _ = owner_stash.update(cx, |v, cx| {
                        if v.ticket == ticket {
                            v.auto_stash_and_pull(remote, w, cx);
                        }
                    });
                });
            }

            let mut discard_btn = Button::new("dirty-pull-discard")
                .small()
                .danger()
                .label(format!("丢弃并{}拉取", cur_strategy.label()))
                .disabled(discard_block_reason.is_some());
            if let Some(reason) = block_tip {
                discard_btn = discard_btn.tooltip(reason);
            } else {
                discard_btn = discard_btn.on_click(move |_, w, cx| {
                    w.close_dialog(cx);
                    let remote = remote_for_pull.clone();
                    let _ = owner_discard.update(cx, |v, cx| {
                        if v.ticket == ticket {
                            v.discard_all_and_pull(remote, w, cx);
                        }
                    });
                });
            }

            dialog
                .title("工作区存在未提交变更，请选择处理方式")
                .width(px(620.))
                .child(
                    v_flex()
                        .w_full()
                        .min_w_0()
                        .gap_3()
                        .child(summary)
                        .child(
                            v_flex()
                                .w_full()
                                .px_3()
                                .py_2()
                                .gap_2()
                                .rounded_md()
                                .border_1()
                                .border_color(t.border)
                                .bg(t.muted.opacity(0.18))
                                .child(
                                    h_flex()
                                        .w_full()
                                        .gap_2()
                                        .items_center()
                                        .justify_between()
                                        .child(
                                            div()
                                                .text_xs()
                                                .font_weight(FontWeight::MEDIUM)
                                                .text_color(t.foreground)
                                                .child("拉取整合方式"),
                                        )
                                        .child(
                                            shell::segmented_wrap(cx)
                                                .child(
                                                    shell::segmented_item("dirty-pull-rebase", rebase_on, cx)
                                                        .child("变基拉取")
                                                        .on_click(move |_, w, cx| {
                                                            ps_rebase.update(cx, |v, cx| {
                                                                *v = gitspace_domain::history::PullStrategy::Rebase;
                                                                cx.notify();
                                                            });
                                                            let _ = owner_st_rebase.update(cx, |v, cx| {
                                                                v.ui_state.git_pull_strategy =
                                                                    gitspace_domain::history::PullStrategy::Rebase;
                                                                v.persist_ui_state(cx);
                                                            });
                                                            w.refresh();
                                                        }),
                                                )
                                                .child(
                                                    shell::segmented_item("dirty-pull-merge", !rebase_on, cx)
                                                        .child("合并拉取")
                                                        .on_click(move |_, w, cx| {
                                                            ps_merge.update(cx, |v, cx| {
                                                                *v = gitspace_domain::history::PullStrategy::Merge;
                                                                cx.notify();
                                                            });
                                                            let _ = owner_st_merge.update(cx, |v, cx| {
                                                                v.ui_state.git_pull_strategy =
                                                                    gitspace_domain::history::PullStrategy::Merge;
                                                                v.persist_ui_state(cx);
                                                            });
                                                            w.refresh();
                                                        }),
                                                ),
                                        ),
                                )
                                .child(
                                    h_flex()
                                        .w_full()
                                        .gap_2()
                                        .items_center()
                                        .justify_between()
                                        .child(
                                            div()
                                                .text_xs()
                                                .font_weight(FontWeight::MEDIUM)
                                                .text_color(t.foreground)
                                                .child("同步分支范围"),
                                        )
                                        .child(
                                            shell::segmented_wrap(cx)
                                                .child(
                                                    shell::segmented_item("dirty-pull-scope-current", !all_on, cx)
                                                        .child("仅当前分支")
                                                        .on_click(move |_, w, cx| {
                                                            st_cur.update(cx, |v, cx| {
                                                                *v = false;
                                                                cx.notify();
                                                            });
                                                            let _ = owner_scope_cur.update(cx, |v, cx| {
                                                                v.ui_state.git_pull_all_branches = false;
                                                                v.persist_ui_state(cx);
                                                            });
                                                            w.refresh();
                                                        }),
                                                )
                                                .child(
                                                    shell::segmented_item("dirty-pull-scope-all", all_on, cx)
                                                        .child("全部远端分支")
                                                        .on_click(move |_, w, cx| {
                                                            st_all.update(cx, |v, cx| {
                                                                *v = true;
                                                                cx.notify();
                                                            });
                                                            let _ = owner_scope_all.update(cx, |v, cx| {
                                                                v.ui_state.git_pull_all_branches = true;
                                                                v.persist_ui_state(cx);
                                                            });
                                                            w.refresh();
                                                        }),
                                                ),
                                        ),
                                ),
                        )
                        .child(shell::dialog_notice(
                            "triangle-alert",
                            format!(
                                "当前有 {} 项未提交变更：已暂存 {staged_n} · 未暂存 {unstaged_n} · 未跟踪 {untracked_n}。选择「丢弃并{}拉取」会永久清空这些变更，保留 .gitignore 忽略的目录与文件。",
                                changes.len(),
                                cur_strategy.label()
                            ),
                            shell::Tone::Warning,
                            cx,
                        ))
                        .child(
                            div()
                                .id("dirty-pull-list")
                                .w_full()
                                .max_h(px(240.))
                                .overflow_y_scroll()
                                .rounded_md()
                                .border_1()
                                .border_color(t.border)
                                .bg(shell::elevated_bg(cx))
                                .child(list),
                        )
                        .when_some(discard_block_reason.clone(), |v, reason| {
                            v.child(shell::dialog_notice(
                                "shield-alert",
                                reason,
                                shell::Tone::Danger,
                                cx,
                            ))
                        }),
                )
                .footer(
                    DialogFooter::new()
                        .child(
                            Button::new("dirty-pull-cancel")
                                .small()
                                .label("取消")
                                .on_click(|_, w, cx| w.close_dialog(cx)),
                        )
                        .child(
                            Button::new("dirty-pull-goto-changes")
                                .small()
                                .outline()
                                .label("前往工作区变更")
                                .on_click(move |_, w, cx| {
                                    w.close_dialog(cx);
                                    let _ = owner_go.update(cx, |v, cx| {
                                        if v.ticket == ticket {
                                            v.switch_git_mode(GitMode::Changes, w, cx);
                                        }
                                    });
                                }),
                        )
                        .child(auto_stash_btn)
                        .child(discard_btn),
                )
        });
    }
}
